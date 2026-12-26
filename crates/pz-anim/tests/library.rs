//! Reading animation files: every body gets the clips the loader reads, and
//! one copy serves them all.

use std::fmt::Write;
use std::path::PathBuf;
use std::rc::Rc;

use pz_anim::clip::AnimClip;
use pz_anim::library::ClipLibrary;
use pz_model::import::Format;
use pz_model::loader::{load_animation, load_mesh, MeshParams};
use pz_model::SkinningData;

/// A chain of `bones` bones, with a mesh on them and a clip of `frames`
/// frames in which everything turns and only the first moves: how the
/// exporters write people walking.
fn x_file(name: &str, bones: usize, frames: usize) -> String {
    let mut s = String::from("xof 0303txt 0032\nFrame Root {\n FrameTransformMatrix { 1.0,0.0,0.0,0.0,0.0,1.0,0.0,0.0,0.0,0.0,1.0,0.0,0.0,0.0,0.0,1.0;; }\n");
    for b in 0..bones {
        writeln!(s, " Frame Bone{b:02} {{\n FrameTransformMatrix {{ 1.0,0.0,0.0,0.0,0.0,1.0,0.0,0.0,0.0,0.0,1.0,0.0,0.0,0.1,0.0,1.0;; }}").unwrap();
    }
    s.push_str(&" }\n".repeat(bones));
    s.push_str(" Frame Body {\n Mesh {\n 3;\n 0.0;0.0;0.0;,\n 1.0;0.0;0.0;,\n 1.0;1.0;0.0;;\n 1;\n 3;0,1,2;;\n");
    writeln!(s, " XSkinMeshHeader {{ 1; 1; {bones}; }}").unwrap();
    for b in 0..bones {
        writeln!(s, " SkinWeights {{ \"Bone{b:02}\"; 1; {}; 1.0; 1.0,0.0,0.0,0.0,0.0,1.0,0.0,0.0,0.0,0.0,1.0,0.0,0.0,0.0,0.0,1.0;; }}", b % 3).unwrap();
    }
    s.push_str(" }\n }\n}\nAnimTicksPerSecond { 4800; }\nAnimationSet ");
    writeln!(s, "{name} {{").unwrap();
    for b in 0..bones {
        writeln!(s, " Animation {{\n {{ Bone{b:02} }}").unwrap();
        for (kind, values) in [(0, 4), (1, 3), (2, 3)] {
            writeln!(s, " AnimationKey {{\n {kind};\n {frames};").unwrap();
            for f in 0..frames {
                let t = f as f32 * 0.05 + b as f32;
                let v = match kind {
                    0 => format!("{:.6},{:.6},0.000000,0.000000", t.cos(), t.sin()),
                    1 => "1.000000,1.000000,1.000000".into(),
                    _ if b == 0 => format!("{:.6},0.100000,0.000000", t * 0.1),
                    _ => "0.000000,0.100000,0.000000".into(),
                };
                writeln!(s, " {};{values};{v};;{}", f * 160, if f + 1 < frames { "," } else { ";" }).unwrap();
            }
            s.push_str(" }\n");
        }
        s.push_str(" }\n");
    }
    s.push_str("}\n");
    s
}

/// `count` animation files in a folder of their own.
struct Files {
    folder: PathBuf,
    paths: Vec<(PathBuf, Format)>,
}

impl Files {
    fn new(what: &str, count: usize, bones: usize, frames: usize) -> Files {
        let folder = std::env::temp_dir().join(format!("pz-anim-{what}-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        let paths = (0..count).map(|i| {
            let path = folder.join(format!("{i}.x"));
            std::fs::write(&path, x_file(&format!("Clip{i}"), bones, frames + i % 5)).unwrap();
            (path, Format::X)
        });
        Files { paths: paths.collect(), folder }
    }

