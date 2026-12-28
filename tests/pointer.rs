//! mouse lock, confinement and relative motion.

mod common;

use common::*;
use zeppelin::config::{Action, Config, Width};
use zeppelin::constraints::Constraint;
use zeppelin::seat::{BoundKey, KeyResult, Relative, Seat};
use zeppelin::server::Server;
use zeppelin::shell::Shell;
use zeppelin::vk::{Gpu, GpuKind};
use zeppelin::{compose, keyboard::keysym};

const SIZE: (u32, u32) = (640, 360);
const LOCK: u32 = 1;
const CONFINE: u32 = 2;
const ONESHOT: u32 = 1;
const PERSISTENT: u32 = 2;

struct App {
    c: RawClient,
    ids: Ids,
    pointer: u32,
    relative: u32,
    manager: u32,
    surface: u32,
}

struct Desk {
    s: Box<Server>,
    now: u64,
    gpu: std::sync::Arc<Gpu>,
}

fn desk() -> Desk {
    let mut config = Config::default();
    config.layout.default_width = Width::Proportion(0.5);
    config.layout.gaps = 0.0;
    config.layout.struts = Default::default();
    let mut s = Server::new().unwrap();
    s.shell = Some(Box::new(Shell::new(&config, 0)));
    s.seat = Some(Box::new(Seat::new(&config.input).unwrap()));
    let gpu = Gpu::new(GpuKind::Llvmpipe, &[], false).unwrap();
    let mut d = Desk { s, now: 0, gpu };
    d.step();
    d
}

impl Desk {
    fn step(&mut self) {
        self.now += 3_000_000_000;
        self.s.step(self.now, SIZE);
        compose::frame(&mut self.s, &self.gpu, SIZE); // so the content is visible
        settle(&mut self.s);
    }

    fn app(&mut self) -> App {
        let mut c = connect(&mut self.s);
        let ids = c.bind_all();
        settle(&mut self.s);
        let seat = c.bind(ids.registry, 5, "wl_seat", 7);
        let (pointer, kb) = (c.id(), c.id());
        c.send(seat, 0, &[pointer]);
        c.send(seat, 1, &[kb]);
        let manager = c.bind(ids.registry, 14, "zwp_pointer_constraints_v1", 1);
        let motions = c.bind(ids.registry, 15, "zwp_relative_pointer_manager_v1", 1);
        let relative = c.id();
        c.send(motions, 1, &[relative, pointer]);
        let surface = c.window(&mut self.s, &ids);
        let pool = c.pool(&ids, &Shm::new(1 << 20));
        let b = c.buffer(pool, 0, 320, 360, XRGB);
        c.attach(surface, b);
        c.commit(surface);
        settle(&mut self.s);
        self.step();
        self.step();
        let m = c.recv();
        assert_eq!(error_of(&m), None);
        App {
            c,
            ids,
            pointer,
            relative,
            manager,
            surface,
        }
    }

    fn motion(&mut self, x: f64, y: f64) {
        self.s.with_seat(|seat, s| seat.motion(s, x, y, 1));
        settle(&mut self.s);
    }

    fn relative(&mut self, dx: f64, dy: f64) {
        let d = Relative {
            dx,
            dy,
            raw_dx: dx * 2.0,
            raw_dy: dy * 2.0,
            time_us: (7 << 32) + 9,
        };
        self.s.with_seat(|seat, s| seat.relative(s, d));
        settle(&mut self.s);
    }

    fn at(&self) -> (f64, f64) {
        self.s.seat.as_ref().unwrap().position().unwrap()
    }

    fn constraint(&self) -> Option<Constraint> {
        self.s.seat.as_ref().unwrap().constraint(&self.s)
    }
}

impl App {
    fn constrain(&mut self, d: &mut Desk, kind: u32, region: u32, life: u32) -> u32 {
        let id = self.c.id();
        let body = [id, self.surface, self.pointer, region, life];
        self.c.send(self.manager, kind, &body);
        settle(&mut d.s);
        id
    }

