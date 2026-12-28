//! keyboard and mouse: events go to the right window, in the right order.

mod common;

use common::*;
use zeppelin::config::{Action, Config, Mods, Width};
use zeppelin::keyboard::keysym;
use zeppelin::seat::{BoundKey, Cursor, KeyResult, Scroll, Seat};
use zeppelin::server::Server;
use zeppelin::shell::Shell;

const SIZE: (u32, u32) = (640, 360);

// evdev codes
const KEY_1: u32 = 2;
const KEY_Q: u32 = 16;
const KEY_I: u32 = 23; // tr: ı
const KEY_LEFTCTRL: u32 = 29;
const KEY_A: u32 = 30;
const KEY_SEMICOLON: u32 = 39; // tr: ş
const KEY_LEFTSHIFT: u32 = 42;
const KEY_LEFTALT: u32 = 56;
const KEY_CAPSLOCK: u32 = 58;
const BTN_LEFT: u32 = 0x110;

struct App {
    c: RawClient,
    ids: Ids,
    keyboard: u32,
    pointer: u32,
    seat: u32,
    surface: u32,
}

struct Desk {
    s: Box<Server>,
    now: u64,
}

fn desk(width: f64) -> Desk {
    let mut config = Config::default();
    config.layout.default_width = Width::Proportion(width);
    let mut s = Server::new().unwrap();
    s.shell = Some(Box::new(Shell::new(&config, 0)));
    s.seat = Some(Box::new(Seat::new(&config.input).unwrap()));
    let mut d = Desk { s, now: 0 };
    d.step();
    d
}

impl Desk {
    fn step(&mut self) {
        self.now += 3_000_000_000;
        self.s.step(self.now, SIZE);
        settle(&mut self.s);
    }

    /// a client with its window, keyboard and mouse.
    fn app(&mut self) -> App {
        let mut c = connect(&mut self.s);
        let ids = c.bind_all();
        settle(&mut self.s);
        let seat = c.bind(ids.registry, 5, "wl_seat", 7);
        let (pointer, keyboard) = (c.id(), c.id());
        c.send(seat, 0, &[pointer]);
        c.send(seat, 1, &[keyboard]);
        let surface = c.window(&mut self.s, &ids);
        let shm = Shm::new(4096);
        let pool = c.pool(&ids, &shm);
        let b = c.buffer(pool, 0, 32, 32, XRGB);
        c.attach(surface, b);
        c.commit(surface);
        settle(&mut self.s);
        self.step(); // the window is placed, the animation starts
        self.step(); // and it ends
        App {
            c,
            ids,
            keyboard,
            pointer,
            seat,
            surface,
        }
    }

    fn seat<T>(&mut self, f: impl FnOnce(&mut Seat, &mut Server) -> T) -> T {
        let out = self.s.with_seat(f).unwrap();
        settle(&mut self.s);
        out
    }

    fn key(&mut self, code: u32, down: bool) -> KeyResult {
        self.seat(|seat, s| seat.key(s, code, down, 7))
    }

    fn tap(&mut self, code: u32) -> KeyResult {
        let r = self.key(code, true);
        self.key(code, false);
        r
    }

    fn motion(&mut self, x: f64, y: f64) {
        self.seat(|seat, s| seat.motion(s, x, y, 9));
    }

    fn act(&mut self, a: Action) {
        assert!(self.s.act(&a));
        settle(&mut self.s);
    }

    fn bind(&mut self, mods: Mods, key: &str) {
        let sym = keysym(key).unwrap();
        self.seat(|seat, _| {
            seat.binds.push(BoundKey {
                mods,
                sym,
                when_locked: false,
            })
        });
    }
}

const ENTER: u32 = 1;
const LEAVE: u32 = 2;
const KEY: u32 = 3;
const MODS: u32 = 4;

impl App {
    /// keyboard events: (opcode, body without the serial).
    fn keys(&mut self) -> Vec<(u32, Vec<u32>)> {
        let id = self.keyboard;
        self.events(id)
    }

    fn mouse(&mut self) -> Vec<(u32, Vec<u32>)> {
        let id = self.pointer;
        self.events(id)
    }

