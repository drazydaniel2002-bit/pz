//! The built-in sandbox option list, read at runtime from the installed
//! `projectzomboid.jar`.
//!
//! The original declares every option as an instance field initialised by
//! `this.newXOption(name, ...)`, sometimes chained with `setTranslation` /
//! `setValueTranslation`, in `SandboxOptions.<init>` and in the
//! constructors of its inner classes (`Basement`, `Map`, `ZombieLore`, ...).
//! The definitions are game data, so instead of copying them this module
//! symbolically executes those constructors and records each option in the
//! order the original adds it.
//!
//! The game's own code changes with every build, so nothing here is fatal: a
//! constructor may hand its work to another one or to a helper method, an
//! option may be built without its factory method, and one whose arguments
//! cannot be worked out is left out and named in [`Scan::problems`].

use pz_classfile::class::{Constant, Member, MemberRef};
use pz_classfile::static_init::descriptor_args;
use pz_classfile::{load_class, ClassFile, Error, Jar, Result};

pub const SANDBOX_CLASS: &str = "zombie/SandboxOptions";

/// Constructor arguments of one option, as `SandboxOptions.newXOption`
/// receives them.
#[derive(Clone, Debug, PartialEq)]
pub enum OptionKind {
    Boolean {
        default: bool,
    },
    Integer {
        min: i32,
        max: i32,
        default: i32,
    },
    Double {
        min: f64,
        max: f64,
        default: f64,
    },
    Enum {
        num_values: i32,
        default: i32,
    },
    /// `newEnumOption(name, Class, default)`: a Java enum's constants, the
    /// default being one of them.
    StrongEnum {
        constants: Vec<String>,
        default: String,
    },
    String {
        default: String,
        max_length: i32,
    },
}

#[derive(Clone, Debug, PartialEq)]
pub struct OptionDef {
    pub name: String,
    pub kind: OptionKind,
    pub translation: Option<String>,
    pub value_translation: Option<String>,
}

/// A value on the evaluator's stack; also the argument type of
/// [`ctor_calls`].
#[derive(Clone, Debug, PartialEq)]
pub enum Arg {
    This,
    Outer,
    Null,
    Int(i64),
    Float(f64),
    Str(String),
    /// A class literal (`Foo.class`).
    Class(String),
    /// `getstatic owner.name`.
    Static {
        class: String,
        name: String,
    },
    /// The result of a call the evaluator does not model.
    Call {
        class: String,
        name: String,
        args: Vec<Arg>,
    },
    Opt(usize),
    /// An object recorded by [`ctor_calls`] (index into its calls).
    Ctor(usize),
    New(String),
    Unknown,
}

use Arg as V;

/// Length of the instruction at `pc` (JVMS §6.5).
fn insn_len(code: &[u8], pc: usize) -> Result<usize> {
    let op = code[pc];
    Ok(match op {
        0x10 | 0x12 | 0x15..=0x19 | 0x36..=0x3a | 0xa9 | 0xbc => 2,
        0x11
        | 0x13
        | 0x14
        | 0x84
        | 0x99..=0xa8
        | 0xb2..=0xb8
        | 0xbb
        | 0xbd
        | 0xc0
        | 0xc1
        | 0xc6
        | 0xc7 => 3,
        0xc5 => 4,
        0xb9 | 0xba | 0xc8 | 0xc9 => 5,
        0xc4 => {
            if code.get(pc + 1) == Some(&0x84) {
                6
            } else {
                4
            }
        }
        0xaa | 0xab => {
            let base = (pc + 4) & !3;
            let rd = |at: usize| -> Result<i32> {
                code.get(at..at + 4)
                    .map(|s| i32::from_be_bytes(s.try_into().unwrap()))
                    .ok_or(Error::Truncated)
            };
            if op == 0xaa {
                let lo = rd(base + 4)?;
                let hi = rd(base + 8)?;
                base + 12 + 4 * (hi - lo + 1) as usize - pc
            } else {
                let n = rd(base + 4)?;
                base + 8 + 8 * n as usize - pc
            }
        }
        _ => 1,
    })
}

