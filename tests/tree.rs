//! subsurfaces: state merging, order, drawing, input and lifetimes.

mod common;

use common::*;
use proptest::prelude::*;
use std::sync::Arc;
use zeppelin::abi::{MAX_FRAMES, Surface};
use zeppelin::compose::{self, BACKGROUND};
use zeppelin::config::{Config, Width};
use zeppelin::seat::Seat;
use zeppelin::server::Server;
use zeppelin::shell::{Shell, What};
use zeppelin::vk::offscreen::Offscreen;
use zeppelin::vk::{Gpu, GpuKind};

const SIZE: (u32, u32) = (640, 360);
const LONG: u64 = 3_000_000_000;
const PLACE_ABOVE: u32 = 2;
const PLACE_BELOW: u32 = 3;
const SET_SYNC: u32 = 4;
const SET_DESYNC: u32 = 5;

struct Desk {
    s: Box<Server>,
    c: RawClient,
    ids: Ids,
    shm: Shm,
    pool: u32,
    sub: u32,
    pointer: u32,
    now: u64,
    offset: i32,
    window: u32,
    gpu: Arc<Gpu>,
    target: Offscreen,
}

/// a client with a 200x100 gray (10) window; the window starts at (0, 0).
fn desk() -> Desk {
    let gpu = Gpu::new(GpuKind::Llvmpipe, &[], true).unwrap();
    let target = Offscreen::new(&gpu, SIZE.0, SIZE.1).unwrap();
    let mut config = Config::default();
    config.layout.default_width = Width::Proportion(0.5);
    config.slowdown = 1.0;
    let mut s = Server::new().unwrap();
    s.shell = Some(Box::new(Shell::new(&config, 0)));
    s.seat = Some(Box::new(Seat::new(&config.input).unwrap()));
    let mut c = connect(&mut s);
    let ids = c.bind_all();
    settle(&mut s);
    let sub = c.bind(ids.registry, 13, "wl_subcompositor", 1);
    let seat = c.bind(ids.registry, 5, "wl_seat", 7);
    let pointer = c.id();
    c.send(seat, 0, &[pointer]);
    let shm = Shm::new(1 << 22);
    let pool = c.pool(&ids, &shm);
    let window = c.window(&mut s, &ids);
    let mut d = Desk {
        s,
        c,
        ids,
        shm,
        pool,
        sub,
        pointer,
        now: 0,
        offset: 0,
        window,
        gpu,
        target,
    };
    d.show(window, 200, 100, 10);
    d.step();
    d.step();
    d.c.recv();
    d
}

impl Desk {
    fn step(&mut self) -> Vec<u8> {
        self.advance(LONG)
    }

    fn advance(&mut self, ns: u64) -> Vec<u8> {
        self.now += ns;
        self.s.step(self.now, SIZE);
        let f = compose::frame(&mut self.s, &self.gpu, SIZE);
        let out = self
            .target
            .render(&f.uploads, &f.foreign, &f.draws, BACKGROUND)
            .unwrap();
        settle(&mut self.s);
        assert_eq!(self.gpu.validation_errors(), 0);
        out
    }

    fn fill(&mut self, surface: u32, w: i32, h: i32, gray: u8) {
        let n = w * h * 4;
        let px = [gray, gray, gray, 255].repeat((w * h) as usize);
        self.shm.write(self.offset as u64, &px);
        let b = self.c.buffer(self.pool, self.offset, w, h, ARGB);
        self.offset += n;
        self.c.attach(surface, b);
        self.c.damage_buffer(surface, 0, 0, w, h);
    }

    fn show(&mut self, surface: u32, w: i32, h: i32, gray: u8) {
        self.fill(surface, w, h, gray);
        self.commit(surface);
    }

    fn commit(&mut self, surface: u32) {
        self.c.commit(surface);
        settle(&mut self.s);
    }

