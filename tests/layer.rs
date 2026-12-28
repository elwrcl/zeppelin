//! layer surfaces: place, reserved space, order, input and lifetime.

mod common;

use common::*;
use std::sync::Arc;
use zeppelin::abi::Surface;
use zeppelin::compose::{self, BACKGROUND};
use zeppelin::config::{Action, Config, Width};
use zeppelin::pacing::Pacing;
use zeppelin::permit::Answer;
use zeppelin::seat::Seat;
use zeppelin::server::Server;
use zeppelin::shell::{Shell, What};
use zeppelin::vk::offscreen::Offscreen;
use zeppelin::vk::{Gpu, GpuKind};

const SIZE: (u32, u32) = (640, 360);
const LONG: u64 = 3_000_000_000;

const TOP: u32 = 1;
const BOTTOM: u32 = 2;
const LEFT: u32 = 4;
const RIGHT: u32 = 8;
const ALL: u32 = 15;

const L_BACKGROUND: u32 = 0;
const L_BOTTOM: u32 = 1;
const L_TOP: u32 = 2;
const L_OVERLAY: u32 = 3;

struct App {
    c: RawClient,
    ids: Ids,
    shm: Shm,
    pool: u32,
    offset: i32,
    shell: u32,
    pointer: u32,
    keyboard: u32,
    seat: u32,
}

#[derive(Clone, Copy, Debug)]
struct Lay {
    surface: u32,
    id: u32,
    ptr: *mut Surface,
}

/// the layer surface's requests.
#[derive(Clone, Copy)]
struct Want {
    layer: u32,
    size: (u32, u32),
    anchor: u32,
    zone: i32,
    margin: [i32; 4],
    keyboard: u32,
}

const BAR: Want = Want {
    layer: L_TOP,
    size: (0, 34),
    anchor: TOP | LEFT | RIGHT,
    zone: 34,
    margin: [0; 4],
    keyboard: 0,
};

const WALLPAPER: Want = Want {
    layer: L_BACKGROUND,
    size: (0, 0),
    anchor: ALL,
    zone: -1,
    ..BAR
};

struct Desk {
    s: Box<Server>,
    now: u64,
    size: (u32, u32),
    gpu: Arc<Gpu>,
    target: Offscreen,
}

fn sized(size: (u32, u32), width: f64) -> Desk {
    let gpu = Gpu::new(GpuKind::Llvmpipe, &[], true).unwrap();
    let target = Offscreen::new(&gpu, size.0, size.1).unwrap();
    let mut config = Config::default();
    config.layout.default_width = Width::Proportion(width);
    config.layout.gaps = 0.0;
    config.layout.struts = Default::default();
    config.slowdown = 1.0;
    let mut s = Server::new().unwrap();
    s.shell = Some(Box::new(Shell::new(&config, 0)));
    s.seat = Some(Box::new(Seat::new(&config.input).unwrap()));
    let mut d = Desk {
        s,
        now: 0,
        size,
        gpu,
        target,
    };
    d.step();
    d
}

fn desk(width: f64) -> Desk {
    sized(SIZE, width)
}

impl Desk {
    fn step(&mut self) -> Vec<u8> {
        self.now += LONG;
        self.s.step(self.now, self.size);
        let f = compose::frame(&mut self.s, &self.gpu, self.size);
        let out = self
            .target
            .render(&f.uploads, &f.foreign, &f.draws, BACKGROUND)
            .unwrap();
        settle(&mut self.s);
        assert_eq!(self.gpu.validation_errors(), 0);
        out
    }

    fn app(&mut self) -> App {
        let mut c = connect(&mut self.s);
        let registry = c.id();
        c.send(1, 1, &[registry]);
        let ids = Ids {
            registry,
            compositor: c.bind(registry, 1, "wl_compositor", 4),
            shm: c.bind(registry, 2, "wl_shm", 1),
            wm_base: c.bind(registry, 3, "xdg_wm_base", 3),
        };
        settle(&mut self.s);
        let shell = c.bind(registry, 18, "zwlr_layer_shell_v1", 4);
        let seat = c.bind(registry, 5, "wl_seat", 7);
        let (pointer, keyboard) = (c.id(), c.id());
        c.send(seat, 0, &[pointer]);
        c.send(seat, 1, &[keyboard]);
        let shm = Shm::new(1 << 25);
        let pool = c.pool(&ids, &shm);
        settle(&mut self.s);
        c.recv();
        App {
            c,
            ids,
            shm,
            pool,
            offset: 0,
            shell,
            pointer,
            keyboard,
            seat,
        }
    }

    fn rect(&self, p: *mut Surface) -> Option<[f64; 4]> {
        let scene = self.s.shell.as_ref().unwrap().scene();
        let mine = |w: What| w == What::Window(p);
        scene.iter().find(|x| mine(x.what)).map(|x| x.rect)
    }
}

impl App {
    fn fill(&mut self, surface: u32, w: i32, h: i32, gray: u8) {
        let px = [gray, gray, gray, 255].repeat((w * h) as usize);
        self.shm.write(self.offset as u64, &px);
        let b = self.c.buffer(self.pool, self.offset, w, h, ARGB);
        self.offset += w * h * 4;
        self.c.attach(surface, b);
        self.c.damage_buffer(surface, 0, 0, w, h);
        self.c.commit(surface);
    }

    /// a layer with settings given but not committed.
    fn raw(&mut self, d: &mut Desk, w: Want) -> Lay {
        let (surface, id) = (self.c.surface(&self.ids), self.c.id());
        let mut body = vec![id, surface, 0, w.layer];
        body.extend(string("deneme"));
        self.c.send(self.shell, 0, &body);
        self.set(id, w);
        settle(&mut d.s);
        let ptr = *d.s.surfaces().last().unwrap();
        Lay { surface, id, ptr }
    }

    fn set(&mut self, id: u32, w: Want) {
        self.c.send(id, 0, &[w.size.0, w.size.1]);
        self.c.send(id, 1, &[w.anchor]);
        self.c.send(id, 2, &[w.zone as u32]);
        self.c.send(id, 3, &w.margin.map(|m| m as u32));
        self.c.send(id, 4, &[w.keyboard]);
    }

