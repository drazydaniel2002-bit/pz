//! The engine's [`UIModelRenderer`]: `UI3DModel` avatars (character
//! creation's preview and friends) built from their `AnimatedModel` state
//! — the human visual and worn items as a [`ModelSlot`] with composited
//! textures, posed by the model's anim set and action group — and drawn
//! with [`ui_model_draws`] through the UI's own camera.
//!
//! The assets load on first use: the media index, the body skeletons with
//! the anim set's clips (from `anims_X/Bob` and `anims_X/Kate`), the
//! hair/beard styles and clothing item files. Texture compositing
//! (`ModelInstanceTextureCreator`) needs the GPU, so a rebuilt model's
//! jobs wait for [`UiModels::prepare`], which the frame calls before the UI
//! renders; until then the model it replaces stays on screen.

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use pz_anim::library::ClipLibrary;
use pz_anim::{AnimationSet, SharedRig};
use pz_character_model::combine::run_jobs;
use pz_character_model::data::{
    ClothingItem, HumanModel, ModelScriptRef, Population, ResolvedItemVisual,
};
use pz_character_model::items::EquippedModels;
use pz_character_model::model_tree::{CharacterModelInput, ModelSlot, TextureSource};
use pz_character_model::render::{LoadedMesh, ModelResources};
use pz_character_model::resources::{MediaModelResources, TextureLoader};
use pz_character_model::texture_creator::{create_textures, SmartTextureJob, TextureCreatorInput};
use pz_character_model::ui_model::{ui_model_draws, AvatarAnimation, UiModelCamera};
use pz_characters::character::state::action::ActionGroups;
use pz_fs::GameFs;
use pz_lua_api::bind_ui3d::{AnimatedModel, UIModelRenderer, UIModelView};
use pz_model::assets::{resolve_model_file, AssetKind, MediaIndex, ModelFileType};
use pz_model::loader::{load_animation, load_mesh, MeshParams};
use pz_model::SkinningData;
use pz_render::image::ImageData;
use rustc_hash::FxHashMap;
use pz_render::{flags, DrawCmd, Texture, TextureManager};

/// `GameTime.getTimeDelta()` with `fpsMultiplier` at 100, as
/// `setModelData` and `renderMain` force it for an instant pose.
const DT100: f32 = 100.0 / 60.0;

/// Texture files through the shared texture manager.
struct Files {
    tm: Rc<RefCell<TextureManager>>,
    cache: RefCell<HashMap<PathBuf, Option<Texture>>>,
}

impl TextureLoader for Files {
    fn file(&self, path: &Path) -> Option<Texture> {
        if let Some(t) = self.cache.borrow().get(path) {
            return t.clone();
        }
        let t = std::fs::File::open(path)
            .ok()
            .and_then(|f| ImageData::from_png(std::io::BufReader::new(f), false).ok())
            .map(|img| {
                let (w, h) = (img.width, img.height);
                let name = path.to_string_lossy();
                self.tm
                    .borrow_mut()
                    .texture_from_pixels(&name, w, h, img.data.pixels, 0)
            });
        self.cache
            .borrow_mut()
            .insert(path.to_path_buf(), t.clone());
        t
    }
    fn smart(&self, _job: usize) -> Option<Texture> {
        None
    }
}

/// One avatar.
struct Avatar {
    /// What it was built from.
    look: String,
    state: Option<String>,
    animate: bool,
    slot: ModelSlot,
    anim: AvatarAnimation,
    /// Texture jobs still to run (`textureCreator` not rendered).
    jobs: Option<Vec<SmartTextureJob>>,
}

/// The avatar of one element.
#[derive(Default)]
struct Shown {
    /// `model_serial` the look below was taken for.
    serial: Option<u64>,
    /// The one on screen.
    now: Option<Avatar>,
    /// Its replacement, whose textures are still to be made. The one on
    /// screen stays until then: menus change it often, some in every frame.
    next: Option<Avatar>,
}

impl Shown {
    /// The replacement takes over once its textures are made, going on
    /// with the movement of the one before.
    fn take_over(&mut self) {
        if self.next.as_ref().is_none_or(|n| n.jobs.is_some()) {
            return;
        }
        let mut next = self.next.take().expect("checked above");
        if let Some(old) = self.now.take() {
            if (&old.state, old.animate) == (&next.state, next.animate) && old.anim.moves_like(&next.anim) {
                next.anim = old.anim;
            }
        }
        self.now = Some(next);
    }

