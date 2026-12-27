//! What the game's inventory and tailoring windows ask of an item beyond
//! its plain fields: blood and patches of clothing, sharpness, alarm
//! clocks, food, weapon loading and the world pose of an item on the floor.
//!
//! The public API gives the signatures; where the arithmetic is not public
//! (the hour until frozen food melts, the condition of a spawned item) the
//! behaviour here is Cuarentena's own and the method's comment says so.

use pz_inventory::item::{ClothingPatch, ItemKind};
use pz_inventory::InventoryItem;
use pz_kahlua::{LuaResult, NativeCall, Thread, Value};
use pz_scripts::objects::entity::components::crafting::{InputFlag, OutputFlag};
use pz_scripts::objects::items::Item;

use super::{env, f, food, item_arg, item_arg_value, item_value, opt_str, part_arg, this, ItemOutcome, ItemRef,
    GAME_ENTITY_CLASS, INVENTORY_ITEM_CLASS};
use crate::expose::{bool_arg, expose_class, int_arg, num_arg, str_arg, ClassBuilder};
use crate::item_tooltip::chr::call_or;
use crate::item_tooltip::components;

/// `BloodBodyPartType.MAX`.
pub(super) const PARTS: usize = 18;
const FABRICS: [&str; 3] = ["Cotton", "Denim", "Leather"];

fn script<T>(i: &InventoryItem, read: impl FnOnce(&Item) -> T) -> Option<T> {
    i.template.script.as_ref().map(|s| read(&s.0.borrow()))
}
fn script_text(i: &InventoryItem, read: impl FnOnce(&Item) -> Option<String>) -> Value {
    script(i, read).flatten().map(Value::from).unwrap_or_default()
}
pub(super) fn read(b: &ClassBuilder, name: &'static str, get: fn(&InventoryItem) -> Value) {
    b.method(name, move |c| {
        let v = get(&this(c)?.borrow());
        Ok(c.push(v))
    });
}
pub(super) fn write(b: &ClassBuilder, name: &'static str, set: fn(&mut InventoryItem, &NativeCall<'_>)) {
    b.method(name, move |c| {
        let item = this(c)?;
        set(&mut item.borrow_mut(), c);
        Ok(0)
    });
}
/// The full type a script name means, with the item's own module.
fn full_type(module: &str, name: &str) -> String {
    if name.contains('.') { name.to_string() } else { format!("{module}.{name}") }
}
/// A sound of the item's holder, else of the first player.
fn sound(c: &mut NativeCall<'_>, name: &str) -> LuaResult<()> {
    if !name.is_empty() {
        let player = crate::item_tooltip::chr::player_instance();
        call_or(c.thread, &player, "playSound", &[Value::from(name)], Value::Nil)?;
    }
    Ok(())
}
fn condition(item: &ItemRef, value: i32) {
    let e = env();
    let owner = e.owner(item);
    let out = item.borrow_mut().set_condition(value, owner.as_ref(), e.context());
    e.outcome(item, ItemOutcome::Condition(out));
}

pub(super) fn register(thread: &mut Thread) {
    let b = expose_class(thread, INVENTORY_ITEM_CLASS, Some(GAME_ENTITY_CLASS));
    base(&b);
    let b = expose_class(thread, "zombie.inventory.types.Clothing", Some(INVENTORY_ITEM_CLASS));
    clothing(&b);
    let b = expose_class(thread, "zombie.inventory.types.HandWeapon", Some(INVENTORY_ITEM_CLASS));
    weapon(&b);
    let b = expose_class(thread, "zombie.inventory.types.Food", Some(INVENTORY_ITEM_CLASS));
    foods(&b);
    let b = expose_class(thread, "zombie.inventory.types.Literature", Some(INVENTORY_ITEM_CLASS));
    literature(&b);
    for class in ["zombie.inventory.types.AlarmClock", "zombie.inventory.types.AlarmClockClothing"] {
        let parent = if class.ends_with("Clothing") { "zombie.inventory.types.Clothing" } else { INVENTORY_ITEM_CLASS };
        alarm(&expose_class(thread, class, Some(parent)));
    }
    let b = expose_class(thread, "zombie.inventory.types.DrainableComboItem", Some(INVENTORY_ITEM_CLASS));
    write(&b, "setHeat", |i, c| i.drainable_heat = Some(num_arg(c, 1) as f32));
    b.method("canConsolidate", |c| {
        let v = script(&this(c)?.borrow(), |s| !s.cant_be_consolided).unwrap_or(true);
        Ok(c.push(v))
    });
    let b = expose_class(thread, "zombie.inventory.types.InventoryContainer", Some(INVENTORY_ITEM_CLASS));
    read(&b, "getClothingExtraSubmenu", |i| script_text(i, |s| s.clothing_extra_submenu.clone()));
    let b = expose_class(thread, "zombie.inventory.types.Radio", Some("zombie.inventory.types.Moveable"));
    read(&b, "getClothingExtraSubmenu", |i| script_text(i, |s| s.clothing_extra_submenu.clone()));
    moveable(&b);
    let b = expose_class(thread, "zombie.inventory.types.Moveable", Some(INVENTORY_ITEM_CLASS));
    moveable(&b);
    let b = expose_class(thread, "zombie.inventory.types.Key", Some(INVENTORY_ITEM_CLASS));
    read(&b, "getNumberOfKey", |i| Value::from(match i.kind {
        ItemKind::Key { number_of_key, .. } => number_of_key as i32,
        _ => 0,
    }));
    write(&b, "setNumberOfKey", |i, c| {
        if let ItemKind::Key { number_of_key, .. } = &mut i.kind { *number_of_key = int_arg(c, 1) as i8; }
    });
    let b = expose_class(thread, "zombie.inventory.types.WeaponPart", Some(INVENTORY_ITEM_CLASS));
    read(&b, "getPartType", |i| script_text(i, |s| s.part_type.clone()));
    // The script's `CanAttach`/`CanDetach` functions decide, when it has them.
    for (name, attach) in [("canAttach", true), ("canDetach", false)] {
        b.method(name, move |c| {
            let part = this(c)?;
            let callback = script(&part.borrow(), |s| if attach { s.can_attach_callback.clone() } else { s.can_detach_callback.clone() }).flatten();
            let answer = match callback {
                None => true,
                Some(name) => {
                    let function = crate::bind_item_container::function_object(c.thread, &name);
                    let args = [c.arg(1), c.arg(2), c.arg(0)];
                    function.is_nil() || c.thread.call1(&function, &args)?.truthy()
                }
            };
            Ok(c.push(answer))
        });
    }
}

