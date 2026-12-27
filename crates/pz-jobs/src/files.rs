//! Files written by a thread of their own, in the order they are given.
//!
//! The original writes chunks in its streamer thread, so the game does not
//! wait for the disk, nor for the antivirus that looks at each new file.

use super::lock;
use std::collections::{HashMap, HashSet, VecDeque};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Condvar, Mutex, MutexGuard, PoisonError};

/// Files that may wait: past this many, [`Files::write`] waits too, so a
/// disk that cannot keep up does not fill the memory.
const MOST: usize = 512;

#[derive(Default)]
struct State {
    waiting: VecDeque<PathBuf>,
    /// The contents not yet in the disk, `waiting`'s and the one being
    /// written.
    contents: HashMap<PathBuf, Arc<Vec<u8>>>,
    errors: Vec<(PathBuf, io::Error)>,
    stop: bool,
}

struct Shared {
    state: Mutex<State>,
    changed: Condvar,
}

impl Shared {
    fn wait<'a>(&self, state: MutexGuard<'a, State>) -> MutexGuard<'a, State> {
        self.changed.wait(state).unwrap_or_else(PoisonError::into_inner)
    }

    fn work(&self) {
        let mut state = lock(&self.state);
        loop {
            let Some(path) = state.waiting.pop_front() else {
                if state.stop {
                    return;
                }
                state = self.wait(state);
                continue;
            };
            let bytes = state.contents[&path].clone();
            drop(state);
            let r = write(&path, &bytes);
            state = lock(&self.state);
            // Not if there is something newer to write.
            if state.contents.get(&path).is_some_and(|b| Arc::ptr_eq(b, &bytes)) {
                state.contents.remove(&path);
            }
            if let Err(e) = r {
                state.errors.push((path, e));
            }
            self.changed.notify_all();
        }
    }
}

fn write(path: &Path, bytes: &[u8]) -> io::Result<()> {
    match std::fs::write(path, bytes) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            if let Some(dir) = path.parent() {
                std::fs::create_dir_all(dir)?;
            }
            std::fs::write(path, bytes)
        }
        r => r,
    }
}

