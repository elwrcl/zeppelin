//! floating layer: dialogs, fixed-size windows, moving and focus.

mod common;

use common::*;
use zeppelin::abi::Surface;
use zeppelin::config::{Action, Config, Width};
use zeppelin::seat::{Relative, Seat};
use zeppelin::server::Server;
use zeppelin::shell::{Shell, What};

const SIZE: (u32, u32) = (640, 360);
const LONG: u64 = 3_000_000_000;
const BTN_LEFT: u32 = 0x110;
const SET_PARENT: u32 = 1;
const SET_TITLE: u32 = 2;
const SET_APP_ID: u32 = 3;
const MOVE: u32 = 5;
const SET_MAX: u32 = 7;
const SET_MIN: u32 = 8;
const SET_FULLSCREEN: u32 = 11;
const UNSET_FULLSCREEN: u32 = 12;

#[derive(Clone, Debug)]
struct Win {
    surface: u32,
    xdg: u32,
    top: u32,
    ptr: *mut Surface,
}

struct Desk {
    s: Box<Server>,
    c: RawClient,
    ids: Ids,
    pool: u32,
    pointer: u32,
    seat: u32,
    now: u64,
    log: Vec<Msg>,
}

fn desk(width: f64) -> Desk {
    ruled(width, "")
}

/// with the given window rules.
fn ruled(width: f64, rules: &str) -> Desk {
    let mut config = Config::parse(rules).unwrap().0;
    config.layout.default_width = Width::Proportion(width);
    config.layout.gaps = 0.0;
    config.layout.struts = Default::default();
    config.slowdown = 1.0;
    let mut s = Server::new().unwrap();
    s.shell = Some(Box::new(Shell::new(&config, 0)));
    s.seat = Some(Box::new(Seat::new(&config.input).unwrap()));
    let mut c = connect(&mut s);
    let ids = c.bind_all();
    settle(&mut s);
    let seat = c.bind(ids.registry, 5, "wl_seat", 7);
    let pointer = c.id();
    c.send(seat, 0, &[pointer]);
    let pool = c.pool(&ids, &Shm::new(1 << 22));
    let mut d = Desk {
        s,
        c,
        ids,
        pool,
        pointer,
        seat,
        now: 0,
        log: Vec::new(),
    };
    d.step();
    d
}

impl Desk {
    fn step(&mut self) {
        self.now += LONG;
        self.s.step(self.now, SIZE);
        self.read();
    }

    fn read(&mut self) {
        settle(&mut self.s);
        let m = self.c.recv();
        assert_eq!(error_of(&m), None);
        self.log.extend(m);
    }

    fn open(&mut self, w: i32, h: i32, setup: impl FnOnce(&mut RawClient, u32)) -> Win {
        let surface = self.c.surface(&self.ids);
        let (xdg, top) = (self.c.id(), self.c.id());
        self.c.send(self.ids.wm_base, 2, &[xdg, surface]);
        self.c.send(xdg, 1, &[top]);
        setup(&mut self.c, top);
        self.c.commit(surface);
        self.read();
        let ack = self.log.iter().rfind(|m| (m.id, m.op) == (xdg, 0)).unwrap();
        self.c.send(xdg, 4, &ack.body);
        let ptr = *self.s.surfaces().last().unwrap();
        let win = Win {
            surface,
            xdg,
            top,
            ptr,
        };
        self.paint(&win, w, h);
        self.step();
        self.step();
        win
    }

    fn paint(&mut self, win: &Win, w: i32, h: i32) {
        let b = self.c.buffer(self.pool, 0, w, h, ARGB);
        self.c.attach(win.surface, b);
        self.c.commit(win.surface);
        self.read();
    }

    fn dialog(&mut self, parent: &Win, w: i32, h: i32) -> Win {
        self.open(w, h, |c, top| c.send(top, SET_PARENT, &[parent.top]))
    }

