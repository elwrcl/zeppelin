//! buffers whose gpu work isn't finished are not waited for.

mod common;

use common::blt::Blt;
use common::*;
use std::os::fd::{AsFd, AsRawFd};
use std::sync::Arc;
use std::time::{Duration, Instant};
use zeppelin::compose::{self, BACKGROUND};
use zeppelin::config::{Action, Config, Width};
use zeppelin::dmabuf::XRGB8888;
use zeppelin::pacing::Pacing;
use zeppelin::seat::Seat;
use zeppelin::server::Server;
use zeppelin::shell::Shell;
use zeppelin::vk::export::Exported;
use zeppelin::vk::import::VkImporter;
use zeppelin::vk::offscreen::Offscreen;
use zeppelin::vk::{Gpu, GpuKind};

const N: u32 = 64;
const SIZE: (u32, u32) = (200, 150);
const Y_TILED: u64 = 0x100_0000_0000_0002;

struct Setup {
    gpu: Arc<Gpu>,
    target: Offscreen,
    s: Box<Server>,
    c: RawClient,
    ids: Ids,
    dmabuf: u32,
    window: u32,
}

fn setup() -> Setup {
    let gpu = Gpu::new(GpuKind::Hasvk, &[], true).unwrap();
    let target = Offscreen::new(&gpu, SIZE.0, SIZE.1).unwrap();
    let (mut s, mut c) = pair();
    s.set_importer(Box::new(VkImporter::new(&gpu).unwrap()))
        .unwrap();
    let ids = c.bind_all();
    let dmabuf = c.bind(ids.registry, 4, "zwp_linux_dmabuf_v1", 4);
    let window = c.window(&mut s, &ids);
    c.recv();
    Setup {
        gpu,
        target,
        s,
        c,
        ids,
        dmabuf,
        window,
    }
}

impl Setup {
    fn buffer(&mut self, size: u32, gray: u8) -> (Exported, u32) {
        let e = Exported::new(&self.gpu, size, size, XRGB8888, Y_TILED).unwrap();
        e.fill(&[gray, gray, gray, 0].repeat((size * size) as usize))
            .unwrap();
        let (params, b) = (self.c.id(), self.c.id());
        self.c.send(self.dmabuf, 1, &[params]);
        let m = [(Y_TILED >> 32) as u32, Y_TILED as u32];
        let body = [0, e.planes[0].0, e.planes[0].1, m[0], m[1]];
        self.c.send_fd(params, 1, &body, e.fd.as_raw_fd());
        self.c.send(params, 3, &[b, size, size, XRGB8888, 0]);
        (e, b)
    }

    fn commit(&mut self, b: u32) {
        self.c.attach(self.window, b);
        self.c.commit(self.window);
        settle(&mut self.s);
    }

    /// gray value of the middle pixel.
    fn frame(&mut self) -> u8 {
        let f = compose::frame(&mut self.s, &self.gpu, SIZE);
        let out = self
            .target
            .render(&f.uploads, &f.foreign, &f.draws, BACKGROUND)
            .unwrap();
        settle(&mut self.s);
        out[(SIZE.1 / 2 * SIZE.0 + SIZE.0 / 2) as usize * 4]
    }

    fn released(&mut self) -> Vec<u32> {
        settle(&mut self.s);
        let m = self.c.recv();
        assert_eq!(error_of(&m), None);
        m.iter()
            .filter(|m| m.op == 0 && m.body.is_empty())
            .map(|m| m.id)
            .collect()
    }
}

fn is_ready(e: &Exported) -> bool {
    let mut p = libc::pollfd {
        fd: e.fd.as_raw_fd(),
        events: libc::POLLIN,
        revents: 0,
    };
    unsafe { libc::poll(&mut p, 1, 0) == 1 }
}

fn wait_ready(e: &Exported) {
    let mut p = libc::pollfd {
        fd: e.fd.as_raw_fd(),
        events: libc::POLLIN,
        revents: 0,
    };
    assert_eq!(unsafe { libc::poll(&mut p, 1, 5000) }, 1);
}

/// about 300 ms.
const LONG: u32 = 180;

