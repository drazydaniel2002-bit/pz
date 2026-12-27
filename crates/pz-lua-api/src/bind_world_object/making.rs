//! Objects Lua makes for the map (doors, windows, curtains, radios,
//! mannequins, broken glass), the blows it gives them, forcing them open,
//! and the fields of what players build that had no binding.
//!
//! The public API gives the signatures; a door or window made here is not
//! locked, unlike the ones the map brings.

use super::construction::get_square;
use super::*;
use crate::bind_character_sim::{chr_from_value, fire_event};
use crate::expose::{bool_arg, expose_class, int_arg, num_arg, str_arg, ClassBuilder};
use crate::item_tooltip::chr::call_or;
use pz_kahlua::NativeCall;
use pz_world::objects::{IsoCurtain, IsoMannequin, IsoThumpable, ObjectSprite};
use pz_world::ObjectSlot;

const DOOR: &str = "zombie.iso.objects.IsoDoor";
const WINDOW: &str = "zombie.iso.objects.IsoWindow";
const THUMPABLE: &str = "zombie.iso.objects.IsoThumpable";

/// A finished object, on the square of argument `at` when there is one.
fn made(c: &mut NativeCall<'_>, at: usize, kind: ObjectKind, sprite: ObjectSprite) -> LuaResult<usize> {
    let mut body = IsoObject::new(0, kind, None);
    body.sprite = sprite;
    let square = c.arg(at);
    if !square.is_nil() {
        let (_, sq) = get_square(&square)?;
        body.replace_square(Some(&sq), &mut pz_entity::RetiredComponents::new());
    }
    let v = object_value(ObjectSlot::new(body).owner_slot())?;
    Ok(c.push(v))
}

/// A sprite argument: the sprite, its name, or its number.
fn sprite_arg(c: &NativeCall<'_>, i: usize) -> LuaResult<ObjectSprite> {
    match c.arg(i) {
        Value::Str(name) => construction::named_sprite(&name),
        Value::Nil => Ok(ObjectSprite::default()),
        Value::Num(n) => {
            let manager = crate::bind_sprites::manager()?;
            let m = manager.try_borrow().map_err(|_| borrowed("IsoSpriteManager"))?;
            Ok(m.idx_by_id(n as i32).map_or(ObjectSprite::default(), ObjectSprite::Tile))
        }
        v => crate::bind_sprites::object_sprite_argument(&v),
    }
}
fn tile_of(sprite: &ObjectSprite) -> LuaResult<usize> {
    match sprite {
        ObjectSprite::Tile(i) => Ok(*i),
        _ => Err(LuaError::runtime("the object needs a tile sprite")),
    }
}

/// A sprite argument that is a tile of the map.
fn tile_arg(c: &NativeCall<'_>, i: usize) -> LuaResult<(ObjectSprite, Option<usize>)> {
    let sprite = sprite_arg(c, i)?;
    let tile = tile_of(&sprite).ok();
    Ok((sprite, tile))
}

