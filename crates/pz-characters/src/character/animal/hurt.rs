//! What an animal suffers from a vehicle and what a player suffers from an
//! animal (`BaseVehicle.hitAnimal`, `BodyDamage.DamageFromAnimal`). How much
//! each hit takes is our own rule: the lighter the animal, the worse the
//! car; the stronger the animal, the worse the butt.

use crate::character::state::StateCx;
use crate::character::{GameCharacter, SimContext, SimEvent};

/// An animal's attack that reached a player.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct AnimalAttack {
    /// `calcDamage()`: around 0.1 for a hen and 1 for a bull.
    pub damage: f32,
    /// Where it comes from.
    pub from: (f32, f32),
    pub attacker: i32,
}

impl<I: 'static> GameCharacter<I> {
    /// A zombie that an animal at height `z` may see.
    pub fn counts_for_animals(&self, z: f32) -> bool {
        self.is_zombie()
            && !self.zombie.reanimated_for_grapple_only.get()
            && (self.vars.z - z).abs() <= 1.0
            && self.path.current_square.is_some()
    }

    /// `vehicle.hitAnimal(animal)` at `kmh` towards the animal. The state
    /// machine does the fall (`hitreact`, and the ground when it dies).
    pub fn on_animal_hit_by_vehicle(&mut self, kmh: f32, driver: Option<i32>) {
        if kmh < 4.0 || self.is_dead() {
            return;
        }
        let weight = self.animal.as_ref().map_or(20.0, |f| f.animal.data.weight).max(1.0);
        // Around 60 kg one life goes at 45 km/h; a hen at half of that.
        let hardness = (weight / 60.0).powf(0.35).clamp(0.45, 2.2);
        self.vars.attacked_by = driver;
        self.vars.hit_reaction = "hitreact".to_string();
        self.animal_set_health(self.health - kmh / (45.0 * hardness));
        if let Some(f) = self.animal.as_mut() {
            let stress = f.animal.stress_level + 30.0;
            f.animal.set_debug_stress(stress);
        }
    }

    /// `hitConsequences(null, animal, false, damage, false)` of a player.
    pub fn on_animal_attack(&mut self, attack: &AnimalAttack, cx: &mut StateCx<'_, I>) {
        let (sm, chars, ctx) = (cx.sm, cx.chars, cx.ctx);
        if self.is_dead() || self.is_invulnerable(ctx) {
            return;
        }
        self.vars.attacked_by = Some(attack.attacker);
        let (dx, dy) = (self.vars.x - attack.from.0, self.vars.y - attack.from.1);
        let len = (dx * dx + dy * dy).sqrt().max(1.0e-4);
        self.vars.hit_dir_x = dx / len;
        self.vars.hit_dir_y = dy / len;
        self.vars.hit_from_behind = dx * self.vars.forward_x + dy * self.vars.forward_y > 0.0;
        self.vars.hit_reaction = "HitReaction".into();
        self.state.action_context.report_event(None, "washit");
        if attack.damage >= 0.8 && ctx.rand_next(4) == 0 {
            self.vars.knocked_down = true;
        }
        let Ok(env) = self.injury_env(sm, ctx) else { return };
        let types = &chars.sim.body_part_types;
        // Below the chest: what a goat or a ram reaches.
        let reach = ["Hand_L", "Hand_R", "Torso_Lower", "Groin", "UpperLeg_L", "UpperLeg_R", "LowerLeg_L", "LowerLeg_R"];
        let name = reach[ctx.rand_next(reach.len() as i32) as usize];
        let Ok(index) = types.index(name) else { return };
        let Ok(slot) = self.part_slot(chars, index as i32) else { return };
        let hurt = (attack.damage * ctx.rand_next_float(12.0, 22.0)).clamp(1.0, 35.0);
        let part = &mut self.body_damage.parts[slot];
        part.add_damage(hurt);
        if hurt > 20.0 && ctx.bone_fracture() && ctx.rand_next(30) == 0 {
            let days = ctx.rand_next_range(10, 25) as f32;
            part.generate_fracture_new(&env, days);
        } else {
            part.stiffness = part.stiffness.max((hurt * 1.5).min(50.0));
        }
        if self.asleep {
            self.force_awake();
        }
        ctx.event(SimEvent::PlayerGetDamage { kind: "ANIMALDAMAGE", amount: hurt });
    }
}