#[test]
fn unfinished_buffer_keeps_old_content() {
    let mut t = setup();
    let (_a, a) = t.buffer(N, 10);
    t.commit(a);
    assert_eq!(t.frame(), 10);
    let (eb, b) = t.buffer(N, 20);
    Blt::open().stall(eb.fd.as_fd(), LONG);
    t.commit(b);
    let start = Instant::now();
    let mut shown = 0;
    while start.elapsed() < Duration::from_millis(100) {
        let hazirlik = Instant::now();
        compose::frame(&mut t.s, &t.gpu, SIZE);
        assert!(
            hazirlik.elapsed() < Duration::from_millis(20),
            "beklememeli"
        );
        assert_eq!(t.frame(), 10);
        shown += 1;
    }
    assert!(!is_ready(&eb), "test work is too short");
    assert!(shown > 3, "{shown}");
    assert_eq!(t.released(), [0u32; 0]);
    wait_ready(&eb);
    assert_eq!(t.frame(), 20);
    assert_eq!(t.released(), [a]);
    assert_eq!(t.gpu.validation_errors(), 0);
}

#[test]
fn readiness_wakes_the_loop() {
    let mut t = setup();
    let (e, b) = t.buffer(N, 20);
    Blt::open().stall(e.fd.as_fd(), LONG);
    t.commit(b);
    compose::frame(&mut t.s, &t.gpu, SIZE);
    t.s.core.dirty = 0;
    let start = Instant::now();
    unsafe extern "C" fn keep(_: *mut zeppelin::abi::Core) {}
    t.s.core.hooks.render = keep;
    t.s.turn(3000).unwrap();
    assert!(
        start.elapsed() < Duration::from_millis(2000),
        "{:?}",
        start.elapsed()
    );
    assert!(is_ready(&e));
    assert_eq!(t.s.core.dirty, 1);
    assert_eq!(t.frame(), 20);
}

/// a newer frame that is ready doesn't wait for an unfinished older one; the older one never shows again.
#[test]
fn ready_frame_overtakes_an_unfinished_one() {
    let mut t = setup();
    let (_a, a) = t.buffer(N, 10);
    t.commit(a);
    t.frame();
    let (eb, b) = t.buffer(N, 20);
    let (_c, c) = t.buffer(N, 30);
    Blt::open().stall(eb.fd.as_fd(), LONG);
    t.commit(b);
    assert_eq!(t.frame(), 10);
    t.commit(c);
    assert_eq!(t.frame(), 30);
    let mut back = t.released();
    back.sort_unstable();
    assert_eq!(back, [a, b]);
    wait_ready(&eb);
    settle(&mut t.s);
    assert_eq!(t.frame(), 30, "an old frame that finishes late does not come back");
}

#[test]
fn size_changes_with_its_content() {
    let mut t = setup();
    let (_a, a) = t.buffer(N, 10);
    t.commit(a);
    t.frame();
    let (eb, b) = t.buffer(2 * N, 20);
    Blt::open().stall(eb.fd.as_fd(), LONG);
    t.commit(b);
    let f = compose::frame(&mut t.s, &t.gpu, SIZE);
    assert_eq!(f.draws[0].push.dst[2..], [N as f32; 2]);
    wait_ready(&eb);
    let f = compose::frame(&mut t.s, &t.gpu, SIZE);
    assert_eq!(f.draws[0].push.dst[2..], [2.0 * N as f32; 2]);
}

#[test]
fn shm_waits_behind_an_unfinished_dmabuf() {
    let mut t = setup();
    let (eb, b) = t.buffer(N, 20);
    Blt::open().stall(eb.fd.as_fd(), LONG);
    t.commit(b);
    t.frame();
    let shm = Shm::new(4096);
    shm.write(0, &[70; 4096]);
    let pool = t.c.pool(&t.ids, &shm);
    let s = t.c.buffer(pool, 0, 32, 32, XRGB);
    t.commit(s);
    assert_eq!(t.frame(), 0x2e, "nothing to show yet");
    wait_ready(&eb);
    assert_eq!(t.frame(), 70);
}

