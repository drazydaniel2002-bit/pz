//! The parts of a piece of furniture as Lua sees them
//! (`entity:getComponent(type)`, `getComponentForIndex(i)`), and the work
//! bench among them: the recipes that are made at it, which its window
//! lists and the crafting logic then lets through.

use super::*;
use crate::bind_craft_recipe_manager::{query_recipes, recipe_has_tag_of};
use crate::expose::enum_value;
use pz_scripts::objects::entity::components::crafting::{CraftBenchScript, CraftRecipe};
use pz_scripts::objects::entity::components::sound::CraftBenchSoundsScript;

const COMPONENT: &str = "zombie.entity.Component";
const BENCH: &str = "zombie.entity.components.crafting.CraftBench";
const SOUNDS: &str = "zombie.entity.components.sounds.CraftBenchSounds";

/// One part of an entity. What it says it reads from the entity's script.
struct Part {
    kind: ComponentType,
    owner: Value,
}

impl LuaObject for Part {
    fn class_name(&self) -> &str {
        match self.kind {
            ComponentType::CraftBench => BENCH,
            ComponentType::CraftBenchSounds => SOUNDS,
            _ => COMPONENT,
        }
    }
    fn as_any(&self) -> &dyn Any {
        self
    }
}

/// `getComponent(type)` for a part with nothing of its own to tell.
pub(crate) fn part_value(owner: &Value, kind: ComponentType) -> Value {
    Value::Object(Rc::new(Part { kind, owner: owner.clone() }))
}

fn part<R>(c: &NativeCall<'_>, f: impl FnOnce(&Part) -> LuaResult<R>) -> LuaResult<R> {
    let this = this::<Part>(c)?;
    f(this.as_any().downcast_ref::<Part>().ok_or_else(|| LuaError::runtime("expected Component"))?)
}

/// The tags of what is made at the bench.
fn query_of(owner: &Value) -> LuaResult<String> {
    let Some(script) = script_of(owner)? else { return Ok(String::new()) };
    let script = script.try_borrow().map_err(|_| borrowed("GameEntityScript"))?;
    let bench = script.component::<CraftBenchScript>(ComponentType::CraftBench);
    Ok(bench.and_then(|b| b.recipe_tag_query()).unwrap_or_default().to_string())
}

/// Whether `bench` is one where `recipe` is made.
pub(crate) fn bench_makes(bench: &Value, recipe: &CraftRecipe) -> LuaResult<bool> {
    let Value::Object(bench) = bench else { return Ok(false) };
    match bench.as_any().downcast_ref::<Part>() {
        Some(p) if p.kind == ComponentType::CraftBench => recipe_has_tag_of(recipe, &query_of(&p.owner)?),
        _ => Ok(false),
    }
}

/// The kinds of parts of an entity, in the order of its script.
fn kinds_of(owner: &Value) -> LuaResult<Vec<ComponentType>> {
    let Some(script) = script_of(owner)? else { return Ok(Vec::new()) };
    let all: Vec<_> = {
        let script = script.try_borrow().map_err(|_| borrowed("GameEntityScript"))?;
        script.component_scripts().iter().map(|s| s.component_type()).collect()
    };
    let mut out = Vec::new();
    for kind in all {
        if crate::bind_world_object::has_component(owner, kind)? {
            out.push(kind);
        }
    }
    Ok(out)
}

pub(super) fn register(t: &mut Thread) {
    let b = &expose_class(t, COMPONENT, None);
    // The parts with a class of their own are named by it.
    b.method("getComponentType", |c| {
        let this = c.arg(0);
        let name = match &this {
            Value::Object(o) => match o.as_any().downcast_ref::<Part>() {
                Some(p) => p.kind.name().to_string(),
                None => o.class_name().rsplit('.').next().unwrap_or_default().to_string(),
            },
            _ => String::new(),
        };
        Ok(c.push(enum_value("zombie.entity.ComponentType", &name)))
    });
    b.method("isValid", |c| Ok(c.push(true)));
    for name in ["getGameEntity", "getOwner"] {
        b.method(name, |c| {
            let this = c.arg(0);
            let own = match &this {
                Value::Object(o) => o.as_any().downcast_ref::<Part>().map(|p| p.owner.clone()),
                _ => None,
            };
            // What holds a liquid is a part of another kind.
            let v = own.map_or_else(|| crate::bind_fluid_container::owner_of(c), Ok)?;
            Ok(c.push(v))
        });
    }

    let b = &expose_class(t, BENCH, Some(COMPONENT));
    b.method("getRecipeTagQuery", |c| {
        let v = part(c, |p| query_of(&p.owner))?;
        Ok(c.push(Value::str(&v)))
    });
    b.method("getRecipes", |c| {
        let query = part(c, |p| query_of(&p.owner))?;
        let sm = crate::bind_registry::shared_script_manager();
        let found = query_recipes(&sm, &query)?;
        Ok(c.push(crate::bind_scripts::script_list(found.iter())))
    });

    // `getSoundName(id, player)`: the sound the bench has for a deed.
    let b = &expose_class(t, SOUNDS, Some(COMPONENT));
    b.method("getSoundName", |c| {
        let id = str_arg(c, 1);
        let v = part(c, |p| {
            let Some(script) = script_of(&p.owner)? else { return Ok(Value::Nil) };
            let script = script.try_borrow().map_err(|_| borrowed("GameEntityScript"))?;
            let sounds = script.component::<CraftBenchSoundsScript>(ComponentType::CraftBenchSounds);
            let found = sounds.and_then(|s| s.sounds().iter().find(|s| s.id.as_deref() == id.as_deref()));
            Ok(found.and_then(|s| s.game_sound.as_deref()).map_or(Value::Nil, Value::str))
        })?;
        Ok(c.push(v))
    });

    let b = &expose_class(t, crate::bind_items::GAME_ENTITY_CLASS, None);
    b.method("componentSize", |c| {
        let v = kinds_of(&c.arg(0))?.len();
        Ok(c.push(v as i32))
    });
    b.method("getComponentForIndex", |c| {
        let (this, i) = (c.arg(0), int_arg(c, 1));
        let kind = usize::try_from(i).ok().and_then(|i| kinds_of(&this).ok()?.get(i).copied());
        let Some(kind) = kind else { return Ok(c.push(Value::Nil)) };
        let kind = enum_value("zombie.entity.ComponentType", kind.name());
        let v = call_or(c.thread, &this, "getComponent", &[kind], Value::Nil)?;
        Ok(c.push(v))
    });
}
