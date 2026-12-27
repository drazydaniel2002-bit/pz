//! The threads that take work off the main one.
//!
//! Two kinds, so that neither waits for the other:
//!
//! - [`background`]: work for later (a texture page, a pipeline). Its
//!   threads run below the game's priority. Whoever needs a result before
//!   its turn came does the work itself instead of queueing
//!   ([`Job::wait`]).
//! - [`for_each`]: the same work over many things, within a frame. The
//!   caller works too, so with every helper busy, or on a computer with one
//!   core, it is a plain loop.

pub mod files;

use std::collections::VecDeque;
use std::panic::{catch_unwind, resume_unwind, AssertUnwindSafe};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock, PoisonError};

/// A panic inside a job does not reach these locks with half a change.
fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// How many threads this computer runs at once.
pub fn cores() -> usize {
    static CORES: OnceLock<usize> = OnceLock::new();
    *CORES.get_or_init(|| std::thread::available_parallelism().map_or(1, |n| n.get()))
}

// ---- background -----------------------------------------------------------

type Work<T> = Box<dyn FnOnce() -> T + Send>;

enum State<T> {
    Queued(Work<T>),
    Running,
    /// `None` once taken, or if it panicked.
    Done(Option<T>),
}

struct Shared<T> {
    state: Mutex<State<T>>,
    done: Condvar,
}

impl<T> Shared<T> {
    /// Does the work, unless somebody already has it.
    fn run(&self) {
        let work = {
            let mut state = lock(&self.state);
            match std::mem::replace(&mut *state, State::Running) {
                State::Queued(work) => work,
                other => {
                    *state = other;
                    return;
                }
            }
        };
        let result = catch_unwind(AssertUnwindSafe(work)).ok();
        *lock(&self.state) = State::Done(result);
        self.done.notify_all();
    }
}

trait Run: Send + Sync {
    fn run(&self);
}

impl<T: Send> Run for Shared<T> {
    fn run(&self) {
        Shared::run(self);
    }
}

/// Work given to [`background`], and its result.
pub struct Job<T>(Arc<Shared<T>>);

impl<T> std::fmt::Debug for Job<T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(if self.is_done() { "Job(done)" } else { "Job" })
    }
}

impl<T> Job<T> {
    pub fn is_done(&self) -> bool {
        matches!(*lock(&self.0.state), State::Done(_))
    }

    /// The result, now: does the work here if no thread has begun it.
    /// `None` if it panicked.
    pub fn wait(self) -> Option<T> {
        self.0.run();
        let mut state = lock(&self.0.state);
        loop {
            match &mut *state {
                State::Done(result) => return result.take(),
                _ => state = self.0.done.wait(state).unwrap_or_else(PoisonError::into_inner),
            }
        }
    }
}

struct Queue {
    jobs: Mutex<VecDeque<Arc<dyn Run>>>,
    some: Condvar,
}

/// Does `work` in a background thread, in the order given.
pub fn background<T: Send + 'static>(work: impl FnOnce() -> T + Send + 'static) -> Job<T> {
    static QUEUE: OnceLock<Arc<Queue>> = OnceLock::new();
    let queue = QUEUE.get_or_init(|| {
        let queue = Arc::new(Queue { jobs: Mutex::default(), some: Condvar::new() });
        // One core is left for the game; and each page being decoded takes
        // some 40 MB.
        for n in 0..(cores() - 1).clamp(1, 4) {
            let queue = queue.clone();
            let _ = std::thread::Builder::new().name(format!("background {n}")).spawn(move || {
                lower_priority();
                loop {
                    let job = {
                        let mut jobs = lock(&queue.jobs);
                        loop {
                            match jobs.pop_front() {
                                Some(job) => break job,
                                None => jobs = queue.some.wait(jobs).unwrap_or_else(PoisonError::into_inner),
                            }
                        }
                    };
                    job.run();
                }
            });
        }
        queue
    });
    let shared = Arc::new(Shared { state: Mutex::new(State::Queued(Box::new(work) as Work<T>)), done: Condvar::new() });
    lock(&queue.jobs).push_back(shared.clone());
    queue.some.notify_one();
    Job(shared)
}

/// Lets the game's own threads go first, where the system has a way to ask
/// for it that needs no permission.
fn lower_priority() {
    #[cfg(windows)]
    // SAFETY: the calling thread's own pseudo handle, which is always valid.
    unsafe {
        use windows_sys::Win32::System::Threading::{GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_BELOW_NORMAL};
        SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL);
    }
}

