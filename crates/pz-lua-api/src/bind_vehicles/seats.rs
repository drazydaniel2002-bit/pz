//! The people in the vehicles: `enter`, `exit`, `getSeat`, `getCharacter`,
//! `setCharacterPosition`, `playPassengerAnim`, the ways in and out, the
//! car keys and the driver's controls.

use super::{f, opt, run, this_vehicle};
use crate::bind_character_sim::{character_value, chr_from_value, LuaGameCharacterRef};
use crate::bind_misc_classes::Vector2;
use crate::expose::{bool_arg, int_arg, num_arg, str_arg, ClassBuilder};
use pz_inventory::item::ItemKind;
use pz_inventory::shared::ContainerRef;
use pz_kahlua::{LuaResult, NativeCall, TableRef, Value};
use pz_vehicles::interact::Interactor;
use pz_vehicles::items::ItemRef;
use pz_vehicles::lua as vlua;
use pz_vehicles::seats::DriverKeys;
use pz_vehicles::vehicle::{BaseVehicle, CharRef, VehicleCharacter, VehicleRef};
use std::any::Any;
use std::rc::Rc;

/// A character of the simulation in a seat.
pub struct SeatedCharacter(pub LuaGameCharacterRef);

impl SeatedCharacter {
    pub fn handle(chr: &LuaGameCharacterRef) -> CharRef {
        Rc::new(Self(chr.clone()))
    }
}

/// The character behind a passenger's handle.
pub fn seated_character(c: &CharRef) -> Option<LuaGameCharacterRef> {
    Some(c.as_any()?.downcast_ref::<SeatedCharacter>()?.0.clone())
}

/// `haveThisKeyId`: a key in the container or on a key ring in it, with the
/// container that holds it.
fn find_key(c: &ContainerRef, key_id: i32) -> Option<(ContainerRef, ItemRef)> {
    let items = c.borrow().items.clone();
    for item in items {
        let ring = {
            let i = item.borrow();
            match &i.kind {
                ItemKind::Key { key_id: k, .. } if *k == key_id => {
                    drop(i);
                    return Some((c.clone(), item));
                }
                ItemKind::Key { .. } => continue,
                ItemKind::Container(bag) if i.get_type().starts_with("KeyRing") || i.has_tag("base:keyring") => {
                    bag.container.slot().cloned()
                }
                _ => None,
            }
        };
        if let Some(found) = ring.and_then(|r| find_key(&r, key_id)) {
            return Some(found);
        }
    }
    None
}

impl VehicleCharacter for SeatedCharacter {
    fn drunk_level(&self) -> i32 {
        let sm = crate::bind_registry::shared_script_manager();
        self.0.try_borrow().ok().and_then(|c| c.moodles.moodle_level_of(&sm, "DRUNK").ok()).unwrap_or(0)
    }

    fn has_trait(&self, name: &str) -> bool {
        let sm = crate::bind_registry::shared_script_manager();
        self.0.try_borrow().is_ok_and(|c| c.has_trait(&sm, name).unwrap_or(false))
    }

    fn have_key(&self, key_id: i32) -> Option<ItemRef> {
        let inventory = self.0.try_borrow().ok()?.items.inventory.clone();
        find_key(&inventory, key_id).map(|(_, key)| key)
    }

    fn remove_item(&self, item: &ItemRef) {
        let Ok(inventory) = self.0.try_borrow().map(|c| c.items.inventory.clone()) else { return };
        let key_id = match &item.borrow().kind {
            ItemKind::Key { key_id, .. } => *key_id,
            _ => return,
        };
        if let Some((container, key)) = find_key(&inventory, key_id) {
            pz_inventory::shared::remove_item(&container, &key);
        }
    }

    fn add_item(&self, item: ItemRef) {
        if let Ok(c) = self.0.try_borrow() {
            pz_inventory::shared::add_item(&c.items.inventory, &item);
        }
    }

    fn is_god_mod(&self) -> bool {
        self.0.try_borrow().is_ok_and(|c| c.cheats.names().iter().any(|n| n.eq_ignore_ascii_case("GOD_MODE")))
    }

    fn is_block_movement(&self) -> bool {
        self.0.try_borrow().is_ok_and(|c| c.vars.block_movement)
    }

    fn set_position(&self, x: f32, y: f32, z: f32) {
        if let Ok(mut c) = self.0.try_borrow_mut() {
            place(&mut c, x, y, z);
        }
    }

