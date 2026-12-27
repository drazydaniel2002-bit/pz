//! Live character models shared by simulation and every camera.
//!
//! Animation advances once in the simulation, with the actual character as
//! its variable source. Rendering only reads that pose: a second local
//! camera must not advance tracks or fire combat events a second time.
//! Models rebuild when the visual or equipment changes, preserving tracks;
//! changing sex or animation set replaces the rig. Animals and ragdoll
//! poses still need their own model producers.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::rc::Rc;

use pz_anim::{AdvancedAnimator, AnimEventRecord, AnimationPlayer};
use pz_character_model::combine::run_jobs;
use pz_character_model::data::{HumanModel, HumanVisual, ResolvedItemVisual};
use pz_character_model::items::{ActionHandModels, AttachedModel, EquippedModels, HeldItem};
use pz_character_model::lights::{LightContext, PlayerLightData};
use pz_character_model::model_tree::{CharacterModelInput, ModelSlot, TextureSource};
use pz_character_model::scene::{
    character_shadow, render_character_object, ShadowInput, ShadowSmoothing,
};
use pz_character_model::texture_creator::{create_textures, TextureCreatorInput};
use pz_characters::character::CharacterKind;
use pz_fs::GameFs;
use pz_inventory::visual::human::HumanVisualOwner;
use pz_iso_render::models::ModelCamera;
use pz_iso_render::objects::ObjectRender;
use pz_lua_api::bind_character_sim::LuaGameCharacter;
use pz_render::combiner::Combiner;
use pz_render::{flags, Texture, TextureManager};

use crate::ui_models::Assets;

mod animals;
mod corpses;
pub use corpses::{CorpseDraw, CorpseSquare};
mod mannequins;
pub use mannequins::{MannequinDraw, MannequinId, MannequinSquare};
mod wardrobe;
use wardrobe::{Patience, Turn, Wardrobe};
mod world_items;

/// Camera-dependent character state. Lighting comes from the actual
/// square's lighting result, rather than a fixed white model light.
pub struct CharacterView<'a> {
    pub camera: &'a ModelCamera,
    pub camera_index: usize,
    pub lighting: &'a LightContext,
    pub alpha: f32,
    pub hidden: bool,
    pub height_above_floor: f32,
    pub tick: i64,
    pub thirty_fps_multiplier: f32,
}

#[derive(PartialEq)]
struct Appearance {
    human: HumanVisual,
    worn: Vec<ResolvedItemVisual>,
    // The equipment model helpers expose all the values used to select
    // models and initialise their textures. Keep the full values, so a
    // visual change does not disappear through a lossy hash.
    equipment: String,
    /// `equipment` is that of a character with nothing in its hands,
    /// attached or overridden by an action.
    empty_handed: bool,
    hide_weapon_model: bool,
    simple_clothing: bool,
    simple_weapon: bool,
}

#[derive(Clone, Debug, Default, PartialEq)]
struct EquippedTextures {
    primary: Option<pz_character_model::items::ItemTextureInit>,
    secondary: Option<pz_character_model::items::ItemTextureInit>,
    attached: Vec<pz_character_model::items::ItemTextureInit>,
}

struct CharacterModel {
    female: bool,
    zombie: bool,
    skeleton: bool,
    set_name: String,
    /// What an animal looks like; empty for people.
    look: String,
    /// Frames until the clothes are compared again ([`dressed_the_same`]).
    look_again: u8,
    /// It at the last comparison.
    glance: Glance,
    player: AnimationPlayer,
    animator: AdvancedAnimator,
    appearance: Option<Appearance>,
    equipped_textures: EquippedTextures,
    slot: Option<ModelSlot>,
    wardrobe: Wardrobe,
    lights: HashMap<usize, PlayerLightData>,
    shadow: HashMap<usize, ShadowSmoothing>,
    initial_turn_around_target: f32,
    ragdoll: Option<pz_ragdoll::RagdollController>,
    stride: Option<Stride>,
}

/// How a zombie out of sight walks: while nothing changes, a turn is another
/// step like the last ones, and its animation goes through all of them later.
struct Stride {
    /// What it was doing and where it was going.
    state: pz_characters::character::state::action::StateHandle,
    forward: (f32, f32),
    /// Squares a second.
    pace: pz_anim::math::Vector2,
    /// The seconds its animation has not been through.
    owed: f32,
}

impl Stride {
    fn is_of(&self, chr: &LuaGameCharacter) -> bool {
        let doing = chr.state.action_context.container();
        let v = &chr.vars;
        !v.turning
            && !v.ragdoll_fall
            && doing.children.is_empty()
            && doing.current.as_ref() == Some(&self.state)
            // Some two degrees.
            && v.forward_x * self.forward.0 + v.forward_y * self.forward.1 > 0.9994 * v.forward_x.hypot(v.forward_y) * self.forward.0.hypot(self.forward.1)
    }
}

/// `ModelManager`'s live character slots, indexed by the world's character
/// ids. The world must retire ids when characters leave, before reusing an
/// id. Keep this manager across menu/world transitions to reuse assets;
/// [`Self::clear`] releases the world's slots and animation state.
pub struct WorldModels {
    game_dir: PathBuf,
    fs: Rc<RefCell<GameFs>>,
    tm: Rc<RefCell<TextureManager>>,
    assets: Option<Assets>,
    /// Boxed: a table keeps room for as many again.
    characters: rustc_hash::FxHashMap<i32, Box<CharacterModel>>,
    /// Whose clothes there may be something to do with: all but the zombies
    /// that nobody has looked at, or not for long.
    dressing: rustc_hash::FxHashSet<i32>,
    /// Who of the world had a model the last time, in the order of its
    /// lists: nobody has lost it since.
    known: Vec<i32>,
    corpses: corpses::Corpses,
    mannequins: mannequins::Mannequins,
    animal_defs: HashMap<String, pz_animals::AnimalDefinitions>,
    animal_defs_loaded: bool,
    world_items: world_items::WorldItems,
    retired_textures: Vec<Texture>,
}

impl WorldModels {
    pub fn new(game_dir: &Path, fs: Rc<RefCell<GameFs>>, tm: Rc<RefCell<TextureManager>>) -> Self {
        Self {
            game_dir: game_dir.to_path_buf(),
            fs,
            tm,
            assets: None,
            characters: Default::default(),
            dressing: Default::default(),
            known: Vec::new(),
            corpses: corpses::Corpses::default(),
            mannequins: mannequins::Mannequins::default(),
            animal_defs: HashMap::new(),
            animal_defs_loaded: false,
            world_items: world_items::WorldItems::default(),
            retired_textures: Vec::new(),
        }
    }

    /// Load `AnimalDefinitions.animals` from the Lua environment once so animal
    /// corpses (and future live animal renderers) can resolve model scripts,
    /// skin textures and animation sets.
    pub fn ensure_animal_definitions(&mut self, env: &pz_kahlua::TableRef) {
        if self.animal_defs_loaded {
            return;
        }
        if let Ok(defs) = pz_animals::AnimalDefinitions::load_all(env) {
            if !defs.is_empty() {
                self.animal_defs = defs
                    .iter()
                    .map(|(k, v)| (k.to_lowercase(), v.clone()))
                    .collect();
                self.animal_defs_loaded = true;
            }
        }
    }

    /// Replace the cached `AnimalDefinitions` map (used by tests and callers
    /// that have already loaded `AnimalDefinitionTables`).
    pub fn set_animal_definitions(
        &mut self,
        defs: HashMap<String, pz_animals::AnimalDefinitions>,
    ) {
        self.animal_defs = defs
            .into_iter()
            .map(|(k, v)| (k.to_lowercase(), v))
            .collect();
        self.animal_defs_loaded = true;
    }