    /// the last reported size and serial.
    fn configured(&mut self, d: &mut Desk, l: Lay) -> Option<(i32, i32, u32)> {
        settle(&mut d.s);
        let m = self.c.recv();
        assert_eq!(error_of(&m), None);
        let m = m.iter().rfind(|m| (m.id, m.op) == (l.id, 0))?;
        Some((m.body[1] as i32, m.body[2] as i32, m.body[0]))
    }

    /// a visible layer; its size.
    fn layer(&mut self, d: &mut Desk, w: Want, gray: u8) -> (Lay, (i32, i32)) {
        let l = self.raw(d, w);
        self.c.commit(l.surface);
        let (cw, ch, serial) = self.configured(d, l).expect("configure yok");
        self.c.send(l.id, 6, &[serial]);
        self.fill(l.surface, cw, ch, gray);
        settle(&mut d.s);
        d.step();
        d.step();
        (l, (cw, ch))
    }

    fn window(&mut self, d: &mut Desk, gray: u8) -> Lay {
        let surface = self.c.window(&mut d.s, &self.ids);
        let ptr = *d.s.surfaces().last().unwrap();
        self.fill(surface, d.size.0 as i32, d.size.1 as i32, gray);
        settle(&mut d.s);
        d.step();
        d.step();
        self.c.recv();
        Lay {
            surface,
            id: surface + 2,
            ptr,
        }
    }

    fn error(&mut self, d: &mut Desk) -> Option<(u32, u32)> {
        settle(&mut d.s);
        error_of(&self.c.recv())
    }
}

#[test]
fn bar_reserves_its_height() {
    let mut d = sized((1366, 768), 1.0);
    let mut a = d.app();
    let w = a.window(&mut d, 10);
    assert_eq!(d.rect(w.ptr), Some([0.0, 0.0, 1366.0, 768.0]));
    let (bar, size) = a.layer(&mut d, BAR, 90);
    assert_eq!(size, (1366, 34));
    assert_eq!(d.rect(w.ptr), Some([0.0, 34.0, 1366.0, 734.0]));
    let m = a.c.recv();
    let top = m.iter().rfind(|m| (m.id, m.op) == (w.id, 0));
    assert!(top.is_none_or(|m| m.body[..2] == [1366, 734]));
    // hiding gives the room back at once; showing again takes it.
    a.c.attach(bar.surface, 0);
    a.c.commit(bar.surface);
    settle(&mut d.s);
    d.step();
    assert_eq!(d.rect(w.ptr), Some([0.0, 0.0, 1366.0, 768.0]));
    a.c.recv();
    a.c.commit(bar.surface);
    let (.., serial) = a.configured(&mut d, bar).expect("baseline configure");
    a.c.send(bar.id, 6, &[serial]);
    a.fill(bar.surface, 1366, 34, 90);
    settle(&mut d.s);
    d.step();
    assert_eq!(d.rect(w.ptr).unwrap()[1], 34.0);
}

#[test]
fn two_bars_on_the_same_edge_stack() {
    let mut d = desk(1.0);
    let mut a = d.app();
    let w = a.window(&mut d, 10);
    a.layer(&mut d, BAR, 90);
    let second = Want {
        size: (0, 20),
        zone: 20,
        margin: [5, 0, 0, 0],
        ..BAR
    };
    a.layer(&mut d, second, 91);
    assert_eq!(d.rect(w.ptr), Some([0.0, 59.0, 640.0, 301.0]));
    let out = d.step();
    let gray = |y: u32| out[(y * 640 * 4 + 1) as usize];
    assert_eq!((gray(33), gray(38), gray(39), gray(58)), (90, 30, 91, 91));
}

#[test]
fn corner_surface_reserves_nothing() {
    let mut d = desk(1.0);
    let mut a = d.app();
    let w = a.window(&mut d, 10);
    let toast = Want {
        size: (100, 50),
        anchor: TOP | RIGHT,
        zone: 50,
        margin: [7, 9, 0, 0],
        ..BAR
    };
    a.layer(&mut d, toast, 90);
    assert_eq!(d.rect(w.ptr), Some([0.0, 0.0, 640.0, 360.0]));
    let out = d.step();
    let gray = |x: u32, y: u32| out[((y * 640 + x) * 4 + 1) as usize];
    assert_eq!((gray(531, 7), gray(630, 56)), (90, 90));
    assert_eq!((gray(530, 7), gray(631, 7), gray(600, 57)), (10, 10, 10));
}

#[test]
fn layer_errors() {
    let fails = |f: &dyn Fn(&mut Desk, &mut App) -> u32| {
        let mut d = desk(1.0);
        let mut a = d.app();
        let id = f(&mut d, &mut a);
        let e = a.error(&mut d).expect("hata bekleniyordu");
        assert_eq!(e.0, id);
        e.1
    };
    let request = |op: u32, v: u32| {
        fails(&|d, a| {
            let l = a.raw(d, BAR);
            a.c.send(l.id, op, &[v]);
            l.id
        })
    };
    assert_eq!((request(1, 16), request(4, 3), request(8, 4)), (2, 3, 1));
    let zero = fails(&|d, a| {
        let l = a.raw(
            d,
            Want {
                anchor: TOP | LEFT,
                ..BAR
            },
        );
        a.c.commit(l.surface);
        l.id
    });
    assert_eq!(zero, 1);
    let early = fails(&|d, a| {
        let l = a.raw(d, BAR);
        a.c.commit(l.surface);
        a.fill(l.surface, 640, 34, 1);
        l.id
    });
    assert_eq!(early, 0);
    let role = fails(&|d, a| {
        let w = a.window(d, 1);
        let id = a.c.id();
        let body = [&[id, w.surface, 0, 2][..], &string("x")].concat();
        a.c.send(a.shell, 0, &body);
        a.shell
    });
    assert_eq!(role, 0);
    let used = fails(&|_, a| {
        let s = a.c.surface(&a.ids);
        a.fill(s, 5, 5, 1);
        let id = a.c.id();
        a.c.send(a.shell, 0, &[&[id, s, 0, 2][..], &string("x")].concat());
        a.shell
    });
    assert_eq!(used, 2);
    let layer = fails(&|_, a| {
        let (s, id) = (a.c.surface(&a.ids), a.c.id());
        a.c.send(a.shell, 0, &[&[id, s, 0, 4][..], &string("x")].concat());
        a.shell
    });
    assert_eq!(layer, 1);
}

