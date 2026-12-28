//! windows in scrolling columns: sizes, focus, workspaces, animation.

mod common;

use common::*;
use std::sync::Arc;
use zeppelin::compose::{self, BACKGROUND, Frame};
use zeppelin::config::{Action, Config, Width};
use zeppelin::server::Server;
use zeppelin::shell::{Shell, What};
use zeppelin::vk::offscreen::Offscreen;
use zeppelin::vk::{DamageRing, Gpu, GpuKind, Pass};

const SIZE: (u32, u32) = (640, 360);
const MS: u64 = 1_000_000;
/// the time all animations take to finish.
const LONG: u64 = 3_000 * MS;

struct Win {
    surface: u32,
    xdg: u32,
    top: u32,
    /// Son configure: en, boy, durumlar.
    size: (i32, i32, Vec<u32>),
    ptr: *mut zeppelin::abi::Surface,
}

struct Desk {
    s: Box<Server>,
    c: RawClient,
    ids: Ids,
    shm: Shm,
    pool: u32,
    now: u64,
    wins: Vec<Win>,
}

fn desk(width: f64) -> Desk {
    let (mut s, mut c) = pair();
    let mut config = Config::default();
    config.layout.default_width = Width::Proportion(width);
    config.slowdown = 1.0;
    s.shell = Some(Box::new(Shell::new(&config, 0)));
    let ids = c.bind_all();
    let shm = Shm::new(1 << 22);
    let pool = c.pool(&ids, &shm);
    settle(&mut s);
    let mut d = Desk {
        s,
        c,
        ids,
        shm,
        pool,
        now: 0,
        wins: Vec::new(),
    };
    d.step(0);
    d
}

impl Desk {
    fn step(&mut self, ns: u64) {
        self.now += ns;
        let now = self.now;
        self.s
            .with_shell(|shell, s| shell.step(s, now, SIZE))
            .unwrap();
        self.read();
    }

    /// handles incoming configures for the windows and acknowledges them.
    fn read(&mut self) -> Vec<Msg> {
        settle(&mut self.s);
        let msgs = self.c.recv();
        assert_eq!(error_of(&msgs), None);
        for m in &msgs {
            for w in &mut self.wins {
                if (m.id, m.op) == (w.top, 0) {
                    w.size = (m.body[0] as i32, m.body[1] as i32, m.body[3..].to_vec());
                } else if (m.id, m.op) == (w.xdg, 0) {
                    self.c.send(w.xdg, 4, &m.body);
                }
            }
        }
        settle(&mut self.s);
        msgs
    }

    /// opens a window and fills it with flat color at the requested size.
    fn open(&mut self, gray: u8) -> usize {
        let surface = self.c.surface(&self.ids);
        let (xdg, top) = (self.c.id(), self.c.id());
        self.c.send(self.ids.wm_base, 2, &[xdg, surface]);
        self.c.send(xdg, 1, &[top]);
        self.c.commit(surface);
        settle(&mut self.s);
        let ptr = *self.s.surfaces().last().unwrap();
        self.wins.push(Win {
            surface,
            xdg,
            top,
            size: (0, 0, vec![]),
            ptr,
        });
        self.read();
        let i = self.wins.len() - 1;
        self.paint(i, gray);
        self.step(0);
        i
    }

    fn paint(&mut self, i: usize, gray: u8) {
        let (w, h, _) = self.wins[i].size;
        self.paint_size(i, gray, w, h);
    }

    fn paint_size(&mut self, i: usize, gray: u8, w: i32, h: i32) {
        self.shm.write(0, &vec![gray; (w * h * 4) as usize]);
        let b = self.c.buffer(self.pool, 0, w, h, XRGB);
        let s = self.wins[i].surface;
        self.c.attach(s, b);
        self.c.damage_buffer(s, 0, 0, w, h);
        self.c.commit(s);
        settle(&mut self.s);
    }

    fn act(&mut self, a: Action) {
        assert!(self.s.with_shell(|shell, s| shell.act(s, &a)).unwrap());
        self.read();
    }

    fn close(&mut self, i: usize) {
        let w = &self.wins[i];
        for id in [w.top, w.xdg, w.surface] {
            self.c.send(id, 0, &[]);
        }
        settle(&mut self.s);
        self.step(0);
    }

    fn shell(&mut self) -> &mut Shell {
        self.s.shell.as_mut().unwrap()
    }