struct Reader<'a> {
    jar: &'a Jar,
    out: Vec<OptionDef>,
    /// Record `new <class>(this, ...)` for classes with this prefix.
    ctor_prefix: Option<String>,
    ctors: Vec<(String, Vec<Arg>)>,
    /// `Class.field` -> the recorded constructor or option stored into it.
    fields: std::collections::HashMap<String, Arg>,
    /// String arguments of `ArrayList.remove(String)` calls.
    removals: Vec<String>,
    /// Options that could not be read.
    problems: Vec<String>,
    /// Methods being followed, one inside another.
    depth: u32,
}

/// The factory methods of `SandboxOptions`.
const FACTORIES: [&str; 5] = [
    "newBooleanOption",
    "newIntegerOption",
    "newDoubleOption",
    "newEnumOption",
    "newStringOption",
];

/// The factory method a directly built option class stands for.
fn factory_of(class: &str) -> Option<&'static str> {
    Some(match class.strip_prefix(SANDBOX_CLASS)?.strip_prefix('$')? {
        "BooleanSandboxOption" => FACTORIES[0],
        "IntegerSandboxOption" => FACTORIES[1],
        "DoubleSandboxOption" => FACTORIES[2],
        "EnumSandboxOption" | "StrongEnumSandboxOption" => FACTORIES[3],
        "StringSandboxOption" => FACTORIES[4],
        _ => return None,
    })
}

/// The local slots a method's parameters take, after `first`.
fn slots(first: Option<V>, descriptor: &str, args: Vec<V>) -> Vec<V> {
    let mut out: Vec<V> = first.into_iter().collect();
    let mut kinds = descriptor.trim_start_matches('(').chars();
    for arg in args {
        out.push(arg);
        let mut wide = false;
        match kinds.next() {
            Some('L') => {
                kinds.by_ref().find(|c| *c == ';');
            }
            Some('[') => {
                if kinds.by_ref().find(|c| *c != '[') == Some('L') {
                    kinds.by_ref().find(|c| *c == ';');
                }
            }
            Some('J' | 'D') => wide = true,
            _ => {}
        }
        if wide {
            out.push(V::Unknown);
        }
    }
    out
}

impl<'a> Reader<'a> {
    fn new(jar: &'a Jar, ctor_prefix: Option<String>) -> Self {
        Reader {
            jar,
            out: Vec::new(),
            ctor_prefix,
            ctors: Vec::new(),
            fields: Default::default(),
            removals: Vec::new(),
            problems: Vec::new(),
            depth: 0,
        }
    }

    /// Runs the constructor of `class`; `inner` is true for an inner class
    /// whose first constructor argument is the outer `SandboxOptions`. Of
    /// several constructors, the one that declares the most.
    fn run_init(&mut self, cf: &ClassFile, inner: bool) -> Result<()> {
        let all: Vec<_> = cf.methods.iter().filter(|m| m.name == "<init>" && m.code.is_some()).collect();
        let locals = |m: &Member| {
            let (n, _) = descriptor_args(&m.descriptor);
            let mut args = vec![V::Unknown; n];
            if let (true, Some(first)) = (inner, args.first_mut()) {
                *first = V::Outer;
            }
            slots(Some(V::This), &m.descriptor, args)
        };
        match all[..] {
            [] => return Err(Error::Missing(format!("{}.<init>", cf.this_class))),
            [only] => {
                self.run(cf, only, locals(only), inner)?;
            }
            _ => {
                let mut best: Option<Reader<'a>> = None;
                for m in all {
                    let mut trial = Reader {
                        jar: self.jar,
                        out: self.out.clone(),
                        ctor_prefix: self.ctor_prefix.clone(),
                        ctors: self.ctors.clone(),
                        fields: self.fields.clone(),
                        removals: self.removals.clone(),
                        problems: self.problems.clone(),
                        depth: self.depth,
                    };
                    trial.run(cf, m, locals(m), inner)?;
                    let found = trial.out.len() + trial.ctors.len();
                    if best.as_ref().is_none_or(|b| found > b.out.len() + b.ctors.len()) {
                        best = Some(trial);
                    }
                }
                *self = best.expect("a class with constructors");
            }
        }
        Ok(())
    }