    fn body(&self) -> SkinningData {
        let data = std::fs::read(&self.paths[0].0).unwrap();
        load_mesh(&data, Format::X, &MeshParams::default()).unwrap().skeleton.unwrap()
    }
}

impl Drop for Files {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.folder);
    }
}

/// Every keyframe of every bone, to the bit.
fn keyframes(clip: &AnimClip) -> Vec<Vec<[u32; 11]>> {
    let bone = |b| {
        let f = clip.bone_frames(b);
        let key = |i| {
            let (p, r, s) = (f.position(i), f.rotation(i), f.scale(i));
            [f.time(i), p.x, p.y, p.z, r.x, r.y, r.z, r.w, s.x, s.y, s.z].map(f32::to_bits)
        };
        (0..f.len()).map(key).collect()
    };
    (0..pz_anim::clip::MAX_BONES).map(bone).collect()
}

#[test]
fn bodies_share_the_clips_of_the_files() {
    let files = Files::new("share", 12, 9, 8);
    let mut missing = files.paths.clone();
    missing.push((files.folder.join("not there.x"), Format::X));
    let mut library = ClipLibrary::default();
    let his = library.rig(files.body(), &missing);
    let hers = library.rig(files.body(), &files.paths[4..]);
    for (i, (path, _)) in files.paths.iter().enumerate() {
        let name = format!("Clip{i}");
        let loaded = load_animation(&std::fs::read(path).unwrap(), Format::X, Some(&files.body())).unwrap();
        let clip = his.clip(&name).unwrap();
        // As they are in the file, however they are kept.
        let mut frames = vec![Vec::new(); pz_anim::clip::MAX_BONES];
        for k in &loaded[&name].keyframes {
            let (p, r, s) = (k.position, k.rotation, k.scale);
            frames[k.bone as usize].push([k.time, p[0], p[1], p[2], r.x, r.y, r.z, r.w, s[0], s[1], s[2]].map(f32::to_bits));
        }
        assert_eq!(keyframes(&clip), frames);
        assert_eq!(hers.clip(&name).map(|c| Rc::ptr_eq(&c, &clip)), (i >= 4 || i == 0).then_some(i >= 4), "{name}");
    }
    assert_eq!(library.size().0, 12);

    // Other bones, other clips.
    let mut other = files.body();
    *other.bone_indices.get_mut("Bone03").unwrap() = 4;
    *other.bone_indices.get_mut("Bone04").unwrap() = 3;
    let other = library.rig(other, &files.paths);
    assert!(!Rc::ptr_eq(&other.clip("Clip5").unwrap(), &his.clip("Clip5").unwrap()));
}

/// `cargo test --release -p pz-anim --test library -- --ignored --nocapture`
#[test]
#[ignore = "a measurement, not a check"]
fn what_the_animations_cost() {
    let files = Files::new("cost", 400, 58, 60);
    let body = files.body();
    let since = std::time::Instant::now();
    let mut as_loaded = 0;
    for (path, _) in &files.paths {
        for clip in load_animation(&std::fs::read(path).unwrap(), Format::X, Some(&body)).unwrap().values() {
            let names: usize = clip.keyframes.iter().map(|k| k.bone_name.capacity()).sum();
            as_loaded += clip.keyframes.capacity() * std::mem::size_of::<pz_model::Keyframe>() + names;
        }
    }
    let one = since.elapsed().as_secs_f64();
    let mut library = ClipLibrary::default();
    let since = std::time::Instant::now();
    library.rig(files.body(), &files.paths);
    let all = since.elapsed().as_secs_f64();
    let since = std::time::Instant::now();
    library.rig(files.body(), &files.paths);
    let again = since.elapsed().as_secs_f64();
    let mb = |b: usize| b as f64 / 1048576.0;
    println!("400 clips: {one:.2} s and {:.0} MB one by one, {all:.2} s and {:.0} MB in the library, {:.1} ms for the second body", mb(as_loaded), mb(library.size().1), again * 1000.0);
}
