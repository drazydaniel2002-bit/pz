//! What a player does to a window, a window frame or a door besides opening
//! it: the sheet that covers it, the planks and the metal that close it and
//! the sheet rope that hangs from it. `IsoWindow`, `IsoWindowFrame`, the
//! window and door `IsoThumpable`s and `IsoDoor` share these rules.
//!
//! The items they take or give belong to the caller (the Lua actions); here
//! only the map changes.

use pz_pathfind::mover::ObjectRef;
use pz_world::objects::{IsoBarricade, IsoCurtain, IsoObject, ObjectKind, ObjectName};
use pz_world::square::EdgeFacing;
use pz_world::{IsoDirections, IsoGridSquare, ObjectSlot, SquareRef};

use crate::door::door_state;
use crate::StatesWorldAdapter;

pub const PLANK_HEALTH: i32 = 1000;
pub const METAL_BAR_HEALTH: i32 = 3000;
pub const METAL_HEALTH: i32 = 5000;

type Pos = (i32, i32, i32);

/// What is nailed to an opening.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BarricadePiece {
    Plank,
    MetalSheet,
    MetalBar,
}

fn pos(sq: &IsoGridSquare) -> Pos {
    (sq.x, sq.y, sq.z)
}

impl StatesWorldAdapter<'_> {
    /// `getNorth()` of anything that stands on a square's edge.
    pub fn opening_north(&self, r: ObjectRef) -> Option<bool> {
        let o = self.object_ref(r)?;
        let o = o.borrow();
        match &o.kind {
            ObjectKind::Door(d) => Some(d.north),
            ObjectKind::Window(w) => Some(w.north),
            ObjectKind::WindowFrame { north } => Some(*north),
            ObjectKind::Thumpable(t) => Some(t.north),
            ObjectKind::Curtain(c) => Some(c.north),
            _ => None,
        }
    }

    /// `getOppositeSquare()`: the square across the edge.
    pub fn opposite_square(&self, r: ObjectRef) -> Option<Pos> {
        let north = self.opening_north(r)?;
        let to = if north { (r.x, r.y - 1, r.z) } else { (r.x - 1, r.y, r.z) };
        self.at(to).map(|_| to)
    }

    /// `getIndoorSquare()`: the side of a window that is in a room, the
    /// window's own when both or neither are.
    pub fn indoor_square(&self, r: ObjectRef) -> Pos {
        let own = (r.x, r.y, r.z);
        let indoors = |p: Pos| self.at(p).is_some_and(|s| s.borrow().room_id != -1);
        match self.opposite_square(r) {
            Some(other) if !indoors(own) && indoors(other) => other,
            _ => own,
        }
    }

    /// `getAddSheetSquare(chr)`: the side the character stands on.
    pub fn sheet_side(&self, r: ObjectRef, chr: Pos) -> Option<Pos> {
        let north = self.opening_north(r)?;
        let beyond = if north { chr.1 < r.y } else { chr.0 < r.x };
        if beyond { self.opposite_square(r) } else { Some((r.x, r.y, r.z)) }
    }

    // ---- curtains ----

    /// `square.getCurtain(type)`: the curtain that hangs on one edge.
    fn curtain_on(&self, p: Pos, edge: IsoDirections) -> Option<ObjectRef> {
        let sq = self.at(p)?;
        let sq = sq.borrow();
        let ty = &self.sprites.tables.ty;
        let want = match edge {
            IsoDirections::N => ty.curtainN,
            IsoDirections::S => ty.curtainS,
            IsoDirections::W => ty.curtainW,
            _ => ty.curtainE,
        };
        let found = sq.get_special_objects().find_map(|o| {
            let o = o.borrow();
            let here = matches!(o.kind, ObjectKind::Curtain(_)) && self.env().metadata(&o).is_some_and(|s| s.tile_type == want);
            here.then_some(ObjectRef { x: sq.x, y: sq.y, z: sq.z, id: o.id })
        });
        found
    }

    /// `HasCurtains()` of a window, a window frame or a thumpable window:
    /// the curtain on the far side, else the one on the near side. For a
    /// door the answer is the door itself when a sheet hangs on it.
    pub fn curtains_of(&self, r: ObjectRef) -> Option<ObjectRef> {
        let north = self.opening_north(r)?;
        if let ObjectKind::Door(d) = &self.object_ref(r)?.borrow().kind {
            return d.has_curtain.then_some(r);
        }
        let (near, far) = if north { (IsoDirections::N, IsoDirections::S) } else { (IsoDirections::W, IsoDirections::E) };
        self.opposite_square(r)
            .and_then(|p| self.curtain_on(p, far))
            .or_else(|| self.curtain_on((r.x, r.y, r.z), near))
    }

    /// `IsoCurtain.getObjectAttachedTo()`: the window, frame or door the
    /// curtain covers.
    pub fn curtain_target(&self, r: ObjectRef) -> Option<ObjectRef> {
        let o = self.object_ref(r)?;
        let (north, ty) = {
            let o = o.borrow();
            let ObjectKind::Curtain(c) = &o.kind else { return None };
            (c.north, self.env().metadata(&o).map(|s| s.tile_type))
        };
        let t = &self.sprites.tables.ty;
        let at = if ty == Some(t.curtainS) {
            (r.x, r.y + 1, r.z)
        } else if ty == Some(t.curtainE) {
            (r.x + 1, r.y, r.z)
        } else {
            (r.x, r.y, r.z)
        };
        let sq = self.at(at)?;
        let sq = sq.borrow();
        let facing = EdgeFacing::of_north(north);
        let hooks = self.env().hooks();
        let found = sq
            .get_window_facing(facing)
            .or_else(|| sq.get_door_facing(facing, &hooks))
            .map(|o| o.borrow().id)
            .or_else(|| {
                sq.get_special_objects().find_map(|o| {
                    let o = o.borrow();
                    match &o.kind {
                        ObjectKind::WindowFrame { north: n } if *n == north => Some(o.id),
                        ObjectKind::Thumpable(t) if t.north == north && self.env().is_window(&o) => Some(o.id),
                        _ => None,
                    }
                })
            });
        found.map(|id| ObjectRef { x: at.0, y: at.1, z: at.2, id })
    }

    /// `canAddCurtain()`: a door one can see through and that has no sheet
    /// yet; a window or frame without curtains.
    pub fn can_add_sheet(&self, r: ObjectRef) -> bool {
        let Some(o) = self.object_ref(r) else { return false };
        let o = o.borrow();
        match &o.kind {
            ObjectKind::Door(d) => {
                !d.has_curtain
                    && d.closed_sprite.is_some_and(|s| self.sprites.has_prop(&self.sprites.sprites[s], "doorTrans"))
            }
            ObjectKind::Thumpable(t) if t.is_door => false,
            _ => self.curtains_of(r).is_none(),
        }
    }

    /// `addSheet(chr)`: a sheet hung on the character's side, drawn back.
    /// `false` when there is no place for it.
    pub fn add_sheet(&mut self, r: ObjectRef, chr: Pos) -> bool {
        if !self.can_add_sheet(r) {
            return false;
        }
        let Some(north) = self.opening_north(r) else { return false };
        let Some(side) = self.sheet_side(r, chr) else { return false };
        let near = side == (r.x, r.y, r.z);
        let is_door = matches!(self.object_ref(r).map(|o| matches!(o.borrow().kind, ObjectKind::Door(_))), Some(true));
        if is_door {
            self.with_object_mut(r, |o| {
                if let ObjectKind::Door(d) = &mut o.kind {
                    d.has_curtain = true;
                    d.curtain_inside = near;
                    d.curtain_open = true;
                }
            });
            self.square_refreshed((r.x, r.y, r.z));
            return true;
        }
        // The open sheets of the four edges.
        let index = match (north, near) {
            (false, true) => 20,
            (false, false) => 21,
            (true, true) => 22,
            (true, false) => 23,
        };
        let named = |n: i32| self.sprites.named_map.get(&format!("fixtures_windows_curtains_01_{n}")).copied();
        let (open, closed) = (named(index), named(index - 4));
        let Some(target) = self.at(side) else { return false };
        let curtain = IsoCurtain {
            north,
            open: true,
            health: 1000,
            max_health: 1000,
            pushed_strength: 2500,
            pushed_max_strength: 2500,
            open_sprite: open,
            closed_sprite: closed,
            ..Default::default()
        };
        let mut o = IsoObject::new(0, ObjectKind::Curtain(curtain), open);
        o.outline_on_mouseover = true;
        self.insert_special_object(&target, ObjectSlot::new(o));
        self.square_refreshed(side);
        true
    }

    /// `removeSheet(chr)`: the curtain of an opening, or `r` when it is one.
    /// `true` when a sheet came off.
    pub fn remove_sheet(&mut self, r: ObjectRef) -> bool {
        let Some(o) = self.object_ref(r) else { return false };
        let is_curtain = matches!(o.borrow().kind, ObjectKind::Curtain(_));
        let curtain = if is_curtain { Some(r) } else { self.curtains_of(r) };
        let Some(c) = curtain else { return false };
        if c == r && !is_curtain {
            self.with_object_mut(r, |o| {
                if let ObjectKind::Door(d) = &mut o.kind {
                    d.has_curtain = false;
                }
            });
            self.square_refreshed((r.x, r.y, r.z));
            return true;
        }
        self.remove_object(c, false).is_some()
    }

    /// `IsoCurtain.getSoundPrefix()`.
    pub fn curtain_sound_prefix(&self, r: ObjectRef) -> String {
        let Some(o) = self.object_ref(r) else { return "CurtainShort".into() };
        let o = o.borrow();
        let closed = match &o.kind {
            ObjectKind::Curtain(c) => c.closed_sprite,
            _ => None,
        };
        closed
            .and_then(|s| self.sprites.sprites[s].properties.get(&self.sprites.alias, "CurtainSound"))
            .map_or_else(|| "CurtainShort".into(), |s| format!("Curtain{s}"))
    }

    /// `isCurtainOpen()`: of a curtain, of the one that covers an opening
    /// or of the sheet of a door.
    pub fn curtain_is_open(&self, r: ObjectRef) -> Option<bool> {
        let c = {
            let o = self.object_ref(r)?;
            let is_curtain = matches!(o.borrow().kind, ObjectKind::Curtain(_));
            if is_curtain { r } else { self.curtains_of(r)? }
        };
        let o = self.object_ref(c)?;
        let open = match &o.borrow().kind {
            ObjectKind::Curtain(c) => Some(c.open),
            ObjectKind::Door(d) => d.has_curtain.then_some(d.curtain_open),
            _ => None,
        };
        open
    }

    /// `IsoCurtain.getOppositeSquare()`: the square past the edge the
    /// curtain hangs on.
    pub fn curtain_far_side(&self, r: ObjectRef) -> Option<Pos> {
        let o = self.object_ref(r)?;
        let ty = {
            let o = o.borrow();
            if !matches!(o.kind, ObjectKind::Curtain(_)) {
                return None;
            }
            self.env().metadata(&o).map(|s| s.tile_type)?
        };
        let t = &self.sprites.tables.ty;
        let to = if ty == t.curtainS {
            (r.x, r.y + 1, r.z)
        } else if ty == t.curtainE {
            (r.x + 1, r.y, r.z)
        } else if ty == t.curtainW {
            (r.x - 1, r.y, r.z)
        } else {
            (r.x, r.y - 1, r.z)
        };
        self.at(to).map(|_| to)
    }

    /// `IsoDoor.isFacingSheet(chr)`: the character stands on the side of
    /// the door its sheet hangs on, turned to it.
    pub fn is_facing_sheet(&self, r: ObjectRef, chr: Option<Pos>, dir: IsoDirections) -> bool {
        let Some(chr) = chr else { return false };
        let Some(o) = self.object_ref(r) else { return false };
        let (north, inside) = match &o.borrow().kind {
            ObjectKind::Door(d) if d.has_curtain => (d.north, d.curtain_inside),
            _ => return false,
        };
        let side = if inside { Some((r.x, r.y, r.z)) } else { self.opposite_square(r) };
        let toward = match (north, inside) {
            (true, true) => IsoDirections::N,
            (true, false) => IsoDirections::S,
            (false, true) => IsoDirections::W,
            (false, false) => IsoDirections::E,
        };
        side == Some(chr) && (dir as i32 - toward as i32 + 1) & 7 <= 2
    }

    /// `IsoCurtain.canInteractWith(chr)`: from the square it hangs on, or
    /// from the one it faces when nothing closes the way.
    pub fn can_reach_curtain(&self, r: ObjectRef, chr: Pos) -> bool {
        let here = (r.x, r.y, r.z);
        if chr == here {
            return true;
        }
        let (dx, dy) = ((chr.0 - r.x).abs(), (chr.1 - r.y).abs());
        if chr.2 != r.z || dx + dy != 1 {
            return false;
        }
        let (Some(a), Some(b)) = (self.at(here), self.at(chr)) else { return false };
        let blocked = self.env().is_blocked_to(&a.borrow(), Some(&b.borrow()));
        !blocked
    }

    /// `openCloseCurtain(chr)` / `ToggleDoor(chr)` of a curtain and
    /// `toggleCurtain()` of a door. With a character it is heard.
    pub fn toggle_curtain(&mut self, r: ObjectRef, chr: Option<i32>) -> bool {
        let Some(o) = self.object_ref(r) else { return false };
        let is_curtain = matches!(o.borrow().kind, ObjectKind::Curtain(_));
        let Some(c) = (if is_curtain { Some(r) } else { self.curtains_of(r) }) else { return false };
        let Some(o) = self.object_ref(c) else { return false };
        let (now_open, sprite) = {
            let mut o = o.borrow_mut();
            match &mut o.kind {
                ObjectKind::Curtain(c) => {
                    c.open = !c.open;
                    (c.open, Some(if c.open { c.open_sprite } else { c.closed_sprite }))
                }
                ObjectKind::Door(d) => {
                    d.curtain_open = !d.curtain_open;
                    (d.curtain_open, None)
                }
                _ => return false,
            }
        };
        if let Some(sprite) = sprite {
            self.replace_object_sprite_tile(&o, sprite);
        }
        if let Some(chr) = chr {
            let sound = format!("{}{}", self.curtain_sound_prefix(c), if now_open { "Open" } else { "Close" });
            self.engine.play_sound(chr, &sound, Some(c));
        }
        self.square_refreshed((c.x, c.y, c.z));
        self.engine.on_container_update();
        true
    }

    // ---- barricades ----

    /// `isBarricadeAllowed()`.
    pub fn barricade_allowed(&self, r: ObjectRef) -> bool {
        let Some((sq, o)) = self.find(r) else { return false };
        let o = o.borrow();
        let env = self.env();
        match &o.kind {
            ObjectKind::Door(_) => env.metadata(&o).is_some() && !env.obj_has_prop(&o, "DoubleDoor") && !env.obj_has_prop(&o, "GarageDoor"),
            ObjectKind::Window(_) => !env.sq_has(&sq.borrow(), "makeWindowInvincible"),
            ObjectKind::WindowFrame { .. } => true,
            ObjectKind::Thumpable(t) => {
                t.can_barricade && !env.obj_has_prop(&o, "DoubleDoor") && !env.obj_has_prop(&o, "GarageDoor")
            }
            _ => false,
        }
    }

    /// Which side of an opening a barricade is on: its own square's or the
    /// one across. Its square and its direction there.
    fn barricade_place(&self, r: ObjectRef, opposite: bool) -> Option<(Pos, IsoDirections)> {
        let north = self.opening_north(r)?;
        let at = if opposite { self.opposite_square(r)? } else { (r.x, r.y, r.z) };
        Some((at, match (north, opposite) {
            (true, false) => IsoDirections::N,
            (true, true) => IsoDirections::S,
            (false, false) => IsoDirections::W,
            (false, true) => IsoDirections::E,
        }))
    }

    /// `IsoBarricade.GetBarricadeOnSquare(square, dir)`.
    pub fn barricade_at(&self, p: Pos, dir: IsoDirections) -> Option<ObjectRef> {
        let sq = self.at(p)?;
        let found = self.barricade_on(Some(&sq.borrow()), dir);
        found
    }

    /// `getBarricadeOnSameSquare()` / `getBarricadeOnOppositeSquare()`.
    pub fn barricade_of(&self, r: ObjectRef, opposite: bool) -> Option<ObjectRef> {
        let (at, dir) = self.barricade_place(r, opposite)?;
        self.barricade_at(at, dir)
    }

    /// Whether the character stands on the far side of the opening
    /// (`chr.y < square.y`, `chr.x < square.x`).
    pub fn is_beyond(&self, r: ObjectRef, chr: (f32, f32)) -> bool {
        match self.opening_north(r) {
            Some(true) => chr.1 < r.y as f32,
            Some(false) => chr.0 < r.x as f32,
            None => false,
        }
    }

    /// `IsoBarricade.getBarricadedObject()`.
    pub fn barricaded_object(&self, r: ObjectRef) -> Option<ObjectRef> {
        let dir = match &self.object_ref(r)?.borrow().kind {
            ObjectKind::Barricade(b) => b.forward_dir(),
            _ => return None,
        };
        let (at, north) = match dir {
            IsoDirections::N => ((r.x, r.y, r.z), true),
            IsoDirections::S => ((r.x, r.y + 1, r.z), true),
            IsoDirections::W => ((r.x, r.y, r.z), false),
            _ => ((r.x + 1, r.y, r.z), false),
        };
        let sq = self.at(at)?;
        let sq = sq.borrow();
        let found = sq.get_special_objects().find_map(|o| {
            let o = o.borrow();
            let c = ObjectRef { x: at.0, y: at.1, z: at.2, id: o.id };
            let fits = match &o.kind {
                ObjectKind::Door(d) => d.north == north,
                ObjectKind::Window(w) => w.north == north,
                ObjectKind::WindowFrame { north: n } => *n == north,
                ObjectKind::Thumpable(t) => t.north == north && (t.is_door || self.env().is_window(&o)),
                _ => false,
            };
            fits.then_some(c)
        });
        found
    }

    /// `IsoBarricade.AddBarricadeToObject(to, addOpposite)`: the barricade
    /// of that side, a new and empty one when there was none.
    pub fn add_barricade(&mut self, r: ObjectRef, opposite: bool) -> Option<ObjectRef> {
        let (at, dir) = self.barricade_place(r, opposite)?;
        if let Some(b) = self.barricade_at(at, dir) {
            return Some(b);
        }
        let target: SquareRef = self.at(at)?;
        let kind = ObjectKind::Barricade(IsoBarricade {
            dir: IsoDirections::ALL.iter().position(|d| *d == dir)? as _,
            plank_health: [0; 4],
            metal_health: 0,
            metal_bar_health: 0,
        });
        self.insert_special_object(&target, ObjectSlot::new(IsoObject::new(0, kind, None)))
    }

    /// `addPlank`, `addMetal`, `addMetalBar`: `share` of a sound piece's
    /// strength. `false` when it does not fit.
    pub fn barricade_add(&mut self, r: ObjectRef, piece: BarricadePiece, share: f32) -> bool {
        let done = self.with_object_mut(r, |o| {
            let ObjectKind::Barricade(b) = &mut o.kind else { return false };
            let whole = |h: i32| ((h as f32 * share) as i32).max(1);
            match piece {
                BarricadePiece::Plank => {
                    if !b.can_add_plank() {
                        return false;
                    }
                    let Some(h) = b.plank_health.iter_mut().find(|h| **h <= 0) else { return false };
                    *h = whole(PLANK_HEALTH);
                }
                BarricadePiece::MetalSheet | BarricadePiece::MetalBar => {
                    if b.num_planks() > 0 || b.is_metal() || b.is_metal_bar() {
                        return false;
                    }
                    if piece == BarricadePiece::MetalSheet {
                        b.metal_health = whole(METAL_HEALTH);
                    } else {
                        b.metal_bar_health = whole(METAL_BAR_HEALTH);
                    }
                }
            }
            true
        });
        if done == Some(true) {
            self.barricade_choose_sprite(r);
            self.square_refreshed((r.x, r.y, r.z));
        }
        done == Some(true)
    }

    /// `removePlank`, `removeMetal`, `removeMetalBar`: how whole the piece
    /// was (0 to 1). The barricade goes with its last piece.
    pub fn barricade_remove(&mut self, r: ObjectRef, piece: BarricadePiece) -> Option<f32> {
        let (left, gone) = self.with_object_mut(r, |o| {
            let ObjectKind::Barricade(b) = &mut o.kind else { return None };
            let left = match piece {
                BarricadePiece::Plank => {
                    let h = b.plank_health.iter_mut().rev().find(|h| **h > 0)?;
                    std::mem::take(h) as f32 / PLANK_HEALTH as f32
                }
                BarricadePiece::MetalSheet if b.is_metal() => std::mem::take(&mut b.metal_health) as f32 / METAL_HEALTH as f32,
                BarricadePiece::MetalBar if b.is_metal_bar() => {
                    std::mem::take(&mut b.metal_bar_health) as f32 / METAL_BAR_HEALTH as f32
                }
                _ => return None,
            };
            Some((left.min(1.0), b.is_destroyed()))
        })??;
        if gone {
            self.remove_object(r, false);
        } else {
            self.barricade_choose_sprite(r);
            self.square_refreshed((r.x, r.y, r.z));
        }
        Some(left)
    }

    // ---- sheet ropes ----

    /// Where the rope of an opening hangs and the edge it is tied to: the
    /// side without a floor. `None` when neither or both sides drop.
    fn rope_side(&self, r: ObjectRef) -> Option<(Pos, IsoDirections)> {
        let north = self.opening_north(r)?;
        let own = (r.x, r.y, r.z);
        let across = self.opposite_square(r);
        let floor = |p: Pos| self.at(p).is_some_and(|s| s.borrow().treat_as_solid_floor(self.sprites));
        if floor(own) {
            let across = across?;
            (!floor(across)).then_some((across, if north { IsoDirections::S } else { IsoDirections::E }))
        } else {
            across.filter(|&p| floor(p))?;
            Some((own, if north { IsoDirections::N } else { IsoDirections::W }))
        }
    }

    /// The squares the rope goes through, from the window down to the
    /// first floor, when nothing is in its way.
    fn rope_path(&self, r: ObjectRef) -> Option<(Vec<Pos>, IsoDirections)> {
        let (top, dir) = self.rope_side(r)?;
        let env = self.env();
        let mut path = Vec::new();
        let mut z = top.2;
        loop {
            let sq = self.at((top.0, top.1, z))?;
            let sq = sq.borrow();
            if env.is_sheet_rope_here(&sq) || !env.can_climb_here(&sq) {
                return None;
            }
            path.push(pos(&sq));
            if sq.treat_as_solid_floor(self.sprites) {
                return (path.len() > 1).then_some((path, dir));
            }
            z -= 1;
        }
    }

    /// `canAddSheetRope()`.
    pub fn can_add_sheet_rope(&self, r: ObjectRef) -> bool {
        self.rope_path(r).is_some()
    }

    /// `countAddSheetRope()`: the sheets or ropes it takes.
    pub fn count_add_sheet_rope(&self, r: ObjectRef) -> i32 {
        self.rope_path(r).map_or(0, |(path, _)| path.len() as i32)
    }

    /// `haveSheetRope()`: a rope is tied to one of its sides.
    pub fn have_sheet_rope(&self, r: ObjectRef) -> bool {
        self.tied_rope(r).is_some()
    }

    /// The square and the edge a rope is tied to.
    fn tied_rope(&self, r: ObjectRef) -> Option<(Pos, IsoDirections)> {
        let north = self.opening_north(r)?;
        let has = |p: Pos, flag: &str| self.at(p).is_some_and(|s| self.env().sq_has(&s.borrow(), flag));
        let own = (r.x, r.y, r.z);
        let across = if north { (r.x, r.y - 1, r.z) } else { (r.x - 1, r.y, r.z) };
        let sides = if north {
            [(own, "climbSheetTopN", IsoDirections::N), (across, "climbSheetTopS", IsoDirections::S)]
        } else {
            [(own, "climbSheetTopW", IsoDirections::W), (across, "climbSheetTopE", IsoDirections::E)]
        };
        sides.into_iter().find(|(p, flag, _)| has(*p, flag)).map(|(p, _, d)| (p, d))
    }

    /// The rope tiles of an edge: the knot at the top, the length in
    /// between and the end. They are told apart by what the tile set says
    /// of them, in its order.
    fn rope_sprites(&self, dir: IsoDirections) -> Option<[usize; 3]> {
        let (top, body) = match dir {
            IsoDirections::N => ("climbSheetTopN", "climbSheetN"),
            IsoDirections::S => ("climbSheetTopS", "climbSheetS"),
            IsoDirections::W => ("climbSheetTopW", "climbSheetW"),
            _ => ("climbSheetTopE", "climbSheetE"),
        };
        let with = |flag: &str| {
            let flag = self.env().flag(flag);
            (0..15)
                .filter_map(|n| self.sprites.named_map.get(&format!("crafted_01_{n}")).copied())
                .filter(|&s| flag.is_some_and(|f| self.sprites.sprites[s].properties.has(f)))
                .collect::<Vec<_>>()
        };
        let (tops, bodies) = (with(top), with(body));
        Some([*tops.first()?, *bodies.first()?, *bodies.last()?])
    }

    /// `addSheetRope(player, itemType)`: a rope from the opening to the
    /// ground, one piece a level. Gives how many pieces it took.
    pub fn add_sheet_rope(&mut self, r: ObjectRef, item_type: &str) -> i32 {
        let Some((path, dir)) = self.rope_path(r) else { return 0 };
        let Some([top, body, end]) = self.rope_sprites(dir) else { return 0 };
        let last = path.len() - 1;
        for (i, &p) in path.iter().enumerate() {
            let sprite = if i == 0 { top } else if i == last { end } else { body };
            self.append_rope(p, sprite, item_type);
        }
        // The hook on the inside, when the rope hangs from the next square.
        let hook = match dir {
            IsoDirections::S => Some("crafted_01_4"),
            IsoDirections::E => Some("crafted_01_3"),
            _ => None,
        };
        if let Some(s) = hook.and_then(|h| self.sprites.named_map.get(h).copied()) {
            self.append_rope((r.x, r.y, r.z), s, item_type);
        }
        path.len() as i32
    }

    fn append_rope(&mut self, p: Pos, sprite: usize, item_type: &str) {
        let Some(target) = self.at(p) else { return };
        let mut retired = pz_entity::RetiredComponents::new();
        {
            let mut sq = target.borrow_mut();
            let id = sq.new_object_id();
            let mut o = IsoObject::new(id, ObjectKind::Object, Some(sprite));
            o.name = Some(ObjectName::Str(item_type.to_string()));
            o.sheet_rope = true;
            o.replace_square(Some(&target), &mut retired);
            sq.objects.push(ObjectSlot::new(o));
            sq.have_sheet_rope = true;
        }
        self.cell.retire_components(retired);
        self.square_refreshed(p);
    }

    /// `removeSheetRope(player)`: takes the rope in from the top down. The
    /// item type of each piece.
    pub fn remove_sheet_rope(&mut self, r: ObjectRef) -> Vec<String> {
        let Some((top, dir)) = self.tied_rope(r) else { return Vec::new() };
        let own = (r.x, r.y, r.z);
        if let Some(sq) = self.at(own) {
            sq.borrow_mut().have_sheet_rope = false;
        }
        let (flags, hook) = match dir {
            IsoDirections::N => (["climbSheetTopN", "climbSheetN"], None),
            IsoDirections::W => (["climbSheetTopW", "climbSheetW"], None),
            IsoDirections::S => (["climbSheetTopS", "climbSheetS"], Some("crafted_01_4")),
            _ => (["climbSheetTopE", "climbSheetE"], Some("crafted_01_3")),
        };
        let pick = |a: &Self, p: Pos, f: &dyn Fn(&IsoObject) -> bool| {
            let sq = a.at(p)?;
            let sq = sq.borrow();
            let found = sq.objects.iter().find_map(|o| {
                let o = o.borrow();
                f(&o).then(|| {
                    let name = match &o.name {
                        Some(ObjectName::Str(s)) => Some(s.clone()),
                        _ => None,
                    };
                    (ObjectRef { x: p.0, y: p.1, z: p.2, id: o.id }, name)
                })
            });
            found
        };
        if let Some(hook) = hook {
            let found = pick(self, own, &|o| self.env().sprite_name(o).as_deref() == Some(hook));
            if let Some((o, _)) = found {
                self.remove_object(o, false);
            }
        }
        let mut pieces = Vec::new();
        let mut p = top;
        while self.at(p).is_some() {
            let found = pick(self, p, &|o| flags.iter().any(|f| self.env().obj_has_flag(o, f)));
            let Some((o, name)) = found else { break };
            self.remove_object(o, false);
            if let Some(sq) = self.at(p) {
                sq.borrow_mut().have_sheet_rope = false;
            }
            pieces.push(name.unwrap_or_else(|| "Sheet".into()));
            p.2 -= 1;
        }
        pieces
    }

    // ---- locks ----

    /// `setLockedByKey(lock)`: every part of the door gets it.
    pub fn set_door_locked_by_key(&mut self, r: ObjectRef, lock: bool) {
        for part in self.door_parts(r) {
            if let Some(o) = self.object_ref(part) {
                crate::door::edit_door(&mut o.borrow_mut(), |_, locked, by_key| {
                    *locked = lock;
                    *by_key = lock;
                });
            }
        }
    }

    /// `isExteriorDoor(chr)`: one side is inside a building and the other
    /// is not.
    pub fn is_exterior_door(&self, r: ObjectRef) -> bool {
        let inside = |p: Option<Pos>| {
            p.and_then(|p| self.at(p)).is_some_and(|s| self.square_building_idx(&s.borrow()).is_some())
        };
        self.object_ref(r).is_some_and(|o| door_state(&o.borrow()).is_some())
            && inside(Some((r.x, r.y, r.z))) != inside(self.opposite_square(r))
    }
}
