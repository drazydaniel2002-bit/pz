//! Pipelines built before they are needed. The first draw of each kind (the
//! first car, the first fire) builds its pipeline, which takes a driver from
//! a few to some hundreds of milliseconds, in the middle of the game. The
//! kinds seen are kept in a file, and a thread builds them all at the next
//! start, while the menu is on the screen. The first time there is no file,
//! and it starts with the usual ones ([`USUAL`]).

use std::io::Write;
use std::path::{Path, PathBuf};
use std::collections::VecDeque;
use std::sync::mpsc::{channel, Receiver};
use std::sync::{Arc, Mutex};

use pz_render::model::{MeshKind, ModelPass, VehicleShader};
use pz_render::{ParticleProgram, SurfaceProgram};
use rustc_hash::FxHashSet;

use crate::crowd::CrowdKey;
use crate::model::ModelKey;
use crate::state::{PipeKey, Program, TargetKind};
use crate::vehicle::VehicleKey;

/// The first line of the file: another version starts again.
const HEADER: &str = concat!("pz-gpu pipelines 1 ", env!("CARGO_PKG_VERSION"));
/// What a world has: floors, walls, water, puddles, rain, fog, fire, people,
/// corpses and cars. The kinds that this crate's users draw in their tests,
/// in a world drawn at any zoom.
const USUAL: &str = include_str!("usual_pipelines.txt");
/// Far more than there are: a broken file does not keep the thread busy.
const MOST: usize = 512;

/// A pipeline of any kind.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Key {
    Sprite(PipeKey),
    Model(ModelKey),
    Vehicle(VehicleKey),
    Crowd(CrowdKey),
}

impl Key {
    /// The same for a person or a car that marks its pixels, for the
    /// images made from the ones before.
    pub fn marked(mut self) -> Self {
        match &mut self {
            Key::Sprite(_) => {}
            Key::Model(k) => k.mark = true,
            Key::Vehicle(k) => k.mark = true,
            Key::Crowd((.., mark)) => *mark = true,
        }
        self
    }

    /// Whether a frame can go without it until it is built: people, cars,
    /// water, fire and fog. Without the rest there is no world.
    pub fn can_wait(&self) -> bool {
        !matches!(self, Key::Sprite(k) if !matches!(k.program, Program::Surface(_) | Program::Particles(_) | Program::Fog | Program::FogCircle))
    }

    /// What it draws into.
    pub fn target(&self) -> TargetKind {
        match self {
            Key::Sprite(k) => k.target,
            Key::Model(k) => k.target,
            Key::Vehicle(k) => k.target,
            Key::Crowd((_, target, _)) => *target,
        }
    }
}

/// Numbers in a line of the file, and back.
trait Code: Sized {
    fn put(&self, out: &mut Vec<u32>);
    fn get(from: &mut dyn Iterator<Item = u32>) -> Option<Self>;
}

impl Code for u32 {
    fn put(&self, out: &mut Vec<u32>) {
        out.push(*self);
    }
    fn get(from: &mut dyn Iterator<Item = u32>) -> Option<Self> {
        from.next()
    }
}

/// An enum without fields, or whose fields are named one by one, by its
/// place in the list.
macro_rules! by_place {
    ($type:ty: $($value:expr),* $(,)?) => {
        impl Code for $type {
            fn put(&self, out: &mut Vec<u32>) {
                let all = [$($value),*];
                out.push(all.iter().position(|v| v == self).expect("every value is listed") as u32);
            }
            fn get(from: &mut dyn Iterator<Item = u32>) -> Option<Self> {
                [$($value),*].get(from.next()? as usize).copied()
            }
        }
    };
}