    /// Load or rebuild the slot and advance the actual character's
    /// animation by `dt` seconds. Call once per simulation frame, never
    /// once per rendered camera. Route every returned event through
    /// `GameCharacter::on_anim_event` with the real `StateCx`; the animator
    /// itself has already applied variable-setting events.
    ///
    /// The first model build reads the shared body-location registry.
    /// Call without holding a `shared_characters()` borrow; event dispatch
    /// can acquire its `StateCx` afterwards. Missing assets remain an
    /// explicit error and are retried, not an invented idle pose.
    pub fn update_character(
        &mut self,
        chr: &mut LuaGameCharacter,
        dt: f32,
        world_age_days: f32,
    ) -> Result<Vec<AnimEventRecord>, String> {
        self.update_character_before_action_modifiers(chr, dt, world_age_days)?;
        self.finish_character_update(chr, dt, None)
    }

    /// Reads what the first person and the first zombies will ask for, so
    /// that nothing stops for it once playing. What cannot be read now is
    /// asked for again, and told, when its character appears.
    pub fn read_ahead(&mut self, female: bool) {
        if self.assets.is_none() {
            self.assets = Assets::load(&self.game_dir, &self.fs, &self.tm);
        }
        let Some(assets) = self.assets.as_mut() else { return };
        for (set, female) in [("player", female), ("zombie", true), ("zombie", false)] {
            let set = assets.anim_set(set);
            assets.skeleton(female, &set);
        }
    }

    /// Stop before the Lua timed-action movement modifier callback.
    pub fn update_character_before_action_modifiers(
        &mut self,
        chr: &mut LuaGameCharacter,
        dt: f32,
        world_age_days: f32,
    ) -> Result<(), String> {
        if self.assets.is_none() {
            self.assets = Some(
                Assets::load(&self.game_dir, &self.fs, &self.tm)
                    .ok_or("character media index could not be loaded")?,
            );
        }
        if chr.kind == CharacterKind::Animal {
            self.prepare_animal(chr)?;
        } else {
            self.prepare_person(chr, world_age_days)?;
        }
        let model = self
            .characters
            .get_mut(&chr.id)
            .expect("model inserted above");
        let actions = &chr.state.action_context;
        let root = actions.container().current.clone();
        let unnamed = if root.is_none() { actions.current_state_name() } else { String::new() };
        let state = root.as_ref().map_or(unnamed.as_str(), |s| s.name());
        let children = actions.child_states().to_vec();
        let children: Vec<&str> = children.iter().map(|s| s.name()).collect();
        model
            .animator
            .set_state(&mut model.player, chr, state, &children);
        update_direction_and_turning(model, chr);
        publish_animation_variables(model, chr);
        model.animator.update(&mut model.player, chr, dt);
        chr.wait_to_start_timed_action = model.animator.should_wait_for_sit_action();
        Ok(())
    }

    /// Whether a turn of `dt` seconds of a zombie is only another step
    /// ([`Stride`]), and it has been taken.
    pub fn walks_on(&mut self, chr: &LuaGameCharacter, dt: f32) -> bool {
        if chr.turn.strides <= 0.0 {
            return false;
        }
        let Some(model) = self.characters.get_mut(&chr.id) else { return false };
        let Some(stride) = model.stride.as_mut().filter(|s| s.owed + dt <= chr.turn.strides && s.is_of(chr)) else { return false };
        stride.owed += dt;
        model.player.step_without_update(pz_anim::math::Vector2::new(stride.pace.x * dt, stride.pace.y * dt));
        true
    }

    /// How long its animation has to be updated for in a turn of `dt`
    /// seconds: that and what it owes.
    pub fn time_owed(&mut self, id: i32) -> f32 {
        self.characters.get_mut(&id).and_then(|m| m.stride.take()).map_or(0.0, |s| s.owed)
    }

    /// After an update of `owed + dt` seconds: the step is that of `dt`, and
    /// the next ones may be like it.
    pub fn take_stride(&mut self, chr: &LuaGameCharacter, dt: f32, owed: f32) {
        if chr.turn.strides <= 0.0 && owed == 0.0 {
            return;
        }
        let Some(model) = self.characters.get_mut(&chr.id) else { return };
        let all = dt + owed;
        if all <= 0.0 {
            return;
        }
        let step = model.player.deferred_movement(false);
        let doing = chr.state.action_context.container();
        if let Some(state) = &doing.current {
            let stride = Stride {
                state: state.clone(),
                forward: (chr.vars.forward_x, chr.vars.forward_y),
                pace: pz_anim::math::Vector2::new(step.x / all, step.y / all),
                owed: 0.0,
            };
            let steady = chr.turn.strides > 0.0 && model.zombie && model.ragdoll.is_none() && model.animator.goes_round() && stride.is_of(chr);
            model.stride = steady.then_some(stride);
        }
        if owed > 0.0 {
            model.player.take_part_of_step(dt / all);
        }
    }

    /// The model of a player or a zombie, dressed as it is now.
    fn prepare_person(&mut self, chr: &mut LuaGameCharacter, world_age_days: f32) -> Result<(), String> {
        let assets = self.assets.as_mut().expect("assets installed above");
        let zombie = chr.is_zombie();
        let female = if zombie {
            chr.zombie.female
        } else {
            chr.is_female()
        };
        let skeleton = chr.is_skeleton();
        let set_name = if zombie {
            chr.zombie_anim_set_name()
        } else {
            "player"
        };
        let replace = self.characters.get(&chr.id).is_none_or(|m| {
            m.female != female
                || m.zombie != zombie
                || m.skeleton != skeleton
                || m.set_name != set_name
        });
        if replace {
            let set = assets.anim_set(set_name);
            let rig = assets.skeleton(female, &set).ok_or_else(|| {
                format!("character body skeleton is unavailable ({set_name}, female={female})")
            })?;
            let mut player = AnimationPlayer::with_rig(rig);
            LuaGameCharacter::on_anim_player_created(&mut player, !zombie);
            // Players are read by their own simulation (hands, muzzle).
            if zombie {
                player.pose_when_asked();
            }
            player.set_target_and_current_direction(chr.vars.forward_x, chr.vars.forward_y);
            let mut animator = AdvancedAnimator::new();
            animator.set_anim_set(Some(set));
            let old = self.characters.remove(&chr.id);
            let model = CharacterModel {
                female,
                zombie,
                skeleton,
                set_name: set_name.into(),
                look: String::new(),
                look_again: 0,
                glance: Glance::default(),
                player,
                animator,
                appearance: None,
                equipped_textures: EquippedTextures::default(),
                slot: None,
                wardrobe: old.as_ref().map(|m| m.wardrobe.next()).unwrap_or_default(),
                lights: HashMap::new(),
                shadow: HashMap::new(),
                initial_turn_around_target: 0.0,
                ragdoll: None,
                stride: None,
            };
            if let Some(old) = old {
                retire(*old, &mut self.retired_textures);
            }
            self.characters.insert(chr.id, Box::new(model));
            if !zombie {
                self.dressing.insert(chr.id);
            }
        }
        let model = self
            .characters
            .get_mut(&chr.id)
            .expect("model inserted above");
        rebuild_if_changed(
            assets,
            model,
            chr,
            world_age_days,
            &self.fs,
            &mut self.retired_textures,
        )
    }

    pub fn action_movement_modifiers(
        &self,
        chr: &LuaGameCharacter,
    ) -> Option<pz_characters::character::state::MoveDeltaModifiers> {
        self.characters
            .get(&chr.id)
            .map(|model| base_deltas(model, chr))
    }

