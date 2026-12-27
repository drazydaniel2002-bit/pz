//! A synthetic horde: how much each phase of a frame costs with hundreds or
//! thousands of real zombies, and a fingerprint of what they did, so that an
//! optimisation can be shown to change nothing.
//!
//! No game files: a flat world, a 60-bone skeleton with a walk clip and a
//! small action group with the original's state names. Run the measurements
//! with
//! `cargo test --release -p pz-engine horde -- --ignored --nocapture`.

use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use pz_characters::character::state::action::ActionGroup;
use pz_characters::character::CharacterKind;
use pz_core::core::Core;
use pz_core::game_time::GameTime;
use pz_lua_api::bind_character_sim::LuaGameCharacter;
use pz_lua_api::bind_world::square_queries::{install_square_light, SquareLighting};
use pz_lua_api::bind_world::with_world;
use pz_lua_api::LuaManager;
use pz_world::meta_grid::IsoMetaGrid;
use pz_world::{IsoCell, IsoChunk, IsoGridSquare, IsoObject, ObjectKind};

use crate::iso_world::IsoWorld;
use crate::sim::FrameSim;

const BONES: usize = 60;
const CHUNKS: i32 = 20;
pub(crate) const CENTRE: f32 = CHUNKS as f32 * 4.0;

const TRAITS: &str = "AGORAPHOBIC ALL_THUMBS ASTHMATIC AXEMAN BRAVE BURGLAR CLAUSTROPHOBIC CLUMSY CONSPICUOUS \
    COWARDLY CRAFTY DEAF DESENSITIZED DEXTROUS EAGLE_EYED EMACIATED FAST_HEALER FAST_LEARNER \
    GRACEFUL HARD_OF_HEARING HEARTY_APPETITE HEMOPHOBIC HIGH_THIRST INCONSPICUOUS INSOMNIAC \
    INVENTIVE INVENTIVE_PROF IRON_GUT JOGGER KEEN_HEARING LIGHT_EATER LOW_THIRST MARKSMAN \
    NEEDS_LESS_SLEEP NEEDS_MORE_SLEEP NIGHT_OWL OBESE OUTDOORSMAN OVERWEIGHT PACIFIST \
    PRONE_TO_ILLNESS RESILIENT SHORT_SIGHTED SLOW_HEALER SLOW_LEARNER SMOKER STRONG \
    THICK_SKINNED THIN_SKINNED UNDERWEIGHT VERY_UNDERWEIGHT WEAK WEAK_STOMACH WEIGHT_GAIN \
    WEIGHT_LOSS";

const STATS: &str = "ANGER BOREDOM DISCOMFORT ENDURANCE FATIGUE FITNESS FOOD_SICKNESS HUNGER IDLENESS \
    INTOXICATION MORALE NICOTINE_WITHDRAWAL PAIN PANIC SANITY SICKNESS STRESS TEMPERATURE \
    THIRST UNHAPPINESS WETNESS ZOMBIE_FEVER ZOMBIE_INFECTION POISON";

const MOODLES: &str = "BORED UNHAPPY SICK WET INJURED DRUNK HAS_A_COLD HUNGRY THIRST ANGRY BLEEDING CANT_SPRINT \
    UNCOMFORTABLE NOXIOUS_SMELL WINDCHILL PEACH_FACE PANIC TIRED ENDURANCE STRESS PAIN DEAD ZOMBIE FOOD_EATEN HYPOTHERMIA HYPERTHERMIA \
    HEAVY_LOAD";

const METABOLICS: &str = "Default DefaultExercise Walking2kmh Walking5kmh Running10kmh Running15kmh LightWork \
    MediumWork HeavyWork UsingTools Fitness FitnessHeavy MAX";
const BODY_PARTS: &str = "Hand_L Hand_R ForeArm_L ForeArm_R UpperArm_L UpperArm_R Torso_Upper Torso_Lower \
    Head Neck Groin UpperLeg_L UpperLeg_R LowerLeg_L LowerLeg_R Foot_L Foot_R MAX";
pub(crate) const FLAGS: &str = "collideW collideN exterior NoWallLighting doorW doorN transparentW transparentN cutW \
    cutN solid invisible HoppableN HoppableW canPathW canPathN blocksight ForceAmbient \
    WallSE FloorHeightOneThird FloorHeightTwoThirds CantClimb open windowW windowN WindowW \
    WindowN diamondFloor transparentFloor solidfloor hidewalls container WallOverlay \
    attachedSE attachedW attachedN attachedE attachedS FloorOverlay vegitation NeverCutaway \
    HasLightOnSprite EntityScript water solidtrans blueprint BlockRain trans noStart \
    forceRender burntOut TallHoppableN TallHoppableW makeWindowInvincible smoke climbSheetW \
    climbSheetN climbSheetE climbSheetS climbSheetTopW climbSheetTopN climbSheetTopE \
    climbSheetTopS WallN WallW WallNTrans WallWTrans DoorWallW DoorWallN isEave";
