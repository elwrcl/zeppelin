//! map (`toggle-overview`) and trail (`next-window`).

mod common;

use common::*;
use zeppelin::backend::{Mode, OutputInfo};
use zeppelin::binds::{Binds, MainMod};
use zeppelin::compose;
use zeppelin::config::{Action, Config};
use zeppelin::seat::{Relative, Scroll, Seat};
use zeppelin::server::Server;
use zeppelin::shell::{Shell, What};

const LEFT: u32 = 0x110;
const MIDDLE: u32 = 0x112;
const SUPER: u32 = 125;
const ALT: u32 = 56;
const SHIFT: u32 = 42;
const TAB: u32 = 15;
const ESC: u32 = 1;
const ENTER: u32 = 28;
const BACKSPACE: u32 = 14;
const LEFT_ARROW: u32 = 105;
const DOWN_ARROW: u32 = 108;

type Ptr = *mut zeppelin::abi::Surface;

struct Win {
    ptr: Ptr,
    ids: [u32; 3],
}

struct Desk {
    s: Box<Server>,
    c: RawClient,
    ids: Ids,
    pool: u32,
    _shm: Shm,
    now: u64,
    keyboard: u32,
    pointer: u32,
    wins: Vec<Win>,
    log: Vec<Msg>,
}

fn output(name: &str) -> OutputInfo {
    let mode = Mode {
        width: 1000,
        height: 600,
        mhz: 60_000,
    };
    OutputInfo {
        name: name.into(),
        mode,
        modes: vec![mode],
        ..OutputInfo::default()
    }
}

/// screens side by side, half-screen columns.
fn desk_with(outputs: usize, extra: &str) -> Desk {
    let (mut s, mut c) = pair();
    let text = format!(
        "layout {{ gaps 0; struts {{ left 0; right 0; top 0; bottom 0; }}; \
         default-column-width {{ proportion 0.5; }}; }}\n\
         input {{ focus-follows-mouse; }}\n{extra}"
    );
    let (config, warnings) = Config::parse(&text).unwrap();
    assert_eq!(warnings, [""; 0]);
    s.shell = Some(Box::new(Shell::new(&config, 0)));
    s.seat = Some(Box::new(Seat::new(&config.input).unwrap()));
    s.binds = Some(Binds::new(&mut s).unwrap());
    s.configure(&config, MainMod::Super);
    s.set_outputs(&[output("A-1"), output("B-1")][..outputs]);
    let ids = c.bind_all();
    let shm = Shm::new(1 << 16);
    let pool = c.pool(&ids, &shm);
    let seat = c.bind(ids.registry, 5, "wl_seat", 5);
    let (pointer, keyboard) = (c.id(), c.id());
    c.send(seat, 0, &[pointer]);
    c.send(seat, 1, &[keyboard]);
    let mut d = Desk {
        s,
        c,
        ids,
        pool,
        _shm: shm,
        now: 0,
        keyboard,
        pointer,
        wins: Vec::new(),
        log: Vec::new(),
    };
    d.step();
    d
}

fn desk(outputs: usize) -> Desk {
    desk_with(outputs, "binds {\n Mod+Tab { toggle-overview; }\n}")
}

impl Desk {
    fn read(&mut self) {
        settle(&mut self.s);
        let msgs = self.c.recv();
        assert_eq!(error_of(&msgs), None);
        for m in &msgs {
            if self.wins.iter().any(|w| (m.id, m.op) == (w.ids[1], 0)) {
                self.c.send(m.id, 4, &m.body);
            }
        }
        self.log.extend(msgs);
        settle(&mut self.s);
    }

    fn turn(&mut self, ms: u64) {
        self.now += ms * 1_000_000;
        self.s.advance(self.now);
    }

    /// finishes all animations.
    fn step(&mut self) {
        self.read();
        self.turn(3000);
        self.turn(3000);
        self.read();
    }

    fn open_as(&mut self, title: &str, parent: Option<Ptr>) -> Ptr {
        let surface = self.c.surface(&self.ids);
        let (xdg, top) = (self.c.id(), self.c.id());
        self.c.send(self.ids.wm_base, 2, &[xdg, surface]);
        self.c.send(xdg, 1, &[top]);
        if let Some(p) = parent {
            let p = self.wins.iter().find(|w| w.ptr == p).unwrap().ids[0];
            self.c.send(top, 1, &[p]);
        }
        self.c.send(top, 2, &string(title));
        self.c.commit(surface);
        settle(&mut self.s);
        let ptr = *self.s.surfaces().last().unwrap();
        self.wins.push(Win {
            ptr,
            ids: [top, xdg, surface],
        });
        self.read();
        let b = self.c.buffer(self.pool, 0, 120, 80, 1);
        self.c.attach(surface, b);
        self.c.commit(surface);
        self.step();
        ptr
    }