    /// Resume once the host releases its borrows and calls the Lua modifier.
    pub fn finish_character_update(
        &mut self,
        chr: &mut LuaGameCharacter,
        dt: f32,
        modifiers: Option<pz_characters::character::state::MoveDeltaModifiers>,
    ) -> Result<Vec<AnimEventRecord>, String> {
        self.finish_character_update_with_ragdoll(chr, dt, modifiers, None)
    }

    /// Resume character animation update, driving `AnimationPlayer::update_with_ragdoll`
    /// when `ragdoll` (`WorldRagdolls` + live `StateCx` + `multiplier`) is supplied.
    pub fn finish_character_update_with_ragdoll(
        &mut self,
        chr: &mut LuaGameCharacter,
        dt: f32,
        modifiers: Option<pz_characters::character::state::MoveDeltaModifiers>,
        ragdoll: Option<(
            &mut crate::world_ragdolls::WorldRagdolls,
            pz_characters::character::state::StateCx<'_, pz_lua_api::bind_characters::LuaItem>,
            f32,
        )>,
    ) -> Result<Vec<AnimEventRecord>, String> {
        let model = self
            .characters
            .get_mut(&chr.id)
            .ok_or("character model is not initialized")?;
        apply_deltas(model, chr, modifiers);
        let ran_ragdoll = if let Some((wr, cx, multiplier)) = ragdoll {
            if let Some(assets) = self.assets.as_ref() {
                wr.ensure_builder(assets);
            }
            wr.update_player_with_ragdoll(
                &mut model.player,
                &mut model.ragdoll,
                chr,
                cx,
                dt,
                multiplier,
            )
        } else {
            false
        };
        if !ran_ragdoll {
            model.player.update(dt, Some(&*chr));
        }
        model.animator.dispatch_track_events(&mut model.player, chr);
        // Callback animation variables read the real player's result on
        // the next simulation/action-context update.
        publish_animation_variables(model, chr);
        Ok(std::mem::take(&mut model.animator.events))
    }

    /// Live ragdoll pelvis position for `StateWorld::ragdoll_pelvis`.
    pub fn ragdoll_pelvis(&self, id: i32) -> Option<[f32; 3]> {
        let ctrl = self.characters.get(&id)?.ragdoll.as_ref()?;
        let p = ctrl.pelvis_position();
        Some([p.x, p.y, p.z])
    }

    /// Packed animation skeleton for `StateWorld::ballistics_skeleton`.
    pub fn ballistics_skeleton(
        &mut self,
        id: i32,
    ) -> Option<pz_characters::character::firearm::TargetSkeleton> {
        let model = self.characters.get_mut(&id)?;
        model.player.ensure_pose();
        Some(crate::world_ragdolls::pack_target_skeleton(&model.player))
    }

    /// Primary hand model's `MUZZLE` attachment world position/direction for
    /// `StateWorld::muzzle_attachment`.
    pub fn muzzle_attachment(
        &mut self,
        id: i32,
        chr_pos: [f32; 3],
    ) -> Option<pz_characters::character::firearm::MuzzleAttachment> {
        let model = self.characters.get_mut(&id)?;
        model.player.ensure_pose();
        let slot = model.slot.as_ref()?;
        let hand_idx = slot.primary_hand?;
        let inst = slot.instance(hand_idx);
        let att_rc = inst
            .attachment(Some("muzzle"))
            .or_else(|| inst.attachment(Some("MUZZLE")))?;
        let att = att_rc.borrow();
        let angle = model.player.rendered_angle();
        let hand_bone = pz_ragdoll::skeleton_bone::from_name("Bip01_Prop1")
            .and_then(|sb| pz_ragdoll::skeleton_bone::find_bone(model.player.skeleton(), sb))
            .or_else(|| {
                pz_ragdoll::skeleton_bone::from_name("Bip01_R_Hand").and_then(|sb| {
                    pz_ragdoll::skeleton_bone::find_bone(model.player.skeleton(), sb)
                })
            });
        let base = match hand_bone {
            Some(b) => pz_ragdoll::controller::bone_to_world(
                &model.player,
                pz_ragdoll::Vec3::new(chr_pos[0], chr_pos[1], chr_pos[2]),
                None,
                b,
            ),
            None => pz_ragdoll::Vec3::new(chr_pos[0], chr_pos[1], chr_pos[2] + 0.5),
        };
        let off = att.offset();
        let world_off = pz_ragdoll::controller::vector_to_world(
            base,
            angle,
            pz_ragdoll::Vec3::new(off.x, off.y, off.z),
        );
        let dir = [angle.cos(), angle.sin(), 0.0];
        Some(pz_characters::character::firearm::MuzzleAttachment {
            position: [world_off.x, world_off.y, world_off.z],
            direction: dir,
        })
    }

    /// Freezes a dying character's ragdoll pose into `IsoDeadBody.ragdoll`.
    pub fn corpse_ragdoll_bones(
        &mut self,
        id: i32,
        ragdoll_fall: bool,
    ) -> Option<Vec<pz_world::save::visual::BoneTransform>> {
        let model = self.characters.get_mut(&id)?;
        model.player.ensure_pose();
        crate::world_ragdolls::freeze_corpse_ragdoll(&model.player, ragdoll_fall)
    }

    /// Releases every active `RagdollController` from Bullet (call before
    /// `WorldVehicles::reset()` / `WorldModels::clear()`).
    pub fn release_all_ragdolls(&mut self, ragdolls: &mut crate::world_ragdolls::WorldRagdolls) {
        for (&id, model) in self.characters.iter_mut() {
            ragdolls.release_controller(&mut model.player, &mut model.ragdoll, id);
        }
    }

    /// Like [`Self::retain_characters`], also releasing any live
    /// `RagdollController`s of retired characters from Bullet.
    pub fn retain_characters_with_ragdolls(
        &mut self,
        ids: impl IntoIterator<Item = i32>,
        mut ragdolls: Option<&mut crate::world_ragdolls::WorldRagdolls>,
    ) {
        let mut ids: Vec<i32> = ids.into_iter().collect();
        let (mut new, gone) = differences(&self.known, &ids);
        let all = new.len();
        // Some have not had their first turn yet: no model.
        new.retain(|i| !self.characters.contains_key(&ids[*i]));
        // The others are the ones the last time and the new ones, and
        // nobody else.
        let retired = if self.characters.len() == self.known.len() + all - new.len() {
            let (mut out, mut at) = (new.into_iter().peekable(), 0);
            ids.retain(|_| {
                at += 1;
                out.next_if_eq(&(at - 1)).is_none()
            });
            gone
        } else {
            let live: rustc_hash::FxHashSet<i32> = ids.iter().copied().collect();
            ids.retain(|id| self.characters.contains_key(id));
            self.characters.keys().copied().filter(|id| !live.contains(id)).collect()
        };
        self.known = ids;
        for id in retired {
            if let Some(mut model) = self.characters.remove(&id) {
                if let Some(wr) = ragdolls.as_deref_mut() {
                    wr.release_controller(&mut model.player, &mut model.ragdoll, id);
                }
                retire(*model, &mut self.retired_textures);
            }
        }
    }

    /// The state world's thump/root-motion/turn-alerted hooks must use
    /// these same objects, rather than a separate animation player.
    pub fn animation_mut(
        &mut self,
        id: i32,
    ) -> Option<(&mut AnimationPlayer, &mut AdvancedAnimator)> {
        self.characters
            .get_mut(&id)
            .map(|m| (&mut m.player, &mut m.animator))
    }

