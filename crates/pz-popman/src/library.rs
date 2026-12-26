//! The [`Native`] library, and the thread its worker half can run in.
//!
//! In the original the main thread and `MapCollisionDataJNI`'s hand each
//! other batches through queues inside the library. Here a pass of the
//! worker has the whole library with it: what the main thread has to say
//! meanwhile waits for it to come back ([`Library::tell`]), and only who
//! needs an answer waits too ([`Library::get`]). The library sees the same
//! calls in the same order as with the passes in line.

use crate::manager::Pass;
use crate::native::{Clock, Native};
use std::sync::mpsc::{Receiver, Sender, TryRecvError};
use std::thread::JoinHandle;

type Told = Box<dyn FnOnce(&mut Native) + Send>;

/// `MapCollisionData.MCDThread`.
struct Worker {
    work: Sender<(Box<Native>, Pass)>,
    done: Receiver<(Box<Native>, Pass)>,
    handle: JoinHandle<()>,
}

impl Worker {
    fn start() -> std::io::Result<Worker> {
        let (work, inbox) = std::sync::mpsc::channel::<(Box<Native>, Pass)>();
        let (outbox, done) = std::sync::mpsc::channel();
        let handle = std::thread::Builder::new().name("MapCollisionDataJNI".into()).spawn(move || {
            while let Ok((mut native, mut pass)) = inbox.recv() {
                pass.run(&mut native);
                if outbox.send((native, pass)).is_err() {
                    break;
                }
            }
        })?;
        Ok(Worker { work, done, handle })
    }

    /// The thread is gone, and the library with it: its panic goes on here.
    fn died(self) -> ! {
        match self.handle.join() {
            Err(panic) => std::panic::resume_unwind(panic),
            Ok(()) => unreachable!("the population's thread ends with its channels"),
        }
    }
}

/// See the module doc.
pub struct Library {
    /// `None` while the thread is at a pass.
    native: Option<Box<Native>>,
    thread: Option<Worker>,
    told: Vec<Told>,
    /// The last pass, until [`Library::take_pass`].
    pass: Option<Pass>,
    clock: Clock,
}

impl Library {
    pub fn new(native: Native) -> Library {
        Library { clock: native.gs.clock.clone(), native: Some(Box::new(native)), thread: None, told: Vec::new(), pass: None }
    }

    /// Runs the passes in their own thread from now on. Without a thread
    /// to be had, all stays as it was.
    pub fn run_in_thread(&mut self) {
        if self.thread.is_none() {
            match Worker::start() {
                Ok(t) => self.thread = Some(t),
                Err(e) => eprintln!("ERROR: MapCollisionDataJNI: {e}"),
            }
        }
    }

    /// `System.currentTimeMillis()`.
    pub fn now(&self) -> i64 {
        (self.clock)()
    }

    /// The library, once the pass the thread is at is over.
    pub fn get(&mut self) -> &mut Native {
        if self.native.is_none() {
            let back = self.thread.as_ref().and_then(|t| t.done.recv().ok());
            self.back(back);
        }
        self.native.as_mut().expect("nobody has it")
    }

    /// Whether the thread is still at its pass.
    pub fn is_busy(&mut self) -> bool {
        if self.native.is_none() {
            let back = match self.thread.as_ref().expect("only the thread takes the library").done.try_recv() {
                Err(TryRecvError::Empty) => return true,
                back => back.ok(),
            };
            self.back(back);
        }
        false
    }

    /// Makes a call that has no answer: now, or as soon as the library is
    /// back from its pass.
    pub fn tell(&mut self, call: impl FnOnce(&mut Native) + Send + 'static) {
        match &mut self.native {
            Some(native) => call(native),
            None => self.told.push(Box::new(call)),
        }
    }

    fn back(&mut self, back: Option<(Box<Native>, Pass)>) {
        let Some((mut native, pass)) = back else {
            self.thread.take().expect("only the thread takes the library").died()
        };
        for call in self.told.drain(..) {
            call(&mut native);
        }
        self.native = Some(native);
        self.pass = Some(pass);
    }

    /// Runs a pass: here, or in the thread.
    pub(crate) fn run(&mut self, mut pass: Pass) {
        self.get();
        let Some(thread) = &self.thread else {
            pass.run(self.native.as_mut().expect("nobody has it"));
            self.pass = Some(pass);
            return;
        };
        let native = self.native.take().expect("nobody has it");
        if thread.work.send((native, pass)).is_err() {
            self.back(None);
        }
    }

    /// The last pass, the first time it is asked for after it is over.
    pub(crate) fn take_pass(&mut self) -> Option<Pass> {
        self.pass.take()
    }
}
