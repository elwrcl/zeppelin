//! popup places, drawing, input and lifetime.

mod common;

use common::*;
use std::sync::Arc;
use zeppelin::compose::{self, BACKGROUND};
use zeppelin::config::{Action, Config, Width};
use zeppelin::seat::Seat;
use zeppelin::server::Server;
use zeppelin::shell::Shell;
use zeppelin::vk::offscreen::Offscreen;
use zeppelin::vk::{Gpu, GpuKind};

const SIZE: (u32, u32) = (640, 360);
const LONG: u64 = 3_000_000_000;

const TOP_LEFT: u32 = 5;
const TOP_RIGHT: u32 = 7;
const BOTTOM_LEFT: u32 = 6;
const BOTTOM_RIGHT: u32 = 8;
const SLIDE: u32 = 3;
const FLIP: u32 = 12;

struct App {
    c: RawClient,
    ids: Ids,
    shm: Shm,
    pool: u32,
    offset: i32,
    pointer: u32,
    keyboard: u32,
    seat: u32,
    window: u32,
    xdg: u32,
}

#[derive(Clone, Copy, Debug)]
struct Pop {
    surface: u32,
    xdg: u32,
    id: u32,
}

/// the popup's rules: size, anchor rectangle and directions.
#[derive(Clone, Copy)]
struct Rules {
    size: (i32, i32),
    rect: [i32; 4],
    anchor: u32,
    gravity: u32,
    adjust: u32,
}

const MENU: Rules = Rules {
    size: (100, 80),
    rect: [10, 10, 1, 1],
    anchor: BOTTOM_LEFT,
    gravity: BOTTOM_RIGHT,
    adjust: SLIDE | FLIP,
};

struct Desk {
    s: Box<Server>,
    now: u64,
    gpu: Arc<Gpu>,
    target: Offscreen,
}

fn desk(width: f64) -> Desk {
    let gpu = Gpu::new(GpuKind::Llvmpipe, &[], true).unwrap();
    let target = Offscreen::new(&gpu, SIZE.0, SIZE.1).unwrap();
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
        gpu,
        target,
    };
    d.step();
    d
}

impl Desk {
    fn step(&mut self) -> Vec<u8> {
        self.now += LONG;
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

    fn app(&mut self, gray: u8) -> App {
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
        let seat = c.bind(ids.registry, 5, "wl_seat", 7);
        let (pointer, keyboard) = (c.id(), c.id());
        c.send(seat, 0, &[pointer]);
        c.send(seat, 1, &[keyboard]);
        let shm = Shm::new(1 << 23);
        let pool = c.pool(&ids, &shm);
        let window = c.window(&mut self.s, &ids);
        let mut a = App {
            c,
            ids,
            shm,
            pool,
            offset: 0,
            pointer,
            keyboard,
            seat,
            window,
            xdg: window + 1,
        };
        a.show(&mut self.s, window, SIZE.0 as i32, SIZE.1 as i32, gray);
        self.step();
        self.step();
        a.c.recv();
        a
    }

    fn motion(&mut self, x: f64, y: f64) {
        self.s.with_seat(|seat, s| seat.motion(s, x, y, 1));
        settle(&mut self.s);
    }
}

impl App {
    fn show(&mut self, s: &mut Server, surface: u32, w: i32, h: i32, gray: u8) {
        let px = [gray, gray, gray, 255].repeat((w * h) as usize);
        self.shm.write(self.offset as u64, &px);
        let b = self.c.buffer(self.pool, self.offset, w, h, ARGB);
        self.offset += w * h * 4;
        self.c.attach(surface, b);
        self.c.damage_buffer(surface, 0, 0, w, h);
        self.c.commit(surface);
        settle(s);
    }

    fn positioner(&mut self, r: Rules) -> u32 {
        let id = self.c.id();
        self.c.send(self.ids.wm_base, 1, &[id]);
        self.c.send(id, 1, &[r.size.0 as u32, r.size.1 as u32]);
        self.c.send(id, 2, &r.rect.map(|v| v as u32));
        self.c.send(id, 3, &[r.anchor]);
        self.c.send(id, 4, &[r.gravity]);
        self.c.send(id, 5, &[r.adjust]);
        id
    }