    fn is_player(&self) -> bool {
        self.0.try_borrow().is_ok_and(|c| c.is_player())
    }

    fn entered_vehicle(&self, vehicle: i16, seat: i32) {
        if let Ok(mut c) = self.0.try_borrow_mut() {
            c.path.vehicle = Some(vehicle);
            c.path.vehicle_seat = seat;
            c.environment.in_vehicle = true;
            c.saved_vehicle = None;
            c.set_collidable(false);
            c.vars.moving = false;
            c.player_moving = false;
            c.vars.is_player_moving = false;
            c.running = false;
            c.environment.sprinting = false;
            c.environment.sneaking = false;
        }
    }

    fn exited_vehicle(&self) {
        if let Ok(mut c) = self.0.try_borrow_mut() {
            c.path.vehicle = None;
            c.path.vehicle_seat = -1;
            c.environment.in_vehicle = false;
            c.saved_vehicle = None;
            c.set_collidable(true);
        }
    }

    /// `CarController.updateControls()`: the keys for player 1, the
    /// joypad for whoever plays with one.
    fn driver_keys(&self) -> Option<DriverKeys> {
        let (index, pad, blocked) = {
            let c = self.0.try_borrow().ok()?;
            if !c.is_player() || c.player.npc || c.is_dead() {
                return None;
            }
            (c.player.player_index, c.player.input.joypad_bind, c.vars.block_movement || c.asleep || c.vars.ignore_movement)
        };
        if blocked {
            return None;
        }
        if pad != -1 {
            return Some(joypad_keys(pad));
        }
        if index != 0 {
            return None;
        }
        let down = crate::bind_input::is_key_down_named;
        let mut keys = DriverKeys {
            steering: 0.0,
            forward: down("Forward"),
            backward: down("Backward"),
            brake: down("Brake"),
            shift: down("CruiseControl"),
        };
        if down("Left") {
            keys.steering -= 1.0;
        }
        if down("Right") {
            keys.steering += 1.0;
        }
        Some(keys)
    }

    fn key(&self) -> usize {
        Rc::as_ptr(&self.0) as *const () as usize
    }

    fn as_any(&self) -> Option<&dyn Any> {
        Some(self)
    }
}

/// The character stands (or sits) at a point, with nothing left of the way
/// it came.
fn place(c: &mut crate::bind_character_sim::LuaGameCharacter, x: f32, y: f32, z: f32) {
    c.set_x(x);
    c.set_y(y);
    c.set_z(z);
    (c.vars.last_x, c.vars.last_y, c.vars.last_z) = (x, y, z);
    let at = (x.floor() as i32, y.floor() as i32, z.floor() as i32);
    if c.path.current_square != Some(at) {
        c.path.current_square = Some(at);
        c.path.moving_square = Some(at);
        c.vars.last_square = Some(at);
    }
}

fn joypad_of(chr: &LuaGameCharacterRef) -> Option<i32> {
    Some(chr.borrow().player.input.joypad_bind).filter(|&b| b != -1)
}

/// The left stick steers, the triggers push and brake, B is the handbrake.
fn joypad_keys(pad: i32) -> DriverKeys {
    let s = crate::bind_joypad::driving_state(pad);
    DriverKeys { steering: s.steering, forward: s.accelerate, backward: s.reverse, brake: s.brake, shift: false }
}

/// `enter(seat, chr)` for Rust callers.
pub fn enter(v: &VehicleRef, seat: i32, chr: &LuaGameCharacterRef) -> bool {
    let old = chr.borrow().path.vehicle.filter(|&id| id != v.id());
    if let Some(other) = old.and_then(pz_vehicles::manager::vehicle_by_id) {
        other.exit(&SeatedCharacter::handle(chr));
    }
    v.enter(seat, SeatedCharacter::handle(chr), None)
}

fn chr_arg(c: &NativeCall<'_>, i: usize) -> Option<LuaGameCharacterRef> {
    chr_from_value(&c.arg(i))
}

fn character_of(c: Option<CharRef>) -> Value {
    c.as_ref().and_then(seated_character).map_or(Value::Nil, |chr| character_value(&chr))
}

fn at(chr: &LuaGameCharacterRef) -> (f32, f32, f32) {
    let c = chr.borrow();
    (c.vars.x, c.vars.y, c.vars.z)
}

