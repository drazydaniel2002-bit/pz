//! Small members of many classes that the game's Lua names and no other
//! module had: corpses, sprites, light switches, buildings, the cell, the
//! vehicles' keys and a few class statics.
//!
//! The public API gives the signatures; what is written here only reads or
//! changes state that the other modules own.

use crate::bind_dead_body::{dead_body_of, ISO_DEAD_BODY};
use crate::bind_java_util::list_value;
use crate::bind_world_object::borrowed;
use crate::expose::{bool_arg, expose_class, int_arg, num_arg, ClassBuilder};
use crate::item_tooltip::chr::call_or;
use pz_kahlua::{LuaError, LuaResult, NativeCall, Thread, Value};
use pz_world::save::visual::IsoDeadBody;

fn num(v: f32) -> Value {
    Value::Num(f64::from(v))
}

fn dead_bodies(t: &mut Thread) {
    let b = &expose_class(t, ISO_DEAD_BODY, None);
    fn on<R>(c: &NativeCall<'_>, f: impl FnOnce(&mut IsoDeadBody) -> R) -> LuaResult<R> {
        let body = dead_body_of(&c.arg(0)).ok_or_else(|| LuaError::runtime("expected IsoDeadBody receiver"))?;
        let mut body = body.try_borrow_mut().map_err(|_| borrowed("IsoDeadBody"))?;
        Ok(f(&mut body))
    }
    let get = |name: &'static str, f: fn(&IsoDeadBody) -> Value| {
        b.method(name, move |c| {
            let v = on(c, |b| f(b))?;
            Ok(c.push(v))
        });
    };
    get("getDeathTime", |b| num(b.death_time));
    get("isAnimalSkeleton", |b| (b.animal.is_some() && b.is_skeleton()).into());
    get("isCrawling", |b| b.crawling.into());
    get("isFakeDead", |b| b.fake_dead.into());
    get("isKilledByFall", |b| b.killed_by_fall.into());
    get("isFallOnFront", |b| b.fall_on_front.into());
    get("getReanimateTime", |b| num(b.reanimate_time));
    // `ObjectID.getObjectID()`: the number and its kind, packed.
    get("getObjectIDAsLong", |b| Value::Num(f64::from(b.object_id.0) * 256.0 + f64::from(b.object_id.1)));
    get("getInvIcon", |b| {
        let icon = Some(&b.skel_inv_icon).filter(|i| b.is_skeleton() && !i.is_empty());
        icon.map(|i| Value::from(i.as_str())).unwrap_or_default()
    });
    get("getPickUpSound", |_| Value::str("CorpsePickUp"));
    // An animal gives its parts until it is a skeleton.
    get("hasAnimalParts", |b| (b.animal.is_some() && !b.is_skeleton()).into());
    b.method("setCrawling", |c| {
        let v = bool_arg(c, 1);
        on(c, |b| b.crawling = v)?;
        Ok(0)
    });
    b.method("setDeathTime", |c| {
        let v = num_arg(c, 1) as f32;
        on(c, |b| b.death_time = v)?;
        Ok(0)
    });
    // `reanimateNow()`: due already, so the next look at the corpses of its
    // chunk raises it.
    b.method("reanimateNow", |c| {
        on(c, |b| b.reanimate_time = 0.001)?;
        Ok(0)
    });
    b.method("changeRotStage", |c| {
        let stage = int_arg(c, 1);
        on(c, |b| {
            b.zombie_rot_stage_at_death = stage;
            b.animal_rot_stage_at_death = stage;
        })?;
        Ok(0)
    });
    // The picture of a corpse is made again when its data changes.
    for name in ["invalidateCorpse", "setInvalidateNextRender", "setDoRender"] {
        b.method(name, |_| Ok(0));
    }
}

