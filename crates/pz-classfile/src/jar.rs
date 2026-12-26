//! Minimal reader for `.jar` (zip) archives: the central directory, plus
//! stored and deflated entries.

use std::collections::HashMap;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::SystemTime;

use crate::{Error, Result};

#[derive(Clone, Copy, Debug)]
struct Entry {
    method: u16,
    compressed_size: u64,
    uncompressed_size: u64,
    local_header_offset: u64,
}

enum Source {
    Memory(Vec<u8>),
    /// The file stays open; entries are read from it one by one.
    File { file: Mutex<File>, len: u64 },
}

impl Source {
    fn len(&self) -> u64 {
        match self {
            Source::Memory(b) => b.len() as u64,
            Source::File { len, .. } => *len,
        }
    }

    fn read_at(&self, at: u64, n: usize) -> Result<Vec<u8>> {
        if at.checked_add(n as u64).is_none_or(|end| end > self.len()) {
            return Err(Error::Truncated);
        }
        match self {
            Source::Memory(b) => Ok(b[at as usize..at as usize + n].to_vec()),
            Source::File { file, .. } => {
                let mut out = vec![0; n];
                let mut file = file.lock().unwrap_or_else(|e| e.into_inner());
                file.seek(SeekFrom::Start(at)).map_err(io)?;
                file.read_exact(&mut out).map_err(io)?;
                Ok(out)
            }
        }
    }
}

fn io(e: std::io::Error) -> Error {
    Error::Io(e.to_string())
}

struct Archive {
    source: Source,
    entries: HashMap<String, Entry>,
}

/// An opened jar. Opening the same file again, which the engine does for
/// each table it reads out of the game, shares the first one.
#[derive(Clone)]
pub struct Jar(Arc<Archive>);

/// The file opened last: its path, size and date, and the archive.
type Opened = Option<(PathBuf, u64, Option<SystemTime>, Jar)>;
static LAST: Mutex<Opened> = Mutex::new(None);

fn u16_at(b: &[u8], at: usize) -> Result<u16> {
    b.get(at..at + 2).map(|s| u16::from_le_bytes([s[0], s[1]])).ok_or(Error::Truncated)
}

fn u32_at(b: &[u8], at: usize) -> Result<u32> {
    b.get(at..at + 4).map(|s| u32::from_le_bytes([s[0], s[1], s[2], s[3]])).ok_or(Error::Truncated)
}

const EOCD_SIG: u32 = 0x0605_4b50;
const CEN_SIG: u32 = 0x0201_4b50;
const LOC_SIG: u32 = 0x0403_4b50;

impl Jar {
    pub fn open(path: impl AsRef<Path>) -> Result<Jar> {
        let path = path.as_ref();
        let meta = std::fs::metadata(path).map_err(io)?;
        let (len, date) = (meta.len(), meta.modified().ok());
        let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((p, l, d, jar)) = &*last {
            if p == path && *l == len && *d == date {
                return Ok(jar.clone());
            }
        }
        let file = File::open(path).map_err(io)?;
        let jar = Jar::index(Source::File { file: Mutex::new(file), len })?;
        *last = Some((path.to_path_buf(), len, date, jar.clone()));
        Ok(jar)
    }

    pub fn from_bytes(data: Vec<u8>) -> Result<Jar> {
        Jar::index(Source::Memory(data))
    }

    fn index(source: Source) -> Result<Jar> {
        // End of central directory: scan back over a possible comment.
        let from = source.len().saturating_sub(22 + 0xFFFF);
        let tail = source.read_at(from, (source.len() - from) as usize)?;
        let eocd = (0..=tail.len().saturating_sub(22))
            .rev()
            .find(|&i| u32_at(&tail, i).ok() == Some(EOCD_SIG))
            .ok_or(Error::NotAZip)?;
        let count = u16_at(&tail, eocd + 10)? as usize;
        let size = u32_at(&tail, eocd + 12)? as usize;
        let data = source.read_at(u32_at(&tail, eocd + 16)? as u64, size)?;
        let mut off = 0;
        let mut entries = HashMap::with_capacity(count);
        for _ in 0..count {
            if u32_at(&data, off)? != CEN_SIG {
                return Err(Error::NotAZip);
            }
            let method = u16_at(&data, off + 10)?;
            let compressed_size = u32_at(&data, off + 20)? as u64;
            let uncompressed_size = u32_at(&data, off + 24)? as u64;
            let name_len = u16_at(&data, off + 28)? as usize;
            let extra_len = u16_at(&data, off + 30)? as usize;
            let comment_len = u16_at(&data, off + 32)? as usize;
            let local_header_offset = u32_at(&data, off + 42)? as u64;
            let name = data.get(off + 46..off + 46 + name_len).ok_or(Error::Truncated)?;
            let name = String::from_utf8_lossy(name).into_owned();
            entries.insert(name, Entry { method, compressed_size, uncompressed_size, local_header_offset });
            off += 46 + name_len + extra_len + comment_len;
        }
        Ok(Jar(Arc::new(Archive { source, entries })))
    }

