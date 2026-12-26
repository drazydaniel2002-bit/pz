//! Small things that go on all the time: bags that slow a runner down, bare
//! feet on glass, the air of a tank, and hair that grows.

use pz_inventory::item::ItemKind;
use pz_scripts::objects::items::CharacterProfession;
use pz_scripts::{ScriptManager, ScriptResult};

use crate::character::context::SimContext;
use crate::character::item_owner::CharacterItemContext;
use crate::character::items::{has_tag, is_clothing, script_item};
use crate::character::GameCharacter;
use crate::population::Population;
use pz_inventory::visual::human::HumanVisualOwner;
use crate::Characters;

/// Days between two lengths of a beard, and of the hair.
const BEARD_DAYS: f32 = 5.0;
const HAIR_DAYS: f32 = 20.0;

/// The style one step longer than `current` in `styles` (name, length, and
/// whether it is one hair grows into).
fn longer<'a>(styles: impl Iterator<Item = (&'a str, i32, bool)> + Clone, current: &str) -> Option<&'a str> {
    let level = styles.clone().find(|s| s.0.eq_ignore_ascii_case(current)).map_or(0, |s| s.1);
    styles.into_iter().find(|s| s.2 && s.1 == level + 1).map(|s| s.0)
}

impl<I: 'static> GameCharacter<I> {
    /// Whether the character has the profession with this constant's name.
    pub(crate) fn has_profession(&self, sm: &ScriptManager, field: &str) -> bool {
        let Some(d) = &self.descriptor else { return false };
        d.borrow().is_character_profession(CharacterProfession::constant(sm, field).as_ref())
    }

    /// 1 with what every bag that is worn or carried in the hands takes
    /// away: its own share, more the fuller it is.
    pub(super) fn run_speed_with_bags(&self, sm: &ScriptManager) -> f32 {
        let mut bags = self.items.worn_ids();
        for held in [self.items.primary_hand_item(), self.items.secondary_hand_item()].into_iter().flatten() {
            let id = held.borrow().id;
            if !bags.contains(&id) {
                bags.push(id);
            }
        }
        let mut speed = 1.0;
        for item in bags.into_iter().filter_map(|id| self.items.item(id)) {
            let item = item.borrow();
            let ItemKind::Container(bag) = &item.kind else { continue };
            let Some(script) = script_item(sm, &item) else { continue };
            let own = script.borrow().run_speed_modifier - 1.0;
            let c = bag.container.borrow();
            let full = c.get_contents_weight() / c.capacity.max(1) as f32;
            speed += own * (1.0 + full.clamp(0.0, 1.0) / 2.0);
        }
        speed
    }

    /// One of the feet.
    fn a_foot(&self, chars: &Characters, ctx: &dyn SimContext) -> Option<usize> {
        let types = &chars.sim.body_part_types;
        let foot = if ctx.rand_next_range(15, 17) == 15 { "Foot_L" } else { "Foot_R" };
        types.index(foot).ok().filter(|&i| i < self.body_damage.parts.len())
    }

    /// Barefoot on broken glass: a shard in one foot.
    pub(super) fn step_on_glass(&mut self, sm: &ScriptManager, chars: &Characters, ctx: &dyn SimContext) {
        let (Some(foot), Ok(env)) = (self.a_foot(chars, ctx), self.injury_env(sm, ctx)) else { return };
        let part = &mut self.body_damage.parts[foot];
        // Another step does not make the same shard any worse.
        if !part.have_glass {
            part.generate_deep_shard_wound(&env);
        }
    }

    /// Barefoot on rough ground for long: a scratch, which gets worse and
    /// becomes a cut.
    pub(super) fn scrape_a_foot(&mut self, sm: &ScriptManager, chars: &Characters, ctx: &dyn SimContext) {
        let (Some(foot), Ok(env)) = (self.a_foot(chars, ctx), self.injury_env(sm, ctx)) else { return };
        let part = &mut self.body_damage.parts[foot];
        let more = ctx.rand_next_float(1.0, 3.0);
        if part.scratch_time > 30.0 {
            if !part.cut {
                part.set_cut(&env, true, true);
                part.set_cut_time(more);
            } else {
                part.set_cut_time(part.cut_time + more);
            }
            return;
        }
        if !part.scratched {
            part.set_scratched(&env, true, true);
            part.set_scratch_time(more);
        } else {
            part.set_scratch_time(part.scratch_time + more);
        }
        if part.scratch_time > 20.0 && part.bleeding_time == 0.0 {
            part.set_bleeding_time(ctx.rand_next_float(3.0, 10.0));
        }
    }

    /// `checkSCBADrain()`: a breathing apparatus that is on uses its tank,
    /// once a game minute.
    pub(super) fn breathe_from_tank(&mut self, sm: &ScriptManager, ctx: &dyn SimContext) -> ScriptResult {
        let minute = (ctx.world_age_hours() * 60.0) as i64;
        if std::mem::replace(&mut self.player.scba_minute, minute) == minute {
            return Ok(());
        }
        let ictx = CharacterItemContext::new(sm, ctx);
        for id in self.items.worn_ids() {
            let Some(item) = self.items.item(id) else { continue };
            let mut item = item.borrow_mut();
            if is_clothing(&item) && item.activated && has_tag(sm, &item, "SCBA") {
                item.drain_scba(&ictx).map_err(|_| crate::npe())?;
            }
        }
        Ok(())
    }

    /// `updateBeardAndHair()`: they are one step longer after a night's
    /// sleep, some days after the last time.
    pub fn grow_hair(&mut self, population: &Population, ctx: &dyn SimContext) {
        if !self.asleep || self.is_animal() {
            // The count starts with the first day.
            let now = ctx.world_age_hours() as f32;
            for t in [&mut self.hair_grow_timing, &mut self.beard_grow_timing] {
                if *t < 0.0 {
                    *t = now;
                }
            }
            return;
        }
        let now = ctx.world_age_hours() as f32;
        let female = self.is_female();
        let Some(visual) = self.human_visual.as_mut() else { return };
        if self.hair_grow_timing >= 0.0 && now - self.hair_grow_timing > HAIR_DAYS * 24.0 {
            self.hair_grow_timing = now;
            if let Some(styles) = &population.hair_styles {
                let all = styles.get(female).iter().map(|s| (s.name.as_str(), s.level, s.grow_reference));
                if let Some(next) = longer(all, visual.hair_model.as_deref().unwrap_or("")) {
                    visual.set_hair_model(Some(next));
                }
            }
        }
        if !female && self.beard_grow_timing >= 0.0 && now - self.beard_grow_timing > BEARD_DAYS * 24.0 {
            self.beard_grow_timing = now;
            if let Some(styles) = &population.beard_styles {
                let all = styles.styles.iter().map(|s| (s.name.as_str(), s.level, s.grow_reference));
                if let Some(next) = longer(all, visual.beard_model.as_deref().unwrap_or("")) {
                    visual.set_beard_model(Some(next));
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::longer;

    #[test]
    fn hair_grows_one_step_and_only_into_the_styles_meant_for_it() {
        let styles = [("Bald", 0, false), ("Short", 1, true), ("Spike", 2, false), ("Bob", 2, true), ("Long", 3, true)];
        let next = |now| longer(styles.iter().copied(), now);
        assert_eq!(next("Bald"), Some("Short"));
        assert_eq!(next("short"), Some("Bob"));
        assert_eq!(next("Spike"), Some("Long"));
        assert_eq!(next("Long"), None);
        assert_eq!(next(""), Some("Short"), "nothing is the shortest");
    }
}
