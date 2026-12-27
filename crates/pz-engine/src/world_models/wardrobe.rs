//! When the characters' textures are made.
//!
//! What a character wears is some textures of its own, put together on the
//! card from its clothes' (`ModelInstanceTextureCreator`): a megabyte or so
//! each. The original only has a model for the zombies on screen
//! (`sceneCullZombies`), and draws none until its textures are ready. Here
//! the characters keep their models, but only those about to be drawn get
//! textures, a few in each frame, and they lose them when nobody has looked
//! for a while.

use std::time::{Duration, Instant};

use pz_character_model::model_tree::{ModelSlot, TextureSource};
use pz_character_model::texture_creator::{SmartTextureJob, TexRef};
use pz_render::Texture;

/// Frames without being drawn after which the textures go.
const FORGOTTEN: u32 = 1200;
/// What the ones that appear may take of a frame.
const PATIENCE: Duration = Duration::from_millis(2);

/// The textures of a character's model.
pub(super) struct Wardrobe {
    jobs: Vec<SmartTextureJob>,
    /// The instances that wear the result of a job, and which.
    worn: Vec<(usize, usize)>,
    /// The jobs are to be done.
    waiting: bool,
    /// The model was on screen as it was before: it changes there and then.
    at_once: bool,
    /// Asked for since the last frame.
    asked: bool,
    /// Frames since it was last asked for.
    unseen: u32,
}

impl Default for Wardrobe {
    fn default() -> Self {
        // Nobody has seen it yet.
        Wardrobe { jobs: Vec::new(), worn: Vec::new(), waiting: false, at_once: false, asked: false, unseen: 1 }
    }
}

impl Wardrobe {
    /// That of the model that takes the place of this one's.
    pub(super) fn next(&self) -> Wardrobe {
        Wardrobe { asked: self.asked && !self.waiting, ..Wardrobe::default() }
    }

    /// Other clothes, for a model that has just been built.
    pub(super) fn change(&mut self, jobs: Vec<SmartTextureJob>) {
        self.at_once |= !self.waiting && self.asked;
        self.jobs = jobs;
        self.worn.clear();
        self.waiting = true;
    }

    /// Whether the model can be drawn, which is now. If not, it will soon.
    pub(super) fn ask(&mut self) -> bool {
        self.asked = true;
        !self.waiting
    }

    pub(super) fn is_waiting(&self) -> bool {
        self.waiting
    }

    /// Once per frame, before anything is drawn.
    pub(super) fn next_frame(&mut self) {
        self.unseen = if std::mem::take(&mut self.asked) { 0 } else { self.unseen.saturating_add(1) };
    }

    /// Whether it was on screen in the last frame.
    pub(super) fn is_seen(&self) -> bool {
        self.unseen == 0
    }

    /// Whether nothing is left to do with it until it is asked for again.
    pub(super) fn is_forgotten(&self) -> bool {
        !self.asked && self.unseen >= FORGOTTEN
    }

    /// The jobs to do in this frame, if any: `always` for one that is
    /// dressed even if nobody looks.
    pub(super) fn wants(&self, always: bool) -> Option<Turn> {
        let turn = if always || self.at_once { Turn::Now } else { Turn::Soon };
        (self.waiting && (always || self.is_seen())).then_some(turn)
    }

    /// The files the textures are made of.
    pub(super) fn files(&self) -> impl Iterator<Item = &str> {
        let commands = self.jobs.iter().flat_map(|j| &j.commands);
        commands.flat_map(|c| std::iter::once(&c.tex).chain(&c.mask)).filter_map(|r| match r {
            TexRef::File(path) => Some(&**path),
            TexRef::Job(_) => None,
        })
    }

    /// Puts the results of the jobs, as `run` does them, on the model.
    pub(super) fn dress(&mut self, slot: &mut ModelSlot, run: impl FnOnce(&[SmartTextureJob]) -> Vec<Option<Texture>>) {
        let done = run(&self.jobs);
        for (i, instance) in slot.instances.iter_mut().enumerate() {
            if let TextureSource::Smart(job) = instance.tex {
                self.worn.push((i, job));
                instance.tex = done.get(job).cloned().flatten().map_or(TextureSource::None, TextureSource::Combined);
            }
        }
        (self.waiting, self.at_once) = (false, false);
    }