by_place!(bool: false, true);
by_place!(TargetKind: TargetKind::Main, TargetKind::Chunk, TargetKind::Offscreen);
by_place!(MeshKind: MeshKind::Static, MeshKind::Skinned, MeshKind::StaticUv2, MeshKind::SkinnedUv2);
by_place!(VehicleShader: VehicleShader::Vehicle, VehicleShader::MultiUv, VehicleShader::NoRandomMultiUv, VehicleShader::Wheel);
by_place!(ModelPass:
    ModelPass::Character { cull: false },
    ModelPass::Character { cull: true },
    ModelPass::AnimatedModel { cull: false },
    ModelPass::AnimatedModel { cull: true },
    ModelPass::AnimatedModelCullBack,
    ModelPass::Item { cull: false },
    ModelPass::Item { cull: true },
);
by_place!(Program:
    Program::Default,
    Program::Clear,
    Program::WorldDefault,
    Program::TileDepth,
    Program::OpaqueDepth,
    Program::Composite,
    Program::Screen,
    Program::Projected,
    Program::ProjectedDepth,
    Program::Seam,
    Program::Cutaway,
    Program::CutawayNoDepth,
    Program::ProjectedF32,
    Program::Surface(SurfaceProgram::Water),
    Program::Surface(SurfaceProgram::WaterHq),
    Program::Surface(SurfaceProgram::PuddlesHq),
    Program::Surface(SurfaceProgram::PuddlesMq),
    Program::Surface(SurfaceProgram::PuddlesLq),
    Program::Particles(ParticleProgram::Fire),
    Program::Particles(ParticleProgram::Smoke),
    Program::FogCircle,
    Program::DepthAtlas,
    Program::Fog,
    Program::VboTriangles,
    Program::VboLines,
);

impl<T: Code> Code for Option<T> {
    fn put(&self, out: &mut Vec<u32>) {
        self.is_some().put(out);
        if let Some(v) = self {
            v.put(out);
        }
    }
    fn get(from: &mut dyn Iterator<Item = u32>) -> Option<Self> {
        Some(if bool::get(from)? { Some(T::get(from)?) } else { None })
    }
}

impl<T: Code + Copy + Default, const N: usize> Code for [T; N] {
    fn put(&self, out: &mut Vec<u32>) {
        self.iter().for_each(|v| v.put(out));
    }
    fn get(from: &mut dyn Iterator<Item = u32>) -> Option<Self> {
        let mut all = [T::default(); N];
        for v in &mut all {
            *v = T::get(from)?;
        }
        Some(all)
    }
}

impl<A: Code, B: Code> Code for (A, B) {
    fn put(&self, out: &mut Vec<u32>) {
        self.0.put(out);
        self.1.put(out);
    }
    fn get(from: &mut dyn Iterator<Item = u32>) -> Option<Self> {
        Some((A::get(from)?, B::get(from)?))
    }
}

impl Code for Key {
    fn put(&self, out: &mut Vec<u32>) {
        match *self {
            Key::Sprite(PipeKey { blend, equation, color_mask, stencil, program, depth, target }) => {
                out.push(0);
                (blend, equation).put(out);
                (u32::from(color_mask), stencil).put(out);
                ((program, depth), target).put(out);
            }
            Key::Model(ModelKey { kind, pass, target, mark }) => {
                out.push(1);
                ((kind, pass), (target, mark)).put(out);
            }
            Key::Vehicle(VehicleKey { kind, shader, reflect, invert_x, target, mark }) => {
                out.push(2);
                ((kind, shader), (reflect, invert_x)).put(out);
                (target, mark).put(out);
            }
            Key::Crowd((pass, target, mark)) => {
                out.push(3);
                (pass, (target, mark)).put(out);
            }
        }
    }
    fn get(from: &mut dyn Iterator<Item = u32>) -> Option<Self> {
        Some(match from.next()? {
            0 => {
                let (blend, equation) = Code::get(from)?;
                let (color_mask, stencil): (u32, _) = Code::get(from)?;
                let ((program, depth), target) = Code::get(from)?;
                Key::Sprite(PipeKey { blend, equation, color_mask: u8::try_from(color_mask).ok()?, stencil, program, depth, target })
            }
            1 => {
                let ((kind, pass), (target, mark)) = Code::get(from)?;
                Key::Model(ModelKey { kind, pass, target, mark })
            }
            2 => {
                let ((kind, shader), (reflect, invert_x)) = Code::get(from)?;
                let (target, mark) = Code::get(from)?;
                Key::Vehicle(VehicleKey { kind, shader, reflect, invert_x, target, mark })
            }
            3 => {
                let (pass, (target, mark)) = Code::get(from)?;
                Key::Crowd((pass, target, mark))
            }
            _ => return None,
        })
    }
}

fn line(key: &Key) -> String {
    let mut numbers = Vec::new();
    key.put(&mut numbers);
    let mut text: String = numbers.iter().map(|n| format!("{n} ")).collect();
    text.pop();
    text + "\n"
}

fn parse(line: &str) -> Option<Key> {
    let numbers = line.split_ascii_whitespace().map(|n| n.parse().ok()).collect::<Option<Vec<u32>>>()?;
    let mut numbers = numbers.into_iter();
    let key = Key::get(&mut numbers)?;
    numbers.next().is_none().then_some(key)
}

