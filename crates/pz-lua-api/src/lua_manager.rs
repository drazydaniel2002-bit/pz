//! `zombie.Lua.LuaManager`: environment setup, file loading order and
//! `require`.

use crate::events::{EventManager, EVENT_NAMES, HOOK_NAMES};
use pz_fs::GameFs;
use pz_kahlua::gc::{traceable, TracePayload, TraceVisitor};
use pz_kahlua::vm::LuaClosure;
use pz_kahlua::{stdlib, LuaError, LuaResult, NativeCall, NativeFunction, TableRef, Thread, Value};
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

/// Script loading state shared with the `require` global.
#[derive(Default)]
pub struct Loader {
    /// `LuaManager.paths`: `media/lua/<sub>/` roots searched by `require`.
    pub paths: Vec<String>,
    loaded: HashSet<String>,
    loading: HashSet<String>,
    loaded_return: HashMap<String, Value>,
    pub errors: Vec<String>,
}

impl Loader {
    /// `LuaManager.loaded.remove(path)`: the next `run_lua` runs it again.
    pub fn forget(&mut self, path: &str) {
        self.loaded.remove(&path.replace('\\', "/"));
    }
}

impl TracePayload for Loader {
    fn trace(&self, visitor: &mut TraceVisitor) {
        for value in self.loaded_return.values() {
            visitor.value(value);
        }
    }

    fn detach(&mut self) -> Option<Box<dyn std::any::Any>> {
        Some(Box::new(std::mem::take(&mut self.loaded_return)))
    }
}

struct LoaderCapture {
    loader: Rc<RefCell<Loader>>,
    // GameFs contains no Lua slots. Keep its real strong runtime ownership;
    // it is intentionally outside the traced Lua/host graph.
    fs: Rc<RefCell<GameFs>>,
}

impl TracePayload for LoaderCapture {
    fn trace(&self, visitor: &mut TraceVisitor) {
        visitor.owner(&self.loader);
    }
}

fn require_script(capture: &RefCell<LoaderCapture>, c: &mut NativeCall<'_>) -> LuaResult<usize> {
    let f = pz_kahlua::stdlib::string_arg(c, 1, "require")?;
    let mut name = f.to_string();
    if !name.ends_with(".lua") {
        name.push_str(".lua");
    }
    let (loader, fs) = {
        let capture = capture.borrow();
        (capture.loader.clone(), capture.fs.clone())
    };
    let paths = loader.borrow().paths.clone();
    for rel in paths {
        let found = fs.borrow().resolve(&format!("{rel}{name}"));
        if let Some(abs) = found {
            let abs = abs.to_string_lossy().replace('\\', "/");
            let r = run_lua(c.thread, &loader, &abs);
            return Ok(c.push(r));
        }
    }
    (c.thread.out)(&format!("require(\"{f}\") failed"));
    Ok(c.push(Value::Nil))
}

fn reload_script(capture: &RefCell<LoaderCapture>, c: &mut NativeCall<'_>) -> LuaResult<usize> {
    let f = pz_kahlua::stdlib::string_arg(c, 1, "reloadLuaFile")?.to_string();
    if f.contains("..") {
        (c.thread.log)("relative paths not allowed");
        return Ok(c.push(Value::Nil));
    }
    let (loader, fs) = {
        let capture = capture.borrow();
        (capture.loader.clone(), capture.fs.clone())
    };
    let abs = {
        let fs = fs.borrow();
        if !fs.validate_prefix(&f) {
            return Err(LuaError::Runtime {
                message: format!("Invalid prefix found for: {f}"),
                class: "java.lang.IllegalArgumentException",
            });
        }
        let rel = f.replace('\\', "/");
        match fs.resolve(&rel) {
            Some(p) => p.to_string_lossy().replace('\\', "/"),
            None => rel,
        }
    };
    loader.borrow_mut().forget(&abs);
    let r = run_lua(c.thread, &loader, &abs);
    Ok(c.push(r))
}