    fn app(&mut self, app_id: &str, w: i32, h: i32) -> Win {
        self.open(w, h, |c, top| c.send(top, SET_APP_ID, &string(app_id)))
    }

    /// the width and height of the first configure.
    fn first_size(&self, w: &Win) -> Vec<u32> {
        let m = self.log.iter().find(|m| (m.id, m.op) == (w.top, 0));
        m.unwrap().body[..2].to_vec()
    }

    fn shell(&self) -> &Shell {
        self.s.shell.as_ref().unwrap()
    }

    fn rect(&self, w: &Win) -> [f64; 4] {
        let scene = self.shell().scene();
        let find = scene.iter().find(|p| p.what == What::Window(w.ptr));
        find.expect("window is not on screen").rect
    }

    /// windows visible bottom to top.
    fn order(&self) -> Vec<*mut Surface> {
        let scene = self.shell().scene();
        let windows = scene.iter().filter_map(|p| match p.what {
            What::Window(s) => Some(s),
            _ => None,
        });
        windows.collect()
    }

    fn focus(&self) -> *mut Surface {
        self.s.seat.as_ref().unwrap().focus().unwrap()
    }

    fn act(&mut self, a: Action) {
        assert!(self.s.act(&a));
        self.step();
    }

    fn close(&mut self, w: &Win) {
        for id in [w.top, w.xdg, w.surface] {
            self.c.send(id, 0, &[]);
        }
        self.read();
        self.step();
    }

    /// Son configure: en, boy, durumlar.
    fn size(&self, w: &Win) -> Vec<u32> {
        let m = self.log.iter().rfind(|m| (m.id, m.op) == (w.top, 0));
        m.unwrap().body.clone()
    }
}

#[test]
fn dialog_opens_centered_over_its_parent() {
    let mut d = desk(0.5);
    let a = d.open(320, 360, |_, _| {});
    let b = d.open(320, 360, |_, _| {});
    let dialog = d.dialog(&b, 100, 60);
    assert_eq!(d.rect(&b)[0], 320.0);
    assert_eq!(d.rect(&dialog), [430.0, 150.0, 100.0, 60.0]);
    assert_eq!(d.focus(), dialog.ptr);
    assert_eq!(d.order(), [a.ptr, b.ptr, dialog.ptr]);
    // it picks its own size; it isn't tiled to the edge.
    assert_eq!(d.size(&dialog)[..2], [0, 0]);
    assert_eq!(d.size(&dialog)[2..], [4, 4], "only activated");
    // a window that doesn't fit starts at the top left.
    let big = d.dialog(&b, 700, 400);
    assert_eq!(d.rect(&big)[..2], [0.0, 0.0]);
    let edge = d.dialog(&a, 600, 10);
    assert_eq!(d.rect(&edge)[0], 0.0);
}

#[test]
fn fixed_size_window_floats() {
    let mut d = desk(1.0);
    let w = d.open(200, 100, |c, top| {
        c.send(top, SET_MIN, &[200, 100]);
        c.send(top, SET_MAX, &[200, 100]);
    });
    assert_eq!(d.rect(&w), [220.0, 130.0, 200.0, 100.0]);
    // only a column with a fixed width.
    let tall = d.open(200, 100, |c, top| {
        c.send(top, SET_MIN, &[200, 0]);
        c.send(top, SET_MAX, &[200, 0]);
    });
    assert_eq!(d.rect(&tall)[3], 360.0);
}

#[test]
fn fullscreen_request_does_not_float() {
    let mut d = desk(1.0);
    let w = d.open(640, 360, |c, top| {
        c.send(top, SET_MIN, &[640, 360]);
        c.send(top, SET_MAX, &[640, 360]);
        c.send(top, SET_FULLSCREEN, &[0]);
    });
    assert!(!d.shell().is_floating(w.ptr));
    assert_eq!(d.rect(&w), [0.0, 0.0, 640.0, 360.0]);
    assert!(d.size(&w)[3..].contains(&2));
}

