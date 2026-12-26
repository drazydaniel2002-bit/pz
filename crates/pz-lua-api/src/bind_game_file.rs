//! Build 42.23's files for Lua: `zombie.Lua.GameFile`, the fixed list of
//! files the game's own Lua keeps in `<user folder>/Lua` (keys, saved
//! outfits, window layout...), and `zombie.Lua.ModStorage`, a folder for
//! each mod (`getModStorage()`).
//!
//! The list and the names of the files are read from the installed
//! `projectzomboid.jar`; an older game has neither class, and nothing uses
//! them there.

use std::any::Any;
use std::cell::RefCell;
use std::path::{Component, Path, PathBuf};
use std::rc::Rc;

use pz_classfile::{Jar, Value as ClassValue};
use pz_fs::GameFs;
use pz_kahlua::value::LuaObject;
use pz_kahlua::{LuaResult, Thread, Value};

use crate::bind_java_util::list_value;
use crate::bind_misc::{lua_cache_dir, reader_value, split_lines, writer_value};
use crate::expose::{expose_class, expose_enum, global, str_arg, with_this, JavaEnum};

pub const GAME_FILE: &str = "zombie.Lua.GameFile";
const GAME_FILE_PATH: &str = "zombie/Lua/GameFile";
pub const MOD_STORAGE: &str = "zombie.Lua.ModStorage";

/// Files whose name in earlier builds was not their constant's.
const KNOWN: [(&str, &str); 4] = [
    ("SAVED_OUTFITS", "saved_outfits.txt"),
    ("SAVED_BUILDS", "saved_builds.txt"),
    ("MOD_OPTIONS", "modOptions.ini"),
    ("KEYS_B42", "keysB42.ini"),
];

/// A constant and the file it stands for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GameFile {
    pub constant: String,
    pub file: String,
}

fn file_for(constant: &str, args: &[ClassValue]) -> String {
    // The arguments start with the constant's own name and its number.
    let texts = args.iter().skip(1).filter_map(ClassValue::as_str).filter(|s| is_plain(s));
    let named = texts.clone().find(|s| s.contains('.')).or_else(|| texts.clone().next());
    named.map(str::to_string).unwrap_or_else(|| {
        KNOWN
            .iter()
            .find(|(c, _)| *c == constant)
            .map_or_else(|| format!("{}.ini", constant.to_lowercase()), |(_, f)| f.to_string())
    })
}

/// A relative path that stays inside the folder it is joined to.
fn is_plain(name: &str) -> bool {
    !name.is_empty()
        && !name.contains(':')
        && Path::new(&name.replace('\\', "/")).components().all(|c| matches!(c, Component::Normal(_)))
}

/// The constants in `values()` order; none in a game without the class.
pub fn read(jar: &Jar) -> Vec<GameFile> {
    let Ok(names) = pz_classfile::enum_constants(jar, GAME_FILE_PATH) else { return Vec::new() };
    let built = pz_classfile::self_constructed_constants(jar, GAME_FILE_PATH).unwrap_or_default();
    names
        .into_iter()
        .map(|constant| {
            let args = built.iter().find(|(f, _)| *f == constant).map_or(&[][..], |(_, a)| a.as_slice());
            GameFile { file: file_for(&constant, args), constant }
        })
        .collect()
}

/// `zombie.Lua.ModStorage`: the folder of one mod.
struct ModStorage {
    dir: PathBuf,
}

impl LuaObject for ModStorage {
    fn class_name(&self) -> &str {
        MOD_STORAGE
    }
    fn as_any(&self) -> &dyn Any {
        self
    }
}

impl ModStorage {
    fn file(&self, name: Option<Rc<str>>) -> Option<PathBuf> {
        let name = name?;
        is_plain(&name).then(|| self.dir.join(name.replace('\\', "/")))
    }
}

/// Only what is a folder name on every system: letters, digits, and single
/// dashes, dots or underscores between them.
fn names_a_folder(id: &str) -> bool {
    !id.is_empty()
        && id.split(['-', '.', '_']).all(|part| !part.is_empty() && part.bytes().all(|b| b.is_ascii_alphanumeric()))
}

fn mod_storage(fs: &GameFs, id: &str) -> Value {
    if !names_a_folder(id) {
        return Value::Nil;
    }
    Value::Object(Rc::new(ModStorage { dir: Path::new(&lua_cache_dir(fs)).join("ModStorage").join(id) }))
}

/// The active mod whose Lua file is running, if it is one of a mod.
fn calling_mod(thread: &Thread, fs: &GameFs) -> Option<String> {
    let unix = |s: &str| s.replace('\\', "/").to_lowercase();
    let file = unix(&thread.running_file()?);
    fs.mod_ids()
        .iter()
        .find(|id| fs.mod_dir(id).is_some_and(|dir| file.starts_with(&format!("{}/", unix(dir).trim_end_matches('/')))))
        .cloned()
}