    /// Whether `look` is already shown or on its way.
    fn has(&self, look: &str) -> bool {
        self.next.as_ref().or(self.now.as_ref()).is_some_and(|a| a.look == look)
    }
}

/// Everything a model is built from: two equal ones need one build.
fn look_of(m: &AnimatedModel) -> Option<String> {
    let v = m.visual.as_ref()?;
    Some(format!("{} {:?} {} {v:?}", m.anim_set_name, m.state, m.animate))
}

/// Every clip the animator can start from this set, including blend-field
/// tracks and transition tracks. Abstract nodes can still supply inherited
/// transition clips even though they have no primary animation.
fn animation_clip_names(set: &AnimationSet) -> Vec<&str> {
    let mut names = Vec::new();
    for state in set.states.values() {
        for node in state.nodes.iter().chain(&state.abstract_nodes) {
            names.push(node.anim_name.as_str());
            names.extend(node.alternate_anims.iter().map(String::as_str));
            names.extend(node.blends2d.iter().map(|blend| blend.anim_name.as_str()));
            names.extend(node.transitions.iter().filter_map(|transition| transition.anim_name.as_deref()));
        }
    }
    names.retain(|name| !name.trim().is_empty());
    names.sort_unstable();
    names.dedup();
    names
}

/// The loaded assets.
pub(crate) struct Assets {
    game_dir: PathBuf,
    media: Rc<MediaIndex>,
    pub(crate) res: AssetResources,
    pub(crate) pop: Population,
    actions: ActionGroups,
    sets: HashMap<String, Rc<AnimationSet>>,
    clips: ClipLibrary,
    /// Body skeleton with the clips, per sex.
    skeletons: HashMap<(bool, String), Rc<SharedRig>>,
    /// Arbitrary skinned mesh skeletons (animals, etc.) with an anim set's clips.
    mesh_skeletons: HashMap<(String, String), Rc<SharedRig>>,
    clothing: FxHashMap<String, Option<Rc<ClothingItem>>>,
}

/// Own the index and file cache together without a self-referential
/// borrow or leaked application resources. A temporary loader performs
/// each first mesh import; this owner retains the imported mesh.
pub(crate) struct AssetResources {
    media: Rc<MediaIndex>,
    files: Files,
    meshes: RefCell<HashMap<(String, bool), Option<LoadedMesh>>>,
    /// The different skeletons the meshes loaded so far are skinned to.
    skeletons: RefCell<Vec<Rc<pz_anim::skeleton::Skeleton>>>,
    /// What each name led to, as it is written: every piece of every
    /// character asks for its mesh and its texture in every frame. (A file
    /// that is not there stays that way: neither the index nor the caches
    /// ever look again.)
    spelled_meshes: RefCell<FxHashMap<String, [Option<Option<LoadedMesh>>; 2]>>,
    spelled_textures: RefCell<FxHashMap<String, Option<Texture>>>,
}

impl ModelResources for AssetResources {
    fn mesh(&self, name: &str, is_static: bool) -> Option<LoadedMesh> {
        if let Some(m) = self.spelled_meshes.borrow().get(name).and_then(|m| m[usize::from(is_static)].as_ref()) {
            return m.clone();
        }
        let mesh = self.find_mesh(name, is_static);
        self.spelled_meshes.borrow_mut().entry(name.to_string()).or_default()[usize::from(is_static)] = Some(mesh.clone());
        mesh
    }

    fn look_at_mesh(&self, name: &str, is_static: bool, look: &mut dyn FnMut(&LoadedMesh)) {
        let i = usize::from(is_static);
        if let Some(m) = self.spelled_meshes.borrow().get(name).and_then(|m| m[i].as_ref()) {
            if let Some(m) = m {
                look(m);
            }
            return;
        }
        if let Some(m) = self.mesh(name, is_static) {
            look(&m);
        }
    }

    fn texture(&self, source: &TextureSource) -> Option<Texture> {
        match source {
            TextureSource::File(name) => self.texture_file(name),
            _ => MediaModelResources::new(&self.media, &self.files).texture(source),
        }
    }

