//! The live animals as the game's Lua handles them: picked up and put
//! down, in a trailer, in a hutch, on the farm.

use std::rc::Rc;

use pz_kahlua::Value;
use pz_lua_api::bind_character_sim::character_value;
use pz_lua_api::live_animals::trailer;
use pz_vehicles::vehicle::{BaseVehicle, VehicleRef};

use super::tests::{add_goat, alive, animal_id, farm};
use crate::horde_tests::{Horde, Phases, CENTRE};

/// What `code` returns, from 1 on as in Lua.
fn run(h: &mut Horde, code: &str) -> Vec<Value> {
    let f = pz_kahlua::stdlib::load_string(code, Some("animal test"), h.lua.thread.globals().clone()).unwrap();
    match h.lua.thread.pcall(&f, &[]) {
        Ok(values) => std::iter::once(Value::Nil).chain(values).collect(),
        Err((message, trace)) => panic!("{message:?}\n{trace}"),
    }
}

fn number(v: &[Value], i: usize) -> f64 {
    v[i].as_num().unwrap_or_else(|| panic!("{i}: {:?}", v[i]))
}

fn frames(h: &mut Horde, n: usize) {
    let mut p = Phases::default();
    for _ in 0..n {
        h.frame(&mut p);
    }
    assert_eq!(h.world.errors.first(), None);
}

/// An item type and an item of it, as the game's scripts give them.
fn items(constant: &str, item_type: &str, script: &str) {
    use pz_scripts::script_type::{ScriptLoadMode, ScriptType};
    let sm = pz_lua_api::bind_registry::shared_script_manager();
    sm.enable_texture_capture();
    sm.registries.get("item_type").unwrap().borrow_mut().register_id(item_type, true).unwrap();
    sm.statics.items.borrow_mut().constants.insert("item_type", constant, item_type);
    sm.parse_script(ScriptLoadMode::Init, &format!("module Base {{ {script} }}")).unwrap();
    sm.get_module("Base").unwrap().bucket(ScriptType::Item).load_scripts(&sm, ScriptLoadMode::Init);
}

/// The questions of the menus have an answer.
#[test]
fn every_question_about_an_animal_is_answered() {
    let mut h = farm();
    let goat = add_goat(&mut h, CENTRE + 5.5, CENTRE + 0.5);
    h.lua.thread.globals().set_str("goat", character_value(&goat));
    let out = run(
        &mut h,
        r#"
        local failed = {}
        local function ask(what, names)
            for i = 1, #names do
                local name = names[i]
                if not what[name] then
                    table.insert(failed, name .. " is missing")
                else
                    local ok, err = pcall(what[name], what)
                    if not ok then table.insert(failed, name .. ": " .. tostring(err)) end
                end
            end
        end
        ask(goat, { "getAnimalType", "getBreed", "getData", "isBaby", "isFemale", "canBeMilked", "canBeSheared",
            "canBePicked", "canBePet", "getHunger", "getThirst", "getStress", "getAge", "getBehavior", "isWild",
            "getAnimalTrailerSize", "getHutch", "getHook", "getAnimalID", "getCustomName", "getMother", "getBabies",
            "getAnimalSize", "getDZone", "canDoAction", "isHeld", "petTimerDone",
            "getHealthText", "getAgeText", "getAppearanceText" })
        ask(goat:getData(), { "getAge", "getWeight", "getSize", "getMilkQuantity", "getMaxMilk", "isPregnant",
            "canHaveMilk", "getWoolQuantity", "getMaxWool", "getBreed", "getAttachedPlayer",
            "getAttachedTree", "getDaysSurvived" })
        ask(goat:getBehavior(), { "isDoingBehavior", "canBeAttached", "wanderIdle" })
        return table.concat(failed, "\n")
        "#,
    );
    let failed = out[1].as_str().unwrap_or_default().to_string();
    println!("{failed}");
    assert_eq!(failed, "");
    frames(&mut h, 5);
}

/// `addAnimal` and `addToWorld`; and back into nothing with `remove`.
#[test]
fn lua_makes_an_animal_live() {
    let mut h = farm();
    let at = CENTRE + 4.5;
    let out = run(
        &mut h,
        &format!(
            r#"
            local a = addAnimal(getCell(), {at}, {at}, 0, "goat", "brown", false)
            local before = getAnimal(a:getAnimalID()) ~= nil
            a:addToWorld()
            made = a
            return before, a:getAnimalID(), a:isExistInTheWorld(), getAnimal(a:getAnimalID()) == a
            "#
        ),
    );
    assert_eq!((out[1].truthy(), out[4].truthy()), (false, true));
    assert_eq!(alive(&h), 1);
    frames(&mut h, 30);
    run(&mut h, "made:remove()");
    assert_eq!(alive(&h), 0);
}