    /// (surface, wl_subsurface)
    fn child(&mut self, parent: u32, x: i32, y: i32) -> (u32, u32) {
        let (surface, sub) = (self.c.surface(&self.ids), self.c.id());
        self.c.send(self.sub, 1, &[sub, surface, parent]);
        self.c.send(sub, 1, &[x as u32, y as u32]);
        settle(&mut self.s);
        (surface, sub)
    }

    fn state(&self, id: u32) -> &Surface {
        let all = self.s.surfaces().iter().map(|&s| unsafe { &*s });
        all.into_iter().find(|s| s.id == id).unwrap()
    }

    fn mouse(&mut self) -> Vec<(u32, Vec<u32>)> {
        settle(&mut self.s);
        let id = self.pointer;
        let m = self.c.recv();
        assert_eq!(error_of(&m), None);
        let mine = m.into_iter().filter(|m| m.id == id);
        mine.map(|m| (m.op, m.body)).collect()
    }

    fn error(&mut self) -> Option<(u32, u32)> {
        settle(&mut self.s);
        error_of(&self.c.recv())
    }

    fn motion(&mut self, x: f64, y: f64) {
        self.s.with_seat(|seat, s| seat.motion(s, x, y, 1));
    }
}

fn gray(out: &[u8], x: u32, y: u32) -> u8 {
    out[((y * SIZE.0 + x) * 4 + 1) as usize]
}

/// the background's green.
const BG: u8 = 0x1e;

#[test]
fn sync_child_waits_for_the_parent() {
    let mut d = desk();
    let (child, _) = d.child(d.window, 20, 30);
    d.show(child, 40, 40, 90);
    assert_eq!(d.state(child).mapped, 0);
    assert_eq!(gray(&d.step(), 25, 35), 10);
    d.commit(d.window);
    let out = d.step();
    assert_eq!(gray(&out, 20, 30), 90);
    assert_eq!(gray(&out, 59, 69), 90);
    assert_eq!((gray(&out, 19, 30), gray(&out, 60, 69)), (10, 10));
}

#[test]
fn desync_applies_the_cache() {
    let mut d = desk();
    let (child, sub) = d.child(d.window, 0, 0);
    d.commit(d.window);
    d.show(child, 8, 8, 90);
    assert_eq!(d.state(child).mapped, 0);
    d.c.send(sub, SET_DESYNC, &[]);
    settle(&mut d.s);
    assert_eq!(d.state(child).mapped, 1);
    d.show(child, 8, 8, 91);
    assert_eq!(gray(&d.step(), 3, 3), 91);
}

#[test]
fn nested_sync_follows_the_top() {
    let mut d = desk();
    let (child, child_sub) = d.child(d.window, 10, 10);
    let (grand, grand_sub) = d.child(child, 5, 5);
    d.c.send(grand_sub, SET_DESYNC, &[]);
    d.show(grand, 8, 8, 70);
    d.show(child, 30, 30, 80);
    // the grandchild is freed but its parent is synchronized: both wait for the window.
    assert_eq!((d.state(child).mapped, d.state(grand).mapped), (0, 0));
    d.commit(d.window);
    assert_eq!((d.state(child).mapped, d.state(grand).mapped), (1, 1));
    let out = d.step();
    assert_eq!((gray(&out, 10, 10), gray(&out, 15, 15)), (80, 70));
    d.show(grand, 8, 8, 71);
    assert_eq!(gray(&d.step(), 15, 15), 70);
    // when the parent is freed, the grandchild's pending state is applied too.
    d.c.send(child_sub, SET_DESYNC, &[]);
    settle(&mut d.s);
    assert_eq!(gray(&d.step(), 15, 15), 71);
    d.c.send(child_sub, SET_SYNC, &[]);
    d.show(grand, 8, 8, 72);
    assert_eq!(gray(&d.step(), 15, 15), 71);
}

#[test]
fn position_changes_with_the_parent_commit() {
    let mut d = desk();
    let (child, sub) = d.child(d.window, 0, 0);
    d.show(child, 10, 10, 90);
    d.commit(d.window);
    d.step();
    d.c.send(sub, 1, &[50, 60]);
    d.commit(child);
    assert_eq!(gray(&d.step(), 5, 5), 90);
    d.commit(d.window);
    let out = d.step();
    assert_eq!((gray(&out, 5, 5), gray(&out, 55, 65)), (10, 90));
}