    fn texture_file(&self, name: &str) -> Option<Texture> {
        if let Some(t) = self.spelled_textures.borrow().get(name) {
            return t.clone();
        }
        let t = MediaModelResources::new(&self.media, &self.files).texture(&TextureSource::File(name.to_string()));
        self.spelled_textures.borrow_mut().insert(name.to_string(), t.clone());
        t
    }
}

impl AssetResources {
    fn find_mesh(&self, name: &str, is_static: bool) -> Option<LoadedMesh> {
        let key = (name.to_lowercase(), is_static);
        if let Some(m) = self.meshes.borrow().get(&key) {
            return m.clone();
        }
        let loaded = MediaModelResources::new(&self.media, &self.files).mesh(name, is_static);
        let loaded = loaded.map(|mut m| {
            // Engine model assets share one GPU cache with each other.
            // Allocate ids across UI/world owners and world reloads.
            static NEXT_MESH: std::sync::atomic::AtomicU64 =
                std::sync::atomic::AtomicU64::new(1 << 60);
            if let Some(mesh) = Rc::get_mut(&mut m.mesh) {
                mesh.id = NEXT_MESH.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            }
            // The clothes are skinned to the body's bones: with one skeleton
            // for all, a character's bones go to the GPU once.
            if let Some(s) = &mut m.skeleton {
                let mut known = self.skeletons.borrow_mut();
                match known.iter().find(|k| k.skins_like(s)) {
                    Some(k) => *s = k.clone(),
                    None => known.push(s.clone()),
                }
            }
            m
        });
        self.meshes.borrow_mut().insert(key, loaded.clone());
        loaded
    }
}

/// All `UI3DModel`s' models.
pub struct UiModels {
    game_dir: PathBuf,
    fs: Rc<RefCell<GameFs>>,
    tm: Rc<RefCell<TextureManager>>,
    assets: Option<Assets>,
    avatars: HashMap<u64, Shown>,
    /// `GameTime.getTimeDelta()` for this frame.
    time_delta: f32,
}

impl UiModels {
    pub fn new(game_dir: &Path, fs: Rc<RefCell<GameFs>>, tm: Rc<RefCell<TextureManager>>) -> Self {
        // How far and how much everybody moves and turns with an animation:
        // for the avatars and for the bodies of the world.
        if let Some((motion, rotation)) = pz_anim::animset::load_defaults(&game_dir.join("media/AnimSets/Defaults.xml")) {
            pz_anim::set_scales(motion, rotation);
        }
        UiModels {
            game_dir: game_dir.to_path_buf(),
            fs,
            tm,
            assets: None,
            avatars: HashMap::new(),
            time_delta: 1.0 / 60.0,
        }
    }

    fn assets(&mut self) -> Option<&mut Assets> {
        if self.assets.is_none() {
            self.assets = Some(Assets::load(&self.game_dir, &self.fs, &self.tm)?);
        }
        self.assets.as_mut()
    }

    /// The frame's `GameTime.getTimeDelta()` (seconds at the reference
    /// rate: `fpsMultiplier / 60`).
    pub fn set_time_delta(&mut self, dt: f32) {
        self.time_delta = dt;
    }

    /// Runs the texture jobs of rebuilt avatars on the combiner (the GPU).
    pub fn prepare(&mut self, combiner: &mut dyn pz_render::combiner::Combiner) {
        let fs = self.fs.clone();
        let tm = self.tm.clone();
        let model_flags = flags::COMPRESS | flags::LIMIT_TEXTURE_SIZE_1;
        for a in self.avatars.values_mut().filter_map(|s| s.next.as_mut()) {
            let Some(jobs) = a.jobs.take() else { continue };
            let mut tm = tm.borrow_mut();
            let fs = fs.borrow();
            let mut file =
                |tm: &mut TextureManager, p: &str| tm.shared_texture_flags(&fs, p, model_flags);
            let done = run_jobs(&jobs, &mut file, combiner, &mut tm);
            for inst in &mut a.slot.instances {
                if let TextureSource::Smart(j) = inst.tex {
                    inst.tex = match done.get(j).cloned().flatten() {
                        Some(t) => TextureSource::Combined(t),
                        None => TextureSource::None,
                    };
                }
            }
        }
    }
}