pub fn register(thread: &mut Thread, fs: Rc<RefCell<GameFs>>, files: &[GameFile]) {
    if !files.is_empty() {
        register_game_files(thread, fs.clone(), files);
    }
    let b = expose_class(thread, MOD_STORAGE, None);
    b.method("exists", |c| {
        let name = str_arg(c, 1);
        let there = with_this::<ModStorage, _>(c, |s| s.file(name).is_some_and(|f| f.exists()))?;
        Ok(c.push(there))
    });
    b.method("delete", |c| {
        let name = str_arg(c, 1);
        let gone = with_this::<ModStorage, _>(c, |s| s.file(name).is_some_and(|f| std::fs::remove_file(f).is_ok()))?;
        Ok(c.push(gone))
    });
    b.method("list", |c| {
        let name = str_arg(c, 1);
        let mut names = with_this::<ModStorage, _>(c, |s| {
            let dir = name.filter(|n| !n.is_empty()).map_or_else(|| Some(s.dir.clone()), |n| s.file(Some(n)));
            let entries = dir.and_then(|d| std::fs::read_dir(d).ok()).into_iter().flatten().flatten();
            entries.map(|e| e.file_name().to_string_lossy().into_owned()).collect::<Vec<_>>()
        })?;
        names.sort();
        Ok(c.push(list_value(names.into_iter().map(Value::from).collect())))
    });
    b.method("reader", |c| {
        let name = str_arg(c, 1);
        let text = with_this::<ModStorage, _>(c, |s| s.file(name).and_then(|f| std::fs::read(f).ok()))?;
        Ok(c.push(text.map_or(Value::Nil, |t| reader_value(&String::from_utf8_lossy(&t)))))
    });
    for (method, append) in [("writer", false), ("appender", true)] {
        b.method(method, move |c| {
            let name = str_arg(c, 1);
            let file = with_this::<ModStorage, _>(c, |s| s.file(name))?;
            Ok(c.push(file.and_then(|f| writer_value(&f, append)).unwrap_or(Value::Nil)))
        });
    }
    let of = fs.clone();
    global(thread, "getCallingModId", move |c| {
        let id = calling_mod(c.thread, &of.borrow());
        Ok(c.push(id.map_or(Value::Nil, Value::from)))
    });
    // `getModFileReader(modId, filename)`: a file of the mod's own `common`
    // folder; without a mod, one of the local mods folder.
    let of = fs.clone();
    global(thread, "getModFileReader", move |c| {
        let name = str_arg(c, 1).filter(|n| is_plain(n)).map(|n| n.replace('\\', "/"));
        let fs = of.borrow();
        let folder = match str_arg(c, 0) {
            Some(id) => fs.mod_dir(&id).map(|dir| Path::new(dir).join("common")),
            None => Some(fs.cache_dir().join("mods")),
        };
        let text = folder.zip(name).and_then(|(dir, name)| std::fs::read(dir.join(name)).ok());
        drop(fs);
        Ok(c.push(text.map_or(Value::Nil, |t| reader_value(&String::from_utf8_lossy(&t)))))
    });
    let of = fs.clone();
    global(thread, "getModStorage", move |c| {
        let id = str_arg(c, 0).map(|s| s.to_string()).or_else(|| calling_mod(c.thread, &of.borrow()));
        let storage = id.map_or(Value::Nil, |id| mod_storage(&of.borrow(), &id));
        Ok(c.push(storage))
    });
}

fn register_game_files(thread: &mut Thread, fs: Rc<RefCell<GameFs>>, files: &[GameFile]) {
    let leak = |s: &str| &*Box::leak(s.to_string().into_boxed_str());
    let names: Vec<&'static str> = files.iter().map(|f| leak(&f.constant)).collect();
    let b = expose_enum(thread, GAME_FILE, &names);
    let paths: Rc<Vec<String>> = Rc::new(files.iter().map(|f| f.file.clone()).collect());
    let path = move |c: &pz_kahlua::NativeCall<'_>| -> LuaResult<PathBuf> {
        let i = with_this::<JavaEnum, _>(c, |e| e.ordinal)?;
        let name = paths.get(i as usize).cloned().unwrap_or_default();
        Ok(Path::new(&lua_cache_dir(&fs.borrow())).join(name.replace('\\', "/")))
    };
    let of = path.clone();
    b.method("exists", move |c| {
        let there = of(c)?.is_file();
        Ok(c.push(there))
    });
    let of = path.clone();
    b.method("lines", move |c| {
        let text = std::fs::read(of(c)?).unwrap_or_default();
        let lines = split_lines(&String::from_utf8_lossy(&text));
        Ok(c.push(list_value(lines.into_iter().map(Value::from).collect())))
    });
    b.method("writer", move |c| {
        let file = path(c)?;
        Ok(c.push(writer_value(&file, false).unwrap_or(Value::Nil)))
    });
}

#[cfg(test)]
mod tests;