    fn events(&mut self, id: u32) -> Vec<(u32, Vec<u32>)> {
        let m = self.c.recv();
        assert_eq!(error_of(&m), None);
        m.into_iter()
            .filter(|m| m.id == id)
            .map(|m| (m.op, m.body))
            .collect()
    }
}

/// only keys: (code, pressed or not).
fn pressed(e: &[(u32, Vec<u32>)]) -> Vec<(u32, u32)> {
    e.iter()
        .filter(|e| e.0 == KEY)
        .map(|e| (e.1[2], e.1[3]))
        .collect()
}

fn ops(e: &[(u32, Vec<u32>)]) -> Vec<u32> {
    e.iter().map(|e| e.0).collect()
}

#[test]
fn turkish_layout_is_sent() {
    let mut d = desk(1.0);
    let mut c = connect(&mut d.s);
    let ids = c.bind_all();
    let seat = c.bind(ids.registry, 5, "wl_seat", 7);
    let kb = c.id();
    c.send(seat, 1, &[kb]);
    settle(&mut d.s);
    let (msgs, fds) = c.recv_with_fds();
    let caps = msgs.iter().find(|m| (m.id, m.op) == (seat, 0)).unwrap();
    assert_eq!(caps.body, [3], "fare ve klavye");
    let keymap = msgs.iter().find(|m| (m.id, m.op) == (kb, 0)).unwrap();
    let repeat = msgs.iter().find(|m| (m.id, m.op) == (kb, 5)).unwrap();
    assert_eq!(repeat.body, [35, 250]);
    let text = read_all(&fds[0]);
    assert_eq!((keymap.body[0], keymap.body[1] as usize), (1, text.len()));
    let text = String::from_utf8(text).unwrap();
    // ş, ğ, ı, İ: can be typed by name or by keysym number.
    for (name, code) in [
        ("scedilla", "0x1ba"),
        ("gbreve", "0x2bb"),
        ("idotless", "0x2b9"),
        ("Iabovedot", "0x2a9"),
    ] {
        assert!(text.contains(name) || text.contains(code), "{name}");
    }
    // the client can't corrupt the shared text.
    use std::os::fd::AsRawFd;
    assert!(unsafe { libc::ftruncate(fds[0].as_raw_fd(), 0) } < 0);
    let kb = &d.s.seat.as_ref().unwrap().keyboard;
    assert_eq!(kb.plain_sym(KEY_SEMICOLON), keysym("scedilla").unwrap());
    assert_eq!(kb.plain_sym(KEY_I), keysym("idotless").unwrap());
}

#[test]
fn keys_reach_only_the_focused_window() {
    let mut d = desk(0.5);
    let (mut a, mut b) = (d.app(), d.app());
    a.keys();
    let e = b.keys();
    assert!(ops(&e).ends_with(&[ENTER, MODS]), "{e:?}");
    let enter = &e[e.len() - 2].1;
    assert_eq!((enter[1], enter[2]), (b.surface, 0));
    assert_eq!(d.tap(KEY_A), KeyResult::Sent);
    assert_eq!(pressed(&b.keys()), [(KEY_A, 1), (KEY_A, 0)]);
    assert_eq!(a.keys(), []);
    // the source's own repeat and a key pressed that was never seen don't go.
    d.key(KEY_A, true);
    d.key(KEY_A, true);
    d.key(KEY_Q, false);
    assert_eq!(pressed(&b.keys()), [(KEY_A, 1)]);
}

#[test]
fn focus_change_hands_over_held_keys() {
    let mut d = desk(0.5);
    let (mut a, mut b) = (d.app(), d.app());
    d.key(KEY_LEFTCTRL, true);
    d.key(KEY_A, true);
    a.keys();
    b.keys();
    d.act(Action::FocusColumnLeft);
    assert_eq!(ops(&b.keys()), [LEAVE]);
    let e = a.keys();
    assert_eq!(ops(&e), [ENTER, MODS]);
    assert_eq!(e[0].1[2..], [8, KEY_LEFTCTRL, KEY_A]);
    assert_eq!(e[1].1[1], 4, "Ctrl is held");
    d.key(KEY_A, false);
    assert_eq!(pressed(&a.keys()), [(KEY_A, 0)]);
    assert_eq!(b.keys(), []);
}