impl Assets {
    pub(crate) fn load(
        game_dir: &Path,
        fs: &Rc<RefCell<GameFs>>,
        tm: &Rc<RefCell<TextureManager>>,
    ) -> Option<Self> {
        let media = MediaIndex::shared(game_dir).ok()?;
        let files = Files {
            tm: tm.clone(),
            cache: RefCell::default(),
        };
        let mut pop = Population::default();
        pop.init(&mut fs.borrow_mut());
        Some(Assets {
            game_dir: game_dir.to_path_buf(),
            media: media.clone(),
            res: AssetResources {
                media,
                files,
                meshes: RefCell::default(),
                skeletons: RefCell::default(),
                spelled_meshes: RefCell::default(),
                spelled_textures: RefCell::default(),
            },
            pop,
            actions: ActionGroups::from_media(game_dir.join("media")),
            sets: HashMap::new(),
            clips: ClipLibrary::default(),
            skeletons: HashMap::new(),
            mesh_skeletons: HashMap::new(),
            clothing: Default::default(),
        })
    }

    /// Stands `sd` in for both bodies, posed by `set`, without game files.
    #[cfg(test)]
    pub(crate) fn insert_test_body(&mut self, set: AnimationSet, sd: SkinningData, mesh: LoadedMesh) {
        let (rig, name) = (SharedRig::new(Rc::new(sd)), set.name.to_lowercase());
        for (female, body) in [(false, "skinned/malebody"), (true, "skinned/femalebody")] {
            self.skeletons.insert((female, name.clone()), rig.clone());
            self.res.meshes.borrow_mut().insert((body.into(), false), Some(mesh.clone()));
        }
        self.sets.insert(name, Rc::new(set));
    }

    /// An animal's body: its mesh, its bones and its anim set.
    #[cfg(test)]
    pub(crate) fn insert_test_animal(&mut self, name: &str, set: AnimationSet, sd: SkinningData, mesh: LoadedMesh) {
        let set_name = set.name.to_lowercase();
        self.mesh_skeletons.insert((name.to_lowercase(), set_name.clone()), SharedRig::new(Rc::new(sd)));
        self.sets.insert(set_name, Rc::new(set));
        self.insert_test_mesh(name, mesh);
    }

    #[cfg(test)]
    pub(crate) fn insert_test_mesh(&mut self, name: &str, mesh: LoadedMesh) {
        self.res.meshes.borrow_mut().insert((name.into(), false), Some(mesh));
    }

    /// `AnimationSet.GetAnimationSet(name)`: `media/AnimSets/<name>`.
    pub(crate) fn anim_set(&mut self, name: &str) -> Rc<AnimationSet> {
        let dir = self.game_dir.join("media").join("AnimSets").join(name);
        self.sets
            .entry(name.to_lowercase())
            .or_insert_with(|| Rc::new(AnimationSet::load(name, &dir)))
            .clone()
    }

    /// The body's skeleton (`HumanVisual.getModel()`) with every clip the
    /// anim set's nodes name.
    pub(crate) fn skeleton(
        &mut self,
        female: bool,
        set: &AnimationSet,
    ) -> Option<Rc<SharedRig>> {
        let key = (female, set.name.to_lowercase());
        if let Some(s) = self.skeletons.get(&key) {
            return Some(s.clone());
        }
        let body = if female {
            "Skinned/FemaleBody"
        } else {
            "Skinned/MaleBody"
        };
        let (path, ty) = resolve_model_file(&self.media, body, AssetKind::Mesh)?;
        let scene = load_mesh(
            &std::fs::read(path).ok()?,
            ty.import_format()?,
            &MeshParams::default(),
        )
        .ok()?;
        let folders = if set.name.to_lowercase().starts_with("zombie") {
            &["Zombie", "Bob", "Kate"][..]
        } else {
            &["Bob", "Kate"][..]
        };
        let rig = self.rig(scene.skeleton?, set, |media, name| {
            folders.iter().find_map(|f| {
                resolve_model_file(media, &format!("{f}/{name}"), AssetKind::Animation)
            })
        });
        self.skeletons.insert(key, rig.clone());
        Some(rig)
    }

