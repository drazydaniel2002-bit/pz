//! Putting committed pages in the file: at once, or in a thread of its own.
//!
//! A commit waits for the disk three times (the journal, the pages, and the
//! commit point), which on a hard disk is some 30 ms. The game writes a row
//! per car a chunk leaves with, from what in the original is the streamer
//! thread. [`Disk::go_to_background`] gives the pages to a thread instead:
//! what the connection reads is in its cache already, and commits that come
//! while the disk is busy are written together, with one journal. A crash
//! loses at most the last of them, whole: the file is always as some commit
//! left it.

use crate::pager::{journal_path, playback, sync_dir, JournalMode};
use crate::pager::{cksum, nonce, put32, JOURNAL_MAGIC, SECTOR};
use crate::Result;
use std::collections::BTreeMap;
use std::fs::{File, OpenOptions};
use std::io::{Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};

/// The pages one or more commits changed.
pub(crate) struct Batch {
    pub page_size: u32,
    pub journal_mode: JournalMode,
    /// Pages in the file before.
    pub old_size: u32,
    /// Pages in the file after.
    pub new_size: u32,
    /// What the changed pages of the file held before.
    pub old: BTreeMap<u32, Vec<u8>>,
    pub new: BTreeMap<u32, Vec<u8>>,
}

impl Batch {
    /// The two commits as one.
    fn then(&mut self, next: Batch) {
        for (page, data) in next.old {
            // A page this one changed, or added, was not so in the file.
            if page <= self.old_size {
                self.old.entry(page).or_insert(data);
            }
        }
        self.new.extend(next.new);
        self.new_size = next.new_size;
        self.journal_mode = next.journal_mode;
    }
}

/// The commit protocol (see [`crate::pager`]).
pub(crate) fn write(file: &mut File, path: &Path, batch: &Batch) -> Result<()> {
    let size = batch.page_size as usize;
    let jpath = journal_path(path);
    let new_journal = !jpath.exists();
    let mut j = OpenOptions::new().read(true).write(true).create(true).truncate(true).open(&jpath)?;
    let nonce = nonce();
    let mut buf = vec![0u8; SECTOR.max(28)];
    buf[..8].copy_from_slice(&JOURNAL_MAGIC);
    put32(&mut buf, 8, batch.old.len() as u32);
    put32(&mut buf, 12, nonce);
    put32(&mut buf, 16, batch.old_size);
    put32(&mut buf, 20, SECTOR as u32);
    put32(&mut buf, 24, batch.page_size);
    for (page, data) in &batch.old {
        buf.extend_from_slice(&page.to_be_bytes());
        buf.extend_from_slice(data);
        buf.extend_from_slice(&cksum(nonce, data).to_be_bytes());
    }
    j.write_all(&buf)?;
    j.sync_all()?;
    if new_journal {
        sync_dir(&jpath);
    }

    for (i, (&page, data)) in batch.new.iter().enumerate() {
        #[cfg(test)]
        if crate::pager::CRASH_AFTER.with(|c| c.get()) == Some(i) {
            return Err(crate::Error::Io(std::io::Error::other("simulated crash")));
        }
        #[cfg(test)]
        if FAIL_AT.lock().unwrap_or_else(PoisonError::into_inner).take_if(|(p, n)| p == path && *n == i).is_some() {
            return Err(crate::Error::Io(std::io::Error::other("simulated failure")));
        }
        #[cfg(not(test))]
        let _ = i;
        file.seek(SeekFrom::Start(u64::from(page - 1) * size as u64))?;
        file.write_all(data)?;
    }
    let want = u64::from(batch.new_size) * size as u64;
    if file.metadata()?.len() != want {
        file.set_len(want)?;
    }
    file.sync_all()?;

    // Commit point.
    match batch.journal_mode {
        JournalMode::Truncate => {
            j.set_len(0)?;
            j.sync_all()?;
        }
        JournalMode::Persist => {
            j.seek(SeekFrom::Start(0))?;
            j.write_all(&[0u8; 28])?;
            j.sync_all()?;
        }
        JournalMode::Delete => {
            drop(j);
            std::fs::remove_file(&jpath)?;
        }
    }
    Ok(())
}

#[derive(Default)]
struct State {
    waiting: Option<Batch>,
    /// The disk refused `waiting`: it is tried again with the next commit,
    /// or when someone needs it in the file.
    refused: bool,
    /// The thread is writing what it took.
    busy: bool,
    error: Option<crate::Error>,
    stop: bool,
}

struct Shared {
    state: Mutex<State>,
    changed: Condvar,
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn wait<'a>(&self, state: MutexGuard<'a, State>) -> MutexGuard<'a, State> {
        self.changed.wait(state).unwrap_or_else(PoisonError::into_inner)
    }
}

/// The thread that writes a database.
pub(crate) struct Disk {
    shared: Arc<Shared>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Disk {
    /// Starts the thread, with its own handle of the file at `path`.
    pub fn go_to_background(path: &Path) -> Result<Disk> {
        let mut file = OpenOptions::new().read(true).write(true).open(path)?;
        let path: PathBuf = path.to_path_buf();
        let shared = Arc::new(Shared { state: Mutex::default(), changed: Condvar::new() });
        let ours = shared.clone();
        let thread = std::thread::Builder::new().name("database".into()).spawn(move || {
            let mut again = false;
            loop {
                let mut batch = {
                    let mut state = ours.lock();
                    loop {
                        if !state.refused {
                            if let Some(batch) = state.waiting.take() {
                                state.busy = true;
                                break batch;
                            }
                        }
                        if state.stop {
                            return;
                        }
                        state = ours.wait(state);
                    }
                };
                // The file may be halfway, as after a crash.
                let ready = if again { playback(&mut file, &journal_path(&path)).map(|_| ()) } else { Ok(()) };
                let r = ready.and_then(|()| write(&mut file, &path, &batch));
                again = r.is_err();
                let mut state = ours.lock();
                state.busy = false;
                if let Err(e) = r {
                    if let Some(next) = state.waiting.take() {
                        batch.then(next);
                    }
                    state.waiting = Some(batch);
                    state.refused = true;
                    state.error = Some(e);
                }
                drop(state);
                ours.changed.notify_all();
            }
        })?;
        Ok(Disk { shared, thread: Some(thread) })
    }

    /// Queues the commit. An error is of an earlier one, whose pages are
    /// kept to be written with these.
    pub fn commit(&self, batch: Batch) -> Result<()> {
        let mut state = self.shared.lock();
        match &mut state.waiting {
            Some(waiting) => waiting.then(batch),
            none => *none = Some(batch),
        }
        state.refused = false;
        let error = state.error.take();
        drop(state);
        self.shared.changed.notify_all();
        error.map_or(Ok(()), Err)
    }

    /// Waits until everything is in the file.
    pub fn flush(&self) -> Result<()> {
        let mut state = self.shared.lock();
        state.refused = false;
        self.shared.changed.notify_all();
        while state.busy || (state.waiting.is_some() && !state.refused) {
            state = self.shared.wait(state);
        }
        state.error.take().map_or(Ok(()), Err)
    }
}

impl Drop for Disk {
    fn drop(&mut self) {
        let mut state = self.shared.lock();
        state.stop = true;
        state.refused = false;
        drop(state);
        self.shared.changed.notify_all();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// Fails, once, the commit to this file after so many pages (tests).
#[cfg(test)]
pub(crate) static FAIL_AT: Mutex<Option<(PathBuf, usize)>> = Mutex::new(None);