#[test]
fn floating_game_goes_fullscreen_and_back() {
    let mut d = desk(1.0);
    let w = d.open(200, 100, |c, top| {
        c.send(top, SET_MIN, &[200, 100]);
        c.send(top, SET_MAX, &[200, 100]);
    });
    d.c.send(w.top, SET_FULLSCREEN, &[0]);
    d.read();
    d.step();
    d.step(); // grow animation
    assert_eq!(d.rect(&w), [0.0, 0.0, 640.0, 360.0]);
    assert_eq!(d.size(&w)[..2], [640, 360]);
    d.c.send(w.top, UNSET_FULLSCREEN, &[]);
    d.read();
    d.step();
    assert_eq!(d.rect(&w), [220.0, 130.0, 200.0, 100.0]);
    // the same with the shortcut.
    d.act(Action::FullscreenWindow);
    assert!(!d.shell().is_floating(w.ptr));
    d.act(Action::FullscreenWindow);
    assert!(d.shell().is_floating(w.ptr));
    assert_eq!(d.focus(), w.ptr);
}

#[test]
fn closing_a_dialog_returns_focus_to_its_parent() {
    let mut d = desk(0.5);
    let a = d.open(320, 360, |_, _| {});
    let _b = d.open(320, 360, |_, _| {});
    let first = d.dialog(&a, 100, 60);
    let second = d.dialog(&first, 50, 30);
    d.close(&second);
    assert_eq!(d.focus(), first.ptr);
    d.close(&first);
    assert_eq!(d.focus(), a.ptr);
}

#[test]
fn toggle_floating_round_trip() {
    let mut d = desk(0.5);
    let a = d.open(320, 360, |_, _| {});
    let b = d.open(320, 360, |_, _| {});
    let c = d.open(320, 360, |_, _| {});
    d.act(Action::FocusColumnLeft);
    assert_eq!(d.focus(), b.ptr);
    d.act(Action::ToggleFloating);
    assert!(d.shell().is_floating(b.ptr));
    assert_eq!(d.focus(), b.ptr);
    assert_eq!(*d.order().last().unwrap(), b.ptr);
    assert_eq!(d.size(&b)[..2], [0, 0]);
    d.act(Action::ToggleFloating);
    assert!(!d.shell().is_floating(b.ptr));
    assert_eq!(d.focus(), b.ptr);
    assert_eq!(d.rect(&b)[2], 320.0);
    // still between a and c.
    d.act(Action::FocusColumnLeft);
    assert_eq!(d.focus(), a.ptr);
    d.act(Action::FocusColumnRight);
    d.act(Action::FocusColumnRight);
    assert_eq!(d.focus(), c.ptr);
}

fn press(d: &mut Desk, x: f64, y: f64) -> u32 {
    d.s.with_seat(|seat, s| {
        seat.motion(s, x, y, 1);
        seat.button(s, BTN_LEFT, true, 1);
    });
    d.read();
    let press = |m: &&Msg| (m.id, m.op) == (d.pointer, 3);
    d.log.iter().rfind(press).unwrap().body[0]
}

fn drag(d: &mut Desk, x: f64, y: f64) {
    d.s.with_seat(|seat, s| seat.motion(s, x, y, 1));
    d.step();
}

fn release(d: &mut Desk) {
    d.s.with_seat(|seat, s| seat.button(s, BTN_LEFT, false, 1));
    d.read();
}

