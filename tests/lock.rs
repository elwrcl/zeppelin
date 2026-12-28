//! screen lock: while locked the desktop is never visible by any path, and input is not taken; only the one
//! that set the lock can open it.

mod common;

use common::*;
use std::sync::Arc;
use zeppelin::abi::Surface;
use zeppelin::backend::{Mode, OutputInfo};
use zeppelin::compose;
use zeppelin::config::Config;
use zeppelin::keyboard::keysym;
use zeppelin::permit::Answer;
use zeppelin::screens::OutputId;
use zeppelin::seat::{BoundKey, KeyResult, Seat};
use zeppelin::server::Server;
use zeppelin::shell::Shell;
use zeppelin::vk::offscreen::Offscreen;
use zeppelin::vk::{Gpu, GpuKind, Pass};

const A: (&str, u32, u32) = ("A-1", 320, 200);
const B: (&str, u32, u32) = ("B-1", 400, 240);
const CONFIG: &str = r#"
layout { gaps 0; struts { left 0; right 0; top 0; bottom 0; }; default-column-width { proportion 1.0; }; }
output "A-1" { position x=0 y=0; }
output "B-1" { position x=320 y=0; }
"#;
const KEY_A: u32 = 30;
/// `ext_session_lock_v1` events.
const LOCKED: u32 = 0;
const FINISHED: u32 = 1;
const NONE: [u32; 0] = [];
const APP: u8 = 77;
const COVER: u8 = 200;

struct Desk {
    s: Box<Server>,
    gpu: Arc<Gpu>,
    now: u64,
}

struct App {
    c: RawClient,
    ids: Ids,
    shm: Shm,
    pool: u32,
    used: i32,
    manager: u32,
    outputs: Vec<u32>,
    pointer: u32,
    keyboard: u32,
    log: Vec<Msg>,
}

#[derive(Clone, Copy)]
struct Cover {
    surface: u32,
    id: u32,
    ptr: *mut Surface,
}

fn info((name, width, height): (&str, u32, u32)) -> OutputInfo {
    let mode = Mode {
        width,
        height,
        mhz: 60_000,
    };
    OutputInfo {
        name: name.into(),
        mode,
        modes: vec![mode],
        ..OutputInfo::default()
    }
}

fn desk() -> Desk {
    let gpu = Gpu::new(GpuKind::Llvmpipe, &[], true).unwrap();
    let mut s = Server::new().unwrap();
    let (config, _) = Config::parse(CONFIG).unwrap();
    s.shell = Some(Box::new(Shell::new(&config, 0)));
    s.seat = Some(Box::new(Seat::new(&config.input).unwrap()));
    s.set_outputs(&[info(A), info(B)]);
    s.with_seat(|seat, s| {
        seat.focus_gained(s, &[]);
        seat.motion(s, 10.0, 10.0, 1);
    });
    Desk { s, gpu, now: 0 }
}

impl Desk {
    fn app(&mut self) -> App {
        let mut c = connect(&mut self.s);
        let ids = c.bind_all();
        let shm = Shm::new(1 << 24);
        let pool = c.pool(&ids, &shm);
        let manager = c.bind(ids.registry, 27, "ext_session_lock_manager_v1", 1);
        let first = c.bind(ids.registry, 8, "wl_output", 4);
        let b = 1000 + self.id(B).0;
        let second = c.bind(ids.registry, b, "wl_output", 4);
        let seat = c.bind(ids.registry, 5, "wl_seat", 7);
        let (pointer, keyboard) = (c.id(), c.id());
        c.send(seat, 0, &[pointer]);
        c.send(seat, 1, &[keyboard]);
        let mut a = App {
            c,
            ids,
            shm,
            pool,
            used: 0,
            manager,
            outputs: vec![first, second],
            pointer,
            keyboard,
            log: Vec::new(),
        };
        a.read(self);
        a
    }

    fn id(&self, (name, ..): (&str, u32, u32)) -> OutputId {
        let all = self.s.shell.as_ref().unwrap().outputs();
        all.iter().find(|s| s.info.name == name).unwrap().id
    }