fn base(b: &ClassBuilder) {
    b.method("SynchSpawn", |_| Ok(0));
    read(b, "canStoreWater", |i| Value::from(script(i, |s| s.can_store_water).unwrap_or(false)));
    read(b, "getAlcoholPower", |i| f(i.template.alcohol_power));
    read(b, "getBandagePower", |i| f(script(i, |s| s.bandage_power).unwrap_or(0.0)));
    read(b, "getAnimalFeedType", |i| script_text(i, |s| s.animal_feed_type.clone()));
    read(b, "isAnimalFeed", |i| Value::from(script(i, |s| s.animal_feed_type.is_some()).unwrap_or(false)));
    read(b, "getAttachSound", |i| script_text(i, |s| s.sound_by_id("Attach").map(str::to_string)));
    read(b, "getDetachSound", |i| script_text(i, |s| s.sound_by_id("Detach").map(str::to_string)));
    read(b, "getConsolidateOption", |i| script_text(i, |s| s.consolidate_option.clone()));
    read(b, "getLootType", |i| opt_str(i.template.display_category.as_deref()));
    read(b, "getStringItemType", |i| Value::from(crate::expose::simple_name(super::class_of(i))));
    read(b, "getPourLiquidOnGroundSound", |i| script_text(i, |s| {
        s.sound_by_id("PourLiquidOnGround").map(str::to_string).or(Some("PourLiquidOnGround".into()))
    }));
    read(b, "getRemoteRange", |i| Value::from(i.remote_range));
    read(b, "getGunTypeString", |i| script_text(i, |s| s.gun_type.as_ref().and_then(|g| g.first().cloned())));
    read(b, "getWorldXRotation", |i| f(i.world_x_rotation));
    read(b, "getWorldYRotation", |i| f(i.world_y_rotation));
    write(b, "setWorldXRotation", |i, c| i.world_x_rotation = num_arg(c, 1) as f32);
    write(b, "setWorldYRotation", |i, c| i.world_y_rotation = num_arg(c, 1) as f32);
    read(b, "isFishingLure", |i| Value::from(script(i, |s| s.fishing_lure).unwrap_or(false)));
    // A tin or a closed bottle: its script names what opening it gives.
    read(b, "isSealed", |i| Value::from(i.has_tag("base:sealed") || script(i, |s| s.opening_recipe.is_some()).unwrap_or(false)));
    read(b, "hasHeadCondition", |i| Value::from(components::has_head_condition(i)));
    read(b, "hasSharpness", |i| Value::from(components::has_sharpness(i)));
    write(b, "setWorker", |i, c| i.worker = str_arg(c, 1).map(|s| s.to_string()));
    write(b, "setColorRed", |i, c| i.color_red = num_arg(c, 1) as f32);
    write(b, "setColorGreen", |i, c| i.color_green = num_arg(c, 1) as f32);
    write(b, "setColorBlue", |i, c| i.color_blue = num_arg(c, 1) as f32);
    for (name, get) in [("getOriginX", 0usize), ("getOriginY", 1), ("getOriginZ", 2)] {
        b.method(name, move |c| {
            let item = c.arg(0);
            let world = call_or(c.thread, &item, "getWorldItem", &[], Value::Nil)?;
            let square = call_or(c.thread, &world, "getSquare", &[], Value::Nil)?;
            let at = crate::bind_world::square_coords(&square).map_or(0, |(x, y, z)| [x, y, z][get]);
            Ok(c.push(at))
        });
    }
    b.method("isPureWater", |c| {
        let this = c.arg(0);
        let tainted_too = bool_arg(c, 1);
        let fluid = call_or(c.thread, &this, "getFluidContainer", &[], Value::Nil)?;
        let water = call_or(c.thread, &fluid, "isWaterSource", &[], Value::Bool(false))?.truthy();
        let tainted = water && call_or(c.thread, &fluid, "isTainted", &[], Value::Bool(false))?.truthy();
        Ok(c.push(water && (tainted_too || !tainted)))
    });
    b.method("isOnGroundOrInsideBagOnSquare", |c| {
        let (item, square) = (c.arg(0), c.arg(1));
        let mut world = call_or(c.thread, &item, "getWorldItem", &[], Value::Nil)?;
        if world.is_nil() {
            let mut inside = call_or(c.thread, &item, "getContainer", &[], Value::Nil)?;
            for _ in 0..8 {
                let bag = call_or(c.thread, &inside, "getContainingItem", &[], Value::Nil)?;
                if bag.is_nil() { break }
                world = call_or(c.thread, &bag, "getWorldItem", &[], Value::Nil)?;
                if !world.is_nil() { break }
                inside = call_or(c.thread, &bag, "getContainer", &[], Value::Nil)?;
            }
        }
        let at = call_or(c.thread, &world, "getSquare", &[], Value::Nil)?;
        let here = crate::bind_world::square_coords(&at);
        Ok(c.push(here.is_some() && here == crate::bind_world::square_coords(&square)))
    });
    b.method("getEquipWornOrHotbarParent", |c| {
        let item = c.arg(0);
        let container = call_or(c.thread, &item, "getContainer", &[], Value::Nil)?;
        let owner = call_or(c.thread, &container, "getCharacter", &[], Value::Nil)?;
        let slot = this(c)?.borrow().attached_slot;
        let held = !owner.is_nil() && (slot > -1
            || call_or(c.thread, &item, "isEquipped", &[], Value::Bool(false))?.truthy()
            || call_or(c.thread, &item, "isWorn", &[], Value::Bool(false))?.truthy());
        Ok(if held { c.push(owner) } else { 0 })
    });
    // `createCloneItem()`: a new item of the same type with this one's state.
    b.method("createCloneItem", |c| {
        let item = this(c)?;
        let name = item.borrow().get_full_type();
        let Some(copy) = super::try_create_item(&name, 0.0)? else { return Ok(0) };
        {
            let (from, mut to) = (item.borrow(), copy.borrow_mut());
            to.condition = from.condition;
            to.condition_max = from.condition_max;
            to.broken = from.broken;
            to.uses = from.uses;
            to.name = from.name.clone();
            to.custom_name = from.custom_name;
            to.visual = from.visual.clone();
            to.col = from.col;
            to.custom_color = from.custom_color;
            (to.color_red, to.color_green, to.color_blue) = (from.color_red, from.color_green, from.color_blue);
            to.have_been_repaired = from.have_been_repaired;
            to.current_ammo_count = from.current_ammo_count;
            to.favorite = from.favorite;
            to.key_id = from.key_id;
            to.recorded_media_index = from.recorded_media_index;
            to.model_index = from.model_index;
            if !matches!(from.kind, ItemKind::Container(_)) { to.kind = from.kind.clone(); }
        }
        let (old, new) = (c.arg(0), item_value(&copy));
        let data = call_or(c.thread, &old, "getModData", &[], Value::Nil)?;
        if item.borrow().table.is_some() { call_or(c.thread, &new, "copyModData", &[data], Value::Nil)?; }
        Ok(c.push(new))
    });
    // `damageCheck(skill, multiplier, maintenance, isEquipped[, character])`:
    // one chance in `(conditionLowerChance + skill) * multiplier` of losing
    // a point of condition.
    b.method("damageCheck", |c| {
        let item = this(c)?;
        let skill = int_arg(c, 1).max(0);
        let multiplier = if c.nargs() > 2 { (num_arg(c, 2) as f32).max(0.01) } else { 1.0 };
        let lower = script(&item.borrow(), |s| s.condition_lower_chance).unwrap_or(10).max(1);
        let bound = ((lower + skill) as f32 * multiplier) as i32;
        let hit = pz_core::random::next(bound.max(1)) == 0;
        if hit {
            let now = item.borrow().condition;
            condition(&item, now - 1);
        }
        Ok(c.push(hit))
    });
    b.method("randomizeCondition", |c| {
        let item = this(c)?;
        let max = item.borrow().condition_max;
        if max > 0 { condition(&item, 1 + pz_core::random::next(max)); }
        Ok(0)
    });
    // The other item's share of its own maximum, on this item's scale.
    b.method("setConditionFrom", |c| {
        let (item, other) = (this(c)?, item_arg(c, 1)?);
        let share = { let o = other.borrow(); o.condition as f32 / o.condition_max.max(1) as f32 };
        let max = item.borrow().condition_max;
        condition(&item, ((max as f32 * share).round() as i32).max(1).min(max));
        Ok(0)
    });
    b.method("setConditionFromHeadCondition", |c| {
        let (item, other) = (this(c)?, item_arg(c, 1)?);
        let share = {
            let o = other.borrow();
            if components::has_head_condition(&o) {
                components::head_condition(&o) as f32 / components::head_condition_max(&o).max(1) as f32
            } else {
                o.condition as f32 / o.condition_max.max(1) as f32
            }
        };
        let max = item.borrow().condition_max;
        condition(&item, ((max as f32 * share).round() as i32).max(1).min(max));
        Ok(0)
    });
    b.method("setSharpnessFrom", |c| {
        let (item, other) = (this(c)?, item_arg(c, 1)?);
        let sharpness = { let o = other.borrow(); components::has_sharpness(&o).then(|| components::sharpness(&o)) };
        if let Some(v) = sharpness { components::set_sharpness(&item, v).map_err(crate::bind_world_object::host_error)?; }
        Ok(0)
    });
    // Blood on an item: on each covered part, or as the weapon's level.
    b.method("setBlood", |c| {
        let item = this(c)?;
        let (part, amount) = (part_arg(c, 1), num_arg(c, 2) as f32);
        if let Some(v) = &mut item.borrow_mut().visual { v.set_blood(part, amount, PARTS); }
        recount(&item);
        Ok(0)
    });
    b.method("setBloodLevel", |c| {
        let item = this(c)?;
        blood(&item, num_arg(c, 1) as f32);
        Ok(0)
    });
    b.method("copyBloodLevelFrom", |c| {
        let (item, other) = (this(c)?, item_arg(c, 1)?);
        let level = crate::bind_item_name::blood_level(&other.borrow(), env().context().assets());
        blood(&item, level);
        Ok(0)
    });
    read(b, "getBloodLevelAdjustedLow", |i| f(crate::bind_item_name::blood_level(i, env().context().assets()) / 100.0));
    for (name, id) in [("playActivateSound", "Activate"), ("playDeactivateSound", "Deactivate")] {
        b.method(name, move |c| {
            let name = script(&this(c)?.borrow(), |s| s.sound_by_id(id).map(str::to_string)).flatten();
            sound(c, name.as_deref().unwrap_or_default())?;
            Ok(0)
        });
    }
    b.method("getExtinguishedItem", |c| {
        let name = {
            let r = this(c)?;
            let i = r.borrow();
            script(&i, |s| s.replace_on_extinguish.clone()).flatten().map(|n| full_type(&i.template.module, &n))
        };
        let v = match name { Some(n) => super::try_create_item(&n, 0.0)?.map(|i| item_value(&i)), None => None };
        Ok(c.push(v.unwrap_or_default()))
    });
    // Unwanted and "no recipes" marks live in the player's and the item's
    // mod data, where `isUnwanted` and `isNoRecipes` read them.
    b.method("setUnwanted", |c| {
        let (player, unwanted) = (c.arg(1), c.arg(2));
        let item = this(c)?;
        let mut id = item.borrow().get_full_type();
        for key in ["literatureTitle", "printMedia", "collectibleKey"] {
            let v = crate::item_tooltip::mod_value(&item, key)?;
            if let Some(v) = v { id = pz_kahlua::exec::java_value_of(&v); break }
        }
        call_or(c.thread, &player, "setUnwanted", &[Value::from(id), unwanted], Value::Nil)?;
        Ok(0)
    });
    b.method("setNoRecipes", |c| {
        let item = this(c)?;
        let (player, on) = (c.arg(1), bool_arg(c, 2));
        let name = call_or(c.thread, &player, "getFullName", &[], Value::Nil)?;
        crate::item_tooltip::mod_set(&item, "itemNoRecipes", on.then_some(name))?;
        Ok(0)
    });
    b.method("setRecordedMediaIndexInteger", |c| {
        this(c)?.borrow_mut().recorded_media_index = int_arg(c, 1) as i16;
        Ok(0)
    });
    b.method("setRecordedMediaData", |c| {
        let item = this(c)?;
        let data = c.arg(1);
        let index = call_or(c.thread, &data, "getIndex", &[], Value::Num(-1.0))?;
        if let Value::Num(n) = index { item.borrow_mut().recorded_media_index = n as i16; }
        let title = call_or(c.thread, &data, "getTranslatedItemDisplayName", &[], Value::Nil)?;
        if let Some(title) = title.as_str() { item.borrow_mut().name = title.to_string(); }
        Ok(0)
    });
    for (name, world) in [("setStaticModel", false), ("setWorldStaticModel", true)] {
        b.method(name, move |c| {
            let item = this(c)?;
            let model = match c.arg(1) {
                Value::Object(o) => Some(o.to_lua_string()),
                v => v.as_str().map(str::to_string),
            };
            let Some(model) = model else { return Ok(0) };
            let mut i = item.borrow_mut();
            let list = Some(std::rc::Rc::new(vec![model]));
            if world { i.world_static_models_by_index = list } else { i.static_models_by_index = list }
            if i.model_index < 0 { i.model_index = 0; }
            Ok(0)
        });
    }
    // The engine keeps neither flag: nothing but the original's own drawing
    // of a half-placed item and its water sound reads them.
    for name in ["setBeingFilled", "setDoingExtendedPlacement"] { b.method(name, |_| Ok(0)); }
    b.method("getIsCraftingConsumed", |c| Ok(c.push(false)));
    b.method("researchRecipes", |c| {
        let (item, who) = (c.arg(0), c.arg(1));
        let script = call_or(c.thread, &item, "getScriptItem", &[], Value::Nil)?;
        let list = call_or(c.thread, &script, "getResearchableRecipes", &[who.clone(), Value::Bool(true)], Value::Nil)?;
        let Value::Object(o) = &list else { return Ok(0) };
        let names = o.as_any().downcast_ref::<crate::bind_java_util::JavaList>().map(|l| l.snapshot()).unwrap_or_default();
        for name in names { call_or(c.thread, &who, "learnRecipe", &[name], Value::Nil)?; }
        Ok(0)
    });
    // A corpse carried as an item.
    b.method("createAndStoreDefaultDeadBody", |_| Ok(0));
}

