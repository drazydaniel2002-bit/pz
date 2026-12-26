//! What Lua gets when it asks for a Java method this engine does not have
//! yet. The installed game says whether the method exists and what it
//! returns, so a menu that calls it goes on with a neutral answer (`false`,
//! 0, an empty text, an empty list, `nil`) in place of an error that would
//! take the whole menu down. The first call of each one is written to the
//! log, which is how the missing ones are found. The constants of the enums
//! are the installed game's too: a build that adds one has it here.
//!
//! Nothing of the game is kept here: the names are read from the user's
//! `projectzomboid.jar` when they are asked for.

use std::cell::RefCell;
use std::collections::{BTreeSet, HashMap};
use std::rc::Rc;

use pz_classfile::class::{Constant, ACC_ENUM, ACC_FINAL, ACC_PUBLIC, ACC_STATIC, ACC_SYNTHETIC};
use pz_classfile::Jar;
use pz_kahlua::{LuaResult, NativeCall, NativeFunction, TableRef, Thread, Value};

use crate::expose::{enum_value, JavaEnum};

/// `LuaManager.GlobalObject`: its static methods are the global functions.
const GLOBALS: &str = "zombie.Lua.LuaManager$GlobalObject";
/// The one that gives Lua its classes.
const EXPOSER: &str = "zombie/Lua/LuaManager$Exposer";

thread_local! {
    /// The stand-ins Lua has called, as `Class.method`.
    static CALLED: RefCell<BTreeSet<String>> = const { RefCell::new(BTreeSet::new()) };
}

/// The missing methods called so far.
pub fn called() -> Vec<String> {
    CALLED.with(|c| c.borrow().iter().cloned().collect())
}

/// What a method answers when it is not there, by its Java return type.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Answer {
    Nothing,
    False,
    Zero,
    Text,
    List,
    Table,
    Nil,
}

impl Answer {
    fn of(descriptor: &str) -> Answer {
        match descriptor.rsplit(')').next().unwrap_or("") {
            "V" => Answer::Nothing,
            "Z" | "Ljava/lang/Boolean;" => Answer::False,
            "B" | "S" | "I" | "J" | "F" | "D" => Answer::Zero,
            "Ljava/lang/String;" => Answer::Text,
            "Ljava/util/ArrayList;" | "Ljava/util/List;" | "Ljava/util/Collection;" => Answer::List,
            "Lse/krka/kahlua/vm/KahluaTable;" => Answer::Table,
            _ => Answer::Nil,
        }
    }

    fn push(self, c: &mut NativeCall<'_>) -> usize {
        match self {
            Answer::Nothing => 0,
            Answer::False => c.push(false),
            Answer::Zero => c.push(0),
            Answer::Text => c.push(""),
            Answer::List => c.push(crate::bind_java_util::list_value(Vec::new())),
            Answer::Table => c.push(TableRef::new()),
            Answer::Nil => c.push(Value::Nil),
        }
    }
}

fn stand_in(class: &str, method: &str, answer: Answer) -> Value {
    let name = format!("{}.{method}", crate::expose::simple_name(class));
    Value::Native(NativeFunction::new(method, move |c| {
        if CALLED.with(|s| s.borrow_mut().insert(name.clone())) {
            (c.thread.log)(&format!("Cuarentena: Lua ha llamado a {name}, que aun no esta hecho"));
        }
        Ok(answer.push(c))
    }))
}

/// The public members of one Java class, its parents' included.
#[derive(Default)]
struct Members {
    methods: HashMap<String, Value>,
    statics: HashMap<String, Value>,
}

struct Game {
    jar: Jar,
    classes: HashMap<String, Rc<Members>>,
}

impl Game {
    /// The classes `LuaManager.Exposer` names, which are those it exposes.
    fn exposed_by_the_game(&self) -> Vec<String> {
        let Ok(file) = pz_classfile::load_class(&self.jar, EXPOSER) else { return Vec::new() };
        file.pool
            .iter()
            .filter_map(|c| match c {
                Constant::Class(i) => file.utf8(*i).ok(),
                _ => None,
            })
            .filter(|name| name.starts_with("zombie/") && (!name.starts_with("zombie/Lua/") || self.is_enum(name)))
            .map(|name| name.replace('/', "."))
            .collect()
    }

    fn is_enum(&self, path: &str) -> bool {
        pz_classfile::load_class(&self.jar, path).is_ok_and(|f| f.access & ACC_ENUM != 0)
    }