    pub fn animation(&self, id: i32) -> Option<(&AnimationPlayer, &AdvancedAnimator)> {
        self.characters.get(&id).map(|m| (&m.player, &m.animator))
    }

    pub fn primary_hand_model_ready(&self, id: i32) -> bool {
        use pz_character_model::render::ModelResources;
        let Some(assets) = self.assets.as_ref() else {
            return false;
        };
        let Some(slot) = self.characters.get(&id).and_then(|m| m.slot.as_ref()) else {
            return false;
        };
        let Some(hand) = slot.primary_hand else {
            return false;
        };
        let instance = slot.instance(hand);
        assets
            .res
            .mesh(&instance.mesh_name, instance.is_static)
            .is_some()
    }

    /// `isAddedToModelManager()`: the character has a model slot.
    pub fn contains_character(&self, id: i32) -> bool {
        self.characters.contains_key(&id)
    }

    /// Where in `everyone`, who come after `before` others in the list of
    /// the last time, those without a model are.
    pub fn without_model(&self, everyone: &[i32], before: usize) -> Vec<usize> {
        let (mut new, _) = differences(self.known.get(before..).unwrap_or_default(), everyone);
        new.retain(|i| !self.characters.contains_key(&everyone[*i]));
        new
    }

    /// Retain all world residents, including offscreen and paused
    /// characters. Call after population removals, not after culling.
    pub fn retain_characters(&mut self, ids: impl IntoIterator<Item = i32>) {
        let live: HashSet<i32> = ids.into_iter().collect();
        let retired: Vec<i32> = self
            .characters
            .keys()
            .copied()
            .filter(|id| !live.contains(id))
            .collect();
        for id in retired {
            self.known.clear();
            if let Some(model) = self.characters.remove(&id) {
                retire(*model, &mut self.retired_textures);
            }
        }
    }

    /// Release removed/rebuilt slots' composited textures, then execute
    /// the texture jobs of the slots on screen before drawing the world's
    /// models (see [`wardrobe`]).
    pub fn prepare(&mut self, combiner: &mut dyn Combiner) {
        release_textures(&mut self.retired_textures, combiner);
        let fs = self.fs.borrow();
        if let Some(a) = self.assets.as_ref() {
            if let Err(e) = self.corpses.create_textures(a, &fs) {
                eprintln!("ERROR: DeadBodyAtlas: {e}");
            }
            if let Err(e) = self.mannequins.create_textures(a, &fs) {
                eprintln!("ERROR: IsoMannequin.createTextures: {e}");
            }
        }
        let mut tm = self.tm.borrow_mut();
        let model_flags = flags::COMPRESS | flags::LIMIT_TEXTURE_SIZE_1;
        let mut file =
            |tm: &mut TextureManager, p: &str| tm.shared_texture_flags(&fs, p, model_flags);
        let mut turns = Vec::new();
        self.dressing.retain(|id| {
            let Some(m) = self.characters.get_mut(id) else { return false };
            m.wardrobe.next_frame();
            let Some(slot) = m.slot.as_mut() else { return !m.zombie };
            if m.zombie {
                m.wardrobe.undress(slot, &mut self.retired_textures);
            }
            if let Some(turn) = m.wardrobe.wants(!m.zombie) {
                turns.push((turn, *id));
            }
            !m.zombie || !m.wardrobe.is_forgotten()
        });
        turns.sort_unstable();
        let mut patience = Patience::new();
        for (turn, id) in turns {
            let Some(m) = self.characters.get_mut(&id) else { continue };
            let Some(slot) = m.slot.as_mut() else { continue };
            if turn == Turn::Soon {
                // The files are read in the background: all are asked for,
                // so that the wait is only one.
                let here = m.wardrobe.files().fold(true, |here, p| {
                    file(&mut tm, p).is_none_or(|t| tm.has_arrived(&t)) && here
                });
                if !here || !patience.has_time() {
                    continue;
                }
            }
            m.wardrobe
                .dress(slot, |jobs| run_jobs(jobs, &mut file, combiner, &mut tm));
        }
        for id in &self.dressing {
            let Some(m) = self.characters.get_mut(id).filter(|m| !m.wardrobe.is_waiting() && (m.wardrobe.is_seen() || !m.zombie)) else { continue };
            let Some(slot) = m.slot.as_mut() else { continue };
            pz_character_model::item_texture::render_equipped_textures_with(
                slot,
                &|p| fs.resolve(p).is_some(),
                &mut file,
                combiner,
                &mut tm,
            );
        }
        for (slot, jobs) in self.corpses.slots_mut().chain(self.mannequins.slots_mut()) {
            if let Some(jobs) = jobs.take() {
                let done = run_jobs(&jobs, &mut file, combiner, &mut tm);
                for inst in &mut slot.instances {
                    if let TextureSource::Smart(j) = inst.tex {
                        inst.tex = done
                            .get(j)
                            .cloned()
                            .flatten()
                            .map_or(TextureSource::None, TextureSource::Combined);
                    }
                }
            }
            pz_character_model::item_texture::render_equipped_textures_with(
                slot,
                &|p| fs.resolve(p).is_some(),
                &mut file,
                combiner,
                &mut tm,
            );
        }
        self.world_items
            .prepare(&fs, combiner, &mut tm, &mut self.retired_textures);
    }

    /// Poses the characters about to be drawn, on every core.
    pub fn pose_characters(&mut self, ids: &rustc_hash::FxHashSet<i32>) {
        // The few on the screen, one by one: the rest of the horde is not
        // even looked at.
        let mut drawn: Vec<*mut CharacterModel> = Vec::with_capacity(ids.len());
        for id in ids {
            drawn.extend(self.characters.get_mut(id).map(|m| std::ptr::from_mut(&mut **m)));
        }
        // SAFETY: each id is there once, so each model is; and nobody else
        // has them while `self` is borrowed.
        let drawn = drawn.into_iter().map(|m| unsafe { &mut *m });
        AnimationPlayer::ensure_poses(drawn.filter(|m| !m.wardrobe.is_waiting() && m.slot.is_some()).map(|m| &mut m.player));
    }

    /// Append the existing pose to the iso object's pass, with that
    /// camera's lights and eased shadow. No animation or simulation runs.
    pub fn render_character(
        &mut self,
        chr: &LuaGameCharacter,
        view: &CharacterView<'_>,
    ) -> Option<ObjectRender> {
        let assets = self.assets.as_ref()?;
        let model = self.characters.get_mut(&chr.id)?;
        let slot = model.slot.as_ref()?;
        if view.hidden {
            return None;
        }
        self.dressing.insert(chr.id);
        if !model.wardrobe.is_seen() {
            model.look_again = 0;
        }
        if !model.wardrobe.ask() {
            return None;
        }
        model.player.ensure_pose();
        let lights = model.lights.entry(view.camera_index).or_default();
        lights.update(view.lighting);
        let size = chr.animal_fields().map(|f| f.animal.data.size);
        let frame = pz_character_model::render::CharacterFrame {
            player: &model.player,
            x: chr.vars.x,
            y: chr.vars.y,
            z: chr.vars.z,
            alpha: view.alpha,
            effect_lights: &lights.effect_lights_main,
            ambient: lights.current_ambient,
            final_scale: size.unwrap_or(1.0),
        };
        let shadow_input = ShadowInput {
            player: Some(&model.player),
            anim_angle: model.player.angle(),
            ragdoll_direction: model
                .ragdoll
                .as_ref()
                .filter(|c| c.is_simulation_active())
                .map(|c| {
                    let d = c.state().simulation_direction;
                    [d.x, d.y]
                }),
            height_above_floor: view.height_above_floor,
            alpha: view.alpha,
            skeleton: model.skeleton,
            animal_size: size,
            light: view.lighting.target_ambient,
            slope: None,
            hidden: view.hidden,
        };
        let shadow = character_shadow(
            &shadow_input,
            [chr.vars.x, chr.vars.y, chr.vars.z],
            Some((
                model.shadow.entry(view.camera_index).or_default(),
                view.tick,
                view.thirty_fps_multiplier,
            )),
        );
        Some(render_character_object(
            slot,
            &frame,
            shadow,
            view.camera,
            &assets.res,
        ))
    }