#[test]
fn configure_then_map() {
    let mut d = desk(1.0);
    let mut a = d.app();
    let l = a.raw(&mut d, BAR);
    assert_eq!(a.configured(&mut d, l), None, "none before the first commit");
    a.c.commit(l.surface);
    let (w, h, serial) = a.configured(&mut d, l).unwrap();
    assert_eq!((w, h), (640, 34));
    // a commit with the same settings doesn't produce a new configure.
    a.c.commit(l.surface);
    assert_eq!(a.configured(&mut d, l), None);
    d.step();
    a.c.send(l.id, 6, &[serial]);
    a.fill(l.surface, 640, 34, 1);
    settle(&mut d.s);
    d.step();
    assert_eq!(a.configured(&mut d, l), None);
    // a size change is reported.
    a.c.send(l.id, 0, &[0, 50]);
    a.c.commit(l.surface);
    settle(&mut d.s);
    d.step();
    let (w, h, _) = a.configured(&mut d, l).unwrap();
    assert_eq!((w, h), (640, 50));
}

#[test]
fn resize_when_another_bar_opens() {
    let mut d = desk(1.0);
    let mut a = d.app();
    let side = Want {
        size: (40, 0),
        anchor: LEFT | TOP | BOTTOM,
        zone: 40,
        ..BAR
    };
    // a panel filling the remaining area gets shorter when a bar opens.
    let panel = Want {
        size: (50, 0),
        anchor: RIGHT | TOP | BOTTOM,
        zone: 0,
        ..BAR
    };
    let (panel, size) = a.layer(&mut d, panel, 1);
    assert_eq!(size, (50, 360));
    a.layer(&mut d, BAR, 2);
    a.layer(&mut d, side, 3);
    let w = a.window(&mut d, 10);
    assert_eq!(d.rect(w.ptr), Some([40.0, 34.0, 600.0, 326.0]));
    let l = d.s.shell.as_ref().unwrap();
    let placed = l.scene();
    let at = placed.iter().find(|p| p.what == What::Layer(panel.ptr));
    assert_eq!(at.unwrap().rect, [590.0, 34.0, 50.0, 326.0]);
}

#[test]
fn dead_client_gives_the_space_back() {
    let mut d = desk(1.0);
    let (mut a, mut b) = (d.app(), d.app());
    let w = a.window(&mut d, 10);
    b.layer(&mut d, BAR, 90);
    assert_eq!(d.rect(w.ptr).unwrap()[1], 34.0);
    drop(b);
    settle(&mut d.s);
    d.step();
    d.step();
    assert_eq!(d.rect(w.ptr), Some([0.0, 0.0, 640.0, 360.0]));
    assert!(d.s.shell.as_ref().unwrap().layers.is_empty());
    // the object and the surface can both die in either order.
    let mut c = d.app();
    let (l, _) = c.layer(&mut d, BAR, 1);
    c.c.send(l.surface, 0, &[]);
    c.c.send(l.id, 0, &[5, 5]);
    c.c.send(l.id, 7, &[]);
    assert_eq!(c.error(&mut d), None);
}

#[test]
fn fullscreen_ignores_the_bar() {
    let mut d = desk(1.0);
    let mut a = d.app();
    let w = a.window(&mut d, 10);
    a.layer(&mut d, BAR, 90);
    d.s.act(&Action::FullscreenWindow);
    d.step();
    d.step();
    assert_eq!(d.rect(w.ptr), Some([0.0, 0.0, 640.0, 360.0]));
}

#[test]
fn dialog_is_centered_in_the_free_area() {
    let mut d = desk(1.0);
    let mut a = d.app();
    a.layer(
        &mut d,
        Want {
            size: (0, 60),
            zone: 60,
            ..BAR
        },
        90,
    );
    let surface = a.c.surface(&a.ids);
    let (xdg, top) = (a.c.id(), a.c.id());
    a.c.send(a.ids.wm_base, 2, &[xdg, surface]);
    a.c.send(xdg, 1, &[top]);
    a.c.send(top, 7, &[100, 100]);
    a.c.send(top, 8, &[100, 100]);
    a.c.commit(surface);
    settle(&mut d.s);
    let ptr = *d.s.surfaces().last().unwrap();
    let ack = a.c.recv().into_iter().rfind(|m| (m.id, m.op) == (xdg, 0));
    a.c.send(xdg, 4, &ack.unwrap().body);
    a.fill(surface, 100, 100, 5);
    settle(&mut d.s);
    d.step();
    d.step();
    assert_eq!(d.rect(ptr), Some([270.0, 160.0, 100.0, 100.0]));
}

// ---- drawing and input ----

const BTN_LEFT: u32 = 0x110;
const KEY_A: u32 = 30;

const LAUNCHER: Want = Want {
    layer: L_OVERLAY,
    size: (200, 100),
    anchor: 0,
    zone: 0,
    keyboard: 1,
    ..BAR
};

impl Desk {
    fn motion(&mut self, x: f64, y: f64) {
        self.s.with_seat(|seat, s| seat.motion(s, x, y, 1));
        settle(&mut self.s);
    }

    fn click(&mut self, x: f64, y: f64) {
        self.motion(x, y);
        for down in [true, false] {
            self.s
                .with_seat(|seat, s| seat.button(s, BTN_LEFT, down, 1));
        }
        settle(&mut self.s);
    }

    fn key(&mut self, down: bool) {
        self.s.with_seat(|seat, s| seat.key(s, KEY_A, down, 1));
        settle(&mut self.s);
    }

    /// presses a key; returns who received it.
    fn typed(&mut self) -> Option<*mut Surface> {
        self.key(true);
        self.key(false);
        self.s.seat.as_ref().unwrap().keyboard_focus()
    }