/// The clothing's or bag's blood and dirt fields after its visual changed.
fn recount(item: &ItemRef) {
    let e = env();
    if let Some(a) = e.context().assets() { item.borrow_mut().calc_total_blood_and_dirt(a); }
}

fn blood(item: &ItemRef, level: f32) {
    let e = env();
    let parts = e.context().assets().and_then(|a| item.borrow().get_covered_parts(a)).unwrap_or_default();
    let mut i = item.borrow_mut();
    match &mut i.kind {
        ItemKind::Weapon(w) => w.blood_level = level.clamp(0.0, 1.0),
        ItemKind::Clothing(c) | ItemKind::AlarmClockClothing(c, _) => {
            c.blood_level = level.clamp(0.0, 100.0);
            if let Some(v) = &mut i.visual {
                for p in &parts { v.set_blood(*p, (level / 100.0).clamp(0.0, 1.0), PARTS); }
            }
        }
        ItemKind::Container(_) => {
            if let Some(v) = &mut i.visual {
                let each = level / parts.len().max(1) as f32;
                for p in &parts { v.set_blood(*p, each.clamp(0.0, 1.0), PARTS); }
            }
        }
        _ => {}
    }
}

fn clothing_data(i: &mut InventoryItem) -> Option<&mut pz_inventory::item::ClothingData> {
    match &mut i.kind {
        ItemKind::Clothing(c) | ItemKind::AlarmClockClothing(c, _) => Some(c),
        _ => None,
    }
}