    fn step(&mut self) {
        settle(&mut self.s);
        self.now += 3_000_000_000;
        self.s.advance(self.now);
        settle(&mut self.s);
    }

    /// the screen image; a frame is not counted as shown yet.
    fn draw(&mut self, output: (&str, u32, u32)) -> Vec<u8> {
        let id = self.id(output);
        let f = compose::frame_on(&mut self.s, &self.gpu, id).unwrap();
        let mut target = Offscreen::new(&self.gpu, output.1, output.2).unwrap();
        let pass = Pass {
            uploads: &f.uploads,
            foreign: &f.foreign,
            draws: &f.draws,
            clear: compose::BACKGROUND,
            damage: None,
        };
        let out = target.render_with(&pass, &f.shots).unwrap();
        assert_eq!(self.gpu.validation_errors(), 0);
        out
    }

    fn show(&mut self, output: (&str, u32, u32)) -> Vec<u8> {
        let out = self.draw(output);
        let id = self.id(output);
        compose::frame_shown_on(&mut self.s, id, 1);
        settle(&mut self.s);
        out
    }

    fn sees(&mut self, output: (&str, u32, u32), gray: u8) -> bool {
        let out = self.show(output);
        out.as_chunks::<4>().0.iter().any(|p| p[..3] == [gray; 3])
    }

    fn motion(&mut self, x: f64, y: f64) {
        self.s.with_seat(|seat, s| seat.motion(s, x, y, 1));
    }

    fn click(&mut self) {
        self.s.with_seat(|seat, s| {
            seat.button(s, 0x110, true, 1);
            seat.button(s, 0x110, false, 1);
        });
    }

    fn key(&mut self) -> Option<KeyResult> {
        let r = self.s.with_seat(|seat, s| seat.key(s, KEY_A, true, 1));
        self.s.with_seat(|seat, s| seat.key(s, KEY_A, false, 1));
        r
    }

    fn focus(&mut self) -> Option<*mut Surface> {
        self.step();
        self.s.seat.as_ref().unwrap().keyboard_focus()
    }
}

impl App {
    fn read(&mut self, d: &mut Desk) {
        settle(&mut d.s);
        let m = self.c.recv();
        assert_eq!(error_of(&m), None);
        self.log.extend(m);
    }

    /// events for `id` since the last read; the log is emptied.
    fn take(&mut self, d: &mut Desk, id: u32) -> Vec<u32> {
        self.read(d);
        let all = std::mem::take(&mut self.log);
        all.iter().filter(|m| m.id == id).map(|m| m.op).collect()
    }

    fn error(&mut self, d: &mut Desk) -> Option<(u32, u32)> {
        settle(&mut d.s);
        error_of(&self.c.recv())
    }

    fn fill(&mut self, surface: u32, (w, h): (i32, i32), gray: u8) {
        let px = [gray, gray, gray, 255].repeat((w * h) as usize);
        self.shm.write(self.used as u64, &px);
        let b = self.c.buffer(self.pool, self.used, w, h, ARGB);
        self.used += w * h * 4;
        self.c.attach(surface, b);
        self.c.damage_buffer(surface, 0, 0, w, h);
        self.c.commit(surface);
    }

    fn window(&mut self, d: &mut Desk) -> *mut Surface {
        let surface = self.c.window(&mut d.s, &self.ids);
        let ptr = *d.s.surfaces().last().unwrap();
        self.fill(surface, (320, 200), APP);
        self.read(d);
        d.step();
        d.step();
        ptr
    }

    fn lock(&mut self, d: &mut Desk) -> u32 {
        let id = self.c.id();
        self.c.send(self.manager, 1, &[id]);
        settle(&mut d.s);
        id
    }