fn sprites(t: &mut Thread) {
    crate::ghost_tiles::register(t);
    let b = &expose_class(t, "zombie.iso.sprite.IsoSprite", None);
    let prop = |name: &'static str, key: &'static str| {
        b.method(name, move |c| {
            let this = c.arg(0);
            let name = call_or(c.thread, &this, "getName", &[], Value::Nil)?;
            let v = match &name {
                Value::Str(n) => crate::bind_sprites::sprite_property(n, key).flatten(),
                _ => None,
            };
            Ok(c.push(v.and_then(|v| v.parse::<i32>().ok()).unwrap_or(0)))
        });
    };
    prop("getItemHeight", "ItemHeight");
    prop("getSurface", "Surface");
    b.method("isSurfaceOffset", |c| {
        let this = c.arg(0);
        let name = call_or(c.thread, &this, "getName", &[], Value::Nil)?;
        let v = matches!(&name, Value::Str(n) if crate::bind_sprites::sprite_property(n, "IsSurfaceOffset").flatten().is_some());
        Ok(c.push(v))
    });
    for name in ["LoadSingleTexture", "getTextureForCurrentFrame"] {
        let load = name.starts_with("Load");
        b.method(name, move |c| {
            let this = c.arg(0);
            if load {
                let name = crate::ghost_tiles::name_arg(c, 1);
                crate::ghost_tiles::show(&this, name);
            }
            let texture = if load { c.arg(1) } else { call_or(c.thread, &this, "getName", &[], Value::Nil)? };
            let f = c.thread.globals().get_str("getTexture");
            let v = if texture.is_nil() || f.is_nil() { Value::Nil } else { c.thread.call1(&f, &[texture])? };
            Ok(c.push(v))
        });
    }
    b.method("PlayAnim", |_| Ok(0));
}

/// Which way the edge of a door, a window or a built one runs.
fn edges(t: &mut Thread) {
    for class in ["zombie.iso.objects.IsoThumpable", "zombie.iso.objects.IsoDoor", "zombie.iso.objects.IsoWindow"] {
        let b = &expose_class(t, class, None);
        b.method("getGridSquareEdgeFacingDirection", |c| {
            let this = c.arg(0);
            let north = call_or(c.thread, &this, "getNorth", &[], Value::Bool(false))?.truthy();
            let v = crate::bind_edge_facing::value_of(c.thread, north);
            Ok(c.push(v))
        });
    }
}

fn light_switches(t: &mut Thread) {
    let b = &expose_class(t, crate::bind_world_object::appliances::ISO_LIGHT_SWITCH, None);
    // `addLightBulb(chr, bulb)`: takes it from the hands and lights with its
    // colours; `removeLightBulb(chr)` gives it back.
    b.method("addLightBulb", |c| {
        let (this, chr, bulb) = (c.arg(0), c.arg(1), c.arg(2));
        if call_or(c.thread, &this, "hasLightBulb", &[], Value::Bool(false))?.truthy() {
            return Ok(0);
        }
        let kind = call_or(c.thread, &bulb, "getFullType", &[], Value::Nil)?;
        if kind.is_nil() {
            return Ok(0);
        }
        for (set, get) in [("setPrimaryR", "getColorRed"), ("setPrimaryG", "getColorGreen"), ("setPrimaryB", "getColorBlue")] {
            let v = call_or(c.thread, &bulb, get, &[], Value::Num(1.0))?;
            call_or(c.thread, &this, set, &[v], Value::Nil)?;
        }
        call_or(c.thread, &this, "setBulbItemRaw", &[kind], Value::Nil)?;
        let inventory = call_or(c.thread, &chr, "getInventory", &[], Value::Nil)?;
        call_or(c.thread, &inventory, "Remove", &[bulb], Value::Nil)?;
        Ok(0)
    });
    b.method("removeLightBulb", |c| {
        let (this, chr) = (c.arg(0), c.arg(1));
        let kind = call_or(c.thread, &this, "getBulbItem", &[], Value::Nil)?;
        if kind.is_nil() {
            return Ok(c.push(Value::Nil));
        }
        call_or(c.thread, &this, "setActive", &[Value::Bool(false)], Value::Nil)?;
        call_or(c.thread, &this, "setBulbItemRaw", &[Value::Nil], Value::Nil)?;
        let inventory = call_or(c.thread, &chr, "getInventory", &[], Value::Nil)?;
        let item = call_or(c.thread, &inventory, "AddItem", &[kind], Value::Nil)?;
        Ok(c.push(item))
    });
    b.method("addLightSourceFromSprite", |_| Ok(0));
}