pub(crate) const OBJECT_TYPES: &str = "normal tree wall doorN doorW windowFN windowFW isMoveAbleObject lightswitch curtainN \
    curtainS curtainE curtainW jukebox radio doorFrN doorFrW stairsTN stairsMN stairsBN \
    stairsTW stairsMW stairsBW WestRoofB WestRoofM WestRoofT";

static NEXT: AtomicUsize = AtomicUsize::new(0);

pub(crate) struct Horde {
    pub(crate) dir: PathBuf,
    old_core: Rc<RefCell<Core>>,
    old_time: Rc<RefCell<GameTime>>,
    old_world: pz_lua_api::bind_world::WorldState,
    pub(crate) world: IsoWorld,
    pub(crate) lua: LuaManager,
}

/// Time spent per phase, summed over the measured frames.
#[derive(Default)]
pub(crate) struct Phases {
    update: Duration,
    postupdate: Duration,
    /// The live animals' update and postupdate.
    pub(crate) animals: Duration,
    models: Duration,
    paths: Duration,
    draw: Duration,
    draws: usize,
}

/// The registries a character's update reads (the original's field names;
/// ids, ranges and thresholds are made up).
fn install_registries() {
    use pz_scripts::objects::items::{CharacterTrait, MoodleType};
    use pz_scripts::registry::builtin::{
        BodyPartDecl, BuiltinTables, CharacterStatDecl, MoodleStatDecl, PerkDecl, PerkInit,
    };
    let sm = pz_scripts::ScriptManager::new();
    let constant = |registry: &str, field: &str, id: &str| {
        sm.statics.items.borrow_mut().constants.insert(registry, field, id);
    };
    for f in TRAITS.split_whitespace() {
        let id = format!("t:trait_{}", f.to_lowercase());
        CharacterTrait::register(&sm, &id).unwrap();
        constant("character_trait", f, &id);
    }
    for f in MOODLES.split_whitespace() {
        let id = format!("t:moodle_{}", f.to_lowercase());
        MoodleType::register(&sm, &id).unwrap();
        constant("moodle_type", f, &id);
    }
    let mut t = BuiltinTables::default();
    for f in STATS.split_whitespace() {
        let (minimum, maximum, default) = match f {
            "ENDURANCE" | "MORALE" | "SANITY" => (0.0, 1.0, 1.0),
            "FITNESS" => (-1.0, 1.0, 0.0),
            "TEMPERATURE" => (20.0, 40.0, 37.0),
            "PANIC" | "PAIN" | "POISON" => (0.0, 100.0, 0.0),
            _ => (0.0, 1.0, 0.0),
        };
        t.character_stats.push(CharacterStatDecl { field: f.into(), id: f.to_lowercase(), minimum, maximum, default });
        t.ordered_stats.push(f.into());
    }
    t.moodle_stats = MOODLES
        .split_whitespace()
        .map(|f| MoodleStatDecl { field: f.into(), moodle_type: f.into(), thresholds: [0.0, 200.0, 300.0, 400.0, 500.0] })
        .collect();
    t.level_up_levels = vec![10, 20, 40];
    t.cheat_types = ["GOD_MODE", "UNLIMITED_ENDURANCE", "INVISIBLE", "ZOMBIES_DONT_ATTACK"].map(String::from).into();
    for f in ["None", "Fitness", "Strength", "Sprinting", "Lightfoot", "Nimble", "Sneak", "Axe", "Maintenance", "MAX"] {
        t.perks.push(PerkDecl { field: f.into(), id: f.into(), parent: None });
        t.perk_ids.push(f.into());
        if f == "None" {
            t.perk_init.push(PerkInit::SetParent { perk: f.into(), parent: f.into() });
        } else if f != "MAX" {
            t.perk_init.push(PerkInit::AddPerk {
                perk: f.into(),
                translation: f.into(),
                parent: None,
                xp: [10, 20, 30, 40, 50, 60, 70, 80, 90, 100],
                passiv: false,
            });
        }
    }
    t.body_parts = BODY_PARTS
        .split_whitespace()
        .map(|f| BodyPartDecl { field: f.into(), name: f.to_lowercase(), skin_surface: 0.1, dist_to_core: 0.2, ..Default::default() })
        .collect();
    t.metabolics = METABOLICS.split_whitespace().map(|m| (m.to_string(), 2.0)).collect();
    let mut chars = pz_characters::Characters {
        perks: pz_characters::PerkFactory::from_tables(&t).unwrap(),
        ..Default::default()
    };
    chars.perks.init(&t, &|k| k.to_string()).unwrap();
    chars.sim = pz_characters::character::SimStatics::from_tables(&t).unwrap();
    *sm.builtin_tables.borrow_mut() = t;
    pz_lua_api::bind_registry::install_script_manager(Rc::new(sm));
    pz_lua_api::bind_characters::install_characters(Rc::new(RefCell::new(chars)));
}