    /// the `n`th screen's lock surface; not drawn yet.
    fn cover(&mut self, d: &mut Desk, lock: u32, n: usize) -> (Cover, Option<Msg>) {
        let (surface, id) = (self.c.surface(&self.ids), self.c.id());
        self.c.send(lock, 1, &[id, surface, self.outputs[n]]);
        self.read(d);
        let ptr = *d.s.surfaces().last().unwrap();
        let i = self.log.iter().rposition(|m| (m.id, m.op) == (id, 0));
        let configure = i.map(|i| self.log.remove(i));
        (Cover { surface, id, ptr }, configure)
    }

    fn covered(&mut self, d: &mut Desk, lock: u32, n: usize) -> Cover {
        let (cover, m) = self.cover(d, lock, n);
        let b = m.expect("configure yok").body;
        self.c.send(cover.id, 1, &[b[0]]);
        self.fill(cover.surface, (b[1] as i32, b[2] as i32), COVER);
        self.read(d);
        cover
    }

    /// a lock that has closed both screens and been confirmed.
    fn locked(&mut self, d: &mut Desk) -> (u32, [Cover; 2]) {
        let lock = self.lock(d);
        let covers = [self.covered(d, lock, 0), self.covered(d, lock, 1)];
        d.step();
        d.show(A);
        d.show(B);
        assert_eq!(self.take(d, lock), [LOCKED]);
        (lock, covers)
    }
}

#[test]
fn locked_is_said_after_every_output_is_covered() {
    let mut d = desk();
    let mut a = d.app();
    a.window(&mut d);
    assert!(d.sees(A, APP));
    let mut l = d.app();
    let lock = l.lock(&mut d);
    assert!(d.s.lock.is_locked());
    assert_eq!(l.take(&mut d, lock), NONE);
    // a frame drawn before locking doesn't count even if it comes out now.
    let id = d.id(A);
    compose::frame_shown_on(&mut d.s, id, 1);
    assert!(!d.sees(B, APP));
    assert_eq!(l.take(&mut d, lock), NONE);
    // the lock surface doesn't exist yet: the desktop still isn't visible.
    d.draw(A);
    assert_eq!(l.take(&mut d, lock), NONE, "drawn but not shown");
    assert!(!d.sees(A, APP));
    assert_eq!(l.take(&mut d, lock), [LOCKED]);
    d.show(A);
    assert_eq!(l.take(&mut d, lock), NONE);
}

#[test]
fn each_output_shows_its_own_lock_surface() {
    let mut d = desk();
    let mut a = d.app();
    a.window(&mut d);
    let mut l = d.app();
    let lock = l.lock(&mut d);
    let (_, m) = l.cover(&mut d, lock, 1);
    assert_eq!(m.unwrap().body[1..], [400, 240]);
    l.covered(&mut d, lock, 0);
    d.motion(500.0, 100.0); // the cursor is drawn in software
    let out = d.show(A);
    assert!(out.as_chunks::<4>().0.iter().all(|p| p[..3] == [COVER; 3]));
    assert!(!d.sees(B, COVER));
    // a window opened while locked isn't visible either.
    a.window(&mut d);
    assert!(!d.sees(A, APP) && !d.sees(B, APP));
}

#[test]
fn unlock_brings_the_desktop_and_focus_back() {
    let mut d = desk();
    let mut a = d.app();
    let w = a.window(&mut d);
    assert_eq!(d.focus(), Some(w));
    let mut l = d.app();
    let (lock, covers) = l.locked(&mut d);
    assert_eq!(d.focus(), Some(covers[0].ptr));
    l.c.send(lock, 2, &[]);
    l.read(&mut d);
    assert!(!d.s.lock.is_locked());
    assert_eq!(d.focus(), Some(w));
    assert!(d.sees(A, APP) && !d.sees(A, COVER));
    for c in covers {
        l.c.send(c.id, 0, &[]);
        l.c.send(c.surface, 0, &[]);
    }
    l.read(&mut d);
    // Yeniden kilitlenebilir.
    let (_, covers) = l.locked(&mut d);
    assert_eq!(d.focus(), Some(covers[0].ptr));
}