/// What `ISPickupAnimal` and dropping the item do.
#[test]
fn an_animal_is_picked_up_and_put_down() {
    let mut h = farm();
    items(
        "ANIMAL",
        "base:animal",
        "item Animal { DisplayCategory = Animal, ItemType = base:animal, Weight = 1, }",
    );
    let goat = add_goat(&mut h, CENTRE + 5.5, CENTRE + 0.5);
    let id = animal_id(&goat);
    h.lua.thread.globals().set_str("goat", character_value(&goat));
    drop(goat);
    let out = run(
        &mut h,
        r#"
        item = instanceItem("Base.Animal")
        item:setAnimal(goat)
        goat:removeFromWorld()
        goat:removeFromSquare()
        return item:getAnimal() == goat, item:getActualWeight(), item:getName()
        "#,
    );
    assert!(out[1].truthy());
    assert!(number(&out, 2) > 0.0);
    assert_eq!(alive(&h), 0);
    // It goes through a save in the bag.
    let item = pz_lua_api::bind_items::item_arg_value(&h.lua.thread.globals().get_str("item")).unwrap();
    let copy = {
        let item = item.borrow();
        let pz_inventory::item::ItemKind::Animal(a) = &item.kind else { panic!("not an animal item") };
        a.bytes()
    };
    assert!(copy.len() > 40);
    let (x, y) = (CENTRE as i32 + 3, CENTRE as i32 + 3);
    run(&mut h, &format!("getCell():getGridSquare({x}, {y}, 0):AddWorldInventoryItem(item, 0.5, 0.5, 0)"));
    assert_eq!(alive(&h), 1);
    let live = h.world.animals.as_ref().unwrap().live().list();
    assert_eq!(animal_id(&live[0]), id);
    assert_eq!(live[0].borrow().path.current_square, Some((x, y, 0)));
    frames(&mut h, 30);
    assert_eq!(alive(&h), 1);
}

fn a_trailer(x: f32, y: f32) -> VehicleRef {
    let sm = pz_lua_api::bind_registry::shared_script_manager();
    sm.parse_script(
        pz_scripts::ScriptLoadMode::Init,
        "module Base { vehicle TestLivestock { mechanicType = 0, animalTrailerSize = 100, seats = 0, } }",
    )
    .unwrap();
    sm.get_module("Base")
        .unwrap()
        .bucket(pz_scripts::script_type::ScriptType::Vehicle)
        .load_scripts(&sm, pz_scripts::ScriptLoadMode::Init);
    pz_vehicles::vehicle::set_script_manager(sm);
    let v = BaseVehicle::new();
    v.set_script("Base.TestLivestock");
    {
        let mut st = v.st_mut();
        (st.x, st.y) = (x, y);
        st.vehicle_id = pz_vehicles::manager::id_map_allocate();
    }
    pz_vehicles::manager::id_map_put(v.id(), &v);
    pz_vehicles::manager::cell_add(&v);
    pz_vehicles::manager::process_add_vehicles();
    v
}