/// `new(cell, square, sprite)` of cookers, laundry, jukeboxes, hearths and
/// lamps, and `IsoTree.new(square, sprite)`: what players put down again.
fn appliances(t: &mut Thread) {
    type Make = fn() -> ObjectKind;
    let plain: [(&'static str, Make); 6] = [
        ("zombie.iso.objects.IsoStove", || ObjectKind::Stove(Default::default())),
        ("zombie.iso.objects.IsoClothingWasher", || ObjectKind::ClothingWasher(Default::default())),
        ("zombie.iso.objects.IsoClothingDryer", || ObjectKind::ClothingDryer(Default::default())),
        ("zombie.iso.objects.IsoCombinationWasherDryer", || ObjectKind::CombinationWasherDryer(Default::default())),
        ("zombie.iso.objects.IsoStackedWasherDryer", || ObjectKind::StackedWasherDryer(Default::default())),
        ("zombie.iso.objects.IsoJukebox", || ObjectKind::Jukebox),
    ];
    for (class, make) in plain {
        let b = expose_class(t, class, Some(ISO_OBJECT));
        b.static_fn("new", move |c| {
            let sprite = sprite_arg(c, 2)?;
            made(c, 1, make(), sprite)
        });
    }
    let made_with = |c: &mut NativeCall<'_>, mut body: IsoObject, sprite: ObjectSprite| -> LuaResult<usize> {
        let square = c.arg(1);
        body.sprite = sprite;
        if !square.is_nil() {
            body.replace_square(Some(&get_square(&square)?.1), &mut pz_entity::RetiredComponents::new());
        }
        Ok(c.push(object_value(ObjectSlot::new(body).owner_slot())?))
    };
    let fault = |class: &'static str| move |e| LuaError::runtime(format!("{class}: {e}"));
    let fireplace = expose_class(t, "zombie.iso.objects.IsoFireplace", Some(ISO_OBJECT));
    fireplace.static_fn("new", move |c| {
        let (sprite, tile) = tile_arg(c, 2)?;
        let mut body = IsoObject::new(0, ObjectKind::Fireplace(Default::default()), None);
        if let Some(tile) = tile {
            let manager = crate::bind_sprites::manager()?;
            let m = manager.try_borrow().map_err(|_| borrowed("IsoSpriteManager"))?;
            pz_world::cell_loader::fireplace_from_sprite(&m, tile, &mut body).map_err(fault("IsoFireplace"))?;
        }
        made_with(c, body, sprite)
    });
    let barbecue = expose_class(t, "zombie.iso.objects.IsoBarbecue", Some(ISO_OBJECT));
    barbecue.static_fn("new", move |c| {
        let (sprite, tile) = tile_arg(c, 2)?;
        let mut body = IsoObject::new(0, ObjectKind::Barbecue(Default::default()), None);
        if let Some(tile) = tile {
            let manager = crate::bind_sprites::manager()?;
            let mut m = manager.try_borrow_mut().map_err(|_| borrowed("IsoSpriteManager"))?;
            let made = pz_world::cell_loader::barbecue_from_sprite(&mut m, &mut crate::bind_fire::LuaFireRand, tile, &mut body);
            body.kind = ObjectKind::Barbecue(made.map_err(fault("IsoBarbecue"))?);
        }
        made_with(c, body, sprite)
    });
    let lamp = expose_class(t, "zombie.iso.objects.IsoLightSwitch", Some(ISO_OBJECT));
    lamp.static_fn("new", move |c| {
        let (sprite, tile) = tile_arg(c, 2)?;
        let room = c.arg(3).as_num().map_or(-1, |n| n as i64);
        let mut switch = pz_world::objects::IsoLightSwitch::default();
        if let Some(tile) = tile {
            let manager = crate::bind_sprites::manager()?;
            let m = manager.try_borrow().map_err(|_| borrowed("IsoSpriteManager"))?;
            switch = pz_world::cell_loader::light_switch_from_sprite(&m, tile, room).map_err(fault("IsoLightSwitch"))?;
        }
        made(c, 1, ObjectKind::LightSwitch(switch), sprite)
    });
    lamp.method("addLightSourceFromSprite", move |c| {
        let object = receiver_object(c)?;
        let mut body = object.try_borrow_mut().map_err(|_| borrowed("IsoLightSwitch"))?;
        let Some(pos) = body.square_slot().map(|sq| { let sq = sq.borrow(); (sq.x, sq.y, sq.z) }) else { return Ok(0) };
        let Ok(tile) = tile_of(&body.sprite) else { return Ok(0) };
        let manager = crate::bind_sprites::manager()?;
        let m = manager.try_borrow().map_err(|_| borrowed("IsoSpriteManager"))?;
        let light = pz_world::cell_loader::light_from_sprite(&m, tile, pos).map_err(fault("IsoLightSwitch"))?;
        if let ObjectKind::LightSwitch(switch) = &mut body.kind {
            switch.lights.extend(light);
        }
        Ok(0)
    });
    let tree = expose_class(t, "zombie.iso.objects.IsoTree", Some(ISO_OBJECT));
    tree.static_fn("new", |c| {
        let (sprite, tile) = tile_arg(c, 1)?;
        let mut size = 4;
        if let Some(tile) = tile {
            let manager = crate::bind_sprites::manager()?;
            let m = manager.try_borrow().map_err(|_| borrowed("IsoSpriteManager"))?;
            size = m.prop(&m.sprites[tile], "tree").and_then(|v| v.parse().ok()).unwrap_or(size).clamp(1, 8);
        }
        // The table of logs per size belongs to the world; this is near it.
        let log_yield = (size * 3 / 4).max(1);
        let kind = pz_world::objects::IsoTree { size, log_yield, damage: ((log_yield - 1) * 80).max(40) };
        made(c, 0, ObjectKind::Tree(kind), sprite)
    });
}