    fn done(&mut self, a: &mut App, surface: u32) -> bool {
        let cb = a.c.id();
        a.c.send(surface, 3, &[cb]);
        a.c.commit(surface);
        settle(&mut self.s);
        self.step();
        compose::frame_shown(&mut self.s, 5);
        settle(&mut self.s);
        a.c.recv().iter().any(|m| (m.id, m.op) == (cb, 0))
    }
}

impl App {
    /// keyboard events, except modifiers.
    fn keys(&mut self) -> Vec<(u32, Vec<u32>)> {
        let m = self.c.recv();
        assert_eq!(error_of(&m), None);
        let mine = m.into_iter().filter(|m| m.id == self.keyboard && m.op != 4);
        mine.map(|m| (m.op, m.body)).collect()
    }

    fn popup(&mut self, d: &mut Desk, parent: u32, w: u32, h: u32) -> (u32, u32, u32) {
        let positioner = self.c.id();
        self.c.send(self.ids.wm_base, 1, &[positioner]);
        self.c.send(positioner, 1, &[w, h]);
        self.c.send(positioner, 2, &[10, 10, 1, 1]);
        self.c.send(positioner, 3, &[8]);
        self.c.send(positioner, 4, &[8]);
        let surface = self.c.surface(&self.ids);
        let (xdg, id) = (self.c.id(), self.c.id());
        self.c.send(self.ids.wm_base, 2, &[xdg, surface]);
        self.c.send(xdg, 2, &[id, parent, positioner]);
        settle(&mut d.s);
        (surface, xdg, id)
    }
}

fn gray(out: &[u8], x: u32, y: u32) -> u8 {
    out[((y * SIZE.0 + x) * 4 + 1) as usize]
}

#[test]
fn layers_stack_around_the_windows() {
    let mut d = desk(0.5);
    let mut a = d.app();
    // even if opened in reverse order, the layer decides.
    let box_at = |layer, x: i32| Want {
        layer,
        size: (100, 100),
        anchor: TOP | LEFT,
        zone: -1,
        margin: [50, 0, 0, x],
        keyboard: 0,
    };
    a.layer(&mut d, box_at(L_OVERLAY, 150), 200);
    a.layer(&mut d, box_at(L_TOP, 100), 150);
    a.window(&mut d, 100);
    a.layer(&mut d, box_at(L_BOTTOM, 300), 50);
    a.layer(&mut d, WALLPAPER, 20);
    let out = d.step();
    assert_eq!(gray(&out, 10, 10), 100, "pencere");
    assert_eq!((gray(&out, 120, 60), gray(&out, 160, 60)), (150, 200));
    // the window covers the background (0..320); the rest is above the wallpaper.
    assert_eq!((gray(&out, 310, 60), gray(&out, 330, 60)), (100, 50));
    assert_eq!(gray(&out, 500, 300), 20);
}

#[test]
fn fullscreen_covers_the_bar_but_not_the_overlay() {
    let mut d = desk(1.0);
    let mut a = d.app();
    a.window(&mut d, 100);
    a.layer(&mut d, BAR, 150);
    a.layer(&mut d, LAUNCHER, 200);
    assert_eq!(gray(&d.step(), 5, 5), 150);
    d.s.act(&Action::FullscreenWindow);
    settle(&mut d.s);
    d.step();
    let out = d.step();
    assert_eq!((gray(&out, 5, 5), gray(&out, 320, 180)), (100, 200));
    d.s.act(&Action::FocusWorkspaceDown);
    d.step();
    assert_eq!(gray(&d.step(), 5, 5), 150, "the bar comes back on empty space");
}

#[test]
fn exclusive_layer_gets_every_key() {
    let mut d = desk(1.0);
    let (mut a, mut b) = (d.app(), d.app());
    let w = a.window(&mut d, 10);
    a.keys();
    let (l, _) = b.layer(&mut d, LAUNCHER, 90);
    assert_eq!(d.typed(), Some(l.ptr));
    let e = a.keys();
    assert_eq!(
        e.iter().map(|e| e.0).collect::<Vec<_>>(),
        [2],
        "only leave"
    );
    let e = b.keys();
    assert_eq!(e[0].1[1], l.surface);
    assert_eq!(e.iter().map(|e| e.0).collect::<Vec<_>>(), [1, 3, 3]);
    // the window stays active.
    let focus = d.s.seat.as_ref().unwrap().focus();
    assert_eq!(focus, Some(w.ptr));
    // a top layer beats the one below; a lower layer can't take it by force.
    let top = Want {
        layer: L_TOP,
        ..LAUNCHER
    };
    b.layer(&mut d, top, 91);
    assert_eq!(d.typed(), Some(l.ptr));
    let mut d = desk(1.0);
    let mut a = d.app();
    let w = a.window(&mut d, 10);
    let low = Want {
        layer: L_BOTTOM,
        ..LAUNCHER
    };
    a.layer(&mut d, low, 91);
    assert_eq!(d.typed(), Some(w.ptr));
}

/// typed into the launcher even with no window, and Esc closes it.
#[test]
fn layer_gets_keys_on_an_empty_desktop() {
    let mut d = desk(1.0);
    let mut b = d.app();
    let (l, _) = b.layer(&mut d, LAUNCHER, 90);
    assert_eq!(d.typed(), Some(l.ptr));
    let focus = d.s.seat.as_ref().unwrap().focus();
    assert_eq!(focus, None, "etkin pencere yok");
    b.keys();
    for down in [true, false] {
        let r = d.s.with_seat(|seat, s| seat.key(s, 1, down, 1));
        assert_eq!(r, Some(zeppelin::seat::KeyResult::Sent));
    }
    settle(&mut d.s);
    let keys = b.keys();
    assert_eq!(keys.iter().filter(|e| e.0 == 3).count(), 2, "{keys:?}");
}