    /// `body` with the clips `set` names, from the files `find` says.
    fn rig(
        &mut self,
        body: SkinningData,
        set: &AnimationSet,
        find: impl Fn(&MediaIndex, &str) -> Option<(PathBuf, ModelFileType)>,
    ) -> Rc<SharedRig> {
        let files: Vec<_> = animation_clip_names(set)
            .into_iter()
            .filter_map(|name| find(&self.media, name))
            .filter_map(|(path, ty)| Some((path, ty.import_format()?)))
            .collect();
        let since = std::time::Instant::now();
        let before = self.clips.size().0;
        let rig = self.clips.rig(body, &files);
        let (clips, bytes) = self.clips.size();
        if clips > before {
            println!(
                "[animations] {}: {} clips read in {:.2} s; {clips} take {:.0} MB",
                set.name,
                clips - before,
                since.elapsed().as_secs_f32(),
                bytes as f32 / 1048576.0
            );
        }
        rig
    }

    /// Loads the `Skinned/MaleBody` skeleton and `Bob/Bob_TPose` clip used by
    /// `RagdollBuilder::initialize`.
    pub(crate) fn ragdoll_tpose(
        &self,
    ) -> Option<(pz_anim::skeleton::Skeleton, pz_anim::clip::AnimClip)> {
        let (mesh_path, mesh_ty) =
            resolve_model_file(&self.media, "Skinned/MaleBody", AssetKind::Mesh)?;
        let scene = load_mesh(
            &std::fs::read(mesh_path).ok()?,
            mesh_ty.import_format()?,
            &MeshParams::default(),
        )
        .ok()?;
        let sd = scene.skeleton?;
        let (anim_path, anim_ty) =
            resolve_model_file(&self.media, "Bob/Bob_TPose", AssetKind::Animation)?;
        let clips = load_animation(
            &std::fs::read(anim_path).ok()?,
            anim_ty.import_format()?,
            Some(&sd),
        )
        .ok()?;
        let clip = clips
            .values()
            .find(|c| c.name.eq_ignore_ascii_case("Bob_TPose"))
            .or_else(|| clips.values().next())?;
        Some((
            pz_anim::skeleton::Skeleton::from_skinning_data(&sd),
            pz_anim::clip::AnimClip::from_model(clip),
        ))
    }

    /// Skeleton for an arbitrary skinned mesh (e.g. an animal's `ModelScript`
    /// mesh or `AnimationsMesh`), populated with every clip `set` names from
    /// `anim_dirs` (falling back to `set.name` when empty).
    pub(crate) fn skeleton_for_mesh(
        &mut self,
        mesh: &str,
        anim_dirs: &[String],
        set: &AnimationSet,
    ) -> Option<Rc<SharedRig>> {
        let key = (mesh.to_lowercase(), set.name.to_lowercase());
        if let Some(s) = self.mesh_skeletons.get(&key) {
            return Some(s.clone());
        }
        let (path, ty) = resolve_model_file(&self.media, mesh, AssetKind::Mesh)?;
        let scene = load_mesh(
            &std::fs::read(path).ok()?,
            ty.import_format()?,
            &MeshParams::default(),
        )
        .ok()?;
        let fallback = [set.name.clone()];
        let dirs: &[String] = if anim_dirs.is_empty() {
            &fallback
        } else {
            anim_dirs
        };
        let rig = self.rig(scene.skeleton?, set, |media, name| {
            dirs.iter()
                .find_map(|d| {
                    resolve_model_file(media, &format!("{d}/{name}"), AssetKind::Animation)
                })
                .or_else(|| resolve_model_file(media, name, AssetKind::Animation))
        });
        self.mesh_skeletons.insert(key, rig.clone());
        Some(rig)
    }

    /// `OutfitManager.getClothingItem(name)` from
    /// `media/clothing/clothingItems/<name>.xml`.
    pub(crate) fn clothing_item(&mut self, name: &str) -> Option<Rc<ClothingItem>> {
        if name.trim().is_empty() {
            return None;
        }
        if let Some(known) = self.clothing.get(name) {
            return known.clone();
        }
        let path = self
            .media
            .get(&format!("media/clothing/clothingItems/{name}.xml"))
            .cloned();
        self.clothing
            .entry(name.to_string())
            .or_insert_with(|| {
                let xml = std::fs::read_to_string(path?).ok()?;
                ClothingItem::parse(name, "", xml.trim_start_matches('\u{feff}')).map(Rc::new)
            })
            .clone()
    }
}