#[test]
fn losing_host_focus_clears_modifiers() {
    let mut d = desk(1.0);
    let mut a = d.app();
    d.tap(KEY_CAPSLOCK);
    d.key(KEY_LEFTALT, true);
    a.keys();
    d.seat(|seat, s| seat.focus_lost(s));
    d.step();
    assert_eq!(ops(&a.keys()), [LEAVE]);
    // alt was left outside; we never see it.
    d.seat(|seat, s| seat.focus_gained(s, &[]));
    d.step();
    let e = a.keys();
    assert_eq!(ops(&e), [ENTER, MODS]);
    assert_eq!((e[1].1[1], e[1].1[3]), (0, 2), "Alt is gone, Caps Lock stays");
    // a key held down when coming back is not reflected to the client.
    d.seat(|seat, s| seat.focus_lost(s));
    d.seat(|seat, s| seat.focus_gained(s, &[KEY_A]));
    a.keys();
    d.key(KEY_A, false);
    assert_eq!(pressed(&a.keys()), []);
}

#[test]
fn bound_key_is_never_seen_by_clients() {
    let mut d = desk(0.5);
    let (mut a, mut b) = (d.app(), d.app());
    let alt = Mods {
        alt: true,
        ..Default::default()
    };
    d.bind(alt, "Q");
    d.bind(Mods { shift: true, ..alt }, "1");
    a.keys();
    b.keys();
    assert_eq!(d.tap(KEY_Q), KeyResult::Sent, "without modifiers");
    d.key(KEY_LEFTALT, true);
    assert_eq!(d.key(KEY_Q, true), KeyResult::Bound(0));
    // if focus changes while a key is pressed, the new window doesn't see it either.
    a.keys();
    d.act(Action::FocusColumnLeft);
    let e = a.keys();
    assert_eq!(e[0].1[2..], [4, KEY_LEFTALT]);
    d.key(KEY_LEFTALT, false);
    assert_eq!(d.key(KEY_Q, false), KeyResult::Dropped);
    assert_eq!(pressed(&a.keys()), [(KEY_LEFTALT, 0)]);
    // a key with shift matches its no-modifier symbol.
    d.key(KEY_LEFTALT, true);
    d.key(KEY_LEFTSHIFT, true);
    assert_eq!(d.key(KEY_1, true), KeyResult::Bound(1));
}

#[test]
fn keyboard_created_late_still_gets_focus() {
    let mut d = desk(1.0);
    let mut a = d.app();
    let late = a.c.id();
    a.c.send(a.seat, 1, &[late]);
    settle(&mut d.s);
    let e = a.events(late);
    assert_eq!(ops(&e), [0, 5, ENTER, MODS]);
    a.c.send(late, 0, &[]);
    settle(&mut d.s);
    d.tap(KEY_A);
    assert_eq!(a.events(late), []);
}

#[test]
fn pointer_enters_moves_and_leaves() {
    let mut d = desk(0.5);
    let (mut a, mut b) = (d.app(), d.app());
    d.motion(10.0, 20.5);
    let e = a.mouse();
    assert_eq!(ops(&e), [0, 5]);
    assert_eq!(e[0].1[1..], [a.surface, 10 * 256, 20 * 256 + 128]);
    d.motion(11.0, 20.5);
    assert_eq!(ops(&a.mouse()), [2, 5]);
    d.motion(400.0, 5.0);
    assert_eq!(ops(&a.mouse()), [1, 5]);
    let e = b.mouse();
    assert_eq!(e[0].1[2..], [(400 - 322) * 256, 5 * 256]);
    // nobody between the columns.
    d.motion(319.0, 5.0);
    assert_eq!(ops(&b.mouse()), [1, 5]);
    d.seat(|seat, s| seat.pointer_left(s));
    assert_eq!((a.mouse(), b.mouse()), (vec![], vec![]));
}