fn constructors(t: &mut Thread) {
    let door = expose_class(t, DOOR, Some(ISO_OBJECT));
    // `IsoDoor.new(cell, square, sprite, north[, table])`.
    door.static_fn("new", |c| {
        let sprite = sprite_arg(c, 2)?;
        let manager = crate::bind_sprites::manager()?;
        let door = {
            let m = manager.try_borrow().map_err(|_| borrowed("IsoSpriteManager"))?;
            pz_world::cell_loader::door_from_sprite(&m, tile_of(&sprite)?, bool_arg(c, 3))
        }
        .map_err(|e| LuaError::runtime(format!("IsoDoor: {e}")))?;
        made(c, 1, ObjectKind::Door(door), sprite)
    });
    let window = expose_class(t, WINDOW, Some(ISO_OBJECT));
    window.static_fn("new", |c| {
        let sprite = sprite_arg(c, 2)?;
        let manager = crate::bind_sprites::manager()?;
        let window = {
            let mut m = manager.try_borrow_mut().map_err(|_| borrowed("IsoSpriteManager"))?;
            pz_world::cell_loader::window_from_sprite(&mut m, tile_of(&sprite)?, bool_arg(c, 3))
        }
        .map_err(|e| LuaError::runtime(format!("IsoWindow: {e}")))?;
        made(c, 1, ObjectKind::Window(window), sprite)
    });
    let frame = expose_class(t, "zombie.iso.objects.IsoWindowFrame", Some(ISO_OBJECT));
    frame.static_fn("new", |c| {
        let (sprite, north) = (sprite_arg(c, 2)?, bool_arg(c, 3));
        made(c, 1, ObjectKind::WindowFrame { north }, sprite)
    });
    let curtain = expose_class(t, "zombie.iso.objects.IsoCurtain", Some(ISO_OBJECT));
    // `IsoCurtain.new(cell, square, sprite, north[, table])`: closed, with
    // its open sprite four tiles on.
    curtain.static_fn("new", |c| {
        let (sprite, north) = (sprite_arg(c, 2)?, bool_arg(c, 3));
        let closed = tile_of(&sprite)?;
        let manager = crate::bind_sprites::manager()?;
        let open = {
            let m = manager.try_borrow().map_err(|_| borrowed("IsoSpriteManager"))?;
            m.sprite_with_offset(closed, 4).ok().flatten()
        };
        let kind = ObjectKind::Curtain(IsoCurtain {
            north,
            health: 100,
            max_health: 100,
            closed_sprite: Some(closed),
            open_sprite: open,
            ..Default::default()
        });
        made(c, 1, kind, sprite)
    });
    for (class, tv) in [("zombie.iso.objects.IsoRadio", false), ("zombie.iso.objects.IsoTelevision", true)] {
        let b = expose_class(t, class, Some("zombie.iso.objects.IsoWaveSignal"));
        b.static_fn("new", move |c| {
            let sprite = sprite_arg(c, 2)?;
            let data = pz_world::objects::DeviceData::default();
            made(c, 1, if tv { ObjectKind::Television(data) } else { ObjectKind::Radio(data) }, sprite)
        });
    }
    appliances(t);
    let mannequin = expose_class(t, "zombie.iso.objects.IsoMannequin", Some(ISO_OBJECT));
    mannequin.static_fn("new", |c| {
        let sprite = sprite_arg(c, 2)?;
        made(c, 1, ObjectKind::Mannequin(Box::new(IsoMannequin::new(BODY_PARTS))), sprite)
    });
    mannequin.method("getMannequinScriptName", |c| {
        let object = receiver_object(c)?;
        let name = match &object.try_borrow().map_err(|_| borrowed("IsoMannequin"))?.kind {
            ObjectKind::Mannequin(m) => m.mannequin_script_name.clone(),
            _ => None,
        };
        Ok(c.push(name.map(Value::from).unwrap_or_default()))
    });
    mannequin.method("setMannequinScriptName", |c| {
        let name = str_arg(c, 1).map(|s| s.to_string());
        let object = receiver_object(c)?;
        if let ObjectKind::Mannequin(m) = &mut object.try_borrow_mut().map_err(|_| borrowed("IsoMannequin"))?.kind {
            m.mannequin_script_name = name;
        }
        Ok(0)
    });
    let glass = expose_class(t, "zombie.iso.objects.IsoBrokenGlass", Some(ISO_OBJECT));
    glass.static_fn("new", |c| {
        let pick = crate::bind_misc::random_below(4);
        let sprite = construction::named_sprite(&format!("brokenglass_1_{pick}"))?;
        let mut body = IsoObject::new(0, ObjectKind::BrokenGlass, None);
        body.sprite = sprite;
        Ok(c.push(object_value(ObjectSlot::new(body).owner_slot())?))
    });
    let object = expose_class(t, ISO_OBJECT, None);
    object.static_fn("getNew", |c| {
        let body = IsoObject::new(0, ObjectKind::Object, None);
        Ok(c.push(object_value(ObjectSlot::new(body).owner_slot())?))
    });
}

