//! `IsoGameCharacter.OnAnimEvent` and the listeners
//! `registerAnimEventCallbacks` adds to the character's broadcaster.

use pz_anim::{AnimEventKind, AnimEventRecord};

use super::StateCx;
use crate::character::{GameCharacter, SimEvent};

/// Two footsteps closer than this, in thirtieths of a second, are one: a
/// sprint's are ten apart.
const SAME_STEP: f32 = 3.0;

/// `Boolean.parseBoolean`.
fn parse_boolean(s: Option<&str>) -> bool {
    s.is_some_and(|s| s.eq_ignore_ascii_case("true"))
}

impl<I: 'static> GameCharacter<I> {
    /// `OnAnimEvent(layer, track, event)`: the character's own listeners,
    /// `actionContext.reportEvent(stateName, eventName)`, then
    /// `stateMachine.stateAnimEvent(layerDepth, ...)`.
    pub fn on_anim_event(&mut self, event: &AnimEventRecord, cx: &mut StateCx<'_, I>) {
        if cx.has_host_error() { return; }
        if pz_anim::vars::is_null_or_whitespace(&event.event.event_name) {
            return;
        }
        self.character_anim_event(event, cx);
        if cx.has_host_error() { return; }
        let state = event.state_name.clone();
        self.state.action_context.report_event(state.as_deref(), &event.event.event_name);
        self.state_anim_event(event.layer_depth, event, cx);
    }

    /// The character's `AnimEventBroadcaster` (`animEvent(this, ...)`).
    fn character_anim_event(&mut self, event: &AnimEventRecord, cx: &mut StateCx<'_, I>) {
        let e = &event.event;
        let name = e.event_name.as_str();
        let param = e.parameter_value.as_deref();
        let is = |n: &str| name.eq_ignore_ascii_case(n);
        if is("SetVariable") {
            if let AnimEventKind::SetVariable { reference, value } = &e.kind {
                reference.set_variable(self, pz_anim::VariableValue::String(value.clone()));
            }
        } else if is("ClearVariable") {
            let r = pz_anim::AnimationVariableReference::from_raw_variable_name(param.unwrap_or(""));
            r.clear_variable(self);
        } else if is("PlaySound") {
            cx.ctx.event(SimEvent::PlaySound(param.unwrap_or("").to_string()));
        } else if is("PlaySoundNoBlend") {
            // TODO(anim): skipped while the layer blends in or out.
            cx.ctx.event(SimEvent::PlaySound(param.unwrap_or("").to_string()));
        } else if is("Footstep") {
            let gait = param.unwrap_or("");
            if self.is_player() {
                // While one gait turns into another both tell the same step.
                if self.player.step_rest > 0.0 {
                    return;
                }
                self.player.step_rest = SAME_STEP;
                let volume = self.player_footstep_gait(gait);
                let in_room = self.path.current_square.and_then(|sq| cx.world.square_room(sq)).is_some();
                if let Err(error) = self.player_footstep(volume, in_room, cx.sm, cx.chars, cx.ctx) {
                    cx.record_state_error(error.into());
                }
            } else if self.animal.is_some() {
                let id = if gait.to_ascii_lowercase().contains("run") { "run" } else { "walk" };
                crate::character::states::animal::breed_sound(self, id, cx);
            } else {
                cx.ctx.event(SimEvent::Footstep(gait.to_string()));
            }
        } else if is("DamageWhileInTrees") {
            // TODO(world): damageWhileInTrees needs the clothing and holes.
        } else if is("TurnAround") || is("TurnAround_FlipSkeleton") {
            // TODO(anim): the flip also adjusts the track's bone pose.
            let (x, y) = (-self.vars.forward_x, -self.vars.forward_y);
            self.set_forward_direction(x, y);
        } else if is("FallOnFront") {
            self.environment.fall_on_front = parse_boolean(param);
        } else if is("SetOnFloor") {
            self.vars.on_floor = parse_boolean(param);
        } else if is("SetKnockedDown") {
            self.vars.knocked_down = parse_boolean(param);
        } else if is("IsAlmostUp") {
            self.vars.on_floor = false;
            self.vars.knocked_down = false;
            self.sit_on_ground = false;
        } else if is("KilledByAttacker") {
            cx.ctx.event(SimEvent::Kill { attacker: self.vars.attacked_by });
            self.kill(cx);
        }
    }
}