fn interactor(chr: &LuaGameCharacterRef) -> Interactor {
    let c = chr.borrow();
    Interactor {
        x: c.vars.x,
        y: c.vars.y,
        z: c.vars.z,
        forward: (c.vars.forward_x, c.vars.forward_y),
        in_vehicle: c.path.vehicle.is_some(),
        is_local_player: c.is_player(),
        player_index: c.player.player_index.max(0) as usize,
    }
}

/// A `Vector2` argument filled with `(x, y)`, or a new one.
fn vector(c: &NativeCall<'_>, i: usize, x: f32, y: f32) -> Value {
    if let Value::Object(o) = c.arg(i) {
        if let Some(v) = o.as_any().downcast_ref::<Vector2>() {
            v.x.set(x);
            v.y.set(y);
            return Value::Object(o);
        }
    }
    Value::Object(Rc::new(Vector2::new(x, y)))
}

/// `setCharacterPosition(chr, seat, positionId)`.
fn set_character_position(v: &BaseVehicle, chr: &LuaGameCharacterRef, seat: i32, id: &str) {
    let Some(p) = v.passenger_position(seat, id) else { return };
    let to = if id.eq_ignore_ascii_case("inside") {
        v.passenger_position_world_pos(&p)
    } else {
        v.outside_world_pos(&p)
    };
    let facing = v.passenger_position_facing(seat, id);
    let mut c = chr.borrow_mut();
    place(&mut c, to.x, to.y, v.z().floor());
    if let Some((fx, fy)) = facing {
        if id.eq_ignore_ascii_case("inside") {
            c.set_forward_direction(fx, fy);
        }
    }
}

macro_rules! vmethod {
    ($b:expr, $name:literal, |$v:ident, $c:ident| $body:expr) => {
        $b.method($name, |$c| {
            let $v = this_vehicle($c)?;
            let r: Value = $body;
            Ok($c.push(r))
        });
    };
}

fn part(p: Option<pz_vehicles::part::PartRef>) -> Value {
    p.map_or(Value::Nil, |p| vlua::part_value(&p))
}