#[test]
fn pointer_grab_holds_until_release() {
    let mut d = desk(0.5);
    let (mut a, mut b) = (d.app(), d.app());
    d.motion(10.0, 10.0);
    d.seat(|seat, s| seat.button(s, BTN_LEFT, true, 1));
    a.mouse();
    b.mouse();
    d.motion(500.0, 10.0);
    let e = a.mouse();
    assert_eq!((ops(&e), e[0].1[1]), (vec![2, 5], 500 * 256));
    assert_eq!(b.mouse(), []);
    d.seat(|seat, s| seat.button(s, BTN_LEFT, false, 2));
    assert_eq!(ops(&a.mouse()), [3, 5, 1, 5]);
    assert_eq!(ops(&b.mouse())[0], 0);
}

#[test]
fn focus_follows_mouse_does_not_scroll() {
    let mut d = desk(0.5);
    let (mut a, mut b, _c) = (d.app(), d.app(), d.app());
    // b (0) and c (322) on screen.
    d.motion(10.0, 10.0);
    d.step();
    assert_eq!(ops(&b.keys()).last(), Some(&MODS), "odak b'de");
    let a_rect = d.s.shell.as_ref().unwrap().scene();
    assert_eq!(a_rect.len(), 2, "the view did not slide");
    a.keys();
    // a window half outside isn't focused by the mouse; it's focused by a click.
    d.seat(|seat, s| seat.pointer_left(s));
    let grow = |d: &mut Desk| {
        d.act(Action::MaximizeColumn);
        d.step();
    };
    d.act(Action::FocusColumnRight);
    grow(&mut d); // c is full width; the view slides to it
    grow(&mut d); // c is half; to the right of b, with the view on c's left
    d.act(Action::FocusColumnLeft);
    grow(&mut d);
    let focus = |d: &Desk| d.s.seat.as_ref().unwrap().focus();
    let before = focus(&d);
    d.act(Action::FocusColumnLeft);
    d.step();
    let on_a = focus(&d);
    assert_ne!(on_a, before);
    // a (half) and the left part of b (full) are on screen.
    d.motion(500.0, 10.0);
    d.step();
    assert_eq!(focus(&d), on_a, "scrolling would be needed");
    d.seat(|seat, s| {
        seat.button(s, BTN_LEFT, true, 1);
        seat.button(s, BTN_LEFT, false, 1);
    });
    d.step();
    assert_eq!(focus(&d), before, "a click focuses");
}

#[test]
fn focus_does_not_change_when_windows_move_under_a_still_pointer() {
    let mut d = desk(1.0);
    let (mut a, mut b) = (d.app(), d.app());
    d.motion(100.0, 100.0);
    a.mouse();
    b.mouse();
    b.keys();
    d.act(Action::FocusColumnLeft);
    d.step();
    // the mouse is now over a: it gets input, but keyboard focus already came from the action.
    assert_eq!(ops(&a.mouse())[0], 0);
    assert_eq!(ops(&b.mouse())[0], 1);
    d.act(Action::FocusColumnRight);
    d.step();
    d.step();
    assert_eq!(
        d.s.seat.as_ref().unwrap().focus(),
        d.s.shell.as_ref().unwrap().active_window()
    );
    // LEAVE was received in the read above.
    assert_eq!(ops(&b.keys()), [ENTER, MODS]);
}

#[test]
fn seat_survives_client_death_mid_grab() {
    let mut d = desk(0.5);
    let (a, mut b) = (d.app(), d.app());
    d.motion(10.0, 10.0);
    d.seat(|seat, s| seat.button(s, BTN_LEFT, true, 1));
    d.key(KEY_A, true);
    drop(a);
    settle(&mut d.s);
    d.step();
    assert_eq!(d.s.client_count(), 1);
    d.key(KEY_A, false);
    d.seat(|seat, s| seat.button(s, BTN_LEFT, false, 1));
    d.motion(12.0, 10.0);
    d.step();
    b.keys();
    assert_eq!(d.tap(KEY_Q), KeyResult::Sent);
    assert_eq!(pressed(&b.keys()).len(), 2);
}

