//! idling: news when the time runs out, return on touch; a visible video prevents it.

mod common;

use common::*;
use std::time::{Duration, Instant};
use zeppelin::config::{Action, Config};
use zeppelin::input::{Emergency, HostInput, route};
use zeppelin::seat::Seat;
use zeppelin::server::Server;
use zeppelin::shell::Shell;

const IDLED: u32 = 0;
const RESUMED: u32 = 1;
const NONE: [u32; 0] = [];

struct Desk {
    s: Box<Server>,
    c: RawClient,
    ids: Ids,
    notifier: u32,
    inhibitors: u32,
    seat: u32,
    now: u64,
}

fn desk() -> Desk {
    let mut s = Server::new().unwrap();
    let config = Config::default();
    s.shell = Some(Box::new(Shell::new(&config, 0)));
    s.seat = Some(Box::new(Seat::new(&config.input).unwrap()));
    s.step(0, (640, 360));
    let mut c = connect(&mut s);
    let ids = c.bind_all();
    let notifier = c.bind(ids.registry, 28, "ext_idle_notifier_v1", 2);
    let inhibitors = c.bind(ids.registry, 29, "zwp_idle_inhibit_manager_v1", 1);
    let seat = c.bind(ids.registry, 5, "wl_seat", 7);
    settle(&mut s);
    c.recv();
    Desk {
        s,
        c,
        ids,
        notifier,
        inhibitors,
        seat,
        now: 0,
    }
}

impl Desk {
    /// `op`: 1 matches inhibitors, 2 looks only at input.
    fn watch(&mut self, op: u32, ms: u32) -> u32 {
        let id = self.c.id();
        self.c.send(self.notifier, op, &[id, ms, self.seat]);
        settle(&mut self.s);
        id
    }

    /// runs the loop for `ms`; what arrives for `id`.
    fn run(&mut self, id: u32, ms: u64) -> Vec<u32> {
        let end = Instant::now() + Duration::from_millis(ms);
        let mut all = Vec::new();
        loop {
            settle(&mut self.s);
            let m = self.c.recv();
            assert_eq!(error_of(&m), None);
            all.extend(m.iter().filter(|m| m.id == id).map(|m| m.op));
            if Instant::now() >= end {
                return all;
            }
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    fn touch(&mut self) {
        let input = HostInput::Motion(5.0, 5.0, 1);
        route(&mut self.s, &mut Emergency::default(), input);
    }

    fn window(&mut self) -> u32 {
        let surface = self.c.window(&mut self.s, &self.ids);
        let shm = Shm::new(1 << 20);
        let pool = self.c.pool(&self.ids, &shm);
        let b = self.c.buffer(pool, 0, 64, 64, ARGB);
        self.c.attach(surface, b);
        self.c.commit(surface);
        self.step();
        surface
    }

    fn step(&mut self) {
        settle(&mut self.s);
        self.now += 3_000_000_000;
        self.s.step(self.now, (640, 360));
        settle(&mut self.s);
    }

    fn inhibit(&mut self, surface: u32) -> u32 {
        let id = self.c.id();
        self.c.send(self.inhibitors, 1, &[id, surface]);
        settle(&mut self.s);
        id
    }
}

#[test]
fn idles_once_and_resumes_on_input() {
    let mut d = desk();
    let w = d.watch(1, 60);
    assert_eq!(d.run(w, 30), NONE);
    assert_eq!(d.run(w, 150), [IDLED]);
    d.touch();
    assert_eq!(d.run(w, 20), [RESUMED]);
    assert_eq!(d.run(w, 150), [IDLED], "yeniden sayar");
}

#[test]
fn input_pushes_the_moment_back() {
    let mut d = desk();
    let w = d.watch(1, 200);
    for _ in 0..6 {
        assert_eq!(d.run(w, 60), NONE);
        d.touch();
    }
    assert_eq!(d.run(w, 400), [IDLED]);
}

#[test]
fn watchers_have_their_own_times() {
    let mut d = desk();
    let (long, short) = (d.watch(1, 300), d.watch(1, 40));
    assert_eq!(d.run(short, 120), [IDLED]);
    assert_eq!(d.run(long, 400), [IDLED]);
}

#[test]
fn visible_inhibitor_holds_idle_back() {
    let mut d = desk();
    let video = d.window();
    let hold = d.inhibit(video);
    let (w, input) = (d.watch(1, 60), d.watch(2, 60));
    assert_eq!(d.run(w, 200), NONE);
    // one that looks only at input doesn't follow this.
    d.touch();
    d.run(input, 5);
    assert_eq!(d.run(input, 200), [IDLED]);
    // when the inhibitor lifts, the time counts from the start.
    d.c.send(hold, 0, &[]);
    assert_eq!(d.run(w, 30), NONE);
    assert_eq!(d.run(w, 200), [IDLED]);
}

#[test]
fn hidden_inhibitor_does_not_count() {
    let mut d = desk();
    let video = d.window();
    d.inhibit(video);
    d.s.act(&Action::FocusWorkspaceDown);
    d.step();
    let w = d.watch(1, 60);
    assert_eq!(d.run(w, 300), [IDLED]);
}

#[test]
fn dead_inhibitor_does_not_count() {
    let mut d = desk();
    let mut other = connect(&mut d.s);
    let ids = other.bind_all();
    let notifier = other.bind(ids.registry, 28, "ext_idle_notifier_v1", 2);
    let seat = other.bind(ids.registry, 5, "wl_seat", 7);
    let video = d.window();
    d.inhibit(video);
    let w = other.id();
    other.send(notifier, 1, &[w, 60, seat]);
    let mut heard = |s: &mut Server, ms: u64| {
        let end = Instant::now() + Duration::from_millis(ms);
        while Instant::now() < end {
            settle(s);
            std::thread::sleep(Duration::from_millis(2));
        }
        other.recv().iter().filter(|m| m.id == w).count()
    };
    assert_eq!(heard(&mut d.s, 150), 0);
    let Desk { mut s, c, .. } = d;
    drop(c);
    assert_eq!(heard(&mut s, 200), 1);
}

#[test]
fn destroyed_watcher_is_silent() {
    let mut d = desk();
    let w = d.watch(1, 50);
    d.c.send(w, 0, &[]);
    assert_eq!(d.run(w, 150), NONE);
}