/// `ClothingPatch`: what Lua reads of a patch.
struct LuaPatch(ClothingPatch);
const PATCH: &str = "zombie.inventory.types.Clothing$ClothingPatch";
impl pz_kahlua::LuaObject for LuaPatch {
    fn class_name(&self) -> &str { PATCH }
    fn as_any(&self) -> &dyn std::any::Any { self }
}

/// `ClothingPatch.getFabricTypes`: which cloth a rag or strip is.
fn fabric_of(i: &InventoryItem) -> i8 {
    let name = script(i, |s| s.fabric_type.clone()).flatten().unwrap_or_else(|| "Cotton".into());
    FABRICS.iter().position(|f| *f == name).map_or(1, |p| p as i8 + 1)
}

/// A patch's protection: the cloth's own, up with the tailor's level, and
/// half of it over a hole.
fn new_patch(level: i32, fabric: i8, hole: bool) -> ClothingPatch {
    let (scratch, bite) = match fabric { 1 => (5, 0), 2 => (10, 5), _ => (20, 10) };
    let grow = 0.5 + level.clamp(0, 10) as f32 * 0.05;
    let cover = if hole { 0.5 } else { 1.0 };
    let part = |n: i32| ((n as f32 * grow * cover) as i32).max(i32::from(n > 0)) as i8;
    ClothingPatch { tailor_lvl: level as i8, fabric_type: fabric, scratch_defense: part(scratch), bite_defense: part(bite), has_hole: hole, condition_gain: 0 }
}

