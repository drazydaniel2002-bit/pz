//! `component ContextMenuConfig` of the entity and item scripts: the options
//! that a script adds to the menu of its object or item.

use std::any::Any;
use std::rc::Rc;

use pz_kahlua::value::LuaObject;
use pz_kahlua::{LuaResult, NativeCall, Thread, Value};
use pz_scripts::objects::entity::components::contextmenuconfig::{ContextMenuConfigScript, EntryScript};
use pz_scripts::objects::entity::{ComponentType, GameEntityScript};

use crate::bind_world_object::{borrowed, object_from_value, runtime_error};
use crate::expose::expose_class;

const CONFIG: &str = "zombie.entity.components.contextmenuconfig.ContextMenuConfig";
const ENTRY: &str = "zombie.scripting.entity.components.contextmenuconfig.ContextMenuConfigScript$EntryScript";

/// One `contextEntry` of a script.
#[derive(Clone)]
pub(super) struct Entry(Rc<EntryScript>);

impl Entry {
    pub fn menu(&self) -> &str {
        self.0.menu.as_deref().unwrap_or("null")
    }
    pub fn function(&self) -> Option<&str> {
        self.0.custom_function.as_deref()
    }
    pub fn submenu(&self) -> Option<&str> {
        self.0.custom_submenu.as_deref()
    }
    pub fn icon(&self) -> Option<&str> {
        self.0.icon.as_deref()
    }
    pub fn extra(&self) -> Value {
        text(self.0.extra_param.as_deref())
    }
    pub fn value(&self) -> Value {
        Value::Object(Rc::new(LuaEntry(self.clone())))
    }
}

struct LuaEntry(Entry);

impl LuaObject for LuaEntry {
    fn class_name(&self) -> &str {
        ENTRY
    }
    fn as_any(&self) -> &dyn Any {
        self
    }
}

struct Config(Vec<Entry>);

impl LuaObject for Config {
    fn class_name(&self) -> &str {
        CONFIG
    }
    fn as_any(&self) -> &dyn Any {
        self
    }
}

fn text(s: Option<&str>) -> Value {
    s.map(Value::str).unwrap_or_default()
}

fn entries(script: &GameEntityScript) -> Vec<Entry> {
    script
        .component::<ContextMenuConfigScript>(ComponentType::ContextMenuConfig)
        .map(|c| c.entries().iter().cloned().map(|e| Entry(Rc::new(e))).collect())
        .unwrap_or_default()
}

/// The entries of the script a world object or an item was made from.
pub(super) fn entries_of(owner: &Value) -> LuaResult<Vec<Entry>> {
    if let Some(world) = object_from_value(owner) {
        let body = world.object.try_borrow().map_err(|_| borrowed("menu of a world object"))?;
        let kind = pz_entity::ComponentType::Script;
        let Some(script) = body.components.runtime().get_ref(kind).map_err(runtime_error)? else {
            return Ok(Vec::new());
        };
        let name = script.borrow().script_info().and_then(|i| i.original_script.clone());
        let Some(name) = name else { return Ok(Vec::new()) };
        let scripts = crate::bind_registry::shared_script_manager();
        let found = scripts.get::<GameEntityScript>(pz_scripts::ScriptType::Entity, &name);
        return Ok(found.map(|s| entries(&s.borrow())).unwrap_or_default());
    }
    if let Value::Object(o) = owner {
        if let Some(item) = o.as_any().downcast_ref::<crate::bind_items::LuaInventoryItem>() {
            let body = item.item.try_borrow().map_err(|_| borrowed("menu of an item"))?;
            return Ok(body.template.script.as_ref().map(|s| entries(&s.0.borrow().entity)).unwrap_or_default());
        }
    }
    Ok(Vec::new())
}

/// The `EntryScript` that Lua passes back.
pub(super) fn entry_of(value: &Value) -> LuaResult<Entry> {
    match value {
        Value::Object(o) => o.as_any().downcast_ref::<LuaEntry>().map(|e| e.0.clone()),
        _ => None,
    }
    .ok_or_else(|| crate::bind_java_util::class_cast(value, ENTRY))
}

/// `getComponent(ComponentType.ContextMenuConfig)`: null without the
/// component.
pub(crate) fn config_value(owner: &Value) -> LuaResult<Value> {
    let entries = entries_of(owner)?;
    Ok(if entries.is_empty() { Value::Nil } else { Value::Object(Rc::new(Config(entries))) })
}

pub(super) fn register(thread: &mut Thread) {
    let config = expose_class(thread, CONFIG, Some("zombie.entity.Component"));
    config.method("getEntries", |c| {
        let list = match c.arg(0) {
            Value::Object(o) => o.as_any().downcast_ref::<Config>().map(|c| c.0.iter().map(Entry::value).collect()),
            _ => None,
        };
        Ok(c.push(crate::bind_java_util::list_value(list.unwrap_or_default())))
    });
    let class = expose_class(thread, ENTRY, Some("java.lang.Object"));
    type Get = fn(&EntryScript) -> Value;
    for (name, get) in [
        ("getMenu", (|e| text(e.menu.as_deref())) as Get),
        ("getIcon", |e| text(e.icon.as_deref())),
        ("getTimedAction", |e| text(e.timed_action.as_deref())),
        ("getOpenWindow", |e| text(e.open_window.as_deref())),
        ("getCustomSubmenu", |e| text(e.custom_submenu.as_deref())),
        ("getCustomFunction", |e| text(e.custom_function.as_deref())),
        ("getExtraParam", |e| text(e.extra_param.as_deref())),
        ("isAllowDistance", |e| Value::Bool(e.allow_distance)),
        ("getTime", |e| Value::from(e.time)),
    ] {
        class.method(name, move |c: &mut NativeCall<'_>| {
            let entry = entry_of(&c.arg(0))?;
            Ok(c.push(get(&entry.0)))
        });
    }
}
