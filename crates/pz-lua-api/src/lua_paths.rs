//! `IsoGameCharacter.getPathFindBehavior2()` for Lua: the walks of the
//! timed actions (`ISWalkToTimedAction`, `ISPathFindAction`).
//!
//! The behaviour lives with the path finder, in the engine, which reads the
//! whole map. What a script asks waits here until its action's turn ends,
//! when the engine walks the character ([`take`]) and leaves the answer for
//! the next `update()` ([`answer`]).

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use pz_kahlua::{LuaError, LuaObject, LuaResult, NativeCall, Thread, Value};
use pz_pathfind::behavior::hooks::SeatingHooks;
use pz_pathfind::behavior::BehaviorResult;
use pz_pathfind::mover::{ObjectRef, PathMover};

use crate::bind_character_sim::{chr_of, ISO_GAME_CHARACTER_CLASS};
use crate::expose::{bool_arg, enum_value, expose_class, expose_enum, int_arg, num_arg, with_this};

pub const PATH_FIND_BEHAVIOR_CLASS: &str = "zombie.pathfind.PathFindBehavior2";
const RESULT_CLASS: &str = "zombie.pathfind.PathFindBehavior2$BehaviorResult";

/// Where a script sends its character.
#[derive(Clone, Debug, PartialEq)]
pub enum Goal {
    Square(i32, i32, i32),
    Point(f32, f32, f32),
    /// The nearest of some `x, y, z`.
    Nearest(Vec<f32>),
    Seat { furniture: ObjectRef, any_part: bool },
    BesideVehicle(i16),
    VehicleArea(i16, String),
    VehicleSeat(i16, i32),
}

/// What a script asked, in its order.
#[derive(Clone, Debug, PartialEq)]
pub enum Ask {
    Go(Goal),
    /// `update()`: one more frame of walking.
    Walk,
    /// `cancel()`.
    Cancel,
    /// `setPath2(nil)`.
    Forget,
}

/// The places beside the furniture a script wants to sit on, as
/// `SeatingManager.getAdjacentPosition` gave them.
#[derive(Clone, Debug, Default)]
pub struct Seats {
    beside: Vec<(ObjectRef, &'static str, &'static str, (f32, f32, f32))>,
    /// The other parts of the piece of furniture, by the part asked for.
    parts: Vec<ObjectRef>,
}

impl SeatingHooks for Seats {
    fn adjacent_position(&self, _: &dyn PathMover, of: ObjectRef, direction: &str, side: &str) -> Option<(f32, f32, f32)> {
        self.beside.iter().find(|(o, d, s, _)| *o == of && *d == direction && *s == side).map(|p| p.3)
    }
    fn sprite_grid_objects_excluding_self(&self, of: ObjectRef) -> Vec<ObjectRef> {
        self.parts.iter().filter(|p| **p != of).copied().collect()
    }
    fn object_exists(&self, _: ObjectRef) -> bool {
        true
    }
}

struct Walk {
    asked: Vec<Ask>,
    result: BehaviorResult,
    seats: Rc<Seats>,
    /// The furniture the walk ends at, by its Lua object.
    furniture: Vec<(ObjectRef, Value)>,
    /// Which one the engine chose.
    seat: Option<ObjectRef>,
}

/// What the player holds down this frame, for `pressedMovement` and
/// `pressedCancelAction`.
#[derive(Clone, Copy, Debug, Default)]
pub struct Pressed {
    pub movement: bool,
    /// With the movement of the character blocked, too.
    pub movement_blocked: bool,
    pub cancel: bool,
}

thread_local! {
    static WALKS: RefCell<HashMap<i32, Walk>> = RefCell::default();
    static PRESSED: RefCell<HashMap<i32, Pressed>> = RefCell::default();
}

pub(crate) fn reset_session_handles() {
    WALKS.with(|w| w.borrow_mut().clear());
    PRESSED.with(|p| p.borrow_mut().clear());
}