#[test]
fn wheel_and_touchpad_scroll() {
    let mut d = desk(1.0);
    let mut a = d.app();
    d.motion(10.0, 10.0);
    a.mouse();
    d.seat(|seat, s| {
        seat.axis(
            s,
            Scroll {
                vertical: 15.0,
                steps_y: 1,
                ..Default::default()
            },
            3,
        )
    });
    let e = a.mouse();
    assert_eq!(ops(&e), [6, 8, 4, 5]);
    assert_eq!(
        (e[0].1[0], &e[1].1[..], &e[2].1[1..]),
        (0, &[0, 1][..], &[0, 15 * 256][..])
    );
    d.seat(|seat, s| {
        seat.axis(
            s,
            Scroll {
                horizontal: -2.5,
                ..Default::default()
            },
            3,
        )
    });
    let e = a.mouse();
    assert_eq!((ops(&e), e[0].1[0], e[1].1[1]), (vec![6, 4, 5], 1, 1));
}

#[test]
fn only_the_window_under_the_pointer_sets_the_cursor() {
    let mut d = desk(0.5);
    let (mut a, mut b) = (d.app(), d.app());
    d.motion(10.0, 10.0);
    let serial = a.mouse()[0].1[0];
    let look = a.c.surface(&a.ids);
    a.c.send(a.pointer, 0, &[serial, look, 3, 4]);
    settle(&mut d.s);
    let cursor = |d: &Desk| d.s.seat.as_ref().unwrap().cursor;
    assert!(matches!(cursor(&d), Cursor::Surface(_, 3, 4)));
    // an old serial and another client are ignored.
    a.c.send(a.pointer, 0, &[serial - 1, 0, 0, 0]);
    b.c.send(b.pointer, 0, &[serial, 0, 0, 0]);
    settle(&mut d.s);
    assert!(matches!(cursor(&d), Cursor::Surface(..)));
    // a cursor whose surface is gone is hidden; no dangling pointer stays.
    a.c.send(look, 0, &[]);
    settle(&mut d.s);
    assert_eq!(cursor(&d), Cursor::Hidden);
    let manager = a.c.bind(a.ids.registry, 6, "wp_cursor_shape_manager_v1", 1);
    let device = a.c.id();
    a.c.send(manager, 1, &[device, a.pointer]);
    a.c.send(device, 1, &[serial, 9]);
    settle(&mut d.s);
    assert_eq!(cursor(&d), Cursor::Shape(9));
    d.motion(500.0, 10.0);
    assert_eq!(
        cursor(&d),
        Cursor::Shape(1),
        "a new window starts with the defaults"
    );
}

#[test]
fn unknown_layout_keeps_the_old_one() {
    let mut d = desk(1.0);
    let mut a = d.app();
    a.keys();
    let mut bad = Config::default().input;
    bad.layout = "boyle-bir-duzen-yok".into();
    assert!(d.seat(|seat, s| seat.configure(s, &bad)).is_err());
    assert_eq!(d.tap(KEY_A), KeyResult::Sent);
    let mut us = Config::default().input;
    us.layout = "us".into();
    d.seat(|seat, s| seat.configure(s, &us)).unwrap();
    let e = a.keys();
    assert_eq!(ops(&e), [KEY, KEY, LEAVE, 0, 5, ENTER, MODS]);
}

#[test]
fn reload_keeps_locks_and_the_active_layout() {
    const KEY_NUMLOCK: u32 = 69;
    let mut d = desk(1.0);
    let mut a = d.app();
    let mut input = Config::default().input;
    input.layout = "tr,us".into();
    d.seat(|seat, s| seat.configure(s, &input)).unwrap();
    d.seat(|seat, _| seat.keyboard.set_layout(1));
    d.tap(KEY_CAPSLOCK);
    d.tap(KEY_NUMLOCK);
    let state = |d: &Desk| {
        let kb = &d.s.seat.as_ref().unwrap().keyboard;
        (kb.modifiers(), kb.leds())
    };
    let before = state(&d);
    assert!(before.1.caps && before.1.num && before.0.group == 1);
    a.keys();
    // a setting unrelated to the layout changed.
    input.repeat_rate += 1;
    d.seat(|seat, s| seat.configure(s, &input)).unwrap();
    assert_eq!(state(&d), before);
    let told = a.keys().pop().unwrap();
    assert_eq!((told.0, told.1[3], told.1[4]), (MODS, before.0.locked, 1));
    // in another layout the old order and locks lose their meaning.
    input.layout = "us".into();
    d.seat(|seat, s| seat.configure(s, &input)).unwrap();
    assert_eq!(state(&d), Default::default());
}

