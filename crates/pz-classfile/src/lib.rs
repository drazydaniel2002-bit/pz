//! Reads constants out of the installed game's `projectzomboid.jar` without
//! a JVM: a zip reader, a class-file parser, and a symbolic evaluator for
//! static initializers. The engine uses it for built-in ids that the
//! original defines in code (registry keys, item keys, sound keys); the
//! values are read from the user's install at runtime and never shipped.

pub mod class;
pub mod jar;
pub mod static_init;

use class::Constant;

pub use class::ClassFile;
pub use jar::Jar;
pub use static_init::{constructor_effects, method_effects, method_return, static_inits, Effect, StaticInit, Value};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Error {
    Io(String),
    NotAZip,
    NotAClass,
    Truncated,
    Inflate,
    BadUtf8,
    BadIndex(u16),
    Missing(String),
    Unsupported(String),
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{self:?}")
    }
}

impl std::error::Error for Error {}

pub type Result<T> = std::result::Result<T, Error>;

/// Parses `class` (`a/b/C`, or `a/b/C$Inner`) from a jar.
pub fn load_class(jar: &Jar, class: &str) -> Result<ClassFile> {
    ClassFile::parse(&jar.read(&format!("{class}.class"))?)
}

/// `values()` names of enum `class`, in declaration order.
pub fn enum_constants(jar: &Jar, class: &str) -> Result<Vec<String>> {
    Ok(load_class(jar, class)?.enum_constants().into_iter().map(str::to_string).collect())
}

/// Static fields of `class` that end up holding a string: compile-time
/// `static final String` constants, then fields its static initializer
/// assigns a string literal, each in declaration/execution order.
pub fn static_strings(jar: &Jar, class: &str) -> Result<Vec<(String, String)>> {
    let cf = load_class(jar, class)?;
    let mut out: Vec<(String, String)> =
        cf.static_final_strings().into_iter().map(|(n, v)| (n.to_string(), v.to_string())).collect();
    for init in static_inits(&cf)? {
        if let Value::Str(v) = init.value {
            if init.class == cf.this_class && !out.iter().any(|(n, _)| *n == init.field) {
                out.push((init.field, v));
            }
        }
    }
    Ok(out)
}

/// For each static field of `class` initialized with `new <class>(...)` (an
/// enum constant, or a key class built by its own constructor), the field
/// name and the constructor arguments. For enums these start with the
/// implicit name and ordinal.
pub fn self_constructed_constants(jar: &Jar, class: &str) -> Result<Vec<(String, Vec<Value>)>> {
    let cf = load_class(jar, class)?;
    Ok(static_inits(&cf)?
        .into_iter()
        .filter_map(|i| match i.value {
            Value::New { class: c, args } if c == cf.this_class && i.class == cf.this_class => Some((i.field, args)),
            _ => None,
        })
        .collect())
}

/// The arguments of the `new made(...)` that `class` keeps in `field`, in a
/// constructor or its static initializer, when they are all constants;
/// `None` when it is not written that way.
pub fn constructed_field(jar: &Jar, class: &str, field: &str, made: &str) -> Result<Option<Vec<Value>>> {
    let cf = load_class(jar, class)?;
    let starts = cf.methods.iter().filter(|m| m.name.starts_with('<')).filter_map(|m| m.code.as_deref());
    Ok(starts.flat_map(|code| (0..code.len()).map(move |at| (code, at))).find_map(|(code, at)| {
        constructed_at(&cf, &code[at..], field, made)
    }))
}

/// [`constructed_field`] for the code that starts with that `new`.
fn constructed_at(cf: &ClassFile, code: &[u8], field: &str, made: &str) -> Option<Vec<Value>> {
    let wide = |at: usize| Some(u16::from_be_bytes([*code.get(at)?, *code.get(at + 1)?]));
    // new made; dup
    if *code.first()? != 0xbb || cf.class_name(wide(1)?).ok()? != made || *code.get(3)? != 0x59 {
        return None;
    }
    let (mut at, mut args) = (4, Vec::new());
    loop {
        let (value, len) = match *code.get(at)? {
            op @ 0x02..=0x08 => (Value::Int(i64::from(op) - 3), 1),
            0x10 => (Value::Int(i64::from(*code.get(at + 1)? as i8)), 2),
            0x11 => (Value::Int(i64::from(wide(at + 1)? as i16)), 3),
            op @ (0x12 | 0x13) => {
                let (index, len) = if op == 0x12 { (u16::from(*code.get(at + 1)?), 2) } else { (wide(at + 1)?, 3) };
                match cf.constant(index).ok()? {
                    Constant::Integer(i) => (Value::Int(i64::from(*i)), len),
                    Constant::String(text) => (Value::Str(cf.utf8(*text).ok()?.to_string()), len),
                    _ => return None,
                }
            }
            0xb7 => break,
            _ => return None,
        };
        args.push(value);
        at += len;
    }
    // made.<init>, then putstatic or putfield of the field.
    let init = cf.member_ref(wide(at + 1)?).ok()?;
    let kept = matches!(*code.get(at + 3)?, 0xb3 | 0xb5).then(|| cf.member_ref(wide(at + 4)?).ok()).flatten()?;
    (init.class == made && init.name == "<init>" && kept.name == field).then_some(args)
}

/// The value a static initializer stores into `class.field`, if any.
pub fn static_value(jar: &Jar, class: &str, field: &str) -> Result<Option<Value>> {
    let cf = load_class(jar, class)?;
    Ok(static_inits(&cf)?.into_iter().rev().find(|i| i.class == cf.this_class && i.field == field).map(|i| i.value))
}

#[cfg(test)]
mod constructed_tests {
    use super::*;

    /// `tests/juego-falso`, compiled by a real `javac`.
    #[test]
    fn the_arguments_of_what_a_constructor_keeps_in_a_field() {
        let jar = Jar::open(concat!(env!("CARGO_MANIFEST_DIR"), "/../../tests/juego-falso/falso.zip")).unwrap();
        let args = |field: &str| constructed_field(&jar, "zombie/core/Core", field, "zombie/core/GameVersion").unwrap();
        let version = |minor, patch, text: &str| {
            Some(vec![Value::Int(42), Value::Int(minor), Value::Int(patch), Value::Str(text.into())])
        };
        assert_eq!(args("oldest"), version(0, 0, ""));
        assert_eq!(args("gameVersion"), version(230, 7, " fake"));
        assert_eq!(args("instance"), None);
    }
}