fn clothing(b: &ClassBuilder) {
    read(b, "canBe3DRender", |i| Value::from(i.template.static_model.is_some() || i.template.world_static_model.is_some()
        || script(i, |s| s.clothing_item.is_some()).unwrap_or(false)));
    read(b, "getClothingExtraSubmenu", |i| script_text(i, |s| s.clothing_extra_submenu.clone()));
    read(b, "getCombatSpeedModifier", |i| f(script(i, |s| s.combat_speed_modifier).unwrap_or(1.0)));
    read(b, "getRunSpeedModifier", |i| f(script(i, |s| s.run_speed_modifier).unwrap_or(1.0)));
    read(b, "getStompPower", |i| f(script(i, |s| s.stomp_power).unwrap_or(1.0)));
    b.method("setDirtiness", |c| {
        let item = this(c)?;
        let level = num_arg(c, 1) as f32;
        let e = env();
        let parts = e.context().assets().and_then(|a| item.borrow().get_covered_parts(a)).unwrap_or_default();
        let mut i = item.borrow_mut();
        if let Some(d) = clothing_data(&mut i) { d.dirtyness = level.clamp(0.0, 100.0); }
        if let Some(v) = &mut i.visual { for p in parts { v.set_dirt(p, (level / 100.0).clamp(0.0, 1.0), PARTS); } }
        Ok(0)
    });
    b.method("getBloodlevelForPart", |c| {
        let v = this(c)?.borrow().visual.as_ref().map_or(0.0, |v| v.get_blood(part_arg(c, 1)));
        Ok(c.push(f(v)))
    });
    b.method("getPatchType", |c| {
        let patch = this(c)?.borrow().get_patch_type(part_arg(c, 1)).cloned();
        Ok(c.push(patch.map(|p| Value::Object(std::rc::Rc::new(LuaPatch(p)))).unwrap_or_default()))
    });
    // `addPatch(character, part, fabric)`: closes the hole, or reinforces
    // the cloth, with the character's tailoring.
    b.method("addPatch", |c| {
        let (item, who, part) = (this(c)?, c.arg(1), part_arg(c, 2));
        let fabric = fabric_of(&item_arg(c, 3)?.borrow());
        let level = crate::item_tooltip::chr::perk_level(c.thread, &who, "Tailoring")?;
        let gain = {
            let mut i = item.borrow_mut();
            let hole = i.visual.as_ref().is_some_and(|v| v.get_hole(part) > 0.0);
            let mut patch = new_patch(level, fabric, hole);
            if let Some(v) = &mut i.visual {
                v.remove_hole(part);
                match fabric { 1 => v.set_basic_patch(part, PARTS), 2 => v.set_denim_patch(part, PARTS), _ => v.set_leather_patch(part, PARTS) }
            }
            let gain = if hole { (i.condition_max / 10).max(1) } else { 0 };
            patch.condition_gain = gain as i16;
            if let Some(d) = clothing_data(&mut i) {
                let list = d.patches.get_or_insert_with(Vec::new);
                list.retain(|(p, _)| *p as usize != part);
                list.push((part as i8, patch));
            }
            gain
        };
        if gain > 0 { let now = item.borrow().condition; condition(&item, now + gain); }
        call_or(c.thread, &who, "resetModelNextFrame", &[], Value::Nil)?;
        Ok(0)
    });
    // A tailor of level 8 or more sews the hole with the garment's own cloth
    // as if it had never been there.
    b.method("canFullyRestore", |c| {
        let (item, who, part) = (this(c)?, c.arg(1), part_arg(c, 2));
        let fabric = item_arg_value(&c.arg(3)).map(|i| fabric_of(&i.borrow()));
        let level = crate::item_tooltip::chr::perk_level(c.thread, &who, "Tailoring")?;
        let i = item.borrow();
        let ok = level > 7 && fabric == Some(fabric_of(&i)) && i.visual.as_ref().is_some_and(|v| v.get_hole(part) > 0.0);
        drop(i);
        Ok(c.push(ok))
    });
    b.method("fullyRestore", |c| {
        let item = this(c)?;
        let max = {
            let mut i = item.borrow_mut();
            if let Some(d) = clothing_data(&mut i) { d.patches = None; d.dirtyness = 0.0; d.blood_level = 0.0; }
            if let Some(v) = &mut i.visual {
                for p in 0..PARTS { v.remove_hole(p); v.remove_patch(p); }
                v.remove_blood();
                v.remove_dirt();
            }
            i.condition_max
        };
        condition(&item, max);
        Ok(0)
    });
    b.method("copyPatchesTo", |c| {
        let (item, other) = (this(c)?, item_arg(c, 1)?);
        let (from, visual) = {
            let mut i = item.borrow_mut();
            (clothing_data(&mut i).and_then(|d| d.patches.clone()), i.visual.clone())
        };
        let mut o = other.borrow_mut();
        if let Some(d) = clothing_data(&mut o) { d.patches = from; }
        if let (Some(from), Some(to)) = (visual, &mut o.visual) {
            for p in 0..PARTS {
                if from.get_basic_patch(p) > 0.0 { to.set_basic_patch(p, PARTS) }
                if from.get_denim_patch(p) > 0.0 { to.set_denim_patch(p, PARTS) }
                if from.get_leather_patch(p) > 0.0 { to.set_leather_patch(p, PARTS) }
            }
        }
        Ok(0)
    });
}

/// The methods of a patch, on its own class.
pub(super) fn register_patch(thread: &mut Thread) {
    let b = expose_class(thread, PATCH, None);
    fn patch(c: &NativeCall<'_>) -> LuaResult<ClothingPatch> {
        crate::expose::with_this::<LuaPatch, _>(c, |p| p.0.clone())
    }
    b.method("getFabricType", |c| { let v = patch(c)?.fabric_type as i32; Ok(c.push(v)) });
    b.method("getScratchDefense", |c| { let v = patch(c)?.scratch_defense as i32; Ok(c.push(v)) });
    b.method("getBiteDefense", |c| { let v = patch(c)?.bite_defense as i32; Ok(c.push(v)) });
    b.method("getFabricTypeName", |c| {
        let name = FABRICS.get((patch(c)?.fabric_type as usize).wrapping_sub(1)).copied().unwrap_or("Cotton");
        Ok(c.push(crate::bind_text::translate(&format!("IGUI_FabricType_{name}"))))
    });
}

