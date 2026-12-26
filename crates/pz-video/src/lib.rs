//! Video playback behind `zombie.core.textures.VideoTexture`.
//!
//! The game's natives live in `libbink64` (`BinkManager` / `BinkVideo` over
//! RAD's Bink SDK). [`VideoManager`] is that layer: integer video ids, the
//! JNI methods' semantics, and the frame buffer `getCurrentFrameData`
//! returns. What it does was read from `libbink64` and checked against the
//! game's Bink library run as a black box:
//!
//! - `openVideo` opens the file and returns ids 1, 2, ... (a failed open
//!   returns -1 and uses no id). The frame buffer is
//!   `align16(width * 4) * height + 16` bytes.
//! - `processFrameAsync` starts decoding the current frame; while it runs,
//!   `getCurrentFrameData` still copies the last completed frame.
//! - `isReadyForNewFrame` (`BinkWait() == 0`): the first call after opening
//!   is ready; after that frames are paced at the file's frame rate. A
//!   caller slower than the frame rate gets one frame per ready call
//!   (playback slows down); `shouldSkipFrame` never asks to drop frames.
//! - `nextFrame` advances `FrameNum` and wraps from the last frame to 1;
//!   `isEndOfVideo` is `FrameNum == Frames`.
//! - `closeVideo` does nothing there (the native method body is empty);
//!   here it gives the memory back, as nobody has the id any more.
//!
//! [`bink1`] decodes the pictures. The sound tracks of a file are skipped.
//! Asynchronous frames are decoded and turned into RGBA in a thread of
//! their own, so a video costs the game's thread one copy per frame.

pub mod bink;
pub mod bink1;
pub mod yuv;

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::Path;
use std::rc::Rc;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use bink::{BinkFile, Header};

/// A Bink video bitstream decoder.
pub trait FrameDecoder: Send {
    /// Decodes the video data of frame `index` (0-based, `key` from the
    /// frame index) on top of the previous frame.
    fn decode(&mut self, index: u32, video: &[u8], key: bool) -> Result<(), String>;
    /// The last decoded frame.
    fn planes(&self) -> Option<yuv::FramePlanes<'_>>;
}

/// The decoder for a file's video, or `None` when it cannot be decoded
/// (the oldest and the newest revision of Bink 1, which the game has none
/// of).
pub fn decoder_for(header: &Header) -> Option<Box<dyn FrameDecoder>> {
    Some(Box::new(bink1::Bink1::new(header)?))
}

type DecoderFactory = Box<dyn Fn(&Header) -> Option<Box<dyn FrameDecoder>>>;
type Clock = Rc<dyn Fn() -> Duration>;

/// What decoding a frame needs. It moves to the decoding thread and back.
struct Work {
    file: BinkFile,
    decoder: Box<dyn FrameDecoder>,
    /// The last frame this decoded, as RGBA.
    rgba: Vec<u8>,
    decoded: bool,
}

fn pitch(h: &Header) -> usize {
    (h.width as usize * 4 + 15) & !15
}

impl Work {
    /// `BinkDoFrame`: decodes frame `frame_num` (1-based). A frame that
    /// cannot be read or decoded keeps the one before.
    fn decode(&mut self, frame_num: u32) {
        let i = frame_num - 1;
        self.decoded = false;
        let key = self.file.index[i as usize].key;
        let Ok(data) = self.file.read_frame(i) else { return };
        let Ok(p) = bink::split_packet(&data, self.file.header.audio.len()) else { return };
        if self.decoder.decode(i, p.video, key).is_err() {
            return;
        }
        if let Some(p) = self.decoder.planes() {
            yuv::copy_rgba(&p, &mut self.rgba, pitch(&self.file.header));
            self.decoded = true;
        }
    }
}

enum Decoding {
    Idle(Box<Work>),
    /// It comes back when the frame is done.
    Busy(mpsc::Receiver<Box<Work>>),
    /// The decoding thread died with it.
    Lost,
}

