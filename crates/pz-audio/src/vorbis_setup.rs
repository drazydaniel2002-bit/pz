//! Vorbis setup headers for FSB5 Vorbis samples.
//!
//! FSB5 strips the Vorbis identification and setup packets. Each sample's
//! `VORBIS_DATA` chunk starts with the CRC-32 of the setup packet the FMOD
//! encoder used, and the FMOD runtime keeps the matching packets in a table
//! compiled into its core library. The game ships that library
//! (`libfmod.dylib`, `fmod.dll`, `libfmod.so`), so the packets are read from
//! the user's install at runtime rather than distributed here.
//!
//! The runtime table is an array of 32-byte entries:
//!
//! ```text
//! 0x00 u64 data pointer   0x08 u32 packet size   0x0c u32 packet CRC-32
//! 0x10 u64 base pointer   0x18 u32 patch offset  0x1c u32 patch size
//! ```
//!
//! With a null base the data pointer is the whole packet. Otherwise the
//! packet is the first `size` bytes of the base packet with `patch size`
//! bytes at `patch offset` replaced by the data (`fmod_codec_fsbvorbis.cpp`
//! copies them exactly that way). Pointers are virtual addresses; the
//! address-to-file-offset delta is found by trial and every packet is
//! verified against its CRC, so no executable-format parsing is needed and
//! the same code works for Mach-O (including fat binaries), PE and ELF.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

pub fn crc32(data: &[u8]) -> u32 {
    !data.iter().fold(!0u32, |c, &b| crc32_step(c, b))
}

/// One byte more of a CRC being computed (not yet inverted).
fn crc32_step(c: u32, b: u8) -> u32 {
    static TABLE: std::sync::OnceLock<[u32; 256]> = std::sync::OnceLock::new();
    let t = TABLE.get_or_init(|| {
        let mut t = [0u32; 256];
        for (i, e) in t.iter_mut().enumerate() {
            let mut c = i as u32;
            for _ in 0..8 {
                c = if c & 1 != 0 {
                    0xedb8_8320 ^ (c >> 1)
                } else {
                    c >> 1
                };
            }
            *e = c;
        }
        t
    });
    t[((c ^ b as u32) & 0xff) as usize] ^ (c >> 8)
}

const SETUP_MAGIC: &[u8; 7] = b"\x05vorbis";

/// Setup packets by CRC-32.
#[derive(Default, Clone)]
pub struct SetupHeaders {
    by_crc: HashMap<u32, Vec<u8>>,
}

impl SetupHeaders {
    pub fn get(&self, crc: u32) -> Option<&[u8]> {
        self.by_crc.get(&crc).map(Vec::as_slice)
    }

    pub fn len(&self) -> usize {
        self.by_crc.len()
    }

    pub fn is_empty(&self) -> bool {
        self.by_crc.is_empty()
    }

    pub fn insert(&mut self, packet: Vec<u8>) {
        self.by_crc.insert(crc32(&packet), packet);
    }

    /// Extract every verifiable setup packet from an FMOD core library image.
    pub fn from_fmod_library(lib: &[u8]) -> SetupHeaders {
        let magic_hits: Vec<usize> = find_all(lib, SETUP_MAGIC);
        let mut out = SetupHeaders::default();
        if magic_hits.is_empty() {
            return out;
        }
        // Candidate address deltas, learnt from entries whose packet verifies.
        let mut deltas: Vec<(i64, u64)> = Vec::new();

        let mut p = 0usize;
        while p + 32 <= lib.len() {
            let e = Entry::read(&lib[p..p + 32]);
            if let Some(e) = e {
                if let std::collections::hash_map::Entry::Vacant(v) = out.by_crc.entry(e.crc) {
                    if let Some(pkt) = e.resolve(lib, &mut deltas, &magic_hits) {
                        v.insert(pkt);
                    }
                }
            }
            p += 8;
        }
        out
    }