/// `BloodBodyPartType.MAX.index()`.
const BODY_PARTS: usize = 18;

/// `object.WeaponHit(owner, weapon)` of any object that can be hit.
fn weapon_hit(c: &mut NativeCall<'_>) -> LuaResult<usize> {
    let (this, owner, weapon) = (c.arg(0), c.arg(1), c.arg(2));
    let Some(target) = object_ref(&this)? else { return Ok(0) };
    let Some(actor) = chr_from_value(&owner) else { return Ok(0) };
    let blow = match crate::bind_items::item_arg_value(&weapon) {
        Some(item) => {
            let sm = crate::bind_registry::shared_script_manager();
            let item = item.try_borrow().map_err(|_| borrowed("HandWeapon"))?;
            pz_characters::character::state::cx::ObjectBlow::of(&sm, &item)
        }
        None => Default::default(),
    };
    let tree = matches!(
        receiver_object(c)?.try_borrow().map_err(|_| borrowed("IsoObject"))?.kind,
        ObjectKind::Tree(_)
    );
    let thumper = crate::world_actions::thumper_of(&actor)?;
    crate::world_actions::act(c.thread, Some(&actor), |a| {
        if tree {
            a.blow_on_tree(target, &thumper, &blow)
        } else {
            a.blow_on(target, &thumper, true, &blow)
        }
    })?;
    if tree {
        fire_event(c.thread, "OnWeaponHitTree", &[owner, weapon]);
    }
    Ok(0)
}