#[test]
fn stuck_client_does_not_stop_others() {
    let mut t = setup();
    let (eb, b) = t.buffer(N, 20);
    Blt::open().stall(eb.fd.as_fd(), LONG);
    t.commit(b);
    let mut other = connect(&mut t.s);
    let ids = other.bind_all();
    let shm = Shm::new(4096);
    let pool = other.pool(&ids, &shm);
    let window = other.window(&mut t.s, &ids);
    let buffer = other.buffer(pool, 0, 32, 32, XRGB);
    for i in 1..=10u8 {
        shm.write(0, &[i; 4096]);
        other.attach(window, buffer);
        other.damage_buffer(window, 0, 0, 32, 32);
        other.commit(window);
        settle(&mut t.s);
        assert_eq!(t.frame(), i);
    }
    assert!(!is_ready(&eb), "test work is too short");
}

/// a game can give two frames before the screen refreshes once. if only the last one were waited for, the first
/// one to finish would be dropped and that refresh would pass empty.
#[test]
fn earlier_frame_is_shown_while_the_newest_is_unfinished() {
    let mut t = setup();
    let blt = Blt::open();
    let (_a, a) = t.buffer(N, 10);
    t.commit(a);
    assert_eq!(t.frame(), 10);
    let ((eb, b), (ec, c)) = (t.buffer(N, 20), t.buffer(N, 30));
    blt.stall(eb.fd.as_fd(), 60);
    blt.stall(ec.fd.as_fd(), LONG);
    t.commit(b);
    t.commit(c);
    assert_eq!(t.frame(), 10);
    assert!(t.released().is_empty());
    wait_ready(&eb);
    settle(&mut t.s);
    assert_eq!(t.frame(), 20);
    assert!(!is_ready(&ec), "test work is too short");
    assert_eq!(t.released(), [a]);
    wait_ready(&ec);
    settle(&mut t.s);
    assert_eq!(t.frame(), 30);
    assert_eq!(t.released(), [b]);
}

/// if both are finished, the newer one shows and the older returns at once.
#[test]
fn finished_frames_are_skipped_to_the_newest() {
    let mut t = setup();
    let blt = Blt::open();
    let (_a, a) = t.buffer(N, 10);
    t.commit(a);
    t.frame();
    let ((eb, b), (ec, c)) = (t.buffer(N, 20), t.buffer(N, 30));
    blt.stall(eb.fd.as_fd(), 20);
    blt.stall(ec.fd.as_fd(), 20);
    t.commit(b);
    t.commit(c);
    wait_ready(&eb);
    wait_ready(&ec);
    settle(&mut t.s);
    assert_eq!(t.frame(), 30);
    let mut back = t.released();
    back.sort_unstable();
    assert_eq!(back, [a, b]);
}

/// the time stops when the frame finishes; the time we look is not counted. otherwise a light panel would look heavy
/// and get slowed down.
#[test]
fn waiting_for_our_frame_is_not_gpu_time() {
    let mut t = setup();
    let blt = Blt::open();
    for i in 0..10 {
        let (e, b) = t.buffer(N, i);
        blt.stall(e.fd.as_fd(), 1);
        t.commit(b);
        wait_ready(&e);
        settle(&mut t.s);
        std::thread::sleep(Duration::from_millis(14));
        assert_eq!(t.frame(), i);
    }
    let s = unsafe { &**t.s.surfaces().last().unwrap() };
    assert!(s.gpu_ms < 6.0, "{} ms", s.gpu_ms);
}

/// a window never drawn (a game on another area) must not freeze without a buffer.
#[test]
fn unseen_window_gets_its_finished_frames_back() {
    let mut t = setup();
    let all: Vec<_> = (0..3).map(|i| t.buffer(N, i)).collect();
    for (_, b) in &all {
        t.commit(*b);
    }
    assert_eq!(t.released(), [all[0].1, all[1].1]);
}