/// What the scripts asked for character `id` since the last call, with the
/// seats around its goal.
pub fn take(id: i32) -> Option<(Vec<Ask>, Rc<Seats>)> {
    WALKS.with(|w| {
        let mut w = w.borrow_mut();
        let walk = w.get_mut(&id).filter(|w| !w.asked.is_empty())?;
        Some((std::mem::take(&mut walk.asked), walk.seats.clone()))
    })
}

/// How character `id`'s walk goes, and the seat it goes to.
pub fn answer(id: i32, result: BehaviorResult, seat: Option<ObjectRef>) {
    WALKS.with(|w| {
        if let Some(walk) = w.borrow_mut().get_mut(&id) {
            walk.result = result;
            walk.seat = seat;
        }
    });
}

/// What the player of character `id` holds down.
pub fn pressed(id: i32, now: Pressed) {
    PRESSED.with(|p| p.borrow_mut().insert(id, now));
}

fn ask(id: i32, what: Ask) {
    WALKS.with(|w| {
        let mut w = w.borrow_mut();
        let walk = w.entry(id).or_insert_with(|| Walk {
            asked: Vec::new(),
            result: BehaviorResult::Working,
            seats: Rc::default(),
            furniture: Vec::new(),
            seat: None,
        });
        if matches!(what, Ask::Go(_)) {
            walk.result = BehaviorResult::Working;
            walk.seat = None;
        }
        walk.asked.push(what);
    });
}

struct Behavior(i32);
impl LuaObject for Behavior {
    fn class_name(&self) -> &str {
        PATH_FIND_BEHAVIOR_CLASS
    }
    fn as_any(&self) -> &dyn std::any::Any {
        self
    }
}

fn id_of(c: &NativeCall<'_>) -> LuaResult<i32> {
    with_this::<Behavior, _>(c, |b| b.0)
}

fn go(c: &NativeCall<'_>, goal: Goal) -> LuaResult<usize> {
    ask(id_of(c)?, Ask::Go(goal));
    Ok(0)
}

fn vehicle(c: &NativeCall<'_>) -> LuaResult<i16> {
    pz_vehicles::lua::vehicle_from_value(&c.arg(1))
        .map(|v| v.st().vehicle_id)
        .ok_or_else(|| LuaError::Runtime { class: "java.lang.NullPointerException", message: "vehicle".into() })
}

fn null(what: &str) -> LuaError {
    LuaError::Runtime { class: "java.lang.NullPointerException", message: what.into() }
}

/// The numbers of a Lua list, in order.
fn numbers(v: &Value) -> Vec<f32> {
    let Value::Table(t) = v else { return Vec::new() };
    (1..).map_while(|i| t.get_own(&Value::Num(f64::from(i))).as_num()).map(|n| n as f32).collect()
}

fn sit_on(c: &NativeCall<'_>) -> LuaResult<usize> {
    let (asked, any_part) = (c.arg(1), bool_arg(c, 2));
    let furniture = crate::bind_world_object::object_ref(&asked)?.ok_or_else(|| null("furniture"))?;
    let mut parts = vec![(furniture, asked.clone())];
    if any_part {
        for other in crate::world_menu_logic::sprite_grid::objects(&asked, false)? {
            if let Some(r) = crate::bind_world_object::object_ref(&other)? {
                parts.push((r, other));
            }
        }
    }
    let mut seats = Seats { beside: Vec::new(), parts: parts.iter().map(|p| p.0).collect() };
    for (part, value) in &parts {
        for direction in ["N", "S", "W", "E"] {
            for side in ["Front", "Left", "Right"] {
                if let Some([x, y, z]) = crate::bind_seating::beside(value, direction, side)? {
                    seats.beside.push((*part, direction, side, (x, y, z)));
                }
            }
        }
    }
    let id = id_of(c)?;
    ask(id, Ask::Go(Goal::Seat { furniture, any_part }));
    WALKS.with(|w| {
        if let Some(walk) = w.borrow_mut().get_mut(&id) {
            walk.seats = Rc::new(seats);
            walk.furniture = parts;
        }
    });
    Ok(0)
}