    /// Follows the body of `m` from top to bottom, with what its local slots
    /// hold on entry, and returns what it returns.
    fn run(&mut self, cf: &ClassFile, m: &Member, mut locals: Vec<V>, inner: bool) -> Result<Option<V>> {
        let Some(code) = m.code.as_ref() else { return Ok(None) };
        let u16_at = |pc: usize| -> Result<u16> {
            code.get(pc..pc + 2)
                .map(|s| u16::from_be_bytes([s[0], s[1]]))
                .ok_or(Error::Truncated)
        };
        let mut stack: Vec<V> = Vec::new();
        let pop = |s: &mut Vec<V>| s.pop().unwrap_or(V::Unknown);
        let store = |locals: &mut Vec<V>, slot: usize, v: V| {
            if locals.len() <= slot {
                locals.resize(slot + 1, V::Unknown);
            }
            locals[slot] = v;
        };
        let mut pc = 0;
        while pc < code.len() {
            let op = code[pc];
            match op {
                0x01 => stack.push(V::Null),
                0x02..=0x08 => stack.push(V::Int(op as i64 - 3)),
                0x09 | 0x0a => stack.push(V::Int(op as i64 - 9)),
                0x0b..=0x0d => stack.push(V::Float((op - 0x0b) as f64)),
                0x0e | 0x0f => stack.push(V::Float((op - 0x0e) as f64)),
                0x10 => stack.push(V::Int(code[pc + 1] as i8 as i64)),
                0x11 => stack.push(V::Int(u16_at(pc + 1)? as i16 as i64)),
                0x12..=0x14 => {
                    let idx = if op == 0x12 {
                        code[pc + 1] as u16
                    } else {
                        u16_at(pc + 1)?
                    };
                    stack.push(match cf.constant(idx)? {
                        Constant::String(s) => V::Str(cf.utf8(*s)?.to_string()),
                        Constant::Integer(v) => V::Int(*v as i64),
                        Constant::Long(v) => V::Int(*v),
                        Constant::Float(v) => V::Float(*v as f64),
                        Constant::Double(v) => V::Float(*v),
                        Constant::Class(_) => V::Class(cf.class_name(idx)?.to_string()),
                        _ => V::Unknown,
                    });
                }
                // Loads and stores of local variables.
                0x15..=0x19 => stack.push(locals.get(code[pc + 1] as usize).cloned().unwrap_or(V::Unknown)),
                0x1a..=0x2d => stack.push(locals.get((op as usize - 0x1a) % 4).cloned().unwrap_or(V::Unknown)),
                0x36..=0x3a => {
                    let v = pop(&mut stack);
                    store(&mut locals, code[pc + 1] as usize, v);
                }
                0x3b..=0x4e => {
                    let v = pop(&mut stack);
                    store(&mut locals, (op as usize - 0x3b) % 4, v);
                }
                // An array's elements are not looked at, only its use.
                0x4f..=0x56 => stack.truncate(stack.len().saturating_sub(3)),
                0xbc | 0xbd => {
                    pop(&mut stack);
                    stack.push(V::Unknown);
                }
                0xbe => {
                    let v = pop(&mut stack);
                    stack.push(self.length_of(&v));
                }
                0x2e..=0x35 | 0x94..=0x98 => {
                    stack.truncate(stack.len().saturating_sub(2));
                    stack.push(V::Unknown);
                }
                0x57 => {
                    pop(&mut stack);
                }
                0x59 => {
                    let top = stack.last().cloned().unwrap_or(V::Unknown);
                    stack.push(top);
                }
                // dup_x1: `this.a = this.b = value`.
                0x5a => {
                    let (top, under) = (pop(&mut stack), pop(&mut stack));
                    stack.extend([top.clone(), under, top]);
                }
                0x60..=0x73 => {
                    let (b, a) = (pop(&mut stack), pop(&mut stack));
                    stack.push(self.arithmetic(op, &a, &b));
                }
                0x74..=0x77 => {
                    let v = pop(&mut stack);
                    stack.push(match v {
                        V::Int(n) => V::Int(-n),
                        V::Float(x) => V::Float(-x),
                        _ => V::Unknown,
                    });
                }
                // Number conversions.
                0x85..=0x93 => {
                    let v = pop(&mut stack);
                    let to_real = matches!(op, 0x86 | 0x87 | 0x89 | 0x8a | 0x8d | 0x90);
                    stack.push(match (self.number(&v), to_real) {
                        (Some(x), true) => V::Float(x),
                        (Some(x), false) => V::Int(x as i64),
                        (None, _) => V::Unknown,
                    });
                }
                // Both sides of a condition are read, one after the other; of
                // the two values of `a ? b : c` the last one stays.
                0x99..=0x9e | 0xc6 | 0xc7 => {
                    pop(&mut stack);
                }
                0x9f..=0xa6 => {
                    pop(&mut stack);
                    pop(&mut stack);
                }
                0xa7 => {
                    if (u16_at(pc + 1)? as i16) > 0 {
                        pop(&mut stack);
                    }
                }
                0xac..=0xb0 => {
                    let v = pop(&mut stack);
                    return Ok(Some(v));
                }
                0xbb => stack.push(V::New(cf.class_name(u16_at(pc + 1)?)?.to_string())),
                0xb2 => {
                    let r = cf.member_ref(u16_at(pc + 1)?)?;
                    stack.push(V::Static {
                        class: r.class,
                        name: r.name,
                    });
                }
                0xb3 => {
                    pop(&mut stack);
                }
                // getfield: `this.this$0` in an inner class is the outer object.
                0xb4 => {
                    let r = cf.member_ref(u16_at(pc + 1)?)?;
                    let obj = pop(&mut stack);
                    stack.push(if inner && obj == V::This && r.name == "this$0" {
                        V::Outer
                    } else if obj == V::This {
                        self.fields.get(&format!("{}.{}", r.class, r.name)).cloned().unwrap_or(V::Unknown)
                    } else {
                        V::Unknown
                    });
                }
                // putfield
                0xb5 => {
                    let r = cf.member_ref(u16_at(pc + 1)?)?;
                    let value = pop(&mut stack);
                    let obj = pop(&mut stack);
                    if let (V::This, V::Ctor(_) | V::Opt(_)) = (obj, &value) {
                        self.fields.insert(format!("{}.{}", r.class, r.name), value);
                    }
                }
                0xb6..=0xb9 => {
                    let r = cf.member_ref(u16_at(pc + 1)?)?;
                    let (n, returns) = descriptor_args(&r.descriptor);
                    let mut args: Vec<V> = (0..n).map(|_| pop(&mut stack)).collect();
                    args.reverse();
                    if op == 0xb7 && r.name == "<init>" {
                        let target = pop(&mut stack);
                        if target == V::This && r.class == cf.this_class {
                            // `this(...)`: the other constructor's work.
                            let other = cf.methods.iter().find(|m| m.name == "<init>" && m.descriptor == r.descriptor);
                            if let (Some(other), true) = (other, self.depth < 4) {
                                self.depth += 1;
                                self.run(cf, other, slots(Some(V::This), &r.descriptor, args), inner)?;
                                self.depth -= 1;
                            }
                        } else if let V::New(class) = &target {
                            let made = self.construct(class, &args)?;
                            // The `dup`ed reference stays as the new object.
                            if let Some(top) = stack.last_mut() {
                                if *top == target {
                                    *top = made.unwrap_or_else(|| V::New(class.clone()));
                                }
                            }
                        }
                        pc += insn_len(code, pc)?;
                        continue;
                    }
                    let recv = if op != 0xb8 {
                        pop(&mut stack)
                    } else {
                        V::Unknown
                    };
                    let result = match self.follow(cf, &recv, op == 0xb8, &r, &args, inner)? {
                        Some(v) => v,
                        None => self.call(&recv, &r.class, &r.name, &args)?,
                    };
                    if returns {
                        stack.push(result);
                    }
                }
                // invokedynamic (a lambda, a text put together).
                0xba => {
                    let n = match cf.constant(u16_at(pc + 1)?)? {
                        Constant::InvokeDynamic(_, nt) => match cf.constant(*nt)? {
                            Constant::NameAndType(_, d) => descriptor_args(cf.utf8(*d)?).0,
                            _ => 0,
                        },
                        _ => 0,
                    };
                    stack.truncate(stack.len().saturating_sub(n));
                    stack.push(V::Unknown);
                }
                0xc1 => {
                    pop(&mut stack);
                    stack.push(V::Unknown);
                }
                0x00 | 0xc0 | 0x84 => {}
                0xb1 => break,
                _ => stack.clear(),
            }
            pc += insn_len(code, pc)?;
        }
        Ok(None)
    }