fn places(t: &mut Thread) {
    let b = &expose_class(t, "zombie.iso.areas.IsoBuilding", None);
    b.method("getRandomRoomExcluding", |c| {
        let (this, bad) = (c.arg(0), c.arg(1));
        for _ in 0..20 {
            let room = call_or(c.thread, &this, "getRandomRoom", &[], Value::Nil)?;
            let name = call_or(c.thread, &room, "getName", &[], Value::Nil)?;
            if !call_or(c.thread, &bad, "contains", &[name], Value::Bool(false))?.truthy() {
                return Ok(c.push(room));
            }
        }
        Ok(c.push(Value::Nil))
    });
    let room = &expose_class(t, "zombie.iso.areas.IsoRoom", None);
    room.method("getLightSwitches", |c| {
        let this = c.arg(0);
        let squares = call_or(c.thread, &this, "getSquares", &[], Value::Nil)?;
        let mut out = Vec::new();
        for square in elements(&squares) {
            let objects = call_or(c.thread, &square, "getObjects", &[], Value::Nil)?;
            out.extend(elements(&objects).into_iter().filter(|o| {
                matches!(o, Value::Object(o) if o.class_name() == crate::bind_world_object::appliances::ISO_LIGHT_SWITCH)
            }));
        }
        Ok(c.push(list_value(out)))
    });
    let cell = &expose_class(t, "zombie.iso.IsoCell", None);
    for (name, method) in [("getZombieList", None), ("getObjectListForLua", Some(())), ("getObjectList", Some(()))] {
        cell.method(name, move |c| {
            let mut out = Vec::new();
            if method.is_some() {
                for i in 0..crate::bind_players::MAX_PLAYERS {
                    out.extend(crate::bind_players::player(i).map(|p| crate::bind_character_sim::character_value(&p)));
                }
            }
            out.extend(crate::zombies_at_hand::all());
            Ok(c.push(list_value(out)))
        });
    }
    for (name, edges) in [("getWidthInTiles", ("getMinX", "getMaxX")), ("getHeightInTiles", ("getMinY", "getMaxY"))] {
        cell.method(name, move |c| {
            let this = c.arg(0);
            let low = call_or(c.thread, &this, edges.0, &[], Value::Num(0.0))?.as_num().unwrap_or(0.0);
            let high = call_or(c.thread, &this, edges.1, &[], Value::Num(0.0))?.as_num().unwrap_or(0.0);
            Ok(c.push(Value::Num(high - low + 1.0)))
        });
    }
    // `getWorldX()`: the map cell (300 squares) the first player is in.
    for (name, axis) in [("getWorldX", "getX"), ("getWorldY", "getY")] {
        cell.method(name, move |c| {
            let player = crate::item_tooltip::chr::player_instance();
            let v = call_or(c.thread, &player, axis, &[], Value::Num(0.0))?.as_num().unwrap_or(0.0);
            Ok(c.push(Value::Num((v / 300.0).floor())))
        });
    }
}

fn elements(v: &Value) -> Vec<Value> {
    match v {
        Value::Object(o) => {
            o.as_any().downcast_ref::<crate::bind_java_util::JavaList>().map(|l| l.snapshot()).unwrap_or_default()
        }
        _ => Vec::new(),
    }
}

fn containers(t: &mut Thread) {
    let b = &expose_class(t, "zombie.inventory.ItemContainer", None);
    // `getBestWeapon([desc])`: the one that hurts the most and still works.
    b.method("getBestWeapon", |c| {
        let this = c.arg(0);
        let items = call_or(c.thread, &this, "getItems", &[], Value::Nil)?;
        let mut best: Option<(f64, Value)> = None;
        for item in elements(&items) {
            if !matches!(&item, Value::Object(o) if o.class_name() == "zombie.inventory.types.HandWeapon") {
                continue;
            }
            if call_or(c.thread, &item, "getCondition", &[], Value::Num(0.0))?.as_num().unwrap_or(0.0) <= 0.0 {
                continue;
            }
            let hurts = call_or(c.thread, &item, "getMaxDamage", &[], Value::Num(0.0))?.as_num().unwrap_or(0.0);
            if best.as_ref().is_none_or(|(b, _)| hurts > *b) {
                best = Some((hurts, item));
            }
        }
        Ok(c.push(best.map(|(_, i)| i).unwrap_or_default()))
    });
    // `containsAvailableFluidContainer(type)`: one of that type that is
    // empty.
    b.method("containsAvailableFluidContainer", |c| {
        let (this, kind) = (c.arg(0), c.arg(1));
        let items = call_or(c.thread, &this, "getAllTypeRecurse", &[kind], Value::Nil)?;
        for item in elements(&items) {
            let fluid = call_or(c.thread, &item, "getFluidContainer", &[], Value::Nil)?;
            if !fluid.is_nil() && call_or(c.thread, &fluid, "isEmpty", &[], Value::Bool(false))?.truthy() {
                return Ok(c.push(true));
            }
        }
        Ok(c.push(false))
    });
}

