//! The window, sheet-rope and wall hooks of [`StateWorld`]: what
//! `OpenWindowState`, `CloseWindowState`, `SmashWindowState`,
//! `ClimbSheetRopeState`, `ClimbDownSheetRopeState` and
//! `ClimbOverWallState` read and change of the cell (`IsoWindow`'s
//! state, `setPermaLocked`, `WeaponHit` without a weapon,
//! `IsoBarricade.WeaponHit`, the sheet-rope squares,
//! `calculateClimbOutcome`, `IsoPlayer.canClimbOverWall` and
//! `isSafeToClimbOver`, and the wall's `FenceTypeHigh`).
//!
//! [`StateWorld`]: pz_characters::character::state::StateWorld

use pz_characters::character::state::{SheetRopeExit, SheetRopeSquare, WindowInfo};
use pz_pathfind::mover::ObjectRef;
use pz_world::java::fastfloor;
use pz_world::objects::{IsoObject, ObjectKind};
use pz_world::{IsoDirections, IsoGridSquare, SquareOwnerQueries};

use crate::{StatesWorldAdapter, Thumper, WorldSoundRequest};

fn oref(sq: &IsoGridSquare, o: &IsoObject) -> ObjectRef {
    ObjectRef {
        x: sq.x,
        y: sq.y,
        z: sq.z,
        id: o.id,
    }
}