    /// Load the setup packets from the FMOD library inside a game install.
    pub fn from_game_dir(dir: &Path) -> std::io::Result<SetupHeaders> {
        let mut out = SetupHeaders::default();
        for lib in fmod_library_candidates(dir) {
            let data = std::fs::read(&lib)?;
            out.by_crc
                .extend(SetupHeaders::from_fmod_library(&data).by_crc);
        }
        Ok(out)
    }

    /// The packets `wanted` names, from wherever the install keeps FMOD's
    /// library, and the files that had any.
    pub fn find(dir: &Path, wanted: &HashSet<u32>) -> (SetupHeaders, Vec<PathBuf>) {
        let mut out = SetupHeaders::default();
        let mut from = Vec::new();
        let named = fmod_library_candidates(dir);
        let others = libraries(dir).into_iter().filter(|p| !named.contains(p));
        let (likely, unlikely): (Vec<_>, Vec<_>) = others.partition(|p| {
            p.file_name().is_some_and(|n| n.to_string_lossy().to_lowercase().contains("fmod"))
        });
        for lib in named.iter().chain(&likely).chain(&unlikely) {
            if out.has_all(wanted) {
                break;
            }
            let Ok(data) = std::fs::read(lib) else { continue };
            if out.add_from(&data, wanted) {
                from.push(lib.clone());
            }
        }
        (out, from)
    }

    pub fn has_all(&self, wanted: &HashSet<u32>) -> bool {
        wanted.iter().all(|c| self.by_crc.contains_key(c))
    }

    /// Those of `wanted` that a library image holds; whether there were any.
    pub fn add_from(&mut self, lib: &[u8], wanted: &HashSet<u32>) -> bool {
        let magic = find_all(lib, SETUP_MAGIC);
        if magic.is_empty() {
            return false;
        }
        let before = self.by_crc.len();
        self.by_crc.extend(SetupHeaders::from_fmod_library(lib).by_crc);
        self.search(lib, &magic, wanted);
        self.by_crc.len() > before
    }

    /// The packets the table of a known shape did not give: whole ones by
    /// their CRC, then those a table of another shape puts together.
    fn search(&mut self, lib: &[u8], magic: &[usize], wanted: &HashSet<u32>) {
        if self.has_all(wanted) {
            return;
        }
        for &at in magic {
            let mut crc = !0u32;
            for (n, b) in lib[at..lib.len().min(at + LARGEST_PACKET)].iter().enumerate() {
                crc = crc32_step(crc, *b);
                if n >= 64 && wanted.contains(&!crc) {
                    self.by_crc.entry(!crc).or_insert_with(|| lib[at..=at + n].to_vec());
                }
            }
        }
        let sections = Sections::of(lib);
        for at in (0..lib.len().saturating_sub(3)).step_by(4) {
            let crc = u32::from_le_bytes(lib[at..at + 4].try_into().unwrap());
            if wanted.contains(&crc) && !self.by_crc.contains_key(&crc) {
                if let Some(packet) = around(lib, at, crc, magic, &sections) {
                    self.by_crc.insert(crc, packet);
                }
            }
        }
    }
}

const LARGEST_PACKET: usize = 0x8000;