    fn members(&mut self, class: &str) -> Rc<Members> {
        if let Some(m) = self.classes.get(class) {
            return m.clone();
        }
        let mut out = Members::default();
        let mut todo = vec![class.replace('.', "/")];
        let mut seen = 0;
        while let Some(name) = todo.pop() {
            seen += 1;
            if seen > 64 {
                break;
            }
            // Classes of Java itself are not in the game's jar.
            let Ok(file) = pz_classfile::load_class(&self.jar, &name) else { continue };
            for m in &file.methods {
                if m.access & ACC_PUBLIC == 0 || m.access & ACC_SYNTHETIC != 0 || m.name == "<clinit>" {
                    continue;
                }
                if m.name == "<init>" {
                    if seen == 1 {
                        out.statics.entry("new".into()).or_insert_with(|| stand_in(class, "new", Answer::Nil));
                    }
                    continue;
                }
                let group = if m.access & ACC_STATIC == 0 { &mut out.methods } else { &mut out.statics };
                if !group.contains_key(&m.name) {
                    group.insert(m.name.clone(), stand_in(class, &m.name, Answer::of(&m.descriptor)));
                }
            }
            // An enum's constants, those a newer build added included.
            if seen == 1 && file.access & ACC_ENUM != 0 {
                add_constants(class, &file.enum_constants(), &mut out.statics);
            }
            // Constants the compiler wrote into the class.
            let constant = ACC_PUBLIC | ACC_STATIC | ACC_FINAL;
            for f in file.fields.iter().filter(|f| f.access & constant == constant) {
                let value = match f.constant_value.and_then(|i| file.constant(i).ok()) {
                    Some(Constant::Integer(v)) if f.descriptor == "Z" => Value::Bool(*v != 0),
                    Some(Constant::Integer(v)) => Value::Num(f64::from(*v)),
                    Some(Constant::Long(v)) => Value::Num(*v as f64),
                    Some(Constant::Float(v)) => Value::Num(f64::from(*v)),
                    Some(Constant::Double(v)) => Value::Num(*v),
                    Some(Constant::String(i)) => file.utf8(*i).map_or(Value::Nil, Value::str),
                    _ => continue,
                };
                out.statics.entry(f.name.clone()).or_insert(value);
            }
            todo.extend(file.interfaces.iter().cloned());
            todo.extend(file.super_class.clone());
        }
        let out = Rc::new(out);
        self.classes.insert(class.to_string(), out.clone());
        out
    }
}

/// `class`'s constants, `values()` and `valueOf(name)`. The constants the
/// engine has are the engine's own.
fn add_constants(class: &str, names: &[&str], statics: &mut HashMap<String, Value>) {
    let leak = |s: &str| &*Box::leak(s.to_string().into_boxed_str());
    let class = leak(class);
    let constant = |(ordinal, name): (usize, &&str)| match enum_value(class, name) {
        Value::Nil => Value::Object(Rc::new(JavaEnum { class, name: leak(name), ordinal: ordinal as i32 })),
        ours => ours,
    };
    let all: Rc<Vec<(String, Value)>> =
        Rc::new(names.iter().enumerate().map(|c| (c.1.to_string(), constant(c))).collect());
    statics.extend(all.iter().cloned());
    let values = all.clone();
    statics.insert("values".into(), Value::Native(NativeFunction::new("values", move |c| {
        let list = TableRef::new();
        for (i, (_, v)) in values.iter().enumerate() {
            list.set_int(i as i64 + 1, v.clone());
        }
        Ok(c.push(list))
    })));
    statics.insert("valueOf".into(), Value::Native(NativeFunction::new("valueOf", move |c| {
        let name = c.arg(0);
        let found = all.iter().find(|(n, _)| matches!(&name, Value::Str(s) if **s == **n));
        Ok(c.push(found.map_or(Value::Nil, |(_, v)| v.clone())))
    })));
}

fn index_class(game: &RefCell<Game>, c: &mut NativeCall<'_>) -> LuaResult<usize> {
    let (Value::Table(class), Value::Str(key)) = (c.arg(0), c.arg(1)) else { return Ok(c.push(Value::Nil)) };
    let Value::Str(name) = class.get_own(&Value::str("class")) else { return Ok(c.push(Value::Nil)) };
    let found = game.borrow_mut().members(&name).statics.get(&*key).cloned();
    Ok(c.push(found.unwrap_or(Value::Nil)))
}

/// The table Lua sees as the class, made as Kahlua does when it is not there.
fn class_table(env: &TableRef, class: &str) -> TableRef {
    let mut at = env.clone();
    for part in class.split(['.', '$']) {
        at = match at.get_own(&Value::str(part)) {
            Value::Table(next) => next,
            _ => {
                let next = TableRef::new();
                at.set_str(part, next.clone());
                next
            }
        };
    }
    if at.get_own(&Value::str("class")).is_nil() {
        at.set_str("class", Value::str(class));
        let simple = crate::expose::simple_name(class);
        if env.get_own(&Value::str(simple)).is_nil() {
            env.set_str(simple, at.clone());
        }
    }
    at
}

/// Fills what is missing of the classes and the globals exposed so far.
pub fn install(thread: &mut Thread, jar: Jar) {
    // The screens go on without what this engine does not have; the engine
    // turns the first off while the game is being played.
    thread.forgive.on = true;
    thread.forgive.name_missing = true;
    let game = Rc::new(RefCell::new(Game { jar, classes: HashMap::new() }));

    let globals = game.borrow_mut().members(GLOBALS);
    let env = thread.globals().clone();
    for (name, value) in &globals.statics {
        if value.is_function() && env.get_own(&Value::str(name)).is_nil() {
            env.set_str(name, value.clone());
        }
    }

    let known = crate::expose::exposed_classes();
    let mut classes = known.clone();
    classes.extend(game.borrow().exposed_by_the_game().into_iter().filter(|c| !known.contains(c)));

    let meta = TableRef::new();
    let of = game.clone();
    meta.set_str("__index", Value::Native(NativeFunction::new("__index", move |c| index_class(&of, c))));
    for class in classes {
        let at = class_table(&env, &class);
        if at.metatable().is_none() {
            at.set_metatable(Some(meta.clone()));
        }
    }

    thread.on_missing_member = Some(Box::new(move |class, key| {
        game.borrow_mut().members(class).methods.get(key).cloned()
    }));
}

#[cfg(test)]
mod tests;
