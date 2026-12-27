//! `ToggleDoor(chr)` of `IsoDoor` and of an `IsoThumpable` door for a
//! player: what the interact key does to a door once
//! `IsoPlayer.performContextualAction` has chosen it, and what the Lua
//! actions ask for.
//!
//! The key id of the door and of its building, the lock
//! (`canBeOpenFromInside`, the keys of the player's inventory and its key
//! rings, the `CustomLock` mod data, the "Locked" outcome), the open flag,
//! the open and closed sprites, the sound, the square's recalculation and
//! the path-finding and Lua notifications. The four parts of a double door
//! turn together: the outer two stay on their squares and the inner two
//! swing onto the next ones. A garage door's parts all roll up together.

use pz_characters::character::player::context::DoorActor;
use pz_inventory::floor_drop::HostResult;
use pz_inventory::lua_table::LuaValue;
use pz_pathfind::mover::ObjectRef;
use pz_world::objects::{IsoObject, ObjectKind};
use pz_world::square::SquareOwnerQueries;
use pz_world::save::lua_table::LuaKey;
use pz_world::sprite::SpriteIdx;
use pz_world::{IsoDirections, IsoObjectRef, ObjectSlot};

use crate::StatesWorldAdapter;

/// What a double door's sprite number moves by when its part opens.
const DD_NORTH_SPRITE: [i32; 4] = [5, 3, 4, 4];
const DD_WEST_SPRITE: [i32; 4] = [4, 4, 5, 3];

/// The state `IsoDoor` and a door `IsoThumpable` share.
#[derive(Clone, Copy, Debug)]
pub struct DoorState {
    pub north: bool,
    pub open: bool,
    pub locked: bool,
    pub locked_by_key: bool,
    pub open_sprite: Option<SpriteIdx>,
    pub closed_sprite: Option<SpriteIdx>,
    /// An `IsoThumpable` rather than an `IsoDoor`.
    pub built: bool,
}

/// The door state of `o`; `None` for anything that is not a door.
pub fn door_state(o: &IsoObject) -> Option<DoorState> {
    match &o.kind {
        ObjectKind::Door(d) => Some(DoorState {
            north: d.north,
            open: d.open,
            locked: d.locked,
            locked_by_key: d.locked_by_key,
            open_sprite: d.open_sprite,
            closed_sprite: d.closed_sprite,
            built: false,
        }),
        ObjectKind::Thumpable(t) if t.is_door => Some(DoorState {
            north: t.north,
            open: t.open,
            locked: t.locked,
            locked_by_key: t.locked_by_key,
            open_sprite: t.open_sprite,
            closed_sprite: t.closed_sprite,
            built: true,
        }),
        _ => None,
    }
}

/// Changes the open flag and the lock of a door.
pub fn edit_door(o: &mut IsoObject, f: impl FnOnce(&mut bool, &mut bool, &mut bool)) {
    match &mut o.kind {
        ObjectKind::Door(d) => f(&mut d.open, &mut d.locked, &mut d.locked_by_key),
        ObjectKind::Thumpable(t) if t.is_door => f(&mut t.open, &mut t.locked, &mut t.locked_by_key),
        _ => {}
    }
}

fn unlock(o: &IsoObjectRef) {
    edit_door(&mut o.borrow_mut(), |_, locked, by_key| {
        *locked = false;
        *by_key = false;
    });
}