fn weapon(b: &ClassBuilder) {
    read(b, "getDamageCategory", |i| script_text(i, |s| s.damage_category.clone()));
    read(b, "isDamageMakeHole", |i| Value::from(script(i, |s| s.damage_make_hole).unwrap_or(false)));
    read(b, "getRackSound", |i| script_text(i, |s| s.rack_sound.clone()));
    read(b, "getShellFallSound", |i| script_text(i, |s| s.shell_fall_sound.clone()));
    read(b, "getTreeDamage", |i| Value::from(script(i, |s| s.tree_damage).unwrap_or(0)));
    read(b, "isInsertAllBulletsReload", |i| Value::from(script(i, |s| s.insert_all_bullets_reload).unwrap_or(false)));
    read(b, "needToBeClosedOnceReload", |i| Value::from(script(i, |s| s.need_to_be_closed_once_reload).unwrap_or(false)));
    read(b, "getWeaponReloadType", |i| script_text(i, |s| s.weapon_reload_type.clone()));
    read(b, "canChamberRound", |i| {
        let ItemKind::Weapon(w) = &i.kind else { return Value::from(false) };
        Value::from(i.template.have_chamber && !w.round_chambered && !w.is_jammed && i.current_ammo_count > 0)
    });
    read(b, "isSelectFire", |i| Value::from(matches!(&i.kind,
        ItemKind::Weapon(w) if w.fire_mode_possibilities.as_ref().is_some_and(|p| p.len() > 1))));
    b.method("cycleFireMode", |c| {
        let item = this(c)?;
        let mut i = item.borrow_mut();
        let ItemKind::Weapon(w) = &mut i.kind else { return Ok(0) };
        if let Some(modes) = &w.fire_mode_possibilities {
            let at = modes.iter().position(|m| Some(m.as_str()) == w.fire_mode.as_deref());
            if let Some(next) = modes.get(at.map_or(0, |a| (a + 1) % modes.len().max(1))) { w.fire_mode = Some(next.clone()); }
        }
        let mode = w.fire_mode.clone();
        drop(i);
        Ok(c.push(opt_str(mode.as_deref())))
    });
    b.method("setAmmoPerShoot", |_| Ok(0));
    write(b, "setExplosionTimer", |i, c| if let ItemKind::Weapon(w) = &mut i.kind { w.explosion_timer = int_arg(c, 1) });
    b.method("getWeaponPart", |c| {
        let item = this(c)?;
        let wanted = match c.arg(1) { Value::Object(o) => item_part_type(&Value::Object(o)), v => v.as_str().map(str::to_string) };
        let found = {
            let i = item.borrow();
            let ItemKind::Weapon(w) = &i.kind else { return Ok(0) };
            w.attachments.iter().find(|p| script(p, |s| s.part_type.clone()).flatten() == wanted).cloned()
        };
        Ok(c.push(found.map(|p| item_value(&pz_inventory::shared::new_item(p))).unwrap_or_default()))
    });
    b.method("attachWeaponPart", |c| {
        let weapon = this(c)?;
        // `(part)`, `(part, change)` or `(character, part, change)`.
        let at = if item_arg_value(&c.arg(1)).is_some() { 1 } else { 2 };
        let part = item_arg(c, at)?;
        let value = part.borrow().clone();
        let kind = script(&value, |s| s.part_type.clone()).flatten();
        if let ItemKind::Weapon(w) = &mut weapon.borrow_mut().kind {
            w.attachments.retain(|p| script(p, |s| s.part_type.clone()).flatten() != kind);
            w.attachments.push(value);
        }
        part_change(&weapon, &part.borrow(), 1.0);
        Ok(0)
    });
    b.method("detachWeaponPart", |c| {
        let weapon = this(c)?;
        let at = if item_arg_value(&c.arg(1)).is_some() || c.arg(1).as_str().is_some() { 1 } else { 2 };
        let kind = match c.arg(at) { Value::Str(s) => Some(s.to_string()), v => item_part_type(&v) };
        let removed = {
            let mut i = weapon.borrow_mut();
            let ItemKind::Weapon(w) = &mut i.kind else { return Ok(0) };
            let found = w.attachments.iter().position(|p| script(p, |s| s.part_type.clone()).flatten() == kind);
            found.map(|p| w.attachments.remove(p))
        };
        if let Some(part) = removed { part_change(&weapon, &part, -1.0); }
        Ok(0)
    });
    // The fullest magazine of the weapon's type the character carries.
    b.method("getBestMagazine", |c| {
        let (item, owner) = (this(c)?, c.arg(1));
        let kind = item.borrow().template.magazine_type.clone();
        let Some(kind) = kind else { return Ok(0) };
        let bag = call_or(c.thread, &owner, "getInventory", &[], Value::Nil)?;
        let list = call_or(c.thread, &bag, "getItemsFromType", &[Value::from(kind)], Value::Nil)?;
        let Value::Object(o) = &list else { return Ok(0) };
        let items = o.as_any().downcast_ref::<crate::bind_java_util::JavaList>().map(|l| l.snapshot()).unwrap_or_default();
        let best = items.into_iter().filter_map(|v| Some((item_arg_value(&v)?.borrow().current_ammo_count, v)))
            .filter(|(n, _)| *n > 0).max_by_key(|(n, _)| *n);
        Ok(c.push(best.map(|(_, v)| v).unwrap_or_default()))
    });
}

fn item_part_type(v: &Value) -> Option<String> {
    item_arg_value(v).and_then(|i| script(&i.borrow(), |s| s.part_type.clone()).flatten())
}

/// What a part adds to its weapon (`sign` 1) or takes with it (-1).
fn part_change(weapon: &ItemRef, part: &InventoryItem, sign: f32) {
    let Some(m) = script(part, |s| (s.max_range_modifier, s.min_range_ranged_modifier, s.damage_modifier, s.recoil_delay_modifier,
        s.clip_size_modifier, s.reload_time_modifier, s.aiming_time_modifier, s.hit_chance_modifier, s.angle_modifier, s.weight_modifier)) else { return };
    let mut i = weapon.borrow_mut();
    i.actual_weight += m.9 * sign;
    i.weight = i.actual_weight;
    if let ItemKind::Weapon(w) = &mut i.kind {
        w.max_range += m.0 * sign;
        w.min_range_ranged += m.1 * sign;
        w.min_damage += m.2 * sign;
        w.max_damage += m.2 * sign;
        w.recoil_delay += (m.3 * sign) as i32;
        w.clip_size += m.4 * sign as i32;
        w.reload_time += m.5 * sign as i32;
        w.aiming_time += m.6 * sign as i32;
        w.hit_chance += m.7 * sign as i32;
        w.min_angle += m.8 * sign;
    }
}

fn foods(b: &ClassBuilder) {
    read(b, "getFoodType", |i| script_text(i, |s| s.food_type.clone()));
    read(b, "isBadCold", |i| Value::from(i.template.bad_cold));
    read(b, "isGoodHot", |i| Value::from(i.template.good_hot));
    read(b, "isCookedInMicrowave", |i| Value::from(matches!(&i.kind, ItemKind::Food(x) if x.cooked_in_microwave)));
    read(b, "isFresh", |i| Value::from(matches!(&i.kind, ItemKind::Food(x) if x.age < x.off_age as f32)));
    read(b, "getCookingTime", |i| food(i, |x| x.cooking_time));
    // The hours left until thawed, at the rate of the frozen share left.
    read(b, "getMeltingTime", |i| food(i, |x| x.freezing_time));
    write(b, "setHeat", |i, c| if let ItemKind::Food(x) = &mut i.kind { x.heat = num_arg(c, 1) as f32 });
    write(b, "setChef", |i, c| if let ItemKind::Food(x) = &mut i.kind { x.chef = str_arg(c, 1).map(|s| s.to_string()) });
    write(b, "multiplyFoodValues", |i, c| if let ItemKind::Food(x) = &mut i.kind {
        let by = num_arg(c, 1) as f32;
        for v in [&mut x.boredom_change, &mut x.unhappy_change, &mut x.hung_change, &mut x.base_hunger, &mut x.fatigue_change, &mut x.stress_change,
            &mut x.thirst_change, &mut x.end_change, &mut x.pain_reduction, &mut x.calories, &mut x.carbohydrates, &mut x.lipids, &mut x.proteins] {
            *v *= by;
        }
        x.poison_power = (x.poison_power as f32 * by) as i32;
        x.flu_reduction = (x.flu_reduction as f32 * by) as i32;
    });
}