#[test]
fn drag_moves_only_floating_windows() {
    let mut d = desk(1.0);
    let a = d.open(640, 360, |_, _| {});
    let dialog = d.dialog(&a, 100, 60);
    assert_eq!(d.rect(&dialog)[..2], [270.0, 150.0]);
    let serial = press(&mut d, 300.0, 160.0);
    d.log.clear();
    d.c.send(dialog.top, MOVE, &[d.seat, serial]);
    d.read();
    drag(&mut d, 320.0, 150.0);
    assert_eq!(d.rect(&dialog)[..2], [290.0, 140.0]);
    // while moving, the client doesn't see the mouse.
    let ops: Vec<_> = d.log.iter().filter(|m| m.id == d.pointer).collect();
    assert_eq!(ops.iter().map(|m| m.op).collect::<Vec<_>>(), [1, 5]);
    // doesn't escape off the screen.
    drag(&mut d, -5000.0, 5000.0);
    assert_eq!(d.rect(&dialog)[..2], [-68.0, 328.0]);
    drag(&mut d, 300.0, -5000.0);
    release(&mut d);
    let at = d.rect(&dialog);
    drag(&mut d, 500.0, 300.0);
    assert_eq!(d.rect(&dialog), at, "stops on release");

    // the column and the old serial are ignored.
    let serial = press(&mut d, 100.0, 300.0);
    d.c.send(a.top, MOVE, &[d.seat, serial]);
    d.read();
    drag(&mut d, 200.0, 300.0);
    assert_eq!(d.rect(&a)[0], 0.0);
    release(&mut d);
    d.c.send(dialog.top, MOVE, &[d.seat, serial]);
    d.read();
    drag(&mut d, 300.0, 300.0);
    assert_eq!(d.rect(&dialog), at);
}

#[test]
fn column_actions_leave_the_floating_layer() {
    let mut d = desk(0.5);
    let a = d.open(320, 360, |_, _| {});
    let b = d.open(320, 360, |_, _| {});
    let dialog = d.dialog(&b, 100, 60);
    d.act(Action::FocusColumnLeft);
    assert_eq!(d.focus(), a.ptr);
    d.act(Action::SwitchFocusFloating);
    assert_eq!(d.focus(), dialog.ptr);
    d.act(Action::SwitchFocusFloating);
    assert_eq!(d.focus(), a.ptr);
    // passing over it focuses, and so does clicking.
    d.s.with_seat(|seat, s| seat.motion(s, 480.0, 180.0, 1));
    assert_eq!(d.focus(), dialog.ptr);
}

#[test]
fn hovering_does_not_raise_but_clicking_does() {
    let mut d = desk(1.0);
    let a = d.open(640, 360, |_, _| {});
    let low = d.dialog(&a, 200, 100);
    let high = d.dialog(&a, 100, 50);
    d.s.with_seat(|seat, s| seat.motion(s, 225.0, 135.0, 1));
    assert_eq!(d.focus(), low.ptr);
    assert_eq!(d.order(), [a.ptr, low.ptr, high.ptr]);
    press(&mut d, 226.0, 135.0);
    release(&mut d);
    assert_eq!(d.order(), [a.ptr, high.ptr, low.ptr]);
}

#[test]
fn fullscreen_covers_unrelated_floating_windows() {
    let mut d = desk(1.0);
    let other = d.open(200, 100, |c, top| {
        c.send(top, SET_MIN, &[200, 100]);
        c.send(top, SET_MAX, &[200, 100]);
    });
    let game = d.open(640, 360, |c, top| c.send(top, SET_FULLSCREEN, &[0]));
    assert_eq!(d.order(), [other.ptr, game.ptr]);
    let own = d.dialog(&game, 100, 50);
    d.act(Action::SwitchFocusFloating);
    assert_eq!(d.order(), [other.ptr, game.ptr, own.ptr]);
}

#[test]
fn floating_window_moves_between_workspaces() {
    let mut d = desk(1.0);
    let a = d.open(640, 360, |_, _| {});
    let dialog = d.dialog(&a, 100, 60);
    d.act(Action::MoveToWorkspaceDown);
    assert_eq!(d.shell().workspace(), 1);
    assert_eq!(d.order(), [dialog.ptr]);
    assert_eq!(d.focus(), dialog.ptr);
    assert_eq!(d.shell().workspace_count(), 3, "an empty area is always at the end");
    // an area with only a floating window is not counted as empty.
    d.act(Action::FocusWorkspaceUp);
    assert_eq!(d.order(), [a.ptr]);
    assert_eq!(d.shell().workspace_count(), 3);
    // a window whose parent is in another area opens beside it.
    d.act(Action::FocusWorkspaceDown);
    let second = d.dialog(&a, 50, 50);
    assert_eq!(d.order(), [dialog.ptr]);
    d.act(Action::FocusWorkspaceUp);
    assert_eq!(d.order(), [a.ptr, second.ptr]);
}