/// while the same job draws the second screen, the buffer in the first's frame that has not yet been given to the gpu
/// doesn't change and doesn't return to the client.
#[test]
fn content_of_an_unsubmitted_frame_is_kept() {
    let mut t = setup();
    let ((_a, a), (_b, b)) = (t.buffer(N, 10), t.buffer(N, 20));
    t.commit(a);
    assert_eq!(t.frame(), 10);
    let first = compose::frame(&mut t.s, &t.gpu, SIZE);
    drop(first);
    t.s.composed = vec![Default::default()];
    t.commit(b);
    assert_eq!(t.frame(), 10);
    assert!(t.released().is_empty());
    t.s.composed.clear();
    assert_eq!(t.frame(), 20);
    assert_eq!(t.released(), [a]);
}

/// a client with many buffers can't make us wait forever: the ones in between are dropped.
#[test]
fn waiting_frames_are_bounded() {
    let mut t = setup();
    let blt = Blt::open();
    let all: Vec<_> = (0..8).map(|i| t.buffer(N, 20 + i)).collect();
    for (e, b) in &all {
        blt.stall(e.fd.as_fd(), 20);
        t.commit(*b);
    }
    assert_eq!(t.released().len(), 4);
    let (last, _) = all.last().unwrap();
    wait_ready(last);
    settle(&mut t.s);
    assert_eq!(t.frame(), 27);
}

#[test]
fn destroying_a_waiting_buffer_is_safe() {
    let count = || std::fs::read_dir("/proc/self/fd").unwrap().count();
    let mut t = setup();
    let blt = Blt::open();
    // vulkan opens its own fds on first use.
    let (e, b) = t.buffer(N, 1);
    t.commit(b);
    t.frame();
    drop(e);
    let before = count();
    for round in 0..3 {
        let surface = t.c.window(&mut t.s, &t.ids);
        let (e, b) = t.buffer(N, 20);
        blt.stall(e.fd.as_fd(), 60);
        t.c.attach(surface, b);
        t.c.commit(surface);
        settle(&mut t.s);
        t.frame();
        t.c.send(b, 0, &[]);
        if round == 1 {
            // the whole client goes with its role objects.
            t.c = connect(&mut t.s);
            t.ids = t.c.bind_all();
            t.dmabuf = t.c.bind(t.ids.registry, 4, "zwp_linux_dmabuf_v1", 4);
            settle(&mut t.s);
            t.window = t.c.window(&mut t.s, &t.ids);
        } else {
            let top = t.c.next_id;
            let _ = top;
            t.c.attach(surface, 0);
            t.c.commit(surface);
            settle(&mut t.s);
        }
        wait_ready(&e);
        settle(&mut t.s);
        t.frame();
    }
    t.s.empty_trash();
    assert!(count() <= before + 1, "{} > {before}", count());
    assert_eq!(t.gpu.validation_errors(), 0);
}

#[test]
fn unmapped_window_gives_its_buffer_back() {
    let mut t = setup();
    let (_a, a) = t.buffer(N, 10);
    t.commit(a);
    assert_eq!(t.frame(), 10);
    t.commit(0);
    assert_eq!(t.frame(), 0x2e);
    assert_eq!(t.released(), [a]);
}

#[test]
fn deferred_permission_comes_when_the_work_is_done() {
    let mut t = setup();
    t.s.pacing = Pacing::On;
    let (e, b) = t.buffer(N, 20);
    // let it be learned that it's heavy.
    Blt::open().stall(e.fd.as_fd(), LONG);
    t.commit(b);
    t.frame();
    wait_ready(&e);
    assert_eq!(t.frame(), 20);
    // another window is moving on the desktop.
    let shm = Shm::new(4096);
    let pool = t.c.pool(&t.ids, &shm);
    let other = t.c.window(&mut t.s, &t.ids);
    let (e, b) = t.buffer(N, 30);
    let cb = t.c.id();
    t.c.send(t.window, 3, &[cb]);
    Blt::open().stall(e.fd.as_fd(), 60);
    t.commit(b);
    let small = t.c.buffer(pool, 0, 8, 8, XRGB);
    t.c.attach(other, small);
    t.c.commit(other);
    settle(&mut t.s);
    t.frame();
    t.c.recv();
    compose::frame_shown(&mut t.s, 1);
    compose::release_deferred(&mut t.s);
    settle(&mut t.s);
    assert_eq!(t.c.recv(), [], "no permission while work runs");
    wait_ready(&e);
    t.frame();
    t.c.recv();
    compose::release_deferred(&mut t.s);
    settle(&mut t.s);
    let m = t.c.recv();
    assert!(m.iter().any(|m| (m.id, m.op) == (cb, 0)), "{m:?}");
}