#[test]
fn input_reaches_only_the_lock_surface() {
    let mut d = desk();
    let mut a = d.app();
    a.window(&mut d);
    d.motion(50.0, 50.0);
    let mut l = d.app();
    l.locked(&mut d);
    a.read(&mut d);
    a.log.clear();
    d.motion(60.0, 60.0);
    d.click();
    d.key();
    d.motion(500.0, 60.0);
    d.click();
    a.read(&mut d);
    let mine = |m: &&Msg| m.id == a.pointer || m.id == a.keyboard;
    assert_eq!(
        a.log.iter().filter(mine).count(),
        0,
        "the input leaked into the window"
    );
    l.read(&mut d);
    let got = |id: u32, op: u32| l.log.iter().filter(|m| (m.id, m.op) == (id, op)).count();
    assert_eq!((got(l.pointer, 3), got(l.keyboard, 3)), (4, 2));
}

#[test]
fn shortcuts_need_permission_while_locked() {
    let mut d = desk();
    let sym = keysym("a").unwrap();
    let bind = |d: &mut Desk, when_locked| {
        d.s.with_seat(|seat, _| {
            seat.binds.clear();
            seat.binds.push(BoundKey {
                mods: Default::default(),
                sym,
                when_locked,
            });
        });
    };
    bind(&mut d, false);
    assert_eq!(d.key(), Some(KeyResult::Bound(0)));
    let mut l = d.app();
    l.locked(&mut d);
    assert_ne!(d.key(), Some(KeyResult::Bound(0)));
    bind(&mut d, true);
    assert_eq!(d.key(), Some(KeyResult::Bound(0)));
}

#[test]
fn dead_locker_leaves_the_screen_locked() {
    let mut d = desk();
    let mut a = d.app();
    let w = a.window(&mut d);
    let mut l = d.app();
    l.locked(&mut d);
    drop(l);
    settle(&mut d.s);
    assert!(d.s.lock.is_abandoned());
    for o in [A, B] {
        let out = d.show(o);
        assert!(!out.as_chunks::<4>().0.iter().any(|p| p[..3] == [APP; 3]));
        let first = out[..4].to_vec();
        assert!(
            out.as_chunks::<4>().0.iter().any(|p| p[..] != first[..]),
            "no explanation"
        );
    }
    d.motion(50.0, 50.0);
    d.click();
    d.key();
    assert_eq!(d.focus(), None);
    // doesn't open while we're in the terminal.
    assert!(d.s.rescue_lock().is_err());
    assert!(d.s.lock.is_locked());
    d.s.away = true;
    d.s.rescue_lock().unwrap();
    d.s.away = false;
    assert_eq!(d.focus(), Some(w));
    assert!(d.sees(A, APP));
}

#[test]
fn rescue_is_refused_while_the_locker_lives() {
    let mut d = desk();
    d.s.away = true;
    assert!(d.s.rescue_lock().is_err());
    let mut l = d.app();
    l.lock(&mut d);
    assert!(d.s.rescue_lock().is_err());
    assert!(d.s.lock.is_locked());
}

#[test]
fn new_locker_takes_over_from_a_dead_one() {
    let mut d = desk();
    let mut l = d.app();
    l.locked(&mut d);
    drop(l);
    settle(&mut d.s);
    let mut m = d.app();
    let lock = m.lock(&mut d);
    assert_eq!(m.take(&mut d, lock), [LOCKED]);
    m.covered(&mut d, lock, 0);
    assert!(d.sees(A, COVER));
    m.c.send(lock, 2, &[]);
    m.read(&mut d);
    assert!(!d.s.lock.is_locked());
}

#[test]
fn second_locker_is_refused() {
    let mut d = desk();
    let mut l = d.app();
    let (_, covers) = l.locked(&mut d);
    let mut m = d.app();
    let lock = m.lock(&mut d);
    let (_, configure) = m.cover(&mut d, lock, 0);
    assert!(configure.is_none());
    assert_eq!(m.take(&mut d, lock), [FINISHED]);
    m.c.send(lock, 0, &[]);
    m.read(&mut d);
    drop(m);
    settle(&mut d.s);
    assert!(d.s.lock.is_locked() && !d.s.lock.is_abandoned());
    assert_eq!(d.focus(), Some(covers[0].ptr));
}