#[test]
fn parent_dies_before_the_dialog() {
    let mut d = desk(1.0);
    let a = d.open(640, 360, |_, _| {});
    let first = d.dialog(&a, 200, 100);
    let second = d.dialog(&first, 100, 50);
    d.close(&first);
    assert_eq!(d.order(), [a.ptr, second.ptr]);
    d.close(&a);
    assert_eq!(d.order(), [second.ptr]);
    d.close(&second);
    assert_eq!(d.order(), []);
    let again = d.open(640, 360, |_, _| {});
    assert_eq!(d.focus(), again.ptr);
    // a loop is an error.
    let child = d.dialog(&again, 50, 50);
    d.c.send(again.top, SET_PARENT, &[child.top]);
    settle(&mut d.s);
    assert_eq!(error_of(&d.c.recv()), Some((again.top, 1)));
}

#[test]
fn moved_window_dies_mid_drag() {
    let mut d = desk(1.0);
    let a = d.open(640, 360, |_, _| {});
    let dialog = d.dialog(&a, 100, 60);
    let serial = press(&mut d, 300.0, 160.0);
    d.c.send(dialog.top, MOVE, &[d.seat, serial]);
    d.read();
    d.close(&dialog);
    d.log.clear();
    drag(&mut d, 310.0, 170.0);
    release(&mut d);
    let ops = d.log.iter().filter(|m| m.id == d.pointer).map(|m| m.op);
    assert_eq!(
        ops.collect::<Vec<_>>(),
        [2, 5],
        "on the window below; the release does not go"
    );
}

#[test]
fn clicking_the_parent_keeps_its_dialogs_above() {
    let mut d = desk(1.0);
    let base = d.open(640, 360, |_, _| {});
    let parent = d.dialog(&base, 400, 200);
    let dialog = d.dialog(&parent, 100, 60);
    let inner = d.dialog(&dialog, 40, 20);
    let other = d.dialog(&base, 30, 30);
    press(&mut d, 130.0, 90.0);
    release(&mut d);
    assert_eq!(d.focus(), parent.ptr);
    let want = [base.ptr, other.ptr, parent.ptr, dialog.ptr, inner.ptr];
    assert_eq!(d.order(), want);
}

const TOAST: &str = r#"window-rule {
    match app-id="toast"
    open-floating true
    open-focused false
    default-floating-position relative-to="bottom-right" x=10 y=20
}"#;

#[test]
fn rule_floats_a_window_and_the_last_one_wins() {
    let rules = r#"
window-rule { match app-id="steam"; open-floating true; }
window-rule { match app-id="steam" title="^Main$"; open-floating false; }
"#;
    let mut d = ruled(1.0, rules);
    let list = d.app("steam", 200, 100);
    assert_eq!(d.first_size(&list), [0, 0]);
    assert_eq!(d.rect(&list), [220.0, 130.0, 200.0, 100.0]);
    // even with a fixed size: the rule beats the window's state.
    let main = d.open(200, 100, |c, top| {
        c.send(top, SET_APP_ID, &string("steam"));
        c.send(top, SET_TITLE, &string("Main"));
        c.send(top, SET_MIN, &[200, 100]);
        c.send(top, SET_MAX, &[200, 100]);
    });
    assert!(!d.shell().is_floating(main.ptr));
    assert_eq!(d.first_size(&main), [640, 360]);
    let other = d.app("x", 640, 360);
    assert!(!d.shell().is_floating(other.ptr));
}