#[test]
fn closing_the_launcher_returns_the_keyboard() {
    for by_destroy in [true, false] {
        let mut d = desk(1.0);
        let mut a = d.app();
        let w = a.window(&mut d, 10);
        let (l, _) = a.layer(&mut d, LAUNCHER, 90);
        assert_eq!(d.typed(), Some(l.ptr));
        if by_destroy {
            a.c.send(l.id, 0, &[]);
            a.c.send(l.id, 7, &[]);
        } else {
            a.c.attach(l.surface, 0);
            a.c.commit(l.surface);
        }
        settle(&mut d.s);
        d.step();
        if !by_destroy {
            assert_eq!(d.typed(), Some(w.ptr));
        }
    }
}

#[test]
fn on_demand_layer_needs_a_click() {
    let mut d = desk(1.0);
    let mut a = d.app();
    let w = a.window(&mut d, 10);
    let panel = Want {
        keyboard: 2,
        ..LAUNCHER
    };
    let (l, _) = a.layer(&mut d, panel, 90);
    assert_eq!(d.typed(), Some(w.ptr));
    d.motion(320.0, 180.0);
    assert_eq!(d.typed(), Some(w.ptr), "hovering is not enough");
    d.click(320.0, 180.0);
    assert_eq!(d.typed(), Some(l.ptr));
    d.click(5.0, 5.0);
    assert_eq!(d.typed(), Some(w.ptr));
    d.click(320.0, 180.0);
    d.s.act(&Action::MaximizeColumn);
    assert_eq!(d.typed(), Some(w.ptr), "an action returns to the window");
    // a layer that doesn't want the keyboard doesn't take it on click either.
    a.set(
        l.id,
        Want {
            keyboard: 0,
            ..panel
        },
    );
    a.c.commit(l.surface);
    settle(&mut d.s);
    d.click(320.0, 180.0);
    assert_eq!(d.typed(), Some(w.ptr));
}

#[test]
fn hovering_does_not_steal_the_launcher() {
    let mut d = desk(0.5);
    let mut a = d.app();
    let _left = a.window(&mut d, 10);
    let right = a.window(&mut d, 20);
    let (l, _) = a.layer(&mut d, LAUNCHER, 90);
    d.motion(20.0, 20.0);
    assert_eq!(d.typed(), Some(l.ptr));
    let focus = d.s.seat.as_ref().unwrap().focus();
    assert_eq!(focus, Some(right.ptr), "window focus does not change either");
}

#[test]
fn binds_work_over_an_exclusive_layer() {
    let mut d = desk(1.0);
    let mut a = d.app();
    a.window(&mut d, 10);
    let (l, _) = a.layer(&mut d, LAUNCHER, 90);
    let sym = zeppelin::keyboard::keysym("a").unwrap();
    d.s.with_seat(|seat, _| {
        let mods = Default::default();
        seat.binds.push(zeppelin::seat::BoundKey {
            mods,
            sym,
            when_locked: false,
        });
    });
    a.keys();
    let r = d.s.with_seat(|seat, s| seat.key(s, KEY_A, true, 1));
    assert_eq!(r, Some(zeppelin::seat::KeyResult::Bound(0)));
    d.s.act(&Action::FocusWorkspaceDown);
    d.step();
    let keys = d.s.seat.as_ref().unwrap().keyboard_focus();
    assert_eq!(keys, Some(l.ptr), "the panel stays open");
}

#[test]
fn click_falls_through_an_empty_input_region() {
    let mut d = desk(1.0);
    let mut a = d.app();
    let w = a.window(&mut d, 10);
    let l = a.raw(
        &mut d,
        Want {
            keyboard: 0,
            ..LAUNCHER
        },
    );
    let region = a.c.id();
    a.c.send(a.ids.compositor, 1, &[region]);
    a.c.send(l.surface, 5, &[region]);
    a.c.commit(l.surface);
    let (cw, ch, serial) = a.configured(&mut d, l).unwrap();
    a.c.send(l.id, 6, &[serial]);
    a.fill(l.surface, cw, ch, 90);
    settle(&mut d.s);
    d.step();
    a.c.recv();
    d.motion(320.0, 180.0);
    let m = a.c.recv();
    let enter = m.iter().find(|m| (m.id, m.op) == (a.pointer, 0)).unwrap();
    assert_eq!(enter.body[1], w.surface);
}

#[test]
fn popup_of_a_layer_surface() {
    let mut d = desk(1.0);
    let (mut a, mut b) = (d.app(), d.app());
    let w = a.window(&mut d, 10);
    let (bar, _) = b.layer(&mut d, BAR, 90);
    d.motion(12.0, 5.0);
    b.c.recv();
    d.s.with_seat(|seat, s| seat.button(s, BTN_LEFT, true, 1));
    settle(&mut d.s);
    let m = b.c.recv();
    let press = m.iter().find(|m| (m.id, m.op) == (b.pointer, 3)).unwrap();
    let (surface, xdg, id) = b.popup(&mut d, 0, 60, 40);
    b.c.send(bar.id, 5, &[id]);
    b.c.send(id, 1, &[b.seat, press.body[0]]);
    b.c.commit(surface);
    settle(&mut d.s);
    let m = b.c.recv();
    assert_eq!(error_of(&m), None);
    let at = m.iter().find(|m| (m.id, m.op) == (id, 0)).unwrap();
    assert_eq!(at.body, [11, 11, 60, 40]);
    let ack = m.iter().find(|m| (m.id, m.op) == (xdg, 0)).unwrap();
    b.c.send(xdg, 4, &ack.body);
    b.fill(surface, 60, 40, 200);
    settle(&mut d.s);
    let out = d.step();
    assert_eq!(gray(&out, 30, 45), 200, "overflows the bar");
    d.s.with_seat(|seat, s| seat.button(s, BTN_LEFT, false, 1));
    // the bar takes its menu even if it doesn't want the keyboard; it closes when clicked outside.
    let menu = d.typed().unwrap();
    assert_eq!(unsafe { (*menu).id }, surface);
    d.click(400.0, 300.0);
    assert!(b.c.recv().iter().any(|m| (m.id, m.op) == (id, 1)));
    assert_eq!(d.typed(), Some(w.ptr));
}