    fn rect(&mut self, i: usize) -> Option<[f64; 4]> {
        let ptr = self.wins[i].ptr;
        self.shell()
            .scene()
            .iter()
            .find(|p| p.what == What::Window(ptr))
            .map(|p| p.rect)
    }

    fn active(&mut self) -> Option<usize> {
        let ptr = self.shell().active_window()?;
        self.wins.iter().position(|w| w.ptr == ptr)
    }

    fn frame(&mut self, gpu: &Arc<Gpu>) -> Frame {
        compose::frame(&mut self.s, gpu, SIZE)
    }
}

#[test]
fn opening_sends_the_column_size() {
    let mut d = desk(0.5);
    let a = d.open(1);
    // (650 - 5) * 0.5 - 5 = 317.5 → 317
    assert_eq!((d.wins[a].size.0, d.wins[a].size.1), (317, 360));
    assert_eq!(d.wins[a].size.2, [4], "etkin");
    d.step(LONG);
    assert_eq!(d.rect(a), Some([0.0, 0.0, 317.0, 360.0]));
    let b = d.open(2);
    assert_eq!(
        (d.wins[a].size.2.len(), d.wins[b].size.2.clone()),
        (0, vec![4])
    );
    d.step(LONG);
    assert_eq!(d.rect(b), Some([322.0, 0.0, 317.0, 360.0]));
}

#[test]
fn focus_moves_the_view() {
    let mut d = desk(1.0);
    let (a, b) = (d.open(1), d.open(2));
    d.step(LONG);
    assert_eq!(
        (d.rect(a), d.rect(b)),
        (None, Some([0.0, 0.0, 640.0, 360.0]))
    );
    d.act(Action::FocusColumnLeft);
    d.step(50 * MS);
    let (ra, rb) = (d.rect(a).unwrap(), d.rect(b).unwrap());
    assert!(ra[0] < 0.0 && ra[0] > -645.0, "{ra:?}");
    assert_eq!(rb[0] - ra[0], 645.0, "neighbors keep their gaps");
    assert!(d.shell().is_animating());
    d.step(LONG);
    assert_eq!(
        (d.rect(a), d.rect(b)),
        (Some([0.0, 0.0, 640.0, 360.0]), None)
    );
    assert!(!d.shell().is_animating());
    // Kenarda durur.
    d.act(Action::FocusColumnLeft);
    assert_eq!(d.active(), Some(a));
}

#[test]
fn new_window_slides_in_beside_its_opener() {
    let mut d = desk(1.0);
    let a = d.open(1);
    d.step(LONG);
    let b = d.open(2);
    assert_eq!(
        (d.rect(a).unwrap()[0], d.rect(b)),
        (0.0, None),
        "right of the screen's edge"
    );
    d.step(40 * MS);
    let (ra, rb) = (d.rect(a).unwrap(), d.rect(b).unwrap());
    assert!(ra[0] < 0.0 && rb[0] - ra[0] == 645.0);
}

#[test]
fn moving_a_column_swaps_neighbours() {
    let mut d = desk(0.5);
    let (a, b) = (d.open(1), d.open(2));
    d.step(LONG);
    d.act(Action::MoveColumnLeft);
    d.step(LONG);
    assert_eq!((d.rect(b).unwrap()[0], d.rect(a).unwrap()[0]), (0.0, 322.0));
    assert_eq!(d.active(), Some(b));
}

#[test]
fn workspace_switch_shows_both_while_moving() {
    let mut d = desk(1.0);
    let a = d.open(1);
    d.step(LONG);
    d.act(Action::FocusWorkspaceDown);
    let b = d.open(2);
    d.step(50 * MS);
    let (ra, rb) = (d.rect(a).unwrap(), d.rect(b).unwrap());
    assert!(
        ra[1] < 0.0 && rb[1] > 0.0 && rb[1] - ra[1] == 360.0,
        "{ra:?} {rb:?}"
    );
    d.step(LONG);
    assert_eq!(
        (d.rect(a), d.rect(b)),
        (None, Some([0.0, 0.0, 640.0, 360.0]))
    );
    assert_eq!(d.shell().workspace_count(), 3, "an empty area at the end");
}