/// `BinkVideo`: one open file.
struct Video {
    header: Header,
    work: Decoding,
    /// `BINK.FrameNum`, 1-based.
    frame_num: u32,
    /// When `frame_num` may be shown; `None` before the first wait.
    due: Option<Duration>,
    period: Duration,
    /// The last completed frame.
    buffer: Vec<u8>,
}

impl Video {
    /// Waits for the frame being decoded, `timeout` at most. Whether none
    /// is any more.
    fn finish(&mut self, timeout: Option<Duration>) -> bool {
        let Decoding::Busy(back) = &self.work else { return true };
        let work = match timeout {
            Some(t) => match back.recv_timeout(t) {
                Err(mpsc::RecvTimeoutError::Timeout) => return false,
                r => r.ok(),
            },
            None => back.recv().ok(),
        };
        self.take_back(work);
        true
    }

    fn take_back(&mut self, work: Option<Box<Work>>) {
        self.work = match work {
            Some(mut w) => {
                if w.decoded {
                    std::mem::swap(&mut self.buffer, &mut w.rgba);
                    w.decoded = false;
                }
                Decoding::Idle(w)
            }
            None => Decoding::Lost,
        };
    }

    fn decode_now(&mut self) {
        self.finish(None);
        if let Decoding::Idle(mut w) = std::mem::replace(&mut self.work, Decoding::Lost) {
            w.decode(self.frame_num);
            self.take_back(Some(w));
        }
    }

    fn decode_apart(&mut self, thread: &mpsc::Sender<Job>) {
        self.finish(None);
        if let Decoding::Idle(work) = std::mem::replace(&mut self.work, Decoding::Lost) {
            let (done, back) = mpsc::channel();
            self.work = match thread.send(Job { work, frame: self.frame_num, done }) {
                Ok(()) => Decoding::Busy(back),
                Err(mpsc::SendError(job)) => Decoding::Idle(job.work),
            };
        }
    }
}

/// A frame to decode.
struct Job {
    work: Box<Work>,
    frame: u32,
    done: mpsc::Sender<Box<Work>>,
}

/// The decoding thread; it ends with its last sender.
fn decoding_thread() -> mpsc::Sender<Job> {
    let (jobs, queue) = mpsc::channel::<Job>();
    let _ = std::thread::Builder::new().name("video".into()).spawn(move || {
        for mut job in queue {
            job.work.decode(job.frame);
            // A video closed meanwhile wants nothing back.
            let _ = job.done.send(job.work);
        }
    });
    jobs
}

/// `BinkManager`: open videos by id.
pub struct VideoManager {
    last_id: i32,
    videos: HashMap<i32, Video>,
    clock: Clock,
    decoders: DecoderFactory,
    /// Started by the first asynchronous frame.
    thread: Option<mpsc::Sender<Job>>,
}

impl Default for VideoManager {
    fn default() -> Self {
        let start = Instant::now();
        VideoManager {
            last_id: 0,
            videos: HashMap::new(),
            clock: Rc::new(move || start.elapsed()),
            decoders: Box::new(decoder_for),
            thread: None,
        }
    }
}

impl VideoManager {
    pub fn new() -> Self {
        Self::default()
    }

    /// Replaces the clock frame pacing reads (default: wall time since the
    /// manager was created). Headless runs use it to step video time.
    pub fn set_clock(&mut self, clock: impl Fn() -> Duration + 'static) {
        self.clock = Rc::new(clock);
    }

    /// Replaces the decoder lookup (tests).
    pub fn set_decoders(&mut self, f: impl Fn(&Header) -> Option<Box<dyn FrameDecoder>> + 'static) {
        self.decoders = Box::new(f);
    }

    fn now(&self) -> Duration {
        (self.clock)()
    }

    /// `openVideo(path)`: the new id, or -1.
    pub fn open_video(&mut self, path: &str) -> i32 {
        match BinkFile::open(Path::new(path)) {
            Ok(f) => self.open_file(f),
            Err(_) => -1,
        }
    }

