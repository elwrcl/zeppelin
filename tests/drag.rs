//! middle-button clipboard, drag and drop, and the focus token.

mod common;

use common::*;
use std::io::{Read, Write};
use std::os::fd::AsRawFd;
use std::time::{Duration, Instant};
use zeppelin::config::{Action, Config, Width};
use zeppelin::seat::Seat;
use zeppelin::server::Server;
use zeppelin::shell::Shell;
use zeppelin::vk::{Gpu, GpuKind};
use zeppelin::{compose, vk};

const SIZE: (u32, u32) = (640, 360);
const BTN_LEFT: u32 = 0x110;
const COPY: u32 = 1;
const MOVE: u32 = 2;
const ASK: u32 = 4;

// wl_data_device events
const DATA_OFFER: u32 = 0;
const ENTER: u32 = 1;
const LEAVE: u32 = 2;
const MOTION: u32 = 3;
const DROP: u32 = 4;
// wl_data_source events
const TARGET: u32 = 0;
const SEND: u32 = 1;
const CANCELLED: u32 = 2;
const DROP_PERFORMED: u32 = 3;
const FINISHED: u32 = 4;
const ACTION: u32 = 5;

struct App {
    c: RawClient,
    ids: Ids,
    pointer: u32,
    keyboard: u32,
    data: u32,
    device: u32,
    primaries: u32,
    primary: u32,
    activation: u32,
    seat: u32,
    surface: u32,
    ptr: *mut zeppelin::abi::Surface,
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
    fn step(&mut self) -> compose::Frame {
        self.now += 3_000_000_000;
        self.s.step(self.now, SIZE);
        let f = compose::frame(&mut self.s, &self.gpu, SIZE);
        settle(&mut self.s);
        f
    }

    fn app(&mut self) -> App {
        let mut c = connect(&mut self.s);
        let ids = c.bind_all();
        settle(&mut self.s);
        let seat = c.bind(ids.registry, 5, "wl_seat", 7);
        let (pointer, keyboard) = (c.id(), c.id());
        c.send(seat, 0, &[pointer]);
        c.send(seat, 1, &[keyboard]);
        let data = c.bind(ids.registry, 7, "wl_data_device_manager", 3);
        let device = c.id();
        c.send(data, 1, &[device, seat]);
        let primaries = c.bind(
            ids.registry,
            16,
            "zwp_primary_selection_device_manager_v1",
            1,
        );
        let primary = c.id();
        c.send(primaries, 1, &[primary, seat]);
        let activation = c.bind(ids.registry, 17, "xdg_activation_v1", 1);
        let surface = c.window(&mut self.s, &ids);
        let ptr = *self.s.surfaces().last().unwrap();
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
            keyboard,
            data,
            device,
            primaries,
            primary,
            activation,
            seat,
            surface,
            ptr,
        }
    }

    fn motion(&mut self, x: f64, y: f64) {
        self.s.with_seat(|seat, s| seat.motion(s, x, y, 5));
        settle(&mut self.s);
    }

    fn button(&mut self, down: bool) {
        self.s
            .with_seat(|seat, s| seat.button(s, BTN_LEFT, down, 5));
        settle(&mut self.s);
    }

    fn key(&mut self, code: u32, down: bool) {
        self.s.with_seat(|seat, s| seat.key(s, code, down, 5));
        settle(&mut self.s);
    }

    /// presses at (x, y); the press's serial.
    fn press(&mut self, a: &mut App, x: f64, y: f64) -> u32 {
        self.motion(x, y);
        a.c.recv();
        self.button(true);
        let m = a.c.recv();
        let press = m.iter().find(|m| (m.id, m.op) == (a.pointer, 3));
        press.unwrap().body[0]
    }
}

impl App {
    /// the source with types and actions.
    fn source(&mut self, types: &[&str], actions: u32) -> u32 {
        let id = self.c.id();
        self.c.send(self.data, 0, &[id]);
        for t in types {
            self.c.send(id, 0, &string(t));
        }
        self.c.send(id, 2, &[actions]);
        id
    }

    fn start(&mut self, d: &mut Desk, source: u32, icon: u32, serial: u32) {
        let body = [source, self.surface, icon, serial];
        self.c.send(self.device, 0, &body);
        settle(&mut d.s);
    }

    fn recv(&mut self) -> Vec<Msg> {
        let m = self.c.recv();
        assert_eq!(error_of(&m), None);
        m
    }
}

fn ops(m: &[Msg], id: u32) -> Vec<u32> {
    m.iter().filter(|m| m.id == id).map(|m| m.op).collect()
}