#[test]
fn parentless_popup_is_an_error_at_commit() {
    let mut d = desk(1.0);
    let mut a = d.app();
    let (surface, ..) = a.popup(&mut d, 0, 60, 40);
    assert_eq!(a.error(&mut d), None);
    a.c.commit(surface);
    assert_eq!(a.error(&mut d), Some((a.ids.wm_base, 3)));
}

#[test]
fn clipboard_follows_the_layer_focus() {
    let mut d = desk(1.0);
    let (mut a, mut b) = (d.app(), d.app());
    let device = |a: &mut App| {
        let manager = a.c.bind(a.ids.registry, 7, "wl_data_device_manager", 3);
        let device = a.c.id();
        a.c.send(manager, 1, &[device, a.seat]);
        (manager, device)
    };
    let ((ma, da), (_, db)) = (device(&mut a), device(&mut b));
    a.window(&mut d, 10);
    let source = a.c.id();
    a.c.send(ma, 0, &[source]);
    a.c.send(source, 0, &string("text/plain"));
    a.c.send(da, 1, &[source, 0]);
    settle(&mut d.s);
    b.c.recv();
    b.layer(&mut d, LAUNCHER, 90);
    // `layer` may have read it: change focus once more.
    d.s.with_seat(|seat, s| seat.focus_lost(s));
    d.s.with_seat(|seat, s| seat.focus_gained(s, &[]));
    settle(&mut d.s);
    let m = b.c.recv();
    let selection = m.iter().rfind(|m| (m.id, m.op) == (db, 5)).unwrap();
    assert_ne!(selection.body[0], 0);
}

#[test]
fn covered_wallpaper_gets_no_frame_callback() {
    let mut d = desk(1.0);
    let (mut a, mut b) = (d.app(), d.app());
    let (wall, _) = b.layer(&mut d, WALLPAPER, 20);
    assert!(d.done(&mut b, wall.surface));
    // an opaque window covers everything.
    let surface = a.c.window(&mut d.s, &a.ids);
    let buffer = a.c.buffer(a.pool, 0, 640, 360, XRGB);
    a.c.attach(surface, buffer);
    a.c.commit(surface);
    settle(&mut d.s);
    d.step();
    d.step();
    assert!(!d.done(&mut b, wall.surface));
    d.s.act(&Action::FocusWorkspaceDown);
    d.step();
    d.step();
    compose::frame_shown(&mut d.s, 5);
    settle(&mut d.s);
    let m = b.c.recv();
    assert!(
        m.iter().any(|m| m.op == 0 && m.id > wall.id),
        "izin geri gelir"
    );
}

#[test]
fn layer_client_dies_with_the_keyboard() {
    let mut d = desk(1.0);
    let (mut a, mut b) = (d.app(), d.app());
    let w = a.window(&mut d, 10);
    for keyboard in [1, 2] {
        b.layer(
            &mut d,
            Want {
                keyboard,
                ..LAUNCHER
            },
            90,
        );
        d.click(320.0, 180.0);
        d.key(true);
        drop(std::mem::replace(&mut b, d.app()));
        settle(&mut d.s);
        d.step();
        d.key(false);
        assert_eq!(d.typed(), Some(w.ptr));
    }
    d.click(320.0, 180.0);
}

#[test]
fn no_key_stays_stuck_after_a_panel() {
    let mut d = desk(1.0);
    let mut a = d.app();
    let w = a.window(&mut d, 10);
    let (l, _) = a.layer(&mut d, LAUNCHER, 90);
    a.keys();
    d.key(true);
    a.c.attach(l.surface, 0);
    a.c.commit(l.surface);
    settle(&mut d.s);
    d.step();
    d.key(false);
    let e = a.keys();
    assert_eq!(e.iter().map(|e| e.0).collect::<Vec<_>>(), [3, 2, 1, 3]);
    assert_eq!(e[2].1[1..], [w.surface, 4, KEY_A]);
    assert_eq!(e[3].1[2..], [KEY_A, 0]);
}

#[test]
fn backdrop_surface_stays_behind_the_wallpaper() {
    let mut d = desk(1.0);
    let mut a = d.app();
    a.layer(&mut d, WALLPAPER, 20);
    let (_, _) = a.layer(&mut d, WALLPAPER, 70); // named "deneme", opened later
    assert_eq!(gray(&d.step(), 50, 50), 70);
    let rule = "layer-rule { match namespace=\"^den\"; place-within-backdrop true; }";
    // both have the same name: the rule puts both at the back, the order is kept.
    let mut config = Config::parse(rule).unwrap().0;
    config.layout.gaps = 0.0;
    d.s.with_shell(|shell, _| shell.configure(&config));
    assert_eq!(gray(&d.step(), 50, 50), 70);
    // one whose name doesn't match stays in front even if it opened first.
    let mut d = desk(1.0);
    d.s.with_shell(|shell, _| shell.configure(&config));
    let mut a = d.app();
    let (surface, id) = (a.c.surface(&a.ids), a.c.id());
    let body = [&[id, surface, 0, L_BACKGROUND][..], &string("kagit")].concat();
    a.c.send(a.shell, 0, &body);
    a.set(id, WALLPAPER);
    a.c.commit(surface);
    settle(&mut d.s);
    let ptr = *d.s.surfaces().last().unwrap();
    let l = Lay { surface, id, ptr };
    let (w, h, serial) = a.configured(&mut d, l).unwrap();
    a.c.send(id, 6, &[serial]);
    a.fill(surface, w, h, 20);
    settle(&mut d.s);
    a.layer(&mut d, WALLPAPER, 70);
    assert_eq!(gray(&d.step(), 50, 50), 20);
}

/// a bar, the wallpaper, and a window counted as heavy in focus.
fn heavy_desk(pacing: Pacing, gpu_ms: f32) -> (Desk, App, App, Lay, Lay) {
    let mut d = desk(1.0);
    d.s.pacing = pacing;
    let (mut a, mut b) = (d.app(), d.app());
    let w = a.window(&mut d, 10);
    let (bar, _) = b.layer(&mut d, BAR, 50);
    unsafe { (*w.ptr).gpu_ms = gpu_ms };
    (d, a, b, w, bar)
}