    /// World unload. `prepare` must run once more with the owning GPU to
    /// release the retired composite textures before disposing this manager.
    pub fn clear(&mut self) {
        for (_, model) in self.characters.drain() {
            retire(*model, &mut self.retired_textures);
        }
        self.corpses.retire(&mut self.retired_textures);
        self.mannequins.retire(&mut self.retired_textures);
        self.world_items.clear();
    }

    /// Release the world's composites while its GPU still exists.
    pub fn dispose(&mut self, combiner: &mut dyn Combiner) {
        self.clear();
        release_textures(&mut self.retired_textures, combiner);
    }

    #[cfg(test)]
    pub(crate) fn test_assets(&mut self) -> &mut Assets {
        self.assets.get_or_insert_with(|| Assets::load(&self.game_dir, &self.fs, &self.tm).expect("a media folder"))
    }

    /// Draws without waiting for the textures nobody combines.
    #[cfg(test)]
    pub(crate) fn skip_test_textures(&mut self) {
        for m in self.characters.values_mut() {
            m.wardrobe = Wardrobe::default();
        }
    }

    #[cfg(test)]
    pub(crate) fn insert_test_animation(
        &mut self,
        id: i32,
        player: AnimationPlayer,
        animator: AdvancedAnimator,
    ) {
        self.characters.insert(
            id,
            Box::new(CharacterModel {
                female: false,
                zombie: false,
                skeleton: false,
                set_name: "synthetic".into(),
                look: String::new(),
                look_again: 0,
                glance: Glance::default(),
                player,
                animator,
                appearance: None,
                equipped_textures: EquippedTextures::default(),
                slot: None,
                wardrobe: Wardrobe::default(),
                lights: HashMap::new(),
                shadow: HashMap::new(),
                initial_turn_around_target: 0.0,
                ragdoll: None,
                stride: None,
            }),
        );
    }

    #[cfg(test)]
    pub(crate) fn set_test_primary_hand_muzzle(&mut self, id: i32, offset: [f32; 3]) {
        use pz_character_model::model_tree::{InstanceKind, ModelInstance, ModelSlot, TextureSource};
        use pz_scripts::objects::models::{ModelAttachment, ModelScript};

        let Some(model) = self.characters.get_mut(&id) else {
            return;
        };
        let mut att = ModelAttachment::new("muzzle").unwrap();
        att.offset_mut().set(offset[0], offset[1], offset[2]);
        let mut script = ModelScript::new();
        script.add_attachment(Rc::new(RefCell::new(att)));
        let script_ref = Rc::new(RefCell::new(script));
        let hand = ModelInstance {
            kind: InstanceKind::PrimaryHand,
            mesh_name: "synthetic_gun".into(),
            model_texture: None,
            is_static: true,
            shader: None,
            tex: TextureSource::None,
            tint: [1.0; 3],
            hue: 0.0,
            depth_bias: 0.0,
            parent: None,
            parent_bone: -1,
            parent_bone_name: None,
            attachment_name_self: None,
            attachment_name_parent: None,
            scale: 1.0,
            model_script: Some(script_ref),
            item_visual: None,
            mask_variable_value: None,
            texture_init: None,
            equipped_texture: Default::default(),
            sub: Vec::new(),
        };
        model.slot = Some(ModelSlot {
            instances: vec![hand],
            model: 0,
            sub: vec![0],
            attached_models: Vec::new(),
            primary_hand: Some(0),
            secondary_hand: None,
            mask_variables: Vec::new(),
        });
    }
}

/// The supported single-player branch of `postUpdateAnimating`'s facing
/// and `applyDeltas`. Timed-action delta overrides and the pathfinder's
/// turning-to-obstacle override still need those owners to expose them.
fn update_direction_and_turning(model: &mut CharacterModel, chr: &mut LuaGameCharacter) {
    model
        .player
        .set_target_direction(chr.vars.forward_x, chr.vars.forward_y);
    let target_twist = 57.295776 * model.player.target_twist_angle();
    let twisting = target_twist.abs() > 1.0;
    let attacking = chr.is_player() && !chr.vars.attack_type.is_empty();
    let allows_twist = chr.is_player()
        && !attacking
        && !chr.vars.knocked_down
        && !chr.is_getting_up()
        && !chr.vars.performing_an_action
        && (chr.is_aiming() || !chr.is_sneaking() && twisting);
    let shoulder_weight = if chr.is_aiming() {
        1.0
    } else if chr.is_sneaking() {
        0.6
    } else {
        0.75
    };
    model.player.update_forward_direction(
        chr.vars.forward_x,
        chr.vars.forward_y,
        allows_twist,
        shoulder_weight,
    );
    chr.vars.has_animation_tracks = !model.player.tracks().is_empty();
    chr.vars.target_twist = target_twist;
    chr.vars.excess_twist = 57.295776 * model.player.excess_twist_angle();
    let turning = pz_pathfind::mover::PathMover::should_be_turning(chr);
    chr.vars.turning = turning;
    chr.vars.turning90 = turning && (chr.vars.turning90 || target_twist.abs() > 65.0);
    let was_around = chr.vars.turning_around;
    let around = turning && target_twist.abs() > if was_around { 45.0 } else { 110.0 };
    chr.vars.turning_around = around;
    if around && !was_around {
        model.animator.invoke_global_anim_event("Turn180Started");
        model.initial_turn_around_target = chr.direction_angle();
    } else if around && was_around {
        let difference = pz_anim::math::pzmath::get_closest_angle(
            model.initial_turn_around_target * (std::f32::consts::PI / 180.0),
            chr.direction_angle() * (std::f32::consts::PI / 180.0),
        );
        if (57.295776 * difference).abs() > 90.0 {
            model
                .animator
                .invoke_global_anim_event("Turn180TargetChanged");
            chr.vars.turning_around = false;
        }
    }
}

fn base_deltas(
    model: &CharacterModel,
    chr: &LuaGameCharacter,
) -> pz_characters::character::state::MoveDeltaModifiers {
    let mut deltas = pz_characters::character::state::MoveDeltaModifiers {
        move_delta: chr.vars.move_delta,
        turn_delta: if model.zombie {
            chr.zombie_turn_delta()
        } else {
            chr.turn_delta()
        },
        twist_delta: -1.0,
    };
    let has_path = chr.path.path2.is_some();
    if chr.is_player()
        && has_path
        && chr.is_running(&pz_lua_api::bind_registry::shared_script_manager())
    {
        deltas.turn_delta = deltas.turn_delta.max(2.0);
    }
    if let Some(state) = chr.current_state() {
        state.get_delta_modifiers(chr, &mut deltas);
    }
    deltas
}