/// the offer of the last `enter`.
fn offer(m: &[Msg], device: u32) -> u32 {
    let enter = m.iter().rfind(|m| (m.id, m.op) == (device, ENTER));
    enter.unwrap().body[4]
}

fn read_end(mut r: std::io::PipeReader) -> Vec<u8> {
    let mut out = Vec::new();
    r.read_to_end(&mut out).unwrap();
    out
}

#[test]
fn primary_and_clipboard_are_separate() {
    let mut d = desk();
    let (mut a, mut b) = (d.app(), d.app());
    let (clip, prim) = (b.c.id(), b.c.id());
    b.c.send(b.data, 0, &[clip]);
    b.c.send(clip, 0, &string("text/plain"));
    b.c.send(b.primaries, 0, &[prim]);
    b.c.send(prim, 0, &string("text/html"));
    b.c.send(b.device, 1, &[clip, 0]);
    b.c.send(b.primary, 0, &[prim, 0]);
    settle(&mut d.s);
    b.recv();
    d.s.act(&Action::FocusColumnLeft);
    settle(&mut d.s);
    let m = a.recv();
    let clip_offer = m.iter().rfind(|m| (m.id, m.op) == (a.device, 5)).unwrap();
    let prim_offer = m.iter().rfind(|m| (m.id, m.op) == (a.primary, 1)).unwrap();
    let types = |id: u32| {
        let mine = m.iter().filter(move |m| m.id == id && m.op == 0);
        mine.map(|m| read_string(&m.body)).collect::<Vec<_>>()
    };
    assert_eq!(types(clip_offer.body[0]), ["text/plain"]);
    assert_eq!(types(prim_offer.body[0]), ["text/html"]);
    let (r, w) = std::io::pipe().unwrap();
    a.c.send_fd(prim_offer.body[0], 0, &string("text/html"), w.as_raw_fd());
    drop(w);
    settle(&mut d.s);
    let (m, fds) = b.c.recv_with_fds();
    assert!(m.iter().any(|m| (m.id, m.op) == (prim, 0)));
    std::fs::File::from(fds.into_iter().next().unwrap())
        .write_all(b"orta")
        .unwrap();
    assert_eq!(read_end(r), b"orta");
    // changing one doesn't cancel the other.
    let new = a.c.id();
    a.c.send(a.primaries, 0, &[new]);
    a.c.send(a.primary, 0, &[new, 0]);
    settle(&mut d.s);
    let m = b.recv();
    assert_eq!((ops(&m, prim), ops(&m, clip)), (vec![1], vec![]));
}

#[test]
fn drag_between_two_clients_delivers_the_data() {
    let mut d = desk();
    let (mut a, mut b) = (d.app(), d.app());
    let serial = d.press(&mut a, 100.0, 100.0);
    let source = a.source(&["text/uri-list"], COPY | MOVE);
    a.start(&mut d, source, 0, serial);
    // leaves the mouse, and starts a drag over its own top.
    let m = a.recv();
    assert_eq!(ops(&m, a.pointer), [1, 5]);
    assert_eq!(ops(&m, a.device), [DATA_OFFER, ENTER]);
    d.motion(420.0, 50.0);
    assert_eq!(ops(&a.recv(), a.device), [LEAVE]);
    let m = b.recv();
    assert_eq!(ops(&m, b.device), [DATA_OFFER, ENTER]);
    assert_eq!(ops(&m, b.pointer), [0; 0], "the mouse event does not go");
    let enter = m
        .iter()
        .find(|m| (m.id, m.op) == (b.device, ENTER))
        .unwrap();
    assert_eq!(enter.body[1..4], [b.surface, 100 * 256, 50 * 256]);
    let o = offer(&m, b.device);
    let own: Vec<_> = m.iter().filter(|m| m.id == o).collect();
    assert_eq!(read_string(&own[0].body), "text/uri-list");
    assert_eq!((own[1].op, own[1].body[0]), (1, COPY | MOVE));
    // the target accepts and prefers to move.
    b.c.send(o, 0, &[&[serial][..], &string("text/uri-list")].concat());
    b.c.send(o, 4, &[COPY | MOVE, MOVE]);
    settle(&mut d.s);
    let m = b.recv();
    assert_eq!(m.iter().find(|m| m.id == o).unwrap(), &msg(o, 2, &[MOVE]));
    let m = a.recv();
    assert_eq!(ops(&m, source), [TARGET, ACTION]);
    d.motion(430.0, 50.0);
    assert_eq!(ops(&b.recv(), b.device), [MOTION]);
    d.button(false);
    let m = b.recv();
    assert_eq!(ops(&m, b.device), [DROP]);
    assert_eq!(ops(&m, b.pointer), [0, 5], "fare geri gelir");
    assert_eq!(ops(&a.recv(), source), [DROP_PERFORMED]);
    // the target gets the data even if it isn't focused.
    let (r, w) = std::io::pipe().unwrap();
    b.c.send_fd(o, 1, &string("text/uri-list"), w.as_raw_fd());
    drop(w);
    settle(&mut d.s);
    let (m, fds) = a.c.recv_with_fds();
    assert_eq!(ops(&m, source), [SEND]);
    std::fs::File::from(fds.into_iter().next().unwrap())
        .write_all(b"file:///x")
        .unwrap();
    assert_eq!(read_end(r), b"file:///x");
    b.c.send(o, 3, &[]);
    b.c.send(o, 2, &[]);
    settle(&mut d.s);
    assert_eq!(b.recv(), []);
    assert_eq!(ops(&a.recv(), source).last(), Some(&FINISHED));
}

