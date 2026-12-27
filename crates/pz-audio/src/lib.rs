//! Audio for the port: FMOD Studio banks decoded and played in pure Rust.
//!
//! The original drives FMOD Studio through `fmod.javafmod` from
//! `zombie.audio.*`, `zombie.SoundManager` and `zombie.GameSounds`. This
//! crate replaces the FMOD runtime: it reads the game's `.bank` files
//! (RIFF `FEV ` containers holding the Studio event data and an FSB5 sample
//! bank) and decodes their Vorbis samples without any FMOD code.

pub mod automation;
pub mod bank;
pub mod channels;
pub mod dsp;
pub mod fsb5;
#[cfg(feature = "output")]
pub mod output;
pub mod reader;
pub mod sound_file;
pub mod riff;
pub mod samples;
pub mod strings;
pub mod studio;
mod voice;
pub mod vorbis;
pub mod vorbis_setup;
pub mod world_sound;

#[cfg(test)]
mod tests;

use std::path::{Path, PathBuf};

/// Locate the installed FMOD bank layout. The newer distribution stores the
/// startup banks directly under banks; older distributions use banks/Desktop.
pub fn game_bank_dir(game_dir: &Path) -> PathBuf {
    let flat = game_dir.join("media/sound/banks");
    let desktop = flat.join("Desktop");
    if desktop.is_dir() && !flat.join("ZomboidSound.strings.bank").is_file() {
        desktop
    } else {
        flat
    }
}

/// Bank names and loading order from FMODManager.init in the two builds.
/// Any other bank of the folder comes last: a build may split them again.
pub fn startup_bank_paths(game_dir: &Path) -> impl Iterator<Item = PathBuf> {
    let dir = game_bank_dir(game_dir);
    let split: &[&str] = if dir.ends_with("Desktop") {
        &["Animal", "Broadcast", "Character", "Object", "Vehicle", "Weapon", "World", "Zombie"]
    } else {
        &[]
    };
    let mut paths: Vec<PathBuf> = ["ZomboidSound.strings", "ZomboidMusic", "ZomboidSound", "ZomboidSoundMP"]
        .into_iter()
        .chain(split.iter().copied())
        .map(|name| dir.join(format!("{name}.bank")))
        .collect();
    let known: Vec<String> = paths.iter().map(|p| file_name(p)).collect();
    let mut others: Vec<PathBuf> = std::fs::read_dir(&dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|p| file_name(p).ends_with(".bank") && !known.contains(&file_name(p)))
        .collect();
    others.sort();
    paths.extend(others);
    paths.into_iter()
}

fn file_name(path: &Path) -> String {
    path.file_name().map(|n| n.to_string_lossy().to_lowercase()).unwrap_or_default()
}

/// A memory-mapped Studio bank file.
pub struct BankFile {
    map: memmap2::Mmap,
    pub root: riff::Chunk,
    fsb_range: Option<std::ops::Range<usize>>,
    pub fsb: Option<fsb5::Fsb5>,
}

impl BankFile {
    pub fn open(path: &Path) -> std::io::Result<BankFile> {
        let f = std::fs::File::open(path)?;
        // SAFETY: game banks are read-only assets; nothing truncates them while mapped.
        let map = unsafe { memmap2::Mmap::map(&f)? };
        let bad = |m: &str| {
            std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                format!("{}: {m}", path.display()),
            )
        };
        let root = riff::parse(&map).ok_or_else(|| bad("not an FMOD Studio bank"))?;
        let fsb_range = riff::fsb5_range(&map, &root);
        let fsb = match &fsb_range {
            Some(r) => Some(fsb5::Fsb5::parse(&map[r.clone()]).map_err(|e| bad(&e.to_string()))?),
            None => None,
        };
        Ok(BankFile {
            map,
            root,
            fsb_range,
            fsb,
        })
    }

    /// A bank of nothing but `fsb`'s samples, their data in `file`.
    #[cfg(test)]
    pub(crate) fn of_samples(file: &std::fs::File, fsb: fsb5::Fsb5) -> std::io::Result<BankFile> {
        // SAFETY: the test's own file.
        let map = unsafe { memmap2::Mmap::map(file)? };
        let root = riff::Chunk { id: *b"RIFF", list_type: None, body: 0..map.len(), children: vec![] };
        let fsb_range = Some(0..map.len());
        Ok(BankFile { map, root, fsb_range, fsb: Some(fsb) })
    }

    /// Payload of the first chunk (or list) with this id.
    pub fn chunk(&self, id: &[u8; 4]) -> Option<&[u8]> {
        self.root.find(id).map(|c| &self.map[c.body.clone()])
    }

    /// The Studio objects stored in this bank.
    pub fn model(&self) -> reader::Result<bank::BankModel> {
        bank::BankModel::parse(&self.map, &self.root)
    }

    /// The string table, for `*.strings.bank` files.
    pub fn strings(&self) -> Option<strings::StringTable> {
        strings::StringTable::parse(self.chunk(b"STDT")?).ok()
    }

    pub fn bytes(&self) -> &[u8] {
        &self.map
    }

    /// The FSB5 bytes (sample ranges in [`fsb5::Sample`] are relative to this).
    pub fn fsb_bytes(&self) -> &[u8] {
        self.fsb_range.clone().map_or(&[][..], |r| &self.map[r])
    }

    /// Decoder for sample `index` of the embedded FSB5.
    pub fn decoder<'a>(
        &'a self,
        index: usize,
        setups: &vorbis_setup::SetupHeaders,
    ) -> Result<vorbis::Decoder<'a>, vorbis::Error> {
        let s = self
            .fsb
            .as_ref()
            .and_then(|f| f.samples.get(index))
            .ok_or(vorbis::Error::NotVorbis)?;
        vorbis::Decoder::new(self.fsb_bytes(), s, setups)
    }
}