#[test]
fn empty_workspace_disappears_after_the_switch() {
    let mut d = desk(1.0);
    let _a = d.open(1);
    d.act(Action::FocusWorkspace(10));
    assert_eq!(d.shell().workspace(), 1);
    let b = d.open(2);
    d.act(Action::FocusWorkspaceDown);
    let c = d.open(3);
    d.step(LONG);
    assert_eq!(d.shell().workspace_count(), 4);
    d.act(Action::FocusWorkspaceUp);
    d.act(Action::MoveToWorkspace(1));
    assert_eq!(d.active(), Some(b));
    d.step(LONG);
    d.step(LONG);
    // the emptied middle area went: 1, 3's window, empty.
    assert_eq!((d.shell().workspace_count(), d.shell().workspace()), (3, 0));
    d.act(Action::FocusWorkspace(2));
    assert_eq!(d.active(), Some(c));
    d.step(LONG);
    assert_eq!(
        d.rect(c),
        Some([0.0, 0.0, 640.0, 360.0]),
        "the place is not spoiled when the order shifts"
    );
}

/// by shortcut or by the client's request: a window that leaves fullscreen stays enlarged if it was.
#[test]
fn leaving_fullscreen_returns_to_maximized() {
    const MAXIMIZED: [u32; 2] = [1, 4];
    const SET_MAXIMIZED: u32 = 9;
    const UNSET_MAXIMIZED: u32 = 10;
    const SET_FULLSCREEN: u32 = 11;
    const UNSET_FULLSCREEN: u32 = 12;
    let mut d = desk(0.5);
    let w = d.open(1);
    let ask = |d: &mut Desk, op: u32| {
        let body: &[u32] = if op == SET_FULLSCREEN { &[0] } else { &[] };
        d.c.send(d.wins[w].top, op, body);
        settle(&mut d.s);
        d.step(0);
    };
    d.act(Action::MaximizeColumn);
    d.act(Action::FullscreenWindow);
    assert_eq!(d.wins[w].size.2, [2, 4]);
    d.act(Action::FullscreenWindow);
    assert_eq!(d.wins[w].size.2, MAXIMIZED);
    ask(&mut d, SET_FULLSCREEN);
    ask(&mut d, UNSET_FULLSCREEN);
    assert_eq!(d.wins[w].size.2, MAXIMIZED);
    ask(&mut d, UNSET_MAXIMIZED);
    assert_eq!((d.wins[w].size.0, d.wins[w].size.2.clone()), (317, vec![4]));
    // if it wasn't enlarged it returns to its old size; nothing is left from the last time.
    d.act(Action::FullscreenWindow);
    d.act(Action::FullscreenWindow);
    assert_eq!((d.wins[w].size.0, d.wins[w].size.2.clone()), (317, vec![4]));
    // enlarge requests while fullscreen only change what it returns to.
    ask(&mut d, SET_FULLSCREEN);
    ask(&mut d, SET_MAXIMIZED);
    assert_eq!(d.wins[w].size.2, [2, 4]);
    ask(&mut d, UNSET_FULLSCREEN);
    assert_eq!(d.wins[w].size.2, MAXIMIZED);
    ask(&mut d, SET_FULLSCREEN);
    ask(&mut d, UNSET_MAXIMIZED);
    assert_eq!(d.wins[w].size.2, [2, 4]);
    ask(&mut d, UNSET_FULLSCREEN);
    assert_eq!(d.wins[w].size.2, [4]);
}

#[test]
fn maximize_and_fullscreen_toggle() {
    let mut d = desk(0.5);
    let (a, b) = (d.open(1), d.open(2));
    d.step(LONG);
    d.act(Action::MaximizeColumn);
    assert_eq!(
        (d.wins[b].size.0, d.wins[b].size.2.clone()),
        (640, vec![1, 4])
    );
    d.act(Action::MaximizeColumn);
    assert_eq!(d.wins[b].size.0, 317);
    // the enlarge view slid to b; since b was already visible when shrinking, it stays in place.
    d.step(LONG);
    assert_eq!((d.rect(a), d.rect(b).unwrap()[0]), (None, 0.0));
    d.act(Action::FocusColumnLeft);
    d.act(Action::FocusColumnRight);
    d.step(LONG);
    let before = d.rect(b);
    d.act(Action::FullscreenWindow);
    assert_eq!(
        (d.wins[b].size.0, d.wins[b].size.1, d.wins[b].size.2.clone()),
        (640, 360, vec![2, 4])
    );
    d.step(LONG);
    assert_eq!(
        (d.rect(a), d.rect(b)),
        (None, Some([0.0, 0.0, 640.0, 360.0]))
    );
    // the client leaves by itself.
    let top = d.wins[b].top;
    d.c.send(top, 12, &[]);
    settle(&mut d.s);
    d.step(0);
    d.step(LONG);
    assert_eq!(d.rect(b), before, "the view from before fullscreen");
}