/// the window under the still cursor slid left; the client doesn't know this yet.
fn moved_under_the_pointer() -> (Desk, App) {
    let mut d = desk(0.5);
    let (_, mut b) = (d.app(), d.app());
    d.motion(400.0, 10.0);
    d.act(Action::MaximizeColumn);
    d.step();
    b.mouse();
    (d, b)
}

#[test]
fn click_and_wheel_land_where_the_window_is_now() {
    let (mut d, mut b) = moved_under_the_pointer();
    d.seat(|seat, s| seat.button(s, BTN_LEFT, true, 1));
    let e = b.mouse();
    assert_eq!(ops(&e), [2, 5, 3, 5]);
    assert_eq!(e[0].1[1..], [400 * 256, 10 * 256]);
    // not repeated to a window that knows the right place.
    d.seat(|seat, s| seat.button(s, BTN_LEFT, false, 2));
    assert_eq!(ops(&b.mouse()), [3, 5]);

    let (mut d, mut b) = moved_under_the_pointer();
    let wheel = Scroll {
        vertical: 15.0,
        steps_y: 1,
        ..Scroll::default()
    };
    d.seat(|seat, s| seat.axis(s, wheel, 3));
    let e = b.mouse();
    assert_eq!(ops(&e), [2, 5, 6, 8, 4, 5]);
    assert_eq!(e[0].1[1..], [400 * 256, 10 * 256]);
}

#[test]
fn lifting_the_finger_ends_the_scroll() {
    let mut d = desk(0.5);
    let mut a = d.app();
    d.motion(10.0, 10.0);
    a.mouse();
    let end = Scroll {
        stop_y: true,
        ..Scroll::default()
    };
    d.s.input_scroll(end, 9);
    settle(&mut d.s);
    // the source finger lifted, the vertical axis stopped, the group ended.
    let want = [(6, vec![1]), (7, vec![9, 0]), (5, vec![])];
    assert_eq!(a.mouse(), want);
}

#[test]
fn late_ack_after_unmap_is_ignored() {
    let mut d = desk(0.5);
    let _a = d.app();
    let mut b = d.app();
    b.c.recv();
    // while the configure telling it lost focus is on its way the window is hidden; the acknowledgement comes later.
    d.act(Action::FocusColumnLeft);
    b.c.attach(b.surface, 0);
    b.c.commit(b.surface);
    settle(&mut d.s);
    let xdg = b.surface + 1;
    let m = b.c.recv();
    let serial = m.iter().find(|m| (m.id, m.op) == (xdg, 0)).unwrap().body[0];
    b.c.send(xdg, 4, &[serial]);
    settle(&mut d.s);
    assert_eq!(error_of(&b.c.recv()), None);
    // a serial never sent is still an error.
    b.c.send(xdg, 4, &[serial + 1000]);
    settle(&mut d.s);
    assert_eq!(error_of(&b.c.recv()), Some((xdg, 4)));
}

#[test]
fn click_outside_the_input_region_falls_through() {
    let mut d = desk(0.5);
    let mut a = d.app();
    let region = a.c.id();
    a.c.send(a.ids.compositor, 1, &[region]);
    a.c.send(region, 1, &[0, 0, 100, 100]);
    a.c.send(a.surface, 5, &[region]);
    a.c.commit(a.surface);
    settle(&mut d.s);
    d.motion(120.0, 20.0);
    assert_eq!(a.mouse(), []);
    d.motion(20.0, 20.0);
    assert_eq!(ops(&a.mouse()), [0, 5]);
}