/// Opening by strength: a locked door gives way, a window too.
fn forcing(t: &mut Thread) {
    for class in [DOOR, WINDOW, THUMPABLE] {
        let b = expose_class(t, class, Some(ISO_OBJECT));
        // Nothing to force when it is open or a barricade holds it.
        b.method("isNotValidForForcing", |c| {
            let this = c.arg(0);
            let open = call_or(c.thread, &this, "IsOpen", &[], Value::Bool(false))?.truthy();
            let barricaded = call_or(c.thread, &this, "isBarricaded", &[], Value::Bool(false))?.truthy();
            Ok(c.push(open || barricaded))
        });
        b.method("getBaseForceOpenChance", |c| {
            let owner = c.arg(1);
            let v = call_or(c.thread, &owner, "getBaseForceOpenChance", &[], Value::Num(5.0))?;
            Ok(c.push(v))
        });
        b.method("forceOpen", move |c| {
            let (this, owner) = (c.arg(0), c.arg(1));
            for name in ["setLockedByKey", "setLocked", "setIsLocked"] {
                call_or(c.thread, &this, name, &[Value::Bool(false)], Value::Nil)?;
            }
            let open = if class == WINDOW { "ToggleWindow" } else { "ToggleDoor" };
            call_or(c.thread, &this, open, &[owner], Value::Nil)?;
            Ok(0)
        });
        // The frame suffers whether it opens or not.
        for name in ["failForceOpen", "forceStruggleDamage"] {
            b.method(name, |c| {
                let this = c.arg(0);
                let health = call_or(c.thread, &this, "getHealth", &[], Value::Nil)?;
                if let Some(h) = health.as_num() {
                    call_or(c.thread, &this, "setHealth", &[Value::Num((h - 5.0).max(1.0))], Value::Nil)?;
                }
                Ok(0)
            });
        }
        b.method("canClimbOver", |c| {
            let this = c.arg(0);
            let v = call_or(c.thread, &this, "isHoppable", &[], Value::Bool(false))?;
            Ok(c.push(v))
        });
        b.method("addRandomBarricades", |c| {
            let this = c.arg(0);
            let barricade = barricade(c.thread, &this)?;
            for _ in 0..=crate::bind_misc::random_below(4) {
                call_or(c.thread, &barricade, "addPlank", &[Value::Nil, Value::Nil], Value::Nil)?;
            }
            Ok(0)
        });
        // `addBarricadesFromCraftRecipe(chr, items, recipeData, opposite)`:
        // a new barricade with the pieces the recipe used.
        b.method("addBarricadesFromCraftRecipe", |c| {
            let (this, chr, items) = (c.arg(0), c.arg(1), c.arg(2));
            let across = c.arg(4).truthy();
            let barricade = barricade_on(c.thread, &this, across)?;
            let n = call_or(c.thread, &items, "size", &[], Value::Num(0.0))?.as_num().unwrap_or(0.0) as i32;
            for i in 0..n {
                let item = call_or(c.thread, &items, "get", &[Value::from(i)], Value::Nil)?;
                let kind = call_or(c.thread, &item, "getType", &[], Value::Nil)?;
                let piece = match &kind {
                    Value::Str(s) if s.to_string() == "SheetMetal" => "addMetal",
                    Value::Str(s) if s.to_string().contains("Bar") => "addMetalBar",
                    _ => "addPlank",
                };
                call_or(c.thread, &barricade, piece, &[chr.clone(), item], Value::Nil)?;
            }
            Ok(c.push(barricade))
        });
        b.method("addBarricadesDebug", |c| {
            let (this, planks, metal) = (c.arg(0), int_arg(c, 1), bool_arg(c, 2));
            let barricade = barricade(c.thread, &this)?;
            let piece = if metal { "addMetal" } else { "addPlank" };
            for _ in 0..if metal { 1 } else { planks } {
                call_or(c.thread, &barricade, piece, &[Value::Nil, Value::Nil], Value::Nil)?;
            }
            Ok(c.push(barricade))
        });
    }
}
fn barricade(t: &mut Thread, object: &Value) -> LuaResult<Value> {
    barricade_on(t, object, false)
}

/// The barricade of an opening on its own side, or `across` it; made if it
/// has none.
fn barricade_on(t: &mut Thread, object: &Value, across: bool) -> LuaResult<Value> {
    let Value::Table(class) = t.globals().get_str("IsoBarricade") else { return Ok(Value::Nil) };
    let f = class.get_str("AddBarricadeToObject");
    if f.is_nil() {
        return Ok(Value::Nil);
    }
    t.call1(&f, &[object.clone(), Value::Bool(across)])
}

fn with_built<R>(c: &NativeCall<'_>, f: impl FnOnce(&mut IsoThumpable) -> R) -> LuaResult<Option<R>> {
    let object = receiver_object(c)?;
    let mut body = object.try_borrow_mut().map_err(|_| borrowed("IsoThumpable"))?;
    Ok(match &mut body.kind {
        ObjectKind::Thumpable(t) => Some(f(t)),
        _ => None,
    })
}
fn built_get(b: &ClassBuilder, name: &'static str, f: fn(&IsoThumpable) -> Value) {
    b.method(name, move |c| {
        let v = with_built(c, |t| f(t))?.unwrap_or_default();
        Ok(c.push(v))
    });
}
fn built_set(b: &ClassBuilder, name: &'static str, f: fn(&mut IsoThumpable, &NativeCall<'_>)) {
    b.method(name, move |c| {
        with_built(c, |t| f(t, c))?;
        Ok(0)
    });
}

/// The type of an item from its number in the save.
fn fuel_name(id: i16) -> Option<String> {
    crate::bind_items::with_factory_env(|env, _| env.full_type(id))
}

