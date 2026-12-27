//! What an item answers from its script (its sounds, how it pours, how long
//! it takes to cook), and the pages, stains and patches that the actions
//! read and change.

use super::deeds::{read, write};
use super::{part_arg, this, GAME_ENTITY_CLASS, INVENTORY_ITEM_CLASS};
use crate::expose::{bool_arg, expose_class, int_arg, num_arg, str_arg};
use crate::item_tooltip::chr::call_or;
use pz_inventory::item::ItemKind;
use pz_inventory::InventoryItem;
use pz_kahlua::{Thread, Value};

const CLOTHING: &str = "zombie.inventory.types.Clothing";
const WEAPON: &str = "zombie.inventory.types.HandWeapon";
const LITERATURE: &str = "zombie.inventory.types.Literature";

/// The getters that hand back what the script says.
const OF_SCRIPT: [&str; 22] = [
    "getConditionLowerChance", "getDigType", "getDoubleClickRecipe", "getDropSound", "getFabricType",
    "getFillFromDispenserSound", "getFillFromLakeSound", "getFillFromTapSound", "getFillFromToiletSound",
    "getFireFuelRatio", "getIconsForTexture", "getItemAfterCleaning", "getMinutesToBurn", "getMinutesToCook",
    "getPlaceMultipleSound", "getPlaceOneSound", "getPourType", "hasResearchableRecipes", "isIsCookable", "isSpice",
    "isVisualAid", "getMapID",
];
/// Those of a weapon.
const OF_WEAPON: [&str; 12] = [
    "getDoorHitSound", "getEjectAmmoSound", "getEjectAmmoStartSound", "getEjectAmmoStopSound", "getEnduranceMod",
    "getInsertAmmoSound", "getInsertAmmoStartSound", "getInsertAmmoStopSound", "getSoundRadius", "getSoundVolume",
    "getSwingSound", "isUseEndurance",
];

fn literature(i: &InventoryItem) -> i32 {
    match &i.kind {
        ItemKind::Literature(l) => l.already_read_pages,
        _ => 0,
    }
}