pub(crate) fn skinning() -> pz_model::SkinningData {
    let mut ident = [[0.0f32; 4]; 4];
    for (i, row) in ident.iter_mut().enumerate() {
        row[i] = 1.0;
    }
    let mut sd = pz_model::SkinningData {
        bind_pose: vec![ident; BONES],
        inverse_bind_pose: vec![ident; BONES],
        bone_offset: vec![ident; BONES],
        // Chains of ten off the pelvis, about the depth of a body's limbs.
        skeleton_hierarchy: (0..BONES as i32)
            .map(|b| match b {
                0 => -1,
                1 => 0,
                b if b % 10 == 2 => 1,
                b => b - 1,
            })
            .collect(),
        ..Default::default()
    };
    let names = ["Dummy01", "Bip01", "Bip01_Spine", "Bip01_Spine1", "Bip01_Neck", "Bip01_Head"];
    for b in 0..BONES {
        let name = names.get(b).map_or_else(|| format!("Bone_{b}"), |n| n.to_string());
        sd.bone_indices.insert(name, b as i32);
    }
    for (clip, step) in [("Walk", 1.0f32), ("Idle", 0.0)] {
        let mut keyframes = Vec::new();
        for bone in 0..BONES {
            for k in 0..=30 {
                let time = k as f32 / 30.0;
                let half = 0.2 * (time * std::f32::consts::TAU + bone as f32).sin();
                keyframes.push(pz_model::Keyframe {
                    bone: bone as i32,
                    bone_name: String::new(),
                    time,
                    position: if bone == 1 { [0.0, 0.0, -step * time] } else { [0.0, 0.1, 0.0] },
                    rotation: pz_model::Quat { x: half.sin(), y: 0.0, z: 0.0, w: half.cos() },
                    scale: [1.0; 3],
                });
            }
        }
        sd.animation_clips.insert(
            clip.into(),
            pz_model::AnimationClip {
                name: clip.into(),
                duration: 1.0,
                keep_last_frame: true,
                is_ragdoll: false,
                keyframes,
            },
        );
    }
    sd
}

fn anim_set(name: &str) -> pz_anim::AnimationSet {
    let states = [
        ("idle", "Idle"),
        ("walktoward", "Walk"),
        ("walktoward-network", "Walk"),
        ("pathfind", "Walk"),
        ("lunge", "Walk"),
        ("attack", "Idle"),
        ("turnalerted", "Idle"),
    ];
    anim_set_of(name, &states)
}

/// One node for each state, with its clip of [`skinning`].
pub(crate) fn anim_set_of(name: &str, states: &[(&str, &str)]) -> pz_anim::AnimationSet {
    let mut set = pz_anim::AnimationSet { name: name.into(), ..Default::default() };
    for &(state, clip) in states {
        let mut s = pz_anim::AnimState::new(state);
        let xml = pz_anim::xml::parse(&format!(
            "<animNode><m_Name>{state}</m_Name><m_AnimName>{clip}</m_AnimName>\
             <m_Looped>true</m_Looped><m_BlendTime>0.2</m_BlendTime>\
             <m_DeferredBoneName>Bip01</m_DeferredBoneName><m_useDeferredMovement>true</m_useDeferredMovement>\
             <m_Events><m_EventName>Footstep</m_EventName><m_TimePc>0.5</m_TimePc></m_Events></animNode>"
        ))
        .unwrap();
        s.add_node(pz_anim::AnimNode::from_element(&xml));
        set.add_state(s);
    }
    set
}

fn action_group() -> ActionGroup {
    fn to(state: &str, conditions: &str) -> String {
        format!("<transition><transitionTo>{state}</transitionTo><conditions>{conditions}</conditions></transition>")
    }
    let t = |v: &str| format!("<isTrue>{v}</isTrue>");
    let f = |v: &str| format!("<isFalse>{v}</isFalse>");
    let attack = to("attack", &t("battack"));
    let lunge = to("lunge", &(t("blunge") + &f("battack")));
    let path = to("pathfind", &t("bpathfind"));
    let walk = to("walktoward", &(t("bmoving") + &f("bpathfind")));
    let idle = to("idle", &(f("bmoving") + &f("bpathfind") + &f("blunge")));
    let calm = to("idle", &f("battack"));
    ActionGroup::from_xml(
        "zombie",
        Some("<actiongroup><initial>idle</initial></actiongroup>"),
        &[
            ("idle", &[("a.xml", &attack), ("l.xml", &lunge), ("p.xml", &path), ("w.xml", &walk)]),
            ("walktoward", &[("a.xml", &attack), ("l.xml", &lunge), ("p.xml", &path), ("i.xml", &idle)]),
            ("pathfind", &[("a.xml", &attack), ("l.xml", &lunge), ("w.xml", &walk), ("i.xml", &idle)]),
            ("lunge", &[("a.xml", &attack), ("i.xml", &idle)]),
            ("attack", &[("i.xml", &calm)]),
        ],
    )
}