/// The packet with this CRC, from the pointers and sizes written near `at`.
fn around(lib: &[u8], at: usize, crc: u32, magic: &[usize], sections: &Sections) -> Option<Vec<u8>> {
    let from = at.saturating_sub(40);
    let to = (at + 40).min(lib.len());
    let mut places: Vec<usize> = Vec::new();
    let mut numbers: Vec<usize> = Vec::new();
    for o in (from..to.saturating_sub(3)).step_by(4) {
        let n = u32::from_le_bytes(lib[o..o + 4].try_into().unwrap());
        if (n as usize) < LARGEST_PACKET && !numbers.contains(&(n as usize)) {
            numbers.push(n as usize);
        }
        if let Some(p) = lib.get(o..o + 8).map(|b| u64::from_le_bytes(b.try_into().unwrap())) {
            // A pointer, or an address relative to the image.
            for found in [sections.file_offset(p), sections.file_offset(sections.base + u64::from(n))].into_iter().flatten() {
                if !places.contains(&found) {
                    places.push(found);
                }
            }
        }
    }
    let starts: Vec<usize> = places.iter().copied().filter(|p| magic.contains(p)).collect();
    for &start in &starts {
        for &size in numbers.iter().filter(|n| **n >= 64) {
            let Some(base) = lib.get(start..start + size) else { continue };
            if crc32(base) == crc {
                return Some(base.to_vec());
            }
            for &len in numbers.iter().filter(|n| (1..=256).contains(*n)) {
                for &offset in numbers.iter().filter(|n| **n >= 7 && **n + len <= size) {
                    for patch in places.iter().filter_map(|p| lib.get(*p..*p + len)) {
                        let mut packet = base.to_vec();
                        packet[offset..offset + len].copy_from_slice(patch);
                        if crc32(&packet) == crc {
                            return Some(packet);
                        }
                    }
                }
            }
        }
    }
    None
}

/// Where a PE image's addresses are in its file.
struct Sections {
    base: u64,
    /// Address, size and file offset of each.
    all: Vec<(u64, u64, u64)>,
}

impl Sections {
    fn of(lib: &[u8]) -> Sections {
        Self::read(lib).unwrap_or(Sections { base: 0, all: vec![(0, lib.len() as u64, 0)] })
    }

    fn read(lib: &[u8]) -> Option<Sections> {
        let u16_at = |o: usize| Some(u16::from_le_bytes(lib.get(o..o + 2)?.try_into().ok()?) as usize);
        let u32_at = |o: usize| Some(u32::from_le_bytes(lib.get(o..o + 4)?.try_into().ok()?));
        if lib.get(..2)? != b"MZ" {
            return None;
        }
        let pe = u32_at(0x3c)? as usize;
        if lib.get(pe..pe + 4)? != b"PE\0\0" {
            return None;
        }
        let optional = pe + 24;
        let base = u64::from_le_bytes(lib.get(optional + 24..optional + 32)?.try_into().ok()?);
        let first = optional + u16_at(pe + 20)?;
        let all = (0..u16_at(pe + 6)?)
            .filter_map(|i| {
                let at = first + 40 * i;
                Some((base + u64::from(u32_at(at + 12)?), u64::from(u32_at(at + 16)?), u64::from(u32_at(at + 20)?)))
            })
            .collect();
        Some(Sections { base, all })
    }

    fn file_offset(&self, address: u64) -> Option<usize> {
        self.all.iter().find(|(at, size, _)| address >= *at && address - at < *size).map(|(at, _, file)| (address - at + file) as usize)
    }
}

/// The dynamic libraries of an install, without its media or Java's own.
fn libraries(dir: &Path) -> Vec<PathBuf> {
    fn walk(dir: &Path, depth: u32, out: &mut Vec<PathBuf>) {
        let Ok(entries) = std::fs::read_dir(dir) else { return };
        for e in entries.flatten() {
            let name = e.file_name().to_string_lossy().to_lowercase();
            let Ok(kind) = e.file_type() else { continue };
            if kind.is_dir() {
                let skipped = matches!(name.as_str(), "media" | "mods" | "workshop" | "server") || name.starts_with("jre");
                if depth > 0 && !skipped {
                    walk(&e.path(), depth - 1, out);
                }
            } else if (name.ends_with(".dll") || name.ends_with(".dylib") || name.ends_with(".so") || name.contains(".so."))
                && e.metadata().is_ok_and(|m| m.len() < 64 << 20)
            {
                out.push(e.path());
            }
        }
    }
    let mut out = Vec::new();
    walk(dir, 4, &mut out);
    out.sort();
    out
}