#[test]
fn drop_without_accept_is_cancelled() {
    let mut d = desk();
    let (mut a, mut b) = (d.app(), d.app());
    // not accepted; accepted but no common action; dropped on empty space.
    for (mime, action, x) in [
        (false, COPY, 420.0),
        (true, ASK, 420.0),
        (true, COPY, 5000.0),
    ] {
        let serial = d.press(&mut a, 100.0, 100.0);
        let source = a.source(&["t"], COPY);
        a.start(&mut d, source, 0, serial);
        d.motion(420.0, 50.0);
        let m = b.recv();
        let o = offer(&m, b.device);
        if mime {
            b.c.send(o, 0, &[&[serial][..], &string("t")].concat());
        }
        b.c.send(o, 4, &[action, action]);
        settle(&mut d.s);
        d.motion(x, 50.0);
        b.recv();
        a.recv();
        d.button(false);
        assert_eq!(ops(&a.recv(), source), [CANCELLED]);
        assert!(!ops(&b.recv(), b.device).contains(&DROP));
        // late requests are harmless.
        b.c.send(o, 4, &[COPY, COPY]);
        b.c.send(o, 2, &[]);
        settle(&mut d.s);
        b.recv();
    }
}

#[test]
fn stale_or_missing_press_does_not_drag() {
    let mut d = desk();
    let mut a = d.app();
    let serial = d.press(&mut a, 100.0, 100.0);
    d.button(false);
    let source = a.source(&["t"], COPY);
    a.start(&mut d, source, 0, serial);
    assert_eq!(ops(&a.recv(), source), [CANCELLED], "button is not pressed");
    let _ = d.press(&mut a, 100.0, 100.0);
    let source = a.source(&["t"], COPY);
    a.start(&mut d, source, 0, 1);
    assert_eq!(ops(&a.recv(), source), [CANCELLED], "seri uydurma");
}

#[test]
fn source_or_target_death_mid_drag() {
    let mut d = desk();
    let (mut a, mut b) = (d.app(), d.app());
    let serial = d.press(&mut a, 100.0, 100.0);
    let source = a.source(&["t"], COPY);
    a.start(&mut d, source, 0, serial);
    d.motion(420.0, 50.0);
    b.recv();
    // the source is destroyed: the target leaves, the mouse comes back.
    a.c.send(source, 1, &[]);
    settle(&mut d.s);
    d.step();
    assert_eq!(ops(&b.recv(), b.device), [LEAVE]);
    d.button(false);
    a.recv();
    b.recv();

    // the target client dies during the drag.
    let serial = d.press(&mut a, 100.0, 100.0);
    let source = a.source(&["t"], COPY);
    a.start(&mut d, source, 0, serial);
    d.motion(420.0, 50.0);
    drop(b);
    settle(&mut d.s);
    d.step();
    d.motion(421.0, 50.0);
    d.button(false);
    assert_eq!(ops(&a.recv(), source), [ACTION, CANCELLED][1..]);

    // the source's client dies.
    let mut b = d.app();
    let serial = d.press(&mut a, 100.0, 100.0);
    let source = a.source(&["t"], COPY);
    a.start(&mut d, source, 0, serial);
    d.motion(420.0, 50.0);
    b.recv();
    drop(a);
    settle(&mut d.s);
    d.step();
    assert!(ops(&b.recv(), b.device).contains(&LEAVE));
    d.button(false);
    d.motion(100.0, 60.0);
    assert!(!ops(&b.recv(), b.pointer).is_empty());
}