pub(super) fn register(b: &ClassBuilder) {
    // ---- who sits where ----
    vmethod!(b, "enter", |v, c| {
        let seat = int_arg(c, 1);
        Value::Bool(chr_arg(c, 2).is_some_and(|chr| run(c, || enter(&v, seat, &chr))))
    });
    vmethod!(b, "enterRSync", |v, c| {
        let seat = int_arg(c, 1);
        Value::Bool(chr_arg(c, 2).is_some_and(|chr| run(c, || enter(&v, seat, &chr))))
    });
    for name in ["exit", "exitRSync"] {
        b.method(name, |c| {
            let v = this_vehicle(c)?;
            let out = chr_arg(c, 1).is_some_and(|chr| run(c, || v.exit(&SeatedCharacter::handle(&chr))));
            Ok(c.push(out))
        });
    }
    vmethod!(b, "getSeat", |v, c| Value::from(
        chr_arg(c, 1).map_or(-1, |chr| v.seat_of(&SeatedCharacter::handle(&chr)))
    ));
    vmethod!(b, "getCharacter", |v, c| character_of(v.character(int_arg(c, 1))));
    vmethod!(b, "getDriver", |v, c| character_of(v.driver()));
    vmethod!(b, "getDriverRegardlessOfTow", |v, c| character_of(v.driver_regardless_of_tow()));
    vmethod!(b, "getCurrentOrLastKnownDriver", |v, c| character_of(v.driver()));
    vmethod!(b, "isDriver", |v, c| Value::Bool(
        chr_arg(c, 1).is_some_and(|chr| v.is_driver(&SeatedCharacter::handle(&chr)))
    ));
    vmethod!(b, "hasPassenger", |v, c| Value::Bool((0..v.max_passengers()).any(|i| v.character(i).is_some())));
    vmethod!(b, "isLocalPlayerInVehicle", |v, c| Value::Bool(
        (0..v.max_passengers()).any(|i| v.character(i).is_some_and(|p| p.is_player()))
    ));
    vmethod!(b, "setPassenger", |v, c| {
        let seat = int_arg(c, 1);
        let chr = chr_arg(c, 2).map(|chr| SeatedCharacter::handle(&chr));
        let offset = v.passenger_position(seat, "inside").map(|p| p.offset).unwrap_or_default();
        Value::Bool(v.set_passenger(seat, chr, offset))
    });
    vmethod!(b, "clearPassenger", |v, c| Value::Bool(v.clear_passenger(int_arg(c, 1))));
    vmethod!(b, "switchSeat", |v, c| {
        if let Some(chr) = chr_arg(c, 1) {
            v.switch_seat(&SeatedCharacter::handle(&chr), int_arg(c, 2));
        }
        Value::Nil
    });
    vmethod!(b, "isSeatInstalled", |v, c| Value::Bool(v.is_seat_installed(int_arg(c, 1))));
    vmethod!(b, "isSeatOccupied", |v, c| Value::Bool(v.is_seat_occupied(int_arg(c, 1))));
    vmethod!(b, "isSeatHoldingItems", |v, c| {
        let seat = match vlua::part_from_value(&c.arg(1)) {
            Some(p) => p.container_seat_number(),
            None => int_arg(c, 1),
        };
        Value::Bool(v.is_seat_holding_items(seat))
    });
    vmethod!(b, "getAllSeatParts", |v, c| crate::bind_java_util::list_value(
        (0..v.max_passengers()).filter_map(|i| v.part_for_seat_container(i)).map(|p| vlua::part_value(&p)).collect()
    ));
    vmethod!(b, "hasRoof", |v, c| Value::Bool(v.has_roof(int_arg(c, 1))));
    vmethod!(b, "showPassenger", |v, c| {
        let seat = match chr_arg(c, 1) {
            Some(chr) => v.seat_of(&SeatedCharacter::handle(&chr)),
            None => int_arg(c, 1),
        };
        Value::Bool(v.show_passenger(seat))
    });
    // ---- the ways in, out and across ----
    vmethod!(b, "canSwitchSeat", |v, c| Value::Bool(v.switch_seat_between(int_arg(c, 1), int_arg(c, 2)).is_some()));
    vmethod!(b, "getSwitchSeatAnimName", |v, c| opt(
        v.switch_seat_between(int_arg(c, 1), int_arg(c, 2)).and_then(|s| s.anim)
    ));
    vmethod!(b, "getSwitchSeatAnimRate", |v, c| f(
        v.switch_seat_between(int_arg(c, 1), int_arg(c, 2)).map_or(0.0, |s| s.rate)
    ));
    vmethod!(b, "getSwitchSeatSound", |v, c| opt(
        v.switch_seat_between(int_arg(c, 1), int_arg(c, 2)).and_then(|s| s.sound)
    ));
    vmethod!(b, "getPassengerSwitchSeatCount", |v, c| Value::from(v.passenger_switch_seats(int_arg(c, 1)).len() as i32));
    vmethod!(b, "getPassengerSwitchSeat", |v, c| {
        let seats = v.passenger_switch_seats(int_arg(c, 1));
        usize::try_from(int_arg(c, 2)).ok().and_then(|i| seats.into_iter().nth(i)).map_or(Value::Nil, |s| {
            Value::Object(Rc::new(LuaSwitchSeat(s)))
        })
    });
    vmethod!(b, "isExitBlocked", |v, c| {
        // `(seat)` or `(chr, seat)`.
        let seat = if chr_arg(c, 1).is_some() { int_arg(c, 2) } else { int_arg(c, 1) };
        Value::Bool(v.is_exit_blocked(seat, "outside"))
    });
    vmethod!(b, "isExitBlocked2", |v, c| Value::Bool(v.is_exit_blocked(int_arg(c, 1), "outside2")));
    vmethod!(b, "isEnterBlocked", |v, c| Value::Bool(v.is_exit_blocked(int_arg(c, 2), "outside")));
    vmethod!(b, "isEnterBlocked2", |v, c| Value::Bool(v.is_exit_blocked(int_arg(c, 2), "outside2")));
    vmethod!(b, "isPassengerUseDoor2", |v, c| {
        let seat = int_arg(c, 2);
        Value::Bool(chr_arg(c, 1).is_some_and(|chr| {
            let (x, y, z) = at(&chr);
            v.is_passenger_use_door2(seat, x, y, z)
        }))
    });
    vmethod!(b, "getEnterSeatDistance", |v, c| f(v.enter_seat_distance(
        int_arg(c, 1),
        num_arg(c, 2) as f32,
        num_arg(c, 3) as f32
    )));
    vmethod!(b, "setCharacterPosition", |v, c| {
        if let (Some(chr), Some(id)) = (chr_arg(c, 1), str_arg(c, 3)) {
            set_character_position(&v, &chr, int_arg(c, 2), &id);
        }
        Value::Nil
    });
    vmethod!(b, "transmitCharacterPosition", |_v, c| Value::Nil);
    vmethod!(b, "setCharacterPositionToAnim", |v, c| {
        if let (Some(chr), Some(id)) = (chr_arg(c, 1), str_arg(c, 3)) {
            if let Some(a) = v.passenger_anim(int_arg(c, 2), &id) {
                chr.borrow_mut().set_forward_direction(a.facing.0, a.facing.1);
            }
        }
        Value::Nil
    });
    // `playPassengerAnim(seat, id[, chr])`.
    vmethod!(b, "playPassengerAnim", |v, c| {
        let seat = int_arg(c, 1);
        let chr = chr_arg(c, 3).or_else(|| v.character(seat).as_ref().and_then(seated_character));
        if let (Some(id), Some(chr)) = (str_arg(c, 2), chr) {
            if let Some(a) = v.passenger_anim(seat, &id) {
                chr.borrow_mut().set_forward_direction(a.facing.0, a.facing.1);
            }
        }
        Value::Nil
    });
    vmethod!(b, "playPassengerSound", |v, c| {
        let sound = str_arg(c, 2).and_then(|id| v.passenger_anim(int_arg(c, 1), &id)).and_then(|a| a.sound);
        if let Some(sound) = sound {
            play_at(&v, &sound);
        }
        Value::Nil
    });
    vmethod!(b, "playSwitchSeatAnim", |_v, c| Value::Nil);
    vmethod!(b, "getPassengerAnim", |v, c| match str_arg(c, 2).and_then(|id| v.passenger_anim(int_arg(c, 1), &id)) {
        Some(a) => {
            let t = TableRef::new();
            t.set_str("anim", opt(a.anim));
            t.set_str("rate", f(a.rate));
            t.set_str("sound", opt(a.sound));
            Value::Table(t)
        }
        None => Value::Nil,
    });
    // ---- parts a character can use from where it stands ----
    vmethod!(b, "getUseablePart", |v, c| {
        let check = c.nargs() < 3 || bool_arg(c, 2);
        match chr_arg(c, 1) {
            Some(chr) => part(
                v.useable_part(&interactor(&chr), check).map_err(|e| crate::bind_world_object::unsupported(e.0))?,
            ),
            None => Value::Nil,
        }
    });
    vmethod!(b, "getClosestWindow", |v, c| part(chr_arg(c, 1).and_then(|chr| {
        let i = interactor(&chr);
        v.closest_window(i.x, i.y, i.forward)
    })));
    vmethod!(b, "getNearestBodyworkPart", |v, c| part(chr_arg(c, 1).and_then(|chr| {
        let (x, y, _) = at(&chr);
        v.nearest_bodywork_part(x, y)
    })));
    vmethod!(b, "getBestSeat", |v, c| Value::from(
        chr_arg(c, 1).map_or(-1, |chr| v.best_seat(&interactor(&chr)))
    ));
    vmethod!(b, "isCharacterAdjacentTo", |v, c| Value::Bool(chr_arg(c, 1).is_some_and(|chr| {
        let (x, y, z) = at(&chr);
        v.is_character_adjacent_to(x, y, z)
    })));
    // `isInArea(areaId, chr or vector)`.
    vmethod!(b, "isInArea", |v, c| {
        let area = str_arg(c, 1);
        let pos = match (chr_arg(c, 2), c.arg(2)) {
            (Some(chr), _) => {
                let (x, y, _) = at(&chr);
                Some((x, y))
            }
            (None, Value::Table(t)) => {
                t.get_str("x").as_num().zip(t.get_str("y").as_num()).map(|(x, y)| (x as f32, y as f32))
            }
            _ => None,
        };
        Value::Bool(area.zip(pos).is_some_and(|(a, (x, y))| v.is_in_area(&a, x, y)))
    });
    vmethod!(b, "getAreaDist", |v, c| {
        let area = str_arg(c, 1).unwrap_or_else(|| "".into());
        let (x, y, z) = match chr_arg(c, 2) {
            Some(chr) => at(&chr),
            None => (num_arg(c, 2) as f32, num_arg(c, 3) as f32, num_arg(c, 4) as f32),
        };
        f(v.area_dist(&area, x, y, z))
    });
    vmethod!(b, "getAreaCenter", |v, c| {
        match str_arg(c, 1).and_then(|a| v.area_center(&a)) {
            Some(p) => vector(c, 2, p.x, p.y),
            None => Value::Nil,
        }
    });
    vmethod!(b, "getSquareForArea", |v, c| {
        match str_arg(c, 1).and_then(|a| v.area_center(&a)) {
            Some(p) => crate::bind_world::square_value(p.x.floor() as i32, p.y.floor() as i32, v.zi()),
            None => Value::Nil,
        }
    });
    vmethod!(b, "getFacingPosition", |v, c| match chr_arg(c, 1) {
        Some(chr) => {
            let (x, y, z) = at(&chr);
            let p = v.facing_position(x, y, z);
            vector(c, 2, p.x, p.y)
        }
        None => Value::Nil,
    });
    vmethod!(b, "getSquare", |v, c| v
        .square_coords()
        .map_or(Value::Nil, |(x, y, z)| crate::bind_world::square_value(x, y, z)));
    vmethod!(b, "getCurrentSquare", |v, c| v
        .square_coords()
        .map_or(Value::Nil, |(x, y, z)| crate::bind_world::square_value(x, y, z)));
    vmethod!(b, "canAccessContainer", |v, c| {
        let (index, chr) = (int_arg(c, 1), c.arg(2));
        Value::Bool(v.part_by_index(index).is_some_and(|p| run(c, || can_access_container(&v, &p, &chr))))
    });
    // `canInstallPart` / `canUninstallPart(chr, part)`: the part table's test.
    for (name, table) in [("canInstallPart", "install"), ("canUninstallPart", "uninstall")] {
        b.method(name, move |c| {
            let v = this_vehicle(c)?;
            let (chr, p) = (c.arg(1), vlua::part_from_value(&c.arg(2)));
            let ok = p.is_some_and(|p| {
                let test = p.table(table).and_then(|t| match t.get_str("test") {
                    Value::Str(s) => Some(s.to_string()),
                    _ => None,
                });
                test.is_some_and(|test| {
                    run(c, || {
                        vlua::call_bool(
                            &test,
                            &[
                                vlua::LuaArg::Vehicle(v.clone()),
                                vlua::LuaArg::Part(p.clone()),
                                vlua::LuaArg::Value(chr.clone()),
                            ],
                        )
                        .unwrap_or(false)
                    })
                })
            });
            Ok(c.push(ok))
        });
    }
    doors(b);
    keys(b);
}

