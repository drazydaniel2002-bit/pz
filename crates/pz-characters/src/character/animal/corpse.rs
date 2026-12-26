//! `new IsoDeadBody(animal)`: what is left of an animal.

use pz_inventory::shared::SharedContainer;
use pz_scripts::{ScriptError, ScriptResult};
use pz_world::save::visual::{AnimalCorpse, CorpseVisual, IsoDeadBody, MovingBase};

use crate::character::corpse::DEAD_BODY_ID_TYPE;
use crate::character::GameCharacter;

impl<I: 'static> GameCharacter<I> {
    /// The body of an animal. A dead animal keeps its genes, its name and
    /// its weight for whoever butchers it.
    pub(crate) fn animal_dead_body(&self, death_time: f32) -> ScriptResult<IsoDeadBody> {
        let f = self.animal.as_ref().ok_or_else(|| ScriptError::new("an animal without its data"))?;
        let a = &f.animal;
        let female = pz_animals::AnimalCharacter::is_female(self);
        let def = f.def.as_ref().map(|d| &*d.adef);
        let breed = a.breed();
        let baby = a.is_baby().unwrap_or(false);
        let of_its_kind = |[male, hers, young]: [&Option<String>; 3]| {
            if baby { young } else if female { hers } else { male }.clone()
        };
        let live_icon = breed.and_then(|b| of_its_kind([&b.inv_icon_male, &b.inv_icon_female, &b.inv_icon_baby]));
        let dead_icon =
            breed.and_then(|b| of_its_kind([&b.inv_icon_male_dead, &b.inv_icon_female_dead, &b.inv_icon_baby_dead]));
        let skel_icon =
            breed.and_then(|b| of_its_kind([&b.inv_icon_male_skel, &b.inv_icon_female_skel, &b.inv_icon_baby_skel]));
        let rotten = breed.and_then(|b| b.rotten_texture.clone()).or_else(|| def.and_then(|d| d.texture_rotten.clone()));
        let container = SharedContainer { explored: true, ..Default::default() }.to_container();
        Ok(IsoDeadBody {
            base: MovingBase {
                offset_x: 0.0,
                offset_y: 0.0,
                x: self.vars.x,
                y: self.vars.y,
                z: if self.vars.z < -32.0 { 0.0 } else { self.vars.z },
                dir: self.vars.dir as i32,
                mod_data: self.saved_mod_data()?,
            },
            female,
            was_zombie: false,
            animal: Some(AnimalCorpse {
                animal_type: a.animal_type.clone().unwrap_or_default(),
                size: a.data.size,
                genome: a.full_genome.iter().map(|(_, g)| g.to_save()).collect(),
                disorders: a.genetic_disorder.clone(),
                custom_name: a.custom_name.clone().unwrap_or_default(),
                corpse_item: def.and_then(|d| d.carcass_item.clone()).unwrap_or_default(),
                weight: a.data.weight,
                inv_icon: dead_icon.or(live_icon).unwrap_or_default(),
                shadow: def.map_or([0.0; 3], |d| [d.shadoww, d.shadowfm, d.shadowbm]),
            }),
            object_id: (-1, DEAD_BODY_ID_TYPE),
            persistent_outfit_id: 0,
            desc: None,
            visual: CorpseVisual::Animal {
                skin_texture_name: a.skin_texture_name.clone().unwrap_or_default(),
                rot_stage: 0,
            },
            container: Some(container),
            worn_items: Vec::new(),
            attached_items: Vec::new(),
            death_time,
            reanimate_time: -1.0,
            fall_on_front: false,
            killed_by_fall: self.killed_by_fall,
            was_skeleton: false,
            angle: self.anim_angle_radians(),
            zombie_rot_stage_at_death: 0,
            animal_rot_stage_at_death: 0,
            rotten_texture: rotten.unwrap_or_default(),
            skel_inv_icon: skel_icon.unwrap_or_default(),
            crawling: false,
            fake_dead: false,
            ragdoll: None,
            burn_timer: 0.0,
            runtime: None,
        })
    }
}