fn vehicles(t: &mut Thread) {
    let b = &expose_class(t, pz_vehicles::lua::BASE_VEHICLE_CLASS, None);
    // `createVehicleKey()`: a key that opens and starts this vehicle.
    fn key(c: &mut NativeCall<'_>) -> LuaResult<Value> {
        let this = c.arg(0);
        let f = c.thread.globals().get_str("instanceItem");
        if f.is_nil() {
            return Ok(Value::Nil);
        }
        let key = c.thread.call1(&f, &[Value::str("Base.CarKey")])?;
        let id = call_or(c.thread, &this, "getKeyId", &[], Value::Nil)?;
        call_or(c.thread, &key, "setKeyId", &[id], Value::Nil)?;
        Ok(key)
    }
    b.method("createVehicleKey", |c| {
        let v = key(c)?;
        Ok(c.push(v))
    });
    b.method("addKeyToGloveBox", |c| {
        let this = c.arg(0);
        let box_ = call_or(c.thread, &this, "getPartById", &[Value::str("GloveBox")], Value::Nil)?;
        let inside = call_or(c.thread, &box_, "getItemContainer", &[], Value::Nil)?;
        if !inside.is_nil() {
            let key = key(c)?;
            call_or(c.thread, &inside, "AddItem", &[key], Value::Nil)?;
        }
        Ok(0)
    });
    b.method("getHeadlightCanEmmitLight", |c| {
        let this = c.arg(0);
        for part in ["HeadlightLeft", "HeadlightRight"] {
            let part = call_or(c.thread, &this, "getPartById", &[Value::str(part)], Value::Nil)?;
            let works = call_or(c.thread, &part, "getCondition", &[], Value::Num(0.0))?.as_num().unwrap_or(0.0) > 0.0;
            if works && !call_or(c.thread, &part, "getInventoryItem", &[], Value::Nil)?.is_nil() {
                return Ok(c.push(true));
            }
        }
        Ok(c.push(false))
    });
    container_owner(b);
    // The hitch joins at once: there is no swinging to begin or to end.
    for name in [
        "beginAttachingTrailer", "stopAttachingTrailer", "setActiveInBullet", "setPhysicsActive", "setDebugZ", "onJump",
        "updateHasExtendOffsetForExit", "updateHasExtendOffsetForExitEnd",
    ] {
        b.method(name, |_| Ok(0));
    }
}

/// What the loot window asks the owner of any container, as an `IsoObject`:
/// neither a vehicle nor a person refuses items, and neither is a fire.
fn container_owner(b: &ClassBuilder) {
    for (name, answer) in [
        ("isItemAllowedInContainer", true),
        ("isRemoveItemAllowedFromContainer", true),
        ("isPropaneBBQ", false),
        ("hasPropaneTank", false),
        ("isFireInteractionObject", false),
        ("isLit", false),
    ] {
        b.method(name, move |c| Ok(c.push(answer)));
    }
}