fn apply_deltas(
    model: &mut CharacterModel,
    chr: &LuaGameCharacter,
    modifiers: Option<pz_characters::character::state::MoveDeltaModifiers>,
) {
    let mut deltas = modifiers.unwrap_or_else(|| base_deltas(model, chr));
    if deltas.twist_delta == -1.0 {
        deltas.twist_delta = deltas.turn_delta * 1.8;
    }
    if !chr.vars.turning {
        deltas.turn_delta = 0.0;
    }
    let movement_turn = (1.0 - deltas.move_delta / 2.0).max(0.0);
    model.player.angle_step_delta = movement_turn * deltas.turn_delta;
    model.player.angle_twist_delta = movement_turn * deltas.twist_delta;
    model
        .player
        .set_max_twist_angle(std::f32::consts::PI / 180.0 * chr.vars.max_twist);
}

fn publish_animation_variables(model: &CharacterModel, chr: &mut LuaGameCharacter) {
    chr.vars.has_animation_tracks = !model.player.tracks().is_empty();
    chr.vars.anim_angle = 57.295776 * model.player.angle();
    chr.vars.twist = 57.295776 * model.player.twist_angle();
    chr.vars.target_twist = 57.295776 * model.player.target_twist_angle();
    chr.vars.shoulder_twist = 57.295776 * model.player.shoulder_twist_angle();
    chr.vars.excess_twist = 57.295776 * model.player.excess_twist_angle();
    chr.vars.num_twist_bones = model.player.num_twist_bones() as i32;
    chr.vars.angle_step_delta = model.player.angle_step_delta;
    chr.vars.angle_twist_delta = model.player.angle_twist_delta;
}

fn retire(model: CharacterModel, textures: &mut Vec<Texture>) {
    if let Some(slot) = model.slot {
        retire_slot(slot, textures);
    }
}

fn retire_slot(slot: ModelSlot, textures: &mut Vec<Texture>) {
    for inst in slot.instances {
        if let TextureSource::Combined(t) = inst.tex {
            textures.push(t);
        }
        if let Some(t) = inst.equipped_texture.texture {
            textures.push(t);
        }
    }
}

/// Where in `now` those that are not in `before` are, and who of `before` is
/// not in `now`. Quick for two lists in the same order but for a few.
fn differences(before: &[i32], now: &[i32]) -> (Vec<usize>, Vec<i32>) {
    /// How many may have left between one and the next.
    const TOGETHER: usize = 32;
    let (mut new, mut gone) = (Vec::new(), Vec::new());
    let mut rest = before;
    for (i, id) in now.iter().enumerate() {
        match rest.iter().take(TOGETHER).position(|b| b == id) {
            Some(left) => {
                gone.extend_from_slice(&rest[..left]);
                rest = &rest[left + 1..];
            }
            None => new.push(i),
        }
    }
    gone.extend_from_slice(rest);
    if !new.is_empty() && !gone.is_empty() {
        // Some may only have changed places.
        let here: rustc_hash::FxHashSet<i32> = new.iter().map(|i| now[*i]).collect();
        let there: rustc_hash::FxHashSet<i32> = gone.iter().copied().collect();
        new.retain(|i| !there.contains(&now[*i]));
        gone.retain(|id| !here.contains(id));
    }
    (new, gone)
}

fn release_textures(textures: &mut Vec<Texture>, combiner: &mut dyn Combiner) {
    let mut released = HashSet::new();
    for t in textures.drain(..) {
        // Several slot instances can refer to the same composite job.
        if released.insert((t.id, t.name.clone())) {
            combiner.release(t);
        }
    }
}

fn equipped_textures(e: &EquippedModels<'_>) -> EquippedTextures {
    let primary = e
        .action
        .as_ref()
        .and_then(|a| a.primary_item.as_ref())
        .or(e.primary.as_ref())
        .map(HeldItem::texture_init);
    let secondary = e
        .action
        .as_ref()
        .and_then(|a| a.secondary_item.as_ref())
        .or(e.secondary.as_ref())
        .map(HeldItem::texture_init);
    let attached = e.attached.iter().map(|a| a.item.texture_init()).collect();
    EquippedTextures {
        primary,
        secondary,
        attached,
    }
}

/// `IsoGameCharacter.postUpdateEquippedTextures`: refresh dirty hand/attached
/// item textures (blood, fluid, tint) in-place via `refresh_texture_init`
/// without rebuilding the character's `ModelSlot` or body composite.
fn refresh_equipped_textures(
    slot: &mut ModelSlot,
    prev: &EquippedTextures,
    next: &EquippedTextures,
    simple_weapon: bool,
) {
    if simple_weapon {
        return;
    }
    if next.primary != prev.primary {
        if let (Some(idx), Some(init)) = (slot.primary_hand, next.primary) {
            if let Some(inst) = slot.instances.get_mut(idx) {
                inst.refresh_texture_init(init);
            }
        }
    }
    if next.secondary != prev.secondary {
        if let (Some(idx), Some(init)) = (slot.secondary_hand, next.secondary) {
            if let Some(inst) = slot.instances.get_mut(idx) {
                inst.refresh_texture_init(init);
            }
        }
    }
    for (idx, init) in slot
        .attached_models
        .iter()
        .copied()
        .zip(next.attached.iter().copied())
    {
        if let Some(inst) = slot.instances.get_mut(idx) {
            if inst.texture_init != Some(init) {
                inst.refresh_texture_init(init);
            }
        }
    }
}

fn equipment_key(
    e: &EquippedModels<'_>,
    scripts: &dyn pz_character_model::model_tree::ModelScripts,
) -> pz_inventory::ModDataResult<String> {
    fn key(
        h: &HeldItem<'_>,
        scripts: &dyn pz_character_model::model_tree::ModelScripts,
    ) -> pz_inventory::ModDataResult<String> {
        Ok(format!(
            "{:?}",
            (
                h.item.id,
                h.try_static_model(scripts)?,
                h.try_static_model_exception(scripts)?,
                h.visual.as_ref(),
                h.replacement_primary_hand(),
                h.replacement_second_hand(),
                h.weapon_part_models()
            )
        ))
    }
    let primary = e.primary.as_ref().map(|h| key(h, scripts)).transpose()?;
    let secondary = e.secondary.as_ref().map(|h| key(h, scripts)).transpose()?;
    let action = e
        .action
        .as_ref()
        .map(|a| -> pz_inventory::ModDataResult<_> {
            Ok((
                a.primary_item
                    .as_ref()
                    .map(|h| key(h, scripts))
                    .transpose()?,
                a.secondary_item
                    .as_ref()
                    .map(|h| key(h, scripts))
                    .transpose()?,
                &a.primary_model,
                &a.secondary_model,
            ))
        })
        .transpose()?;
    let attached = e
        .attached
        .iter()
        .map(|a| Ok((&a.attachment_name, key(&a.item, scripts)?)))
        .collect::<pz_inventory::ModDataResult<Vec<_>>>()?;
    Ok(format!(
        "{:?}",
        (primary, secondary, e.hide_weapon_model, action, attached)
    ))
}

/// Turns an unchanged zombie goes without its clothes being compared.
const LOOK_AGAIN: u8 = 5;
/// The same for one that is not on the screen: it is looked at when it is.
const LOOK_AGAIN_UNSEEN: u8 = 100;

/// What shows at a glance that something happened to a zombie's look: it
/// lost a garment, took something in its hands, was hit.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Glance {
    garments: usize,
    attached: usize,
    hands: (Option<i32>, Option<i32>),
    weapon_hidden: bool,
    acting: bool,
    health: f32,
}

impl Glance {
    fn at(chr: &LuaGameCharacter) -> Glance {
        Glance {
            garments: chr.zombie.item_visuals.len(),
            attached: chr.zombie.attached_items.len(),
            hands: (chr.items.primary_hand_item, chr.items.secondary_hand_item),
            weapon_hidden: chr.vars.hide_weapon_model,
            acting: !chr.character_actions.borrow().is_empty(),
            health: chr.health,
        }
    }
}

