//! Additional verified unbound Build 42.22 `LuaManager$GlobalObject`
//! zombie-area spawning, fake-attacker, and SP-safe client/UI helpers:
//! - `addZombiesInOutfitArea(x1, y1, x2, y2, z, totalZombies, outfit, femaleChance)`
//! - `addZombiesInBuilding(buildingDef, totalZombies, outfit, roomDef, femaleChance)`
//! - `getFakeAttacker()`
//! - `Render3DItem(item, sq, x, y, z, rot)`
//! - `showVehicleEditor(scriptName)`
//! - `toggleStatisticsTransmission()`, `getTickets(author)`,
//!   `getBannedIPs()`, `getBannedSteamIDs()`,
//!   `tradingUISendUpdateState(playerA, playerB, state)`,
//!   `sendWarManagerUpdate(id, attacker, state)`,
//!   `sendSafehouseChangeMember(safehouse, username)`,
//!   `sendFactionChangeTag(faction)`,
//!   `sendRemoveAndGrabAnimalFromTrailer(animalOrBody, player, vehicle, item)`

use crate::bind_character_sim::{character_value, LuaGameCharacterRef};
use crate::bind_spawn_debugger::chance_arg;
use crate::expose::{global, int_arg, str_arg};
use crate::lua_zombies;
use pz_kahlua::{Thread, Value};
use std::cell::RefCell;

thread_local! {
    static FAKE_ATTACKER: RefCell<Option<LuaGameCharacterRef>> = const { RefCell::new(None) };
    static STATS_TRANSMISSION: RefCell<bool> = const { RefCell::new(false) };
}

pub(crate) fn reset_session_handles() {
    FAKE_ATTACKER.with(|f| *f.borrow_mut() = None);
    STATS_TRANSMISSION.with(|s| *s.borrow_mut() = false);
}

pub fn register(thread: &mut Thread) {
    // `addZombiesInOutfitArea(x1, y1, x2, y2, z, totalZombies, outfit, femaleChance)`
    global(thread, "addZombiesInOutfitArea", |c| {
        let [x1, y1, x2, y2, z] = [0, 1, 2, 3, 4].map(|i| int_arg(c, i));
        let total = int_arg(c, 5).max(0) as usize;
        let outfit = str_arg(c, 6);
        let within = |a: i32, b: i32| (a.min(b) + pz_core::random::next((a - b).abs() + 1)) as f32 + 0.5;
        let place = |_| (within(x1, x2), within(y1, y2), z as f32);
        let made = lua_zombies::several(c.thread, total, outfit.as_deref(), chance_arg(c, 7), Some(1.0), place)?;
        Ok(c.push(lua_zombies::list(&made)))
    });

    // `addZombiesInBuilding(buildingDef, totalZombies, outfit, roomDef, femaleChance)`
    global(thread, "addZombiesInBuilding", |c| {
        let bdef = c.arg(0);
        let total = int_arg(c, 1).max(0) as usize;
        let outfit = str_arg(c, 2);
        let _room = c.arg(3);
        let (bx, by) = if !bdef.is_nil() {
            let gx = c.thread.table_get(&bdef, &Value::str("getX"))?;
            let gy = c.thread.table_get(&bdef, &Value::str("getY"))?;
            let x = if gx.is_nil() {
                0.0
            } else {
                pz_kahlua::exec::raw_tonumber(&c.thread.call1(&gx, &[bdef.clone()])?)
                    .unwrap_or(0.0) as f32
            };
            let y = if gy.is_nil() {
                0.0
            } else {
                pz_kahlua::exec::raw_tonumber(&c.thread.call1(&gy, &[bdef])?)
                    .unwrap_or(0.0) as f32
            };
            (x, y)
        } else {
            (0.0, 0.0)
        };
        let place = |_| (bx + 0.5, by + 0.5, 0.0);
        let made = lua_zombies::several(c.thread, total, outfit.as_deref(), chance_arg(c, 4), Some(1.0), place)?;
        Ok(c.push(lua_zombies::list(&made)))
    });

    // `getFakeAttacker()`: lazily constructed `IsoZombie` used by debug/clothing blood tools.
    global(thread, "getFakeAttacker", |c| {
        let existing = FAKE_ATTACKER.with(|f| f.borrow().clone());
        let attacker = match existing {
            Some(z) => z,
            None => {
                let z = lua_zombies::body(&lua_zombies::Order { female: Some(false), ..Default::default() })?;
                FAKE_ATTACKER.with(|f| *f.borrow_mut() = Some(z.clone()));
                z
            }
        };
        Ok(c.push(character_value(&attacker)))
    });

    global(thread, "toggleStatisticsTransmission", |_c| {
        STATS_TRANSMISSION.with(|s| {
            let cur = *s.borrow();
            *s.borrow_mut() = !cur;
        });
        Ok(0)
    });

    for noop in [
        "Render3DItem",
        "showVehicleEditor",
        "getTickets",
        "getBannedIPs",
        "getBannedSteamIDs",
        "tradingUISendUpdateState",
        "sendWarManagerUpdate",
        "sendSafehouseChangeMember",
        "sendFactionChangeTag",
        "sendRemoveAndGrabAnimalFromTrailer",
    ] {
        global(thread, noop, |_c| Ok(0));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pz_kahlua::{stdlib, TableRef};

    #[test]
    fn extra_sp_globals_lua() {
        reset_session_handles();
        let mut t = Thread::new(TableRef::new());
        stdlib::install(&mut t, None).unwrap();
        crate::bind_java_util::register(&mut t);
        crate::bind_characters::register_shared(&mut t);
        crate::bind_character_sim::register_shared(&mut t);
        register(&mut t);

        let src = r#"
            local area = addZombiesInOutfitArea(10, 20, 14, 24, 0, 3, "Generic", 50)
            local bdef = { getX = function() return 100 end, getY = function() return 200 end }
            local bldg = addZombiesInBuilding(bdef, 2, "Police", nil, 100)
            local a1 = getFakeAttacker()
            local a2 = getFakeAttacker()
            toggleStatisticsTransmission()
            Render3DItem(nil, nil, 0, 0, 0, 0)
            showVehicleEditor("Base.PickUpTruck")
            getTickets("admin")
            getBannedIPs()
            getBannedSteamIDs()
            tradingUISendUpdateState(nil, nil, nil)
            sendWarManagerUpdate(0, "", nil)
            sendSafehouseChangeMember(nil, "")
            sendFactionChangeTag(nil)
            sendRemoveAndGrabAnimalFromTrailer(nil, nil, nil, nil)
            return area:size(), bldg:size(), bldg:get(0):getX(), a1 == a2
        "#;
        let f = stdlib::load_string(src, Some("extra_globals"), t.globals().clone()).unwrap();
        let r = t.pcall(&f, &[]).map_err(|(e, tr)| format!("{e:?}\n{tr}")).unwrap();
        assert_eq!(pz_kahlua::exec::raw_tonumber(&r[0]), Some(3.0));
        assert_eq!(pz_kahlua::exec::raw_tonumber(&r[1]), Some(2.0));
        assert_eq!(pz_kahlua::exec::raw_tonumber(&r[2]), Some(100.5));
        assert!(r[3].truthy());
        assert!(STATS_TRANSMISSION.with(|s| *s.borrow()));
    }
}