fn characters(t: &mut Thread) {
    let b = &expose_class(t, crate::bind_character_sim::ISO_GAME_CHARACTER_CLASS, None);
    container_owner(b);
    // `addBasicPatch(part)`: a cotton patch over the hole of what is worn.
    b.method("addBasicPatch", |c| {
        let (this, part) = (c.arg(0), c.arg(1));
        let worn = call_or(c.thread, &this, "getWornItems", &[], Value::Nil)?;
        let n = call_or(c.thread, &worn, "size", &[], Value::Num(0.0))?.as_num().unwrap_or(0.0) as i32;
        for i in (0..n).rev() {
            let item = call_or(c.thread, &worn, "getItemByIndex", &[Value::from(i)], Value::Nil)?;
            let visual = call_or(c.thread, &item, "getVisual", &[], Value::Nil)?;
            let hole = call_or(c.thread, &visual, "getHole", &[part.clone()], Value::Num(0.0))?;
            if hole.as_num().unwrap_or(0.0) > 0.0 {
                call_or(c.thread, &visual, "setBasicPatch", &[part.clone()], Value::Nil)?;
                call_or(c.thread, &this, "resetModelNextFrame", &[], Value::Nil)?;
                break;
            }
        }
        Ok(0)
    });
    // The hair and beard start to grow again from here.
    for (name, key) in [("resetHairGrowingTime", "hairGrowth"), ("resetBeardGrowingTime", "beardGrowth")] {
        b.method(name, move |c| {
            let this = c.arg(0);
            let f = c.thread.globals().get_str("getGameTime");
            let time = if f.is_nil() { Value::Nil } else { c.thread.call1(&f, &[])? };
            let hours = call_or(c.thread, &time, "getWorldAgeHours", &[], Value::Num(0.0))?;
            if let Value::Table(data) = call_or(c.thread, &this, "getModData", &[], Value::Nil)? {
                data.set_str(key, hours);
            }
            Ok(0)
        });
    }
    b.method("Dressup", |c| {
        let (this, desc) = (c.arg(0), c.arg(1));
        call_or(c.thread, &this, "InitSpriteParts", &[desc], Value::Nil)?;
        Ok(0)
    });
    b.method("setCanShout", |c| {
        let this = c.arg(0);
        let v = c.arg(1);
        if let Value::Table(data) = call_or(c.thread, &this, "getModData", &[], Value::Nil)? {
            data.set_str("canShout", v);
        }
        Ok(0)
    });
    for name in ["PlayAnim", "addVisualDamage"] {
        b.method(name, |_| Ok(0));
    }
    for name in ["getClimbLadder", "getClimbLadderDown", "getSpriteDef"] {
        b.method(name, |c| Ok(c.push(Value::Nil)));
    }
    let p = &expose_class(t, crate::bind_character_sim::ISO_PLAYER_CLASS, None);
    p.static_fn("getInstance", |c| Ok(c.push(crate::item_tooltip::chr::player_instance())));
    p.static_fn("getCoopPVP", |c| Ok(c.push(false)));
    p.static_fn("setCoopPVP", |_| Ok(0));
    p.static_fn("getAllSavedPlayers", |c| Ok(c.push(list_value(Vec::new()))));
    p.static_fn("allPlayersDead", |c| {
        let mut any = false;
        for i in 0..crate::bind_players::MAX_PLAYERS {
            if let Some(p) = crate::bind_players::player(i) {
                any |= !p.try_borrow().map_err(|_| borrowed("IsoPlayer"))?.is_dead();
            }
        }
        Ok(c.push(!any))
    });
}

fn statics(t: &mut Thread) {
    let utils = &expose_class(t, "zombie.iso.IsoUtils", None);
    fn squared(c: &NativeCall<'_>) -> f64 {
        let half = if c.nargs() >= 6 { 3 } else { 2 };
        (0..half).map(|i| (num_arg(c, i) - num_arg(c, i + half)).powi(2)).sum()
    }
    utils.static_fn("DistanceToSquared", |c| {
        let v = squared(c);
        Ok(c.push(Value::Num(v)))
    });
    utils.static_fn("DistanceTo", |c| {
        let v = squared(c).sqrt();
        Ok(c.push(Value::Num(v)))
    });
    expose_class(t, "zombie.core.math.PZMath", None).static_fn("ceil", |c| {
        let v = num_arg(c, 0).ceil();
        Ok(c.push(Value::Num(v)))
    });
    let regions = &expose_class(t, "zombie.iso.areas.isoregion.IsoRegions", None);
    for (name, bit) in [
        ("BIT_WALL_N", 1),
        ("BIT_WALL_W", 2),
        ("BIT_PATH_WALL_N", 4),
        ("BIT_PATH_WALL_W", 8),
        ("BIT_HAS_FLOOR", 16),
        ("BIT_STAIRCASE", 32),
        ("BIT_HAS_ROOF", 64),
    ] {
        regions.field(name, Value::from(bit));
    }
    let safe = &expose_class(t, "zombie.iso.areas.SafeHouse", None);
    // Alone there are no safehouses.
    safe.static_fn("getSafehouseList", |c| Ok(c.push(list_value(Vec::new()))));
    for name in ["hasSafehouse", "getSafehouseOverlapping", "isSafeHouse"] {
        safe.static_fn(name, |c| Ok(c.push(Value::Nil)));
    }
}