#[test]
fn closing_window_fades_from_its_last_frame() {
    let gpu = Gpu::new(GpuKind::Hasvk, &[], true).unwrap();
    let mut target = Offscreen::new(&gpu, SIZE.0, SIZE.1).unwrap();
    let mut d = desk(1.0);
    let a = d.open(200);
    d.step(LONG);
    let f = d.frame(&gpu);
    target
        .render(&f.uploads, &f.foreign, &f.draws, BACKGROUND)
        .unwrap();
    d.close(a);
    d.step(60 * MS);
    assert!(d.shell().is_animating());
    let f = d.frame(&gpu);
    assert_eq!(f.draws.len(), 1);
    let alpha = f.draws[0].push.color[0];
    assert!((0.1..0.9).contains(&alpha), "{alpha}");
    let out = target
        .render(&[], &f.foreign, &f.draws, BACKGROUND)
        .unwrap();
    let mid = out[(180 * 640 + 320) * 4];
    assert!(mid > 46 && mid < 200, "{mid}");
    d.step(LONG);
    let f = d.frame(&gpu);
    assert!(f.draws.is_empty() && f.damage.x2 > 0, "yeri temizlenir");
    assert!(!d.shell().is_animating());
    assert_eq!(gpu.validation_errors(), 0);
}

#[test]
fn client_death_mid_animation_is_clean() {
    let gpu = Gpu::new(GpuKind::Hasvk, &[], true).unwrap();
    let mut d = desk(0.5);
    for i in 0..4 {
        d.open(i + 1);
        d.frame(&gpu);
    }
    d.act(Action::FocusWorkspaceDown);
    d.act(Action::FocusWorkspaceUp);
    d.act(Action::FocusColumnLeft);
    d.step(20 * MS);
    d.frame(&gpu);
    d.c = connect(&mut d.s);
    settle(&mut d.s);
    d.wins.clear();
    d.step(10 * MS);
    d.frame(&gpu);
    d.step(LONG);
    let f = d.frame(&gpu);
    assert_eq!((f.draws.len(), d.shell().workspace_count()), (0, 1));
    assert_eq!(d.active(), None);
    // actions on an empty desktop are harmless.
    for a in [
        Action::CloseWindow,
        Action::FullscreenWindow,
        Action::MoveColumnLeft,
        Action::MoveToWorkspaceDown,
        Action::FocusColumnRight,
        Action::FocusWorkspaceDown,
    ] {
        d.act(a);
    }
    d.step(LONG);
    assert_eq!(gpu.validation_errors(), 0);
}

#[test]
fn stubborn_client_is_clipped() {
    let gpu = Gpu::new(GpuKind::Hasvk, &[], true).unwrap();
    let mut d = desk(0.5);
    let (a, b) = (d.open(1), d.open(2));
    d.paint_size(a, 90, 600, 500);
    d.paint_size(b, 80, 100, 50);
    d.step(LONG);
    let f = d.frame(&gpu);
    let dst: Vec<_> = f.draws.iter().map(|d| d.push.dst).collect();
    assert!(dst.contains(&[0.0, 0.0, 317.0, 360.0]), "{dst:?}");
    assert!(dst.contains(&[322.0, 0.0, 100.0, 50.0]), "{dst:?}");
    let src = f
        .draws
        .iter()
        .find(|d| d.push.dst[0] == 0.0)
        .unwrap()
        .push
        .src;
    assert_eq!(src, [0.0, 0.0, 317.0 / 600.0, 360.0 / 500.0]);
}

#[test]
fn width_limits_are_respected() {
    let mut d = desk(0.5);
    let a = d.open(1);
    let top = d.wins[a].top;
    d.c.send(top, 8, &[400, 0]); // set_min_size
    settle(&mut d.s);
    d.step(0);
    assert_eq!(d.wins[a].size.0, 400);
    d.c.send(top, 8, &[0, 0]);
    d.c.send(top, 7, &[200, 0]); // set_max_size
    settle(&mut d.s);
    d.step(0);
    assert_eq!(d.wins[a].size.0, 200);
}