/// FMOD core library files shipped with the game, for each desktop platform.
pub fn fmod_library_candidates(dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for sub in [
        "",
        "win64",
        "linux64",
        "natives",
        "Contents/Java",
        "Contents/MacOS",
    ] {
        let Ok(rd) = std::fs::read_dir(dir.join(sub)) else {
            continue;
        };
        for e in rd.flatten() {
            let name = e.file_name().to_string_lossy().to_lowercase();
            let is_core = name == "libfmod.dylib"
                || name == "fmod.dll"
                || name == "fmod64.dll"
                || name == "libfmod.so"
                || (name.starts_with("libfmod.so.") && !name.contains("studio"));
            if is_core {
                out.push(e.path());
            }
        }
    }
    out
}

struct Entry {
    data: u64,
    size: usize,
    crc: u32,
    base: u64,
    patch_off: usize,
    patch_len: usize,
}

impl Entry {
    fn read(b: &[u8]) -> Option<Entry> {
        let u64_at = |o: usize| u64::from_le_bytes(b[o..o + 8].try_into().unwrap());
        let u32_at = |o: usize| u32::from_le_bytes(b[o..o + 4].try_into().unwrap());
        let e = Entry {
            data: u64_at(0),
            size: u32_at(8) as usize,
            crc: u32_at(12),
            base: u64_at(16),
            patch_off: u32_at(24) as usize,
            patch_len: u32_at(28) as usize,
        };
        // Real setup packets are a few KiB.
        let plausible = e.data != 0
            && e.crc != 0
            && (64..=0x10000).contains(&e.size)
            && if e.base == 0 {
                e.patch_off == 0 && e.patch_len == 0
            } else {
                e.patch_len > 0 && e.patch_off + e.patch_len <= e.size
            };
        plausible.then_some(e)
    }

    fn build(&self, lib: &[u8], (delta, mask): (i64, u64)) -> Option<Vec<u8>> {
        let at = |ptr: u64, len: usize| -> Option<&[u8]> {
            let off = usize::try_from(((ptr & mask) as i64).checked_sub(delta)?).ok()?;
            lib.get(off..off.checked_add(len)?)
        };
        let first = at(
            if self.base == 0 { self.data } else { self.base },
            self.size,
        )?;
        if !first.starts_with(SETUP_MAGIC) {
            return None;
        }
        let pkt = if self.base == 0 {
            first.to_vec()
        } else {
            let mut v = first.to_vec();
            v[self.patch_off..self.patch_off + self.patch_len]
                .copy_from_slice(at(self.data, self.patch_len)?);
            v
        };
        (crc32(&pkt) == self.crc).then_some(pkt)
    }

    fn resolve(
        &self,
        lib: &[u8],
        deltas: &mut Vec<(i64, u64)>,
        magic: &[usize],
    ) -> Option<Vec<u8>> {
        for &d in deltas.iter() {
            if let Some(p) = self.build(lib, d) {
                return Some(p);
            }
        }
        // Learn a new delta: the packet start must be one of the magic hits.
        let start = if self.base == 0 { self.data } else { self.base };
        // Arm64 chained fixups keep the target in the low bits.
        for mask in [u64::MAX, (1u64 << 36) - 1] {
            for &h in magic {
                let d = ((start & mask) as i64 - h as i64, mask);
                if deltas.contains(&d) {
                    continue;
                }
                if let Some(p) = self.build(lib, d) {
                    deltas.push(d);
                    return Some(p);
                }
            }
        }
        None
    }
}

fn find_all(hay: &[u8], needle: &[u8]) -> Vec<usize> {
    hay.windows(needle.len())
        .enumerate()
        .filter(|(_, w)| *w == needle)
        .map(|(i, _)| i)
        .collect()
}

#[cfg(test)]
mod search_tests {
    use super::*;

    fn packet(seed: u8, len: usize) -> Vec<u8> {
        let mut p = SETUP_MAGIC.to_vec();
        p.extend((0..len - 7).map(|i| (i as u8).wrapping_mul(31).wrapping_add(seed)));
        p
    }

