//! What the installed game's Lua uses and this engine does not have, found
//! by reading the compiled Lua instead of waiting for each call. Every
//! build of the game brings functions; with this one log names them all,
//! and not only the first one that stops a screen.
//!
//! It is a list of names to look at, not of errors: some belong to code
//! that a player never reaches, and the game's Lua has a few of its own
//! mistakes.

use std::cell::RefCell;
use std::collections::BTreeSet;

use pz_classfile::class::Constant;
use pz_classfile::Jar;
use pz_kahlua::compiler::{OP_CALL, OP_GETGLOBAL, OP_GETTABLE, OP_SELF, OP_SETTABLE};
use pz_kahlua::vm::Prototype;
use pz_kahlua::{Thread, Value};

#[derive(Default)]
struct Used {
    /// Globals that are called.
    functions: BTreeSet<String>,
    /// `Global.name`, called or not.
    members: BTreeSet<(String, String)>,
    /// `something:name()`.
    methods: BTreeSet<String>,
    /// What Lua gives to its own tables.
    given: BTreeSet<String>,
}

thread_local! {
    static USED: RefCell<Used> = RefCell::default();
}

/// Adds what a file of the game uses.
pub fn note(p: &Prototype) {
    USED.with(|u| read(p, &mut u.borrow_mut()));
}

fn read(p: &Prototype, used: &mut Used) {
    let text = |i: usize| match p.constants.get(i) {
        Some(Value::Str(s)) => Some(s.to_string()),
        _ => None,
    };
    let constant = |rk: usize| (rk >= 256).then(|| text(rk - 256)).flatten();
    // The global each register was last loaded with.
    let mut global: Vec<Option<String>> = vec![None; 256];
    for &op in &p.code {
        let (a, b, c) = (((op >> 6) & 255) as usize, (op >> 23) as usize, ((op >> 14) & 511) as usize);
        match op & 63 {
            OP_GETGLOBAL => {
                global[a] = text((op >> 14) as usize);
                continue;
            }
            OP_GETTABLE => {
                if let (Some(of), Some(name)) = (global.get(b).cloned().flatten(), constant(c)) {
                    used.members.insert((of, name));
                }
            }
            OP_SELF => {
                if let Some(name) = constant(c) {
                    match global.get(b).cloned().flatten() {
                        Some(of) => drop(used.members.insert((of, name))),
                        None => drop(used.methods.insert(name)),
                    }
                }
            }
            OP_SETTABLE => {
                used.given.extend(constant(b));
                continue;
            }
            OP_CALL => {
                used.functions.extend(global[a].take());
            }
            _ => {}
        }
        // Good enough for the names: whatever writes a register forgets it.
        global[a] = None;
    }
    used.given.extend(p.name.as_deref().map(|n| n.rsplit(['.', ':']).next().unwrap_or(n).to_string()));
    p.prototypes.iter().for_each(|p| read(p, used));
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Missing {
    /// Called globals that nothing defines.
    pub functions: Vec<String>,
    /// `Class.member` of the classes Lua sees.
    pub members: Vec<String>,
    /// Methods no class of the engine and no Lua table has.
    pub methods: Vec<String>,
    /// Names in the Lua library inside the game that this one has not.
    pub library: Vec<String>,
}

/// Compares what has been read with what `thread` has now.
pub fn missing(thread: &Thread, jar: Option<&Jar>) -> Missing {
    let env = thread.globals();
    let has = |name: &str| !env.get_own(&Value::str(name)).is_nil();
    USED.with(|u| {
        let u = u.borrow();
        let mut exposed = crate::expose::exposed_method_names();
        if let Value::Table(string) = env.get_str("string") {
            exposed.extend(string.entries().into_iter().filter_map(|(k, _)| match k {
                Value::Str(s) => Some(s.to_string()),
                _ => None,
            }));
        }
        let class_without = |(of, name): &&(String, String)| match env.get_own(&Value::str(of)) {
            Value::Table(t) => {
                matches!(t.get_own(&Value::str("class")), Value::Str(_) | Value::Object(_)) && t.get_own(&Value::str(name)).is_nil()
            }
            _ => false,
        };
        Missing {
            functions: u.functions.iter().filter(|f| !has(f)).cloned().collect(),
            members: u.members.iter().filter(class_without).map(|(of, name)| format!("{of}.{name}")).collect(),
            methods: u.methods.iter().filter(|m| !exposed.contains(*m) && !u.given.contains(*m)).cloned().collect(),
            library: jar.map(library).unwrap_or_default().into_iter().filter(|n| !in_library(thread, n)).collect(),
        }
    })
}

fn in_library(thread: &Thread, name: &str) -> bool {
    let env = thread.globals();
    ["", "string", "table", "math", "os", "coroutine", "debug"].iter().any(|of| {
        let of = if of.is_empty() { Value::Table(env.clone()) } else { env.get_str(of) };
        matches!(of, Value::Table(t) if !t.get_own(&Value::str(name)).is_nil())
    })
}

/// The words in the classes of the game's Lua library that read like names
/// of functions.
fn library(jar: &Jar) -> BTreeSet<String> {
    const NOT_FUNCTIONS: [&str; 16] = [
        "nil", "boolean", "number", "string", "table", "function", "userdata", "thread", "coroutine", "math", "os", "debug",
        "suspended", "running", "normal", "dead",
    ];
    let mut out = BTreeSet::new();
    for file in jar.names().filter(|n| n.starts_with("se/krka/kahlua/stdlib/") && n.ends_with(".class")) {
        let Ok(class) = pz_classfile::load_class(jar, file.trim_end_matches(".class")) else { continue };
        for c in &class.pool {
            let Constant::String(i) = c else { continue };
            let Ok(s) = class.utf8(*i) else { continue };
            if s.len() > 2 && s.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit()) && !NOT_FUNCTIONS.contains(&s) {
                out.insert(s.to_string());
            }
        }
    }
    out
}

/// Writes [`missing`] to the log, a few names on each line.
pub fn report(thread: &mut Thread, jar: Option<&Jar>) {
    let m = missing(thread, jar);
    for (what, names) in [
        ("funciones", &m.functions),
        ("biblioteca de Lua", &m.library),
        ("de clases", &m.members),
        ("metodos", &m.methods),
    ] {
        for some in names.chunks(12) {
            (thread.log)(&format!("Cuarentena: falta ({what}): {}", some.join(" ")));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn it_names_what_is_not_there() {
        let mut t = Thread::new(pz_kahlua::TableRef::new());
        pz_kahlua::stdlib::install(&mut t, None).unwrap();
        crate::bind_java_util::register(&mut t);
        let src = "Panel = {}\nfunction Panel:draw() self:paint(1) end\nPanel.go = function() end\n\
                   local list = ArrayList.new()\nlocal function f(o)\n o:draw() o:go() list:size() o:fly() (\"x\"):trim()\n\
                   for _ in walk(o) do print(ArrayList.of(1)) end\n local n = later; tostring(n) end\n";
        let p = pz_kahlua::compiler::compile(src, Some("t"), Some("t"), None).unwrap();
        note(&p);
        let m = missing(&t, None);
        assert_eq!(m.functions, ["walk"]);
        assert_eq!(m.members, ["ArrayList.of"]);
        assert_eq!(m.methods, ["fly", "paint"]);
    }
}