/// See the module. Dropping it waits until everything is written.
pub struct Files {
    shared: Arc<Shared>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Files {
    pub fn new() -> io::Result<Files> {
        let shared = Arc::new(Shared { state: Mutex::default(), changed: Condvar::new() });
        let ours = shared.clone();
        let thread = std::thread::Builder::new().name("files".into()).spawn(move || ours.work())?;
        Ok(Files { shared, thread: Some(thread) })
    }

    /// Writes `path` soon, and the directory it goes in. A file given again
    /// before its turn is written once, as it is now.
    pub fn write(&self, path: PathBuf, bytes: Vec<u8>) {
        let mut state = lock(&self.shared.state);
        while state.waiting.len() >= MOST {
            state = self.shared.wait(state);
        }
        state.contents.insert(path.clone(), Arc::new(bytes));
        if !state.waiting.contains(&path) {
            state.waiting.push_back(path);
        }
        drop(state);
        self.shared.changed.notify_all();
    }

    /// What `path` will hold, if it is not written yet.
    pub fn unwritten(&self, path: &Path) -> Option<Arc<Vec<u8>>> {
        lock(&self.shared.state).contents.get(path).cloned()
    }

    /// Waits until everything given so far is in the disk.
    pub fn flush(&self) {
        let mut state = lock(&self.shared.state);
        while !state.contents.is_empty() {
            state = self.shared.wait(state);
        }
    }

    /// What could not be written since the last call.
    pub fn take_errors(&self) -> Vec<(PathBuf, io::Error)> {
        std::mem::take(&mut lock(&self.shared.state).errors)
    }
}

impl Drop for Files {
    fn drop(&mut self) {
        lock(&self.shared.state).stop = true;
        self.shared.changed.notify_all();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// What is in each of `paths`, in the same order, reading several at once:
/// opening one can take milliseconds (a hard disk, an antivirus that looks
/// at it first), and most of it is waiting.
pub fn read_all(paths: impl IntoIterator<Item = PathBuf>) -> Vec<io::Result<Vec<u8>>> {
    let mut files: Vec<_> = paths.into_iter().map(|path| (path, Ok(Vec::new()))).collect();
    crate::for_each(&mut files, 8, |(path, read)| *read = std::fs::read(path));
    files.into_iter().map(|(_, read)| read).collect()
}

/// Reads files before the game asks for them, in a thread of its own, so
/// that the system has them in memory by then: in a hard disk each file is
/// a wait of several milliseconds.
pub struct Ahead {
    /// `None` once it has to stop.
    asked: Option<mpsc::Sender<PathBuf>>,
    /// Those asked for and not read yet.
    reading: Arc<Mutex<HashSet<PathBuf>>>,
    stop: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Ahead {
    pub fn new() -> io::Result<Ahead> {
        let (asked, files) = mpsc::channel::<PathBuf>();
        let reading = Arc::new(Mutex::new(HashSet::new()));
        let stop = Arc::new(AtomicBool::new(false));
        let (left, end) = (reading.clone(), stop.clone());
        let work = move || {
            let mut piece = vec![0; 256 << 10];
            for path in files {
                if let Ok(mut file) = std::fs::File::open(&path) {
                    while !end.load(Ordering::Relaxed) && matches!(io::Read::read(&mut file, &mut piece), Ok(n) if n > 0) {}
                }
                lock(&left).remove(&path);
            }
        };
        let thread = std::thread::Builder::new().name("read ahead".into()).spawn(work)?;
        Ok(Ahead { asked: Some(asked), reading, stop, thread: Some(thread) })
    }

    /// Reads `path` soon. Nothing happens if it is not there.
    pub fn read(&self, path: PathBuf) {
        if !lock(&self.reading).insert(path.clone()) {
            return;
        }
        let sent = self.asked.as_ref().is_some_and(|a| a.send(path.clone()).is_ok());
        if !sent {
            lock(&self.reading).remove(&path);
        }
    }

    /// Whether `path` was asked for and is not read yet.
    pub fn is_reading(&self, path: &Path) -> bool {
        lock(&self.reading).contains(path)
    }
}

impl Drop for Ahead {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        self.asked = None;
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_file_is_read_ahead_once_and_a_missing_one_is_no_trouble() {
        let dir = std::env::temp_dir().join(format!("pz-ahead-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (there, missing) = (dir.join("there"), dir.join("missing"));
        std::fs::write(&there, vec![1; 700_000]).unwrap();
        let ahead = Ahead::new().unwrap();
        for path in [&there, &missing, &there] {
            ahead.read(path.clone());
        }
        let since = std::time::Instant::now();
        while ahead.is_reading(&there) || ahead.is_reading(&missing) {
            assert!(since.elapsed().as_secs() < 20, "never read");
            std::thread::yield_now();
        }
        drop(ahead);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    fn dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("pz-jobs-files-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    #[test]
    fn what_is_read_is_the_last_written() {
        let dir = dir("last");
        let files = Files::new().unwrap();
        let mut last = HashMap::new();
        for n in 0..3000u32 {
            let path = dir.join((n % 7).to_string()).join(format!("{}.bin", n * 31 % 40));
            let bytes = n.to_be_bytes().repeat(200);
            // As a chunk that comes back before its save is in the disk.
            if let Some(before) = last.get(&path) {
                let read = files.unwritten(&path).map(|b| b.to_vec()).unwrap_or_else(|| std::fs::read(&path).unwrap());
                assert!(read == *before);
            }
            files.write(path.clone(), bytes.clone());
            last.insert(path, bytes);
            if n % 1000 == 0 {
                files.flush();
                assert!(last.iter().all(|(path, bytes)| files.unwritten(path).is_none() && std::fs::read(path).unwrap() == *bytes));
            }
        }
        drop(files);
        assert!(last.iter().all(|(path, bytes)| std::fs::read(path).unwrap() == *bytes));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn failures_are_told() {
        let dir = dir("failure");
        std::fs::create_dir_all(dir.join("taken")).unwrap();
        let files = Files::new().unwrap();
        files.write(dir.join("taken"), vec![1]);
        files.write(dir.join("fine"), vec![2]);
        files.flush();
        let errors = files.take_errors();
        assert_eq!(errors.len(), 1);
        assert_eq!(errors[0].0, dir.join("taken"));
        assert!(files.take_errors().is_empty());
        assert_eq!(std::fs::read(dir.join("fine")).unwrap(), [2]);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
