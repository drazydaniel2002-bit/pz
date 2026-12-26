//! `AnimationClip` and `Keyframe` as the sampler uses them: keyframes
//! by bone, with the duplicate last frame dropped unless the clip
//! keeps it (`keepLastFrame`).

use std::cell::Cell;

use crate::math::{pzmath, Quaternion, Vector2, Vector3f};
use crate::BoneAxis;

/// The original sizes its per-bone tables to 60 bones.
pub const MAX_BONES: usize = 60;

/// `Keyframe`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Keyframe {
    pub bone: i32,
    pub time: f32,
    pub position: Vector3f,
    pub rotation: Quaternion,
    pub scale: Vector3f,
}

impl Keyframe {
    pub fn identity() -> Keyframe {
        Keyframe { bone: 0, time: -1.0, position: Vector3f::ZERO, rotation: Quaternion::IDENTITY, scale: Vector3f::ONE }
    }

    pub fn from_model(k: &pz_model::Keyframe) -> Keyframe {
        Keyframe {
            bone: k.bone,
            time: k.time,
            position: Vector3f::from_array(k.position),
            rotation: Quaternion::from_model(k.rotation),
            scale: Vector3f::from_array(k.scale),
        }
    }
}

/// Where the values of one bone are among a clip's, and how far apart: 0
/// where every keyframe has the same.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Values {
    first: u32,
    step: u32,
}

impl Values {
    fn at(self, keyframe: usize) -> usize {
        self.first as usize + keyframe * self.step as usize
    }
}

/// The keyframes of one bone.
#[derive(Clone, Copy, Debug, Default)]
struct BoneKeys {
    len: u32,
    times: Values,
    positions: Values,
    rotations: Values,
    scales: Values,
}

/// `AnimationClip`. The game has thousands, of some thousands of keyframes
/// each, but in most of them a bone only turns, and every bone has the same
/// times: what repeats is kept once.
#[derive(Clone, Debug)]
pub struct AnimClip {
    pub name: String,
    pub is_ragdoll: bool,
    pub keep_last_frame: bool,
    pub duration: f32,
    bones: Vec<BoneKeys>,
    bone_names: Vec<Box<str>>,
    times: Vec<f32>,
    /// Positions and scales.
    vectors: Vec<Vector3f>,
    rotations: Vec<Quaternion>,
    /// `isRagdollSimulationActive`: set by the ragdoll controller while it
    /// writes the simulated pose into this (ragdoll) clip.
    ragdoll_simulation_active: Cell<bool>,
}

/// `getBoneFramesAt`: the keyframes of a bone.
#[derive(Clone, Copy, Debug)]
pub struct BoneFrames<'a> {
    clip: &'a AnimClip,
    keys: BoneKeys,
}

impl BoneFrames<'_> {
    pub fn len(&self) -> usize {
        self.keys.len as usize
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn time(&self, i: usize) -> f32 {
        self.clip.times[self.keys.times.at(i)]
    }

    pub fn position(&self, i: usize) -> Vector3f {
        self.clip.vectors[self.keys.positions.at(i)]
    }

    pub fn rotation(&self, i: usize) -> Quaternion {
        self.clip.rotations[self.keys.rotations.at(i)]
    }

    pub fn scale(&self, i: usize) -> Vector3f {
        self.clip.vectors[self.keys.scales.at(i)]
    }

    /// `Keyframe.lerp(a, b, time, pos, rot, scale)`.
    pub fn lerp(&self, a: usize, b: usize, time: f32) -> (Vector3f, Quaternion, Vector3f) {
        let (ta, tb) = (self.time(a), self.time(b));
        if tb == ta {
            return (self.position(b), self.rotation(b), self.scale(b));
        }
        let del = (time - ta) / (tb - ta);
        (
            pzmath::lerp_v3(self.position(a), self.position(b), del),
            pzmath::slerp(self.rotation(a), self.rotation(b), del),
            pzmath::lerp_v3(self.scale(a), self.scale(b), del),
        )
    }
}

fn bits(v: Vector3f) -> [u32; 3] {
    [v.x, v.y, v.z].map(f32::to_bits)
}

fn turn_bits(q: Quaternion) -> [u32; 4] {
    [q.x, q.y, q.z, q.w].map(f32::to_bits)
}

/// Adds `values` to `all`, or the first alone if the others are the same.
fn store<T: Copy, B: PartialEq>(all: &mut Vec<T>, values: impl ExactSizeIterator<Item = T> + Clone, bits: impl Fn(T) -> B, once: bool) -> Values {
    let first = all.len() as u32;
    let still = once && values.clone().next().is_some_and(|v| values.clone().all(|w| bits(w) == bits(v)));
    all.extend(values.take(if still { 1 } else { usize::MAX }));
    Values { first, step: u32::from(!still) }
}

impl AnimClip {
    /// `names`: the bone's of each keyframe.
    pub fn new(name: &str, duration: f32, keyframes: Vec<Keyframe>, names: Vec<String>, keep_last_frame: bool, is_ragdoll: bool) -> AnimClip {
        AnimClip::build(name, duration, &keyframes, |i| names.get(i).map_or("", String::as_str), keep_last_frame, is_ragdoll)
    }

    pub fn from_model(c: &pz_model::AnimationClip) -> AnimClip {
        let keyframes: Vec<Keyframe> = c.keyframes.iter().map(Keyframe::from_model).collect();
        AnimClip::build(&c.name, c.duration, &keyframes, |i| &c.keyframes[i].bone_name, c.keep_last_frame, c.is_ragdoll)
    }