    /// A PE image: one section at 0x1000 from file offset 0x200.
    fn image(body: &[u8]) -> Vec<u8> {
        let mut b = vec![0u8; 0x200];
        b[..2].copy_from_slice(b"MZ");
        b[0x3c] = 0x40;
        b[0x40..0x44].copy_from_slice(b"PE\0\0");
        b[0x46] = 1;
        b[0x54] = 0xf0;
        b[0x58 + 24..0x58 + 32].copy_from_slice(&0x1_8000_0000u64.to_le_bytes());
        let section = 0x58 + 0xf0;
        b[section + 12..section + 16].copy_from_slice(&0x1000u32.to_le_bytes());
        b[section + 16..section + 20].copy_from_slice(&(body.len() as u32).to_le_bytes());
        b[section + 20..section + 24].copy_from_slice(&0x200u32.to_le_bytes());
        b.extend_from_slice(body);
        b
    }

    #[test]
    fn packets_are_found_whatever_the_table_looks_like() {
        let whole = packet(1, 300);
        let base = packet(2, 400);
        let mut patched = base.clone();
        patched[100..104].copy_from_slice(b"wxyz");
        // Packets, the patch and a table of another shape: CRC first, then
        // patch, base, offset, length and size.
        let mut body = whole.clone();
        body.resize(320, 0);
        body.extend_from_slice(&base);
        body.resize(320 + 416, 0);
        let patch = body.len();
        body.extend_from_slice(b"wxyz\0\0\0\0");
        let address = |o: usize| 0x1_8000_1000u64 + o as u64;
        body.extend_from_slice(&crc32(&patched).to_le_bytes());
        body.extend_from_slice(&400u32.to_le_bytes());
        body.extend_from_slice(&address(patch).to_le_bytes());
        body.extend_from_slice(&address(320).to_le_bytes());
        body.extend_from_slice(&100u32.to_le_bytes());
        body.extend_from_slice(&4u32.to_le_bytes());
        body.extend_from_slice(&[0; 64]);
        let lib = image(&body);
        let wanted = HashSet::from([crc32(&whole), crc32(&patched), 0x1234_5678]);
        let mut found = SetupHeaders::default();
        assert!(found.add_from(&lib, &wanted));
        assert_eq!(found.get(crc32(&whole)), Some(&whole[..]));
        assert_eq!(found.get(crc32(&patched)), Some(&patched[..]));
        assert!(!found.has_all(&wanted));
        assert!(!SetupHeaders::default().add_from(&[0; 4096], &wanted));
    }

    #[test]
    fn the_library_is_found_by_any_name_and_folder() {
        let whole = packet(3, 300);
        let dir = std::env::temp_dir().join(format!("pz-audio-find-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("natives/windows/x64")).unwrap();
        std::fs::create_dir_all(dir.join("media")).unwrap();
        let mut lib = vec![0u8; 512];
        lib.extend_from_slice(&whole);
        std::fs::write(dir.join("natives/windows/x64/audio_fmod.dll"), &lib).unwrap();
        std::fs::write(dir.join("other.dll"), [0; 100]).unwrap();
        let wanted = HashSet::from([crc32(&whole)]);
        let (found, from) = SetupHeaders::find(&dir, &wanted);
        assert!(found.has_all(&wanted));
        assert_eq!(from, [dir.join("natives/windows/x64/audio_fmod.dll")]);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    #[ignore = "needs an FMOD library in PZ_FMOD_LIB"]
    fn a_real_library_gives_its_packets() {
        let lib = std::fs::read(std::env::var_os("PZ_FMOD_LIB").unwrap()).unwrap();
        let known = SetupHeaders::from_fmod_library(&lib);
        println!("{} packets", known.len());
        assert!(known.len() > 100);
        // And the search alone finds them too.
        let wanted: HashSet<u32> = known.by_crc.keys().copied().collect();
        let mut searched = SetupHeaders::default();
        searched.search(&lib, &find_all(&lib, SETUP_MAGIC), &wanted);
        println!("{} by searching", searched.len());
        assert!(searched.has_all(&wanted));
    }
}