fn read(path: &Path) -> Option<Vec<Key>> {
    let text = std::fs::read_to_string(path).ok()?;
    let mut lines = text.lines();
    // A line cut short by a crash is left out.
    (lines.next()? == HEADER).then(|| lines.filter_map(parse).take(MOST).collect())
}

/// What builds a pipeline, away from the main thread (`None`: this card has
/// no use for it).
pub type Builder = Box<dyn FnMut(Key) -> Option<wgpu::RenderPipeline> + Send>;

/// The pipelines seen and those on their way.
/// The thread that builds, and what is left for it: `None` once it ended.
struct Building {
    queue: Arc<Mutex<Option<VecDeque<Key>>>>,
    /// What it could not build comes without a pipeline.
    done: Receiver<(Key, Option<wgpu::RenderPipeline>)>,
    /// All it was given, but what came back.
    given: FxHashSet<Key>,
}

#[derive(Default)]
pub struct Warm {
    file: Option<PathBuf>,
    /// In the order they were first needed.
    seen: Vec<Key>,
    known: FxHashSet<Key>,
    building: Option<Building>,
    /// Those the card refused: whoever needs one builds it, and hears why.
    refused: FxHashSet<Key>,
}

impl Warm {
    /// Uses `file`, or starts it with the usual ones.
    pub fn open(file: PathBuf) -> Self {
        let mut known = FxHashSet::default();
        let keys = read(&file).unwrap_or_else(|| {
            let _ = std::fs::write(&file, format!("{HEADER}\n{USUAL}"));
            USUAL.lines().filter_map(parse).collect()
        });
        let seen = keys.into_iter().filter(|k| known.insert(*k)).collect();
        Warm { file: Some(file), seen, known, building: None, refused: FxHashSet::default() }
    }

    /// `key` was not there for a frame: next time it will be.
    pub fn saw(&mut self, key: Key) {
        let Some(file) = &self.file else { return };
        if self.seen.len() < MOST && self.known.insert(key) {
            self.seen.push(key);
            // Without the file the game goes on as if there were none.
            let _ = std::fs::OpenOptions::new().append(true).open(file).and_then(|mut f| f.write_all(line(&key).as_bytes()));
        }
    }

    /// Whether a frame does without `key` until a thread has built it: in
    /// a game, where the wait would be seen, and not in a run without a
    /// window, whose images have all.
    pub fn is_patient(&self, key: &Key) -> bool {
        self.file.is_some() && key.can_wait() && !self.refused.contains(key)
    }

    pub fn seen(&self) -> &[Key] {
        &self.seen
    }

    /// Puts `key` before the others, if the thread has it to do. If not, or
    /// if it has ended, it has to be given to another.
    pub fn hurry(&mut self, key: Key) -> bool {
        let Some(b) = &mut self.building else { return false };
        let mut queue = b.queue.lock().unwrap_or_else(|p| p.into_inner());
        let Some(queue) = queue.as_mut() else { return b.given.contains(&key) };
        if let Some(at) = queue.iter().position(|k| *k == key) {
            if at > 0 {
                queue.remove(at);
                queue.push_front(key);
            }
        } else if b.given.insert(key) {
            queue.push_front(key);
        }
        true
    }

    /// Builds `keys` in a thread, instead of what it had to do before.
    pub fn start(&mut self, device: &wgpu::Device, keys: Vec<Key>, mut build: Builder) {
        if keys.is_empty() {
            return;
        }
        let given = keys.iter().copied().collect();
        let queue = Arc::new(Mutex::new(Some(VecDeque::from(keys))));
        let left = queue.clone();
        let (send, done) = channel();
        let device = device.clone();
        let thread = std::thread::Builder::new().name("pipelines".into()).spawn(move || loop {
            let key = {
                let mut left = left.lock().unwrap_or_else(|p| p.into_inner());
                match left.as_mut().and_then(VecDeque::pop_front) {
                    Some(key) => key,
                    None => {
                        *left = None;
                        return;
                    }
                }
            };
            // One the card refuses (a file from another one) is left for
            // the frame that needs it, if there is any.
            let scope = device.push_error_scope(wgpu::ErrorFilter::Validation);
            let pipeline = build(key);
            let refused = pollster::block_on(scope.pop()).is_some();
            if send.send((key, pipeline.filter(|_| !refused))).is_err() {
                return; // The game closed, or wants others.
            }
        });
        self.building = thread.ok().map(|_| Building { queue, done, given });
    }

