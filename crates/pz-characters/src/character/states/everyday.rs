//! What the character does between fights: stumbling against something,
//! falling, fidgeting, waving, sitting, lying down, exercising, fishing.
//!
//! These follow what the action groups and the animation sets of the game
//! wait for (the variables of their conditions and the events of their
//! animations); the original classes were not at hand.

use pz_anim::{AnimEventRecord, AnimationVariableSource};

use super::ids;
use super::stagger_back::parse_boolean;
use crate::character::state::{State, StateCx, StateId, StateRef, SyncFlags};
use crate::character::{GameCharacter, SimEvent};

macro_rules! state {
    ($ty:ident, $get:ident, $id:expr) => {
        pub struct $ty;
        impl $ty {
            pub const ID: StateId = $id;
        }
        pub fn $get<I: 'static>() -> StateRef<I> {
            static S: $ty = $ty;
            &S
        }
    };
}

state!(BumpedState, bumped, ids::BUMPED);
state!(PlayerFallingState, falling, ids::PLAYER_FALLING);
state!(PlayerExtState, fidget, ids::PLAYER_EXT);
state!(PlayerEmoteState, emote, ids::PLAYER_EMOTE);
state!(PlayerSitOnGroundState, sit_on_ground, ids::PLAYER_SIT_ON_GROUND);
state!(PlayerSitOnFurnitureState, sit_on_furniture, ids::PLAYER_SIT_ON_FURNITURE);
state!(PlayerOnBedState, on_bed, ids::PLAYER_ON_BED);
state!(FitnessState, fitness, ids::FITNESS);
state!(FishingState, fishing, ids::FISHING);

pub fn all<I: 'static>() -> Vec<StateRef<I>> {
    vec![bumped(), falling(), fidget(), emote(), sit_on_ground(), sit_on_furniture(), on_bed(), fitness(), fishing()]
}

fn is(e: &AnimEventRecord, name: &str) -> bool {
    e.event.event_name.eq_ignore_ascii_case(name)
}

fn yes(e: &AnimEventRecord) -> bool {
    parse_boolean(e.event.parameter_value.as_deref())
}

fn text(e: &AnimEventRecord) -> String {
    e.event.parameter_value.clone().unwrap_or_default()
}

fn clear<I: 'static>(owner: &mut GameCharacter<I>, names: &[&str]) {
    for n in names {
        owner.clear_variable(n);
    }
}

/// The player pushes a direction, whatever holds the character still.
fn wants_to_move<I: 'static>(owner: &mut GameCharacter<I>, cx: &StateCx<'_, I>) -> bool {
    let Some(input) = cx.world.player_input() else { return false };
    owner.is_player() && owner.pressed_movement(input, true)
}

fn wants_to_stop<I: 'static>(owner: &mut GameCharacter<I>, cx: &StateCx<'_, I>) -> bool {
    wants_to_move(owner, cx) || cx.world.player_input().is_some_and(|i| owner.is_player() && owner.pressed_cancel_action(i))
}

/// The voice of a state's animation, once each time it is entered.
fn voice<I: 'static>(owner: &mut GameCharacter<I>, cx: &mut StateCx<'_, I>, e: &AnimEventRecord) {
    if is(e, "PlayerVoiceSound") && owner.is_player() && !owner.get_variable_boolean("PlayerVoiceSound") {
        owner.set_variable_bool("PlayerVoiceSound", true);
        cx.ctx.event(SimEvent::PlayerVoiceSoundNamed(text(e)));
    }
}