    /// `new class(args)`, when it means something here.
    fn construct(&mut self, class: &str, args: &[V]) -> Result<Option<V>> {
        if let Some(factory) = factory_of(class) {
            // Built without its factory: the owner comes first.
            let own = args.first().is_some_and(|a| matches!(a, V::This | V::Outer));
            return Ok(Some(self.option(factory, if own { &args[1..] } else { args })));
        }
        let mut recorded = None;
        if let Some(prefix) = &self.ctor_prefix {
            if class.starts_with(prefix.as_str()) && args.first() == Some(&V::This) {
                self.ctors.push((class.to_string(), args[1..].to_vec()));
                recorded = Some(V::Ctor(self.ctors.len() - 1));
            }
        }
        // `new Inner(this)`: run the inner constructor now.
        if class.starts_with(&format!("{SANDBOX_CLASS}$")) && args.first() == Some(&V::This) {
            let inner_cf = load_class(self.jar, class)?;
            self.run_init(&inner_cf, true)?;
        }
        Ok(recorded)
    }

    /// The body of a helper method of the options class, if this is a call to
    /// one: a method that declares some of the options.
    fn follow(&mut self, cf: &ClassFile, recv: &V, is_static: bool, r: &MemberRef, args: &[V], inner: bool) -> Result<Option<V>> {
        let ours = r.class == SANDBOX_CLASS || (r.class == cf.this_class && r.class.starts_with(SANDBOX_CLASS));
        if !ours || FACTORIES.contains(&r.name.as_str()) || self.depth >= 4 || matches!(recv, V::Opt(_)) {
            return Ok(None);
        }
        let other;
        let (owner, this) = if r.class == cf.this_class {
            (cf, V::This)
        } else {
            other = load_class(self.jar, &r.class)?;
            (&other, V::This)
        };
        let Some(m) = owner.methods.iter().find(|m| m.name == r.name && m.descriptor == r.descriptor) else {
            return Ok(None);
        };
        let before = self.out.len();
        self.depth += 1;
        let locals = slots((!is_static).then_some(this), &r.descriptor, args.to_vec());
        let same = r.class == cf.this_class && inner;
        let returned = self.run(owner, m, locals, same);
        self.depth -= 1;
        let returned = returned?;
        Ok((self.out.len() > before).then(|| returned.unwrap_or(V::Unknown)))
    }

