//! The `KeybindId` constants the installed game has and
//! [`KEYBIND_IDS`](super::KEYBIND_IDS) has not: each build adds keys, and
//! `keyBinding.lua` stops at the first constant that is not there, which
//! leaves the game without any key and without its main menu.

use std::rc::Rc;

use pz_classfile::{Jar, Value as ClassValue};
use pz_kahlua::{Thread, Value};

use super::{KeybindId, KEYBIND_IDS, KEYBIND_ID_CLASS};
use crate::expose::expose_class;

const PATH: &str = "zombie/input/KeybindId";

/// The texts given to what builds a constant, in order.
fn texts(value: &ClassValue, out: &mut Vec<String>) {
    match value {
        ClassValue::Str(s) => out.push(s.clone()),
        ClassValue::New { args, .. } | ClassValue::Call { args, .. } => args.iter().for_each(|a| texts(a, out)),
        _ => {}
    }
}

/// `CHAMBER_ROUND` as an id: `Chamber Round`.
fn guess(constant: &str) -> String {
    let word = |w: &str| {
        let mut letters = w.chars();
        letters.next().map_or_else(String::new, |c| c.to_string() + &letters.as_str().to_lowercase())
    };
    constant.split('_').map(word).collect::<Vec<_>>().join(" ")
}

/// The constants of `jar` that are not among the known ones, with their id.
pub fn missing(jar: &Jar) -> Vec<(String, String)> {
    let Ok(class) = pz_classfile::load_class(jar, PATH) else { return Vec::new() };
    let known = |constant: &str| KEYBIND_IDS.iter().find(|(c, _)| *c == constant).map(|(_, id)| *id);
    let built: Vec<(String, Vec<String>)> = pz_classfile::static_inits(&class)
        .unwrap_or_default()
        .into_iter()
        .filter(|i| i.class == PATH)
        .map(|i| {
            let mut found = Vec::new();
            texts(&i.value, &mut found);
            (i.field, found)
        })
        .collect();
    // Which of the texts is the id: the one that is for the known constants.
    let right = |at: usize| built.iter().filter(|(c, t)| t.get(at).is_some_and(|t| known(c) == Some(t))).count();
    let at = (0..4).max_by_key(|at| (right(*at), 4 - at)).unwrap_or(0);
    class
        .static_fields_of_type(&format!("L{PATH};"))
        .into_iter()
        .filter(|c| known(c).is_none())
        .map(|c| {
            let id = built.iter().find(|(f, _)| f == c).and_then(|(_, t)| t.get(at).cloned());
            (c.to_string(), id.unwrap_or_else(|| guess(c)))
        })
        .collect()
}

/// Gives Lua the constants of [`missing`].
pub fn register(thread: &mut Thread, jar: &Jar) {
    let more = missing(jar);
    if more.is_empty() {
        return;
    }
    let class = expose_class(thread, KEYBIND_ID_CLASS, None);
    for (constant, id) in more {
        class.field(&constant, Value::Object(Rc::new(KeybindId { id })));
    }
}