/// a name may also come after the first commit.
#[test]
fn rules_are_matched_when_the_window_appears() {
    let mut d = ruled(1.0, TOAST);
    let surface = d.c.surface(&d.ids);
    let (xdg, top) = (d.c.id(), d.c.id());
    d.c.send(d.ids.wm_base, 2, &[xdg, surface]);
    d.c.send(xdg, 1, &[top]);
    d.c.commit(surface);
    d.read();
    let ack = d.log.iter().rfind(|m| (m.id, m.op) == (xdg, 0)).unwrap();
    d.c.send(xdg, 4, &ack.body);
    d.c.send(top, SET_APP_ID, &string("toast"));
    let ptr = *d.s.surfaces().last().unwrap();
    let win = Win {
        surface,
        xdg,
        top,
        ptr,
    };
    d.paint(&win, 100, 60);
    d.step();
    assert!(d.shell().is_floating(ptr));
    // a name changed later doesn't move the window.
    d.c.send(top, SET_APP_ID, &string("x"));
    d.read();
    d.step();
    assert!(d.shell().is_floating(ptr));
}

#[test]
fn unfocused_floating_window_opens_in_its_corner() {
    let mut d = ruled(1.0, TOAST);
    let a = d.app("a", 640, 360);
    let toast = d.app("toast", 100, 60);
    assert_eq!(d.rect(&toast), [530.0, 280.0, 100.0, 60.0]);
    assert_eq!(d.focus(), a.ptr);
    assert_eq!(d.order(), [a.ptr, toast.ptr]);
    d.close(&toast);
    assert_eq!(d.focus(), a.ptr);
}

/// when an area has no columns at all, focus falls to the top-most floating window; a silently opened one
/// must not take it.
#[test]
fn unfocused_window_does_not_take_focus_from_a_floating_one() {
    let mut d = ruled(1.0, TOAST);
    let first = d.app("toast", 100, 60);
    assert_eq!(d.focus(), first.ptr, "a single window has focus");
    d.act(Action::SwitchFocusFloating);
    let second = d.app("toast", 100, 60);
    assert_eq!(d.focus(), first.ptr);
    d.close(&second);
    assert_eq!(d.focus(), first.ptr);
}

#[test]
fn unfocused_column_leaves_the_view_alone() {
    let rules = r#"window-rule { match app-id="quiet"; open-focused false; }"#;
    let mut d = ruled(1.0, rules);
    let a = d.app("a", 640, 360);
    let quiet = d.app("quiet", 640, 360);
    assert_eq!(d.focus(), a.ptr);
    assert_eq!(d.order(), [a.ptr]);
    assert_eq!(d.rect(&a)[0], 0.0);
    d.act(Action::FocusColumnRight);
    assert_eq!(d.focus(), quiet.ptr);
    // also while the floating window has focus.
    let dialog = d.dialog(&quiet, 100, 60);
    d.app("quiet", 640, 360);
    assert_eq!(d.focus(), dialog.ptr);
}

#[test]
fn focused_dialog_brings_its_workspace() {
    let rules = r#"window-rule { match app-id="loud"; open-focused true; }"#;
    let mut d = ruled(1.0, rules);
    let a = d.app("a", 640, 360);
    d.act(Action::FocusWorkspaceDown);
    let parent = a.top;
    let dialog = d.open(100, 60, |c, top| {
        c.send(top, SET_APP_ID, &string("loud"));
        c.send(top, SET_PARENT, &[parent]);
    });
    assert_eq!(d.shell().workspace(), 0);
    assert_eq!(d.focus(), dialog.ptr);
}