    /// `openVideo` for an already opened container.
    pub fn open_file(&mut self, file: BinkFile) -> i32 {
        let Some(decoder) = (self.decoders)(&file.header) else { return -1 };
        let header = file.header.clone();
        let blank = vec![0; pitch(&header) * header.height as usize + 16];
        let period = Duration::from_secs_f64(header.frame_period());
        self.last_id += 1;
        let id = self.last_id;
        let work = Box::new(Work { file, decoder, rgba: blank.clone(), decoded: false });
        let video = Video { header, work: Decoding::Idle(work), frame_num: 1, due: None, period, buffer: blank };
        self.videos.insert(id, video);
        id
    }

    /// `isReadyForNewFrame(id)`.
    pub fn is_ready_for_new_frame(&mut self, id: i32) -> bool {
        let now = self.now();
        let Some(v) = self.videos.get_mut(&id) else { return false };
        match v.due {
            None => {
                v.due = Some(now);
                true
            }
            Some(due) => now >= due,
        }
    }

    /// `processFrame(id)`: decodes the current frame now.
    pub fn process_frame(&mut self, id: i32) {
        if let Some(v) = self.videos.get_mut(&id) {
            v.decode_now();
        }
    }

    /// `processFrameAsync(id)`: starts decoding the current frame.
    pub fn process_frame_async(&mut self, id: i32) {
        if let Some(v) = self.videos.get_mut(&id) {
            let thread = self.thread.get_or_insert_with(decoding_thread);
            v.decode_apart(thread);
        }
    }

    /// `processFrameAsyncWait(id, ms)`: waits for the decode started by
    /// [`Self::process_frame_async`], forever when `timeout_ms` is negative.
    pub fn process_frame_async_wait(&mut self, id: i32, timeout_ms: i32) -> bool {
        let timeout = u64::try_from(timeout_ms).ok().map(Duration::from_millis);
        self.videos.get_mut(&id).is_some_and(|v| v.finish(timeout))
    }

    /// `nextFrame(id)`: the next frame (wrapping to 1 after the last),
    /// due one frame period after the current one.
    pub fn next_frame(&mut self, id: i32) {
        let now = self.now();
        let Some(v) = self.videos.get_mut(&id) else { return };
        v.finish(None);
        v.frame_num = if v.frame_num >= v.header.frames { 1 } else { v.frame_num + 1 };
        if let Some(due) = v.due {
            v.due = Some((due + v.period).max(now));
        }
    }

    /// `shouldSkipFrame(id)`: the library never asked to skip in the
    /// measured runs (slow callers slow playback instead).
    pub fn should_skip_frame(&mut self, id: i32) -> bool {
        !self.videos.contains_key(&id)
    }

    /// `isEndOfVideo(id)`: `FrameNum == Frames`.
    pub fn is_end_of_video(&mut self, id: i32) -> bool {
        self.videos.get(&id).is_none_or(|v| v.frame_num == v.header.frames)
    }

    /// `closeVideo(id)`.
    pub fn close_video(&mut self, id: i32) {
        self.videos.remove(&id);
    }

    /// `getCurrentFrameData(id)`: the last completed frame, as RGBA rows of
    /// `align16(width * 4)` bytes.
    pub fn current_frame_data(&self, id: i32) -> Option<&[u8]> {
        self.videos.get(&id).map(|v| v.buffer.as_slice())
    }

    /// `getFrameDataSize(id)`: `width * height * 4`.
    pub fn frame_data_size(&self, id: i32) -> i32 {
        self.videos.get(&id).map_or(0, |v| (v.header.width * v.header.height * 4) as i32)
    }

    /// `BINK.FrameNum` (1-based), for inspection.
    pub fn frame_num(&self, id: i32) -> Option<u32> {
        self.videos.get(&id).map(|v| v.frame_num)
    }

    /// The video's header, for inspection.
    pub fn header(&self, id: i32) -> Option<&Header> {
        self.videos.get(&id).map(|v| &v.header)
    }
}

thread_local! {
    static MANAGER: RefCell<VideoManager> = RefCell::new(VideoManager::new());
}