/// The lamp somebody built and the locks of what they built.
fn built(t: &mut Thread) {
    let b = &expose_class(t, THUMPABLE, Some(ISO_OBJECT));
    b.static_fn("GetBreakFurnitureSound", |c| {
        let name = str_arg(c, 0).unwrap_or_else(|| "".into());
        let manager = crate::bind_sprites::manager()?;
        let m = manager.try_borrow().map_err(|_| borrowed("IsoSpriteManager"))?;
        let sprite = m.named_map.get(&*name).map(|&i| &m.sprites[i]);
        let sound = IsoThumpable::furniture_break_sound(sprite, &m);
        Ok(c.push(sound))
    });
    built_get(b, "getLifeLeft", |t| Value::Num(f64::from(t.life_left)));
    built_set(b, "setLifeLeft", |t, c| t.life_left = num_arg(c, 1) as f32);
    built_get(b, "getLifeDelta", |t| Value::Num(f64::from(t.life_delta)));
    built_get(b, "getLightSourceRadius", |t| Value::from(t.light_source_radius));
    built_get(b, "getLightSourceXOffset", |t| Value::from(t.light_source_x_offset));
    built_get(b, "getLightSourceYOffset", |t| Value::from(t.light_source_y_offset));
    built_get(b, "getLightSourceLife", |t| Value::from(t.light_source_life));
    built_get(b, "isLightSourceOn", |t| t.light_source_on.into());
    built_get(b, "getLightSourceFuel", |t| {
        let name = t.light_source_fuel.and_then(fuel_name);
        name.map(Value::from).unwrap_or_default()
    });
    built_set(b, "setHaveFuel", |t, c| t.have_fuel = bool_arg(c, 1));
    built_set(b, "setHoppable", |t, c| t.is_hoppable = bool_arg(c, 1));
    built_set(b, "setCanBeLockByPadlock", |t, c| t.can_be_lock_by_padlock = bool_arg(c, 1));
    built_get(b, "canBeLockByPadlock", |t| t.can_be_lock_by_padlock.into());
    built_get(b, "isLockedByPadlock", |t| t.locked_by_padlock.into());
    built_get(b, "getLockedByCode", |t| Value::from(t.locked_by_code));
    built_set(b, "setLockedByPadlock", |t, c| t.locked_by_padlock = bool_arg(c, 1));
    built_set(b, "setLockedByCode", |t, c| t.locked_by_code = int_arg(c, 1));
    built_set(b, "setPaintable", |t, c| t.paintable = bool_arg(c, 1));
    built_set(b, "setThumpSound", |t, c| {
        t.thump_sound = str_arg(c, 1).map(|s| s.to_string()).unwrap_or_default();
    });
    // `toggleLightSource(on)`: on only with fuel.
    b.method("toggleLightSource", |c| {
        let on = bool_arg(c, 1);
        with_built(c, |t| t.light_source_on = on && t.have_fuel)?;
        let this = c.arg(0);
        call_or(c.thread, &this, "transmitCompleteItemToClients", &[], Value::Nil)?;
        Ok(0)
    });
    // `createLightSource(radius, x, y, z, life, fuel, baseItem, chr)`.
    b.method("createLightSource", |c| {
        let (radius, x, y, life) = (int_arg(c, 1), int_arg(c, 2), int_arg(c, 3), int_arg(c, 5));
        let fuel = str_arg(c, 6).map(|n| crate::bind_items::with_factory_env(|env, _| env.registry_id(&n)));
        let base = crate::bind_items::item_arg_value(&c.arg(7));
        let left = base.map_or(1.0, |i| i.try_borrow().map_or(1.0, |i| i.get_current_uses_float()));
        with_built(c, |t| {
            t.light_source_radius = radius;
            t.light_source_x_offset = x;
            t.light_source_y_offset = y;
            t.light_source_life = life;
            t.light_source_fuel = fuel;
            t.life_left = left;
            t.have_fuel = left > 0.0;
            t.light_source_on = true;
        })?;
        Ok(0)
    });
    // `insertNewFuel(item, chr)`: takes the item; gives back what was in.
    b.method("insertNewFuel", |c| {
        let (this, item, chr) = (c.arg(0), c.arg(1), c.arg(2));
        let old = call_or(c.thread, &this, "removeCurrentFuel", &[chr.clone()], Value::Nil)?;
        if let Some(new) = crate::bind_items::item_arg_value(&item) {
            let left = new.try_borrow().map_or(1.0, |i| i.get_current_uses_float());
            with_built(c, |t| {
                t.life_left = left;
                t.have_fuel = true;
            })?;
            let inventory = call_or(c.thread, &chr, "getInventory", &[], Value::Nil)?;
            call_or(c.thread, &inventory, "Remove", &[item], Value::Nil)?;
        }
        Ok(c.push(old))
    });
    b.method("removeCurrentFuel", |c| {
        let chr = c.arg(1);
        let was = with_built(c, |t| {
            let had = t.have_fuel.then_some((t.light_source_fuel, t.life_left));
            t.have_fuel = false;
            t.light_source_on = false;
            t.life_left = 0.0;
            had
        })?;
        let Some(Some((Some(fuel), left))) = was else { return Ok(c.push(Value::Nil)) };
        let Some(name) = fuel_name(fuel) else { return Ok(c.push(Value::Nil)) };
        let inventory = call_or(c.thread, &chr, "getInventory", &[], Value::Nil)?;
        let item = call_or(c.thread, &inventory, "AddItem", &[Value::from(name)], Value::Nil)?;
        call_or(c.thread, &item, "setCurrentUsesFloat", &[Value::Num(f64::from(left))], Value::Nil)?;
        Ok(c.push(item))
    });
}