pub struct LuaManager {
    pub thread: Thread,
    /// `ZomboidFileSystem.instance`. Never hold a borrow across a Lua call.
    pub fs: Rc<RefCell<GameFs>>,
    pub events: EventManager,
    pub hooks: EventManager,
    pub loader: Rc<RefCell<Loader>>,
}

impl LuaManager {
    /// `LuaManager.init()`: fresh environment, Kahlua stdlib (including the
    /// game's `stdlib.lua`), events, hooks and the exposed game API.
    pub fn init(fs: Rc<RefCell<GameFs>>) -> Result<Self, LuaError> {
        let env = TableRef::new();
        let mut thread = Thread::new(env.clone());
        let stdlib_path = fs.borrow().resolve("stdlib.lua");
        let stdlib_src = stdlib_path.and_then(|p| std::fs::read(p).ok());
        let stdlib_src = stdlib_src.map(|b| String::from_utf8_lossy(&b).into_owned());
        crate::bind_debug::route_errors(&mut thread);
        stdlib::install(&mut thread, stdlib_src.as_deref())?;
        // The names the install's jar registers; the built-in lists when
        // there is no jar (unit tests, a bare media folder).
        let jar = pz_classfile::Jar::open(fs.borrow().base.join("projectzomboid.jar"));
        let (event_names, hook_names) = match jar.and_then(|j| crate::events::names_from_jar(&j)) {
            Ok(names) => names,
            Err(_) => (
                EVENT_NAMES.iter().map(|s| s.to_string()).collect(),
                HOOK_NAMES.iter().map(|s| s.to_string()).collect(),
            ),
        };
        let event_names: Vec<&str> = event_names.iter().map(String::as_str).collect();
        let hook_names: Vec<&str> = hook_names.iter().map(String::as_str).collect();
        let events = EventManager::register(&env, "Events", &event_names);
        let hooks = EventManager::register(&env, "Hook", &hook_names);
        crate::contextual_action::install_hooks(hooks.clone());
        let loader = traceable(Loader::default());
        let mgr = LuaManager {
            thread,
            fs,
            events,
            hooks,
            loader,
        };
        mgr.register_require();
        mgr.register_reload_lua_file();
        let mut mgr = mgr;
        crate::register_all(&mut mgr);
        Ok(mgr)
    }

    fn register_require(&self) {
        self.thread.globals().set_str(
            "require",
            Value::Native(NativeFunction::new_traced_capture(
                "require", LoaderCapture { loader: self.loader.clone(), fs: self.fs.clone() }, require_script,
            )),
        );
    }

    /// `reloadLuaFile(filename)`: run a file again (dropped from `loaded`
    /// first). A path with `..` is refused (`nil`); one outside the
    /// install, the user folder and the mods is an error
    /// (`validatePrefix`). The file is opened through
    /// `ZomboidFileSystem.getString`, as `RunLuaInternal` does.
    fn register_reload_lua_file(&self) {
        self.thread.globals().set_str(
            "reloadLuaFile",
            Value::Native(NativeFunction::new_traced_capture(
                "reloadLuaFile", LoaderCapture { loader: self.loader.clone(), fs: self.fs.clone() }, reload_script,
            )),
        );
    }

    /// `LoadDirBase(sub)`: run every Lua file of `media/lua/<sub>` in
    /// case-insensitive path order, then each loaded mod's files.
    pub fn load_dir_base(&mut self, sub: &str) {
        let rel = format!("media/lua/{sub}/");
        {
            let mut l = self.loader.borrow_mut();
            if !l.paths.contains(&rel) {
                l.paths.push(rel);
            }
        }
        let files = self.fs.borrow().lua_files(sub);
        let mut done = HashSet::new();
        for f in files {
            if !done.insert(f.clone()) {
                continue;
            }
            let abs = self.fs.borrow().absolute_path(&f).map(std::path::PathBuf::from);
            let Some(abs) = abs else {
                self.loader.borrow_mut().errors.push(format!("couldn't find \"{f}\""));
                continue;
            };
            let abs = abs.to_string_lossy().replace('\\', "/");
            run_lua(&mut self.thread, &self.loader, &abs);
        }
    }