    /// A whole number, wherever the code takes it from.
    fn number(&self, v: &V) -> Option<f64> {
        match v {
            V::Int(n) => Some(*n as f64),
            V::Float(x) => Some(*x),
            V::Static { class, name } => {
                let cf = load_class(self.jar, class).ok()?;
                let constant = cf.fields.iter().find(|f| f.name == *name)?.constant_value;
                match constant.and_then(|i| cf.constant(i).ok()) {
                    Some(Constant::Integer(v)) => Some(f64::from(*v)),
                    Some(Constant::Long(v)) => Some(*v as f64),
                    Some(Constant::Float(v)) => Some(f64::from(*v)),
                    Some(Constant::Double(v)) => Some(*v),
                    _ => match pz_classfile::static_value(self.jar, class, name).ok()?? {
                        pz_classfile::Value::Int(n) => Some(n as f64),
                        pz_classfile::Value::Float(x) => Some(x),
                        _ => None,
                    },
                }
            }
            V::Call { name, args, .. } => match (name.as_str(), &args[..]) {
                // `Enum.CONSTANT.ordinal()`.
                ("ordinal", [V::Static { class, name }]) => {
                    let all = pz_classfile::enum_constants(self.jar, class).ok()?;
                    all.iter().position(|c| c == name).map(|i| i as f64)
                }
                // A boxed or a plain number, handed over as it is.
                ("valueOf" | "intValue" | "doubleValue" | "floatValue", [one]) => self.number(one),
                _ => None,
            },
            _ => None,
        }
    }

