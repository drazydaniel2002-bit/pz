use super::*;
use crate::bind_character_sim::tests::{run as lua, setup_with};
use pz_scripts::script_type::{ScriptLoadMode, ScriptType};
use pz_scripts::ScriptManager;
use pz_vehicles::lua::vehicle_value;
use pz_kahlua::Thread;
use pz_vehicles::BaseVehicle;

const CAR: &str = r#"
module Base {
    vehicle TestCar {
        mechanicType = 1,
        model { file = Vehicles_CarNormal, scale = 1.0, offset = 0.0 0.25 0.0, }
        extents = 1.6 1.2 4.0,
        physicsChassisShape = 1.6 1.2 4.0,
        shadowExtents = 1.75 4.2,
        mass = 800,
        engineForce = 3600,
        maxSpeed = 90f,
        seats = 2,
        sound { horn = VehicleHornTest, }
        attachment trailer { canAttach = trailerfront, offset = 0.0 -0.2 -2.0, rotate = 0.0 0.0 0.0, }
        attachment trailerfront { offset = 0.0 -0.2 2.0, rotate = 0.0 0.0 0.0, }
        wheel FrontLeft { front = true, offset = 0.7 -0.3 1.4, radius = 0.3f, width = 0.2f, }
        wheel FrontRight { front = true, offset = -0.7 -0.3 1.4, radius = 0.3f, width = 0.2f, }
        wheel RearLeft { front = false, offset = 0.7 -0.3 -1.4, radius = 0.3f, width = 0.2f, }
        wheel RearRight { front = false, offset = -0.7 -0.3 -1.4, radius = 0.3f, width = 0.2f, }
        passenger FrontLeft {
            hasRoof = true,
            switchSeat FrontRight { id = FrontRight, }
            position inside { offset = 0.3 0.1 0.2, rotate = 0.0 0.0 0.0, }
            position outside { offset = 1.2 -0.3 0.2, rotate = 0.0 -90.0 0.0, area = SeatFrontLeft, }
        }
        passenger FrontRight {
            hasRoof = true,
            position inside { offset = -0.3 0.1 0.2, rotate = 0.0 0.0 0.0, }
            position outside { offset = -1.2 -0.3 0.2, rotate = 0.0 90.0 0.0, area = SeatFrontRight, }
        }
        part Engine { area = Engine, }
        part DoorFrontLeft { area = SeatFrontLeft, door { } }
    }
}
"#;

/// A thread with `player`, and `car` parked at (100, 100).
fn world() -> (Thread, LuaGameCharacterRef, VehicleRef) {
    let sm = ScriptManager::new();
    sm.parse_script(ScriptLoadMode::Init, CAR).unwrap();
    sm.get_module("Base").unwrap().bucket(ScriptType::Vehicle).load_scripts(&sm, ScriptLoadMode::Init);
    let (mut thread, player, _) = setup_with(sm);
    pz_vehicles::manager::reset();
    pz_vehicles::vehicle::set_script_manager(crate::bind_registry::shared_script_manager());
    crate::bind_items::register(&mut thread);
    crate::bind_vehicles::register(&mut thread);
    let v = park(100.0, 100.0);
    thread.globals().set_str("car", vehicle_value(&v));
    (thread, player, v)
}

fn park(x: f32, y: f32) -> VehicleRef {
    let v = BaseVehicle::new();
    v.set_script("Base.TestCar");
    v.set_position(x, y, 0.0);
    let id = pz_vehicles::manager::id_map_allocate();
    v.st_mut().vehicle_id = id;
    v.st_mut().jni_transform.set_identity();
    // The body stands where the car does.
    let (ox, oy) = pz_vehicles::env::offset();
    v.st_mut().jni_transform.origin = pz_vehicles::jmath::Vector3f::new(x - ox, 0.0, y - oy);
    pz_vehicles::manager::id_map_put(id, &v);
    pz_vehicles::manager::cell_add(&v);
    pz_vehicles::manager::process_add_vehicles();
    v
}