/// For a thread that does little and cannot be late: the sound.
pub fn raise_priority() {
    #[cfg(windows)]
    // SAFETY: the calling thread's own pseudo handle, which is always valid.
    unsafe {
        use windows_sys::Win32::System::Threading::{GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_HIGHEST};
        SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_HIGHEST);
    }
}

/// The most memory this program has had at once, in bytes, if the system
/// tells.
pub fn peak_memory() -> Option<u64> {
    #[cfg(windows)]
    {
        use windows_sys::Win32::System::ProcessStatus::{K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
        use windows_sys::Win32::System::Threading::GetCurrentProcess;
        let size = std::mem::size_of::<PROCESS_MEMORY_COUNTERS>() as u32;
        let mut memory = PROCESS_MEMORY_COUNTERS { cb: size, ..Default::default() };
        // SAFETY: this process's own pseudo handle, and a structure of the
        // size it says.
        let told = unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), &mut memory, size) };
        (told != 0).then_some(memory.PeakWorkingSetSize as u64)
    }
    #[cfg(not(windows))]
    {
        let status = std::fs::read_to_string("/proc/self/status").ok()?;
        let line = status.lines().find_map(|l| l.strip_prefix("VmHWM:"))?;
        line.trim().strip_suffix(" kB")?.parse::<u64>().ok().map(|kb| kb << 10)
    }
}

// ---- within a frame -------------------------------------------------------

/// A loop shared out: every thread takes the next piece until none is left.
struct Loop {
    /// Calls the caller's closure with a piece's number.
    call: unsafe fn(*const (), usize),
    closure: *const (),
    pieces: usize,
    next: AtomicUsize,
    /// Pieces not finished yet.
    left: Mutex<usize>,
    finished: Condvar,
    panic: Mutex<Option<Box<dyn std::any::Any + Send>>>,
}

// SAFETY: `closure` is `Sync` (`for_each` asks for it) and outlives the last
// call: `for_each` returns only once every piece is finished, and none is
// begun after that.
unsafe impl Send for Loop {}
unsafe impl Sync for Loop {}

impl Loop {
    fn work(&self) {
        loop {
            let n = self.next.fetch_add(1, Ordering::Relaxed);
            if n >= self.pieces {
                return;
            }
            // SAFETY: `n` is a piece not finished yet, so `for_each` is still
            // waiting with the closure alive.
            let result = catch_unwind(AssertUnwindSafe(|| unsafe { (self.call)(self.closure, n) }));
            if let Err(panic) = result {
                lock(&self.panic).get_or_insert(panic);
            }
            let mut left = lock(&self.left);
            *left -= 1;
            if *left == 0 {
                self.finished.notify_all();
            }
        }
    }
}

struct Helpers {
    /// The loop going on, and its number.
    now: Mutex<(u64, Option<Arc<Loop>>)>,
    begin: Condvar,
    count: usize,
}

fn helpers() -> &'static Helpers {
    static HELPERS: OnceLock<&'static Helpers> = OnceLock::new();
    HELPERS.get_or_init(|| {
        let count = (cores() - 1).min(7);
        let helpers: &'static Helpers = Box::leak(Box::new(Helpers { now: Mutex::default(), begin: Condvar::new(), count }));
        for n in 0..count {
            let _ = std::thread::Builder::new().name(format!("frame {n}")).spawn(move || {
                let mut seen = 0;
                loop {
                    let work = {
                        let mut now = lock(&helpers.now);
                        loop {
                            match &*now {
                                (number, Some(work)) if *number != seen => {
                                    seen = *number;
                                    break work.clone();
                                }
                                _ => now = helpers.begin.wait(now).unwrap_or_else(PoisonError::into_inner),
                            }
                        }
                    };
                    work.work();
                }
            });
        }
        helpers
    })
}

/// Asks for the memory at `lines`, bytes into the thing at `at`, without
/// waiting for it. A list of boxes is walked at the pace memory answers,
/// some hundred nanoseconds each; asked for a few before their turn, they
/// are there when it comes. It changes nothing else, wherever `at` points.
#[inline(always)]
pub fn fetch<T>(at: *const T, lines: &[usize]) {
    #[cfg(target_arch = "x86_64")]
    for line in lines {
        use std::arch::x86_64::{_mm_prefetch, _MM_HINT_T0};
        // SAFETY: a hint; an address that is not there is ignored.
        unsafe { _mm_prefetch::<_MM_HINT_T0>(at.cast::<i8>().wrapping_add(*line)) };
    }
    #[cfg(not(target_arch = "x86_64"))]
    let _ = (at, lines);
}

/// How many boxes ahead [`boxes`] asks.
const AHEAD: usize = 12;