/// The doors' locks and the horn.
fn doors(b: &ClassBuilder) {
    // `canUnlockDoor(part, chr)` / `canLockDoor`: from inside always, from
    // outside with the key.
    fn can(v: &BaseVehicle, c: &NativeCall<'_>, lock: bool) -> bool {
        let Some(p) = vlua::part_from_value(&c.arg(1)) else { return false };
        let Some(door) = p.st().door else { return false };
        if door.lock_broken || door.locked == lock {
            return false;
        }
        let Some(chr) = chr_arg(c, 2) else { return false };
        let who = SeatedCharacter::handle(&chr);
        v.seat_of(&who) != -1 || who.have_key(v.key_id()).is_some() || v.key_id() == -1
    }
    vmethod!(b, "canUnlockDoor", |v, c| Value::Bool(can(&v, c, false)));
    vmethod!(b, "canLockDoor", |v, c| Value::Bool(can(&v, c, true)));
    vmethod!(b, "canOpenDoor", |v, c| {
        let open = vlua::part_from_value(&c.arg(1)).and_then(|p| p.st().door).is_some_and(|d| !d.locked);
        Value::Bool(open || can(&v, c, false))
    });
    vmethod!(b, "toggleLockedDoor", |v, c| {
        let locked = bool_arg(c, 3);
        if can(&v, c, locked) {
            if let Some(p) = vlua::part_from_value(&c.arg(1)) {
                if let Some(d) = p.st_mut().door.as_mut() {
                    d.locked = locked;
                }
            }
        }
        Value::Nil
    });
    vmethod!(b, "areAllDoorsLocked", |v, c| Value::Bool(doors_of(&v).iter().all(|d| d.locked)));
    vmethod!(b, "isAnyDoorLocked", |v, c| Value::Bool(doors_of(&v).iter().any(|d| d.locked)));
    vmethod!(b, "haveOneDoorUnlocked", |v, c| Value::Bool(doors_of(&v).iter().any(|d| !d.locked)));
    vmethod!(b, "onHornStart", |v, c| {
        horn(&v, true);
        Value::Nil
    });
    vmethod!(b, "onHornStop", |v, c| {
        horn(&v, false);
        Value::Nil
    });
    vmethod!(b, "isHornSounding", |v, c| Value::Bool(v.st().sound_horn_on));
    vmethod!(b, "hasHorn", |v, c| Value::Bool(v.script().is_some_and(|s| s.borrow().sounds().horn_enable)));
}