#[test]
fn stacking_above_and_below() {
    let mut d = desk();
    let (a, sa) = d.child(d.window, 0, 0);
    let (b, sb) = d.child(d.window, 5, 5);
    d.show(a, 20, 20, 100);
    d.show(b, 20, 20, 200);
    d.commit(d.window);
    assert_eq!(gray(&d.step(), 10, 10), 200, "newly arrived is on top");
    d.c.send(sa, PLACE_ABOVE, &[b]);
    d.commit(d.window);
    assert_eq!(gray(&d.step(), 10, 10), 100);
    d.c.send(sa, PLACE_BELOW, &[d.window]);
    d.c.send(sb, PLACE_BELOW, &[a]);
    d.commit(d.window);
    assert_eq!(gray(&d.step(), 10, 10), 10, "they are below the window");
    // when the window becomes translucent, the ones below show in order.
    let px = [0u8; 4].repeat(200 * 100);
    let at = d.offset;
    d.shm.write(at as u64, &px);
    let clear = d.c.buffer(d.pool, at, 200, 100, ARGB);
    d.offset += px.len() as i32;
    d.c.attach(d.window, clear);
    d.c.damage_buffer(d.window, 0, 0, 200, 100);
    d.commit(d.window);
    let out = d.step();
    assert_eq!((gray(&out, 10, 10), gray(&out, 22, 22)), (100, 200));
    d.c.send(sa, PLACE_ABOVE, &[a]);
    assert_eq!(d.error(), Some((sa, 0)));
}

#[test]
fn child_is_clipped_to_the_tile() {
    let mut d = desk();
    let (child, _) = d.child(d.window, 300, 340);
    d.show(child, 100, 100, 90);
    d.commit(d.window);
    let out = d.step();
    let (_, _, w, h) = {
        let r = d.s.shell.as_ref().unwrap().scene()[0].rect;
        (r[0], r[1], r[2] as u32, r[3] as u32)
    };
    assert_eq!(gray(&out, 300, 340), 90);
    assert_eq!(gray(&out, w - 1, h - 1), 90);
    if w < SIZE.0 {
        assert_eq!(gray(&out, w, h - 1), BG, "does not overflow to the neighbor");
    }
}

#[test]
fn click_reaches_the_child_with_local_coordinates() {
    let mut d = desk();
    let (child, _) = d.child(d.window, 40, 30);
    d.show(child, 50, 50, 90);
    d.commit(d.window);
    d.step();
    d.motion(20.0, 20.0);
    let e = d.mouse();
    assert_eq!(e[0].1[1..], [d.window, 20 * 256, 20 * 256]);
    d.motion(45.0, 37.0);
    let e = d.mouse();
    let ops: Vec<_> = e.iter().map(|e| e.0).collect();
    assert_eq!(ops, [1, 5, 0, 5]);
    assert_eq!(e[2].1[1..], [child, 5 * 256, 7 * 256]);
    // keyboard focus stays on the window.
    let focus = d.s.seat.as_ref().unwrap().focus().unwrap();
    assert_eq!(unsafe { (*focus).id }, d.window);
    // an empty-input-region child (video layer) leaves the click to the window.
    let region = d.c.id();
    d.c.send(d.ids.compositor, 1, &[region]);
    d.c.send(child, 5, &[region]);
    d.c.commit(child);
    d.commit(d.window);
    d.motion(46.0, 37.0);
    let e = d.mouse();
    assert_eq!(e[2].1[1..], [d.window, 46 * 256, 37 * 256]);
}