#[test]
fn rule_gives_the_width() {
    let rules = r#"
window-rule { match app-id="column"; default-column-width { fixed 200; }; }
window-rule { match app-id="half"; default-column-width { proportion 0.5; }; }
window-rule { match app-id="own"; default-column-width {}; }
window-rule { match app-id="float"; default-column-width { fixed 300; }; open-floating true; }
"#;
    let mut d = ruled(1.0, rules);
    let w = d.app("column", 200, 360);
    assert_eq!((d.first_size(&w), d.rect(&w)[2]), (vec![200, 360], 200.0));
    let w = d.app("half", 320, 360);
    assert_eq!((d.first_size(&w), d.rect(&w)[2]), (vec![320, 360], 320.0));
    let w = d.app("own", 150, 360);
    assert_eq!((d.first_size(&w), d.rect(&w)[2]), (vec![0, 360], 150.0));
    assert_eq!(d.size(&w)[..2], [150, 360]);
    // a floater's height is its own.
    let w = d.app("float", 300, 90);
    assert_eq!(d.first_size(&w), [300, 0]);
    assert_eq!(d.size(&w)[..2], [300, 0]);
    assert_eq!(d.rect(&w), [170.0, 135.0, 300.0, 90.0]);
    d.act(Action::ToggleFloating);
    assert_eq!(d.size(&w)[..2], [300, 360]);
}

#[test]
fn floating_positions() {
    for (to, at) in [
        ("top-left", [10.0, 20.0]),
        ("top", [280.0, 20.0]),
        ("top-right", [530.0, 20.0]),
        ("left", [10.0, 170.0]),
        ("right", [530.0, 170.0]),
        ("bottom-left", [10.0, 280.0]),
        ("bottom", [280.0, 280.0]),
        ("bottom-right", [530.0, 280.0]),
    ] {
        let rules = format!(
            "window-rule {{ open-floating true; \
             default-floating-position x=10 y=20 relative-to=\"{to}\"; }}"
        );
        let mut d = ruled(1.0, &rules);
        let w = d.app("a", 100, 60);
        assert_eq!(d.rect(&w)[..2], at, "{to}");
    }
}

/// a game: the rule floats it, it asks for fullscreen itself; on exit it returns to the floating layer.
#[test]
fn ruled_floating_window_may_start_fullscreen() {
    let rules = r#"
window-rule { open-floating true; }
window-rule { match app-id="quiet"; open-focused false; }
"#;
    let mut d = ruled(1.0, rules);
    let fullscreen = |id: &'static str| {
        move |c: &mut RawClient, top: u32| {
            c.send(top, SET_APP_ID, &string(id));
            c.send(top, SET_FULLSCREEN, &[0]);
        }
    };
    let game = d.open(640, 360, fullscreen("game"));
    assert!(!d.shell().is_floating(game.ptr));
    assert_eq!(d.rect(&game), [0.0, 0.0, 640.0, 360.0]);
    let quiet = d.open(640, 360, fullscreen("quiet"));
    assert!(!d.shell().is_floating(quiet.ptr));
    assert_eq!((d.focus(), d.order()), (game.ptr, vec![game.ptr]));
    d.c.send(game.top, UNSET_FULLSCREEN, &[]);
    d.read();
    d.step();
    assert!(d.shell().is_floating(game.ptr));
}

/// the rule gives only the width; the resize starts from the window's own height.
#[test]
fn ruled_width_resizes_from_the_real_size() {
    const ALT: u32 = 56;
    const BTN_RIGHT: u32 = 0x111;
    let rules = "window-rule { open-floating true; default-column-width { fixed 300; }; }";
    let mut d = ruled(1.0, rules);
    let w = d.app("a", 300, 90);
    d.s.with_seat(|seat, s| seat.motion(s, 460.0, 220.0, 1)); // bottom right corner
    d.s.input_key(ALT, true, 1);
    d.s.with_seat(|seat, s| {
        seat.button(s, BTN_RIGHT, true, 1);
        let by = Relative {
            dx: 20.0,
            dy: 10.0,
            ..Relative::default()
        };
        seat.travel(s, by);
        seat.button(s, BTN_RIGHT, false, 1);
    });
    d.s.input_key(ALT, false, 1);
    d.step();
    assert_eq!(d.size(&w)[..2], [320, 100]);
}