fn items(t: &mut Thread) {
    let b = &expose_class(t, crate::bind_items::INVENTORY_ITEM_CLASS, None);
    // `col`: the tint the item is drawn with.
    b.method("getColor", |c| {
        let [r, g, b, a] = crate::bind_items::item_arg(c, 0)?.borrow().col;
        Ok(c.push(crate::bind_misc_classes::color_value_of(r, g, b, a)))
    });
    // The script's; an empty list without one.
    b.method("getTags", |c| {
        let this = c.arg(0);
        let script = call_or(c.thread, &this, "getScriptItem", &[], Value::Nil)?;
        let tags = call_or(c.thread, &script, "getTags", &[], Value::Nil)?;
        Ok(c.push(if tags.is_nil() { list_value(Vec::new()) } else { tags }))
    });
    b.method("getClothingItemExtra", |c| {
        let this = c.arg(0);
        let script = call_or(c.thread, &this, "getScriptItem", &[], Value::Nil)?;
        let v = call_or(c.thread, &script, "getClothingItemExtra", &[], Value::Nil)?;
        Ok(c.push(v))
    });
    b.method("getEngineLoudness", |c| {
        let script = crate::bind_items::item_arg(c, 0)?.borrow().template.script.clone();
        Ok(c.push(num(script.map_or(0.0, |s| s.0.borrow().engine_loudness))))
    });
    // Too heavy to put away: it goes to the floor when the hands need it.
    b.method("isForceDropHeavyItem", |c| {
        let kind = crate::bind_items::item_arg(c, 0)?.borrow().get_full_type();
        let kind = kind.rsplit('.').next().unwrap_or("");
        if ["Generator", "CorpseMale", "CorpseFemale", "Animal", "CorpseAnimal"].contains(&kind) {
            return Ok(c.push(true));
        }
        let this = c.arg(0);
        let heavy = match c.thread.globals().get_str("ItemTag") {
            Value::Table(tags) => tags.get_str("HEAVY_ITEM"),
            _ => Value::Nil,
        };
        let v = !heavy.is_nil() && call_or(c.thread, &this, "hasTag", &[heavy], Value::from(false))?.truthy();
        Ok(c.push(v))
    });
    let w = &expose_class(t, "zombie.inventory.types.HandWeapon", None);
    type Field = fn(&mut pz_inventory::item::WeaponData) -> &mut f32;
    for (name, field) in [("setMinDamage", (|w| &mut w.min_damage) as Field), ("setMaxDamage", |w| &mut w.max_damage)] {
        w.method(name, move |c| {
            let v = num_arg(c, 1) as f32;
            let item = crate::bind_items::item_arg(c, 0)?;
            if let pz_inventory::item::ItemKind::Weapon(w) = &mut item.borrow_mut().kind {
                *field(w) = v;
            }
            Ok(0)
        });
    }
}