/// two windows side by side: the left heavy one, the right (focused) one light and moving.
struct Pair {
    t: Setup,
    other: u32,
    small: u32,
    now: u64,
    heavy: Exported,
    buffer: u32,
}

fn heavy_beside_light() -> Pair {
    let mut t = setup();
    let mut config = Config::default();
    config.layout.default_width = Width::Proportion(0.5);
    t.s.shell = Some(Box::new(Shell::new(&config, 0)));
    t.s.seat = Some(Box::new(Seat::new(&config.input).unwrap()));
    t.s.pacing = Pacing::Auto;
    let (first, a) = t.buffer(N, 20);
    let (heavy, buffer) = t.buffer(N, 30);
    Blt::open().stall(first.fd.as_fd(), LONG);
    t.commit(a);
    let shm = Shm::new(4096);
    let pool = t.c.pool(&t.ids, &shm);
    let small = t.c.buffer(pool, 0, 8, 8, XRGB);
    let mut p = Pair {
        t,
        other: 0,
        small,
        now: 0,
        heavy,
        buffer,
    };
    p.step();
    wait_ready(&first); // learns that it is heavy
    p.step();
    p.other = p.t.c.window(&mut p.t.s, &p.t.ids);
    p.move_other();
    p.step();
    p.step();
    p
}

impl Pair {
    fn step(&mut self) {
        self.now += 3_000_000_000;
        self.t.s.step(self.now, SIZE);
        self.t.frame();
    }

    fn move_other(&mut self) {
        self.t.c.attach(self.other, self.small);
        self.t.c.commit(self.other);
        settle(&mut self.t.s);
    }

    /// the heavy window sends a long frame; the id returned is its frame permission.
    fn send_heavy(&mut self) -> u32 {
        let cb = self.t.c.id();
        self.t.c.send(self.t.window, 3, &[cb]);
        Blt::open().stall(self.heavy.fd.as_fd(), 60);
        self.t.commit(self.buffer);
        cb
    }

    fn allowed(&mut self, cb: u32) -> bool {
        settle(&mut self.t.s);
        let events = self.t.c.recv();
        events.iter().any(|m| (m.id, m.op) == (cb, 0))
    }
}

#[test]
fn focused_heavy_window_is_never_deferred() {
    let mut p = heavy_beside_light();
    assert!(p.t.s.act(&Action::FocusColumnLeft));
    p.step();
    p.move_other();
    let cb = p.send_heavy();
    p.t.frame();
    compose::frame_shown(&mut p.t.s, 1);
    assert!(!is_ready(&p.heavy), "work must still be running");
    assert!(p.allowed(cb));
}

#[test]
fn heavy_window_yields_when_focus_leaves() {
    let mut p = heavy_beside_light();
    p.move_other();
    let cb = p.send_heavy();
    p.t.frame();
    compose::frame_shown(&mut p.t.s, 1);
    assert!(!is_ready(&p.heavy), "work must still be running");
    assert!(!p.allowed(cb));
    // when focus comes back, waiting for the job to finish is not expected.
    assert!(p.t.s.act(&Action::FocusColumnLeft));
    compose::release_deferred(&mut p.t.s);
    assert!(!is_ready(&p.heavy), "work must still be running");
    assert!(p.allowed(cb));
}

#[test]
fn heavy_window_yields_to_scrolling() {
    let mut p = heavy_beside_light();
    std::thread::sleep(Duration::from_millis(120)); // the light window stopped
    let cb = p.send_heavy();
    // columns started to swap; focus is still on the light window.
    assert!(p.t.s.act(&Action::MoveColumnLeft));
    p.t.frame();
    compose::frame_shown(&mut p.t.s, 1);
    assert!(!is_ready(&p.heavy), "work must still be running");
    assert!(!p.allowed(cb));
}