pub fn register(thread: &mut Thread) {
    expose_enum(thread, RESULT_CLASS, &["Working", "Failed", "Succeeded"]);
    let b = expose_class(thread, PATH_FIND_BEHAVIOR_CLASS, Some("java.lang.Object"));
    b.method("pathToLocation", |c| go(c, Goal::Square(int_arg(c, 1), int_arg(c, 2), int_arg(c, 3))));
    b.method("pathToLocationF", |c| go(c, Goal::Point(num_arg(c, 1) as f32, num_arg(c, 2) as f32, num_arg(c, 3) as f32)));
    b.method("pathToNearestTable", |c| {
        let places = numbers(&c.arg(1));
        if places.is_empty() || !places.len().is_multiple_of(3) {
            return Err(LuaError::Runtime {
                class: "java.lang.IllegalArgumentException",
                message: "locations must be x,y,z triples".into(),
            });
        }
        go(c, Goal::Nearest(places))
    });
    b.method("pathToSitOnFurniture", |c| sit_on(c));
    b.method("pathToVehicleAdjacent", |c| go(c, Goal::BesideVehicle(vehicle(c)?)));
    b.method("pathToVehicleArea", |c| {
        let area = crate::expose::str_arg(c, 2).ok_or_else(|| null("area"))?;
        go(c, Goal::VehicleArea(vehicle(c)?, area.to_string()))
    });
    b.method("pathToVehicleSeat", |c| go(c, Goal::VehicleSeat(vehicle(c)?, int_arg(c, 2))));
    b.method("pathToGrabCorpse", |c| {
        // Beside the body, wherever there is room.
        let body = crate::bind_dead_body::dead_body_of(&c.arg(1)).ok_or_else(|| null("body"))?;
        let (x, y, z) = {
            let body = body.try_borrow().map_err(|_| crate::bind_world_object::borrowed("IsoDeadBody"))?;
            (body.base.x, body.base.y, body.base.z)
        };
        let around = [(0.0, 0.0), (0.4, 0.0), (-0.4, 0.0), (0.0, 0.4), (0.0, -0.4)];
        go(c, Goal::Nearest(around.iter().flat_map(|(dx, dy)| [x + dx, y + dy, z]).collect()))
    });
    b.method("update", |c| {
        let id = id_of(c)?;
        ask(id, Ask::Walk);
        let name = match WALKS.with(|w| w.borrow().get(&id).map(|w| w.result)) {
            Some(BehaviorResult::Failed) => "Failed",
            Some(BehaviorResult::Succeeded) => "Succeeded",
            _ => "Working",
        };
        Ok(c.push(enum_value(RESULT_CLASS, name)))
    });
    b.method("cancel", |c| {
        ask(id_of(c)?, Ask::Cancel);
        Ok(0)
    });
    b.method("getGoalSitOnFurnitureObject", |c| {
        let id = id_of(c)?;
        let v = WALKS.with(|w| {
            let w = w.borrow();
            let walk = w.get(&id)?;
            let chosen = walk.furniture.iter().find(|(r, _)| Some(*r) == walk.seat).or(walk.furniture.first());
            chosen.map(|(_, v)| v.clone())
        });
        Ok(c.push(v.unwrap_or(Value::Nil)))
    });

    let b = expose_class(thread, ISO_GAME_CHARACTER_CLASS, None);
    b.method("getPathFindBehavior2", |c| {
        let id = chr_of(c)?.borrow().id;
        Ok(c.push(Value::Object(Rc::new(Behavior(id)))))
    });
    b.method("setPath2", |c| {
        // Only the engine makes paths: a script lets go of the one it had.
        let chr = chr_of(c)?;
        chr.borrow_mut().clear_path2();
        let id = chr.borrow().id;
        ask(id, Ask::Forget);
        Ok(0)
    });
    b.method("pressedMovement", |c| {
        let id = chr_of(c)?.borrow().id;
        let now = PRESSED.with(|p| p.borrow().get(&id).copied()).unwrap_or_default();
        Ok(c.push(if bool_arg(c, 1) { now.movement_blocked } else { now.movement }))
    });
    b.method("pressedCancelAction", |c| {
        let id = chr_of(c)?.borrow().id;
        Ok(c.push(PRESSED.with(|p| p.borrow().get(&id).is_some_and(|p| p.cancel))))
    });
}