fn doors_of(v: &BaseVehicle) -> Vec<pz_vehicles::part::VehicleDoor> {
    v.parts().iter().filter(|p| p.has_item() || p.st().script_part.is_some()).filter_map(|p| p.st().door).collect()
}

/// `onHornStart()` / `onHornStop()`. The horn sounds, and the zombies hear
/// it ([`horn_noise`]), as long as this is on.
fn horn(v: &VehicleRef, on: bool) {
    v.st_mut().sound_horn_on = on;
}

/// `canAccessContainer(partIndex, chr)`: the container's Lua test. Needs
/// the vehicles' Lua thread.
pub fn can_access_container(v: &VehicleRef, p: &pz_vehicles::part::PartRef, chr: &Value) -> bool {
    if !p.is_container() {
        return false;
    }
    let test = p.st().script_part.as_ref().and_then(|s| s.container.as_ref()?.lua_test.clone());
    match test.filter(|t| !t.is_empty()) {
        None => true,
        Some(test) => {
            vlua::call_bool(
                &test,
                &[vlua::LuaArg::Vehicle(v.clone()), vlua::LuaArg::Part(p.clone()), vlua::LuaArg::Value(chr.clone())],
            ) == Some(true)
        }
    }
}

/// What the zombies hear of a horn, once.
pub fn horn_noise(v: &BaseVehicle) {
    noise(v, 150);
}