    /// `Enum.values().length`.
    fn length_of(&self, v: &V) -> V {
        match v {
            V::Call { class, name, .. } if name == "values" => pz_classfile::enum_constants(self.jar, class)
                .map_or(V::Unknown, |all| V::Int(all.len() as i64)),
            _ => V::Unknown,
        }
    }

    fn arithmetic(&self, op: u8, a: &V, b: &V) -> V {
        let whole = matches!((op - 0x60) % 4, 0 | 1);
        let (Some(a), Some(b)) = (self.number(a), self.number(b)) else { return V::Unknown };
        let r = match (op - 0x60) / 4 {
            0 => a + b,
            1 => a - b,
            2 => a * b,
            3 if whole && b != 0.0 => (a / b).trunc(),
            3 if !whole => a / b,
            4 if b != 0.0 => a % b,
            _ => return V::Unknown,
        };
        if whole {
            V::Int(r as i64)
        } else {
            V::Float(r)
        }
    }

    /// One option, from what its factory method receives.
    fn option(&mut self, factory: &str, args: &[V]) -> V {
        let int = |r: &Self, i: usize| args.get(i).and_then(|v| r.number(v)).map(|x| x as i32);
        let real = |r: &Self, i: usize| args.get(i).and_then(|v| r.number(v));
        let Some(V::Str(name)) = args.first() else {
            self.problems.push(format!("{factory}{args:?}"));
            return V::Unknown;
        };
        let kind = match factory {
            "newBooleanOption" => int(self, 1).map(|d| OptionKind::Boolean { default: d != 0 }),
            "newIntegerOption" => (|| {
                Some(OptionKind::Integer {
                    min: int(self, 1)?,
                    max: int(self, 2)?,
                    default: int(self, 3)?,
                })
            })(),
            "newDoubleOption" => (|| {
                Some(OptionKind::Double {
                    min: real(self, 1)?,
                    max: real(self, 2)?,
                    default: real(self, 3)?,
                })
            })(),
            "newEnumOption" => match (args.get(1), args.get(2)) {
                (Some(V::Class(class)), Some(V::Static { name: default, .. })) => {
                    pz_classfile::enum_constants(self.jar, class).ok().map(|constants| OptionKind::StrongEnum {
                        constants,
                        default: default.clone(),
                    })
                }
                _ => (|| {
                    Some(OptionKind::Enum {
                        num_values: int(self, 1)?,
                        default: int(self, 2)?,
                    })
                })(),
            },
            _ => match (args.get(1), int(self, 2)) {
                (Some(V::Str(default)), Some(max_length)) => Some(OptionKind::String {
                    default: default.clone(),
                    max_length,
                }),
                _ => None,
            },
        };
        // One read wrong must not stop the game when it is made.
        let sane = |kind: &OptionKind| match kind {
            OptionKind::Integer { min, max, default } => min <= default && default <= max,
            OptionKind::Double { min, max, default } => min <= default && default <= max,
            OptionKind::Enum { num_values, default } => (1..=*num_values).contains(default),
            _ => true,
        };
        let Some(kind) = kind.filter(sane) else {
            self.problems.push(format!("{factory}{args:?}"));
            return V::Unknown;
        };
        self.out.push(OptionDef {
            name: name.clone(),
            kind,
            translation: None,
            value_translation: None,
        });
        V::Opt(self.out.len() - 1)
    }