    /// Those finished since the last time.
    pub fn arrived(&mut self) -> Vec<(Key, wgpu::RenderPipeline)> {
        let Some(b) = &mut self.building else { return Vec::new() };
        let mut all = Vec::new();
        loop {
            match b.done.try_recv() {
                Ok((key, one)) => {
                    b.given.remove(&key);
                    match one {
                        Some(one) => all.push((key, one)),
                        None => drop(self.refused.insert(key)),
                    }
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => return all,
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    self.building = None;
                    return all;
                }
            }
        }
    }

    /// Whether the thread still has some to build.
    #[cfg(test)]
    pub fn busy(&self) -> bool {
        self.building.is_some()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gl;

    fn some_keys() -> Vec<Key> {
        let plain = PipeKey {
            blend: None,
            equation: gl::FUNC_ADD,
            color_mask: 0xF,
            stencil: None,
            program: Program::Default,
            depth: None,
            target: TargetKind::Main,
        };
        let mut keys = vec![
            Key::Sprite(plain),
            Key::Sprite(PipeKey {
                blend: Some([gl::SRC_ALPHA, gl::ONE, 1, 0]),
                stencil: Some([gl::ALWAYS, 0xFF, 0x0F, gl::KEEP, gl::KEEP, gl::REPLACE]),
                depth: Some((gl::LESS, false)),
                target: TargetKind::Offscreen,
                ..plain
            }),
            Key::Model(ModelKey { kind: MeshKind::Skinned, pass: ModelPass::Item { cull: true }, target: TargetKind::Chunk, mark: false }),
            Key::Vehicle(VehicleKey { kind: MeshKind::StaticUv2, shader: VehicleShader::Wheel, reflect: true, invert_x: false, target: TargetKind::Offscreen, mark: true }),
            Key::Crowd((ModelPass::Character { cull: true }, TargetKind::Offscreen, true)),
        ];
        // Every program, by its number.
        keys.extend((0..).map_while(|n| Program::get(&mut [n].into_iter())).map(|program| Key::Sprite(PipeKey { program, ..plain })));
        assert_eq!(keys.len(), 5 + 25);
        keys
    }

    #[test]
    fn keys_go_to_the_file_and_back() {
        for key in some_keys() {
            let text = line(&key);
            assert_eq!(parse(text.trim_end()), Some(key), "{text}");
            // Cut short, or with something more, it is not another key.
            assert_eq!(parse(text.trim_end().rsplit_once(' ').unwrap().0), None, "{text}");
            assert_eq!(parse(&format!("{} 0", text.trim_end())), None, "{text}");
        }
        assert_eq!(parse("9 1 2"), None);
        assert_eq!(parse("0 x"), None);
    }

    #[test]
    fn the_usual_ones_are_all_understood() {
        let keys: Vec<Key> = USUAL.lines().map(|l| parse(l).unwrap_or_else(|| panic!("{l}"))).collect();
        assert!(keys.len() > 30 && keys.len() < MOST / 4);
        assert_eq!(keys.iter().collect::<FxHashSet<_>>().len(), keys.len());
        // A world is not drawn straight to the window.
        assert!(keys.iter().all(|k| k.target() != TargetKind::Main));
    }

    #[test]
    fn a_broken_file_or_none_is_no_problem() {
        let dir = std::env::temp_dir().join(format!("pz-gpu-warm-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("pipelines.txt");
        let mut warm = Warm::open(file.clone());
        let usual = USUAL.lines().count();
        assert_eq!(warm.seen.len(), usual);
        for key in some_keys() {
            warm.saw(key);
            warm.saw(key);
        }
        assert_eq!(Warm::open(file.clone()).seen, warm.seen);
        // The last line did not get to be written whole.
        let text = std::fs::read_to_string(&file).unwrap();
        std::fs::write(&file, &text[..text.len() - 4]).unwrap();
        assert_eq!(Warm::open(file.clone()).seen.len(), warm.seen.len() - 1);
        // Another version's, or nothing like it.
        std::fs::write(&file, b"\xFF\xFEwhat").unwrap();
        assert_eq!(Warm::open(file.clone()).seen.len(), usual);
        assert_eq!(std::fs::read_to_string(&file).unwrap(), format!("{HEADER}\n{USUAL}"));
        assert_eq!(Warm::open(file.clone()).seen.len(), usual);
        // Nowhere to write.
        let mut lost = Warm::open(dir.join("no").join("where.txt"));
        lost.saw(some_keys()[0]);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