#[test]
fn hidden_windows_get_no_frame_callbacks() {
    let mut d = desk(1.0);
    let (a, b) = (d.open(1), d.open(2));
    d.step(LONG);
    let want = |d: &mut Desk, i: usize| {
        let cb = d.c.id();
        let s = d.wins[i].surface;
        d.c.send(s, 3, &[cb]);
        d.c.commit(s);
        settle(&mut d.s);
        cb
    };
    let (ca, cb) = (want(&mut d, a), want(&mut d, b));
    compose::frame_shown(&mut d.s, 1);
    let done: Vec<_> = d
        .read()
        .iter()
        .filter(|m| m.op == 0)
        .map(|m| m.id)
        .collect();
    assert!(done.contains(&cb) && !done.contains(&ca), "{done:?}");
    d.act(Action::FocusColumnLeft);
    d.step(30 * MS);
    compose::frame_shown(&mut d.s, 2);
    assert!(
        d.read().iter().any(|m| (m.id, m.op) == (ca, 0)),
        "comes when visible"
    );
}

#[test]
fn mouse_focus_respects_the_scroll_limit() {
    let mut d = desk(0.5);
    let (a, b, c) = (d.open(1), d.open(2), d.open(3));
    d.step(LONG);
    // b and c are on screen; a being visible needs a scroll.
    let (pa, pb) = (d.wins[a].ptr, d.wins[b].ptr);
    assert!(!d.shell().focus(pa, 0.0));
    assert_eq!(d.active(), Some(c));
    assert!(d.shell().focus(pb, 0.0));
    assert_eq!(d.active(), Some(b));
    let x = d.rect(b).unwrap()[0];
    let hit = d.shell().surface_at(x + 10.0, 20.0);
    assert_eq!(hit, Some((pb, 10.0, 20.0)));
    assert!(d.shell().focus(pa, f64::INFINITY));
}

#[test]
fn many_windows_spill_to_the_next_workspace() {
    let mut d = desk(0.1);
    for _ in 0..65 {
        d.open(1);
        d.wins.truncate(65);
    }
    assert_eq!(d.shell().workspace(), 1);
    assert_eq!(d.active(), Some(64));
}

#[test]
fn output_resize_moves_everything_at_once() {
    let mut d = desk(1.0);
    let a = d.open(1);
    d.step(LONG);
    let now = d.now;
    d.s.with_shell(|shell, s| shell.step(s, now, (800, 500)));
    d.read();
    assert_eq!((d.wins[a].size.0, d.wins[a].size.1), (800, 500));
    assert_eq!(d.rect(a), Some([0.0, 0.0, 800.0, 500.0]));
}

#[test]
fn partial_equals_full_while_everything_moves() {
    for kind in [GpuKind::Hasvk, GpuKind::Llvmpipe] {
        let gpu = Gpu::new(kind, &[], true).unwrap();
        let mut target = Offscreen::new(&gpu, SIZE.0, SIZE.1).unwrap();
        let mut images: Vec<_> = (0..3)
            .map(|_| Offscreen::new(&gpu, SIZE.0, SIZE.1).unwrap())
            .collect();
        let mut ring = DamageRing::new(3);
        let mut d = desk(0.4);
        let mut x = 0x1357_9bdfu32;
        let mut rnd = move |n: u32| {
            x ^= x << 13;
            x ^= x >> 17;
            x ^= x << 5;
            (x >> 8) % n
        };
        let mut open: Vec<usize> = Vec::new();
        for step in 0..120usize {
            match rnd(14) {
                0 | 1 if open.len() < 6 => open.push(d.open(rnd(256) as u8)),
                2 if !open.is_empty() => {
                    let i = open.remove(rnd(open.len() as u32) as usize);
                    d.close(i);
                }
                3 => d.act(Action::FocusColumnLeft),
                4 => d.act(Action::FocusColumnRight),
                5 => d.act(Action::MoveColumnLeft),
                6 => d.act(Action::FocusWorkspaceDown),
                7 => d.act(Action::FocusWorkspaceUp),
                8 => d.act(Action::MaximizeColumn),
                9 => d.act(Action::FullscreenWindow),
                10 => d.act(Action::MoveToWorkspaceDown),
                _ => {
                    if let Some(&i) = open.last() {
                        d.paint(i, rnd(256) as u8);
                    }
                }
            }
            d.step(rnd(60) as u64 * MS);
            let f = d.frame(&gpu);
            ring.add(f.damage);
            let n = step % 3;
            let mut pass = Pass {
                uploads: &f.uploads,
                foreign: &f.foreign,
                draws: &f.draws,
                clear: BACKGROUND,
                damage: ring.take(n),
            };
            let partial = images[n].render_pass(&pass).unwrap();
            pass.uploads = &[];
            pass.damage = None;
            let full = target.render_pass(&pass).unwrap();
            if let Some(at) = (0..full.len()).find(|&i| full[i] != partial[i]) {
                let (x, y) = (at / 4 % 640, at / 4 / 640);
                panic!(
                    "{kind:?} step {step}: ({x},{y}) {} != {}",
                    partial[at], full[at]
                );
            }
        }
        assert_eq!(gpu.validation_errors(), 0);
    }
}