    /// popup with a role given but not yet committed.
    fn raw_popup(&mut self, parent_xdg: u32, r: Rules) -> Pop {
        let positioner = self.positioner(r);
        let surface = self.c.surface(&self.ids);
        let (xdg, id) = (self.c.id(), self.c.id());
        self.c.send(self.ids.wm_base, 2, &[xdg, surface]);
        self.c.send(xdg, 2, &[id, parent_xdg, positioner]);
        self.c.send(positioner, 0, &[]);
        Pop { surface, xdg, id }
    }

    /// first commit; the given place and configure serial.
    fn configure(&mut self, s: &mut Server, p: Pop) -> ([i32; 4], u32) {
        self.c.commit(p.surface);
        settle(s);
        let m = self.c.recv();
        assert_eq!(error_of(&m), None);
        place(&m, p).unwrap_or_else(|| panic!("configure yok: {m:?}"))
    }

    /// acknowledged and painted popup; its place.
    fn popup(&mut self, s: &mut Server, parent_xdg: u32, r: Rules, gray: u8) -> (Pop, [i32; 4]) {
        let p = self.raw_popup(parent_xdg, r);
        let (at, serial) = self.configure(s, p);
        self.c.send(p.xdg, 4, &[serial]);
        self.show(s, p.surface, at[2], at[3], gray);
        (p, at)
    }