/// Where an item lies on its square.
fn floor(t: &mut Thread) {
    let b = &expose_class(t, WORLD_INVENTORY_OBJECT, Some(ISO_OBJECT));
    fn with<R>(
        c: &NativeCall<'_>,
        f: impl FnOnce(&mut pz_world::objects::IsoWorldInventoryObject) -> R,
    ) -> LuaResult<Option<R>> {
        let object = receiver_object(c)?;
        let body = object.try_borrow().map_err(|_| borrowed("IsoWorldInventoryObject"))?;
        Ok(match &body.kind {
            ObjectKind::WorldInventory(w) => Some(f(&mut w.borrow_mut())),
            _ => None,
        })
    }
    type Field = fn(&mut pz_world::objects::IsoWorldInventoryObject) -> &mut f32;
    let fields: [(&str, &str, &str, Field, usize); 3] = [
        ("getOffX", "setOffX", "getWorldPosX", |w| &mut w.xoff, 0),
        ("getOffY", "setOffY", "getWorldPosY", |w| &mut w.yoff, 1),
        ("getOffZ", "setOffZ", "getWorldPosZ", |w| &mut w.zoff, 2),
    ];
    for (get, set, world, field, axis) in fields {
        b.method(get, move |c| {
            let v = with(c, |w| *field(w))?.unwrap_or(0.0);
            Ok(c.push(Value::Num(f64::from(v))))
        });
        b.method(set, move |c| {
            let v = num_arg(c, 1) as f32;
            with(c, |w| *field(w) = v)?;
            Ok(0)
        });
        b.method(world, move |c| {
            let v = with(c, |w| *field(w))?.unwrap_or(0.0);
            let this = c.arg(0);
            let square = match object_from_value(&this) {
                Some(o) => crate::bind_world::square_coords(&object_square(o)?),
                None => None,
            };
            let base = square.map_or(0, |(x, y, z)| [x, y, z][axis]);
            Ok(c.push(Value::Num(f64::from(base as f32 + v))))
        });
    }
    // `getItem()`: the item that lies there.
    b.method("getItem", |c| {
        let item = with(c, |w| w.item.item_ref())?.flatten();
        Ok(c.push(item.map_or(Value::Nil, |i| crate::bind_items::item_value(&i))))
    });
    b.method("setExtendedPlacement", |c| {
        let v = bool_arg(c, 1);
        with(c, |w| w.extended_placement = v)?;
        Ok(0)
    });
    b.method("setIgnoreRemoveSandbox", |c| {
        let v = bool_arg(c, 1);
        with(c, |w| w.ignore_remove_sandbox = v)?;
        Ok(0)
    });
    // A packet of a multiplayer game.
    b.method("syncExtendedPlacement", |_| Ok(0));
    b.method("isPureWater", |c| {
        let (this, tainted) = (c.arg(0), c.arg(1));
        let item = call_or(c.thread, &this, "getItem", &[], Value::Nil)?;
        let v = call_or(c.thread, &item, "isPureWater", &[tainted], Value::Bool(false))?;
        Ok(c.push(v))
    });
}