/// Whether an empty-handed zombie still looks like its model, without
/// copying its clothes to find out: with a horde this is asked thousands of
/// times a frame and the answer is nearly always yes. `false` only means
/// that [`rebuild_if_changed`] has to compare everything.
fn dressed_the_same(a: &mut Assets, model: &mut CharacterModel, chr: &LuaGameCharacter) -> bool {
    // Garment by garment is half of what animating a zombie costs. Known to
    // be the same, it is not looked at for a few turns, unless something
    // that shows happened to it: a hit does at once, and the blood of
    // another one that splashed it a tenth of a second later at most.
    if model.zombie && model.appearance.is_some() {
        let now = Glance::at(chr);
        if model.look_again > 0 && model.glance == now {
            model.look_again -= 1;
            return true;
        }
        model.glance = now;
        model.look_again = 0;
    }
    let (Some(old), Some(human)) = (&model.appearance, &chr.human_visual) else {
        return false;
    };
    let acting = || chr.character_actions.borrow().first().is_some_and(|x| x.borrow().override_hand_models);
    if !model.zombie
        || !old.empty_handed
        || chr.items.primary_hand_item().is_some()
        || chr.items.secondary_hand_item().is_some()
        || !chr.zombie.attached_items.is_empty()
        || chr.vars.hide_weapon_model != old.hide_weapon_model
        || acting()
    {
        return false;
    }
    let core = pz_lua_api::bind_core::shared_core();
    let core = core.borrow();
    if old.simple_clothing != core.is_option_simple_clothing_textures(true)
        || old.simple_weapon != core.get_option_simple_weapon_textures()
        || old.worn.len() != chr.zombie.item_visuals.len()
    {
        return false;
    }
    let same = old.human == *human
        && old.worn.iter().zip(&chr.zombie.item_visuals).all(|(was, now)| {
            let same_item = match (&was.clothing_item, &a.clothing_item(&now.clothing_item_name)) {
                (Some(was), Some(now)) => Rc::ptr_eq(was, now) || was == now,
                (was, now) => was.is_none() && now.is_none(),
            };
            same_item && was.visual == *now && was.body_location.is_none()
        });
    if same {
        model.look_again = if model.wardrobe.is_seen() { LOOK_AGAIN } else { LOOK_AGAIN_UNSEEN };
    }
    same
}

fn rebuild_if_changed(
    a: &mut Assets,
    model: &mut CharacterModel,
    chr: &mut LuaGameCharacter,
    world_age_days: f32,
    fs: &Rc<RefCell<GameFs>>,
    retired: &mut Vec<Texture>,
) -> Result<(), String> {
    // The original has no model of a zombie that is not on screen.
    if model.zombie && model.slot.is_none() && model.appearance.is_none() && chr.turn.strides > 0.0 {
        return Ok(());
    }
    if dressed_the_same(a, model, chr) {
        return Ok(());
    }
    let mut hv = chr
        .human_visual
        .clone()
        .ok_or("character has no HumanVisual")?;
    let env = pz_lua_api::bind_items::item_env();
    let item_assets = env.context().assets();
    let visuals = if model.zombie {
        chr.zombie
            .item_visuals
            .iter()
            .map(|v| ResolvedItemVisual {
                visual: v.clone(),
                clothing_item: a.clothing_item(&v.clothing_item_name),
                body_location: None,
            })
            .collect()
    } else {
        let mut visuals = Vec::new();
        for id in chr.items.worn_ids() {
            let Some(item) = chr.items.item(id) else {
                continue;
            };
            let Some(assets) = item_assets else {
                return Err("worn-item visual assets are unavailable".into());
            };
            let loc = chr.items.worn_location(id);
            pz_inventory::moddata::prepare_clothing_mod_data_ref(&item)
                .map_err(|error| error.to_string())?;
            let mut item_body = item
                .try_borrow_mut()
                .map_err(|_| "worn item visual body is already borrowed")?;
            if let Some(v) = ResolvedItemVisual::try_from_item(
                &mut item_body,
                assets,
                chr,
                env.visual_rng(),
                loc,
            )
            .map_err(|error| error.to_string())?
            {
                visuals.push(v);
            };
        }
        visuals
    };
    let primary = chr.items.primary_hand_item();
    let secondary = chr.items.secondary_hand_item();
    let action = chr.character_actions.borrow().first().and_then(|a| {
        let a = a.borrow();
        a.override_hand_models.then(|| {
            (
                a.primary_item.clone(),
                a.secondary_item.clone(),
                a.primary_model.clone(),
                a.secondary_model.clone(),
            )
        })
    });
    // Publish actual lazy ModData slots before any item guard. Held table
    // bodies remain explicit errors in the subsequent model/cache queries.
    for item in [
        primary.as_ref(),
        secondary.as_ref(),
        action.as_ref().and_then(|a| a.0.as_ref()),
        action.as_ref().and_then(|a| a.1.as_ref()),
    ]
    .into_iter()
    .flatten()
    {
        pz_inventory::moddata::prepare_static_model_mod_data_ref(item)
            .map_err(|error| error.to_string())?;
    }
    let action_primary = action
        .as_ref()
        .and_then(|a| a.0.as_ref())
        .map(|i| {
            i.try_borrow()
                .map_err(|_| "action primary item body is already borrowed")
        })
        .transpose()?;
    let action_secondary = action
        .as_ref()
        .and_then(|a| a.1.as_ref())
        .map(|i| {
            i.try_borrow()
                .map_err(|_| "action secondary item body is already borrowed")
        })
        .transpose()?;
    let pb = primary
        .as_ref()
        .map(|i| {
            i.try_borrow()
                .map_err(|_| "primary item body is already borrowed")
        })
        .transpose()?;
    let sb = secondary
        .as_ref()
        .map(|i| {
            i.try_borrow()
                .map_err(|_| "secondary item body is already borrowed")
        })
        .transpose()?;
    let held = |i| {
        let mut h = HeldItem::new(i);
        if let Some(assets) = item_assets {
            h = h.with_replacement_assets(assets);
        }
        if let Some(entity) = env.entity() {
            h = h.with_fluid(entity);
        }
        h
    };
    let chars = pz_lua_api::bind_characters::shared_characters();
    let (group, attached_group, hair_colors) = {
        let mut c = chars
            .try_borrow_mut()
            .map_err(|_| "body-location registry is already borrowed")?;
        let group = c
            .body_locations
            .get_group("Human")
            .map_err(|e| e.to_string())?;
        let attached = c
            .attached_locations
            .get_group(Some("Human"))
            .map_err(|e| e.to_string())?;
        let colors: Vec<[f32; 3]> = c
            .survivor_desc
            .hair_common_colors
            .iter()
            .map(|c| c.rgb())
            .collect();
        (group, attached, colors)
    };
    let mut equipped = EquippedModels {
        primary: pb.as_deref().map(held),
        secondary: sb.as_deref().map(held),
        hide_weapon_model: chr.vars.hide_weapon_model,
        action: action.as_ref().map(|a| ActionHandModels {
            primary_item: action_primary.as_deref().map(held),
            secondary_item: action_secondary.as_deref().map(held),
            primary_model: a.2.clone(),
            secondary_model: a.3.clone(),
        }),
        ..Default::default()
    };
    for (location, item) in &chr.zombie.attached_items {
        equipped.attached.push(AttachedModel {
            attachment_name: attached_group
                .borrow()
                .location(Some(location))
                .and_then(|l| l.borrow().attachment_name().map(str::to_string)),
            item: held(item),
        });
    }
    let sm = pz_lua_api::bind_registry::shared_script_manager();
    let (simple_clothing, simple_weapon) = {
        let core = pz_lua_api::bind_core::shared_core();
        let c = core.borrow();
        (
            c.is_option_simple_clothing_textures(model.zombie),
            c.get_option_simple_weapon_textures(),
        )
    };
    equipped.simple_weapon_textures = simple_weapon;
    let mut appearance = Appearance {
        human: hv.clone(),
        worn: visuals,
        equipment: equipment_key(&equipped, &*sm).map_err(|error| error.to_string())?,
        empty_handed: equipped.primary.is_none()
            && equipped.secondary.is_none()
            && equipped.action.is_none()
            && equipped.attached.is_empty(),
        hide_weapon_model: equipped.hide_weapon_model,
        simple_clothing,
        simple_weapon,
    };
    let textures = equipped_textures(&equipped);
    if model.appearance.as_ref() == Some(&appearance) {
        if model.equipped_textures != textures {
            if let Some(slot) = model.slot.as_mut() {
                refresh_equipped_textures(slot, &model.equipped_textures, &textures, simple_weapon);
            }
            model.equipped_textures = textures;
        }
        if model.zombie {
            model.look_again = LOOK_AGAIN;
        }
        return Ok(());
    }
    let body_visuals: Vec<ResolvedItemVisual> = hv
        .body_visuals
        .iter()
        .map(|v| ResolvedItemVisual {
            visual: v.clone(),
            clothing_item: a.clothing_item(&v.clothing_item_name),
            body_location: None,
        })
        .collect();
    let human = HumanModel::resolve(
        &mut hv,
        model.female,
        model.zombie,
        model.skeleton,
        &a.pop.styles(&hair_colors, world_age_days),
        &body_visuals,
    );
    let bone_index = |n: &str| model.player.skinning_bone_index(n, -1);
    let mut slot = ModelSlot::try_build(&CharacterModelInput {
        human: &human,
        item_visuals: &appearance.worn,
        equipped: &equipped,
        body_locations: &group.borrow(),
        hair_styles: a.pop.hair_styles.as_ref(),
        beard_styles: a.pop.beard_styles.as_ref(),
        scripts: &*sm,
        body_model_script: None,
        bone_index: &bone_index,
    })
    .map_err(|error| error.to_string())?;
    let fs = fs.borrow();
    let decals = |name: &str| {
        a.pop
            .clothing_decals
            .as_ref()
            .and_then(|d| d.get_decal(&fs, name))
    };
    let jobs = create_textures(
        &mut slot,
        &TextureCreatorInput {
            human: &human,
            item_visuals: &appearance.worn,
            body_locations: &group.borrow(),
            decals: &decals,
            simple_clothing_textures: simple_clothing,
        },
    );
    appearance.human = hv.clone();
    // Lazy skin/hair selections belong to the live visual, so subsequent
    // frames and saving see them, and no new OutfitRNG draw repeats.
    chr.human_visual = Some(hv);
    if let Some(old) = model.slot.replace(slot) {
        retire_slot(old, retired);
    }
    model.appearance = Some(appearance);
    model.equipped_textures = textures;
    model.wardrobe.change(jobs.jobs);
    Ok(())
}