    fn mouse(&mut self) -> Vec<(u32, Vec<u32>)> {
        let m = self.c.recv();
        assert_eq!(error_of(&m), None);
        let mine = m.into_iter().filter(|m| m.id == self.pointer);
        mine.map(|m| (m.op, m.body)).collect()
    }
}

/// the last `xdg_popup.configure` and the serial that follows it.
fn place(m: &[Msg], p: Pop) -> Option<([i32; 4], u32)> {
    let at = m.iter().rposition(|m| (m.id, m.op) == (p.id, 0))?;
    let v: Vec<i32> = m[at].body.iter().map(|&v| v as i32).collect();
    let serial = m[at..].iter().find(|m| (m.id, m.op) == (p.xdg, 0))?.body[0];
    Some((v.try_into().unwrap(), serial))
}

fn done(m: &[Msg], p: Pop) -> bool {
    m.iter().any(|m| (m.id, m.op) == (p.id, 1))
}

fn gray(out: &[u8], x: i32, y: i32) -> u8 {
    out[((y as u32 * SIZE.0 + x as u32) * 4 + 1) as usize]
}

#[test]
fn menu_flips_up_at_the_bottom_edge() {
    let mut d = desk(1.0);
    let mut a = d.app(10);
    let window = a.xdg;
    let (_, at) = a.popup(&mut d.s, window, MENU, 90);
    assert_eq!(at, [10, 11, 100, 80]);
    let low = Rules {
        rect: [10, 340, 1, 1],
        ..MENU
    };
    let (_, at) = a.popup(&mut d.s, window, low, 90);
    assert_eq!(at, [10, 260, 100, 80]);
    // it slides only if the scroll permission is there (X11 menus).
    let slide = Rules {
        adjust: SLIDE,
        rect: [600, 340, 1, 1],
        ..low
    };
    let (_, at) = a.popup(&mut d.s, window, slide, 90);
    assert_eq!(at, [540, 280, 100, 80]);
}

#[test]
fn submenu_flips_left_at_the_right_edge() {
    let mut d = desk(1.0);
    let mut a = d.app(10);
    let menu = Rules {
        rect: [500, 50, 1, 1],
        ..MENU
    };
    let window = a.xdg;
    let (menu, at) = a.popup(&mut d.s, window, menu, 90);
    assert_eq!(at[..2], [500, 51]);
    let sub = Rules {
        rect: [0, 20, 100, 20],
        anchor: TOP_RIGHT,
        ..MENU
    };
    let (_, at) = a.popup(&mut d.s, menu.xdg, sub, 120);
    assert_eq!(at, [-100, 20, 100, 80]);
    let out = d.step();
    assert_eq!((gray(&out, 410, 80), gray(&out, 510, 60)), (120, 90));
}

#[test]
fn oversized_popup_keeps_its_top_left() {
    let mut d = desk(1.0);
    let mut a = d.app(10);
    let big = Rules {
        size: (700, 500),
        rect: [50, 50, 1, 1],
        ..MENU
    };
    let window = a.xdg;
    let p = a.raw_popup(window, big);
    assert_eq!(a.configure(&mut d.s, p).0, [0, 0, 700, 500]);
    let resize = Rules {
        adjust: SLIDE | 32,
        ..big
    };
    let p = a.raw_popup(window, resize);
    assert_eq!(a.configure(&mut d.s, p).0, [0, 0, 700, 360]);
}

#[test]
fn popup_errors() {
    let fails = |f: &dyn Fn(&mut App) -> u32| {
        let mut d = desk(1.0);
        let mut a = d.app(10);
        let id = f(&mut a);
        settle(&mut d.s);
        let e = error_of(&a.c.recv()).expect("hata bekleniyordu");
        assert_eq!(e.0, id);
        e.1
    };
    let positioner = |a: &mut App| {
        let id = a.c.id();
        a.c.send(a.ids.wm_base, 1, &[id]);
        id
    };
    let role = |a: &mut App, parent: u32, positioner: u32| {
        let surface = a.c.surface(&a.ids);
        let (xdg, id) = (a.c.id(), a.c.id());
        a.c.send(a.ids.wm_base, 2, &[xdg, surface]);
        a.c.send(xdg, 2, &[id, parent, positioner]);
        a.c.commit(surface);
        a.ids.wm_base
    };
    for (op, body) in [
        (1, &[0, 5][..]),
        (2, &[0, 0, u32::MAX, 1]),
        (3, &[9]),
        (4, &[9]),
    ] {
        let code = fails(&|a| {
            let p = positioner(a);
            a.c.send(p, op, body);
            p
        });
        assert_eq!(code, 0, "istek {op}");
    }
    let incomplete = fails(&|a| {
        let p = positioner(a);
        a.c.send(p, 1, &[5, 5]);
        role(a, a.xdg, p)
    });
    assert_eq!(incomplete, 5);
    let orphan = fails(&|a| {
        let p = a.positioner(MENU);
        role(a, 0, p)
    });
    assert_eq!(orphan, 3);
}

#[test]
fn popup_configure_order() {
    let mut d = desk(1.0);
    let mut a = d.app(10);
    let window = a.xdg;
    let p = a.raw_popup(window, MENU);
    a.c.commit(p.surface);
    settle(&mut d.s);
    let m: Vec<_> = a.c.recv().into_iter().filter(|m| m.id != 1).collect();
    let ops: Vec<_> = m.iter().map(|m| (m.id, m.op)).collect();
    assert_eq!(ops, [(p.id, 0), (p.xdg, 0)]);
    // content without an acknowledgement is an error.
    a.show(&mut d.s, p.surface, 100, 80, 90);
    assert_eq!(error_of(&a.c.recv()), Some((p.xdg, 3)));
}

#[test]
fn reposition_answers_with_the_token() {
    let mut d = desk(1.0);
    let mut a = d.app(10);
    let window = a.xdg;
    let (p, _) = a.popup(&mut d.s, window, MENU, 90);
    let moved = a.positioner(Rules {
        rect: [200, 100, 1, 1],
        ..MENU
    });
    a.c.send(p.id, 2, &[moved, 77]);
    settle(&mut d.s);
    let m = a.c.recv();
    let ops: Vec<_> = m.iter().map(|m| (m.id, m.op)).collect();
    assert_eq!(ops, [(p.id, 2), (p.id, 0), (p.xdg, 0)]);
    assert_eq!(m[0].body, [77]);
    let (at, serial) = place(&m, p).unwrap();
    assert_eq!(at, [200, 101, 100, 80]);
    // a new place takes effect with the commit after the acknowledgement.
    a.c.commit(p.surface);
    settle(&mut d.s);
    assert_eq!(gray(&d.step(), 15, 15), 90);
    a.c.send(p.xdg, 4, &[serial]);
    a.c.commit(p.surface);
    settle(&mut d.s);
    let out = d.step();
    assert_eq!((gray(&out, 15, 15), gray(&out, 205, 105)), (10, 90));
}

#[test]
fn popup_overlaps_the_neighbour_column() {
    let mut d = desk(0.5);
    let (mut a, _b) = (d.app(10), d.app(50));
    let wide = Rules {
        size: (200, 60),
        rect: [250, 100, 1, 1],
        ..MENU
    };
    let window = a.xdg;
    let (_, at) = a.popup(&mut d.s, window, wide, 90);
    assert_eq!(at[..2], [250, 101]);
    let out = d.step();
    assert_eq!((gray(&out, 300, 120), gray(&out, 440, 120)), (90, 90));
    assert_eq!((gray(&out, 300, 200), gray(&out, 440, 200)), (10, 50));
    d.motion(440.0, 120.0);
    let e = a.mouse();
    assert_eq!(e[0].1[2..], [190 * 256, 19 * 256]);
}

#[test]
fn popup_of_a_popup_is_positioned_and_clicked() {
    let mut d = desk(1.0);
    let mut a = d.app(10);
    let window = a.xdg;
    let (menu, _) = a.popup(&mut d.s, window, MENU, 90);
    // the menu has a 5-pixel shadow: its geometry starts inside.
    a.c.send(menu.xdg, 3, &[5, 5, 90, 70]);
    a.c.commit(menu.surface);
    let sub = Rules {
        rect: [0, 30, 90, 10],
        anchor: TOP_RIGHT,
        ..MENU
    };
    let (sub, at) = a.popup(&mut d.s, menu.xdg, sub, 120);
    assert_eq!(at[..2], [90, 30]);
    let out = d.step();
    // the menu geometry is at (10, 11), the submenu relative to it.
    assert_eq!((gray(&out, 5, 6), gray(&out, 4, 6)), (90, 10));
    assert_eq!((gray(&out, 100, 41), gray(&out, 99, 41)), (120, 90));
    a.c.recv();
    d.motion(103.0, 45.0);
    let e = a.mouse();
    assert_eq!(e[0].1[1..], [sub.surface, 3 * 256, 4 * 256]);
    d.motion(50.0, 45.0);
    let e = a.mouse();
    assert_eq!(e[2].1[1..], [menu.surface, 45 * 256, 39 * 256]);
}

#[test]
fn closing_the_window_dismisses_its_popups() {
    let mut d = desk(1.0);
    let mut a = d.app(10);
    let window = a.xdg;
    let (menu, _) = a.popup(&mut d.s, window, MENU, 90);
    let (sub, _) = a.popup(&mut d.s, menu.xdg, MENU, 120);
    d.step();
    a.c.recv();
    a.c.attach(a.window, 0);
    a.c.commit(a.window);
    settle(&mut d.s);
    d.step();
    let m = a.c.recv();
    assert!(done(&m, menu) && done(&m, sub));
    let order: Vec<_> = m.iter().filter(|m| m.op == 1 && m.id != 1).collect();
    assert_eq!(order[0].id, sub.id, "the topmost first");
    assert_eq!(gray(&d.step(), 15, 15), 0x1e);
    // a closed popup never shows again; its objects are destroyed properly.
    for id in [
        sub.id,
        sub.xdg,
        sub.surface,
        menu.id,
        menu.xdg,
        menu.surface,
    ] {
        a.c.send(id, 0, &[]);
    }
    settle(&mut d.s);
    assert_eq!(error_of(&a.c.recv()), None);
}

#[test]
fn leaving_the_workspace_dismisses_popups() {
    let mut d = desk(1.0);
    let mut a = d.app(10);
    let window = a.xdg;
    let (menu, _) = a.popup(&mut d.s, window, MENU, 90);
    d.step();
    d.s.act(&Action::FocusWorkspaceDown);
    d.step();
    assert!(done(&a.c.recv(), menu));
}

#[test]
fn reactive_popup_follows_its_window() {
    let mut d = desk(0.5);
    let (mut a, mut b) = (d.app(10), d.app(50));
    let (xa, xb) = (a.xdg, b.xdg);
    let edge = Rules {
        rect: [300, 50, 1, 1],
        gravity: BOTTOM_RIGHT,
        anchor: TOP_LEFT,
        ..MENU
    };
    // in the right column it overflows the screen and is flipped; once moved left it fits.
    let positioner = b.positioner(edge);
    b.c.send(positioner, 7, &[]);
    let surface = b.c.surface(&b.ids);
    let (xdg, id) = (b.c.id(), b.c.id());
    b.c.send(b.ids.wm_base, 2, &[xdg, surface]);
    b.c.send(xdg, 2, &[id, xb, positioner]);
    let p = Pop { surface, xdg, id };
    let (at, serial) = b.configure(&mut d.s, p);
    assert_eq!(at[..2], [201, 50]);
    b.c.send(xdg, 4, &[serial]);
    b.show(&mut d.s, surface, 100, 80, 90);
    // a popup that doesn't react stays in place.
    let (still, _) = a.popup(&mut d.s, xa, edge, 91);
    d.step();
    a.c.recv();
    b.c.recv();
    d.s.act(&Action::MoveColumnLeft);
    d.step();
    let (at, _) = place(&b.c.recv(), p).unwrap();
    assert_eq!(at[..2], [300, 50]);
    assert_eq!(place(&a.c.recv(), still), None);
}

#[test]
fn popup_of_a_window_mapped_in_the_same_turn() {
    let mut d = desk(1.0);
    let mut a = d.app(10);
    let window = a.c.window(&mut d.s, &a.ids);
    a.c.recv();
    a.show(&mut d.s, window, 640, 360, 60);
    let p = a.raw_popup(window + 1, MENU);
    let (at, _) = a.configure(&mut d.s, p);
    assert_eq!(at, [10, 11, 100, 80]);
}

#[test]
fn parent_object_dies_before_the_popup() {
    let mut d = desk(1.0);
    let mut a = d.app(10);
    let window = a.xdg;
    let (menu, _) = a.popup(&mut d.s, window, MENU, 90);
    let (sub, _) = a.popup(&mut d.s, menu.xdg, MENU, 120);
    d.step();
    d.motion(20.0, 20.0);
    a.c.recv();
    for id in [menu.id, menu.xdg, menu.surface] {
        a.c.send(id, 0, &[]);
    }
    settle(&mut d.s);
    d.step();
    let m = a.c.recv();
    assert_eq!(
        error_of(&m),
        None,
        "X11 apps may close in this order"
    );
    assert!(done(&m, sub));
    a.c.commit(sub.surface);
    let again = a.positioner(MENU);
    a.c.send(sub.id, 2, &[again, 1]);
    settle(&mut d.s);
    d.step();
    assert_eq!(error_of(&a.c.recv()), None);
}

#[test]
fn client_death_with_open_popups() {
    let mut d = desk(1.0);
    let mut a = d.app(10);
    let window = a.xdg;
    let (menu, _) = a.popup(&mut d.s, window, MENU, 90);
    a.popup(&mut d.s, menu.xdg, MENU, 120);
    d.step();
    d.motion(20.0, 20.0);
    drop(a);
    settle(&mut d.s);
    d.step();
    d.step();
    assert_eq!((d.s.client_count(), d.s.surfaces().len()), (0, 0));
    assert!(d.s.shell.as_ref().unwrap().popups.is_empty());
}

// ---- grab ----

const BTN_LEFT: u32 = 0x110;
const KEY_A: u32 = 30;

impl Desk {
    fn button(&mut self, down: bool) {
        self.s
            .with_seat(|seat, s| seat.button(s, BTN_LEFT, down, 1));
        settle(&mut self.s);
    }