    fn open(&mut self) -> Ptr {
        self.open_as("", None)
    }

    fn close(&mut self, ptr: Ptr) {
        let at = self.wins.iter().position(|w| w.ptr == ptr).unwrap();
        for id in self.wins.remove(at).ids {
            self.c.send(id, 0, &[]);
        }
        self.step();
    }

    fn shell(&self) -> &Shell {
        self.s.shell.as_ref().unwrap()
    }

    fn active(&self) -> Ptr {
        self.shell().active_window().unwrap()
    }

    fn at(&self, w: Ptr) -> Option<(f64, f64)> {
        self.shell().position_of(w)
    }

    fn act(&mut self, a: Action) {
        assert!(self.s.act(&a));
        self.step();
    }

    fn key(&mut self, code: u32, down: bool) {
        self.s.input_key(code, down, 1);
        self.read();
    }

    fn tap(&mut self, code: u32) {
        self.key(code, true);
        self.key(code, false);
    }

    fn mod_tab(&mut self) {
        self.key(SUPER, true);
        self.tap(TAB);
        self.key(SUPER, false);
        self.step();
    }

    fn alt_tab(&mut self, times: usize) {
        self.key(ALT, true);
        (0..times).for_each(|_| self.tap(TAB));
        self.key(ALT, false);
        self.step();
    }

    fn mouse(&mut self, x: f64, y: f64) {
        self.s.with_seat(|seat, s| seat.motion(s, x, y, 1));
        self.read();
    }

    fn cursor(&self) -> (f64, f64) {
        self.s.seat.as_ref().unwrap().position().unwrap()
    }

    fn push(&mut self, dx: f64, dy: f64) {
        for i in 0..10u64 {
            let d = Relative {
                dx: dx / 10.0,
                dy: dy / 10.0,
                time_us: self.now / 1000 + i * 1000,
                ..Relative::default()
            };
            self.s.with_seat(|seat, s| seat.travel(s, d));
        }
        self.read();
    }

    fn button(&mut self, b: u32, down: bool) {
        self.s.with_seat(|seat, s| seat.button(s, b, down, 1));
        self.read();
    }

    fn click(&mut self, (x, y): (f64, f64)) {
        self.mouse(x, y);
        self.button(LEFT, true);
        self.button(LEFT, false);
    }

    fn wheel(&mut self, steps: i32) {
        let scroll = Scroll {
            vertical: steps as f64 * 15.0,
            steps_y: steps,
            ..Scroll::default()
        };
        self.s.input_scroll(scroll, 1);
        self.step();
    }

    fn is_open(&self) -> bool {
        self.shell().is_map_open()
    }

    /// the window's place on the map's screen, on the common plane.
    fn spot(&self, w: Ptr) -> [f64; 4] {
        self.shell().spot_on_map(w).expect("haritada")
    }

    fn middle(&self, w: Ptr) -> (f64, f64) {
        let [x, y, w, h] = self.spot(w);
        (x + w / 2.0, y + h / 2.0)
    }

    /// holds the window on the map and drops it at the given point.
    fn carry(&mut self, w: Ptr, to: (f64, f64)) {
        let from = self.middle(w);
        self.mouse(from.0, from.1);
        self.button(LEFT, true);
        self.mouse((from.0 + to.0) / 2.0, (from.1 + to.1) / 2.0);
        self.mouse(to.0, to.1);
        self.turn(16);
        self.mouse(to.0, to.1);
        self.button(LEFT, false);
        self.step();
    }

    fn keys_seen(&self, code: u32) -> usize {
        let key = |m: &&Msg| (m.id, m.op) == (self.keyboard, 3) && m.body[2] == code;
        self.log.iter().filter(key).count()
    }
}

// ---- harita ----