fn literature(b: &ClassBuilder) {
    read(b, "getPageToWrite", |i| Value::from(match &i.kind { ItemKind::Literature(l) => l.page_to_write, _ => 0 }));
    write(b, "setLockedBy", |i, c| if let ItemKind::Literature(l) = &mut i.kind { l.locked_by = str_arg(c, 1).map(|s| s.to_string()) });
    // Pages are numbered from one; one never written is empty.
    b.method("seePage", |c| {
        let n = int_arg(c, 1);
        let text = match &this(c)?.borrow().kind {
            ItemKind::Literature(l) => l.custom_pages.as_ref().and_then(|p| p.get((n - 1).max(0) as usize).cloned()),
            _ => None,
        };
        Ok(c.push(text.unwrap_or_default()))
    });
    b.method("getCustomPages", |c| {
        let pages = match &this(c)?.borrow().kind { ItemKind::Literature(l) => l.custom_pages.clone().unwrap_or_default(), _ => Vec::new() };
        let map = crate::bind_java_util::JavaMap::hash_map();
        for (i, p) in pages.into_iter().enumerate() { map.put(Value::from(i as i32 + 1), Value::from(p)); }
        Ok(c.push(Value::Object(std::rc::Rc::new(map))))
    });
}

fn alarm(b: &ClassBuilder) {
    use pz_inventory::alarm::{alarm, alarm_mut};
    fn minutes() -> i32 {
        let tod = crate::bind_climate::shared_game_time().borrow().time_of_day;
        ((tod - tod.floor()) * 60.0) as i32
    }
    read(b, "getHour", |i| Value::from(alarm(i).map_or(-1, |a| a.alarm_hour)));
    read(b, "getMinute", |i| Value::from(alarm(i).map_or(-1, |a| a.alarm_minutes)));
    read(b, "isAlarmSet", |i| Value::from(alarm(i).is_some_and(|a| a.alarm_set)));
    read(b, "isRinging", |i| Value::from(alarm(i).is_some_and(|a| a.is_ringing())));
    read(b, "isDigital", |i| Value::from(crate::hud::alarm_clocks::alarm_clock_is_digital(i)));
    write(b, "setHour", |i, c| if let Some(a) = alarm_mut(i) { a.set_hour(int_arg(c, 1)) });
    write(b, "setMinute", |i, c| if let Some(a) = alarm_mut(i) { a.set_minute(int_arg(c, 1)) });
    write(b, "setAlarmSet", |i, c| if let Some(a) = alarm_mut(i) { a.set_alarm_set(bool_arg(c, 1), minutes()); });
    write(b, "stopRinging", |i, _| if let Some(a) = alarm_mut(i) { a.stop_ringing(minutes()); });
    // Packets of a multiplayer game.
    b.method("syncAlarmClock", |_| Ok(0));
    b.method("syncStopRinging", |_| Ok(0));
    b.method("getAlarmSquare", |c| {
        let item = c.arg(0);
        let world = call_or(c.thread, &item, "getWorldItem", &[], Value::Nil)?;
        let mut square = call_or(c.thread, &world, "getSquare", &[], Value::Nil)?;
        if square.is_nil() {
            let container = call_or(c.thread, &item, "getContainer", &[], Value::Nil)?;
            square = call_or(c.thread, &container, "getSourceGrid", &[], Value::Nil)?;
        }
        Ok(c.push(square))
    });
}

fn moveable(b: &ClassBuilder) {
    fn data(i: &InventoryItem) -> Option<&pz_inventory::item::MoveableData> {
        match &i.kind { ItemKind::Moveable(m) | ItemKind::Radio(m, _) => Some(m), _ => None }
    }
    read(b, "getWorldSprite", |i| opt_str(data(i).map(|m| m.world_sprite.as_str())));
    read(b, "getCustomNameFull", |i| opt_str(data(i).map(|m| m.custom_name_full.as_str())));
    read(b, "getMovableFullName", |i| opt_str(data(i).map(|m| m.movable_full_name.as_str())));
    write(b, "setWorldSprite", |i, c| {
        let name = str_arg(c, 1).map(|s| s.to_string()).unwrap_or_default();
        if let ItemKind::Moveable(m) | ItemKind::Radio(m, _) = &mut i.kind { m.world_sprite = name; }
    });
    b.method("ReadFromWorldSprite", |c| {
        let item = this(c)?;
        let Some(name) = str_arg(c, 1) else { return Ok(c.push(false)) };
        let ok = super::with_factory_env(|env, _| item.borrow_mut().read_from_world_sprite(&name, env));
        Ok(c.push(ok))
    });
    // A thing of several tiles goes down through the moveables cursor.
    read(b, "CanBeDroppedOnFloor", |i| {
        let sprite = data(i).map(|m| m.world_sprite.clone()).unwrap_or_default();
        let single = crate::bind_sprites::sprite_property(&sprite, "ForceSingleItem").flatten().is_some();
        let grid = crate::bind_sprites::manager().ok().is_some_and(|m| {
            let m = m.borrow();
            m.named_map.get(&sprite).is_some_and(|s| m.sprites[*s].sprite_grid.is_some())
        });
        Value::from(sprite.is_empty() || !grid || single)
    });
}