    fn region(&mut self, r: [i32; 4]) -> u32 {
        let id = self.c.id();
        self.c.send(self.ids.compositor, 1, &[id]);
        self.c.send(id, 1, &r.map(|v| v as u32));
        id
    }

    /// the events of the given object.
    fn events(&mut self, id: u32) -> Vec<(u32, Vec<u32>)> {
        let m = self.c.recv();
        assert_eq!(error_of(&m), None);
        let mine = m.into_iter().filter(|m| m.id == id);
        mine.map(|m| (m.op, m.body)).collect()
    }
}

const ON: (u32, Vec<u32>) = (0, Vec::new());
const OFF: (u32, Vec<u32>) = (1, Vec::new());

#[test]
fn lock_stops_motion_and_sends_relative() {
    let mut d = desk();
    let mut a = d.app();
    d.motion(100.0, 100.0);
    a.c.recv();
    // relative motion goes even without a constraint; the cursor carries the absolute position.
    d.relative(3.0, -1.5);
    let m = a.c.recv();
    let e: Vec<_> = m.iter().filter(|m| m.id == a.relative).collect();
    let fixed = [768, -384i32 as u32, 1536, -768i32 as u32];
    assert_eq!(e[0].body, [&[7, 9][..], &fixed[..]].concat());
    assert!(m.iter().any(|m| (m.id, m.op) == (a.pointer, 5)), "frame");
    assert_eq!(d.at(), (100.0, 100.0));

    let lock = a.constrain(&mut d, LOCK, 0, PERSISTENT);
    assert_eq!(a.events(lock), [ON]);
    assert_eq!(d.constraint(), Some(Constraint::Locked));
    d.motion(150.0, 100.0);
    assert_eq!((d.at(), a.events(a.pointer)), ((100.0, 100.0), vec![]));
    d.relative(5.0, 5.0);
    assert_eq!((d.at(), a.events(a.relative).len()), ((100.0, 100.0), 1));
    a.c.send(lock, 0, &[]);
    settle(&mut d.s);
    assert_eq!(d.constraint(), None);
    d.motion(150.0, 100.0);
    assert_eq!(d.at(), (150.0, 100.0));
}

#[test]
fn confine_clamps_to_the_region() {
    let mut d = desk();
    let mut a = d.app();
    d.motion(100.0, 100.0);
    let region = a.region([50, 50, 100, 100]);
    let pin = a.constrain(&mut d, CONFINE, region, PERSISTENT);
    assert_eq!(a.events(pin), [ON]);
    d.relative(500.0, -500.0);
    assert_eq!(d.at(), (149.0, 50.0));
    let m = a.c.recv();
    assert!(m.iter().any(|m| (m.id, m.op) == (a.pointer, 2)), "motion");
    assert!(m.iter().any(|m| m.id == a.relative));
    // a boundary without a region is the surface itself.
    a.c.send(pin, 1, &[0]);
    settle(&mut d.s);
    d.relative(500.0, 5000.0);
    assert_eq!(d.at(), (319.0, 359.0));
    // a constraint requested while outside the region starts when the cursor enters.
    let mut b = desk_with_pointer_outside();
    assert_eq!(b.1.events(b.2), []);
    b.0.motion(60.0, 60.0);
    assert_eq!(b.1.events(b.2), [ON]);
}

fn desk_with_pointer_outside() -> (Desk, App, u32) {
    let mut d = desk();
    let mut a = d.app();
    d.motion(10.0, 10.0);
    let region = a.region([50, 50, 100, 100]);
    let pin = a.constrain(&mut d, CONFINE, region, PERSISTENT);
    (d, a, pin)
}

#[test]
fn lock_ends_when_focus_leaves_and_returns() {
    let mut d = desk();
    let (mut a, _b) = (d.app(), d.app());
    d.motion(100.0, 100.0);
    let lock = a.constrain(&mut d, LOCK, 0, PERSISTENT);
    assert_eq!(a.events(lock), [ON]);
    d.s.act(&Action::FocusColumnRight);
    settle(&mut d.s);
    assert_eq!(a.events(lock), [OFF]);
    d.motion(500.0, 100.0);
    assert_eq!(d.at(), (500.0, 100.0));
    d.motion(100.0, 100.0);
    assert_eq!(a.events(lock), [ON]);
    // the outer window loses focus and gets it back.
    d.s.with_seat(|seat, s| seat.focus_lost(s));
    settle(&mut d.s);
    assert_eq!(a.events(lock), [OFF]);
    d.s.with_seat(|seat, s| seat.focus_gained(s, &[]));
    settle(&mut d.s);
    assert_eq!(a.events(lock), [ON]);
}