pub(super) fn register(t: &mut Thread) {
    let b = &expose_class(t, INVENTORY_ITEM_CLASS, Some(GAME_ENTITY_CLASS));
    let w = &expose_class(t, WEAPON, Some(INVENTORY_ITEM_CLASS));
    let l = &expose_class(t, LITERATURE, Some(INVENTORY_ITEM_CLASS));
    for (b, name) in OF_SCRIPT.iter().map(|n| (b, n)).chain(OF_WEAPON.iter().map(|n| (w, n))).chain([(l, &"getReadType")]) {
        b.method(name, move |c| {
            let this = c.arg(0);
            let script = call_or(c.thread, &this, "getScriptItem", &[], Value::Nil)?;
            let v = call_or(c.thread, &script, name, &[], Value::Nil)?;
            Ok(c.push(v))
        });
    }
    // Those with an argument.
    for name in ["getReplaceType", "getSoundByID", "getResearchableRecipes"] {
        b.method(name, move |c| {
            let this = c.arg(0);
            let args: Vec<Value> = (1..c.nargs()).map(|i| c.arg(i)).collect();
            let script = call_or(c.thread, &this, "getScriptItem", &[], Value::Nil)?;
            let v = call_or(c.thread, &script, name, &args, Value::Nil)?;
            Ok(c.push(v))
        });
    }
    write(b, "setCustomColor", |i, c| i.custom_color = bool_arg(c, 1));
    write(b, "setCustomName", |i, c| i.custom_name = bool_arg(c, 1));
    write(b, "setRemoteControlID", |i, c| i.remote_control_id = int_arg(c, 1));
    write(b, "setBroken", |i, c| i.broken = bool_arg(c, 1));
    b.method("setColor", |c| {
        let color = c.arg(1);
        let mut v = [1.0f32; 4];
        for (v, get) in v.iter_mut().zip(["getRedFloat", "getGreenFloat", "getBlueFloat", "getAlphaFloat"]) {
            *v = call_or(c.thread, &color, get, &[], Value::Num(1.0))?.as_num().unwrap_or(1.0) as f32;
        }
        let item = this(c)?;
        let mut item = item.borrow_mut();
        (item.col.r, item.col.g, item.col.b, item.col.a) = (v[0], v[1], v[2], v[3]);
        Ok(0)
    });
    // `getMediaType()`: of the tape or disc it holds; the others none.
    b.method("getMediaType", |c| {
        let this = c.arg(0);
        let media = call_or(c.thread, &this, "getMediaData", &[], Value::Nil)?;
        let v = call_or(c.thread, &media, "getMediaType", &[], Value::Num(-1.0))?;
        Ok(c.push(v))
    });
    b.method("isWaterOnlySource", |c| {
        let this = c.arg(0);
        let fluid = call_or(c.thread, &this, "getFluidContainer", &[], Value::Nil)?;
        let v = call_or(c.thread, &fluid, "isWaterOnlySource", &[], Value::Bool(false))?;
        Ok(c.push(v))
    });

    // The pages read, which a book keeps.
    read(l, "getAlreadyReadPages", |i| Value::from(literature(i)));
    write(l, "setAlreadyReadPages", |i, c| {
        let pages = int_arg(c, 1);
        if let ItemKind::Literature(l) = &mut i.kind {
            l.already_read_pages = pages;
        }
    });

    // The stains by part of the body, which the garment's looks keep.
    let k = &expose_class(t, CLOTHING, Some(INVENTORY_ITEM_CLASS));
    for (name, dirt) in [("getBlood", false), ("getDirt", true)] {
        k.method(name, move |c| {
            let part = part_arg(c, 1);
            let item = this(c)?;
            let item = item.borrow();
            let v = item.visual.as_ref().map_or(0.0, |v| if dirt { v.get_dirt(part) } else { v.get_blood(part) });
            Ok(c.push(f64::from(v)))
        });
    }
    k.method("setDirt", |c| {
        let (part, v) = (part_arg(c, 1), num_arg(c, 2) as f32);
        let this = c.arg(0);
        let kinds = c.thread.globals().get_str("BloodBodyPartType");
        let visual = call_or(c.thread, &this, "getVisual", &[], Value::Nil)?;
        let Value::Table(kinds) = kinds else { return Ok(0) };
        let from = kinds.get_str("FromIndex");
        let kind = c.thread.call1(&from, &[Value::from(part as i32)])?;
        call_or(c.thread, &visual, "setDirt", &[kind, Value::from(f64::from(v))], Value::Nil)?;
        Ok(0)
    });
    // `removePatch(part)`: the hole it covered shows again.
    k.method("removePatch", |c| {
        let part = part_arg(c, 1);
        let (this, kind) = (c.arg(0), c.arg(1));
        let hole = {
            let item = super::this(c)?;
            let mut item = item.borrow_mut();
            let patch = match &mut item.kind {
                ItemKind::Clothing(k) | ItemKind::AlarmClockClothing(k, _) => k.patches.as_mut().and_then(|all| {
                    let at = all.iter().position(|(p, _)| *p as usize == part)?;
                    Some(all.remove(at).1)
                }),
                _ => None,
            };
            if let Some(v) = &mut item.visual {
                v.remove_patch(part);
            }
            patch.is_some_and(|p| p.has_hole)
        };
        if hole {
            let visual = call_or(c.thread, &this, "getVisual", &[], Value::Nil)?;
            call_or(c.thread, &visual, "setHole", &[kind], Value::Nil)?;
        }
        Ok(0)
    });

    let w = &expose_class(t, WEAPON, Some(INVENTORY_ITEM_CLASS));
    read(w, "getWeaponSprite", |i| match &i.kind {
        ItemKind::Weapon(w) => w.weapon_sprite.as_deref().map_or(Value::Nil, Value::str),
        _ => Value::Nil,
    });
    write(w, "setWeaponSprite", |i, c| {
        if let ItemKind::Weapon(w) = &mut i.kind {
            w.weapon_sprite = str_arg(c, 1).map(|s| s.to_string());
        }
    });
    write(w, "setFireMode", |i, c| {
        if let ItemKind::Weapon(w) = &mut i.kind {
            w.fire_mode = str_arg(c, 1).map(|s| s.to_string());
        }
    });
    write(w, "setMaxRange", |i, c| {
        if let ItemKind::Weapon(w) = &mut i.kind {
            w.max_range = num_arg(c, 1) as f32;
        }
    });
    // `getFatigueMod(character)`: swinging tires everybody the same.
    w.method("getFatigueMod", |c| Ok(c.push(1.0)));
}