#[test]
fn a_trailer_takes_its_animals_along() {
    let mut h = farm();
    let goat = add_goat(&mut h, CENTRE + 5.5, CENTRE + 0.5);
    let id = animal_id(&goat);
    let v = a_trailer(CENTRE + 6.0, CENTRE + 2.0);
    h.lua.thread.globals().set_str("goat", character_value(&goat));
    h.lua.thread.globals().set_str("trailer", pz_vehicles::lua::vehicle_value(&v));
    drop(goat);
    let out = run(
        &mut h,
        r#"
        local fits = trailer:canAddAnimalInTrailer(goat)
        trailer:addAnimalInTrailer(goat)
        return fits, trailer:getAnimalTrailerSize(), trailer:getCurrentTotalAnimalSize(), trailer:getAnimals():size(),
            trailer:getAnimalById(goat:getAnimalID()) == goat
        "#,
    );
    assert!(out[1].truthy());
    assert_eq!(number(&out, 2), 100.0);
    assert_eq!(number(&out, 4), 1.0);
    assert!(out[5].truthy());
    {
        let mut st = v.st_mut();
        (st.x, st.y) = (CENTRE + 9.0, CENTRE - 7.0);
    }
    frames(&mut h, 3);
    let live = h.world.animals.as_ref().unwrap().live().clone();
    {
        let list = live.list();
        let g = list[0].borrow();
        assert_eq!((g.vars.x, g.vars.y), (CENTRE + 9.0, CENTRE - 7.0));
    }
    // Saved with the vehicle and not with the herds, it leaves with it.
    let saved = trailer::saved(&v).expect("its animals");
    h.world.save_animals(&crate::sim::FrameSim::capture());
    pz_vehicles::manager::cell_remove(&v);
    pz_vehicles::manager::id_map_remove(v.id());
    trailer::gone(&live, [v.id()].into_iter());
    assert_eq!(live.len(), 0);
    let again = a_trailer(CENTRE + 2.0, CENTRE + 2.0);
    again.st_mut().animals = saved;
    frames(&mut h, 1);
    assert_eq!(live.len(), 1);
    assert_eq!(animal_id(&live.list()[0]), id);
    assert_eq!(live.in_vehicle(again.id()).len(), 1);
    // And out of it, alive and by itself.
    h.lua.thread.globals().set_str("trailer", pz_vehicles::lua::vehicle_value(&again));
    run(
        &mut h,
        r#"
        local goat = trailer:getAnimals():get(0)
        trailer:removeAnimalFromTrailer(goat)
        goat:addToWorld()
        "#,
    );
    assert!(live.in_vehicle(again.id()).is_empty());
    assert_eq!(live.len(), 1);
    frames(&mut h, 30);
    pz_vehicles::manager::reset();
}

const HUTCH: &str = r#"
    local def = { type = "goat", maxAnimals = 4, maxNestBox = 1, enterSpotX = 0, enterSpotY = 1, extraSprites = {} }
    hutch = IsoHutch.new(getCell():getGridSquare(@x, @y, 0), true, "floor", def, nil)
"#;

#[test]
fn a_hutch_keeps_animals_and_eggs() {
    use pz_lua_api::bind_map_objects::{install_tile_placement, PlacedTile};
    let mut h = farm();
    // No more than what a hutch asks for.
    install_tile_placement(Some(Rc::new(|_, (x, y, z), tile| {
        if let PlacedTile::Existing { object, .. } = tile {
            let square = pz_lua_api::bind_world::with_world(|w| w.cell.as_ref().unwrap().get_grid_square(x, y, z));
            square.unwrap().borrow_mut().objects.push(pz_world::ObjectSlot::retain(&object));
        }
        Ok(Value::Nil)
    })));
    let goat = add_goat(&mut h, CENTRE + 5.5, CENTRE + 0.5);
    let id = animal_id(&goat);
    h.lua.thread.globals().set_str("goat", character_value(&goat));
    drop(goat);
    let (x, y) = (CENTRE as i32 + 3, CENTRE as i32 + 3);
    let make = HUTCH.replace("@x", &x.to_string()).replace("@y", &y.to_string());
    run(&mut h, &make);
    let out = run(
        &mut h,
        r#"
        local ok = hutch:addAnimalInside(goat)
        local inside = hutch:getAnimal(0)
        return ok, inside ~= nil and inside:getAnimalID(), inside == hutch:getAnimal(0),
            hutch:getAnimalInside():size(), hutch:isAllDoorClosed(), hutch:haveRoomForNewEggs(),
            hutch:getNestBox(0):getEggsNb(), hutch:getNestBox(5) == nil
        "#,
    );
    assert!(out[1].truthy());
    assert_eq!(number(&out, 2), f64::from(id));
    assert!(out[3].truthy());
    assert_eq!(number(&out, 4), 1.0);
    assert!(out[5].truthy() && out[6].truthy() && out[8].truthy());
    assert_eq!(number(&out, 7), 0.0);
    assert_eq!(alive(&h), 0);
    frames(&mut h, 5);
    let out = run(
        &mut h,
        r#"
        local inside = hutch:getAnimal(0)
        hutch:addAnimalOutside(inside)
        return hutch:getAnimal(0) == nil, inside:getAnimalID()
        "#,
    );
    assert!(out[1].truthy());
    assert_eq!(number(&out, 2), f64::from(id));
    assert_eq!(alive(&h), 1);
    let live = h.world.animals.as_ref().unwrap().live().list();
    assert_eq!(live[0].borrow().path.current_square, Some((x, y + 1, 0)));
    frames(&mut h, 20);
    install_tile_placement(None);
}