#[test]
fn map_shows_every_window_in_its_place() {
    let mut d = desk(2);
    let (a, b, c) = (d.open(), d.open(), d.open()); // a stayed on the left
    d.act(Action::FocusWorkspaceDown);
    let below = d.open();
    d.mouse(1500.0, 300.0);
    let other = d.open();
    d.mouse(500.0, 300.0);
    d.mod_tab();
    assert!(d.is_open());
    let s = [a, b, c, below, other].map(|w| d.spot(w));
    for r in s {
        let inside = r[0] >= 0.0 && r[1] >= 0.0 && r[0] + r[2] <= 1000.0 && r[1] + r[3] <= 600.0;
        assert!(inside && r[2] > 40.0, "{r:?}");
    }
    assert!(
        s[0][0] < s[1][0] && s[1][0] < s[2][0],
        "column order: {s:?}"
    );
    assert!((s[0][0] + s[0][2] - s[1][0]).abs() < 0.01, "adjacent");
    assert!(s[3][1] > s[0][1] + s[0][3] - 0.01, "alttaki alan altta");
    assert!(s[4][0] > s[2][0] + s[2][2], "the other screen is on the right, with a gap");
    // the other screen stays as it is.
    let ids: Vec<_> = d.shell().outputs().iter().map(|s| s.id).collect();
    let there = d.shell().scene_of(ids[1]);
    let mine = there
        .iter()
        .find(|p| p.what == What::Window(other))
        .unwrap();
    assert_eq!((mine.rect, mine.scale), ([0.0, 0.0, 500.0, 600.0], 1.0));
    d.mod_tab();
    assert!(!d.is_open());
    assert_eq!(d.active(), below);
    assert!(!d.s.is_animating());
}

#[test]
fn opening_and_closing_do_not_jump() {
    let mut d = desk(1);
    let (a, b) = (d.open(), d.open());
    let id = d.shell().outputs()[0].id;
    let window = |d: &Desk, w| {
        let all = d.shell().scene_of(id);
        let p = *all.iter().find(|p| p.what == What::Window(w)).unwrap();
        let [x, y, w, h] = p.rect;
        let (mx, my) = (x + w / 2.0, y + h / 2.0);
        [mx - w * p.scale / 2.0, my - h * p.scale / 2.0, w * p.scale]
    };
    let before = [window(&d, a), window(&d, b)];
    assert!(d.s.act(&Action::ToggleOverview));
    for (now, then) in [window(&d, a), window(&d, b)].iter().zip(before) {
        assert!(now.iter().zip(then).all(|(a, b)| (a - b).abs() < 0.01));
    }
    let mut last = window(&d, a)[2];
    while d.s.is_animating() {
        d.turn(16);
        let w = window(&d, a)[2];
        assert!(w <= last + 0.01 && last - w < 120.0, "{last} -> {w}");
        last = w;
    }
    assert!(last < 400.0);
    d.s.act(&Action::ToggleOverview);
    while d.s.is_animating() {
        d.turn(16);
        let w = window(&d, a)[2];
        assert!(w >= last - 0.01 && w - last < 120.0, "{last} -> {w}");
        last = w;
    }
    assert_eq!([window(&d, a), window(&d, b)], before);
}

#[test]
fn clicking_flies_in_and_keeps_the_window_under_the_cursor() {
    let mut d = desk(1);
    let a = d.open();
    d.act(Action::FocusWorkspaceDown);
    let (b, c) = (d.open(), d.open());
    d.mod_tab();
    let at = d.middle(a);
    d.click(at);
    assert!(!d.is_open());
    // the keyboard is in the new window without waiting for a frame.
    assert_eq!(d.s.seat.as_ref().unwrap().keyboard_focus(), Some(a));
    d.step();
    assert_eq!((d.active(), d.at(a)), (a, Some((0.0, 0.0))));
    let (x, y) = d.cursor();
    assert!((0.0..500.0).contains(&x), "cursor is on the window: {x}");
    d.mouse(x + 1.0, y);
    assert_eq!(d.active(), a);
    let _ = (b, c);
}

#[test]
fn clicks_and_motion_do_not_reach_the_windows() {
    let mut d = desk(1);
    let (a, b) = (d.open(), d.open());
    d.mouse(100.0, 100.0);
    d.mod_tab();
    d.log.clear();
    let at = d.middle(b);
    d.mouse(at.0, at.1);
    d.mouse(at.0 + 2.0, at.1);
    d.button(LEFT, true);
    let mine = |m: &&Msg| m.id == d.pointer && m.op != 1 && m.op != 5;
    assert_eq!(d.log.iter().filter(mine).count(), 0);
    d.button(LEFT, false);
    d.step();
    assert_eq!(d.active(), b);
    let _ = a;
}

#[test]
fn clicking_an_empty_workspace_goes_there() {
    let mut d = desk(1);
    let a = d.open();
    d.mod_tab();
    // the last area is always empty: right below the first.
    let [x, y, _, h] = d.spot(a);
    d.click((x + 20.0, y + h * 1.6));
    d.step();
    assert!(!d.is_open());
    assert_eq!(d.shell().workspace(), 1);
}