#[test]
fn target_dies_while_receiving() {
    let mut d = desk();
    let (mut a, mut b) = (d.app(), d.app());
    let serial = d.press(&mut a, 100.0, 100.0);
    let source = a.source(&["t"], COPY);
    a.start(&mut d, source, 0, serial);
    d.motion(420.0, 50.0);
    let o = offer(&b.recv(), b.device);
    b.c.send(o, 0, &[&[serial][..], &string("t")].concat());
    b.c.send(o, 4, &[COPY, COPY]);
    settle(&mut d.s);
    d.button(false);
    a.recv();
    drop(b);
    settle(&mut d.s);
    d.step();
    assert_eq!(ops(&a.recv(), source), [CANCELLED]);
}

#[test]
fn keys_still_work_while_dragging() {
    let mut d = desk();
    let mut a = d.app();
    let serial = d.press(&mut a, 100.0, 100.0);
    let source = a.source(&["t"], COPY);
    a.start(&mut d, source, 0, serial);
    a.recv();
    d.key(29, true);
    d.key(29, false);
    assert_eq!(
        ops(&a.recv(), a.keyboard)
            .iter()
            .filter(|&&o| o == 3)
            .count(),
        2
    );
    // Esc cancels and it doesn't go to the app.
    d.key(1, true);
    d.key(1, false);
    let m = a.recv();
    assert_eq!(ops(&m, source), [CANCELLED]);
    assert_eq!(ops(&m, a.device), [LEAVE]);
    assert_eq!(ops(&m, a.keyboard), [0; 0]);
    assert_eq!(ops(&m, a.pointer), [0, 5]);
}

#[test]
fn drag_icon_ignores_input() {
    let mut d = desk();
    let mut a = d.app();
    let serial = d.press(&mut a, 100.0, 100.0);
    let source = a.source(&["t"], COPY);
    let icon = a.c.surface(&a.ids);
    a.start(&mut d, source, icon, serial);
    let pool = a.c.pool(&a.ids, &Shm::new(4096));
    let b = a.c.buffer(pool, 0, 16, 16, ARGB);
    a.c.attach(icon, b);
    a.c.commit(icon);
    settle(&mut d.s);
    let dst = |f: &compose::Frame| -> Vec<[f32; 4]> {
        let small = |d: &&vk::Draw| d.push.dst[2] == 16.0;
        f.draws.iter().filter(small).map(|d| d.push.dst).collect()
    };
    let f = d.step();
    assert!(
        dst(&f).contains(&[100.0, 100.0, 16.0, 16.0]),
        "{:?}",
        dst(&f)
    );
    d.motion(110.0, 120.0);
    let m = a.recv();
    let motion = m.iter().find(|m| (m.id, m.op) == (a.device, MOTION));
    assert_eq!(motion.unwrap().body[1..], [110 * 256, 120 * 256]);
    // the icon surface may die while dragging.
    a.c.send(icon, 0, &[]);
    settle(&mut d.s);
    d.step();
    d.button(false);
    a.recv();

    // a surface with a window can't be an icon.
    let serial = d.press(&mut a, 100.0, 100.0);
    let source = a.source(&["t"], COPY);
    a.start(&mut d, source, a.surface, serial);
    assert_eq!(error_of(&a.c.recv()), Some((a.device, 0)));
}

#[test]
fn drag_without_a_source_stays_in_its_client() {
    let mut d = desk();
    let (mut a, mut b) = (d.app(), d.app());
    let serial = d.press(&mut a, 100.0, 100.0);
    a.start(&mut d, 0, 0, serial);
    let m = a.recv();
    assert_eq!(ops(&m, a.device), [ENTER]);
    assert_eq!(offer(&m, a.device), 0);
    d.motion(420.0, 50.0);
    assert_eq!(ops(&a.recv(), a.device), [LEAVE]);
    let m = b.recv();
    assert_eq!((ops(&m, b.device), ops(&m, b.pointer)), (vec![], vec![]));
    d.motion(100.0, 50.0);
    d.button(false);
    assert_eq!(ops(&a.recv(), a.device), [ENTER, DROP]);
}

