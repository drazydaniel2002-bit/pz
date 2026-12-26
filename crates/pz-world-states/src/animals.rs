//! What the animals read of the loaded cell and do to it. The things only an
//! animal knows (its feed, its hutch, the zones of the farm) are
//! `pz_animals::AnimalWorld`, which the owner of the animals makes over
//! [`AnimalSurroundings`].

use std::any::Any;

use pz_pathfind::mover::ObjectRef;
use pz_world::objects::ObjectKind;
use pz_world::{IsoCell, IsoMetaGrid, IsoSpriteManager};

use crate::{StatesWorldAdapter, Thumper};

/// The world around an animal while it is updating.
pub struct AnimalSurroundings<'a> {
    pub cell: &'a mut IsoCell,
    pub meta: &'a IsoMetaGrid,
    pub sprites: &'a mut IsoSpriteManager,
    /// The other characters (the owner's `CharacterList<I>`).
    pub characters: Option<&'a mut dyn Any>,
    /// The animal, as it was when its update began.
    pub actor: Option<Thumper>,
}

type Pos = (i32, i32, i32);

impl StatesWorldAdapter<'_> {
    /// `square.isFree(false)`, whoever stands on it.
    pub(crate) fn free_ignoring_characters(&self, sq: Pos) -> bool {
        self.at(sq).is_some_and(|s| self.env().is_free(&s.borrow()))
    }

    pub(crate) fn blocked_between(&self, a: Pos, b: Pos) -> bool {
        let (Some(a), Some(b)) = (self.at(a), self.at(b)) else { return false };
        let (a, b) = (a.borrow(), b.borrow());
        self.env().is_blocked_to(&a, Some(&b))
    }

    pub(crate) fn has_window_to(&self, a: Pos, b: Pos) -> bool {
        let (Some(a), Some(b)) = (self.at(a), self.at(b)) else { return false };
        let (a, b) = (a.borrow(), b.borrow());
        a.is_window_to(Some(&b), self.sprites, self.cell)
    }

    pub(crate) fn wall_between(&self, a: Pos, b: Pos) -> bool {
        let (Some(a), Some(b)) = (self.at(a), self.at(b)) else { return false };
        let (a, b) = (a.borrow(), b.borrow());
        a.is_wall_to(Some(&b), self.sprites, self.cell)
    }

    pub(crate) fn has_roof(&self, sq: Pos) -> bool {
        self.at(sq).is_some_and(|s| s.borrow().have_roof)
    }

    pub(crate) fn has_solid_trans(&self, sq: Pos) -> bool {
        let flag = self.sprites.tables.flag.solidtrans;
        self.at(sq).is_some_and(|s| s.borrow().has(flag))
    }

    /// An animal that follows a trail walks off the loaded map: true when
    /// the owner took it out of the world.
    pub(crate) fn animal_leaves_map(&mut self, chr: i32, x: i32, y: i32) -> bool {
        !self.cell.chunks.contains_key(&(x.div_euclid(8), y.div_euclid(8))) && self.engine.animal_left_map(chr)
    }

    /// `IsoThumpable.animalHit(animal)`: the thing loses what the animal's
    /// strength takes from it. Whether it gave way, and whether it is a
    /// door that stands open.
    pub(crate) fn animal_hits_thumpable(&mut self, r: ObjectRef, animal: i32) -> (bool, bool) {
        let Some(object) = self.object_ref(r) else { return (false, false) };
        let (health, open) = {
            let mut object = object.borrow_mut();
            let ObjectKind::Thumpable(t) = &mut object.kind else { return (false, false) };
            t.health -= self.engine.animal_thump_strength(animal);
            (t.health, t.is_door && t.open)
        };
        self.engine.play_sound(animal, "ZombieThumpGeneric", Some(r));
        if health <= 0 {
            self.destroy_from_outside(r);
            return (true, false);
        }
        (false, open)
    }

    /// `obj.Damage(damage)` of what an animal throws itself at.
    pub(crate) fn animal_damages(&mut self, r: ObjectRef, damage: f32) {
        let damage = damage as i32;
        let Some(object) = self.object_ref(r) else { return };
        let health = {
            let mut object = object.borrow_mut();
            match &mut object.kind {
                ObjectKind::Door(d) => {
                    d.health -= damage;
                    d.health
                }
                ObjectKind::Thumpable(t) => {
                    t.health -= damage;
                    t.health
                }
                _ => {
                    let left = self.runtime.object_damage.entry(r).or_insert(100);
                    *left -= damage;
                    (*left).max(1)
                }
            }
        };
        if health <= 0 {
            self.destroy_from_outside(r);
        }
    }

    /// The vehicle runs into the animal: how fast, in km/h.
    pub(crate) fn vehicle_hits(&self, vehicle: i16, next: (f32, f32), at: (f32, f32)) -> Option<f32> {
        let v = pz_vehicles::manager::vehicle_by_id(vehicle)?;
        if !v.should_collide_with_characters() {
            return None;
        }
        let dist = ((at.0 - v.x()).powi(2) + (at.1 - v.y()).powi(2)).sqrt();
        v.test_collision_with_character(next.0, next.1, dist, 0.3)?;
        v.hit_character(at.0, at.1).map(|hit| hit.kmh())
    }
}