impl StatesWorldAdapter<'_> {
    /// An `IsoWindow`'s state.
    pub fn window_info_of(&self, r: ObjectRef) -> Option<WindowInfo> {
        let (sq_owner, o_owner) = self.find(r)?;
        let sq = sq_owner.borrow();
        let o = o_owner.borrow();
        let ObjectKind::Window(w) = &o.kind else {
            return None;
        };
        Some(WindowInfo {
            square: (sq.x, sq.y, sq.z),
            north: w.north,
            in_world: true,
            locked: w.locked,
            perma_locked: w.perma_locked,
            open: w.open,
            destroyed: w.destroyed,
            invincible: self.window_invincible(&sq, &o, w.north),
        })
    }

    pub(crate) fn debug_unlock_window_at(&self, window: ObjectRef, opening: bool) -> pz_entity::runtime_load::HostResult<()> {
        use pz_entity::runtime_load::RuntimeHostError;
        let Some(window) = self.object_ref(window) else { return Ok(()) };
        let mut body = window.try_borrow_mut().map_err(|_| RuntimeHostError::Borrowed("debug unlock window"))?;
        if opening && !body.sprite.try_read(self.sprites)?.is_some_and(|sprite|
            !sprite.properties.has_name(&self.sprites.alias, "WindowLocked")) {
            return Ok(())
        }
        if let ObjectKind::Window(window) = &mut body.kind {
            window.locked = false;
            window.perma_locked = false;
        }
        Ok(())
    }

    /// `window.setPermaLocked(perma)` (`sync()` is the network's).
    pub fn set_window_perma_locked_at(&mut self, r: ObjectRef, perma: bool) {
        self.with_object_mut(r, |o| {
            if let ObjectKind::Window(w) = &mut o.kind {
                w.perma_locked = perma;
            }
        });
    }

    /// `WorldSoundManager.instance.addSound(chr, x, y, z, 20, 20, false,
    /// 0.0f, 15.0f)` of a weapon hit.
    pub(crate) fn weapon_hit_sound(&mut self, chr: i32, r: ObjectRef) {
        self.engine.add_world_sound(WorldSoundRequest {
            source: Some(chr),
            x: r.x,
            y: r.y,
            z: r.z,
            radius: 20,
            volume: 20,
            stress_humans: false,
            zombie_ignore_dist: 0.0,
            stress_mod: 15.0,
        });
    }

    /// `IsoWindow.WeaponHit(owner, null)` off the client: the thumpable
    /// (a barricade takes the hit), the damage, the sound, and a player's
    /// hit breaks the pane.
    pub fn window_weapon_hit_by(&mut self, r: ObjectRef, t: &Thumper, player: bool) {
        let Some(target) = self.thumpable_for(r, Some(t)) else {
            return;
        };
        if target != r {
            self.barricade_weapon_hit(target, t);
            return;
        }
        self.engine.weapon_hit_thumpable(t.id, r);
        self.damage_hit_window(r, t, player);
    }

    /// Resume after Lua has examined or changed the receiver. A replacement
    /// with the same square and ID must never inherit the original hit.
    pub fn finish_window_hit(&mut self, target: &pz_characters::character::state::cx::WindowHitTarget, actor: &Thumper, player: bool) {
        let r = target.location;
        if !self.object_ref(r).is_some_and(|object| std::rc::Rc::ptr_eq(&object, &target.object)) { return }
        let metal = match &target.object.borrow().kind {
            ObjectKind::Window(_) => None,
            ObjectKind::Barricade(b) => Some(b.metal_health > 0 || b.metal_bar_health > 0),
            _ => return,
        };
        if let Some(metal) = metal {
            self.damage_hit_barricade(r, actor, metal);
        } else {
            self.damage_hit_window(r, actor, player);
        }
    }

    pub(crate) fn damage_hit_window(&mut self, r: ObjectRef, t: &Thumper, player: bool) {
        // weapon == null: `damage(100.0f, owner)`.
        self.window_damage(r, 100, t);
        self.weapon_hit_sound(t.id, r);
        let Some((sq_owner, o_owner)) = self.find(r) else {
            return;
        };
        let sq = sq_owner.borrow();
        let o = o_owner.borrow();
        let ObjectKind::Window(w) = &o.kind else {
            return;
        };
        let invincible = self.window_invincible(&sq, &o, w.north);
        drop(o);
        drop(sq);
        if player && !invincible {
            self.with_object_mut(r, |o| {
                if let ObjectKind::Window(w) = &mut o.kind {
                    w.health = 0;
                }
            });
        }
        let Some(w_owner) = self.object_ref(r) else {
            return;
        };
        let Ok(w) = std::cell::Ref::filter_map(w_owner.borrow(), |o| match &o.kind {
            ObjectKind::Window(value) => Some(value),
            _ => None,
        }) else {
            return;
        };
        let destroyed = !w.destroyed && w.health <= 0;
        drop(w);
        if destroyed {
            self.smash_window(r, true);
            self.add_broken_glass(r, t);
        }
    }

    /// `IsoBarricade.WeaponHit(owner, null)` off the client.
    fn barricade_weapon_hit(&mut self, r: ObjectRef, t: &Thumper) {
        let Some(b_owner) = self.object_ref(r) else {
            return;
        };
        let Ok(b) = std::cell::Ref::filter_map(b_owner.borrow(), |o| match &o.kind {
            ObjectKind::Barricade(value) => Some(value),
            _ => None,
        }) else {
            return;
        };
        if b.is_destroyed() {
            return;
        }
        let metal = b.metal_health > 0 || b.metal_bar_health > 0;
        drop(b);
        self.engine.weapon_hit_thumpable(t.id, r);
        self.damage_hit_barricade(r, t, metal);
    }

    fn damage_hit_barricade(&mut self, r: ObjectRef, t: &Thumper, metal: bool) {
        self.barricade_blow(r, t, metal, 100.0);
    }

    /// A blow of `damage` on a barricade, with its sound and its end.
    pub(crate) fn barricade_blow(&mut self, r: ObjectRef, t: &Thumper, metal: bool, damage: f32) {
        let sound = if metal {
            "HitBarricadeMetal"
        } else {
            "HitBarricadePlank"
        };
        self.engine.play_world_sound(sound, (r.x, r.y, r.z));
        self.barricade_damage(r, damage);
        self.weapon_hit_sound(t.id, r);
        let destroyed = self.object_ref(r).is_some_and(
            |o| matches!(&o.borrow().kind, ObjectKind::Barricade(b) if b.is_destroyed()),
        );
        if destroyed {
            let sound2 = if metal {
                "BreakBarricadeMetal"
            } else {
                "BreakBarricadePlank"
            };
            self.engine.play_sound(t.id, sound2, None);
            self.remove_object(r, false);
        } else {
            self.hit_door_effect(r);
        }
    }

    /// The sheet-rope view of a square.
    pub fn sheet_rope_square_at(&self, p: (i32, i32, i32)) -> Option<SheetRopeSquare> {
        let env = self.env();
        let sq_owner = env.at(p)?;
        let sq = sq_owner.borrow();
        let has = |n: &str| env.sq_has(&sq, n);
        Some(SheetRopeSquare {
            sheet_rope: env.is_sheet_rope_here(&sq),
            can_climb_here: env.can_climb_here(&sq),
            top: has("climbSheetTopN")
                || has("climbSheetTopS")
                || has("climbSheetTopW")
                || has("climbSheetTopE"),
            solid_floor: sq.treat_as_solid_floor(self.sprites),
            solidtrans: sq.has(self.sprites.tables.flag.solidtrans),
            n: has("climbSheetN") || has("climbSheetTopN"),
            s: has("climbSheetS") || has("climbSheetTopS"),
            w: has("climbSheetW") || has("climbSheetTopW"),
            e: has("climbSheetE") || has("climbSheetTopE"),
        })
    }

    /// `getChunk().getMinLevel()` / `getMaxLevel()` of a square's chunk.
    pub fn chunk_levels_at(&self, p: (i32, i32, i32)) -> (i32, i32) {
        self.cell
            .chunks
            .get(&(p.0.div_euclid(8), p.1.div_euclid(8)))
            .map_or((0, 0), |c| (c.min_level, c.max_level))
    }

    /// `ClimbSheetRopeState.calculateClimbOutcome(chr)` at the top square
    /// `target`, facing `dir`.
    pub fn sheet_rope_exit_for(
        &mut self,
        t: &Thumper,
        target: (i32, i32, i32),
        dir: IsoDirections,
    ) -> SheetRopeExit {
        let Some(sq) = self.at(target) else {
            return SheetRopeExit::Blocked;
        };
        // The original dereferences the square beyond.
        let Some(exit) = sq.borrow().get_adjacent_square(dir, self.cell) else {
            return SheetRopeExit::Blocked;
        };
        if !exit.borrow().treat_as_solid_floor(self.sprites) {
            return SheetRopeExit::Blocked;
        }
        let north = matches!(dir, IsoDirections::N | IsoDirections::S);
        let window = sq.get_edge_element_to(Some(&exit), self.cell, &|s, facing| {
            let object = s.borrow().get_window_facing(facing)?;
            Some((s.clone(), object))
        });
        if let Some((square, object)) = window {
            let (r, open) = {
                let s = square.borrow();
                let o = object.borrow();
                (
                    oref(&s, &o),
                    matches!(&o.kind, ObjectKind::Window(w) if w.open),
                )
            };
            if !open {
                self.engine.toggle_window(self.cell, self.meta, self.sprites, r, t)
                    .expect("exclusive state window mutation");
            }
            // Native keeps the found window receiver across ToggleWindow.
            // A callback may replace its coordinate or numeric object ID.
            let climb = self.window_can_climb_through(&square.borrow(), &object.borrow(), Some(t));
            if !climb {
                return SheetRopeExit::Blocked;
            }
            return SheetRopeExit::OpenWindow(r);
        }
        let hooks = self.env().hooks();
        let found = sq
            .get_window_thumpable_to(Some(&exit), self.sprites, self.cell, &hooks)
            .map(|(s, o)| {
                let s = s.borrow();
                let o = o.borrow();
                (
                    oref(&s, &o),
                    self.thumpable_can_climb_through(&s, &o, Some(t)),
                )
            });
        if let Some((r, climb)) = found {
            return if climb {
                SheetRopeExit::OpenWindow(r)
            } else {
                SheetRopeExit::Blocked
            };
        }
        let fence =
            |a: &Self| a.can_climb_through_helper(t, &sq.borrow(), Some(&exit.borrow()), north);
        if sq
            .get_hoppable_thumpable_to(Some(&exit), self.cell, &hooks)
            .is_some()
        {
            return if fence(self) {
                SheetRopeExit::Fence
            } else {
                SheetRopeExit::Blocked
            };
        }
        let frame = sq
            .get_window_frame_to(Some(&exit), self.cell)
            .and_then(|(s, o)| {
                let s = s.borrow();
                let o = o.borrow();
                match &o.kind {
                    ObjectKind::WindowFrame { north } => Some((
                        oref(&s, &o),
                        self.frame_can_climb_through(&s, *north, Some(t)),
                    )),
                    _ => None,
                }
            });
        if let Some((r, climb)) = frame {
            return if climb {
                SheetRopeExit::WindowFrame(r)
            } else {
                SheetRopeExit::Blocked
            };
        }
        if sq
            .get_wall_hoppable_to(Some(&exit), self.sprites, self.cell)
            .is_some()
        {
            return if fence(self) {
                SheetRopeExit::Fence
            } else {
                SheetRopeExit::Blocked
            };
        }
        SheetRopeExit::Undefined
    }

    /// `HasSlopedRoof() && !HasEave()`.
    fn sloped_roof_without_eave(&self, sq: Option<&IsoGridSquare>) -> bool {
        let Some(sq) = sq else { return false };
        let ty = |n: &str| self.sprites.tables.object_type_from_string(n);
        let sloped = ["WestRoofB", "WestRoofM", "WestRoofT"]
            .into_iter()
            .any(|n| sq.has_type(ty(n)));
        sloped && !self.env().sq_has(sq, "isEave")
    }

    /// `IsoPlayer.canClimbOverWall(dir)` without the sprint test.
    pub fn can_climb_over_wall_for(&self, t: &Thumper, dir: IsoDirections) -> bool {
        let at = (fastfloor(t.x), fastfloor(t.y), fastfloor(t.z));
        if !self.is_safe_to_climb_over(at, dir) {
            return false;
        }
        let Some(cur_owner) = t.current_square.and_then(|p| self.at(p)) else {
            return false;
        };
        let cur = cur_owner.borrow();
        if cur.have_roof || self.square_building_idx(&cur).is_some() {
            return false;
        }
        let above_owner = self.cell.get_grid_square(cur.x, cur.y, cur.z + 1);
        let above = above_owner.as_ref().map(|s| s.borrow());
        if self.sloped_roof_without_eave(above.as_deref()) {
            return false;
        }
        // The original dereferences the square beyond.
        let Some(sq_owner) = cur.get_adjacent_square(dir, self.cell) else {
            return false;
        };
        let sq = sq_owner.borrow();
        if sq.have_roof
            || sq.is_solid(self.sprites)
            || sq.is_solid_trans(self.sprites)
            || self.square_building_idx(&sq).is_some()
        {
            return false;
        }
        let above2_owner = self.cell.get_grid_square(sq.x, sq.y, sq.z + 1);
        let above2 = above2_owner.as_ref().map(|s| s.borrow());
        if self.sloped_roof_without_eave(above2.as_deref()) {
            return false;
        }
        let env = self.env();
        let wall = self.sprites.tables.ty.wall;
        let (s, up, collide, hoppable) = match dir {
            IsoDirections::N => (&*cur, above.as_deref(), "collideN", "HoppableN"),
            IsoDirections::S => (&*sq, above2.as_deref(), "collideN", "HoppableN"),
            IsoDirections::W => (&*cur, above.as_deref(), "collideW", "HoppableW"),
            IsoDirections::E => (&*sq, above2.as_deref(), "collideW", "HoppableW"),
            _ => return false,
        };
        if env.sq_has(s, "CantClimb")
            || !s.has_type(wall)
            || !env.sq_has(s, collide)
            || env.sq_has(s, hoppable)
        {
            return false;
        }
        if up.is_some_and(|u| env.sq_has(u, collide)) {
            return false;
        }
        self.can_climb_through_helper(
            t,
            &cur,
            Some(&sq),
            matches!(dir, IsoDirections::N | IsoDirections::S),
        )
    }

    /// `ClimbOverWallState.getClimbableWallN` / `getClimbableWallW`.
    fn climbable_wall<'s>(
        &'s self,
        sq: &'s IsoGridSquare,
        north: bool,
    ) -> Option<std::cell::Ref<'s, IsoObject>> {
        let env = self.env();
        let wall = self.sprites.tables.ty.wall;
        let (collide, hoppable) = if north {
            ("collideN", "HoppableN")
        } else {
            ("collideW", "HoppableW")
        };
        sq.objects.iter().map(|o| o.borrow()).find(|o| {
            let Some(sprite) = env.metadata(o) else {
                return false;
            };
            sprite.tile_type == wall
                && !env.obj_has_flag(&o, "CantClimb")
                && env.obj_has_flag(&o, collide)
                && !env.obj_has_flag(&o, hoppable)
        })
    }

    /// `getFenceType(getFence(owner))` of a wall climb.
    pub fn climb_wall_fence_type_at(
        &self,
        start: (i32, i32, i32),
        end: (i32, i32),
        dir: IsoDirections,
    ) -> Option<i32> {
        let s_owner = self.cell.get_grid_square(start.0, start.1, start.2)?;
        let s = s_owner.borrow();
        let e_owner = self.cell.get_grid_square(end.0, end.1, start.2)?;
        let e = e_owner.borrow();
        let fence = match dir {
            IsoDirections::N => self.climbable_wall(&s, true),
            IsoDirections::E => self.climbable_wall(&e, false),
            IsoDirections::W => self.climbable_wall(&s, false),
            IsoDirections::S => self.climbable_wall(&e, true),
            _ => None,
        }?;
        Some(
            match self.env().obj_prop(&fence, "FenceTypeHigh").as_deref() {
                Some("Metal") => 1,
                Some("MetalGate") => 2,
                _ => 0,
            },
        )
    }
}