/// What an item made by a recipe takes after one of those it was made from
/// (`Inherit*`, `CopyClothing` in the recipe). The flags' names say what;
/// the shares are Cuarentena's: a condition goes over as the part of its
/// maximum that was left.
pub(crate) fn inherit(thread: &mut Thread, player: &Value, new: &ItemRef, from: &ItemRef, flag: InputFlag) -> LuaResult<()> {
    if std::rc::Rc::ptr_eq(new, from) {
        return Ok(());
    }
    let old = from.borrow().clone();
    let share = |part: i32, whole: i32| if whole > 0 { part as f32 / whole as f32 } else { 1.0 };
    match flag {
        InputFlag::InheritCondition => {
            let left = share(old.condition, old.condition_max);
            let max = new.borrow().condition_max;
            condition(new, of_share(left, max, old.condition));
            new.borrow_mut().have_been_repaired = old.have_been_repaired;
        }
        // The head of a tool taken off its handle, or put on one.
        InputFlag::IsHeadPart => {
            let left = share(old.condition, old.condition_max);
            let max = components::head_condition_max(&new.borrow());
            if max > 0 {
                components::set_head_condition(new, of_share(left, max, old.condition)).map_err(host)?;
            }
        }
        InputFlag::InheritHeadCondition => {
            let max = components::head_condition_max(&old);
            if max > 0 {
                let left = share(components::head_condition(&old), max);
                let head = components::head_condition_max(&new.borrow());
                if head > 0 {
                    components::set_head_condition(new, of_share(left, head, 1)).map_err(host)?;
                } else {
                    let max = new.borrow().condition_max;
                    condition(new, of_share(left, max, 1));
                }
            }
        }
        InputFlag::InheritSharpness => {
            components::set_sharpness(new, components::sharpness(&old)).map_err(host)?;
        }
        InputFlag::InheritEquipped => {
            let held = [("isPrimaryHandItem", "setPrimaryHandItem"), ("isSecondaryHandItem", "setSecondaryHandItem")];
            let (was, now) = (super::try_item_value(from)?, super::try_item_value(new)?);
            for (is, set) in held {
                if call_or(thread, player, is, &[was.clone()], Value::Bool(false))?.truthy() {
                    call_or(thread, player, set, &[now.clone()], Value::Nil)?;
                }
            }
        }
        _ => {
            let mut n = new.borrow_mut();
            let n = &mut *n;
            match flag {
                InputFlag::InheritColor => {
                    n.col = old.col.clone();
                    n.custom_color = old.custom_color;
                    (n.color_red, n.color_green, n.color_blue) = (old.color_red, old.color_green, old.color_blue);
                    if let (Some(to), Some(of)) = (&mut n.visual, &old.visual) {
                        to.tint = of.tint.clone();
                    }
                }
                InputFlag::InheritModelVariation => n.model_index = old.model_index,
                InputFlag::InheritUses | InputFlag::InheritUsesAndEmpty => n.uses = old.uses,
                InputFlag::InheritFavorite => n.favorite |= old.favorite,
                InputFlag::InheritAmmunition => {
                    n.current_ammo_count = old.current_ammo_count;
                    if let (ItemKind::Weapon(to), ItemKind::Weapon(of)) = (&mut n.kind, &old.kind) {
                        to.contains_clip = of.contains_clip;
                        to.round_chambered = of.round_chambered;
                        to.is_jammed = of.is_jammed;
                    }
                }
                InputFlag::InheritWeight => {
                    n.actual_weight = old.actual_weight;
                    n.weight = old.weight;
                    n.custom_weight = true;
                }
                InputFlag::InheritName => {
                    n.name = old.name.clone();
                    n.custom_name = old.custom_name;
                }
                InputFlag::CopyClothing => {
                    if let (ItemKind::Clothing(to), ItemKind::Clothing(of)) = (&mut n.kind, &old.kind) {
                        let kept = to.clone();
                        *to = of.clone();
                        to.sprite_name = kept.sprite_name;
                    }
                    if let (Some(to), Some(of)) = (&mut n.visual, &old.visual) {
                        to.tint = of.tint.clone();
                        to.arrays = of.arrays.clone();
                    }
                }
                _ => inherit_food(n, &old, flag),
            }
        }
    }
    Ok(())
}

/// `share` of a maximum; an item that is not broken does not come out broken.
fn of_share(share: f32, max: i32, was: i32) -> i32 {
    let v = (share * max as f32).round() as i32;
    if was > 0 { v.max(1) } else { v }
}

fn host(e: pz_entity::runtime_load::RuntimeHostError) -> pz_kahlua::LuaError {
    pz_kahlua::LuaError::runtime(format!("{e:?}"))
}

fn inherit_food(new: &mut InventoryItem, old: &InventoryItem, flag: InputFlag) {
    let (ItemKind::Food(to), ItemKind::Food(of)) = (&mut new.kind, &old.kind) else { return };
    match flag {
        // How much of it there is and what it feeds.
        InputFlag::InheritFood => {
            to.base_hunger = of.base_hunger;
            to.hung_change = of.hung_change;
            to.thirst_change = of.thirst_change;
            to.unhappy_change = of.unhappy_change;
            to.boredom_change = of.boredom_change;
            to.stress_change = of.stress_change;
            to.calories = of.calories;
            to.proteins = of.proteins;
            to.lipids = of.lipids;
            to.carbohydrates = of.carbohydrates;
            to.poison = of.poison;
            to.poison_power = of.poison_power;
            to.poison_detection_level = of.poison_detection_level;
        }
        // Kept as the part of its life that is over.
        InputFlag::InheritFoodAge => {
            let of_life = |age: f32, max: i32| if max > 0 { age / max as f32 } else { 0.0 };
            to.age = if to.off_age_max == of.off_age_max || to.off_age_max <= 0 || of.off_age_max <= 0 {
                of.age
            } else {
                of_life(of.age, of.off_age_max) * to.off_age_max as f32
            };
            to.last_aged = of.last_aged;
        }
        InputFlag::InheritCooked => {
            to.cooked = of.cooked;
            to.burnt = of.burnt;
            to.cooking_time = of.cooking_time;
            to.cooked_in_microwave = of.cooked_in_microwave;
            to.heat = of.heat;
        }
        InputFlag::InheritFreezingTime => {
            to.freezing_time = of.freezing_time;
            to.frozen = of.frozen;
        }
        _ => {}
    }
}

/// How a recipe's line wants the item it makes.
pub(crate) fn as_made(thread: &mut Thread, player: &Value, item: &ItemRef, flag: OutputFlag) -> LuaResult<()> {
    match flag {
        OutputFlag::IsBlunt => components::set_sharpness(item, 0.0).map_err(host)?,
        OutputFlag::HasOneUse => item.borrow_mut().uses = 1,
        OutputFlag::HasNoUses => item.borrow_mut().uses = 0,
        OutputFlag::SetActivated => item.borrow_mut().activated = true,
        OutputFlag::EquipSecondary => {
            let v = super::try_item_value(item)?;
            call_or(thread, player, "setSecondaryHandItem", &[v], Value::Nil)?;
        }
        // The rest is about the liquid inside, which its own code has seen to.
        _ => {}
    }
    Ok(())
}