    fn build<'a>(name: &str, duration: f32, keyframes: &[Keyframe], bone_name: impl Fn(usize) -> &'a str, keep_last_frame: bool, is_ragdoll: bool) -> AnimClip {
        let mut clip = AnimClip {
            name: name.to_string(),
            is_ragdoll,
            keep_last_frame,
            duration,
            bones: Vec::new(),
            bone_names: Vec::new(),
            times: Vec::new(),
            vectors: Vec::new(),
            rotations: Vec::new(),
            ragdoll_simulation_active: Cell::new(false),
        };
        // `recalculateKeyframesByBoneIndex`: each bone's, in the clip's order.
        let mut order: Vec<usize> = (0..keyframes.len()).filter(|&i| keyframes[i].bone >= 0).collect();
        order.sort_by_key(|&i| keyframes[i].bone);
        for of_bone in order.chunk_by(|&a, &b| keyframes[a].bone == keyframes[b].bone) {
            let bone = keyframes[of_bone[0]].bone as usize;
            clip.bones.resize(bone, BoneKeys::default());
            clip.bone_names.resize(bone, "".into());
            let popped = usize::from(!keep_last_frame && of_bone.len() > 1);
            let keys = of_bone[..of_bone.len() - popped].iter().map(|&i| &keyframes[i]);
            // A ragdoll's clip is written over and over ([`Self::edit_bone_frames`]).
            let once = !is_ragdoll;
            let known = clip.bones.last().copied().filter(|b| once && b.len as usize == keys.len());
            let same_times = known.filter(|b| keys.clone().enumerate().all(|(i, k)| clip.times[b.times.at(i)].to_bits() == k.time.to_bits()));
            clip.bones.push(BoneKeys {
                len: keys.len() as u32,
                times: match same_times {
                    Some(b) => b.times,
                    None => store(&mut clip.times, keys.clone().map(|k| k.time), f32::to_bits, false),
                },
                positions: store(&mut clip.vectors, keys.clone().map(|k| k.position), bits, once),
                rotations: store(&mut clip.rotations, keys.clone().map(|k| k.rotation), turn_bits, once),
                scales: store(&mut clip.vectors, keys.map(|k| k.scale), bits, once),
            });
            clip.bone_names.push(bone_name(of_bone[0]).into());
        }
        clip.bones.shrink_to_fit();
        clip.bone_names.shrink_to_fit();
        clip.times.shrink_to_fit();
        clip.vectors.shrink_to_fit();
        clip.rotations.shrink_to_fit();
        clip
    }

    /// `isRagdollSimulationActive`.
    pub fn is_ragdoll_simulation_active(&self) -> bool {
        self.ragdoll_simulation_active.get()
    }

    /// `setRagdollSimulationActive`.
    pub fn set_ragdoll_simulation_active(&self, v: bool) {
        self.ragdoll_simulation_active.set(v);
    }

    /// Edits the keyframes of one bone of a ragdoll's clip in place, in clip
    /// order (the original mutates the shared `Keyframe` objects of
    /// `getKeyframesForBone` / `getBoneFramesAt`).
    pub fn edit_bone_frames(&mut self, bone: usize, f: impl FnOnce(&mut [&mut Keyframe])) {
        debug_assert!(self.is_ragdoll, "{}: the keyframes of other clips share their values", self.name);
        let Some(keys) = self.bones.get(bone).copied() else { return f(&mut []) };
        let frames = BoneFrames { clip: self, keys };
        let mut edited: Vec<Keyframe> = (0..frames.len())
            .map(|i| Keyframe { bone: bone as i32, time: frames.time(i), position: frames.position(i), rotation: frames.rotation(i), scale: frames.scale(i) })
            .collect();
        f(&mut edited.iter_mut().collect::<Vec<_>>());
        for (i, k) in edited.iter().enumerate() {
            self.times[keys.times.at(i)] = k.time;
            self.vectors[keys.positions.at(i)] = k.position;
            self.rotations[keys.rotations.at(i)] = k.rotation;
            self.vectors[keys.scales.at(i)] = k.scale;
        }
    }

    /// `getBoneFramesAt`.
    pub fn bone_frames(&self, bone: usize) -> BoneFrames<'_> {
        // The original's table ends there.
        let keys = self.bones.get(bone).filter(|_| bone < MAX_BONES).copied().unwrap_or_default();
        BoneFrames { clip: self, keys }
    }

    /// The first and the last position of a bone.
    fn first_and_last(&self, bone_name: &str) -> Option<(Vector3f, Vector3f)> {
        let mut named = self.bones.iter().zip(&self.bone_names).filter(|(b, n)| b.len > 0 && n.eq_ignore_ascii_case(bone_name));
        let (first, _) = named.next()?;
        let last = named.last().map_or(first, |(b, _)| b);
        Some((self.vectors[first.positions.at(0)], self.vectors[last.positions.at(last.len as usize - 1)]))
    }

    /// The bytes its keyframes take.
    pub fn memory(&self) -> usize {
        use std::mem::size_of_val;
        size_of_val(&self.bones[..]) + size_of_val(&self.times[..]) + size_of_val(&self.vectors[..]) + size_of_val(&self.rotations[..])
    }

    /// `getTotalTranslation`.
    pub fn total_translation(&self, bone_name: &str, axis: BoneAxis) -> Vector2 {
        let Some((first, last)) = self.first_and_last(bone_name) else {
            return Vector2::default();
        };
        let x = last.x - first.x;
        let y = if axis == BoneAxis::Y { -last.z + first.z } else { last.y - first.y };
        Vector2::new(x, y)
    }

    /// `getTranslationLength`.
    pub fn translation_length(&self, bone_name: &str, axis: BoneAxis) -> f32 {
        let v = self.total_translation(bone_name, axis);
        ((v.x * v.x + v.y * v.y) as f64).sqrt() as f32
    }
}