    pub fn contains(&self, name: &str) -> bool {
        self.0.entries.contains_key(name)
    }

    pub fn names(&self) -> impl Iterator<Item = &str> {
        self.0.entries.keys().map(String::as_str)
    }

    /// The uncompressed bytes of an entry such as `a/b/C.class`.
    pub fn read(&self, name: &str) -> Result<Vec<u8>> {
        let e = *self.0.entries.get(name).ok_or_else(|| Error::Missing(name.to_string()))?;
        let header = self.0.source.read_at(e.local_header_offset, 30)?;
        if u32_at(&header, 0)? != LOC_SIG {
            return Err(Error::NotAZip);
        }
        let start = e.local_header_offset + 30 + u16_at(&header, 26)? as u64 + u16_at(&header, 28)? as u64;
        let raw = self.0.source.read_at(start, e.compressed_size as usize)?;
        match e.method {
            0 => Ok(raw),
            8 => {
                let out = miniz_oxide::inflate::decompress_to_vec(&raw).map_err(|_| Error::Inflate)?;
                if out.len() as u64 != e.uncompressed_size {
                    return Err(Error::Inflate);
                }
                Ok(out)
            }
            m => Err(Error::Unsupported(format!("zip method {m}"))),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A zip with one stored entry.
    fn zip(name: &str, body: &[u8]) -> Vec<u8> {
        let n = name.len() as u16;
        let size = (body.len() as u32).to_le_bytes();
        let mut out = Vec::new();
        out.extend(LOC_SIG.to_le_bytes());
        out.extend([0; 14]);
        out.extend(size);
        out.extend(size);
        out.extend(n.to_le_bytes());
        out.extend([0; 2]);
        out.extend(name.as_bytes());
        out.extend(body);
        let directory = out.len() as u32;
        out.extend(CEN_SIG.to_le_bytes());
        out.extend([0; 16]);
        out.extend(size);
        out.extend(size);
        out.extend(n.to_le_bytes());
        out.extend([0; 16]);
        out.extend(name.as_bytes());
        let len = out.len() as u32 - directory;
        out.extend(EOCD_SIG.to_le_bytes());
        out.extend([0; 6]);
        out.extend(1u16.to_le_bytes());
        out.extend(len.to_le_bytes());
        out.extend(directory.to_le_bytes());
        out.extend([0; 2]);
        out
    }

    #[test]
    fn a_jar_on_disk_is_opened_once_until_it_changes() {
        let path = std::env::temp_dir().join(format!("pz-jar-{}.jar", std::process::id()));
        std::fs::write(&path, zip("a/B.class", b"first")).unwrap();
        let one = Jar::open(&path).unwrap();
        let two = Jar::open(&path).unwrap();
        assert!(Arc::ptr_eq(&one.0, &two.0));
        assert!(one.contains("a/B.class"));
        assert_eq!(two.read("a/B.class").unwrap(), b"first");
        assert!(matches!(one.read("a/C.class"), Err(Error::Missing(_))));
        std::fs::write(&path, zip("a/B.class", b"the second")).unwrap();
        assert_eq!(Jar::open(&path).unwrap().read("a/B.class").unwrap(), b"the second");
        std::fs::remove_file(&path).unwrap();
        assert_eq!(Jar::from_bytes(zip("x", b"y")).unwrap().read("x").unwrap(), b"y");
        assert!(matches!(Jar::from_bytes(b"not a zip".to_vec()), Err(Error::NotAZip)));
    }
}