#[test]
fn dragging_the_background_pans_without_limit() {
    let mut d = desk(1);
    let a = d.open();
    d.mod_tab();
    let before = d.spot(a);
    d.mouse(990.0, 590.0);
    d.button(MIDDLE, true);
    d.push(4000.0, 100.0);
    d.button(MIDDLE, false);
    let after = d.spot(a);
    assert!((after[0] - before[0] - 4000.0).abs() < 0.5, "{after:?}");
    assert!((after[1] - before[1] - 100.0).abs() < 0.5);
    assert_eq!(d.cursor(), (990.0, 590.0), "cursor stays in place");
    assert!(d.is_open());
}

#[test]
fn wheel_zooms_towards_the_cursor() {
    let mut d = desk(1);
    let (a, _) = (d.open(), d.open());
    d.mod_tab();
    let at = d.middle(a);
    d.mouse(at.0, at.1);
    let before = d.spot(a);
    d.wheel(-1);
    let after = d.spot(a);
    assert!(after[2] > before[2] * 1.1);
    let middle = d.middle(a);
    assert!((middle.0 - at.0).abs() < 0.01 && (middle.1 - at.1).abs() < 0.01);
    d.wheel(-50);
    assert!(d.spot(a)[2] <= 500.01, "does not zoom in beyond the real size");
    d.wheel(100);
    assert!(d.spot(a)[2] > 10.0, "does not zoom out so far it disappears");
}

#[test]
fn arrows_choose_and_enter_goes() {
    let mut d = desk(1);
    let (a, b) = (d.open(), d.open());
    d.act(Action::FocusWorkspaceDown);
    let c = d.open();
    d.act(Action::FocusWorkspaceUp);
    assert_eq!(d.active(), b);
    d.mod_tab();
    assert_eq!(d.shell().map_selection(), Some(b));
    d.tap(LEFT_ARROW);
    assert_eq!(d.shell().map_selection(), Some(a));
    d.tap(LEFT_ARROW);
    assert_eq!(d.shell().map_selection(), Some(a), "nothing else on the left");
    d.tap(DOWN_ARROW);
    assert_eq!(d.shell().map_selection(), Some(c));
    assert_eq!(d.active(), b, "focus does not change until Enter");
    d.tap(ENTER);
    d.step();
    assert_eq!((d.active(), d.is_open()), (c, false));
    // Esc returns to the old place.
    d.mod_tab();
    d.tap(LEFT_ARROW);
    d.tap(ESC);
    d.step();
    assert_eq!((d.active(), d.is_open()), (c, false));
}

#[test]
fn typing_finds_a_window() {
    let mut d = desk(1);
    let disc = d.open_as("Discord - genel", None);
    let term = d.open_as("ghostty", None);
    d.mod_tab();
    d.log.clear();
    for code in [32, 23, 31] {
        d.tap(code); // d i s
    }
    let q = d.shell().map_query().to_owned();
    assert!(q == "dis" || q == "dıs", "{q}");
    let faded = |d: &Desk, w| {
        let id = d.shell().outputs()[0].id;
        let all = d.shell().scene_of(id);
        let p = all.iter().find(|p| p.what == What::Window(w)).unwrap();
        p.alpha < 0.5
    };
    assert!(faded(&d, term) && !faded(&d, disc));
    assert_eq!(d.shell().map_selection(), Some(disc));
    d.tap(BACKSPACE);
    assert_eq!(d.shell().map_query().chars().count(), 2);
    d.tap(ENTER);
    d.step();
    assert_eq!(d.active(), disc);
    assert_eq!(d.keys_seen(32), 0, "does not go to the typed-into window");
}

#[test]
fn enter_without_a_match_stays() {
    let mut d = desk(1);
    let a = d.open_as("ghostty", None);
    d.mod_tab();
    d.tap(45); // x
    assert_eq!(d.shell().map_selection(), None);
    d.tap(ENTER);
    assert!(d.is_open());
    d.tap(BACKSPACE);
    assert_eq!(d.shell().map_selection(), Some(a));
}

#[test]
fn the_other_output_keeps_its_keys() {
    let mut d = desk(2);
    let _a = d.open();
    d.mouse(1500.0, 300.0);
    let b = d.open();
    d.mouse(500.0, 300.0);
    d.mod_tab();
    assert!(d.is_open());
    d.mouse(1200.0, 300.0);
    d.log.clear();
    d.tap(30);
    assert_eq!(d.keys_seen(30), 2);
    assert_eq!(d.shell().map_query(), "");
    assert!(d.is_open());
    // pressing there moves the map there.
    d.mod_tab();
    assert!(d.is_open());
    let [x, ..] = d.spot(b);
    assert!(x >= 1000.0);
}