    fn call(&mut self, recv: &V, class: &str, name: &str, args: &[V]) -> Result<V> {
        let s = |v: &V| match v {
            V::Str(s) => Some(s.clone()),
            _ => None,
        };
        if class == SANDBOX_CLASS && FACTORIES.contains(&name) {
            return Ok(self.option(name, args));
        }
        if let V::Ctor(idx) = recv {
            // `option.getName()`: the option name is the first argument.
            if name == "getName" {
                return Ok(self.ctors[*idx].1.first().cloned().unwrap_or(V::Unknown));
            }
        }
        if class == "java/util/ArrayList" && name == "remove" {
            if let Some(V::Str(s)) = args.first() {
                self.removals.push(s.clone());
            }
        }
        if let V::Opt(idx) = recv {
            match name {
                "setTranslation" => self.out[*idx].translation = args.first().and_then(s),
                "setValueTranslation" => {
                    self.out[*idx].value_translation = args.first().and_then(s)
                }
                _ => {}
            }
            return Ok(V::Opt(*idx));
        }
        let mut all = Vec::with_capacity(args.len() + 1);
        if !matches!(recv, V::Unknown) {
            all.push(recv.clone());
        }
        all.extend_from_slice(args);
        Ok(V::Call {
            class: class.to_string(),
            name: name.to_string(),
            args: all,
        })
    }
}

/// What [`scan`] found.
#[derive(Clone, Debug, Default)]
pub struct Scan {
    pub options: Vec<OptionDef>,
    /// The calls that declare an option in a way this module does not
    /// understand, as they were read.
    pub problems: Vec<String>,
}

/// The built-in options and what could not be read of them.
pub fn scan(jar: &Jar) -> Result<Scan> {
    let cf = load_class(jar, SANDBOX_CLASS)?;
    let mut r = Reader::new(jar, None);
    r.run_init(&cf, false)?;
    Ok(Scan { options: r.out, problems: r.problems })
}

/// The built-in options of `zombie.SandboxOptions`, in the order the
/// original's constructor adds them.
pub fn builtin_options(jar: &Jar) -> Result<Vec<OptionDef>> {
    Ok(scan(jar)?.options)
}

/// Every `new <C>(this, args...)` that `class.<init>` performs for a class
/// `C` whose name starts with `prefix`, in execution order, with the
/// arguments after `this` (how `ServerOptions` declares its options).
pub fn ctor_calls(jar: &Jar, class: &str, prefix: &str) -> Result<CtorScan> {
    let cf = load_class(jar, class)?;
    let mut r = Reader::new(jar, Some(prefix.to_string()));
    r.run_init(&cf, false)?;
    Ok(CtorScan {
        calls: r.ctors,
        list_removals: r.removals,
    })
}

/// What [`ctor_calls`] found in a constructor.
#[derive(Clone, Debug, Default)]
pub struct CtorScan {
    /// `(class, arguments after this)` for each recorded `new`.
    pub calls: Vec<(String, Vec<Arg>)>,
    /// Strings passed to `ArrayList.remove`, in order (option names when the
    /// constructor removes `this.option.getName()`).
    pub list_removals: Vec<String>,
}