/// `list.iter()`, asking for the `lines` of each box a few before.
pub fn boxes<'a, T>(list: &'a [Box<T>], lines: &'static [usize]) -> impl Iterator<Item = &'a T> {
    list.iter().enumerate().map(move |(i, one)| {
        if let Some(next) = list.get(i + AHEAD) {
            fetch::<T>(&raw const **next, lines);
        }
        &**one
    })
}

/// [`boxes`] to write.
pub fn boxes_mut<'a, T>(list: &'a mut [Box<T>], lines: &'static [usize]) -> impl Iterator<Item = &'a mut T> {
    let mut ahead: std::collections::VecDeque<&'a mut Box<T>> = std::collections::VecDeque::with_capacity(AHEAD + 1);
    let mut rest = list.iter_mut();
    std::iter::from_fn(move || {
        while ahead.len() <= AHEAD {
            let Some(next) = rest.next() else { break };
            fetch::<T>(&raw const **next, lines);
            ahead.push_back(next);
        }
        ahead.pop_front().map(|one| &mut **one)
    })
}

/// How many boxes a thread takes at a time in [`gather`].
const TOGETHER: usize = 1024;

/// What `f` makes of each box of `list`, in order, into `out`: the threads
/// that are free share the waiting for the memory. As [`boxes`], it asks for
/// the `lines` of each a few before.
///
/// # Safety
///
/// `f` gets each box once, on any thread and at the same time as others: it
/// may read only plain values of it, nothing with a `Cell` or an `Rc`.
pub unsafe fn gather<T, R: Copy + Send>(
    list: &[Box<T>],
    lines: &'static [usize],
    out: &mut Vec<R>,
    f: impl Fn(usize, *const T) -> R + Sync,
) {
    // SAFETY: as asked, and nothing is written.
    unsafe { through(list.as_ptr(), list.len(), lines, out, |i, one| f(i, one.cast_const())) };
}

/// [`gather`] of some of them, the ones at `which`.
///
/// # Safety
///
/// As [`gather`].
pub unsafe fn gather_some<T, R: Copy + Send>(
    list: &[Box<T>],
    which: &[u32],
    lines: &'static [usize],
    out: &mut Vec<R>,
    f: impl Fn(usize, *const T) -> R + Sync,
) {
    let some: Vec<*const T> = which.iter().map(|i| std::ptr::from_ref(&*list[*i as usize])).collect();
    // SAFETY: as asked, and nothing is written. An address is what a box is.
    unsafe { through(some.as_ptr().cast::<Box<T>>(), some.len(), lines, out, |i, one| f(which[i] as usize, one.cast_const())) };
}

/// [`gather`] to change them.
///
/// # Safety
///
/// As [`gather`]; it may write to plain values too.
pub unsafe fn change<T, R: Copy + Send>(
    list: &mut [Box<T>],
    lines: &'static [usize],
    out: &mut Vec<R>,
    f: impl Fn(usize, *mut T) -> R + Sync,
) {
    // SAFETY: as asked; the list is borrowed to change it.
    unsafe { through(list.as_mut_ptr().cast_const(), list.len(), lines, out, f) };
}

/// # Safety
///
/// As [`change`], for the `len` boxes at `list`.
unsafe fn through<T, R: Copy + Send>(
    list: *const Box<T>,
    len: usize,
    lines: &'static [usize],
    out: &mut Vec<R>,
    f: impl Fn(usize, *mut T) -> R + Sync,
) {
    struct List<T>(*const Box<T>, usize);
    // SAFETY: only the addresses are read here; what is done with them is
    // the caller's promise.
    unsafe impl<T> Sync for List<T> {}
    impl<T> List<T> {
        fn at(&self, i: usize) -> Option<*mut T> {
            // SAFETY: in bounds; a box is the address of what it has.
            (i < self.1).then(|| unsafe { self.0.add(i).cast::<*mut T>().read() })
        }
    }
    out.clear();
    out.reserve(len);
    let list = &List(list, len);
    let mut pieces: Vec<(usize, &mut [std::mem::MaybeUninit<R>])> = out.spare_capacity_mut()[..len]
        .chunks_mut(TOGETHER)
        .enumerate()
        .map(|(n, piece)| (n * TOGETHER, piece))
        .collect();
    for_each(&mut pieces, 1, |(from, piece)| {
        for (n, slot) in piece.iter_mut().enumerate() {
            let i = *from + n;
            if let Some(next) = list.at(i + AHEAD) {
                fetch::<T>(next, lines);
            }
            if let Some(one) = list.at(i) {
                slot.write(f(i, one));
            }
        }
    });
    // SAFETY: every slot of every piece was written: `for_each` returns
    // once all are done, and goes on with a panic instead.
    unsafe { out.set_len(len) };
}