#[test]
fn windows_only_on_the_map_get_fewer_frames() {
    let mut d = desk(1);
    let hidden = d.open();
    d.act(Action::FocusWorkspaceDown);
    let shown = d.open();
    d.mod_tab();
    let ask = |d: &mut Desk, w: Ptr| {
        let surface = d.wins.iter().find(|x| x.ptr == w).unwrap().ids[2];
        let id = d.c.id();
        d.c.send(surface, 3, &[id]);
        d.c.commit(surface);
        settle(&mut d.s);
        id
    };
    let mut got = [0, 0];
    let mut waiting = [ask(&mut d, hidden), ask(&mut d, shown)];
    let start = std::time::Instant::now();
    while start.elapsed().as_millis() < 400 {
        compose::frame_shown(&mut d.s, 1);
        settle(&mut d.s);
        let msgs = d.c.recv();
        for (i, w) in [hidden, shown].into_iter().enumerate() {
            if msgs.iter().any(|m| (m.id, m.op) == (waiting[i], 0)) {
                got[i] += 1;
                waiting[i] = ask(&mut d, w);
            }
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert!((4..=10).contains(&got[0]), "seyrek: {got:?}");
    assert!(got[1] >= 25, "{got:?}");
}

#[test]
fn map_closes_with_the_outputs() {
    let mut d = desk(2);
    d.open();
    d.mod_tab();
    d.s.set_outputs(&[output("B-1")]);
    d.step();
    assert!(!d.is_open());
}

#[test]
fn closing_the_chosen_window_is_safe() {
    let mut d = desk(1);
    let (a, b) = (d.open(), d.open());
    d.mod_tab();
    d.close(b);
    assert_ne!(d.shell().map_selection(), Some(b));
    d.tap(ENTER);
    d.step();
    assert_eq!(d.active(), a);
}

#[test]
fn black_behind_a_fullscreen_window_shrinks_with_it() {
    let mut d = desk(1);
    let game = d.open();
    d.act(Action::FullscreenWindow);
    d.mod_tab();
    let id = d.shell().outputs()[0].id;
    let scene = d.shell().scene_of(id);
    let black = scene.iter().find(|p| matches!(p.what, What::Black(_)));
    let black = black.expect("siyah zemin");
    let spot = d.spot(game);
    assert!(spot[2] < 900.0);
    // `compose` draws black to `rect` without looking at `scale`.
    let near = black
        .rect
        .iter()
        .zip(spot)
        .all(|(a, b)| (a - b).abs() < 0.01);
    assert!(near && black.scale == 1.0, "{black:?} {spot:?}");
}

// ---- moving ----

#[test]
fn carrying_reorders_columns() {
    let mut d = desk(1);
    let (a, b, c) = (d.open(), d.open(), d.open());
    d.mod_tab();
    let [x, y, _, h] = d.spot(a);
    d.carry(c, (x + 2.0, y + h / 2.0)); // a's left edge
    assert!(d.is_open());
    let s = [c, a, b].map(|w| d.spot(w)[0]);
    assert!(s[0] < s[1] && s[1] < s[2], "{s:?}");
}

#[test]
fn carrying_into_a_column_stacks() {
    let mut d = desk(1);
    let (a, b) = (d.open(), d.open());
    d.mod_tab();
    let [x, y, w, h] = d.spot(a);
    d.carry(b, (x + w / 2.0, y + h * 0.9));
    let (top, low) = (d.spot(a), d.spot(b));
    assert!((top[0] - low[0]).abs() < 0.01 && low[1] > top[1] + 1.0);
}

#[test]
fn carrying_moves_between_workspaces_and_outputs() {
    let mut d = desk(2);
    let (a, b) = (d.open(), d.open());
    d.mouse(1500.0, 300.0);
    let other = d.open();
    d.mouse(500.0, 300.0);
    d.mod_tab();
    let [x, y, _, h] = d.spot(a);
    d.carry(b, (x + 5.0, y + h * 1.6)); // onto an empty area
    assert!(d.spot(b)[1] > d.spot(a)[1] + 1.0);
    let [x, y, w, h] = d.spot(other);
    d.carry(b, (x + w - 1.0, y + h / 2.0));
    d.tap(ESC);
    d.step();
    let id = d.shell().outputs()[1].id;
    assert_eq!(d.shell().output_of(b), Some(id));
    assert_eq!(d.at(b), Some((1500.0, 0.0)));
    assert_eq!(d.at(a), Some((0.0, 0.0)));
}

#[test]
fn floating_windows_are_carried_too() {
    let mut d = desk(1);
    let a = d.open();
    let f = d.open_as("", Some(a));
    d.act(Action::FocusWorkspaceDown);
    let b = d.open();
    d.mod_tab();
    let to = d.middle(b);
    d.carry(f, to);
    d.tap(ESC);
    d.step();
    assert!(d.shell().is_floating(f));
    assert_eq!(d.shell().workspace(), 1);
    let (x, y) = d.at(f).unwrap();
    assert!(
        (x - 190.0).abs() < 3.0 && (y - 260.0).abs() < 3.0,
        "{x} {y}"
    );
}

#[test]
fn window_closed_while_carried() {
    let mut d = desk(1);
    let (a, b) = (d.open(), d.open());
    d.mod_tab();
    let from = d.middle(b);
    d.mouse(from.0, from.1);
    d.button(LEFT, true);
    d.mouse(from.0 - 60.0, from.1);
    d.close(b);
    d.button(LEFT, false);
    d.step();
    assert!(d.is_open());
    d.tap(ESC);
    d.step();
    assert_eq!((d.active(), d.at(a)), (a, Some((0.0, 0.0))));
}

#[test]
fn toggling_while_carrying_drops_the_window() {
    let mut d = desk(1);
    let (a, b) = (d.open(), d.open());
    d.mod_tab();
    let from = d.middle(b);
    d.mouse(from.0, from.1);
    d.button(LEFT, true);
    d.mouse(from.0 + 60.0, from.1);
    d.mod_tab();
    d.button(LEFT, false);
    d.step();
    assert!(!d.is_open() && !d.shell().is_floating(b));
    assert_eq!(d.at(a), Some((0.0, 0.0)));
}

// ---- iz ----

#[test]
fn quick_alt_tab_goes_back_and_forth() {
    let mut d = desk(1);
    let (_, b, c) = (d.open(), d.open(), d.open());
    d.key(ALT, true);
    d.tap(TAB);
    d.turn(16);
    d.turn(100);
    assert!(!d.is_open(), "not visible at once");
    d.key(ALT, false);
    // the next keys go to the new window without waiting for a frame.
    assert_eq!(d.active(), b);
    assert_eq!(d.s.seat.as_ref().unwrap().keyboard_focus(), Some(b));
    assert!(!d.is_open());
    d.step();
    d.alt_tab(1);
    assert_eq!(d.active(), c);
}

#[test]
fn holding_alt_shows_the_trail_and_cycles() {
    let mut d = desk(1);
    let (a, b, c) = (d.open(), d.open(), d.open());
    d.alt_tab(2);
    assert_eq!(d.active(), a);
    d.alt_tab(2);
    assert_eq!(d.active(), b, "the order is now a, c, b");
    d.alt_tab(3);
    assert_eq!(d.active(), b, "back to the start");
    d.key(ALT, true);
    d.tap(TAB);
    d.turn(16);
    d.turn(200);
    assert!(d.is_open());
    assert_eq!(d.shell().trail(), Some((vec![b, a, c], 1)));
    d.step();
    let id = d.shell().outputs()[0].id;
    let lines = d.shell().scene_of(id);
    let lines = lines.iter().filter(|p| matches!(p.what, What::Label(_)));
    assert!(lines.count() >= 3, "numaralar");
    d.key(ALT, false);
    assert_eq!(d.active(), a);
    d.step();
    assert!(!d.is_open());
}

#[test]
fn shift_digits_and_escape() {
    let mut d = desk(1);
    let (a, b, c) = (d.open(), d.open(), d.open());
    d.key(ALT, true);
    d.key(SHIFT, true);
    d.tap(TAB);
    d.key(SHIFT, false);
    d.key(ALT, false);
    d.step();
    assert_eq!(d.active(), a, "en eski");
    // the order a, c, b: 3 is directly b.
    d.key(ALT, true);
    d.tap(TAB);
    d.tap(4);
    d.key(ALT, false);
    d.step();
    assert_eq!(d.active(), b);
    d.key(ALT, true);
    d.tap(TAB);
    d.tap(ESC);
    d.key(ALT, false);
    d.step();
    assert_eq!(d.active(), b);
    assert_eq!(d.s.seat.as_ref().unwrap().keyboard_focus(), Some(b));
    let _ = c;
}

#[test]
fn trail_reaches_other_workspaces_and_outputs() {
    let mut d = desk(2);
    d.mouse(500.0, 300.0);
    let a = d.open();
    d.mouse(1500.0, 300.0);
    let b = d.open();
    d.alt_tab(1);
    assert_eq!(d.active(), a);
    assert!(d.cursor().0 < 1000.0, "the cursor comes too");
    d.alt_tab(1);
    assert!(d.active() == b && d.cursor().0 >= 1000.0);
}

#[test]
fn closed_window_leaves_the_trail() {
    let mut d = desk(1);
    let (a, b, _) = (d.open(), d.open(), d.open());
    d.key(ALT, true);
    d.tap(TAB);
    d.close(b);
    d.key(ALT, false);
    d.step();
    assert_eq!(d.active(), a, "the one that replaces it is selected");
    // nothing happens when there are no windows.
    let mut d = desk(1);
    d.alt_tab(1);
    assert!(!d.is_open());
}

#[test]
fn the_old_window_never_sees_alt_released() {
    let mut d = desk(1);
    let (_, _) = (d.open(), d.open());
    d.log.clear();
    d.alt_tab(1);
    assert_eq!(d.keys_seen(TAB), 0);
    let alt = d.log.iter();
    let alt: Vec<_> = alt
        .filter(|m| (m.id, m.op) == (d.keyboard, 3) && m.body[2] == ALT)
        .map(|m| m.body[3])
        .collect();
    assert_eq!(alt, [1], "sees the press only, then focus goes");
}

#[test]
fn trail_can_be_turned_off_or_rebound() {
    let mut d = desk_with(1, "recent-windows { off; }");
    let (_, b) = (d.open(), d.open());
    d.alt_tab(1);
    assert_eq!(d.active(), b);
    let mut d = desk_with(1, "binds {\n Alt+Tab { focus-workspace-down; }\n}");
    d.open();
    d.alt_tab(1);
    assert_eq!(d.shell().workspace(), 1);
}

#[test]
fn locking_or_losing_input_ends_the_trail() {
    let mut d = desk(1);
    let (_, b) = (d.open(), d.open());
    d.key(ALT, true);
    d.tap(TAB);
    d.s.input_lost();
    d.s.with_seat(|seat, s| seat.focus_gained(s, &[]));
    d.step();
    assert_eq!((d.active(), d.shell().trail()), (b, None));
}

// ---- pikseller ----

/// the map's frame; if `ZP_SHOTS` is given it is also written to a file.
fn shoot(d: &mut Desk, gpu: &std::sync::Arc<zeppelin::vk::Gpu>, name: &str) -> Vec<u8> {
    use zeppelin::vk::offscreen::Offscreen;
    let id = d.shell().outputs()[0].id;
    let mut target = Offscreen::new(gpu, 1000, 600).unwrap();
    d.s.invalidate();
    let f = compose::frame_on(&mut d.s, gpu, id).unwrap();
    let out = target.render(&f.uploads, &f.foreign, &f.draws, compose::BACKGROUND);
    let out = out.unwrap();
    settle(&mut d.s);
    assert_eq!(gpu.validation_errors(), 0);
    if let Some(dir) = std::env::var_os("ZP_SHOTS") {
        let mut ppm = b"P6 1000 600 255\n".to_vec();
        ppm.extend(out.chunks(4).flat_map(|p| [p[2], p[1], p[0]]));
        std::fs::write(std::path::Path::new(&dir).join(name), ppm).unwrap();
    }
    out
}

#[test]
fn map_is_drawn_and_only_changes_are_redrawn() {
    use zeppelin::vk::{Gpu, GpuKind};
    for kind in [GpuKind::Hasvk, GpuKind::Llvmpipe] {
        let gpu = Gpu::new(kind, &[], true).unwrap();
        let mut d = desk(2);
        let px: Vec<u8> = (0..120 * 80)
            .flat_map(|i| match (i / 120 / 4 + i % 120 / 4) % 2 {
                0 => [240, 240, 240, 255],
                _ => [200, 90, 30, 255],
            })
            .collect();
        d._shm.write(0, &px);
        let wins: Vec<_> = (0..3).map(|i| d.open_as(&format!("w{i}"), None)).collect();
        d.act(Action::FocusWorkspaceDown);
        let low = d.open_as("alt", None);
        d.mouse(1500.0, 300.0);
        d.open_as("oteki", None);
        d.mouse(500.0, 300.0);
        d.mod_tab();
        let out = shoot(&mut d, &gpu, "map.ppm");
        for &w in wins.iter().chain([&low]) {
            let [x, y, ..] = d.spot(w);
            let at = (y as usize + 6) * 1000 + x as usize + 6;
            let p = &out[at * 4..at * 4 + 4];
            assert!(p[0].max(p[1]).max(p[2]) > 60, "{kind:?} {x} {y}: {p:?}");
        }
        // on a still map the damage is only the changed window.
        let id = d.shell().outputs()[0].id;
        compose::frame_on(&mut d.s, &gpu, id).unwrap();
        let still = compose::frame_on(&mut d.s, &gpu, id).unwrap();
        assert!(still.is_empty(), "{:?}", still.damage);
        let surface = d.wins[0].ids[2];
        d.c.damage_buffer(surface, 0, 0, 120, 80);
        let b = d.c.buffer(d.pool, 0, 120, 80, 1);
        d.c.attach(surface, b);
        d.c.commit(surface);
        settle(&mut d.s);
        let f = compose::frame_on(&mut d.s, &gpu, id).unwrap();
        let r = f.damage;
        let [x, y, w, h] = d.spot(wins[0]);
        assert!(!f.is_empty());
        assert!(r.x1 as f64 >= x - 3.0 && r.y1 as f64 >= y - 3.0, "{r:?}");
        assert!(
            r.x2 as f64 <= x + w + 3.0 && r.y2 as f64 <= y + h + 3.0,
            "{r:?}"
        );
        d.tap(ESC);
        d.step();
        d.key(ALT, true);
        d.tap(TAB);
        d.turn(16);
        d.turn(200);
        d.step();
        shoot(&mut d, &gpu, "trail.ppm");
        d.key(ALT, false);
        d.step();
    }
}

// ---- odak ----

#[test]
fn a_nudge_does_not_take_the_focus_back() {
    let mut d = desk(1);
    let (a, b) = (d.open(), d.open());
    d.mouse(700.0, 300.0);
    d.mouse(100.0, 300.0);
    assert_eq!(d.active(), a, "moving to another window focuses it");
    d.alt_tab(1);
    assert_eq!(d.active(), b);
    d.mouse(103.0, 300.0);
    d.mouse(110.0, 305.0);
    assert_eq!(d.active(), b, "movement on the same window");
    d.mouse(700.0, 300.0);
    d.mouse(100.0, 300.0);
    assert_eq!(d.active(), a);
}

#[test]
fn fullscreen_opens_at_full_size_on_the_asked_output() {
    let mut d = desk(2);
    d.mouse(500.0, 300.0);
    let old = d.open();
    let second = d.c.bind(d.ids.registry, 1002, "wl_output", 1);
    let surface = d.c.surface(&d.ids);
    let (xdg, top) = (d.c.id(), d.c.id());
    d.c.send(d.ids.wm_base, 2, &[xdg, surface]);
    d.c.send(xdg, 1, &[top]);
    d.c.send(top, 11, &[second]);
    d.c.commit(surface);
    settle(&mut d.s);
    let ptr = *d.s.surfaces().last().unwrap();
    let msgs = d.c.recv();
    assert_eq!(error_of(&msgs), None);
    let first = msgs.iter().find(|m| (m.id, m.op) == (top, 0)).unwrap();
    assert_eq!(first.body[..2], [1000, 600], "ilk boy tam ekran");
    d.wins.push(Win {
        ptr,
        ids: [top, xdg, surface],
    });
    let serial = msgs.iter().rfind(|m| (m.id, m.op) == (xdg, 0)).unwrap();
    d.c.send(xdg, 4, &serial.body);
    let b = d.c.buffer(d.pool, 0, 120, 80, 1);
    d.c.attach(surface, b);
    d.c.commit(surface);
    d.step();
    let ids: Vec<_> = d.shell().outputs().iter().map(|s| s.id).collect();
    assert_eq!(d.shell().output_of(ptr), Some(ids[1]));
    assert_eq!(d.at(ptr), Some((1000.0, 0.0)));
    assert_eq!(d.active(), ptr);
    // even when open it moves to the other screen; if no screen is given it stays in place.
    let first = d.c.bind(d.ids.registry, 8, "wl_output", 1);
    d.c.send(top, 12, &[]);
    d.c.send(top, 11, &[first]);
    d.step();
    assert_eq!(d.shell().output_of(ptr), Some(ids[0]));
    d.c.send(top, 12, &[]);
    d.c.send(top, 11, &[0]);
    d.step();
    assert_eq!(d.shell().output_of(ptr), Some(ids[0]));
    assert_eq!(d.shell().output_of(old), Some(ids[0]));
}