#[test]
fn oneshot_does_not_return() {
    let mut d = desk();
    let mut a = d.app();
    d.motion(100.0, 100.0);
    let lock = a.constrain(&mut d, LOCK, 0, ONESHOT);
    d.s.with_seat(|seat, s| seat.focus_lost(s));
    d.s.with_seat(|seat, s| seat.focus_gained(s, &[]));
    settle(&mut d.s);
    assert_eq!(a.events(lock), [ON, OFF]);
    // after a constraint ends, a new one may be requested.
    let next = a.constrain(&mut d, LOCK, 0, ONESHOT);
    assert_eq!(a.events(next), [ON]);
}

#[test]
fn second_constraint_is_an_error() {
    let mut d = desk();
    let mut a = d.app();
    a.constrain(&mut d, LOCK, 0, PERSISTENT);
    a.constrain(&mut d, CONFINE, 0, PERSISTENT);
    assert_eq!(error_of(&a.c.recv()), Some((a.manager, 1)));
}

#[test]
fn position_hint_is_applied_on_unlock() {
    let mut d = desk();
    let (_a, mut b) = (d.app(), d.app());
    d.motion(400.0, 100.0);
    let lock = b.constrain(&mut d, LOCK, 0, PERSISTENT);
    b.c.send(lock, 1, &[200 * 256, 150 * 256]);
    settle(&mut d.s);
    assert_eq!(d.at(), (400.0, 100.0));
    b.c.send(lock, 0, &[]);
    settle(&mut d.s);
    assert_eq!(d.at(), (520.0, 150.0));
    // a hint showing outside the surface is cropped.
    let lock = b.constrain(&mut d, LOCK, 0, PERSISTENT);
    b.c.send(lock, 1, &[9999 * 256, (-5i32 * 256) as u32]);
    b.c.send(lock, 0, &[]);
    settle(&mut d.s);
    assert_eq!(d.at(), (639.0, 0.0));
}

#[test]
fn binds_work_while_locked() {
    let mut d = desk();
    let mut a = d.app();
    d.motion(100.0, 100.0);
    let lock = a.constrain(&mut d, LOCK, 0, PERSISTENT);
    let sym = keysym("q").unwrap();
    d.s.with_seat(|seat, _| {
        let mods = Default::default();
        seat.binds.push(BoundKey {
            mods,
            sym,
            when_locked: false,
        });
    });
    let r = d.s.with_seat(|seat, s| seat.key(s, 16, true, 1)).unwrap();
    assert_eq!(r, KeyResult::Bound(0));
    d.s.act(&Action::FocusWorkspaceDown);
    d.step();
    assert_eq!(a.events(lock), [ON, OFF]);
    d.motion(5.0, 5.0);
    assert_eq!(d.at(), (5.0, 5.0));
}

#[test]
fn locked_client_death_frees_the_pointer() {
    let mut d = desk();
    let mut a = d.app();
    d.motion(100.0, 100.0);
    a.constrain(&mut d, LOCK, 0, PERSISTENT);
    // first only the surface dies, the object stays.
    let mut b = desk();
    let mut c = b.app();
    b.motion(100.0, 100.0);
    let lock = c.constrain(&mut b, LOCK, 0, PERSISTENT);
    for id in [c.surface + 2, c.surface + 1, c.surface] {
        c.c.send(id, 0, &[]);
    }
    settle(&mut b.s);
    b.step();
    assert_eq!(b.constraint(), None);
    c.c.send(lock, 0, &[]);
    settle(&mut b.s);
    assert_eq!(error_of(&c.c.recv()), None);

    drop(a);
    settle(&mut d.s);
    d.step();
    d.motion(7.0, 7.0);
    assert_eq!((d.constraint(), d.at()), (None, (7.0, 7.0)));
}