impl<I: 'static> State<I> for BumpedState {
    fn id(&self) -> StateId {
        Self::ID
    }
    fn sync_flags(&self) -> SyncFlags {
        SyncFlags::new(true, false, true, false)
    }
    fn enter(&self, owner: &mut GameCharacter<I>, _cx: &mut StateCx<'_, I>) {
        owner.set_variable_bool("BumpDone", false);
        clear(owner, &["BumpFallAnimFinished", "BumpAnimFinished", "PlayerVoiceSound"]);
        if owner.is_player() {
            owner.vars.block_movement = true;
            owner.vars.initiate_attack = false;
            owner.vars.attack_started = false;
            owner.vars.attack_type = String::new();
        }
    }
    /// A light knock lets go as soon as the character has its balance.
    fn execute(&self, owner: &mut GameCharacter<I>, _cx: &mut StateCx<'_, I>) {
        if owner.is_player() {
            owner.vars.block_movement = owner.vars.bump_fall || owner.vars.bump_staggered;
        }
    }
    fn anim_event(&self, owner: &mut GameCharacter<I>, cx: &mut StateCx<'_, I>, e: &AnimEventRecord) {
        if is(e, "FallOnFront") {
            owner.environment.fall_on_front = yes(e);
        } else if is(e, "FallOnBack") {
            owner.environment.fall_on_front = !yes(e);
        }
        voice(owner, cx, e);
    }
    fn exit(&self, owner: &mut GameCharacter<I>, _cx: &mut StateCx<'_, I>) {
        owner.set_bump_type("");
        owner.vars.bump_fall = false;
        owner.vars.bump_staggered = false;
        owner.vars.bump_fall_type = String::new();
        if owner.is_player() {
            owner.vars.block_movement = false;
        }
        clear(owner, &["BumpFallAnimFinished", "BumpAnimFinished", "TripObstacleType", "PlayerVoiceSound"]);
    }
}

const LANDING: &[&str] = &["bLandAnimFinished", "PlayerVoiceSound"];

impl<I: 'static> State<I> for PlayerFallingState {
    fn id(&self) -> StateId {
        Self::ID
    }
    fn sync_flags(&self) -> SyncFlags {
        SyncFlags::new(true, false, true, false)
    }
    fn enter(&self, owner: &mut GameCharacter<I>, _cx: &mut StateCx<'_, I>) {
        owner.clear_fall_damage();
        clear(owner, LANDING);
        owner.vars.ignore_movement = true;
    }
    fn anim_event(&self, owner: &mut GameCharacter<I>, cx: &mut StateCx<'_, I>, e: &AnimEventRecord) {
        voice(owner, cx, e);
    }
    fn exit(&self, owner: &mut GameCharacter<I>, _cx: &mut StateCx<'_, I>) {
        owner.clear_fall_damage();
        clear(owner, LANDING);
        owner.vars.ignore_movement = false;
    }
}

impl<I: 'static> State<I> for PlayerExtState {
    fn id(&self) -> StateId {
        Self::ID
    }
    fn enter(&self, owner: &mut GameCharacter<I>, _cx: &mut StateCx<'_, I>) {
        owner.set_variable_bool("ExtPlaying", true);
    }
    fn anim_event(&self, owner: &mut GameCharacter<I>, cx: &mut StateCx<'_, I>, e: &AnimEventRecord) {
        if is(e, "ExtFinishing") {
            owner.set_variable_bool("ExtPlaying", false);
        }
        voice(owner, cx, e);
    }
    fn exit(&self, owner: &mut GameCharacter<I>, _cx: &mut StateCx<'_, I>) {
        clear(owner, &["ExtPlaying", "PlayerVoiceSound"]);
    }
}

impl<I: 'static> State<I> for PlayerEmoteState {
    fn id(&self) -> StateId {
        Self::ID
    }
    fn enter(&self, owner: &mut GameCharacter<I>, _cx: &mut StateCx<'_, I>) {
        owner.set_variable_bool("EmotePlaying", true);
    }
    fn execute(&self, owner: &mut GameCharacter<I>, cx: &mut StateCx<'_, I>) {
        if owner.is_aiming() || owner.path.vehicle.is_some() || wants_to_stop(owner, cx) {
            owner.set_variable_bool("EmotePlaying", false);
        }
    }
    fn anim_event(&self, owner: &mut GameCharacter<I>, _cx: &mut StateCx<'_, I>, e: &AnimEventRecord) {
        if is(e, "EmoteFinishing") {
            owner.set_variable_bool("EmotePlaying", false);
        }
    }
    fn exit(&self, owner: &mut GameCharacter<I>, _cx: &mut StateCx<'_, I>) {
        clear(owner, &["EmotePlaying"]);
    }
}