/// A noise at the vehicle, as far as `radius` squares.
pub fn noise(v: &BaseVehicle, radius: i32) {
    let request = pz_characters::character::context::WorldSoundRequest {
        source: None,
        x: v.x().floor() as i32,
        y: v.y().floor() as i32,
        z: v.zi(),
        radius,
        volume: radius,
        stress_humans: false,
        zombie_ignore_dist: 0.0,
        stress_mod: 1.0,
    };
    let _ = crate::bind_zombie::register_world_sound(request, crate::bind_zombie::NoiseKind::Once);
}

type Emitter = pz_sound::world_emitters::EmitterRef;

/// A sound where the vehicle is.
pub fn play_at(v: &BaseVehicle, name: &str) -> Emitter {
    crate::bind_audio::sound_system().borrow_mut().play_world_clip(name, [v.x(), v.y(), v.z()], true).0
}

/// The key in the ignition or on the door.
fn keys(b: &ClassBuilder) {
    vmethod!(b, "isKeyIsOnDoor", |v, c| Value::Bool(v.st().key_is_on_door));
    vmethod!(b, "setKeyIsOnDoor", |v, c| {
        let on = bool_arg(c, 1);
        v.st_mut().key_is_on_door = on;
        Value::Nil
    });
    vmethod!(b, "setKeysInIgnition", |v, c| {
        v.set_keys_in_ignition(bool_arg(c, 1));
        Value::Nil
    });
    vmethod!(b, "getCurrentKey", |v, c| {
        let key = v.current_key().or_else(|| v.st().current_key.clone());
        key.map_or(Value::Nil, |k| crate::bind_items::item_value(&k))
    });
    vmethod!(b, "setCurrentKey", |v, c| {
        match crate::bind_items::item_arg_value(&c.arg(1)) {
            Some(key) => v.set_current_key(key),
            None => v.st_mut().current_key = None,
        }
        Value::Nil
    });
    vmethod!(b, "putKeyInIgnition", |v, c| {
        if let Some(key) = crate::bind_items::item_arg_value(&c.arg(1)) {
            let container = if c.nargs() > 2 { int_arg(c, 2) } else { -1 };
            v.put_key_in_ignition(key, container);
        }
        Value::Nil
    });
    vmethod!(b, "removeKeyFromIgnition", |v, c| {
        v.remove_key_from_ignition();
        Value::Nil
    });
    vmethod!(b, "putKeyOnDoor", |v, c| {
        if let Some(key) = crate::bind_items::item_arg_value(&c.arg(1)) {
            v.put_key_on_door(key);
        }
        Value::Nil
    });
    vmethod!(b, "removeKeyFromDoor", |v, c| {
        v.remove_key_from_door();
        Value::Nil
    });
    vmethod!(b, "syncKeyInIgnition", |_v, c| Value::Nil);
    vmethod!(b, "tryHotwire", |v, c| {
        let level = int_arg(c, 1);
        run(c, || v.try_hotwire(level));
        Value::Nil
    });
    vmethod!(b, "isHotwiredBroken", |v, c| Value::Bool(v.is_hotwired_broken()));
    vmethod!(b, "cheatHotwire", |v, c| {
        v.set_hotwired(bool_arg(c, 1));
        v.set_hotwired_broken(bool_arg(c, 2));
        Value::Nil
    });
    vmethod!(b, "isRegulator", |v, c| Value::Bool(v.is_regulator()));
    vmethod!(b, "setRegulator", |v, c| {
        v.set_regulator(bool_arg(c, 1));
        Value::Nil
    });
    vmethod!(b, "getRegulatorSpeed", |v, c| f(v.regulator_speed()));
    vmethod!(b, "setRegulatorSpeed", |v, c| {
        v.set_regulator_speed(num_arg(c, 1) as f32);
        Value::Nil
    });
    vmethod!(b, "getCurrentSpeedForRegulator", |v, c| f(v.current_speed_for_regulator()));
    vmethod!(b, "getCurrentAbsoluteSpeedKmHour", |v, c| f(v.current_absolute_speed_kmh()));
    vmethod!(b, "getSpeed2D", |v, c| f(v.speed_2d()));
    vmethod!(b, "isStopped", |v, c| Value::Bool(v.current_absolute_speed_kmh() < 0.8));
    vmethod!(b, "isDriveable", |v, c| Value::Bool(run(c, || v.is_driveable())));
    vmethod!(b, "isOperational", |v, c| Value::Bool(run(c, || v.is_operational())));
    vmethod!(b, "getVehicleTowing", |v, c| v.vehicle_towing().map_or(Value::Nil, |o| vlua::vehicle_value(&o)));
    vmethod!(b, "getVehicleTowedBy", |v, c| v.vehicle_towed_by().map_or(Value::Nil, |o| vlua::vehicle_value(&o)));
    vmethod!(b, "isKeyboardControlled", |v, c| Value::Bool(v.driver().as_ref().and_then(seated_character).is_some_and(
        |chr| {
            let i = chr.borrow().player.player_index;
            i == 0 && joypad_of(&chr).is_none()
        }
    )));
    vmethod!(b, "getJoypad", |v, c| Value::from(
        v.driver()
            .as_ref()
            .and_then(seated_character)
            .and_then(|chr| joypad_of(&chr))
            .unwrap_or(-1)
    ));
}