/// `BinkManager.GetInstance()`.
pub fn with_manager<R>(f: impl FnOnce(&mut VideoManager) -> R) -> R {
    MANAGER.with(|m| f(&mut m.borrow_mut()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;
    use std::io::Cursor;
    use std::sync::{Arc, Mutex};

    /// A decoder whose frame is a flat grey of the frame's first video
    /// byte, so copies show which frame was decoded.
    struct Flat {
        w: usize,
        h: usize,
        y: Vec<u8>,
        c: Vec<u8>,
        decoded: DecodeLog,
    }

    impl FrameDecoder for Flat {
        fn decode(&mut self, index: u32, video: &[u8], _key: bool) -> Result<(), String> {
            self.decoded.lock().unwrap().push(index);
            self.y.fill(video[0]);
            Ok(())
        }
        fn planes(&self) -> Option<yuv::FramePlanes<'_>> {
            if self.decoded.lock().unwrap().is_empty() {
                return None;
            }
            let cw = self.w.div_ceil(2);
            Some(yuv::FramePlanes {
                width: self.w,
                height: self.h,
                y: yuv::Plane { data: &self.y, pitch: self.w },
                cr: yuv::Plane { data: &self.c, pitch: cw },
                cb: yuv::Plane { data: &self.c, pitch: cw },
                a: None,
            })
        }
    }

    /// A 4x2 file of `n` frames (frame i's video byte is 16 + 20 * i) at
    /// 30 fps, a manager stepping a shared clock, and the decode log.
    type DecodeLog = Arc<Mutex<Vec<u32>>>;

    fn setup(n: u32) -> (VideoManager, Rc<Cell<Duration>>, DecodeLog, i32) {
        let mut pkts = Vec::new();
        for i in 0..n {
            let mut p = 0u32.to_le_bytes().to_vec();
            p.push(16 + 20 * i as u8);
            pkts.push((i == 0, p));
        }
        let bytes = bink::tests::build(b'i', 4, 2, &[(48000, 0x7000)], &pkts);
        let mut m = VideoManager::new();
        let t = Rc::new(Cell::new(Duration::ZERO));
        let t2 = t.clone();
        m.set_clock(move || t2.get());
        let log = DecodeLog::default();
        let l2 = log.clone();
        m.set_decoders(move |h| {
            let (w, ht) = (h.width as usize, h.height as usize);
            Some(Box::new(Flat {
                w,
                h: ht,
                y: vec![0; w * ht],
                c: vec![128; w.div_ceil(2) * ht.div_ceil(2)],
                decoded: l2.clone(),
            }))
        });
        let f = BinkFile::from_source(Box::new(Cursor::new(bytes))).unwrap();
        let id = m.open_file(f);
        (m, t, log, id)
    }

    fn shown(m: &mut VideoManager, id: i32) -> u8 {
        m.current_frame_data(id).unwrap()[0]
    }

    /// `VideoTexture.RenderFrameAsync`'s native calls; true when a frame
    /// was uploaded.
    fn render_frame_async(m: &mut VideoManager, id: i32) -> Option<u8> {
        if !m.is_ready_for_new_frame(id) {
            return None;
        }
        if m.process_frame_async_wait(id, 1000) {
            while m.should_skip_frame(id) {
                m.next_frame(id);
                m.process_frame_async(id);
                m.process_frame_async_wait(id, -1);
            }
            m.next_frame(id);
            m.process_frame_async(id);
        }
        Some(shown(m, id))
    }

    #[test]
    fn ids_and_failed_opens() {
        let mut m = VideoManager::new();
        assert_eq!(m.open_video("/nonexistent/file.bik"), -1);
        let (mut m2, _, _, id) = setup(3);
        assert_eq!(id, 1);
        let bytes = bink::tests::build(b'i', 4, 2, &[], &[(true, vec![1])]);
        let f = BinkFile::from_source(Box::new(Cursor::new(bytes))).unwrap();
        assert_eq!(m2.open_file(f), 2);
        // Without a decoder the open fails and uses no id.
        let bytes = bink::tests::build(b'i', 4, 2, &[], &[(true, vec![1])]);
        m.set_decoders(|_| None);
        let f = BinkFile::from_source(Box::new(Cursor::new(bytes))).unwrap();
        assert_eq!(m.open_file(f), -1);
        assert_eq!(m.frame_data_size(1), 0);
        assert_eq!(m2.frame_data_size(1), 32);
        // align16(4 * 4) * 2 + 16
        assert_eq!(m2.current_frame_data(1).unwrap().len(), 48);
    }

    #[test]
    fn async_copies_lag_the_decode_in_flight() {
        let (mut m, t, log, id) = setup(3);
        // LoadVideoFile starts decoding frame 1.
        m.process_frame_async(id);
        // Nobody waited for it yet: the buffer is still blank.
        assert_eq!(shown(&mut m, id), 0);
        // First RenderFrame: ready at once; frame 1 completes and is shown
        // while frame 2 decodes.
        let grey = |y: u8| yuv_grey(y);
        assert_eq!(render_frame_async(&mut m, id), Some(grey(16)));
        assert_eq!(m.frame_num(id), Some(2));
        // Not due yet.
        t.set(Duration::from_millis(10));
        assert_eq!(render_frame_async(&mut m, id), None);
        t.set(Duration::from_millis(34));
        assert_eq!(render_frame_async(&mut m, id), Some(grey(36)));
        assert_eq!(m.frame_num(id), Some(3));
        assert!(m.is_end_of_video(id));
        t.set(Duration::from_millis(67));
        assert_eq!(render_frame_async(&mut m, id), Some(grey(56)));
        // Wrapped to the first frame.
        assert_eq!(m.frame_num(id), Some(1));
        assert!(!m.is_end_of_video(id));
        // And the first frame again is on its way.
        assert!(m.process_frame_async_wait(id, -1));
        assert_eq!(*log.lock().unwrap(), vec![0, 1, 2, 0]);
    }

    #[test]
    fn slow_callers_get_one_frame_per_call() {
        let (mut m, t, _, id) = setup(10);
        m.process_frame_async(id);
        assert!(render_frame_async(&mut m, id).is_some());
        // Ten periods late: still only one frame advanced per call, and the
        // next frame is due right away.
        t.set(Duration::from_millis(340));
        assert!(render_frame_async(&mut m, id).is_some());
        assert_eq!(m.frame_num(id), Some(3));
        assert!(render_frame_async(&mut m, id).is_some());
        assert_eq!(m.frame_num(id), Some(4));
        // Then paced again from now.
        assert!(render_frame_async(&mut m, id).is_none());
        t.set(Duration::from_millis(340 + 34));
        assert!(render_frame_async(&mut m, id).is_some());
    }

    #[test]
    fn sync_path_decodes_then_advances() {
        let (mut m, _, log, id) = setup(2);
        // RenderFrame with useAsync false.
        assert!(m.is_ready_for_new_frame(id));
        m.process_frame(id);
        m.next_frame(id);
        assert_eq!(shown(&mut m, id), yuv_grey(16));
        assert_eq!(*log.lock().unwrap(), vec![0]);
        assert!(m.is_end_of_video(id));
        m.close_video(id);
        assert!(m.frame_num(id).is_none());
        assert!(!m.process_frame_async_wait(id, 0));
    }

    /// The red byte `copy_rgba` gives a flat grey `y` at dither 0.
    fn yuv_grey(y: u8) -> u8 {
        let yp = [y];
        let c = [128u8];
        let p = yuv::FramePlanes {
            width: 1,
            height: 1,
            y: yuv::Plane { data: &yp, pitch: 1 },
            cr: yuv::Plane { data: &c, pitch: 1 },
            cb: yuv::Plane { data: &c, pitch: 1 },
            a: None,
        };
        let mut out = [0u8; 4];
        yuv::copy_rgba(&p, &mut out, 4);
        out[0]
    }

    #[test]
    fn game_videos_play() {
        let Some(dir) = std::env::var_os("PZ_GAME_DIR") else { return };
        let p = Path::new(&dir).join("media/videos/title_screen_background.bik");
        let mut m = VideoManager::new();
        let id = m.open_video(p.to_str().unwrap());
        assert_eq!(id, 1);
        m.process_frame(id);
        assert!(m.current_frame_data(id).unwrap().chunks(4).any(|p| p[0] != p[1]));
    }
}
