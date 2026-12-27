//! `BuildLogic`: the crafting logic of the building window. It is the same as
//! the crafting window's ([`HandcraftLogicObject`] with its `build` mark), with
//! the recipes that things to build carry in their own script, and what the
//! chosen one makes: a tile to put down, or a wall to paint or paper.

use super::recipe::{items_for_keys, RecipeDataObject};
use super::*;
use crate::bind_scripts::sprite_config::{entity_of_recipe, info_of_recipe};
use crate::bind_scripts::{buildable_recipes, entity_recipe};
use pz_scripts::objects::entity::components::crafting::{WallCoveringConfigScript, WallCoveringType};
use pz_scripts::objects::entity::{ComponentType, GameEntityScript};

pub const BUILD_LOGIC_CLASS: &str = "zombie.entity.components.crafting.recipe.BuildLogic";
const WALL_COVERING_TYPE: &str = "zombie.entity.components.crafting.WallCoveringType";
/// The constants, with what `toString` says of each.
const COVERINGS: [(&str, WallCoveringType); 4] = [
    ("PAINT_THUMP", WallCoveringType::PAINT_THUMP),
    ("PAINT_SIGN", WallCoveringType::PAINT_SIGN),
    ("PLASTER", WallCoveringType::PLASTER),
    ("WALLPAPER", WallCoveringType::WALLPAPER),
];

/// The constant for a covering.
fn covering_value(kind: WallCoveringType) -> Value {
    COVERINGS.iter().find(|(_, k)| *k == kind).map_or(Value::Nil, |(name, _)| enum_value(WALL_COVERING_TYPE, name))
}

/// `getWallCoveringParams()`: what to put on the wall, for a recipe that
/// paints, plasters or papers one.
fn wall_covering(o: &Rc<dyn LuaObject>) -> LuaResult<Value> {
    let Some(recipe) = state(o).borrow().recipe.clone() else { return Ok(Value::Nil) };
    let Some(entity) = entity_of_recipe(&object(o).sm, &recipe) else { return Ok(Value::Nil) };
    let (kind, sign) = {
        let entity = entity.downcast::<GameEntityScript>().ok_or_else(class_cast)?;
        let entity = entity.borrow();
        let Some(config) = entity.component::<WallCoveringConfigScript>(ComponentType::WallCoveringConfig) else {
            return Ok(Value::Nil);
        };
        let Some(kind) = config.covering_type() else { return Ok(Value::Nil) };
        (kind, config.sign().and_then(|_| config.sign_index().ok()))
    };
    let params = TableRef::new();
    params.set_str("actionType", covering_value(kind));
    if let Some(sign) = sign {
        params.set_str("sign", sign);
    }
    // The paint or the paper is the one the recipe has been given.
    let keys: Vec<usize> = state(o).borrow().data.inputs.iter().flat_map(|i| i.cache.applied.clone()).collect();
    let papers = kind == WallCoveringType::WALLPAPER;
    let tag = if papers { "WALLPAPER" } else { "PAINT" };
    let sm = &object(o).sm;
    for item in items_for_keys(o, &keys) {
        let item = item.borrow();
        let tagged = item.template.script.as_ref().is_some_and(|s| s.0.borrow().has_tag_constant(sm, tag));
        if !tagged {
            continue;
        }
        params.set_str(if papers { "wallpaperType" } else { "paintType" }, Value::str(&item.type_));
        for (name, v) in [("r", item.color_red), ("g", item.color_green), ("b", item.color_blue)] {
            params.set_str(name, f64::from(v));
        }
        break;
    }
    Ok(Value::Table(params))
}

pub(super) fn register(thread: &mut Thread, sm: &Rc<ScriptManager>, chars: &Rc<RefCell<Characters>>) {
    let names: Vec<&'static str> = COVERINGS.iter().map(|(n, _)| *n).collect();
    let e = expose_enum(thread, WALL_COVERING_TYPE, &names);
    e.method("toString", |c| {
        let Value::Object(o) = c.arg(0) else { return Err(npe()) };
        let name = o.as_any().downcast_ref::<crate::expose::JavaEnum>().ok_or_else(class_cast)?.name;
        let kind = COVERINGS.iter().find(|(n, _)| *n == name).map(|(_, k)| k.type_string());
        Ok(c.push(Value::str(kind.unwrap_or(name))))
    });

    let b = &expose_class(thread, BUILD_LOGIC_CLASS, Some(BASE_CRAFTING_LOGIC_CLASS));
    {
        let (sm, chars) = (sm.clone(), chars.clone());
        b.ctor(move |c| construct(c, &sm, &chars, Kind::Build));
    }
    methods(b);
    let list = {
        let sm = sm.clone();
        move |_: &mut NativeCall<'_>| {
            let recipes: Vec<ScriptRef> = buildable_recipes(&sm).iter().filter_map(|(e, _)| entity_recipe(e)).collect();
            script_list(&recipes)
        }
    };
    // Lua asks the logic for them, or the class.
    b.method("getAllBuildableRecipes", {
        let list = list.clone();
        move |c| {
            let v = list(c);
            Ok(c.push(v))
        }
    });
    b.static_fn("getAllBuildableRecipes", move |c| {
        let v = list(c);
        Ok(c.push(v))
    });
    b.method("getSelectedBuildObject", |c| {
        let o = logic(c)?;
        let recipe = state(&o).borrow().recipe.clone();
        let v = match recipe {
            // What only covers a wall that is there is not an object.
            Some(r) if wall_covering(&o)?.is_nil() => info_of_recipe(&object(&o).sm, &r)?,
            _ => Value::Nil,
        };
        Ok(c.push(v))
    });
    b.method("getWallCoveringParams", |c| {
        let v = wall_covering(&logic(c)?)?;
        Ok(c.push(v))
    });
    // The window's own logic is the one that builds.
    // `getAllConsumedItems()`: what the thing to build is being made of.
    b.method("getAllConsumedItems", |c| {
        let this = c.arg(0);
        let data = crate::item_tooltip::chr::call_or(c.thread, &this, "getRecipeData", &[], Value::Nil)?;
        let v = crate::item_tooltip::chr::call_or(c.thread, &data, "getAllConsumedItems", &[], Value::Nil)?;
        Ok(c.push(v))
    });
    b.method("getRecipeDataInProgress", |c| {
        let o = logic(c)?;
        Ok(c.push(Value::Object(Rc::new(RecipeDataObject(o)))))
    });
}