/// the window shows a new frame, the layer also asks for a frame permission; does it come at once?
fn allowed_at_once(d: &mut Desk, a: &mut App, b: &mut App, w: Lay, l: Lay) -> bool {
    let heavy = unsafe { (*w.ptr).gpu_ms };
    a.fill(w.surface, 64, 64, 10);
    let cb = b.c.id();
    b.c.send(l.surface, 3, &[cb]);
    b.c.commit(l.surface);
    settle(&mut d.s);
    d.step();
    unsafe { (*w.ptr).gpu_ms = heavy };
    b.c.recv();
    compose::frame_shown(&mut d.s, 1);
    settle(&mut d.s);
    b.c.recv().iter().any(|m| (m.id, m.op) == (cb, 0))
}

/// the bar can draw every frame even with a heavy window in focus (sparse permission was visibly slowing
/// the bar's animation when switching windows).
#[test]
fn bar_is_never_slowed_down() {
    let (mut d, mut a, mut b, w, bar) = heavy_desk(Pacing::Auto, 30.0);
    for _ in 0..3 {
        assert!(allowed_at_once(&mut d, &mut a, &mut b, w, bar));
    }
}

/// a popup whose parent hasn't been given yet can be moved; the server stays alive.
#[test]
fn popup_can_move_before_its_bar_adopts_it() {
    let mut d = desk(1.0);
    let mut b = d.app();
    let (bar, _) = b.layer(&mut d, BAR, 90);
    let (surface, xdg, id) = b.popup(&mut d, 0, 60, 40);
    let positioner = b.c.id();
    b.c.send(b.ids.wm_base, 1, &[positioner]);
    b.c.send(positioner, 1, &[70, 50]);
    b.c.send(positioner, 2, &[0, 0, 10, 10]);
    b.c.send(id, 2, &[positioner, 7]);
    settle(&mut d.s);
    b.c.send(bar.id, 5, &[id]);
    b.c.commit(surface);
    settle(&mut d.s);
    let m = b.c.recv();
    assert_eq!(error_of(&m), None);
    assert!(m.iter().any(|m| (m.id, m.op) == (xdg, 0)));
    let place = m.iter().find(|m| (m.id, m.op) == (id, 0)).unwrap();
    assert_eq!(place.body[2..], [70, 50], "the last rules are valid");
}

/// if a menu of a dead bar is committed again, it stays closed; the server stays alive.
#[test]
fn popup_survives_its_bar_and_commits_again() {
    let mut d = desk(1.0);
    let mut b = d.app();
    let (bar, _) = b.layer(&mut d, BAR, 90);
    let (surface, xdg, id) = b.popup(&mut d, 0, 60, 40);
    b.c.send(bar.id, 5, &[id]);
    b.c.commit(surface);
    settle(&mut d.s);
    let m = b.c.recv();
    let ack = m.iter().find(|m| (m.id, m.op) == (xdg, 0)).unwrap();
    b.c.send(xdg, 4, &ack.body);
    b.fill(surface, 60, 40, 200);
    settle(&mut d.s);
    d.step();
    b.c.send(bar.id, 7, &[]);
    b.c.attach(surface, 0);
    b.c.commit(surface);
    settle(&mut d.s);
    b.c.commit(surface);
    settle(&mut d.s);
    d.step();
    let m = b.c.recv();
    assert_eq!(error_of(&m), None);
    let done = m.iter().filter(|m| (m.id, m.op) == (id, 1)).count();
    assert_eq!(done, 1, "said once that it closed");
}

/// a layer under a fullscreen window is invisible: it can't take the keyboard either.
#[test]
fn hidden_top_layer_gets_no_keys() {
    let mut d = desk(1.0);
    let (mut a, mut b) = (d.app(), d.app());
    let w = a.window(&mut d, 10);
    let top = Want {
        layer: L_TOP,
        ..LAUNCHER
    };
    let (l, _) = b.layer(&mut d, top, 90);
    assert_eq!(d.typed(), Some(l.ptr));
    d.s.act(&Action::FullscreenWindow);
    d.step();
    assert_eq!(d.typed(), Some(w.ptr), "exclusive");
    d.s.act(&Action::FullscreenWindow);
    d.step();
    assert_eq!(d.typed(), Some(l.ptr), "visible again");
    let (over, _) = b.layer(&mut d, LAUNCHER, 91);
    d.s.act(&Action::FullscreenWindow);
    d.step();
    assert_eq!(d.typed(), Some(over.ptr), "the overlay is visible");
}

/// windows opened and closed in the background don't interrupt the launcher's keyboard for even a moment.
#[test]
fn windows_behind_the_launcher_do_not_touch_its_keyboard() {
    let mut d = desk(1.0);
    let (mut a, mut b) = (d.app(), d.app());
    let first = a.window(&mut d, 9);
    let (l, _) = b.layer(&mut d, LAUNCHER, 90);
    assert_eq!(d.typed(), Some(l.ptr));
    b.keys();
    let w = a.window(&mut d, 10);
    assert_eq!(b.keys(), [], "yeni pencere");
    assert_eq!(d.s.seat.as_ref().unwrap().focus(), Some(w.ptr));
    d.key(true);
    // the focused window dies; a key pressed before the next frame isn't lost either.
    for id in [w.id, w.surface + 1, w.surface] {
        a.c.send(id, 0, &[]);
    }
    settle(&mut d.s);
    d.key(false);
    d.key(true);
    d.key(false);
    let ops: Vec<_> = b.keys().iter().map(|e| e.0).collect();
    assert_eq!(ops, [3, 3, 3, 3]);
    d.step();
    assert_eq!(b.keys(), []);
    assert_eq!(d.s.seat.as_ref().unwrap().focus(), Some(first.ptr));
    // if the launcher's surface goes, the keyboard returns to the window at once.
    a.keys();
    b.c.send(l.id, 7, &[]);
    b.c.send(l.surface, 0, &[]);
    settle(&mut d.s);
    d.key(true);
    let ops: Vec<_> = a.keys().iter().map(|e| e.0).collect();
    assert_eq!(ops, [1, 3]);
}

