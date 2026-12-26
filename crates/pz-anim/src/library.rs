//! The clips of the animation files: read on every core, kept in the
//! compact form the players use, and once however many bodies play them.

use std::collections::HashMap;
use std::path::PathBuf;
use std::rc::Rc;

use pz_model::import::Format;
use pz_model::loader::load_animation;
use pz_model::SkinningData;

use crate::clip::AnimClip;
use crate::player::SharedRig;

/// What an animation file takes from the body it is read for: the numbers
/// and the parents of its bones.
#[derive(PartialEq)]
struct Bones {
    indices: HashMap<String, i32>,
    parents: Vec<i32>,
}

/// The files read so far.
#[derive(Default)]
pub struct ClipLibrary {
    bones: Vec<Bones>,
    /// By the place of the bones in `bones`, and the file. (One that cannot
    /// be read has none, and is not read again.)
    files: HashMap<(usize, PathBuf), Vec<Rc<AnimClip>>>,
}

/// A file being read.
struct Reading {
    path: PathBuf,
    format: Format,
    clips: Vec<AnimClip>,
}

impl ClipLibrary {
    /// The rig of `body`, with its own clips and those of `files`. Of the
    /// clips with the same name, the last stays.
    pub fn rig(&mut self, mut body: SkinningData, files: &[(PathBuf, Format)]) -> Rc<SharedRig> {
        let mut clips: HashMap<String, Rc<AnimClip>> =
            std::mem::take(&mut body.animation_clips).into_iter().map(|(name, c)| (name, Rc::new(AnimClip::from_model(&c)))).collect();
        let bones = Bones { indices: body.bone_indices.clone(), parents: body.skeleton_hierarchy.clone() };
        let of = self.bones.iter().position(|b| *b == bones).unwrap_or_else(|| {
            self.bones.push(bones);
            self.bones.len() - 1
        });
        let mut reading: Vec<Reading> = Vec::new();
        for (path, format) in files {
            let known = self.files.entry((of, path.clone()));
            known.or_insert_with(|| {
                reading.push(Reading { path: path.clone(), format: *format, clips: Vec::new() });
                Vec::new()
            });
        }
        pz_jobs::for_each(&mut reading, 1, |file| {
            let Ok(data) = std::fs::read(&file.path) else { return };
            if let Ok(clips) = load_animation(&data, file.format, Some(&body)) {
                file.clips = clips.values().map(AnimClip::from_model).collect();
            }
        });
        for file in reading {
            self.files.insert((of, file.path), file.clips.into_iter().map(Rc::new).collect());
        }
        for (path, _) in files {
            let of_file = &self.files[&(of, path.clone())];
            clips.extend(of_file.iter().map(|c| (c.name.clone(), c.clone())));
        }
        SharedRig::with_clips(Rc::new(body), clips)
    }

    /// How many clips it holds, and the bytes they take.
    pub fn size(&self) -> (usize, usize) {
        let clips = || self.files.values().flatten();
        (clips().count(), clips().map(|c| c.memory()).sum())
    }
}