#[test]
fn shadows_stay_outside_the_window() {
    let gpu = Gpu::new(GpuKind::Hasvk, &[], true).unwrap();
    let mut d = desk(0.5);
    let a = d.open(1);
    let (xdg, w, h) = (d.wins[a].xdg, d.wins[a].size.0, d.wins[a].size.1);
    // 10-pixel shadow, then the actual window.
    d.c.send(xdg, 3, &[10, 10, w as u32, h as u32]);
    d.paint_size(a, 90, w + 20, h + 20);
    d.step(LONG);
    let f = d.frame(&gpu);
    let push = f.draws[0].push;
    assert_eq!(push.dst, [0.0, 0.0, w as f32, h as f32]);
    let (tw, th) = (w as f32 + 20.0, h as f32 + 20.0);
    assert_eq!(
        push.src,
        [10.0 / tw, 10.0 / th, w as f32 / tw, h as f32 / th]
    );
    let ptr = d.wins[a].ptr;
    assert_eq!(d.shell().surface_at(3.0, 4.0), Some((ptr, 13.0, 14.0)));
    assert_eq!(d.shell().position_of(ptr), Some((-10.0, -10.0)));
    // the damage moves too: in the content (50, 60) → on screen (40, 50).
    let s = d.wins[a].surface;
    let b = d.c.buffer(d.pool, 0, w + 20, h + 20, XRGB);
    d.c.attach(s, b);
    d.c.damage_buffer(s, 50, 60, 5, 5);
    d.c.commit(s);
    settle(&mut d.s);
    let f = d.frame(&gpu);
    assert_eq!(
        (f.damage.x1, f.damage.y1, f.damage.x2, f.damage.y2),
        (40, 50, 45, 55)
    );
    d.c.send(xdg, 3, &[0, 0, 0, 5]);
    settle(&mut d.s);
    assert_eq!(error_of(&d.c.recv()), Some((xdg, 5)));
}

thread_local! {
    static TIME: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// time passes with nothing moving on screen: no frame is drawn, only the clock advances.
fn idle(d: &mut Desk, ns: u64) {
    d.s.shell.as_mut().unwrap().time = || TIME.get();
    d.now += ns;
    TIME.set(d.now);
}

#[test]
fn animation_after_an_idle_period_is_not_skipped() {
    let mut d = desk(1.0);
    d.open(1);
    let b = d.open(2);
    d.step(LONG);
    let x = |d: &Desk| {
        let shell = d.s.shell.as_ref().unwrap();
        shell.position_of(d.wins[b].ptr).unwrap().0
    };
    let start = x(&d);
    idle(&mut d, 5_000 * MS);
    assert!(d.s.act(&Action::FocusColumnLeft));
    d.step(16 * MS);
    assert!(d.s.shell.as_ref().unwrap().is_animating());
    assert!((x(&d) - start).abs() < 200.0, "{} -> {}", start, x(&d));
    d.step(LONG);
    assert!(x(&d) >= start + 600.0);
}

#[test]
fn closing_after_an_idle_period_fades() {
    let mut d = desk(0.5);
    let a = d.open(1);
    let gpu = Gpu::new(GpuKind::Llvmpipe, &[], true).unwrap();
    compose::frame(&mut d.s, &gpu, SIZE);
    d.step(LONG);
    idle(&mut d, 5_000 * MS);
    let (top, xdg, surface) = (d.wins[a].top, d.wins[a].xdg, d.wins[a].surface);
    for id in [top, xdg, surface] {
        d.c.send(id, 0, &[]);
    }
    settle(&mut d.s);
    d.step(16 * MS);
    let scene = d.s.shell.as_ref().unwrap().scene();
    assert!(scene.iter().any(|p| matches!(p.what, What::Closing(_))));
}
