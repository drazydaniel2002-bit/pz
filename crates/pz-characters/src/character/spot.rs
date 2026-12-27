//! Where everybody is, side by side: what the passes over a whole horde
//! read. A character is some kilobytes in a place of its own, and going
//! through thousands of them is mostly waiting for the memory of each; here
//! that is done once, on every free core, for all who ask at that moment.

use super::zombie::ZombieTurn;
use super::{CharacterKind, GameCharacter};
use std::mem::offset_of;

/// Those of [`Spot::square`] for one that is on none.
const NOWHERE: (i32, i32, i32) = (i32::MIN, i32::MIN, i32::MIN);

/// What a character of the list is and where, when somebody looked.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Spot {
    pub id: i32,
    pub x: f32,
    pub y: f32,
    pub z: f32,
    square: (i32, i32, i32),
    pub turn: ZombieTurn,
    pub player: bool,
    /// It burns, or falls as a ragdoll.
    pub helpless: bool,
}

impl Spot {
    /// `getCurrentSquare()`.
    pub fn square(&self) -> Option<(i32, i32, i32)> {
        (self.square != NOWHERE).then_some(self.square)
    }

    /// Everybody in `list`, in order, into `out`.
    pub fn all<I: 'static>(list: &[Box<GameCharacter<I>>], out: &mut Vec<Spot>) {
        // SAFETY: only plain numbers and flags of each are read.
        unsafe { pz_jobs::gather(list, GameCharacter::<I>::SPOT, out, |_, one| Spot::read(one)) };
    }

    pub fn of<I: 'static>(one: &GameCharacter<I>) -> Spot {
        // SAFETY: borrowed.
        unsafe { Spot::read(one) }
    }

    /// # Safety
    ///
    /// `c` is a character nobody is changing.
    unsafe fn read<I: 'static>(c: *const GameCharacter<I>) -> Spot {
        // SAFETY: as asked; each is a plain value.
        unsafe {
            Spot {
                id: (*c).id,
                x: (*c).vars.x,
                y: (*c).vars.y,
                z: (*c).vars.z,
                square: (*c).path.current_square.unwrap_or(NOWHERE),
                turn: (*c).turn,
                player: matches!((*c).kind, CharacterKind::Player),
                helpless: (*c).vars.on_fire || (*c).vars.ragdoll_fall,
            }
        }
    }
}

/// One of `StateWorld::characters_in_sight`: all that `updateLOS` needs to
/// know of one that is far away.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct InSight {
    pub id: i32,
    pub x: f32,
    pub y: f32,
    pub z: f32,
    square: (i32, i32, i32),
    /// `square.isCanSee(playerIndex)` and `isCouldSee`.
    pub can: bool,
    pub could: bool,
    pub zombie: bool,
    pub player: bool,
    /// `isVisibleToPlayer[playerIndex]`.
    pub visible: bool,
    pub on_floor: bool,
    /// Whom it goes after, and whether it is on its way there.
    pub target: Option<i32>,
    pub moving: bool,
}

impl InSight {
    /// `getCurrentSquare()`.
    pub fn square(&self) -> Option<(i32, i32, i32)> {
        (self.square != NOWHERE).then_some(self.square)
    }

    /// Whether there is anything to do about it.
    pub fn matters(&self) -> bool {
        self.player || self.can || self.could
    }