#[test]
fn unknown_program_is_asked_about() {
    let mut d = desk();
    d.s.permits = asking();
    let mut l = d.app();
    let client = d.s.core.clients;
    d.s.identify(client, program("sahte"));
    let lock = l.lock(&mut d);
    d.step();
    assert!(!d.s.lock.is_locked());
    answer(&mut d.s, Answer::Deny);
    d.step();
    assert_eq!(l.take(&mut d, lock), [FINISHED]);
    assert!(!d.s.lock.is_locked());
}

#[test]
fn unplugged_output_does_not_hold_the_lock_back() {
    let mut d = desk();
    let mut l = d.app();
    let lock = l.lock(&mut d);
    l.covered(&mut d, lock, 0);
    d.show(A);
    assert_eq!(l.take(&mut d, lock), NONE);
    d.s.set_outputs(&[info(A)]);
    assert_eq!(l.take(&mut d, lock), [LOCKED]);
    // a screen connected while locked doesn't show the desktop.
    d.s.set_outputs(&[info(A), info(B)]);
    let mut a = d.app();
    a.window(&mut d);
    assert!(!d.sees(B, APP) && !d.sees(A, APP));
}

#[test]
fn resized_output_gets_a_new_configure() {
    let mut d = desk();
    let mut l = d.app();
    let (_, covers) = l.locked(&mut d);
    l.log.clear();
    d.s.set_outputs(&[info(("A-1", 640, 400)), info(B)]);
    l.read(&mut d);
    let m = l.log.iter().rfind(|m| m.id == covers[0].id).unwrap();
    assert_eq!(m.body[1..], [640, 400]);
}

#[test]
fn another_terminal_does_not_hold_the_lock_back() {
    let mut d = desk();
    let mut l = d.app();
    d.s.away = true;
    let lock = l.lock(&mut d);
    assert_eq!(l.take(&mut d, lock), [LOCKED]);
}

#[test]
fn protocol_errors() {
    type Case = fn(&mut Desk, &mut App, u32) -> (u32, u32);
    let cases: [(&str, Case); 7] = [
        ("open before approval", |_, l, lock| {
            l.c.send(lock, 2, &[]);
            (lock, 1)
        }),
        ("kilitliyken yok etme", |d, l, lock| {
            d.show(A);
            d.show(B);
            l.c.send(lock, 0, &[]);
            (lock, 0)
        }),
        ("two surfaces on the same screen", |d, l, lock| {
            l.cover(d, lock, 0);
            let (s, id) = (l.c.surface(&l.ids), l.c.id());
            l.c.send(lock, 1, &[id, s, l.outputs[0]]);
            (lock, 3)
        }),
        ("commit without approval", |d, l, lock| {
            let (c, _) = l.cover(d, lock, 0);
            l.fill(c.surface, (320, 200), 1);
            (c.id, 0)
        }),
        ("wrong size", |d, l, lock| {
            let (c, m) = l.cover(d, lock, 0);
            l.c.send(c.id, 1, &[m.unwrap().body[0]]);
            l.fill(c.surface, (100, 100), 1);
            (c.id, 2)
        }),
        ("empty commit", |d, l, lock| {
            let c = l.covered(d, lock, 0);
            l.c.attach(c.surface, 0);
            l.c.commit(c.surface);
            (c.id, 1)
        }),
        ("bilinmeyen seri", |d, l, lock| {
            let (c, _) = l.cover(d, lock, 0);
            l.c.send(c.id, 1, &[999_999]);
            (c.id, 3)
        }),
    ];
    for (name, case) in cases {
        let mut d = desk();
        let mut l = d.app();
        let lock = l.lock(&mut d);
        let want = case(&mut d, &mut l, lock);
        assert_eq!(l.error(&mut d), Some(want), "{name}");
        // a faulty lock program doesn't leave the screen open.
        settle(&mut d.s);
        assert!(d.s.lock.is_locked(), "{name}");
    }
}