/// Up from the seat as soon as the player wants to go somewhere. An order
/// to walk (`isMoving`) also ends it: the action groups see to that.
fn get_up_to_move<I: 'static>(owner: &mut GameCharacter<I>, cx: &mut StateCx<'_, I>) {
    if !owner.get_variable_boolean("forceGetUp") && wants_to_move(owner, cx) {
        cx.ctx.event(SimEvent::StopAllActionQueue);
        owner.set_variable_bool("forceGetUp", true);
    }
}

fn settle_down<I: 'static>(owner: &mut GameCharacter<I>, vars: &[&str]) {
    clear(owner, vars);
    clear(owner, &["forceGetUp"]);
    owner.vars.ignore_movement = true;
    owner.running = false;
    owner.environment.sprinting = false;
}

impl<I: 'static> State<I> for PlayerSitOnGroundState {
    fn id(&self) -> StateId {
        Self::ID
    }
    fn sync_flags(&self) -> SyncFlags {
        SyncFlags::new(true, false, true, false)
    }
    fn enter(&self, owner: &mut GameCharacter<I>, _cx: &mut StateCx<'_, I>) {
        owner.sit_on_ground = true;
        settle_down(owner, &["SitGroundStarted", "SitGroundAnim"]);
    }
    fn execute(&self, owner: &mut GameCharacter<I>, cx: &mut StateCx<'_, I>) {
        get_up_to_move(owner, cx);
    }
    fn anim_event(&self, owner: &mut GameCharacter<I>, _cx: &mut StateCx<'_, I>, e: &AnimEventRecord) {
        if is(e, "SitGroundStarted") {
            owner.set_variable_bool("SitGroundStarted", true);
            owner.set_variable_string("SitGroundAnim", "Idle");
        }
    }
    fn exit(&self, owner: &mut GameCharacter<I>, _cx: &mut StateCx<'_, I>) {
        owner.vars.ignore_movement = false;
        clear(owner, &["SitGroundStarted", "SitGroundAnim"]);
    }
}

impl<I: 'static> State<I> for PlayerSitOnFurnitureState {
    fn id(&self) -> StateId {
        Self::ID
    }
    fn sync_flags(&self) -> SyncFlags {
        SyncFlags::new(true, false, true, false)
    }
    fn enter(&self, owner: &mut GameCharacter<I>, _cx: &mut StateCx<'_, I>) {
        owner.sitting_on_furniture = true;
        settle_down(owner, &["SitOnFurnitureStarted", "SitOnFurnitureAnim"]);
    }
    fn execute(&self, owner: &mut GameCharacter<I>, cx: &mut StateCx<'_, I>) {
        get_up_to_move(owner, cx);
    }
    fn anim_event(&self, owner: &mut GameCharacter<I>, cx: &mut StateCx<'_, I>, e: &AnimEventRecord) {
        if is(e, "SitOnFurnitureStarted") {
            owner.set_variable_bool("SitOnFurnitureStarted", true);
            owner.set_variable_string("SitOnFurnitureAnim", "Idle");
        } else if is(e, "PlaySitDownSound") {
            cx.ctx.event(SimEvent::PlaySound("SitDownFabric".into()));
        }
    }
    fn exit(&self, owner: &mut GameCharacter<I>, _cx: &mut StateCx<'_, I>) {
        owner.vars.ignore_movement = false;
        clear(owner, &["SitOnFurnitureStarted", "SitOnFurnitureAnim", "SitOnFurnitureDirection"]);
    }
}

