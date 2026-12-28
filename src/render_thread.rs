//! draw thread: only it waits on the gpu, the swapchain and the queue.
//!
//! at most one job is open at a time. the main loop learns the job's end through `fd()`.

use crate::abi::Rect;
use crate::stats::{FrameTimes, now_ns};
use crate::vk::shot::Shot;
use crate::vk::{Draw, Upload};
use ash::vk;
use std::io;
use std::os::fd::RawFd;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::thread::JoinHandle;

/// a frame ready to be drawn.
pub struct Job {
    pub frame: u64,
    pub size: (u32, u32),
    pub uploads: Vec<Upload>,
    /// the clients' images, each one once.
    pub foreign: Vec<vk::Image>,
    pub draws: Vec<Draw>,
    /// if we drive the screens, the frames stay here with their targets; the lists above are empty.
    pub scan: Vec<Shot>,
    /// the parts drawn separately for those taking screen captures.
    pub shots: Vec<Shot>,
    /// the area that may differ from the previous frame.
    pub damage: Rect,
    pub start_ns: u64,
}

// carries only the vulkan handles; keeps the objects they show alive until the main loop finishes the job.
unsafe impl Send for Job {}

#[derive(Debug, PartialEq)]
pub enum Presented {
    /// given to the screen and finished on the gpu.
    Shown { submitted_ns: u64 },
    /// no image available; the same job is tried again.
    NoImage,
    /// uploads were done but could not be presented: a new frame is needed.
    Retry,
    /// the gpu device was lost: the server and device must be set up again.
    Lost,
}

/// the side that does the drawing and presenting. lives on the draw thread and is destroyed there.
pub trait Presenter: Send {
    /// called once on the draw thread, before the first job.
    fn started(&mut self) {}

    /// returns when the gpu job is done. with no image it returns `NoImage`; while waiting for the gpu
    /// it must check `quit` often. the frame may go to the screen, but if work is still running (capture)
    /// `drawn` is called.
    /// it must check `quit` often. the frame may go to the screen, but if work is still running (capture)
    fn present(
        &mut self,
        job: &Job,
        quit: &AtomicBool,
        drawn: &dyn Fn(),
    ) -> Result<Presented, String>;
}

pub struct Done {
    pub frame: u64,
    pub result: Result<Presented, String>,
    pub times: FrameTimes,
}

#[derive(Default)]
struct State {
    job: Option<Job>,
    done: Option<Done>,
    /// `drawn` was called.
    drawn: bool,
}

struct Shared {
    state: Mutex<State>,
    wake: Condvar,
    /// written under a lock so the wakeup is not missed; reading it needs no lock.
    quit: AtomicBool,
    eventfd: RawFd,
}

impl Shared {
    /// wakes the main loop.
    fn signal(&self) {
        let one = 1u64;
        unsafe { libc::write(self.eventfd, (&raw const one).cast(), 8) };
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl Drop for Shared {
    fn drop(&mut self) {
        unsafe { libc::close(self.eventfd) };
    }
}

pub struct RenderThread {
    shared: Arc<Shared>,
    thread: Option<JoinHandle<()>>,
    busy: bool,
}

impl RenderThread {
    pub fn spawn(mut presenter: Box<dyn Presenter>) -> io::Result<RenderThread> {
        let eventfd = unsafe { libc::eventfd(0, libc::EFD_CLOEXEC | libc::EFD_NONBLOCK) };
        if eventfd < 0 {
            return Err(io::Error::last_os_error());
        }
        let shared = Arc::new(Shared {
            state: Mutex::default(),
            wake: Condvar::new(),
            quit: AtomicBool::new(false),
            eventfd,
        });
        let thread = std::thread::Builder::new()
            .name("zp-render".into())
            .spawn({
                let shared = shared.clone();
                move || run(&shared, &mut *presenter)
            })?;
        Ok(RenderThread {
            shared,
            thread: Some(thread),
            busy: false,
        })
    }

    /// readable once the job is done; `take_done` clears it.
    pub fn fd(&self) -> RawFd {
        self.shared.eventfd
    }

    /// a job was sent and its result has not been taken yet.
    pub fn busy(&self) -> bool {
        self.busy
    }

    /// returns at once. not called while a job is open.
    pub fn submit(&mut self, job: Job) {
        assert!(!self.busy, "previous frame is still in flight");
        self.busy = true;
        self.shared.lock().job = Some(job);
        self.shared.wake.notify_one();
    }

    /// the frame of the running job became ready to present; said once.
    pub fn take_drawn(&mut self) -> bool {
        std::mem::take(&mut self.shared.lock().drawn)
    }

    pub fn take_done(&mut self) -> Option<Done> {
        let mut count = 0u64;
        unsafe { libc::read(self.shared.eventfd, (&raw mut count).cast(), 8) };
        let done = self.shared.lock().done.take()?;
        self.busy = false;
        Some(done)
    }
}

impl Drop for RenderThread {
    /// waits for the running frame; then deleting the textures is safe.
    fn drop(&mut self) {
        {
            let _state = self.shared.lock();
            self.shared.quit.store(true, Relaxed);
        }
        self.shared.wake.notify_one();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn run(shared: &Shared, presenter: &mut dyn Presenter) {
    presenter.started();
    loop {
        let mut state = shared.lock();
        let job = loop {
            if shared.quit.load(Relaxed) {
                return;
            }
            match state.job.take() {
                Some(job) => break job,
                None => {
                    state = shared
                        .wake
                        .wait(state)
                        .unwrap_or_else(PoisonError::into_inner)
                }
            }
        };
        drop(state);

        let result = loop {
            let drawn = || {
                shared.lock().drawn = true;
                shared.signal();
            };
            match presenter.present(&job, &shared.quit, &drawn) {
                Ok(Presented::NoImage) if !shared.quit.load(Relaxed) => continue,
                result => break result,
            }
        };
        let done_ns = now_ns();
        let submitted_ns = match result {
            Ok(Presented::Shown { submitted_ns }) => submitted_ns,
            _ => done_ns,
        };
        let times = FrameTimes {
            start_ns: job.start_ns,
            submitted_ns,
            done_ns,
        };
        shared.lock().done = Some(Done {
            frame: job.frame,
            result,
            times,
        });
        shared.signal();
    }
}