fn flat_cell(sprites: &pz_world::IsoSpriteManager, meta: &IsoMetaGrid) -> IsoCell {
    let mut cell = IsoCell::default();
    let floor = sprites.named_map.get("floor").copied();
    for wy in 0..CHUNKS {
        for wx in 0..CHUNKS {
            let mut chunk = IsoChunk::new(wx, wy);
            for y in 0..8 {
                for x in 0..8 {
                    let mut sq = IsoGridSquare::new(wx * 8 + x, wy * 8 + y, 0);
                    let id = sq.new_object_id();
                    sq.objects.push(pz_world::ObjectSlot::new(IsoObject::new(id, ObjectKind::Object, floor)));
                    sq.recalc_properties(sprites);
                    chunk.set_square(x, y, 0, Some(sq.into()));
                }
            }
            cell.chunks.insert((wx, wy), chunk);
        }
    }
    for y in 0..CHUNKS * 8 {
        for x in 0..CHUNKS * 8 {
            cell.recalc_all_with_neighbours(x, y, 0, meta, sprites);
        }
    }
    cell
}

impl Horde {
    /// `count` zombies around one player in the middle of the flat world,
    /// from two squares away to the edge; the nearest half see the player.
    pub(crate) fn new(count: usize) -> Self {
        let dir = std::env::temp_dir().join(format!(
            "pz-engine-horde-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(dir.join("media")).unwrap();
        pz_core::random::set_seed(42);
        let old_core = pz_lua_api::bind_core::shared_core();
        let old_time = pz_lua_api::bind_climate::shared_game_time();
        let old_world = with_world(std::mem::take);
        let mut core = Core::default();
        core.set_no_save(true);
        pz_lua_api::bind_core::install_core(Rc::new(RefCell::new(core)));
        let mut time = GameTime::default();
        time.climate.set_view_distance(40.0);
        time.climate.set_day_light_strength(1.0);
        time.climate.set_ambient(1.0);
        pz_lua_api::bind_climate::install_game_time(Rc::new(RefCell::new(time)));
        pz_lua_api::bind_players::reset();
        let words = |s: &str| s.split_whitespace().map(String::from).collect::<Vec<_>>();
        let tables = pz_world::SpriteTables::new(words(FLAGS), words(OBJECT_TYPES), words("North West")).unwrap();
        let mut manager = pz_world::IsoSpriteManager::new(tables);
        let mut names = pz_world::sprite::PropertyValueMap::default();
        for name in ["WindowN", "WindowW", "DoorWallN", "DoorWallW", "WallSE", "tree", "lightR", "lightG", "lightB", "ItemHeight", "Surface", "Bush", "forceLocked"] {
            names.entry(name);
        }
        names.entry("solidfloor").push(String::new());
        for (name, value) in [("CarSlowFactor", "8"), ("HitByCar", ""), ("MinimumCarSpeedDmg", "20")] {
            names.entry(name).push(value.into());
        }
        manager.generate_alias_map(names, &[]).unwrap();
        let floor = manager.add_sprite("floor", 500);
        let (tables, alias) = (manager.tables.clone(), manager.alias.clone());
        manager.sprites[floor].name = Some("floor".into());
        manager.sprites[floor].properties.set(&tables, &alias, "solidfloor", "", true);
        let meta = IsoMetaGrid::with_bounds(0, 0, 1, 1);
        pz_lua_api::bind_world::set_cell(Some(flat_cell(&manager, &meta)));
        pz_lua_api::bind_world::set_meta_grid(Some(meta));
        install_square_light(Some(Box::new(|_, x, y, _| {
            let (dx, dy) = (x as f32 - CENTRE, y as f32 - CENTRE);
            let seen = dx * dx + dy * dy < 40.0 * 40.0;
            Some(SquareLighting { light_level: 1.0, mean: 1.0, vis: if seen { 7 } else { 0 } })
        })));
        let fs = Rc::new(RefCell::new(pz_fs::GameFs::new(&dir)));
        fs.borrow_mut().set_cache_dir(&dir);
        let lua = LuaManager::init(fs.clone()).unwrap();
        install_registries();
        let mut world = IsoWorld::new(&dir, &dir, dir.clone());
        world.sprites = Some(Rc::new(RefCell::new(manager)));
        world.pathfind = Some(pz_pathfind::host::PathHost::new(
            pz_pathfind::service::PathfindService::new(0, 0, 1, 1, false),
        ));
        world.action_groups.insert(action_group());
        for c in 0..5 {
            let items = dir.join("media/clothing/clothingItems");
            std::fs::create_dir_all(&items).unwrap();
            let model = format!("<m_MaleModel>Skinned/Clothes_{c}</m_MaleModel><m_FemaleModel>Skinned/Clothes_{c}</m_FemaleModel>");
            std::fs::write(
                items.join(format!("Clothes_{c}.xml")),
                format!("<clothingItem>{model}<textureChoices>Clothes_{c}</textureChoices></clothingItem>"),
            )
            .unwrap();
        }
        let mut models = crate::world_models::WorldModels::new(&dir, fs, pz_lua_api::bind_render::textures());
        // The body and the clothes have the same bones, as in the game.
        let clothes = mesh();
        for set in ["zombie", "player"] {
            models.test_assets().insert_test_body(anim_set(set), skinning(), clothes.clone());
        }
        for c in 0..5 {
            models.test_assets().insert_test_mesh(&format!("skinned/clothes_{c}"), clothes.clone());
        }
        world.models = Some(models);

        let sm = pz_lua_api::bind_registry::shared_script_manager();
        let mut player = LuaGameCharacter::new(&sm, CharacterKind::Player);
        player.id = 1;
        {
            let chars = pz_lua_api::bind_characters::shared_characters();
            let group = chars.borrow_mut().body_locations.get_group("Human").unwrap();
            player.init_worn_items(&sm, group);
        }
        place(&mut player, CENTRE, CENTRE);
        player.human_visual = Some(pz_inventory::visual::HumanVisual::new(18));
        pz_lua_api::bind_players::set_player(0, Some(Rc::new(RefCell::new(player))));
        for i in 0..count {
            // A sunflower spiral: even density, the same for a given count.
            let r = 2.0 + (CENTRE - 6.0) * ((i as f32 + 0.5) / count as f32).sqrt();
            let a = i as f32 * 2.399_963;
            let mut z = LuaGameCharacter::new(&sm, CharacterKind::Zombie);
            z.id = 100 + i as i32;
            z.health = 2.0;
            z.zombie.persistent_outfit_init = true;
            z.zombie.dress_in_random_outfit = false;
            z.zombie.walk_type = Some("1".into());
            (z.zombie.memory, z.zombie.strength, z.zombie.cognition) = (1250, 3, 3);
            (z.zombie.sight, z.zombie.hearing, z.zombie.speed_type) = (2, 2, 2);
            z.zombie.width = 0.3;
            z.vars.time_since_seen_flesh = 0.0;
            z.human_visual = Some(pz_inventory::visual::HumanVisual::new(18));
            z.zombie.item_visuals = (0..5)
                .map(|c| {
                    let mut v = pz_inventory::visual::ItemVisual::new(&format!("Base.Clothes_{c}"));
                    v.clothing_item_name = format!("Clothes_{c}");
                    v
                })
                .collect();
            place(&mut z, CENTRE + r * a.cos(), CENTRE + r * a.sin());
            z.set_forward_direction(-a.cos(), -a.sin());
            if r < 40.0 {
                // It saw the player a moment ago and goes for them.
                z.zombie.spotted_last = Some(1);
                z.zombie.bonus_spot_time = 720.0;
            }
            world.zombies.push(Box::new(z));
        }
        world.next_object_id = 100 + count as i32;
        Horde { dir, old_core, old_time, old_world, world, lua }
    }

    pub(crate) fn frame(&mut self, phases: &mut Phases) {
        let sim = FrameSim::capture();
        let t = Instant::now();
        self.world.update_characters(&mut self.lua, &sim).unwrap();
        phases.update += t.elapsed();
        let t = Instant::now();
        self.world.update_animals(&mut self.lua, &sim).unwrap();
        phases.animals += t.elapsed();
        let t = Instant::now();
        self.world.postupdate_characters(&mut self.lua, &sim).unwrap();
        phases.postupdate += t.elapsed();
        let t = Instant::now();
        self.world.postupdate_animals(&mut self.lua, &sim).unwrap();
        phases.animals += t.elapsed();
        let t = Instant::now();
        self.world.update_models(&mut self.lua, &sim).unwrap();
        phases.models += t.elapsed();
        let t = Instant::now();
        self.world.update_pathfinding();
        phases.paths += t.elapsed();
    }

    /// The world renderer's part of a character, for all of them.
    fn draw(&mut self, phases: &mut Phases) {
        let cam = pz_iso_render::Camera {
            off_x: 0,
            off_y: 0,
            zoom: 1.0,
            x: CENTRE,
            y: CENTRE,
            z: 0.0,
            fix_jiggly_x: 0.0,
            fix_jiggly_y: 0.0,
            fix_jiggly_square_x: 0.0,
            fix_jiggly_square_y: 0.0,
            aside: [0.0; 2],
        };
        let camera = pz_iso_render::models::ModelCamera::new(&cam, 1920.0 * 2.0, 1080.0 * 2.0);
        let models = self.world.models.as_mut().unwrap();
        models.skip_test_textures();
        let t = Instant::now();
        models.pose_characters(&self.world.zombies.iter().map(|z| z.id).collect());
        for z in &self.world.zombies {
            let lighting = pz_character_model::lights::LightContext {
                x: z.vars.x,
                y: z.vars.y,
                z: z.vars.z,
                result_lights: Vec::new(),
                target_ambient: [1.0; 3],
                outside: true,
                in_room: false,
                room_light_ids: Vec::new(),
                player_index: None,
                torch_strength: 0.0,
                forward: [z.vars.forward_x, z.vars.forward_y],
                multiplier: 1.0,
            };
            let view = crate::world_models::CharacterView {
                camera: &camera,
                camera_index: 0,
                lighting: &lighting,
                alpha: 1.0,
                hidden: false,
                height_above_floor: 0.0,
                tick: 0,
                thirty_fps_multiplier: 1.0,
            };
            phases.draws += models.render_character(z, &view).map_or(0, |o| o.draws.len());
        }
        phases.draw += t.elapsed();
    }

    /// The option "tiered zombie updates".
    fn tiered(self, on: bool) -> Self {
        pz_lua_api::bind_core::shared_core().borrow_mut().set_option_tiered_zombie_updates(on);
        self
    }

    /// Every zombie's bones at the last update, as drawing them needs.
    fn pose(&mut self) {
        let models = self.world.models.as_mut().unwrap();
        for z in &self.world.zombies {
            models.animation_mut(z.id).unwrap().0.ensure_pose();
        }
    }

    /// What every zombie did: place, facing, state, target and, with
    /// `poses`, its bones (after [`Self::pose`]).
    fn fingerprint(&self, poses: bool) -> u64 {
        use std::hash::{Hash, Hasher};
        #[allow(deprecated)]
        let mut h = std::hash::SipHasher::new();
        for z in &self.world.zombies {
            z.id.hash(&mut h);
            for f in [z.vars.x, z.vars.y, z.vars.z, z.vars.forward_x, z.vars.forward_y, z.health] {
                f.to_bits().hash(&mut h);
            }
            z.vars.target.hash(&mut h);
            z.current_state_name().hash(&mut h);
            if let Some((p, _)) = self.world.models.as_ref().and_then(|m| m.animation(z.id)).filter(|_| poses) {
                for m in p.model_transforms() {
                    for v in [m.m00, m.m01, m.m02, m.m10, m.m11, m.m12, m.m20, m.m21, m.m22, m.m30, m.m31, m.m32] {
                        v.to_bits().hash(&mut h);
                    }
                }
            }
        }
        if let Some(p) = pz_lua_api::bind_players::player(0) {
            let p = p.borrow();
            p.player.last_spotted.hash(&mut h);
            p.player.spotted_list.hash(&mut h);
            p.is_visible_to_player.hash(&mut h);
            (p.stats.num_visible_zombies, p.stats.num_chasing_zombies, p.health.to_bits()).hash(&mut h);
        }
        h.finish()
    }

    fn states(&self) -> std::collections::BTreeMap<String, usize> {
        let mut out = std::collections::BTreeMap::new();
        for z in &self.world.zombies {
            *out.entry(z.current_state_name().unwrap_or("-").to_string()).or_default() += 1;
        }
        out
    }
}

impl Drop for Horde {
    fn drop(&mut self) {
        install_square_light(None);
        pz_lua_api::bind_players::reset();
        with_world(|w| *w = std::mem::take(&mut self.old_world));
        pz_lua_api::bind_core::install_core(self.old_core.clone());
        pz_lua_api::bind_climate::install_game_time(self.old_time.clone());
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn place(c: &mut LuaGameCharacter, x: f32, y: f32) {
    (c.vars.x, c.vars.y, c.vars.last_x, c.vars.last_y) = (x, y, x, y);
    c.path.current_square = Some((x as i32, y as i32, 0));
}

pub(crate) fn mesh() -> pz_character_model::render::LoadedMesh {
    pz_character_model::render::LoadedMesh {
        mesh: Rc::new(pz_render::model::MeshData {
            id: u64::MAX,
            kind: pz_render::model::MeshKind::Skinned,
            vertices: vec![0.0; 16 * 3],
            indices: vec![0, 1, 2],
        }),
        transform: None,
        skeleton: Some(Rc::new(pz_anim::skeleton::Skeleton::from_skinning_data(&skinning()))),
        min_xyz: [0.0; 3],
        max_xyz: [1.0; 3],
    }
}

#[test]
fn a_horde_chases_the_player() {
    let mut h = Horde::new(60);
    let start: Vec<(f32, f32)> = h.world.zombies.iter().map(|z| (z.vars.x, z.vars.y)).collect();
    let mut p = Phases::default();
    for _ in 0..240 {
        h.frame(&mut p);
    }
    println!("states {:?} errors {:?} fingerprint {:#x}", h.states(), h.world.errors, h.fingerprint(false));
    let moved = h
        .world
        .zombies
        .iter()
        .zip(&start)
        .filter(|(z, s)| (z.vars.x - s.0).hypot(z.vars.y - s.1) > 0.25)
        .count();
    assert!(moved >= 10, "{moved} moved");
    assert!(h.world.errors.is_empty(), "{:?}", h.world.errors);
}

#[test]
#[ignore = "a measurement, not a check"]
fn horde_cost_per_phase() {
    // `HORDE=300 …` measures one size (a profiler has no use for four).
    let sizes = match std::env::var("HORDE") {
        Ok(n) => vec![n.parse().unwrap()],
        Err(_) => vec![100, 500, 1000, 2000],
    };
    // `TIERED=0`: every zombie in every frame.
    let tiered = std::env::var("TIERED").map_or(true, |v| v != "0");
    for count in sizes {
        let mut h = Horde::new(count).tiered(tiered);
        let mut warm = Phases::default();
        for _ in 0..3 {
            h.frame(&mut warm);
        }
        // Enough for the longest wait between turns to come up twice.
        let frames = if count > 600 { 16 } else { 32 };
        let mut p = Phases::default();
        for _ in 0..frames {
            h.frame(&mut p);
            h.draw(&mut p);
        }
        let ms = |d: Duration| d.as_secs_f64() * 1000.0 / frames as f64;
        println!(
            "{count:>5} zombies: update {:8.2} ms, postupdate {:8.2} ms, models {:8.2} ms, paths {:8.2} ms, draw {:8.2} ms ({} draws), total {:8.2} ms  {:?} {:#x}",
            ms(p.update),
            ms(p.postupdate),
            ms(p.models),
            ms(p.paths),
            ms(p.draw),
            p.draws / frames,
            ms(p.update + p.postupdate + p.models + p.paths + p.draw),
            h.states(),
            h.fingerprint(false),
        );
    }
}

/// Prints what a horde did at a few moments, to compare two builds.
#[test]
#[ignore = "prints fingerprints, checks nothing"]
fn horde_fingerprints() {
    let mut h = Horde::new(250).tiered(false);
    let mut p = Phases::default();
    for second in 1..=10 {
        for _ in 0..60 {
            h.frame(&mut p);
            h.pose();
        }
        println!("print {second:>2} s {:#018x} {:?} {:?}", h.fingerprint(true), h.states(), h.world.errors);
    }
}

/// Not blending the bones of a zombie nobody sees changes nothing it does.
#[test]
fn a_horde_does_the_same_unseen() {
    let mut p = Phases::default();
    let mut seen = Horde::new(60).tiered(false);
    for _ in 0..200 {
        seen.frame(&mut p);
        seen.pose();
    }
    let did = seen.fingerprint(false);
    drop(seen);
    let mut unseen = Horde::new(60).tiered(false);
    for _ in 0..200 {
        unseen.frame(&mut p);
    }
    assert_eq!(unseen.fingerprint(false), did);
}

/// Zombies that take turns get as far as ones that update every frame, with
/// far fewer updates.
#[test]
fn a_horde_gets_as_far_taking_turns() {
    const FAR: f32 = 32.0;
    let from_player = |z: &LuaGameCharacter| (z.vars.x - CENTRE).hypot(z.vars.y - CENTRE);
    let run = |tiered: bool| {
        let mut h = Horde::new(300).tiered(tiered);
        for z in h.world.zombies.iter_mut().filter(|z| from_player(z) >= FAR) {
            z.zombie.spotted_last = Some(1);
            z.zombie.bonus_spot_time = 720.0;
        }
        let start: Vec<(i32, f32)> = h.world.zombies.iter().map(|z| (z.id, from_player(z))).collect();
        let mut p = Phases::default();
        let mut updates = 0;
        for _ in 0..480 {
            h.frame(&mut p);
            updates += h.world.zombies.iter().filter(|z| z.turn.share > 0.0).count();
        }
        assert!(h.world.errors.is_empty(), "{:?}", h.world.errors);
        // How much closer each distant zombie is.
        let went: std::collections::BTreeMap<i32, f32> = start
            .into_iter()
            .filter(|(_, d)| *d >= FAR)
            .map(|(id, d)| (id, d - from_player(h.world.zombies.iter().find(|z| z.id == id).unwrap())))
            .collect();
        (went, updates)
    };
    let (every, updates) = run(false);
    let (turns, fewer) = run(true);
    let walked: Vec<(f32, f32)> = every.iter().filter(|(_, d)| **d > 1.0).map(|(id, d)| (*d, turns[id])).collect();
    let (n, sum) = (walked.len() as f32, walked.iter().fold((0.0, 0.0), |s, w| (s.0 + w.0, s.1 + w.1)));
    println!("{n} distant zombies went {:.2} tiles, {:.2} taking turns; {updates} updates, {fewer} taking turns", sum.0 / n, sum.1 / n);
    assert!(n >= 20.0, "{n} walked");
    assert!((sum.0 - sum.1).abs() < sum.0 * 0.03, "{} is not {}", sum.1 / n, sum.0 / n);
    for (a, b) in &walked {
        assert!((a - b).abs() < 0.6, "one went {b}, not {a}");
    }
    assert!(fewer * 2 < updates, "{fewer} updates of {updates}");
}

/// A blow begins once the player has moved, and it is there that it is told
/// from a stomp: who is on the floor has to be seen then too.
#[test]
fn a_player_stomps_on_who_is_on_the_floor() {
    let mut h = Horde::new(1);
    h.world.action_groups.insert(ActionGroup::from_xml(
        "player",
        Some("<actiongroup><initial>idle</initial></actiongroup>"),
        &[(
            "idle",
            &[("s.xml", "<transition><transitionTo>stomp</transitionTo><conditions><isTrue>bDoStomp</isTrue></conditions></transition>")],
        ), ("stomp", &[])],
    ));
    let mut p = Phases::default();
    h.frame(&mut p);
    let player = crate::world_update::local_players()[0].clone().unwrap();
    {
        let z = &mut h.world.zombies[0];
        place(z, CENTRE + 0.4, CENTRE);
        z.vars.on_floor = true;
        let mut p = player.borrow_mut();
        place(&mut p, CENTRE, CENTRE);
        p.set_forward_direction(1.0, 0.0);
        (p.vars.do_shove, p.vars.aim_at_floor) = (true, true);
    }
    let id = h.world.zombies[0].id;
    h.world.postupdate_characters(&mut h.lua, &FrameSim::capture()).unwrap();
    let p = player.borrow();
    assert_eq!(p.current_state_name().as_deref(), Some("SwipeStatePlayer"));
    assert_eq!(p.vars.target_on_ground, Some(id));
    assert!(p.vars.shove_stomp_anim, "it hurts, as a shove does not");
}

/// A zombie that only heard something hits the door in its way, as one that
/// sees somebody does.
#[test]
fn a_zombie_after_a_noise_hits_the_door_in_its_way() {
    let mut h = Horde::new(1);
    let (x, y) = (CENTRE as i32 + 4, CENTRE as i32);
    with_world(|w| {
        let sq = w.cell.as_ref().unwrap().get_grid_square(x, y, 0).unwrap();
        let mut sq = sq.borrow_mut();
        let id = sq.new_object_id();
        let door = pz_world::objects::IsoDoor { north: false, health: 500, max_health: 500, ..Default::default() };
        sq.objects.push(pz_world::ObjectSlot::new(IsoObject::new(id, ObjectKind::Door(door), None)));
        sq.special_objects.push(id);
    });
    let mut p = Phases::default();
    h.frame(&mut p);
    // Nobody it could see.
    pz_lua_api::bind_players::set_player(0, None);
    let z = &mut h.world.zombies[0];
    place(z, x as f32 + 0.6, y as f32 + 0.5);
    z.set_forward_direction(-1.0, 0.0);
    z.zombie.bonus_spot_time = 0.0;
    z.vars.target = None;
    z.vars.time_since_seen_flesh = 1000.0;
    z.zombie.delayed_sound = (x - 3, y, 0);
    (z.zombie.sound_react_delay, z.zombie.time_since_respond_to_sound) = (0.0, 100.0);
    let mut hit = false;
    for _ in 0..240 {
        h.frame(&mut p);
        hit |= h.world.zombies[0].zombie.thump_target.is_some();
        if hit { break; }
    }
    let z = &h.world.zombies[0];
    assert!(hit, "{:?} at {} of {x}, {:?}", z.current_state_name(), z.vars.x, h.world.errors);
}