impl<I: 'static> State<I> for PlayerOnBedState {
    fn id(&self) -> StateId {
        Self::ID
    }
    fn sync_flags(&self) -> SyncFlags {
        SyncFlags::new(true, false, true, false)
    }
    fn enter(&self, owner: &mut GameCharacter<I>, _cx: &mut StateCx<'_, I>) {
        owner.vars.on_bed = true;
        owner.vars.hide_weapon_model = true;
        settle_down(owner, &["OnBedStarted", "OnBedAnim"]);
    }
    fn execute(&self, owner: &mut GameCharacter<I>, cx: &mut StateCx<'_, I>) {
        if !owner.asleep {
            get_up_to_move(owner, cx);
        }
    }
    fn anim_event(&self, owner: &mut GameCharacter<I>, _cx: &mut StateCx<'_, I>, e: &AnimEventRecord) {
        if is(e, "OnBedStarted") {
            owner.set_variable_bool("OnBedStarted", true);
            owner.set_variable_string("OnBedAnim", "Idle");
        }
    }
    fn exit(&self, owner: &mut GameCharacter<I>, _cx: &mut StateCx<'_, I>) {
        owner.vars.ignore_movement = false;
        clear(owner, &["OnBedStarted", "OnBedAnim"]);
    }
}

impl<I: 'static> State<I> for FitnessState {
    fn id(&self) -> StateId {
        Self::ID
    }
    fn enter(&self, owner: &mut GameCharacter<I>, _cx: &mut StateCx<'_, I>) {
        owner.vars.ignore_movement = true;
        clear(owner, &["FitnessFinished", "ExerciseStarted", "ExerciseEnded", "PlayerVoiceSound"]);
    }
    /// The last push-up is finished before getting up.
    fn execute(&self, owner: &mut GameCharacter<I>, cx: &mut StateCx<'_, I>) {
        if wants_to_stop(owner, cx) {
            owner.set_variable_bool("ExerciseEnded", true);
        }
    }
    fn anim_event(&self, owner: &mut GameCharacter<I>, cx: &mut StateCx<'_, I>, e: &AnimEventRecord) {
        voice(owner, cx, e);
    }
    fn exit(&self, owner: &mut GameCharacter<I>, _cx: &mut StateCx<'_, I>) {
        owner.vars.ignore_movement = false;
        clear(
            owner,
            &["FitnessFinished", "ExerciseStarted", "ExerciseEnded", "ExerciseType", "FitnessStruggle", "PlayerVoiceSound"],
        );
    }
}

impl<I: 'static> State<I> for FishingState {
    fn id(&self) -> StateId {
        Self::ID
    }
    fn enter(&self, owner: &mut GameCharacter<I>, _cx: &mut StateCx<'_, I>) {
        owner.vars.ignore_movement = true;
        clear(owner, &["FishingFinished"]);
    }
    fn exit(&self, owner: &mut GameCharacter<I>, _cx: &mut StateCx<'_, I>) {
        owner.vars.ignore_movement = false;
        clear(owner, &["FishingFinished", "FishingStage"]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::character::states::player_ai::{IN_VEHICLE, ON_FOOT};

    /// The classes of the player's states still without a behaviour, so
    /// that a new one does not go unnoticed.
    #[test]
    fn the_players_states_all_do_something_but_these() {
        let mut have: Vec<&str> = crate::character::states::all::<()>().iter().map(|s| s.id().0).collect();
        have.sort();
        let mut without: Vec<&str> =
            ON_FOOT.iter().chain(IN_VEHICLE).map(|(_, class)| *class).filter(|c| have.binary_search(c).is_err()).collect();
        without.sort();
        without.dedup();
        assert_eq!(
            without,
            [
                "zombie.ai.states.PlayerDraggingCorpse",
                "zombie.ai.states.player.PlayerMilkAnimalState",
                "zombie.ai.states.player.PlayerPetAnimalState",
                "zombie.ai.states.player.PlayerShearAnimalState",
            ]
        );
    }
}