#[test]
fn ask_is_decided_after_the_drop() {
    let mut d = desk();
    let (mut a, mut b) = (d.app(), d.app());
    let serial = d.press(&mut a, 100.0, 100.0);
    let source = a.source(&["t"], COPY | MOVE | ASK);
    a.start(&mut d, source, 0, serial);
    d.motion(420.0, 50.0);
    let o = offer(&b.recv(), b.device);
    b.c.send(o, 0, &[&[serial][..], &string("t")].concat());
    b.c.send(o, 4, &[COPY | MOVE | ASK, ASK]);
    settle(&mut d.s);
    d.button(false);
    a.recv();
    b.c.send(o, 4, &[COPY | MOVE, MOVE]);
    b.c.send(o, 3, &[]);
    settle(&mut d.s);
    b.recv();
    let m = a.recv();
    assert_eq!(ops(&m, source), [ACTION, FINISHED]);
    assert_eq!(m.iter().find(|m| m.id == source).unwrap().body, [MOVE]);
}

#[test]
fn drag_errors() {
    let fails = |f: &dyn Fn(&mut Desk, &mut App) -> u32| {
        let mut d = desk();
        let mut a = d.app();
        let id = f(&mut d, &mut a);
        settle(&mut d.s);
        let e = error_of(&a.c.recv()).expect("hata bekleniyordu");
        assert_eq!(e.0, id);
        e.1
    };
    assert_eq!(fails(&|_, a| a.source(&["t"], 8)), 0);
    let twice = fails(&|_, a| {
        let s = a.source(&["t"], COPY);
        a.c.send(s, 2, &[COPY]);
        s
    });
    assert_eq!(twice, 1);
    let used = fails(&|d, a| {
        let s = a.source(&["t"], COPY);
        a.c.send(a.device, 1, &[s, 0]);
        a.start(d, s, 0, 0);
        a.device
    });
    assert_eq!(used, 1);
    let early = fails(&|d, a| {
        let serial = d.press(a, 100.0, 100.0);
        let s = a.source(&["t"], COPY);
        a.start(d, s, 0, serial);
        let o = offer(&a.recv(), a.device);
        a.c.send(o, 3, &[]);
        o
    });
    assert_eq!(early, 0);
}

// ---- xdg_activation ----

impl App {
    fn token(&mut self, d: &mut Desk, serial: u32) -> String {
        let id = self.c.id();
        self.c.send(self.activation, 1, &[id]);
        self.c.send(id, 0, &[serial, self.seat]);
        self.c.send(id, 1, &string("uygulama"));
        self.c.send(id, 2, &[self.surface]);
        self.c.send(id, 3, &[]);
        settle(&mut d.s);
        let m = self.recv();
        let done = m.iter().find(|m| (m.id, m.op) == (id, 0)).unwrap();
        self.c.send(id, 4, &[]);
        read_string(&done.body)
    }

    fn activate(&mut self, d: &mut Desk, token: &str) {
        let body = [string(token), vec![self.surface]].concat();
        self.c.send(self.activation, 2, &body);
        settle(&mut d.s);
        self.recv();
    }
}

fn focused(d: &Desk, a: &App) -> bool {
    let focus = d.s.seat.as_ref().unwrap().focus();
    focus == Some(a.ptr)
}

#[test]
fn valid_token_focuses_the_window() {
    let mut d = desk();
    let mut b = d.app();
    d.s.act(&Action::FocusWorkspaceDown);
    d.step();
    let mut a = d.app();
    assert!(focused(&d, &a) && !focused(&d, &b));
    let serial = d.press(&mut a, 100.0, 100.0);
    d.button(false);
    let token = a.token(&mut d, serial);
    b.activate(&mut d, &token);
    assert!(focused(&d, &b));
    assert_eq!(d.s.shell.as_ref().unwrap().workspace(), 0);
    // passes only once.
    d.s.act(&Action::FocusWorkspaceDown);
    settle(&mut d.s);
    b.activate(&mut d, &token);
    assert!(focused(&d, &a));
    // the token given to the program Zeppelin started.
    let own = d.s.activation.issue().unwrap();
    b.activate(&mut d, &own);
    assert!(focused(&d, &b));
}

#[test]
fn stolen_focus_is_refused() {
    let mut d = desk();
    let (mut b, mut a) = (d.app(), d.app());
    assert!(focused(&d, &a));
    let idle = b.token(&mut d, 1);
    assert_eq!(idle.len(), 32);
    let old = Instant::now() - Duration::from_secs(11);
    let old = d.s.activation.issue_at(old).unwrap();
    for token in [idle.as_str(), "", "0123456789abcdef0123456789abcdef", &old] {
        b.activate(&mut d, token);
        assert!(focused(&d, &a), "{token}");
    }
    // the token object is used once.
    let id = a.c.id();
    a.c.send(a.activation, 1, &[id]);
    a.c.send(id, 3, &[]);
    a.c.send(id, 3, &[]);
    settle(&mut d.s);
    assert_eq!(error_of(&a.c.recv()), Some((id, 0)));
}