/// `VehicleScript.Passenger.SwitchSeat` for Lua.
struct LuaSwitchSeat(pz_vehicles::seats::SwitchSeat);

const SWITCH_SEAT_CLASS: &str = "zombie.scripting.objects.VehicleScript$Passenger$SwitchSeat";

impl pz_kahlua::value::LuaObject for LuaSwitchSeat {
    fn class_name(&self) -> &'static str {
        SWITCH_SEAT_CLASS
    }
    fn as_any(&self) -> &dyn Any {
        self
    }
}

pub(super) fn register_classes(thread: &mut pz_kahlua::Thread) {
    let b = crate::expose::expose_class(thread, SWITCH_SEAT_CLASS, None);
    let get = |c: &NativeCall<'_>| -> LuaResult<pz_vehicles::seats::SwitchSeat> {
        crate::expose::with_this::<LuaSwitchSeat, _>(c, |s| s.0.clone())
    };
    b.method("getSeat", move |c| {
        let v = get(c)?.seat;
        Ok(c.push(v))
    });
    b.method("getAnim", move |c| {
        let v = opt(get(c)?.anim);
        Ok(c.push(v))
    });
    b.method("getSound", move |c| {
        let v = opt(get(c)?.sound);
        Ok(c.push(v))
    });
    b.method("getRate", move |c| {
        let v = f(get(c)?.rate);
        Ok(c.push(v))
    });
}

#[cfg(test)]
#[path = "seats_tests.rs"]
mod tests;