fn item_visuals(t: &mut Thread) {
    let b: &ClassBuilder = &expose_class(t, "zombie.core.skinnedmodel.visual.ItemVisual", None);
    // `copyBlood(other)` and the like: part by part.
    for (name, get, set) in [("copyBlood", "getBlood", "setBlood"), ("copyDirt", "getDirt", "setDirt")] {
        b.method(name, move |c| {
            let (this, other) = (c.arg(0), c.arg(1));
            let Value::Table(kinds) = c.thread.globals().get_str("BloodBodyPartType") else { return Ok(0) };
            let from = kinds.get_str("FromIndex");
            if from.is_nil() {
                return Ok(0);
            }
            for i in 0..18 {
                let part = c.thread.call1(&from, &[Value::from(i)])?;
                let v = call_or(c.thread, &other, get, &[part.clone()], Value::Num(0.0))?;
                call_or(c.thread, &this, set, &[part, v], Value::Nil)?;
            }
            Ok(0)
        });
    }
    // `copyHoles(other)`, `copyPatches(other)`: the parts that have one.
    for (name, pairs) in [
        ("copyHoles", &[("getHole", "setHole")][..]),
        ("copyPatches", &[("getBasicPatch", "setBasicPatch"), ("getDenimPatch", "setDenimPatch"), ("getLeatherPatch", "setLeatherPatch")]),
    ] {
        b.method(name, move |c| {
            let (this, other) = (c.arg(0), c.arg(1));
            let Value::Table(kinds) = c.thread.globals().get_str("BloodBodyPartType") else { return Ok(0) };
            let from = kinds.get_str("FromIndex");
            if from.is_nil() {
                return Ok(0);
            }
            for i in 0..18 {
                let part = c.thread.call1(&from, &[Value::from(i)])?;
                for (get, set) in pairs {
                    let v = call_or(c.thread, &other, get, &[part.clone()], Value::Num(0.0))?;
                    if v.as_num().unwrap_or(0.0) > 0.0 {
                        call_or(c.thread, &this, set, &[part.clone()], Value::Nil)?;
                    }
                }
            }
            Ok(0)
        });
    }
}

/// Small things several menus and actions ask for.
fn asked_by_actions(t: &mut Thread) {
    let b = &expose_class(t, crate::bind_fluid_container::FLUID_CONTAINER_CLASS, None);
    // Only a piece of furniture of several tiles that holds a liquid is one,
    // and those are carried in parts that hold nothing.
    b.method("isMultiTileMoveable", |c| Ok(c.push(false)));
    // The item a generator is carried as: its sprite says, for the kinds
    // that are not the common one.
    let b = &expose_class(t, "zombie.iso.objects.IsoGenerator", None);
    b.method("getGeneratorItemType", |c| {
        let this = c.arg(0);
        let props = call_or(c.thread, &this, "getProperties", &[], Value::Nil)?;
        let own = call_or(c.thread, &props, "get", &[Value::str("CustomItem")], Value::Nil)?;
        Ok(c.push(if own.is_nil() { Value::str("Base.Generator") } else { own }))
    });
    // `getDrainableUsesFloat()`: how many uses it has left.
    let b = &expose_class(t, crate::bind_items::INVENTORY_ITEM_CLASS, None);
    // `getStaticModel()`: the model the hands hold; of a kind with several,
    // the one this item is.
    b.method("getStaticModel", |c| {
        let item = crate::bind_items::item_arg(c, 0)?;
        let item = item.borrow();
        let model = item.template.script.as_ref().and_then(|s| {
            let s = s.0.borrow();
            let own = usize::try_from(item.model_index).ok();
            own.and_then(|i| s.static_models_by_index.as_ref()?.get(i).cloned()).or_else(|| s.static_model.clone())
        });
        Ok(c.push(model.as_deref().map_or(Value::Nil, Value::str)))
    });
    b.method("getDrainableUsesFloat", |c| {
        let this = c.arg(0);
        let v = call_or(c.thread, &this, "getCurrentUsesFloat", &[], Value::Num(0.0))?;
        let max = call_or(c.thread, &this, "getMaxUses", &[], Value::Num(1.0))?;
        Ok(c.push(v.as_num().unwrap_or(0.0) * max.as_num().unwrap_or(1.0)))
    });
    let b = &expose_class(t, "zombie.inventory.types.HandWeapon", None);
    b.method("getChamberRoundType", |c| {
        let script = crate::bind_items::item_arg(c, 0)?.borrow().template.script.clone();
        let kind = script.and_then(|s| s.0.borrow().chamber_round_type.clone());
        Ok(c.push(kind.as_deref().map_or(Value::Nil, Value::str)))
    });
}

pub(crate) fn register(t: &mut Thread) {
    asked_by_actions(t);
    dead_bodies(t);
    sprites(t);
    edges(t);
    light_switches(t);
    places(t);
    containers(t);
    vehicles(t);
    characters(t);
    statics(t);
    item_visuals(t);
    items(t);
}
