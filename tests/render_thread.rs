//! draw thread, with a fake server.

mod common;

use common::*;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering::SeqCst};
use std::time::{Duration, Instant};
use zeppelin::abi::Source;
use zeppelin::render_thread::{Job, Presented, Presenter, RenderThread};

struct Fake<F>(F);

impl<F: FnMut(&Job) -> Result<Presented, String> + Send> Presenter for Fake<F> {
    fn present(&mut self, job: &Job, _: &AtomicBool, _: &dyn Fn()) -> Result<Presented, String> {
        (self.0)(job)
    }
}

fn spawn(f: impl FnMut(&Job) -> Result<Presented, String> + Send + 'static) -> RenderThread {
    RenderThread::spawn(Box::new(Fake(f))).unwrap()
}

fn job(frame: u64) -> Job {
    Job {
        frame,
        size: (1, 1),
        uploads: vec![],
        foreign: vec![],
        draws: vec![],
        scan: Vec::new(),
        shots: vec![],
        damage: Default::default(),
        start_ns: 0,
    }
}

fn slow(ms: u64) -> impl FnMut(&Job) -> Result<Presented, String> + Send {
    move |_| {
        std::thread::sleep(Duration::from_millis(ms));
        Ok(Presented::Shown { submitted_ns: 1 })
    }
}

fn wait_done(r: &mut RenderThread) -> zeppelin::render_thread::Done {
    let mut p = libc::pollfd {
        fd: r.fd(),
        events: libc::POLLIN,
        revents: 0,
    };
    assert_eq!(unsafe { libc::poll(&mut p, 1, 5000) }, 1);
    r.take_done().unwrap()
}

#[test]
fn main_thread_never_waits() {
    let mut r = spawn(slow(200));
    let (mut s, mut c) = pair();
    let start = Instant::now();
    r.submit(job(1));
    c.send(1, 0, &[2]);
    settle(&mut s);
    assert_eq!(c.recv().len(), 2);
    assert!(r.busy());
    assert!(
        start.elapsed() < Duration::from_millis(100),
        "{:?}",
        start.elapsed()
    );
}

#[test]
fn done_wakes_epoll() {
    unsafe extern "C" fn woken(_: *mut Source, _: u32) {}
    let mut r = spawn(slow(30));
    let (mut s, _c) = pair();
    s.turn(0).unwrap();
    let mut source = Source { handler: woken };
    s.watch(r.fd(), &mut source).unwrap();
    r.submit(job(7));
    let start = Instant::now();
    s.turn(1000).unwrap();
    assert!(start.elapsed() < Duration::from_millis(500));
    let done = r.take_done().unwrap();
    assert_eq!(
        (done.frame, done.result),
        (7, Ok(Presented::Shown { submitted_ns: 1 }))
    );
    assert!(!r.busy());
    // after reading, the loop doesn't wake for nothing.
    let start = Instant::now();
    s.turn(50).unwrap();
    assert!(start.elapsed() >= Duration::from_millis(45));
}

#[test]
fn error_is_delivered_once() {
    let mut r = spawn(|_| Err("bozuk".into()));
    r.submit(job(1));
    assert_eq!(wait_done(&mut r).result, Err("bozuk".into()));
    assert!(r.take_done().is_none());
}

#[test]
fn missing_image_retries_the_same_job() {
    let mut tries = 0;
    let mut r = spawn(move |j| {
        assert_eq!(j.frame, 5);
        tries += 1;
        Ok(if tries < 4 {
            Presented::NoImage
        } else {
            Presented::Retry
        })
    });
    r.submit(job(5));
    assert_eq!(wait_done(&mut r).result, Ok(Presented::Retry));
}

#[test]
fn drop_joins_running_job() {
    let finished = Arc::new(AtomicU32::new(0));
    let seen = finished.clone();
    let mut r = spawn(move |_| {
        std::thread::sleep(Duration::from_millis(100));
        seen.fetch_add(1, SeqCst);
        Ok(Presented::Retry)
    });
    r.submit(job(1));
    std::thread::sleep(Duration::from_millis(20));
    drop(r);
    assert_eq!(finished.load(SeqCst), 1);
}

#[test]
fn drop_gives_up_on_a_missing_image() {
    let mut r = spawn(|_| {
        std::thread::sleep(Duration::from_millis(5));
        Ok(Presented::NoImage)
    });
    r.submit(job(1));
    std::thread::sleep(Duration::from_millis(20));
    let start = Instant::now();
    drop(r);
    assert!(start.elapsed() < Duration::from_millis(200));
}

#[test]
#[should_panic(expected = "in flight")]
fn second_job_is_refused() {
    let mut r = spawn(slow(50));
    r.submit(job(1));
    r.submit(job(2));
}