impl StatesWorldAdapter<'_> {
    /// Whether something stands in the way on the square `p`: a solid
    /// thing, a tree or a vehicle.
    fn square_obstructed(&self, p: (i32, i32, i32)) -> bool {
        let solid = self.at(p).is_some_and(|sq| {
            let sq = sq.borrow();
            sq.is_solid(self.sprites) || sq.is_solid_trans(self.sprites) || sq.has_type(self.sprites.tables.ty.tree)
        });
        solid
            || crate::near_vehicles((p.0 as f32 + 0.5, p.1 as f32 + 0.5, p.2 as f32), |v| {
                v.is_intersecting_square(p.0, p.1, p.2)
            })
    }

    /// `isDoorObstructed(door)` / `isObstructed()`: of a double door, the
    /// squares its parts are on and swing over.
    pub fn door_obstructed(&self, r: ObjectRef) -> bool {
        if self.double_door_index(r) == -1 {
            return self.square_obstructed((r.x, r.y, r.z));
        }
        let Some((closed, open)) = self.double_door_squares(r) else { return false };
        closed.iter().chain(&open).any(|&p| self.square_obstructed(p))
    }

    /// The parts that open and lock together: the four of a double door,
    /// the ones of a garage door, or the door alone.
    pub fn door_parts(&self, r: ObjectRef) -> Vec<ObjectRef> {
        if self.double_door_index(r) != -1 {
            return (1..=4).filter_map(|i| self.double_door_object(r, i)).collect();
        }
        if self.garage_door_index(r) != -1 {
            let mut parts = vec![r];
            for next in [false, true] {
                let mut at = self.garage_neighbour(r, next);
                while let Some(p) = at {
                    if parts.contains(&p) {
                        break;
                    }
                    parts.push(p);
                    at = self.garage_neighbour(p, next);
                }
            }
            return parts;
        }
        vec![r]
    }

    /// `canBeOpenFromInside(chr)` for a player: standing inside, in the
    /// room of either side of the door, and the door is not `forceLocked`.
    fn can_be_open_from_inside(&self, r: ObjectRef, actor: &DoorActor<'_>) -> bool {
        let Some((sq_owner, o_owner)) = self.find(r) else { return false };
        let (outside, same_room) = {
            let sq = sq_owner.borrow();
            let o = o_owner.borrow();
            let north = door_state(&o).is_some_and(|d| d.north);
            let room = |p: (i32, i32, i32)| self.at(p).map(|s| s.borrow().room_id);
            let mine = room(actor.square);
            let outside = self.at(actor.square).is_some_and(|s| s.borrow().is_exterior(self.sprites));
            let opposite = self.opposite(&sq, north).map(|s| s.borrow().room_id);
            (outside, mine.is_some() && (mine == Some(sq.room_id) || mine == opposite))
        };
        !outside && same_room && !self.env().obj_has_prop(&o_owner.borrow(), "forceLocked")
    }

    /// `couldBeOpen(chr)` of a closed door for a player: whether
    /// [`Self::toggle_player_door`] would open it.
    pub fn player_could_open(&self, r: ObjectRef, actor: &DoorActor<'_>) -> bool {
        let Some((sq_owner, o_owner)) = self.find(r) else { return false };
        let (sq, o) = (sq_owner.borrow(), o_owner.borrow());
        let Some(door) = door_state(&o) else { return false };
        if self.env().hooks().object_barricaded(&sq, &o) {
            return false;
        }
        let custom_lock =
            matches!(o.mod_data.as_ref().and_then(|t| t.rawget(&LuaKey::Str("CustomLock".into()))), Some(LuaValue::Bool(true)));
        let locked = custom_lock || (door.locked || door.locked_by_key) && (door.built || !o.is_hoppable(self.sprites));
        let key_id = o.key_id;
        drop((sq, o));
        let let_out = || {
            if door.built {
                !self.at(actor.square).is_some_and(|s| s.borrow().is_exterior(self.sprites))
            } else {
                self.can_be_open_from_inside(r, actor)
            }
        };
        (!locked || (actor.have_key)(key_id) || !custom_lock && let_out()) && !self.door_obstructed(r)
    }

    /// The closed doors on the four edges of the actor's square that
    /// [`Self::player_could_open`].
    pub fn doors_to_open(&self, actor: &DoorActor<'_>) -> Vec<ObjectRef> {
        let (x, y, z) = actor.square;
        let Some(here) = self.at(actor.square) else { return Vec::new() };
        let env = self.env();
        let hooks = env.hooks();
        [(x, y - 1), (x, y + 1), (x - 1, y), (x + 1, y)]
            .into_iter()
            .filter_map(|(nx, ny)| here.get_door_to(self.at((nx, ny, z)).as_ref(), &*self.cell, &hooks))
            .filter_map(|(sq, o)| {
                let (sq, o) = (sq.borrow(), o.borrow());
                let closed = door_state(&o).is_some_and(|d| !d.open);
                closed.then(|| ObjectRef { x: sq.x, y: sq.y, z: sq.z, id: o.id })
            })
            .filter(|r| self.player_could_open(*r, actor))
            .collect()
    }

    /// `IsoDoor.checkKeyId()`: the door's key id, taken from the building
    /// of one of its sides when the door has none, and the `lockedByKey`
    /// flag of a locked door that has one.
    pub fn store_door_key_id(&mut self, r: ObjectRef) -> i32 {
        let Some((sq_owner, o_owner)) = self.find(r) else { return -1 };
        let key = {
            let sq = sq_owner.borrow();
            let o = o_owner.borrow();
            match door_state(&o) {
                Some(d) if !d.built => self.check_key_id(&sq, &o, d.north, false),
                _ => o.key_id,
            }
        };
        let mut o = o_owner.borrow_mut();
        if key != -1 {
            o.key_id = key;
        }
        let key_id = o.key_id;
        if let ObjectKind::Door(d) = &mut o.kind {
            if d.locked && !d.locked_by_key && key_id != -1 {
                d.locked_by_key = true;
            }
        }
        key_id
    }

    /// `ToggleDoor(chr)` / `ToggleDoorActual(chr)` of a local player in a
    /// single-player game.
    pub fn toggle_player_door(&mut self, r: ObjectRef, chr: i32, actor: &DoorActor<'_>) -> HostResult<()> {
        let Some((sq_owner, o_owner)) = self.find(r) else { return Ok(()) };
        let Some(door) = door_state(&o_owner.borrow()) else { return Ok(()) };
        let (hoppable, barricaded, garage) = {
            let o = o_owner.borrow();
            let sq = sq_owner.borrow();
            let env = self.env();
            (
                !door.built && o.is_hoppable(self.sprites),
                env.hooks().object_barricaded(&sq, &o),
                env.obj_has_prop(&o, "GarageDoor"),
            )
        };
        let prefix = self.sound_prefix(&o_owner.borrow());
        let outcome = |a: &mut Self, sound: &str, shake: bool| {
            a.engine.play_sound(chr, &format!("{prefix}{sound}"), Some(r));
            if shake {
                a.hit_door_effect(r);
            }
        };
        // A hoppable door (a gate) is never locked.
        if hoppable {
            unlock(&o_owner);
        }
        // TriggerBarricadedDoor also posts a halo note for a local player.
        if barricaded {
            outcome(self, "Blocked", true);
            return Ok(());
        }
        let key_id = self.store_door_key_id(r);
        // TODO(player): `timeSinceOpenDoor` / `timeSinceCloseDoor` of the
        // player.
        let outside = self.at(actor.square).is_some_and(|s| s.borrow().is_exterior(self.sprites));
        if door.built {
            // A built door keeps nobody in: only from outside is it locked.
            if !outside {
                unlock(&o_owner);
            }
        } else if self.can_be_open_from_inside(r, actor) {
            unlock(&o_owner);
        }
        let Some(door) = door_state(&o_owner.borrow()) else { return Ok(()) };
        let custom_lock = matches!(
            o_owner.borrow().mod_data.as_ref().and_then(|t| t.rawget(&LuaKey::Str("CustomLock".into()))),
            Some(LuaValue::Bool(true))
        );
        let has_key = (actor.have_key)(key_id);
        if (door.locked_by_key || custom_lock) && !door.open {
            if !has_key {
                // TODO(port): wasTryingToggleLockedDoor for the network state.
                outcome(self, "Locked", true);
                return Ok(());
            }
            outcome(self, "Unlock", false);
            outcome(self, "Open", false);
            for part in self.door_parts(r) {
                if let Some(o) = self.object_ref(part) {
                    unlock(&o);
                }
            }
        }
        let Some(door) = door_state(&o_owner.borrow()) else { return Ok(()) };
        if door.locked && !has_key && !door.open {
            outcome(self, "Locked", true);
            return Ok(());
        }
        // TODO(sounds): the halo note.
        if self.door_obstructed(r) {
            return Ok(());
        }
        if self.double_door_index(r) != -1 {
            if !self.toggle_double_door(r) {
                return Ok(());
            }
        } else if garage && self.garage_door_index(r) != -1 {
            for part in self.door_parts(r) {
                self.turn_door(part, true);
            }
        } else {
            self.turn_door(r, true);
        }
        outcome(self, if door.open { "Close" } else { "Open" }, false);
        self.engine.on_container_update();
        Ok(())
    }

    /// `ToggleDoorSilent()`: opens or closes without keys, sound or
    /// notice; a barricaded door stays.
    pub fn toggle_door_silent(&mut self, r: ObjectRef) {
        let Some((sq_owner, o_owner)) = self.find(r) else { return };
        if door_state(&o_owner.borrow()).is_none()
            || self.env().hooks().object_barricaded(&sq_owner.borrow(), &o_owner.borrow())
        {
            return;
        }
        drop((sq_owner, o_owner));
        if self.double_door_index(r) != -1 {
            self.toggle_double_door(r);
        } else if self.garage_door_index(r) != -1 {
            for part in self.door_parts(r) {
                self.turn_door(part, false);
            }
        } else {
            self.turn_door(r, false);
        }
    }

    /// Turns one door on its square: the open flag, the sprite and the
    /// square around it.
    fn turn_door(&mut self, r: ObjectRef, unlocks: bool) {
        let Some(o) = self.object_ref(r) else { return };
        let Some(d) = door_state(&o.borrow()) else { return };
        edit_door(&mut o.borrow_mut(), |open, locked, by_key| {
            *open = !d.open;
            if unlocks {
                *locked = false;
                *by_key = false;
            }
        });
        self.replace_object_sprite_tile(&o, if d.open { d.closed_sprite } else { d.open_sprite });
        self.square_refreshed((r.x, r.y, r.z));
    }

    /// The square changed: its flags and its neighbours', and those who
    /// follow the map's shape.
    pub fn square_refreshed(&mut self, p: (i32, i32, i32)) {
        self.cell.recalc_all_with_neighbours(p.0, p.1, p.2, self.meta, self.sprites);
        self.engine.geometry_changed(self.cell, self.meta, self.sprites, p);
    }

    /// `IsoDoor.toggleDoubleDoor(obj, ...)`: the four parts at once. The
    /// inner ones need the squares they swing onto; without them the door
    /// stays as it is.
    fn toggle_double_door(&mut self, r: ObjectRef) -> bool {
        let Some((closed, open)) = self.double_door_squares(r) else { return false };
        let Some(d) = self.object_ref(r).and_then(|o| door_state(&o.borrow())) else { return false };
        let to = if d.open { &closed } else { &open };
        if to.iter().any(|&p| self.at(p).is_none()) {
            return false;
        }
        let offsets = if d.north { DD_NORTH_SPRITE } else { DD_WEST_SPRITE };
        for (i, part) in (1..=4).filter_map(|i| self.double_door_object(r, i).map(|p| (i as usize - 1, p))).collect::<Vec<_>>() {
            let Some(o) = self.object_ref(part) else { continue };
            edit_door(&mut o.borrow_mut(), |open, locked, by_key| {
                *open = !d.open;
                *locked = false;
                *by_key = false;
            });
            let now = o.borrow().sprite.tile_projection();
            let by = if d.open { -offsets[i] } else { offsets[i] };
            if let Some(next) = now.and_then(|s| self.sprites.sprite_with_offset(s, by).ok().flatten()) {
                self.replace_object_sprite_tile(&o, Some(next));
            }
            let from = (part.x, part.y, part.z);
            if to[i] != from {
                self.move_special_object(part, to[i]);
                self.square_refreshed(from);
            }
            self.square_refreshed(to[i]);
        }
        true
    }

    /// Takes an object off its square and puts the same one on `to`.
    fn move_special_object(&mut self, r: ObjectRef, to: (i32, i32, i32)) -> Option<ObjectRef> {
        let target = self.at(to)?;
        let slot = {
            let from = self.cell.get_grid_square_mut(r.x, r.y, r.z)?;
            let mut from = from.borrow_mut();
            let i = from.object_index(r.id)?;
            from.special_objects.retain(|&id| id != r.id);
            from.objects.remove(i)
        };
        self.runtime.forget(r);
        self.insert_special_object(&target, slot)
    }

    /// Puts `slot` on `target` with a number of its own there, listed among
    /// the special objects.
    pub(crate) fn insert_special_object(&mut self, target: &pz_world::SquareRef, slot: ObjectSlot) -> Option<ObjectRef> {
        let object = slot.ref_handle();
        let mut retired = pz_entity::RetiredComponents::new();
        let placed = {
            let mut sq = target.borrow_mut();
            let id = sq.new_object_id();
            {
                let mut o = object.borrow_mut();
                o.id = id;
                o.replace_square(Some(target), &mut retired);
            }
            let index = sq.place_wall_and_door_check(self.sprites, &object.borrow(), -1);
            if index >= 0 && (index as usize) <= sq.objects.len() {
                sq.objects.insert(index as usize, slot);
            } else {
                sq.objects.push(slot);
            }
            sq.special_objects.push(id);
            ObjectRef { x: sq.x, y: sq.y, z: sq.z, id }
        };
        self.cell.retire_components(retired);
        Some(placed)
    }

    /// `getSpriteEdge(ignoreOpen)` of a door.
    pub fn door_edge(&self, r: ObjectRef, ignore_open: bool) -> Option<IsoDirections> {
        let o = self.object_ref(r)?;
        let edge = self.sprite_edge(&o.borrow(), ignore_open);
        edge
    }

    /// `getOtherSideOfDoor(chr)`: the square across the door from the one
    /// the character stands on.
    pub fn other_side_of_door(&self, r: ObjectRef, chr: (i32, i32, i32)) -> Option<(i32, i32, i32)> {
        let (sq, o) = self.find(r)?;
        let north = door_state(&o.borrow())?.north;
        let here = (r.x, r.y, r.z);
        let across = self.opposite(&sq.borrow(), north).map(|s| {
            let s = s.borrow();
            (s.x, s.y, s.z)
        });
        if chr == here { across } else { Some(here) }
    }
}