    /// `LoadDirBase()`: shared then client.
    pub fn load_all_client(&mut self) {
        self.load_dir_base("shared");
        self.load_dir_base("client");
    }

    pub fn trigger_event(&mut self, name: &str, params: &[Value]) -> bool {
        let ev = self.events.clone();
        ev.trigger(&mut self.thread, name, params)
    }

    /// `LuaHookManager.TriggerHook(name, params...)`: the `Hook.<name>`
    /// callbacks, as `Event.trigger` runs them.
    pub fn trigger_hook(&mut self, name: &str, params: &[Value]) -> bool {
        let hooks = self.hooks.clone();
        hooks.trigger(&mut self.thread, name, params)
    }
}

/// `RunLua(filename)`: compile and run once; later calls return the cached
/// first return value.
pub fn run_lua(thread: &mut Thread, loader: &Rc<RefCell<Loader>>, filename: &str) -> Value {
    let filename = filename.replace('\\', "/");
    {
        let l = loader.borrow();
        if l.loading.contains(&filename) {
            drop(l);
            (thread.out)(&format!("recursive require(): {filename}"));
            return Value::Nil;
        }
        if l.loaded.contains(&filename) {
            return l.loaded_return.get(&filename).cloned().unwrap_or_default();
        }
    }
    loader.borrow_mut().loading.insert(filename.clone());
    let r = run_lua_internal(thread, loader, &filename);
    loader.borrow_mut().loading.remove(&filename);
    r
}

fn run_lua_internal(thread: &mut Thread, loader: &Rc<RefCell<Loader>>, filename: &str) -> Value {
    let base = filename.rsplit('/').next().unwrap_or(filename).to_string();
    let src = match std::fs::read(filename) {
        Ok(b) => String::from_utf8_lossy(&b).into_owned(),
        Err(e) => {
            loader.borrow_mut().errors.push(format!("{filename}: {e}"));
            return Value::Nil;
        }
    };
    let proto = match pz_kahlua::compiler::compile(&src, Some(&base), Some(&base), Some(filename)) {
        Ok(p) => p,
        Err(e) => {
            let msg = format!("Error found in LUA file: {filename}: {e}");
            (thread.log)(&msg);
            loader.borrow_mut().errors.push(msg);
            return Value::Nil;
        }
    };
    if thread.forgive.name_missing {
        crate::lua_census::note(&proto);
    }
    let f = Value::Closure(LuaClosure::new(Rc::new(proto), thread.globals().clone()));
    // `AttachedWeaponDefinitions.instance.dirty = true; DefaultClothing.instance.dirty = true;
    // HairOutfitDefinitions.instance.dirty = true; UnderwearDefinition.instance.dirty = true;
    // ZombiesZoneDefinition.dirty = true;`
    crate::bind_appearance::mark_lua_definitions_dirty();
    crate::bind_zombie_outfits::mark_dirty();
    let ret = match thread.pcall(&f, &[]) {
        Ok(v) => v.into_iter().next().unwrap_or_default(),
        Err((msg, trace)) => {
            let m = format!(
                "{filename}: {}\n{trace}",
                pz_kahlua::exec::java_value_of(&msg)
            );
            (thread.log)(&m);
            loader.borrow_mut().errors.push(m);
            Value::Nil
        }
    };
    let mut l = loader.borrow_mut();
    l.loaded.insert(filename.to_string());
    if ret.is_nil() {
        l.loaded_return.remove(filename);
    } else {
        l.loaded_return.insert(filename.to_string(), ret.clone());
    }
    ret
}

#[cfg(test)]
mod gc_tests;