#[cfg(test)]
mod mod_data_tests {
    use super::*;
    use pz_kahlua::Value;
    #[test]
    fn equipment_cache_key_reads_actual_table_changes_and_propagates_held_body_fault() {
        let mut template = pz_inventory::ItemTemplate::new(
            pz_inventory::ItemClass::Normal,
            "Base",
            "LiveEquipmentKey",
        );
        template.static_model = Some("Base.First".into());
        let actual = pz_inventory::shared::try_new_item(pz_inventory::InventoryItem::create(
            Rc::new(template),
            1,
        ))
        .unwrap();
        let table = pz_inventory::moddata::get_mod_data_ref(&actual).unwrap();
        let scripts: HashMap<String, pz_character_model::data::ModelScriptRef> = HashMap::new();
        let key = || {
            let body = actual.borrow();
            equipment_key(
                &EquippedModels {
                    primary: Some(HeldItem::new(&body)),
                    ..Default::default()
                },
                &scripts,
            )
        };
        let first = key().unwrap();
        pz_inventory::moddata::set_mod_data_value_ref(
            &actual,
            "staticModel",
            Some(Value::str("Base.Second")),
        )
        .unwrap();
        let second = key().unwrap();
        assert_ne!(first, second);
        let guard = table.try_borrow_body_mut().unwrap();
        assert!(matches!(
            key(),
            Err(pz_inventory::ModDataError::Borrowed(_))
        ));
        drop(guard);
        assert_eq!(key().unwrap(), second);
    }

    #[test]
    fn equipped_blood_change_refreshes_texture_init_without_changing_structural_key() {
        let mut template = pz_inventory::ItemTemplate::new(
            pz_inventory::ItemClass::Weapon,
            "Base",
            "BloodyAxe",
        );
        template.static_model = Some("Base.Axe".into());
        let item = pz_inventory::shared::try_new_item(pz_inventory::InventoryItem::create(
            Rc::new(template),
            1,
        ))
        .unwrap();
        let scripts: HashMap<String, pz_character_model::data::ModelScriptRef> = HashMap::new();
        let (key_clean, tex_clean) = {
            let body = item.borrow();
            let eq = EquippedModels {
                primary: Some(HeldItem::new(&body)),
                ..Default::default()
            };
            (equipment_key(&eq, &scripts).unwrap(), equipped_textures(&eq))
        };
        if let pz_inventory::item::ItemKind::Weapon(w) = &mut item.borrow_mut().kind {
            w.blood_level = 0.75;
        }
        let (key_bloody, tex_bloody) = {
            let body = item.borrow();
            let eq = EquippedModels {
                primary: Some(HeldItem::new(&body)),
                ..Default::default()
            };
            (equipment_key(&eq, &scripts).unwrap(), equipped_textures(&eq))
        };
        assert_eq!(key_clean, key_bloody);
        assert_ne!(tex_clean, tex_bloody);
        assert_eq!(tex_bloody.primary.unwrap().blood_level, 0.75);
    }
}

#[cfg(test)]
mod list_tests {
    use super::differences;

    #[test]
    fn differences_are_those_of_two_sets() {
        let mut rand = 7u32;
        let mut next = |n: usize| {
            rand = rand.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (rand >> 16) as usize % n
        };
        let mut before: Vec<i32> = Vec::new();
        for round in 0..200 {
            let mut now = before.clone();
            // Some leave, some change places, some come: a few or half.
            let most = if round % 10 == 9 { now.len() / 2 + 1 } else { 4 };
            for _ in 0..next(most) {
                if !now.is_empty() {
                    now.remove(next(now.len()));
                }
            }
            if round % 7 == 3 && !now.is_empty() {
                let one = now.remove(next(now.len()));
                now.insert(next(now.len() + 1), one);
            }
            (0..next(most + 2)).for_each(|n| now.push(round * 1000 + n as i32));
            let (new, mut gone) = differences(&before, &now);
            let is_new = (0..now.len()).filter(|i| !before.contains(&now[*i]));
            assert!(new.into_iter().eq(is_new), "{round}");
            let mut left: Vec<i32> = before.iter().copied().filter(|id| !now.contains(id)).collect();
            gone.sort_unstable();
            left.sort_unstable();
            assert_eq!(gone, left, "{round}");
            before = now;
        }
    }
}