#[test]
fn child_moves_and_fades_with_its_window() {
    let mut d = desk();
    let (child, _) = d.child(d.window, 20, 20);
    d.show(child, 50, 50, 250);
    d.commit(d.window);
    d.step();
    d.c.attach(d.window, 0);
    d.commit(d.window);
    d.advance(0);
    let out = d.advance(40_000_000);
    let shell = d.s.shell.as_ref().unwrap();
    let scene = shell.scene();
    assert!(matches!(scene[0].what, What::Closing(_)));
    // a translucent child is still visible on top of its window.
    let (over_child, over_window) = (gray(&out, 60, 60), gray(&out, 150, 60));
    assert!(over_child > over_window + 40, "{over_child} {over_window}");
    let out = d.step();
    assert_eq!(gray(&out, 60, 60), BG);
}

#[test]
fn parent_dies_before_the_child() {
    let mut d = desk();
    let (child, sub) = d.child(d.window, 20, 20);
    let (grand, _) = d.child(child, 1, 1);
    d.show(grand, 9, 9, 60);
    d.show(child, 50, 50, 90);
    d.commit(d.window);
    d.step();
    d.motion(30.0, 30.0);
    // the middle ring dies: the grandchild detaches, the window stays.
    d.c.send(child, 0, &[]);
    settle(&mut d.s);
    assert_eq!(gray(&d.step(), 22, 22), 10);
    d.c.send(sub, SET_DESYNC, &[]);
    d.c.send(sub, 1, &[1, 1]);
    d.c.send(sub, 0, &[]);
    d.show(grand, 9, 9, 61);
    d.step();
    assert_eq!(d.error(), None);
    // the window goes with its whole tree and the client.
    let (_child, _) = d.child(d.window, 0, 0);
    d.commit(d.window);
    let (dead, _) = std::os::unix::net::UnixStream::pair().unwrap();
    drop(std::mem::replace(&mut d.c, RawClient::new(dead)));
    d.step();
    d.step();
    assert_eq!((d.s.client_count(), d.s.surfaces().len()), (0, 0));
}

#[test]
fn child_dies_mid_grab() {
    let mut d = desk();
    let (child, sub) = d.child(d.window, 20, 20);
    d.show(child, 50, 50, 90);
    d.commit(d.window);
    d.step();
    d.motion(30.0, 30.0);
    d.s.with_seat(|seat, s| seat.button(s, 0x110, true, 1));
    d.mouse();
    d.c.send(sub, 0, &[]);
    settle(&mut d.s);
    d.step();
    d.motion(31.0, 30.0);
    let e = d.mouse();
    let ops: Vec<_> = e.iter().map(|e| e.0).collect();
    assert_eq!(ops, [1, 5, 0, 5], "leaves the child, enters the window");
    // a button it didn't see pressed, it doesn't see released either.
    d.s.with_seat(|seat, s| seat.button(s, 0x110, false, 2));
    assert_eq!(d.mouse(), []);
}

#[test]
fn cycle_and_depth_are_errors() {
    let mut d = desk();
    let (child, _) = d.child(d.window, 0, 0);
    let id = d.c.id();
    d.c.send(d.sub, 1, &[id, child, d.window]);
    assert_eq!(d.error(), Some((d.sub, 0)), "second subsurface");

    let mut d = desk();
    let (a, b) = (d.c.surface(&d.ids), d.c.surface(&d.ids));
    let (s1, s2) = (d.c.id(), d.c.id());
    d.c.send(d.sub, 1, &[s1, b, a]);
    d.c.send(d.sub, 1, &[s2, a, b]);
    assert_eq!(d.error(), Some((d.sub, 1)), "loop");

    let mut d = desk();
    let id = d.c.id();
    d.c.send(d.sub, 1, &[id, d.window, d.window]);
    assert!(d.error().is_some(), "itself and the window role");

    let mut d = desk();
    let mut top = d.window;
    for _ in 0..31 {
        top = d.child(top, 1, 1).0;
        d.show(top, 4, 4, 50);
    }
    d.commit(d.window);
    d.step();
    assert_eq!(d.error(), None);
    d.child(top, 0, 0);
    assert_eq!(d.error(), Some((d.sub, 1)), "too deep");

    let mut d = desk();
    for _ in 0..255 {
        d.child(d.window, 0, 0);
    }
    assert_eq!(d.error(), None);
    d.child(d.window, 0, 0);
    assert_eq!(d.error(), Some((d.sub, 1)), "too crowded");
}