fn anything(t: &mut Thread) {
    let b = &expose_class(t, ISO_OBJECT, None);
    b.method("WeaponHit", weapon_hit);
    for class in [
        DOOR, WINDOW, THUMPABLE, WORLD_INVENTORY_OBJECT, "zombie.iso.objects.IsoTree",
        "zombie.iso.objects.IsoCompost", "zombie.iso.objects.IsoBarricade",
    ] {
        expose_class(t, class, Some(ISO_OBJECT)).method("WeaponHit", weapon_hit);
    }
    // `WeaponHitEffects(owner, weapon)`: the sound of the chop alone; the
    // damage comes with `WeaponHit`.
    expose_class(t, "zombie.iso.objects.IsoTree", Some(ISO_OBJECT)).method("WeaponHitEffects", |c| {
        let owner = c.arg(1);
        call_or(c.thread, &owner, "playSound", &[Value::str("ChopTree")], Value::Nil)?;
        Ok(0)
    });
    b.method("createContainersFromSpriteProperties", |c| {
        let object = receiver_object(c)?;
        let manager = crate::bind_sprites::manager()?;
        let m = manager.try_borrow().map_err(|_| borrowed("IsoSpriteManager"))?;
        let mut body = object.try_borrow_mut().map_err(|_| borrowed("IsoObject"))?;
        if body.container_count() == 0 {
            pz_world::cell_loader::create_containers_from_sprite_properties(&m, &mut body)
                .map_err(|e| LuaError::runtime(format!("createContainersFromSpriteProperties: {e}")))?;
        }
        Ok(0)
    });
    b.method("getGameEntityType", |c| Ok(c.push(crate::expose::enum_value("zombie.entity.GameEntityType", "IsoObject"))));
    b.method("getChildSprites", |c| {
        let this = c.arg(0);
        let v = call_or(c.thread, &this, "getAttachedAnimSprite", &[], Value::Nil)?;
        Ok(c.push(if v.is_nil() { crate::bind_java_util::list_value(Vec::new()) } else { v }))
    });
    // What turned: its containers stay, its neighbours look again.
    b.method("afterRotated", |c| {
        let this = c.arg(0);
        call_or(c.thread, &this, "invalidateRenderChunkLevel", &[Value::Num(4.0)], Value::Nil)?;
        Ok(0)
    });
    // `setIsUnplugged`: an appliance off the mains, kept with the object.
    b.method("canUnplug", |c| {
        let object = receiver_object(c)?;
        let v = matches!(
            object.try_borrow().map_err(|_| borrowed("IsoObject"))?.kind,
            ObjectKind::Radio(_) | ObjectKind::Television(_) | ObjectKind::Stove(_) | ObjectKind::Jukebox
                | ObjectKind::ClothingDryer(_) | ObjectKind::ClothingWasher(_)
        );
        Ok(c.push(v))
    });
    b.method("isUnplugged", |c| {
        let this = c.arg(0);
        let data = call_or(c.thread, &this, "getModData", &[], Value::Nil)?;
        let v = matches!(&data, Value::Table(t) if t.get_str("unplugged").truthy());
        Ok(c.push(v))
    });
    b.method("setIsUnplugged", |c| {
        let (this, on) = (c.arg(0), bool_arg(c, 1));
        let data = call_or(c.thread, &this, "getModData", &[], Value::Nil)?;
        if let Value::Table(t) = &data {
            t.set_str("unplugged", if on { Value::Bool(true) } else { Value::Nil });
        }
        Ok(0)
    });
    for name in ["setDoRender", "setOutlineThickness", "setSatChair"] {
        b.method(name, |_| Ok(0));
    }
    b.method("isCanPath", |c| {
        let this = c.arg(0);
        let solid = call_or(c.thread, &this, "isBlockAllTheSquare", &[], Value::Bool(false))?.truthy();
        Ok(c.push(!solid))
    });
}

pub(super) fn register(t: &mut Thread) {
    constructors(t);
    forcing(t);
    built(t);
    floor(t);
    anything(t);
}