/// `setModelData`: the avatar for `m`'s current visual.
fn build(a: &mut Assets, m: &mut AnimatedModel) -> Option<Avatar> {
    let v = m.visual.clone()?;
    let set = a.anim_set(&m.anim_set_name);
    let rig = a.skeleton(v.female, &set)?;
    let mut anim = AvatarAnimation::new(rig, set);
    let visuals: Vec<ResolvedItemVisual> = v
        .items
        .iter()
        .map(|iv| {
            let c = a.clothing_item(&iv.clothing_item_name);
            let mut r = ResolvedItemVisual::new(&iv.full_type, c);
            r.visual = iv.clone();
            r
        })
        .collect();
    let mut hv = v.human.clone();
    let styles = a.pop.styles(&[], 0.0);
    let human = HumanModel::resolve(&mut hv, v.female, v.zombie, v.skeleton, &styles, &[]);
    let chars = pz_lua_api::bind_characters::shared_characters();
    let group = chars.borrow_mut().body_locations.get_group("Human").ok()?;
    let group = group.borrow();
    let scripts: HashMap<String, ModelScriptRef> = HashMap::new();
    let player = &anim.player;
    let bone_index = |n: &str| player.skinning_bone_index(n, -1);
    let mut slot = ModelSlot::build(&CharacterModelInput {
        human: &human,
        item_visuals: &visuals,
        equipped: &EquippedModels::default(),
        body_locations: &group,
        hair_styles: a.pop.hair_styles.as_ref(),
        beard_styles: a.pop.beard_styles.as_ref(),
        scripts: &scripts,
        body_model_script: None,
        bone_index: &bone_index,
    });
    let jobs = create_textures(
        &mut slot,
        &TextureCreatorInput {
            human: &human,
            item_visuals: &visuals,
            body_locations: &group,
            decals: &|_| None,
            simple_clothing_textures: false,
        },
    );
    let ag = a.actions.get(&m.anim_set_name);
    anim.reset(&ag, m.state.as_deref(), m.animate, &mut m.vars, DT100);
    Some(Avatar {
        look: look_of(m)?,
        state: m.state.clone(),
        animate: m.animate,
        slot,
        anim,
        jobs: Some(jobs.jobs),
    })
}

impl UIModelRenderer for UiModels {
    fn render(&mut self, key: u64, m: &mut AnimatedModel, view: &UIModelView) -> Vec<DrawCmd> {
        let mut shown = self.avatars.remove(&key).unwrap_or_default();
        if shown.serial != Some(m.model_serial) {
            match look_of(m) {
                Some(look) if shown.has(&look) => shown.serial = Some(m.model_serial),
                Some(_) => {
                    let Some(a) = self.assets() else {
                        self.avatars.insert(key, shown);
                        return Vec::new();
                    };
                    shown.next = build(a, m);
                    shown.serial = Some(m.model_serial);
                    if shown.next.is_none() {
                        shown.now = None;
                    }
                }
                None => shown = Shown { serial: Some(m.model_serial), ..Default::default() },
            }
        }
        shown.take_over();
        let dt = self.time_delta;
        let shown = self.avatars.entry(key).insert_entry(shown).into_mut();
        let Some(av) = shown.now.as_mut() else {
            m.events.clear();
            return Vec::new();
        };
        // updateInternal.
        for e in std::mem::take(&mut m.events) {
            av.anim.report_event(&e);
        }
        if m.animate {
            av.anim.update(m.angle, &mut m.vars, dt);
        } else {
            av.anim.update_still(m.angle, &mut m.vars, DT100, 0.0);
        }
        let cam = UiModelCamera {
            viewport: view.viewport,
            size_v: view.size_v,
            anim_player_angle: av.anim.player.rendered_angle(),
            isometric: m.isometric,
            flip_y: false,
            offset: m.offset,
        };
        let Some(a) = self.assets.as_ref() else {
            return Vec::new();
        };
        ui_model_draws(&av.slot, &av.anim.player, &cam, view.screen, &a.res)
    }

    fn release(&mut self, key: u64) {
        self.avatars.remove(&key);
    }
}

/// [`UiModels`] shared between the Lua thread's renderer slot and the frame.
pub struct SharedUiModels(pub Rc<RefCell<UiModels>>);