#[test]
fn hidden_child_gets_no_frame_callback() {
    let mut d = desk();
    let (child, sub) = d.child(d.window, 0, 0);
    d.c.send(sub, SET_DESYNC, &[]);
    d.show(child, 10, 10, 90);
    let cb = d.c.id();
    d.c.send(child, 3, &[cb]);
    d.commit(child);
    let done = |d: &mut Desk| {
        compose::frame_shown(&mut d.s, 5);
        settle(&mut d.s);
        d.c.recv().iter().any(|m| (m.id, m.op) == (cb, 0))
    };
    d.step();
    assert!(!done(&mut d), "not in the tree before the parent's commit");
    d.commit(d.window);
    d.step();
    assert!(done(&mut d));
}

// ---- zp_state_merge ----

#[derive(Clone, Debug)]
enum Op {
    Attach(Option<usize>),
    Damage(i32),
    Frame,
    Commit,
    ParentCommit,
    Sync(bool),
}

#[derive(Clone, Default)]
struct Model {
    attached: bool,
    buffer: Option<usize>,
    damage: Option<(i32, i32)>,
    frames: Vec<u32>,
}

/// events: buffer released or callback fired.
type Log = Vec<(char, u32)>;

struct World {
    states: [Model; 3], // pending, cache, current
    uses: [i32; 3],
    ids: [u32; 3],
    log: Log,
}

impl World {
    fn merge(&mut self, from: usize, to: usize) {
        let src = self.states[from].clone();
        self.states[from] = Model {
            buffer: None,
            ..Model::default()
        };
        if src.attached {
            if let Some(old) = std::mem::replace(&mut self.states[to].buffer, src.buffer) {
                self.uses[old] -= 1;
                if self.uses[old] == 0 {
                    self.log.push(('r', self.ids[old]));
                }
            }
            self.states[to].attached = true;
        }
        let dst = &mut self.states[to];
        dst.damage = match (dst.damage, src.damage) {
            (Some(a), Some(b)) => Some((a.0.min(b.0), a.1.max(b.1))),
            (a, b) => a.or(b),
        };
        if !src.frames.is_empty() && dst.frames.len() + src.frames.len() > MAX_FRAMES {
            self.log.extend(dst.frames.drain(..).map(|f| ('f', f)));
        }
        dst.frames.extend(src.frames);
    }
}