#[test]
fn getting_in_moving_over_and_getting_out() {
    let (mut thread, player, v) = world();
    lua(
        &mut thread,
        r#"
        assert(player:getVehicle() == nil)
        assert(not car:isSeatOccupied(0) and car:getDriver() == nil)
        car:setCharacterPosition(player, 0, "outside")
        assert(math.abs(player:getX() - 100) > 0.5, "beside the car")
        assert(car:enter(0, player))
        assert(player:getVehicle() == car)
        assert(car:getSeat(player) == 0 and car:isDriver(player) and car:getDriver() == player)
        assert(car:getCharacter(0) == player and car:getCharacter(1) == nil)
        assert(car:hasPassenger() and car:isLocalPlayerInVehicle())
        car:setCharacterPosition(player, 0, "inside")
        assert(math.abs(player:getX() - 100) < 0.5, "in the car " .. player:getX() .. " " .. player:getY())
        car:switchSeat(player, 1)
        assert(car:getSeat(player) == 1 and not car:isDriver(player))
        assert(car:exit(player))
        assert(player:getVehicle() == nil and not car:hasPassenger())
        "#,
    )
    .unwrap();
    assert_eq!(player.borrow().path.vehicle_seat, -1);
    assert!(v.driver().is_none());
}

#[test]
fn a_second_car_takes_the_player_out_of_the_first() {
    let (mut thread, _player, first) = world();
    let second = park(110.0, 100.0);
    thread.globals().set_str("other", vehicle_value(&second));
    lua(&mut thread, "assert(car:enter(0, player)) assert(other:enter(1, player)) assert(player:getVehicle() == other)").unwrap();
    assert!(first.character(0).is_none());
}

#[test]
fn the_horn_sounds_between_its_start_and_its_end() {
    let (mut thread, player, v) = world();
    lua(&mut thread, "assert(car:enter(0, player)) car:onHornStart() assert(car:isHornSounding())").unwrap();
    assert!(v.st().sound_horn_on);
    lua(&mut thread, "car:onHornStop() assert(not car:isHornSounding())").unwrap();
    drop(player);
}

#[test]
fn colours_rust_blood_and_the_alarm_are_remembered() {
    let (mut thread, _player, _v) = world();
    lua(
        &mut thread,
        r#"
        car:setColorHSV(0.25, 0.5, 0.75)
        assert(math.abs(car:getColorHue() - 0.25) < 0.001)
        assert(math.abs(car:getColorSaturation() - 0.5) < 0.001)
        assert(math.abs(car:getColorValue() - 0.75) < 0.001)
        car:setRust(0.4)
        assert(math.abs(car:getRust() - 0.4) < 0.001)
        car:setBloodIntensity("Front", 0.6)
        assert(math.abs(car:getBloodIntensity("Front") - 0.6) < 0.01)
        car:setAlarmed(true)
        assert(car:isAlarmed())
        assert(car:getPartById("Engine") ~= nil and car:getPartById("Nothing") == nil)
        "#,
    )
    .unwrap();
}

#[test]
fn the_door_of_a_seat_opens_and_locks() {
    let (mut thread, _player, v) = world();
    lua(
        &mut thread,
        r#"
        local door = car:getPartById("DoorFrontLeft"):getDoor()
        assert(door, "it has a door")
        door:setLocked(true)
        assert(car:isAnyDoorLocked())
        door:setLocked(false)
        door:setOpen(true)
        assert(door:isOpen() and not door:isLocked())
        "#,
    )
    .unwrap();
    assert_eq!(v.max_passengers(), 2);
}

#[test]
fn a_towed_car_is_attached_and_let_go() {
    let (mut thread, _player, front) = world();
    let back = park(100.0, 95.6);
    thread.globals().set_str("other", vehicle_value(&back));
    lua(
        &mut thread,
        r#"
        assert(car:getVehicleTowing() == nil)
        assert(car:canAttachTrailer(other, "trailer", "trailerfront"))
        car:addPointConstraint(player, other, "trailer", "trailerfront")
        assert(car:getVehicleTowing() == other and other:getVehicleTowedBy() == car)
        car:breakConstraint(true, false)
        assert(car:getVehicleTowing() == nil and other:getVehicleTowedBy() == nil)
        "#,
    )
    .unwrap();
    drop(front);
}