    /// Everybody in `list` that [`Self::matters`], in order. `sees` says of
    /// a square what [`Self::can`] and [`Self::could`] do.
    pub fn all<I: 'static>(
        list: &[Box<GameCharacter<I>>],
        player_index: i32,
        sees: impl Fn((i32, i32, i32)) -> (bool, bool) + Sync,
        out: &mut Vec<Option<InSight>>,
    ) {
        // SAFETY: only plain values of each are read. Of the unseen, only
        // where they are.
        unsafe { pz_jobs::gather(list, GameCharacter::<I>::SEEN, out, |_, one| InSight::look(one, player_index, &sees)) };
        out.retain(Option::is_some);
    }

    /// [`Self::all`] of the ones at `which`.
    pub fn some<I: 'static>(
        list: &[Box<GameCharacter<I>>],
        which: &[u32],
        player_index: i32,
        sees: impl Fn((i32, i32, i32)) -> (bool, bool) + Sync,
        out: &mut Vec<Option<InSight>>,
    ) {
        // SAFETY: as in `all`.
        unsafe { pz_jobs::gather_some(list, which, GameCharacter::<I>::SEEN, out, |_, one| InSight::look(one, player_index, &sees)) };
        out.retain(Option::is_some);
    }

    /// # Safety
    ///
    /// As [`Self::read`].
    unsafe fn look<I: 'static>(one: *const GameCharacter<I>, player_index: i32, sees: impl Fn((i32, i32, i32)) -> (bool, bool)) -> Option<InSight> {
        // SAFETY: as asked.
        unsafe {
            let (can, could) = (*one).path.current_square.map_or((false, false), sees);
            let player = matches!((*one).kind, CharacterKind::Player);
            (can || could || player).then(|| InSight { can, could, ..InSight::read(one, player_index) })
        }
    }

    /// `can` and `could` are for who asks to fill in.
    pub fn of<I: 'static>(one: &GameCharacter<I>, player_index: i32) -> InSight {
        // SAFETY: borrowed.
        unsafe { InSight::read(one, player_index) }
    }

    /// # Safety
    ///
    /// `c` is a character nobody is changing.
    unsafe fn read<I: 'static>(c: *const GameCharacter<I>, player_index: i32) -> InSight {
        // SAFETY: as asked; each is a plain value.
        unsafe {
            let target = (*c).vars.target;
            InSight {
                id: (*c).id,
                x: (*c).vars.x,
                y: (*c).vars.y,
                z: (*c).vars.z,
                square: (*c).path.current_square.unwrap_or(NOWHERE),
                can: false,
                could: false,
                zombie: matches!((*c).kind, CharacterKind::Zombie),
                player: matches!((*c).kind, CharacterKind::Player),
                visible: (&(*c).is_visible_to_player).get(player_index as usize).copied().unwrap_or(false),
                on_floor: (*c).vars.on_floor,
                target,
                moving: target.is_some() && {
                    use super::states::ids;
                    let machine = &(*c).state.machine;
                    [ids::WALK_TOWARD, ids::LUNGE, ids::PATH_FIND].iter().any(|s| machine.is_in(*s))
                },
            }
        }
    }
}

impl<I: 'static> GameCharacter<I> {
    /// Where what a [`Spot`] says is.
    const SPOT: &'static [usize] = &[
        offset_of!(Self, id),
        offset_of!(Self, kind),
        offset_of!(Self, turn),
        offset_of!(Self, vars.x),
        offset_of!(Self, vars.on_fire),
        offset_of!(Self, vars.ragdoll_fall),
        offset_of!(Self, path.current_square),
    ];
    /// What says whether somebody is seen.
    const SEEN: &'static [usize] = &[offset_of!(Self, kind), offset_of!(Self, path.current_square)];
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Leaving out those that nobody could see changes nothing.
    #[test]
    fn some_in_sight_are_all_in_sight() {
        let sm = pz_scripts::ScriptManager::default();
        let list: Vec<Box<GameCharacter<()>>> = (0..700)
            .map(|n| {
                let kind = if n % 97 == 0 { CharacterKind::Player } else { CharacterKind::Zombie };
                let mut c = Box::new(GameCharacter::new(&sm, kind));
                (c.id, c.vars.x, c.vars.y) = (n, n as f32, 1.0);
                c.path.current_square = (n % 11 != 0).then_some((n, 1, 0));
                c
            })
            .collect();
        let sees = |(x, _, _): (i32, i32, i32)| (x % 5 == 0, x % 3 == 0);
        let (mut all, mut some) = (Vec::new(), Vec::new());
        InSight::all(&list, 0, sees, &mut all);
        let which: Vec<u32> = (0..700).filter(|n| n % 97 == 0 || n % 5 == 0 || n % 3 == 0).collect();
        InSight::some(&list, &which, 0, sees, &mut some);
        assert_eq!(all, some);
        assert!(all.len() > 200 && all.iter().flatten().all(InSight::matters));
    }

    #[test]
    fn a_spot_says_what_the_character_does() {
        let sm = pz_scripts::ScriptManager::default();
        let mut list: Vec<Box<GameCharacter<()>>> = (0..40)
            .map(|n| {
                let kind = if n % 7 == 0 { CharacterKind::Player } else { CharacterKind::Zombie };
                let mut c = Box::new(GameCharacter::new(&sm, kind));
                (c.id, c.vars.x, c.vars.y, c.vars.z) = (n * 3, n as f32 + 0.25, -n as f32, (n % 3) as f32);
                c.path.current_square = (n % 5 != 0).then_some((n, -n, n % 3));
                c.vars.on_fire = n == 11;
                c.vars.ragdoll_fall = n == 12;
                c.turn.share = n as f32 * 0.5;
                c
            })
            .collect();
        let mut spots = Vec::new();
        for _ in 0..2 {
            Spot::all(&list, &mut spots);
            assert_eq!(spots.len(), list.len());
            for (s, c) in spots.iter().zip(&list) {
                assert_eq!((s.id, s.x, s.y, s.z), (c.id, c.vars.x, c.vars.y, c.vars.z));
                assert_eq!((s.square(), s.turn), (c.current_square_xyz(), c.turn));
                assert_eq!((s.player, s.helpless), (c.is_player(), c.vars.on_fire || c.vars.ragdoll_fall));
                assert_eq!(*s, Spot::of(c));
            }
            list.reverse();
        }
    }
}