fn op() -> impl Strategy<Value = Op> {
    prop_oneof![
        3 => prop_oneof![(0..3usize).prop_map(Some), Just(None)].prop_map(Op::Attach),
        2 => (0..60i32).prop_map(Op::Damage),
        6 => Just(Op::Frame),
        4 => Just(Op::Commit),
        2 => Just(Op::ParentCommit),
        1 => any::<bool>().prop_map(Op::Sync),
    ]
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 200, ..Default::default() })]

    #[test]
    fn state_merge_matches_reference(ops in proptest::collection::vec(op(), 1..120)) {
        let (mut s, mut c) = pair();
        let ids = c.bind_all();
        settle(&mut s);
        let manager = c.bind(ids.registry, 13, "wl_subcompositor", 1);
        let shm = Shm::new(3 * 64 * 64 * 4);
        let pool = c.pool(&ids, &shm);
        let buffers = [0, 1, 2].map(|i| c.buffer(pool, i * 64 * 64 * 4, 64, 64, ARGB));
        let (parent, child, sub) = (c.surface(&ids), c.surface(&ids), c.id());
        c.send(manager, 1, &[sub, child, parent]);
        c.commit(parent);
        settle(&mut s);
        prop_assert_eq!(error_of(&c.recv()), None);

        let mut w = World {
            states: Default::default(),
            uses: [0; 3],
            ids: buffers,
            log: Log::new(),
        };
        let (mut sync, mut cached) = (true, false);
        for op in ops {
            match op {
                Op::Attach(b) => {
                    c.attach(child, b.map_or(0, |b| buffers[b]));
                    w.states[0].attached = true;
                    w.states[0].buffer = b;
                }
                Op::Damage(at) => {
                    c.damage_buffer(child, at, at, 4, 4);
                    let old = w.states[0].damage.unwrap_or((at, at + 4));
                    w.states[0].damage = Some((old.0.min(at), old.1.max(at + 4)));
                }
                Op::Frame if w.states[0].frames.len() < MAX_FRAMES => {
                    let id = c.id();
                    c.send(child, 3, &[id]);
                    w.states[0].frames.push(id);
                }
                Op::Frame => {}
                Op::Commit => {
                    c.commit(child);
                    if let (true, Some(b)) = (w.states[0].attached, w.states[0].buffer) {
                        w.uses[b] += 1;
                    }
                    w.merge(0, if sync { 1 } else { 2 });
                    cached |= sync;
                }
                Op::ParentCommit => {
                    c.commit(parent);
                    if std::mem::take(&mut cached) {
                        w.merge(1, 2);
                    }
                }
                Op::Sync(on) => {
                    c.send(sub, if on { SET_SYNC } else { SET_DESYNC }, &[]);
                    sync = on;
                    if !on && std::mem::take(&mut cached) {
                        w.merge(1, 2);
                    }
                }
            }
            settle(&mut s);
            let events: Log = c
                .recv()
                .iter()
                .filter_map(|m| match (m.id, m.op) {
                    (1, 1) => None,
                    (id, 0) if buffers.contains(&id) => Some(('r', id)),
                    (id, 0) => Some(('f', id)),
                    other => panic!("{other:?}"),
                })
                .collect();
            prop_assert_eq!(events, std::mem::take(&mut w.log));
            let real = s.surfaces().iter().map(|&s| unsafe { &*s });
            let real = real.into_iter().find(|s| s.id == child).unwrap();
            for (state, model) in [&real.pending, &real.cached, &real.current].iter().zip(&w.states) {
                let id = unsafe { state.buffer.as_ref() }.map(|b| b.id);
                prop_assert_eq!(id, model.buffer.map(|b| buffers[b]));
                prop_assert_eq!(&state.frames[..state.n_frames as usize], &model.frames[..]);
            }
            for (i, uses) in w.uses.iter().enumerate() {
                let all = [&real.pending, &real.cached, &real.current];
                let b = all.iter().find_map(|s| unsafe { s.buffer.as_ref() }.filter(|b| b.id == buffers[i]));
                if let Some(b) = b {
                    let held = all.iter().filter(|s| std::ptr::eq(s.buffer, b)).count();
                    prop_assert_eq!((b.uses as i32, b.refs as usize), (*uses, held + 1));
                }
            }
            // valid damage is clipped to the buffer; pending ones stay raw.
            if let Some((x1, x2)) = w.states[1].damage {
                prop_assert_eq!((real.cached.damage.x1, real.cached.damage.x2), (x1, x2));
            }
        }
    }
}

/// when a window is hidden and shown again, its children come back without sending new content.
#[test]
fn children_return_with_their_window() {
    let mut d = desk();
    let (child, _) = d.child(d.window, 20, 20);
    d.show(child, 50, 50, 200);
    d.commit(d.window);
    assert_eq!(gray(&d.step(), 30, 30), 200);
    d.c.attach(d.window, 0);
    d.commit(d.window);
    d.advance(0);
    d.advance(40_000_000); // solarken
    d.step();
    d.commit(d.window);
    let xdg = d.window + 1;
    let ack = d.c.recv().into_iter().rfind(|m| (m.id, m.op) == (xdg, 0));
    d.c.send(xdg, 4, &ack.unwrap().body);
    let window = d.window;
    d.show(window, 200, 100, 10);
    d.step();
    assert_eq!(gray(&d.step(), 30, 30), 200);
    // a child that died while hidden doesn't come back.
    d.c.attach(d.window, 0);
    d.commit(d.window);
    d.advance(0);
    d.c.send(child, 0, &[]);
    settle(&mut d.s);
    d.advance(40_000_000);
    d.step();
    d.step();
}