#[test]
fn a_farm_knows_its_animals() {
    let mut h = farm();
    let registry = crate::designation::install_actual_designation_classes().unwrap();
    let goat = add_goat(&mut h, CENTRE + 5.5, CENTRE + 0.5);
    add_goat(&mut h, CENTRE - 20.5, CENTRE + 0.5);
    let id = animal_id(&goat);
    drop(goat);
    let (x, y) = (CENTRE as i32, CENTRE as i32 - 4);
    let out = run(
        &mut h,
        &format!(
            r#"
            zone = DesignationZoneAnimal.new("corral", {x}, {y}, 0, {x} + 10, {y} + 10, false)
            zone:check()
            local all = DesignationZoneAnimal.getAllDZones(nil, zone, nil)
            return zone:getAnimals():size(), zone:getAnimals():get(0):getAnimalID(), zone:getAnimalsConnected():size(),
                zone:getFullZoneSize(), zone:getTroughs():size(), zone:getHutchsConnected():size(),
                zone:getFoodOnGround():size(), zone:getCorpses():size(), all:size(),
                zone:getRoofAreas():size(), zone:getNearWaterSquaresConnected():size()
            "#
        ),
    );
    assert_eq!(number(&out, 1), 1.0);
    assert_eq!(number(&out, 2), f64::from(id));
    assert_eq!(number(&out, 3), 1.0);
    assert!(number(&out, 4) >= 100.0);
    assert_eq!(number(&out, 9), 1.0);
    frames(&mut h, 10);
    let out = run(&mut h, "DesignationZoneAnimal.removeZone(zone, false) return DesignationZoneAnimal.getAllZones():size()");
    assert_eq!(number(&out, 1), 0.0);
    frames(&mut h, 10);
    let _keep: Rc<_> = registry;
}

/// The weapons of the players reach the animals.
#[test]
fn a_player_hunts() {
    let mut h = farm();
    items(
        "WEAPON",
        "base:weapon",
        "item Axe { ItemType = base:weapon, Weight = 3, MaxRange = 1.4, MinRange = 0.6, MinDamage = 2, MaxDamage = 2, \
         MinAngle = 0.5, MaxHitcount = 1, ConditionMax = 10, ConditionLowerChanceOneIn = 1000, KnockdownMod = 1, \
         Categories = base:axe, SubCategory = Swinging, SwingAnim = Bat, WeaponSprite = Axe, }",
    );
    let goat = add_goat(&mut h, CENTRE + 0.9, CENTRE);
    let health = goat.borrow().health;
    let player = crate::world_update::local_players()[0].clone().unwrap();
    {
        let chars = pz_lua_api::bind_characters::shared_characters();
        let sm = pz_lua_api::bind_registry::shared_script_manager();
        let desc = pz_characters::survivor::SurvivorDesc::new_unregistered(&mut chars.borrow_mut(), &sm).unwrap();
        player.borrow_mut().descriptor = Some(Rc::new(std::cell::RefCell::new(desc)));
    }
    h.lua.thread.globals().set_str("player", character_value(&player));
    run(&mut h, r#"player:setPrimaryHandItem(player:getInventory():AddItem("Base.Axe"))"#);
    let mut p = Phases::default();
    h.frame(&mut p);
    let sim = crate::sim::FrameSim::capture();
    let sm = pz_lua_api::bind_registry::shared_script_manager();
    let swing = |h: &mut Horde| {
        let mut chr = player.borrow_mut();
        chr.set_forward_direction(1.0, 0.0);
        let axe = chr.items.primary_hand_item().map(|i| i.borrow().id);
        chr.vars.use_hand_weapon = axe;
        let world = &mut h.world;
        let result = crate::world_update::with_states_and_characters(
            world.sprites.as_ref().unwrap(),
            &mut world.states_runtime,
            None,
            &sim,
            None,
            Some(&mut world.zombies),
            |w| {
                let chars = pz_lua_api::bind_characters::shared_characters();
                let chars = chars.borrow();
                let mut cx = pz_characters::character::state::StateCx::new(&sm, &chars, &sim, w);
                chr.attack_collision_check(&mut cx)
            },
        );
        result.unwrap().unwrap();
    };
    // Without the animals lent nobody is there to be hit.
    swing(&mut h);
    assert_eq!(goat.borrow().health, health);
    for _ in 0..200 {
        let prey = h.world.lend_prey();
        swing(&mut h);
        h.world.return_prey(prey);
        if goat.borrow().health <= 0.0 {
            break;
        }
    }
    let after = goat.borrow().health;
    assert!(after <= 0.0, "{health} -> {after}");
    // The goats of these tests have no fall: the end of it is what follows.
    let id = goat.borrow().id;
    drop(goat);
    h.world.animals_become_corpses_for_tests(&mut h.lua, vec![id]);
    assert_eq!(alive(&h), 0);
    frames(&mut h, 30);
}