impl UIModelRenderer for SharedUiModels {
    fn render(&mut self, key: u64, m: &mut AnimatedModel, view: &UIModelView) -> Vec<DrawCmd> {
        self.0.borrow_mut().render(key, m, view)
    }
    fn release(&mut self, key: u64) {
        if let Ok(mut u) = self.0.try_borrow_mut() {
            u.release(key);
        }
    }
}

/// Install the UI model renderer; the frame calls `prepare` on the result.
pub fn install(game_dir: &Path, fs: Rc<RefCell<GameFs>>) -> Rc<RefCell<UiModels>> {
    let tm = pz_lua_api::bind_render::textures();
    let u = Rc::new(RefCell::new(UiModels::new(game_dir, fs, tm)));
    pz_lua_api::bind_ui3d::install_renderer(Some(Box::new(SharedUiModels(u.clone()))));
    u
}

#[cfg(test)]
mod clip_reference_tests {
    use super::*;

    #[test]
    fn collects_primary_alternate_blend_and_abstract_transition_clips() {
        let mut state = pz_anim::AnimState::new("synthetic");
        for xml in [
            "<animNode><m_Name>Live</m_Name><m_AnimName>Primary</m_AnimName>\
             <m_AlternateAnims>Alternate</m_AlternateAnims><m_AlternateAnims>Primary</m_AlternateAnims>\
             <m_2DBlends><m_AnimName>BlendOnly</m_AnimName></m_2DBlends>\
             <m_2DBlends><m_AnimName>Primary</m_AnimName></m_2DBlends>\
             <m_Transitions><m_AnimName>TransitionOnly</m_AnimName></m_Transitions>\
             <m_Transitions><m_Target>NoClip</m_Target></m_Transitions></animNode>",
            "<animNode><m_Name>Abstract</m_Name><m_AnimName> </m_AnimName>\
             <m_Transitions><m_AnimName>AbstractTransition</m_AnimName></m_Transitions>\
             <m_Transitions><m_AnimName>TransitionOnly</m_AnimName></m_Transitions></animNode>",
        ] {
            state.add_node(pz_anim::AnimNode::from_element(&pz_anim::xml::parse(xml).unwrap()));
        }
        assert_eq!(state.nodes.len(), 1);
        assert_eq!(state.abstract_nodes.len(), 1);
        let mut set = AnimationSet::default();
        set.add_state(state);
        assert_eq!(animation_clip_names(&set), ["AbstractTransition", "Alternate", "BlendOnly", "Primary", "TransitionOnly"]);
    }
}

#[cfg(test)]
mod shown_tests {
    use super::*;

    fn avatar(look: &str, rig: &Rc<SharedRig>, set: &Rc<AnimationSet>, ready: bool) -> Avatar {
        Avatar {
            look: look.into(),
            state: None,
            animate: true,
            slot: ModelSlot {
                instances: Vec::new(),
                model: 0,
                sub: Vec::new(),
                attached_models: Vec::new(),
                primary_hand: None,
                secondary_hand: None,
                mask_variables: Vec::new(),
            },
            anim: AvatarAnimation::new(rig.clone(), set.clone()),
            jobs: (!ready).then(Vec::new),
        }
    }

    #[test]
    fn the_old_avatar_stays_until_the_new_one_is_ready() {
        let rig = SharedRig::new(Rc::new(SkinningData::default()));
        let set = Rc::new(AnimationSet::load("synthetic", Path::new("/nowhere")));
        let mut shown = Shown { next: Some(avatar("a", &rig, &set, true)), ..Default::default() };
        shown.take_over();
        assert!(shown.has("a") && shown.next.is_none());
        shown.now.as_mut().unwrap().anim.actions.report_event(None, "moved");

        // Changed in every frame: there is always one to draw.
        for look in ["b", "c", "d"] {
            shown.next = Some(avatar(look, &rig, &set, false));
            shown.take_over();
            assert!(shown.now.as_ref().is_some_and(|a| a.look != look && a.jobs.is_none()));
            assert!(shown.has(look));
            // `prepare` makes its textures.
            shown.next.as_mut().unwrap().jobs = None;
            shown.take_over();
            assert_eq!(shown.now.as_ref().unwrap().look, look);
        }
    }
}