    /// Takes the textures off a model nobody has seen for long.
    pub(super) fn undress(&mut self, slot: &mut ModelSlot, textures: &mut Vec<Texture>) {
        if self.waiting || self.worn.is_empty() || self.unseen < FORGOTTEN {
            return;
        }
        for (i, job) in self.worn.drain(..) {
            if let TextureSource::Combined(t) = std::mem::replace(&mut slot.instances[i].tex, TextureSource::Smart(job)) {
                textures.push(t);
            }
        }
        self.waiting = true;
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Turn {
    Now,
    Soon,
}

/// The time the ones that can wait have in a frame.
pub(super) struct Patience(Option<Instant>);

impl Patience {
    pub(super) fn new() -> Self {
        Patience(None)
    }

    /// Whether there is time for one more. There is for the first.
    pub(super) fn has_time(&mut self) -> bool {
        self.0.get_or_insert_with(Instant::now).elapsed() < PATIENCE
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pz_character_model::model_tree::{InstanceKind, ModelInstance};
    use pz_character_model::texture_creator::{CombinerCommand, SmartShader};
    use pz_render::TextureManager;

    fn slot(jobs: &[usize]) -> ModelSlot {
        let instance = |&job: &usize| ModelInstance {
            kind: InstanceKind::Body,
            mesh_name: "body".into(),
            model_texture: None,
            is_static: false,
            shader: None,
            tex: TextureSource::Smart(job),
            tint: [1.0; 3],
            hue: 0.0,
            depth_bias: 0.0,
            parent: None,
            parent_bone: -1,
            parent_bone_name: None,
            attachment_name_self: None,
            attachment_name_parent: None,
            scale: 1.0,
            model_script: None,
            item_visual: None,
            mask_variable_value: None,
            texture_init: None,
            equipped_texture: Default::default(),
            sub: Vec::new(),
        };
        ModelSlot {
            instances: jobs.iter().map(instance).collect(),
            model: 0,
            sub: Vec::new(),
            attached_models: Vec::new(),
            primary_hand: None,
            secondary_hand: None,
            mask_variables: Vec::new(),
        }
    }

    fn jobs() -> Vec<SmartTextureJob> {
        let paint = |tex, mask| CombinerCommand { tex, mask, shader: SmartShader::Blit, params: Vec::new(), blend: [770, 771, 1, 771], rect: None };
        let file = |p: &str| TexRef::File(p.into());
        vec![
            SmartTextureJob { commands: vec![paint(file("skin.png"), None), paint(file("dirt.png"), Some(file("mask.png")))] },
            SmartTextureJob { commands: vec![paint(TexRef::Job(0), None)] },
        ]
    }

    /// Dresses it as the engine does; how many textures it got.
    fn dress(w: &mut Wardrobe, slot: &mut ModelSlot, tm: &mut TextureManager) -> usize {
        let mut made = 0;
        w.dress(slot, |jobs| {
            made = jobs.len();
            (0..jobs.len()).map(|i| Some(tm.render_texture(&format!("job {i}"), 4, 4, 0))).collect()
        });
        made
    }

    fn wears(slot: &ModelSlot) -> Vec<Option<String>> {
        let name = |t: &TextureSource| match t {
            TextureSource::Combined(t) => Some(t.name.to_string()),
            _ => None,
        };
        slot.instances.iter().map(|i| name(&i.tex)).collect()
    }

    #[test]
    fn only_who_is_looked_at_gets_dressed() {
        let (mut w, mut slot, mut tm) = (Wardrobe::default(), slot(&[1, 0, 1]), TextureManager::new());
        w.change(jobs());
        assert_eq!(w.files().collect::<Vec<_>>(), ["skin.png", "dirt.png", "mask.png"]);
        w.next_frame();
        assert_eq!((w.wants(false), w.wants(true)), (None, Some(Turn::Now)));
        // On screen: not in this frame, but in the next.
        assert!(!w.ask());
        w.next_frame();
        assert_eq!(w.wants(false), Some(Turn::Soon));
        assert_eq!(dress(&mut w, &mut slot, &mut tm), 2);
        assert_eq!(w.wants(false), None);
        assert_eq!(wears(&slot), ["job 1", "job 0", "job 1"].map(|n| Some(n.into())));
        assert!(w.ask());
        // Other clothes on screen, or another model altogether, are there at once.
        let mut other = w.next();
        for w in [&mut w, &mut other] {
            w.change(jobs());
            w.next_frame();
            assert_eq!(w.wants(false), Some(Turn::Now));
        }
    }

    #[test]
    fn who_is_forgotten_undresses_until_seen_again() {
        let (mut w, mut slot, mut tm) = (Wardrobe::default(), slot(&[1, 0]), TextureManager::new());
        w.change(jobs());
        w.ask();
        w.next_frame();
        dress(&mut w, &mut slot, &mut tm);
        let mut back = Vec::new();
        for _ in 1..FORGOTTEN {
            w.next_frame();
            w.undress(&mut slot, &mut back);
        }
        assert!(back.is_empty() && w.ask());
        for _ in 0..=FORGOTTEN {
            w.next_frame();
            w.undress(&mut slot, &mut back);
        }
        assert_eq!(back.iter().map(|t| &*t.name).collect::<Vec<_>>(), ["job 1", "job 0"]);
        assert_eq!(wears(&slot), [None, None]);
        // As it was before it was ever seen.
        assert!(!w.ask());
        w.next_frame();
        assert_eq!(w.wants(false), Some(Turn::Soon));
        dress(&mut w, &mut slot, &mut tm);
        assert_eq!(wears(&slot), ["job 1", "job 0"].map(|n| Some(n.into())));
    }
}