/// Calls `f` once for each of `items`, in no order, on this thread and the
/// ones that are free. `piece` is how many go together: enough that a piece
/// takes tens of microseconds, or passing them around costs more than it
/// saves. A panic in `f` goes on in the caller.
pub fn for_each<T: Send>(items: &mut [T], piece: usize, f: impl Fn(&mut T) + Sync) {
    let piece = piece.max(1);
    let pieces = items.len().div_ceil(piece);
    if pieces <= 1 || cores() == 1 {
        return items.iter_mut().for_each(f);
    }
    /// Where the items are, for threads that take different ones.
    struct Items<T>(*mut T, usize);
    // SAFETY: each piece, a range of its own, is used by one thread.
    unsafe impl<T: Send> Sync for Items<T> {}
    impl<T> Items<T> {
        /// # Safety
        /// `from..to` in bounds and nobody else's.
        #[allow(clippy::mut_from_ref)]
        unsafe fn piece(&self, from: usize, to: usize) -> &mut [T] {
            unsafe { std::slice::from_raw_parts_mut(self.0.add(from), to - from) }
        }
    }
    let all = Items(items.as_mut_ptr(), items.len());
    let run = |n: usize| {
        let from = n * piece;
        // SAFETY: `n` is below `pieces`, and `Loop::next` gives it out once.
        unsafe { all.piece(from, (from + piece).min(all.1)) }.iter_mut().for_each(&f);
    };
    /// # Safety
    /// `closure` points to an `F`.
    unsafe fn call<F: Fn(usize)>(closure: *const (), n: usize) {
        unsafe { (*closure.cast::<F>())(n) }
    }
    fn caller<F: Fn(usize)>(_: &F) -> unsafe fn(*const (), usize) {
        call::<F>
    }
    let work = Arc::new(Loop {
        call: caller(&run),
        closure: (&raw const run).cast(),
        pieces,
        next: AtomicUsize::new(0),
        left: Mutex::new(pieces),
        finished: Condvar::new(),
        panic: Mutex::new(None),
    });
    let helpers = helpers();
    {
        let mut now = lock(&helpers.now);
        now.0 += 1;
        now.1 = Some(work.clone());
    }
    if pieces > helpers.count {
        helpers.begin.notify_all();
    } else {
        (1..pieces).for_each(|_| helpers.begin.notify_one());
    }
    work.work();
    let mut left = lock(&work.left);
    while *left > 0 {
        left = work.finished.wait(left).unwrap_or_else(PoisonError::into_inner);
    }
    drop(left);
    lock(&helpers.now).1 = None;
    let panic = lock(&work.panic).take();
    if let Some(panic) = panic {
        resume_unwind(panic);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn walking_boxes_gives_each_once_and_in_order() {
        for n in [0usize, 1, 5, AHEAD, AHEAD + 1, 100] {
            let mut list: Vec<Box<[usize; 40]>> = (0..n).map(|i| Box::new([i; 40])).collect();
            assert!(boxes(&list, &[0, 64, 256]).map(|b| b[7]).eq(0..n));
            boxes_mut(&mut list, &[0, 64, 256]).for_each(|b| b[7] += 1000);
            assert!(list.iter().map(|b| (b[7], b[6])).eq((0..n).map(|i| (i + 1000, i))));
        }
    }

    #[test]
    fn gathering_gives_what_each_has_in_order() {
        for n in [0usize, 1, AHEAD, TOGETHER - 1, TOGETHER, TOGETHER + 1, 5 * TOGETHER + 77] {
            let list: Vec<Box<[usize; 40]>> = (0..n).map(|i| Box::new([i; 40])).collect();
            let mut out = vec![7usize; 3];
            for _ in 0..3 {
                // SAFETY: plain numbers.
                unsafe { gather(&list, &[0, 128], &mut out, |i, one| (*one)[20] * 2 + i) };
                assert!(out.iter().copied().eq((0..n).map(|i| i * 3)), "{n}");
            }
            let mut list = list;
            let mut old = Vec::new();
            // SAFETY: plain numbers.
            unsafe { change(&mut list, &[0], &mut old, |i, one| std::mem::replace(&mut (*one)[3], i + 5)) };
            assert!(old.into_iter().eq(0..n) && list.iter().enumerate().all(|(i, one)| one[3] == i + 5 && one[4] == i));
        }
    }

    #[test]
    fn gathering_some_is_gathering_all_and_leaving_the_rest() {
        let list: Vec<Box<[usize; 40]>> = (0..3 * TOGETHER + 9).map(|i| Box::new([i; 40])).collect();
        for every in [1usize, 2, 7, 100, usize::MAX] {
            let which: Vec<u32> = (0..list.len()).filter(|i| i % every == every / 3 % every).map(|i| i as u32).collect();
            let mut out = vec![9usize];
            // SAFETY: plain numbers.
            unsafe { gather_some(&list, &which, &[0, 128], &mut out, |i, one| (*one)[20] * 2 + i) };
            assert!(out.into_iter().eq(which.iter().map(|i| *i as usize * 3)), "{every}");
        }
    }

    use std::sync::atomic::AtomicBool;
    use std::time::Duration;

    #[test]
    fn the_memory_is_told_and_grows() {
        let before = peak_memory().unwrap();
        let block = std::hint::black_box(vec![1u8; 200 << 20]);
        let after = peak_memory().unwrap();
        assert!(after >= before.max(block.len() as u64 * 9 / 10), "{before} {after}");
    }

    #[test]
    fn jobs_give_their_results_whoever_does_them() {
        let jobs: Vec<Job<usize>> = (0..200).map(|n| background(move || n * n)).collect();
        // Backwards: the last ones have not begun.
        for (n, job) in jobs.into_iter().enumerate().rev() {
            assert_eq!(job.wait(), Some(n * n));
        }
    }

    #[test]
    fn a_job_is_done_once_and_one_that_panics_gives_nothing() {
        static TIMES: AtomicUsize = AtomicUsize::new(0);
        let job = background(|| TIMES.fetch_add(1, Ordering::Relaxed));
        while !job.is_done() {
            std::thread::sleep(Duration::from_millis(1));
        }
        assert_eq!((job.wait(), TIMES.load(Ordering::Relaxed)), (Some(0), 1));
        assert_eq!(background(|| -> u8 { std::panic::resume_unwind(Box::new("on purpose")) }).wait(), None);
        // The threads go on.
        assert_eq!(background(|| 5).wait(), Some(5));
    }

    #[test]
    fn every_item_once() {
        for count in [0usize, 1, 2, 7, 1000, 1001] {
            for piece in [0, 1, 3, 64, 5000] {
                let mut items: Vec<usize> = (0..count).collect();
                for _ in 0..20 {
                    for_each(&mut items, piece, |v| *v += count);
                }
                assert!(items.iter().enumerate().all(|(n, v)| *v == n + 20 * count), "{count} by {piece}");
            }
        }
    }

    #[test]
    fn more_than_one_thread_takes_part() {
        if cores() == 1 {
            return;
        }
        // Each piece waits a moment for the other to be going on too. The
        // other tests want the helpers as well, so it may take a few tries.
        let together = AtomicBool::new(false);
        for _ in 0..200 {
            let begun = AtomicUsize::new(0);
            for_each(&mut [(), ()], 1, |()| {
                begun.fetch_add(1, Ordering::AcqRel);
                let since = std::time::Instant::now();
                while since.elapsed() < Duration::from_millis(20) {
                    if begun.load(Ordering::Acquire) == 2 {
                        together.store(true, Ordering::Release);
                        return;
                    }
                    std::thread::yield_now();
                }
            });
            if together.load(Ordering::Acquire) {
                return;
            }
        }
        panic!("one thread did it all");
    }

    #[test]
    fn a_panic_reaches_the_caller_after_the_others_finish() {
        let mut items: Vec<u32> = (0..100).collect();
        let result = catch_unwind(AssertUnwindSafe(|| {
            for_each(&mut items, 1, |v| {
                if *v == 3 {
                    std::panic::resume_unwind(Box::new("on purpose"));
                }
                *v = 200;
            });
        }));
        assert!(result.is_err());
        assert!(items.iter().enumerate().all(|(n, v)| *v == if n == 3 { 3 } else { 200 }));
        for_each(&mut items, 1, |v| *v = 7);
        assert!(items.iter().all(|v| *v == 7));
    }

    /// Two threads that share out their loops at the same time (tests, or a
    /// loop inside another) both finish.
    #[test]
    fn loops_at_the_same_time_and_inside_others() {
        std::thread::scope(|s| {
            for _ in 0..4 {
                s.spawn(|| {
                    for _ in 0..200 {
                        let mut items = [[1u32; 8]; 16];
                        for_each(&mut items, 1, |row| for_each(row, 1, |v| *v += 1));
                        assert!(items.iter().flatten().all(|v| *v == 2));
                    }
                });
            }
        });
    }
}