    fn key(&mut self, down: bool) {
        self.s.with_seat(|seat, s| seat.key(s, KEY_A, down, 1));
        settle(&mut self.s);
    }

    /// clicks at (x, y) and returns the press's serial.
    fn click(&mut self, a: &mut App, x: f64, y: f64) -> u32 {
        self.motion(x, y);
        a.c.recv();
        self.button(true);
        let serial = a.mouse().iter().find(|e| e.0 == 3).unwrap().1[0];
        self.button(false);
        a.c.recv();
        serial
    }
}

impl App {
    /// keyboard events: (event, body).
    fn keys(&mut self) -> Vec<(u32, Vec<u32>)> {
        let m = self.c.recv();
        assert_eq!(error_of(&m), None);
        let mine = m.into_iter().filter(|m| m.id == self.keyboard && m.op != 4);
        mine.map(|m| (m.op, m.body)).collect()
    }

    fn grabbed(&mut self, d: &mut Desk, parent: u32, r: Rules, serial: u32) -> Pop {
        let p = self.raw_popup(parent, r);
        self.c.send(p.id, 1, &[self.seat, serial]);
        let (at, serial) = self.configure(&mut d.s, p);
        self.c.send(p.xdg, 4, &[serial]);
        self.show(&mut d.s, p.surface, at[2], at[3], 90);
        d.step();
        p
    }
}

const SUB: Rules = Rules {
    rect: [0, 20, 100, 20],
    anchor: TOP_RIGHT,
    ..MENU
};

#[test]
fn grab_moves_the_keyboard_to_the_menu() {
    let mut d = desk(1.0);
    let mut a = d.app(10);
    let serial = d.click(&mut a, 20.0, 5.0);
    let window = a.xdg;
    let menu = a.grabbed(&mut d, window, MENU, serial);
    let e = a.keys();
    assert_eq!((e[0].0, e[0].1[1]), (2, a.window));
    assert_eq!((e[1].0, e[1].1[1]), (1, menu.surface));
    // moving the mouse elsewhere doesn't take the keyboard back.
    d.motion(500.0, 300.0);
    d.step();
    assert_eq!(a.keys(), []);
    // when the client closes the menu, the keyboard returns to the window.
    for id in [menu.id, menu.xdg, menu.surface] {
        a.c.send(id, 0, &[]);
    }
    settle(&mut d.s);
    let e = a.keys();
    let enter = e.iter().find(|e| e.0 == 1).unwrap();
    assert_eq!(enter.1[1], a.window);
}

#[test]
fn closing_a_submenu_returns_to_its_parent() {
    let mut d = desk(1.0);
    let mut a = d.app(10);
    let serial = d.click(&mut a, 20.0, 5.0);
    let window = a.xdg;
    let menu = a.grabbed(&mut d, window, MENU, serial);
    // the submenu opens when the mouse hovers over it: the serial is old, the chain is enough.
    let sub = a.grabbed(&mut d, menu.xdg, SUB, 0);
    assert_eq!(a.keys().last().unwrap().1[1], sub.surface);
    a.c.send(sub.id, 0, &[]);
    settle(&mut d.s);
    assert_eq!(a.keys().last().unwrap().1[1], menu.surface);
}

#[test]
fn click_outside_dismisses_top_down_and_passes_through() {
    let mut d = desk(0.5);
    let (mut a, mut b) = (d.app(10), d.app(50));
    let serial = d.click(&mut a, 20.0, 5.0);
    let window = a.xdg;
    let menu = a.grabbed(&mut d, window, MENU, serial);
    let sub = a.grabbed(&mut d, menu.xdg, SUB, 0);
    // passing over the right window doesn't change focus.
    d.motion(500.0, 200.0);
    d.step();
    let m = a.c.recv();
    assert!(!done(&m, menu) && !done(&m, sub));
    b.mouse();
    d.button(true);
    let m = a.c.recv();
    let ours = |m: &&Msg| m.op == 1 && [menu.id, sub.id].contains(&m.id);
    let order: Vec<_> = m.iter().filter(ours).map(|m| m.id).collect();
    assert_eq!(order, [sub.id, menu.id]);
    assert_eq!(b.mouse().iter().filter(|e| e.0 == 3).count(), 1);
    let focus = d.s.seat.as_ref().unwrap().focus().unwrap();
    assert_eq!(unsafe { (*focus).client }, unsafe {
        (*d.s.surfaces()[1]).client
    });
}

#[test]
fn click_inside_the_same_client_keeps_the_menu() {
    let mut d = desk(1.0);
    let mut a = d.app(10);
    let serial = d.click(&mut a, 20.0, 5.0);
    let window = a.xdg;
    let menu = a.grabbed(&mut d, window, MENU, serial);
    d.motion(50.0, 50.0);
    d.button(true);
    d.button(false);
    d.motion(400.0, 300.0);
    d.button(true);
    d.button(false);
    d.step();
    let m = a.c.recv();
    assert!(!done(&m, menu));
    let clicks = m.iter().filter(|m| (m.id, m.op) == (a.pointer, 3));
    assert_eq!(clicks.count(), 4);
}

#[test]
fn stale_serial_is_dismissed() {
    let mut d = desk(1.0);
    let mut a = d.app(10);
    let window = a.xdg;
    let p = a.raw_popup(window, MENU);
    a.c.send(p.id, 1, &[a.seat, 12345]);
    settle(&mut d.s);
    assert!(done(&a.c.recv(), p));
    d.step();
    assert_eq!(a.keys(), []);
}

#[test]
fn key_press_can_open_a_menu() {
    let mut d = desk(1.0);
    let mut a = d.app(10);
    d.key(true);
    let serial = a.keys().iter().find(|e| e.0 == 3).unwrap().1[0];
    let window = a.xdg;
    let menu = a.grabbed(&mut d, window, MENU, serial);
    // the pressed key is also reported to the menu; its release isn't lost.
    let e = a.keys();
    let enter = e.iter().find(|e| e.0 == 1).unwrap();
    assert_eq!(enter.1[1..], [menu.surface, 4, KEY_A]);
    d.key(false);
    assert_eq!(a.keys()[0].1[2..], [KEY_A, 0]);
}

#[test]
fn late_grab_is_an_error() {
    let mut d = desk(1.0);
    let mut a = d.app(10);
    let serial = d.click(&mut a, 20.0, 5.0);
    let window = a.xdg;
    let (p, _) = a.popup(&mut d.s, window, MENU, 90);
    a.c.send(p.id, 1, &[a.seat, serial]);
    settle(&mut d.s);
    assert_eq!(error_of(&a.c.recv()), Some((p.id, 0)));

    let mut d = desk(1.0);
    let mut a = d.app(10);
    let serial = d.click(&mut a, 20.0, 5.0);
    let window = a.xdg;
    let (plain, _) = a.popup(&mut d.s, window, MENU, 90);
    let p = a.raw_popup(plain.xdg, SUB);
    a.c.send(p.id, 1, &[a.seat, serial]);
    settle(&mut d.s);
    assert_eq!(error_of(&a.c.recv()), Some((p.id, 0)), "ebeveyni grab'siz");
}

#[test]
fn workspace_switch_dismisses_the_menu() {
    for action in [Action::FocusWorkspaceDown, Action::MaximizeColumn] {
        let mut d = desk(1.0);
        let mut a = d.app(10);
        let serial = d.click(&mut a, 20.0, 5.0);
        let window = a.xdg;
        let menu = a.grabbed(&mut d, window, MENU, serial);
        a.c.recv();
        d.s.act(&action);
        settle(&mut d.s);
        assert!(done(&a.c.recv(), menu), "{action:?}");
    }
}

#[test]
fn losing_host_focus_dismisses_the_menu() {
    let mut d = desk(1.0);
    let mut a = d.app(10);
    let serial = d.click(&mut a, 20.0, 5.0);
    let window = a.xdg;
    let menu = a.grabbed(&mut d, window, MENU, serial);
    a.c.recv();
    d.s.with_seat(|seat, s| seat.focus_lost(s));
    settle(&mut d.s);
    let m = a.c.recv();
    assert!(done(&m, menu));
    assert!(m.iter().any(|m| (m.id, m.op) == (a.keyboard, 2)));
    assert!(!m.iter().any(|m| (m.id, m.op) == (a.keyboard, 1)));
}

#[test]
fn no_key_stays_stuck_after_a_menu() {
    let mut d = desk(1.0);
    let mut a = d.app(10);
    let serial = d.click(&mut a, 20.0, 5.0);
    let window = a.xdg;
    let menu = a.grabbed(&mut d, window, MENU, serial);
    a.keys();
    d.key(true);
    a.c.send(menu.id, 0, &[]);
    settle(&mut d.s);
    d.key(false);
    let e = a.keys();
    // press on the menu, leave; key and release into the window from a pressed key.
    let ops: Vec<_> = e.iter().map(|e| e.0).collect();
    assert_eq!(ops, [3, 2, 1, 3]);
    assert_eq!(e[2].1[1..], [a.window, 4, KEY_A]);
    assert_eq!(e[3].1[2..], [KEY_A, 0]);
}

#[test]
fn ungrabbed_popup_leaves_the_keyboard_alone() {
    let mut d = desk(0.5);
    let (mut a, _b) = (d.app(10), d.app(50));
    d.motion(20.0, 5.0);
    d.step();
    a.keys();
    let window = a.xdg;
    let (menu, _) = a.popup(&mut d.s, window, MENU, 90);
    d.step();
    assert_eq!(a.keys(), []);
    d.motion(500.0, 200.0);
    d.button(true);
    d.step();
    assert!(!done(&a.c.recv(), menu));
}

#[test]
fn grabbing_client_dies() {
    let mut d = desk(0.5);
    let (mut a, mut b) = (d.app(10), d.app(50));
    let serial = d.click(&mut a, 20.0, 5.0);
    let window = a.xdg;
    a.grabbed(&mut d, window, MENU, serial);
    b.keys();
    drop(a);
    settle(&mut d.s);
    d.step();
    d.key(true);
    d.key(false);
    let e = b.keys();
    assert_eq!(e.iter().map(|e| e.0).collect::<Vec<_>>(), [1, 3, 3]);
}