/// a menu opened when the click ends: serial is the button's release. it opens even if a frame comes in between.
#[test]
fn menu_opened_by_a_button_release() {
    let mut d = desk(1.0);
    let mut b = d.app();
    let (bar, _) = b.layer(&mut d, BAR, 90);
    d.motion(12.0, 5.0);
    b.c.recv();
    for down in [true, false] {
        d.s.with_seat(|seat, s| seat.button(s, 0x111, down, 1));
    }
    settle(&mut d.s);
    let m = b.c.recv();
    let release = m.iter().rfind(|m| (m.id, m.op) == (b.pointer, 3)).unwrap();
    assert_eq!(release.body[3], 0, "the last event is the release");
    let serial = release.body[0];
    let (surface, xdg, id) = b.popup(&mut d, 0, 60, 40);
    d.step();
    b.c.send(bar.id, 5, &[id]);
    b.c.send(id, 1, &[b.seat, serial]);
    b.c.commit(surface);
    settle(&mut d.s);
    let m = b.c.recv();
    assert!(!m.iter().any(|m| (m.id, m.op) == (id, 1)), "popup_done");
    let ack = m.iter().find(|m| (m.id, m.op) == (xdg, 0)).unwrap();
    b.c.send(xdg, 4, &ack.body);
    b.fill(surface, 60, 40, 200);
    settle(&mut d.s);
    d.step();
    let menu = d.typed().expect("the menu takes the keyboard");
    assert_eq!(unsafe { (*menu).id }, surface);
}

/// keyboard or mouse input is not the user's request: menus don't open with it.
#[test]
fn enter_serial_opens_no_menu() {
    let mut d = desk(1.0);
    let mut b = d.app();
    let (bar, _) = b.layer(&mut d, BAR, 90);
    b.c.recv();
    d.motion(12.0, 5.0);
    let m = b.c.recv();
    let enter = m.iter().find(|m| (m.id, m.op) == (b.pointer, 0)).unwrap();
    let (surface, _, id) = b.popup(&mut d, 0, 60, 40);
    b.c.send(bar.id, 5, &[id]);
    b.c.send(id, 1, &[b.seat, enter.body[0]]);
    b.c.commit(surface);
    settle(&mut d.s);
    assert!(b.c.recv().iter().any(|m| (m.id, m.op) == (id, 1)));
}

// ---- izin ----

/// an unrecognized program's committed bar.
fn stranger() -> (Desk, App, App, Lay, Lay) {
    let mut d = desk(1.0);
    let mut a = d.app();
    let w = a.window(&mut d, 10);
    d.s.permits = asking();
    let mut b = d.app();
    d.s.identify(d.s.core.clients, program("bar/bar"));
    let bar = Want { keyboard: 1, ..BAR };
    let l = b.raw(&mut d, bar);
    b.c.commit(l.surface);
    settle(&mut d.s);
    d.step();
    (d, a, b, w, l)
}

#[test]
fn layer_surface_waits_for_the_answer() {
    let (mut d, _a, mut b, w, l) = stranger();
    assert_eq!(b.configured(&mut d, l), None, "no reply, no size");
    assert_eq!(d.rect(w.ptr).unwrap()[1], 0.0, "does not reserve room");
    assert_eq!(d.typed(), Some(w.ptr), "klavye alamaz");
    assert!(d.s.prompt.is_open());
    // a second surface doesn't open a new question.
    let second = b.raw(&mut d, WALLPAPER);
    b.c.commit(second.surface);
    settle(&mut d.s);
    answer(&mut d.s, Answer::Once);
    d.step();
    assert!(!d.s.prompt.is_open());
    let m = b.c.recv();
    for l in [l, second] {
        assert!(m.iter().any(|m| (m.id, m.op) == (l.id, 0)), "{l:?}");
    }
}

#[test]
fn denied_layer_surface_is_closed() {
    let (mut d, _a, mut b, w, l) = stranger();
    // a surface destroyed before the answer is harmless.
    let gone = b.raw(&mut d, BAR);
    b.c.send(gone.id, 7, &[]);
    settle(&mut d.s);
    answer(&mut d.s, Answer::Deny);
    d.step();
    let m = b.c.recv();
    assert_eq!(error_of(&m), None);
    let of = |id: u32| {
        m.iter()
            .filter(|m| m.id == id)
            .map(|m| m.op)
            .collect::<Vec<_>>()
    };
    assert_eq!(of(l.id), [1], "closed");
    assert_eq!(of(gone.id), [0u32; 0]);
    assert_eq!(d.rect(w.ptr).unwrap()[1], 0.0);
}

#[test]
fn trusted_bar_opens_at_once() {
    let mut d = desk(1.0);
    d.s.permits = asking();
    let mut b = d.app();
    let ours = zeppelin::identity::Identity {
        trusted: true,
        ..program("bar/bar")
    };
    d.s.identify(d.s.core.clients, ours);
    b.layer(&mut d, BAR, 90);
    assert!(!d.s.prompt.is_open());
}

/// a transparent terminal is not visible behind the bar and wallpaper when fullscreen.
#[test]
fn translucent_fullscreen_window_has_black_behind() {
    let mut d = desk(1.0);
    let mut a = d.app();
    a.layer(&mut d, WALLPAPER, 200);
    a.layer(&mut d, BAR, 150);
    let w = a.window(&mut d, 50);
    let (n, half) = ((640 * 360) as usize, [50u8, 50, 50, 128]);
    a.shm.write(a.offset as u64, &half.repeat(n));
    let b = a.c.buffer(a.pool, a.offset, 640, 360, ARGB);
    a.offset += 640 * 360 * 4;
    a.c.attach(w.surface, b);
    a.c.damage_buffer(w.surface, 0, 0, 640, 360);
    a.c.commit(w.surface);
    settle(&mut d.s);
    d.step();
    assert!(gray(&d.step(), 320, 200) > 100, "translucent when not fullscreen");
    d.s.act(&Action::FullscreenWindow);
    d.step();
    let out = d.step();
    assert_eq!((gray(&out, 5, 5), gray(&out, 320, 200)), (50, 50));
}