#[test]
fn host_without_locking_never_activates() {
    let mut d = desk();
    d.s.seat.as_mut().unwrap().can_constrain = false;
    let mut a = d.app();
    d.motion(100.0, 100.0);
    let lock = a.constrain(&mut d, LOCK, 0, PERSISTENT);
    assert_eq!(a.events(lock), []);
    d.motion(120.0, 100.0);
    assert_eq!(d.at(), (120.0, 100.0));
}

#[test]
fn hint_on_a_tiny_surface_is_harmless() {
    let mut d = desk();
    let mut a = d.app();
    d.motion(0.0, 0.0);
    let pool = a.c.pool(&a.ids, &Shm::new(4096));
    let b = a.c.buffer(pool, 0, 1, 1, XRGB);
    a.c.send(a.surface, 8, &[2]); // scale 2: half a logical pixel
    a.c.attach(a.surface, b);
    a.c.commit(a.surface);
    settle(&mut d.s);
    d.step();
    let lock = a.constrain(&mut d, LOCK, 0, PERSISTENT);
    assert_eq!(a.events(lock), [ON]);
    a.c.send(lock, 1, &[5 * 256, 5 * 256]);
    a.c.send(lock, 0, &[]);
    settle(&mut d.s);
    assert_eq!(d.at(), (0.0, 0.0));
}

/// a game that doesn't read while loading isn't closed for moving the mouse.
#[test]
fn frozen_client_survives_mouse_motion() {
    let mut d = desk();
    let mut a = d.app();
    d.motion(100.0, 100.0);
    for i in 0..20_000 {
        d.relative(1.0, 0.0);
        d.motion(100.0 + (i % 100) as f64, 100.0);
    }
    d.motion(42.0, 43.0);
    assert_eq!(d.s.client_count(), 1);
    // on waking the click goes to the right place.
    a.c.recv();
    settle(&mut d.s);
    a.c.recv();
    d.s.with_seat(|seat, s| seat.button(s, 0x110, true, 1));
    settle(&mut d.s);
    let e = a.events(a.pointer);
    let at = e.iter().rfind(|e| e.0 == 2).expect("yeri bildirilmeli");
    assert_eq!(at.1[1..], [42 * 256, 43 * 256]);
    assert_eq!(e.iter().filter(|e| e.0 == 3).count(), 1);
}

/// relative and absolute motion are in one packet. if separate, Xwayland counts them as two separate mice:
/// the camera in a game jumps, and the click doesn't come from the mouse the motion came from.
#[test]
fn one_movement_is_one_frame() {
    let mut d = desk();
    let mut a = d.app();
    d.motion(100.0, 100.0);
    a.c.recv();
    let ops = |a: &mut App, d: &mut Desk| {
        settle(&mut d.s);
        let all = a.c.recv();
        let mine = |m: &&Msg| m.id == a.pointer || m.id == a.relative;
        let name = |m: &Msg| match (m.id == a.relative, m.op) {
            (true, _) => "relative",
            (_, 2) => "motion",
            (_, 5) => "frame",
            _ => "?",
        };
        all.iter().filter(mine).map(name).collect::<Vec<_>>()
    };
    let travel = |d: &mut Desk| {
        let by = Relative {
            dx: 5.0,
            dy: 3.0,
            raw_dx: 5.0,
            raw_dy: 3.0,
            time_us: 1000,
        };
        d.s.with_seat(|seat, s| seat.travel(s, by));
    };
    travel(&mut d);
    assert_eq!(ops(&mut a, &mut d), ["relative", "motion", "frame"]);
    assert_eq!(d.at(), (105.0, 103.0));
    // while locked only relative motion remains; that closes too.
    a.constrain(&mut d, LOCK, 0, PERSISTENT);
    ops(&mut a, &mut d);
    travel(&mut d);
    assert_eq!(ops(&mut a, &mut d), ["relative", "frame"]);
}
