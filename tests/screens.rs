//! multiple screens: areas per screen, focus, moving, plugging and unplugging.

mod common;

use common::*;
use zeppelin::backend::{Mode, OutputInfo};
use zeppelin::config::{Action, Config};
use zeppelin::screens::{OutputId, Side};
use zeppelin::seat::{Relative, Seat};
use zeppelin::server::Server;
use zeppelin::shell::{Shell, What};

const HDMI: (&str, u32, u32) = ("HDMI-A-1", 1920, 1080);
const LVDS: (&str, u32, u32) = ("LVDS-1", 1366, 768);
/// the user's layout: HDMI on top.
const CONFIG: &str = r#"
layout { gaps 0; struts { left 0; right 0; top 0; bottom 0; }; default-column-width { proportion 1.0; }; }
output "HDMI-A-1" { position x=-277 y=-1080; }
output "LVDS-1" { position x=0 y=0; }
"#;

fn info((name, width, height): (&str, u32, u32)) -> OutputInfo {
    let mode = Mode {
        width,
        height,
        mhz: 60_000,
    };
    OutputInfo {
        name: name.into(),
        mode,
        modes: vec![mode],
        ..OutputInfo::default()
    }
}

type Ptr = *mut zeppelin::abi::Surface;

struct Desk {
    s: Box<Server>,
    c: RawClient,
    ids: Ids,
    pool: u32,
    _shm: Shm,
    now: u64,
    /// xdg_surface and toplevel.
    roles: Vec<(u32, u32, (i32, i32))>,
}

fn desk(outputs: &[(&str, u32, u32)]) -> Desk {
    let (mut s, mut c) = pair();
    let (config, warnings) = Config::parse(CONFIG).unwrap();
    assert_eq!(warnings, [""; 0]);
    s.shell = Some(Box::new(Shell::new(&config, 0)));
    s.seat = Some(Box::new(Seat::new(&config.input).unwrap()));
    let ids = c.bind_all();
    let shm = Shm::new(1 << 20);
    let pool = c.pool(&ids, &shm);
    settle(&mut s);
    let mut d = Desk {
        s,
        c,
        ids,
        pool,
        _shm: shm,
        now: 0,
        roles: Vec::new(),
    };
    d.plug(outputs);
    d
}

impl Desk {
    fn plug(&mut self, outputs: &[(&str, u32, u32)]) {
        let infos: Vec<_> = outputs.iter().map(|&o| info(o)).collect();
        self.s.set_outputs(&infos);
        self.turn();
    }

    fn turn(&mut self) {
        self.s.advance(self.now); // what opens and slides starts here, and ends at the next step
        self.now += 3_000_000_000;
        self.s.advance(self.now);
        settle(&mut self.s);
        let msgs = self.c.recv();
        assert_eq!(error_of(&msgs), None);
        for m in &msgs {
            for (xdg, top, size) in &mut self.roles {
                if (m.id, m.op) == (*top, 0) {
                    *size = (m.body[0] as i32, m.body[1] as i32);
                } else if (m.id, m.op) == (*xdg, 0) {
                    self.c.send(*xdg, 4, &m.body);
                }
            }
        }
        settle(&mut self.s);
    }

    /// opens a window. `parent`: which window's dialog it is.
    fn open_over(&mut self, parent: Option<usize>) -> Ptr {
        let surface = self.c.surface(&self.ids);
        let (xdg, top) = (self.c.id(), self.c.id());
        self.c.send(self.ids.wm_base, 2, &[xdg, surface]);
        self.c.send(xdg, 1, &[top]);
        if let Some(p) = parent {
            self.c.send(top, 1, &[self.roles[p].1]);
        }
        self.c.commit(surface);
        self.roles.push((xdg, top, (0, 0)));
        self.turn();
        let buffer = self.c.buffer(self.pool, 0, 200, 100, 1);
        self.c.attach(surface, buffer);
        self.c.commit(surface);
        settle(&mut self.s);
        self.turn();
        *self.s.surfaces().last().unwrap()
    }

    fn open(&mut self) -> Ptr {
        self.open_over(None)
    }

    fn act(&mut self, action: Action) {
        assert!(self.s.act(&action));
        self.turn();
    }

    fn shell(&self) -> &Shell {
        self.s.shell.as_ref().unwrap()
    }

    fn id(&self, name: &str) -> OutputId {
        let all = self.shell().outputs();
        all.iter().find(|s| s.info.name == name).unwrap().id
    }

    fn active(&self) -> &str {
        let id = self.shell().active_output().unwrap();
        &self.shell().screen(id).unwrap().info.name
    }

    fn seen(&self, name: &str) -> Vec<Ptr> {
        let all = self.shell().scene_of(self.id(name));
        let window = |w: What| match w {
            What::Window(s) => Some(s),
            _ => None,
        };
        all.iter().filter_map(|p| window(p.what)).collect()
    }

    fn mouse(&mut self, x: f64, y: f64) {
        self.s.with_seat(|seat, s| seat.motion(s, x, y, 1));
    }

    fn push(&mut self, dx: f64, dy: f64) -> (f64, f64) {
        let d = Relative {
            dx,
            dy,
            ..Relative::default()
        };
        self.s.with_seat(|seat, s| seat.travel(s, d));
        self.s.seat.as_ref().unwrap().position().unwrap()
    }
}

#[test]
fn window_opens_on_the_active_output() {
    let mut d = desk(&[HDMI, LVDS]);
    d.mouse(100.0, 100.0);
    assert_eq!(d.active(), "LVDS-1");
    let a = d.open();
    assert_eq!((d.seen("LVDS-1"), d.roles[0].2), (vec![a], (1366, 768)));
    d.mouse(100.0, -500.0);
    assert_eq!(d.active(), "HDMI-A-1");
    let b = d.open();
    assert_eq!((d.seen("HDMI-A-1"), d.roles[1].2), (vec![b], (1920, 1080)));
    assert_eq!(d.shell().position_of(b), Some((-277.0, -1080.0)));
    // a dialog opens beside its window even when the mouse is on another screen.
    let c = d.open_over(Some(0));
    assert_eq!(d.seen("LVDS-1"), [a, c]);
    // a window that gets focus by hovering also takes its screen.
    d.mouse(100.0, -500.0);
    assert_eq!(
        (d.active(), d.shell().active_window()),
        ("HDMI-A-1", Some(b))
    );
}

#[test]
fn workspaces_are_per_output() {
    let mut d = desk(&[HDMI, LVDS]);
    d.mouse(100.0, 100.0);
    let a = d.open();
    d.mouse(100.0, -500.0);
    let b = d.open();
    d.act(Action::FocusWorkspaceDown);
    assert_eq!((d.seen("HDMI-A-1"), d.seen("LVDS-1")), (vec![], vec![a]));
    let c = d.open();
    assert_eq!((d.shell().workspace(), d.shell().workspace_count()), (1, 3));
    d.act(Action::FocusWorkspace(1));
    assert_eq!((d.seen("HDMI-A-1"), d.shell().workspace()), (vec![b], 0));
    d.act(Action::MoveToWorkspace(2));
    assert_eq!(
        d.seen("HDMI-A-1").len(),
        2 - 1,
        "a single full-width column is visible"
    );
    assert!(!d.seen("HDMI-A-1").contains(&c));
    d.mouse(100.0, 100.0);
    assert_eq!((d.shell().workspace(), d.shell().workspace_count()), (0, 2));
}

#[test]
fn focus_and_move_between_monitors() {
    let mut d = desk(&[HDMI, LVDS]);
    d.mouse(100.0, 100.0);
    let a = d.open();
    d.act(Action::FocusMonitor(Side::Left));
    assert_eq!(d.active(), "LVDS-1", "o yanda ekran yok");
    d.act(Action::FocusMonitor(Side::Up));
    assert_eq!((d.active(), d.shell().active_window()), ("HDMI-A-1", None));
    let at = d.s.seat.as_ref().unwrap().position().unwrap();
    assert_eq!(
        d.shell().output_at(at.0, at.1),
        Some(d.id("HDMI-A-1")),
        "the cursor goes too"
    );
    d.act(Action::FocusMonitor(Side::Down));
    assert_eq!(d.shell().active_window(), Some(a));
    d.act(Action::MoveToMonitor(Side::Up));
    assert_eq!((d.active(), d.seen("HDMI-A-1")), ("HDMI-A-1", vec![a]));
    assert_eq!(d.roles[0].2, (1920, 1080));
    assert_eq!(d.seen("LVDS-1"), []);
}

#[test]
fn unplugged_output_hands_over_its_workspaces() {
    let mut d = desk(&[HDMI, LVDS]);
    d.mouse(100.0, 100.0);
    let a = d.open();
    d.mouse(100.0, -500.0);
    let b = d.open();
    d.act(Action::FocusWorkspaceDown);
    let c = d.open();
    d.plug(&[LVDS]);
    assert_eq!((d.active(), d.seen("LVDS-1")), ("LVDS-1", vec![a]));
    assert_eq!(d.shell().workspace_count(), 4, "a, b, c and the empty area");
    let at = d.s.seat.as_ref().unwrap().position().unwrap();
    assert!(
        d.shell().output_at(at.0, at.1).is_some(),
        "the cursor is on the remaining screen"
    );
    d.act(Action::FocusWorkspace(2));
    assert_eq!((d.seen("LVDS-1"), d.roles[1].2), (vec![b], (1366, 768)));
    d.act(Action::FocusWorkspace(3));
    assert_eq!(d.seen("LVDS-1"), [c]);
}

#[test]
fn replugged_output_gets_them_back() {
    let mut d = desk(&[HDMI, LVDS]);
    d.mouse(100.0, 100.0);
    let a = d.open();
    d.mouse(100.0, -500.0);
    let b = d.open();
    d.act(Action::FocusWorkspaceDown);
    let c = d.open();
    let old = d.id("HDMI-A-1");
    d.plug(&[LVDS]);
    d.act(Action::FocusWorkspace(2));
    let e = d.open(); // opened in the area being moved: it goes with it
    d.plug(&[HDMI, LVDS]);
    assert_ne!(d.id("HDMI-A-1"), old, "numbers are not reused");
    assert_eq!((d.seen("HDMI-A-1"), d.roles[2].2), (vec![c], (1920, 1080)));
    assert_eq!(d.seen("LVDS-1"), [a]);
    d.act(Action::FocusMonitor(Side::Up));
    assert_eq!((d.shell().workspace(), d.shell().workspace_count()), (1, 3));
    d.act(Action::FocusWorkspace(1));
    let seen = d.seen("HDMI-A-1");
    assert!(seen == [e] || seen == [b], "{seen:?}");
}

#[test]
fn no_output_keeps_every_window() {
    let mut d = desk(&[HDMI, LVDS]);
    d.mouse(100.0, 100.0);
    let a = d.open();
    d.mouse(100.0, -500.0);
    let b = d.open();
    let sizes = [d.roles[0].2, d.roles[1].2];
    d.plug(&[]);
    assert!(d.shell().outputs().is_empty() && d.shell().active_output().is_none());
    assert_eq!(d.shell().scene(), []);
    d.turn();
    let c = d.open(); // can be opened even with no screen
    assert_eq!([d.roles[0].2, d.roles[1].2][1], sizes[1]);
    d.plug(&[LVDS]);
    assert_eq!(d.shell().view().windows.len(), 3);
    assert_eq!(d.active(), "LVDS-1");
    d.plug(&[HDMI, LVDS]);
    assert_eq!(d.shell().view().windows.len(), 3);
    assert!(d.seen("HDMI-A-1").iter().any(|w| [b, c].contains(w)));
    assert_eq!(d.seen("LVDS-1"), [a]);
}

#[test]
fn session_may_start_without_outputs() {
    let mut d = desk(&[]);
    let a = d.open();
    assert_eq!(d.shell().scene(), []);
    d.plug(&[LVDS]);
    assert_eq!((d.seen("LVDS-1"), d.roles[0].2), (vec![a], (1366, 768)));
}

#[test]
fn pointer_stays_inside_the_union() {
    let mut d = desk(&[HDMI, LVDS]);
    d.mouse(100.0, 100.0);
    assert_eq!(d.push(-500.0, 0.0), (0.0, 100.0));
    assert_eq!(d.push(0.0, 5000.0), (0.0, 767.0));
    assert_eq!(d.push(9000.0, 0.0), (1365.0, 767.0));
    assert_eq!(d.push(0.0, -800.0), (1365.0, -33.0), "moves to the upper screen");
    assert_eq!(d.push(9000.0, 0.0), (1642.0, -33.0));
    // the upper screen's part overflowing the lower one is not gone down into.
    assert_eq!(d.push(0.0, 20.0), (1642.0, -13.0));
    assert_eq!(d.push(0.0, 20.0), (1642.0, -1.0));
}

#[test]
fn shared_edge_resists_slow_pushes() {
    let mut d = desk(&[HDMI, LVDS]);
    d.mouse(100.0, 5.0);
    assert_eq!(d.push(0.0, -30.0), (100.0, 0.0));
    assert_eq!(d.push(10.0, -20.0), (110.0, 0.0));
    assert_eq!(d.active(), "LVDS-1");
    assert_eq!(d.push(0.0, -15.0), (110.0, -10.0));
    assert_eq!(d.active(), "HDMI-A-1");
    // a device that reports its own place is not stopped.
    d.mouse(100.0, 5.0);
    d.mouse(100.0, -5.0);
    assert_eq!(d.active(), "HDMI-A-1");
    // applied at once when the setting changes.
    let (config, _) = Config::parse("input { edge-resistance 0; }").unwrap();
    d.s.with_seat(|seat, s| seat.configure(s, &config.input).unwrap());
    d.mouse(100.0, 5.0);
    assert_eq!(d.push(0.0, -7.0), (100.0, -2.0));
}

#[test]
fn dragged_dialog_changes_output() {
    let mut d = desk(&[HDMI, LVDS]);
    d.mouse(100.0, 100.0);
    let a = d.open();
    let b = d.open_over(Some(0));
    let (x, y) = d.shell().position_of(b).unwrap();
    let grab = (x + 50.0, y + 10.0);
    let seat = d.c.bind(d.ids.registry, 5, "wl_seat", 5);
    let pointer = d.c.id();
    d.c.send(seat, 0, &[pointer]);
    settle(&mut d.s);
    d.mouse(grab.0, grab.1);
    const LEFT: u32 = 272;
    d.s.with_seat(|seat, s| seat.button(s, LEFT, true, 1));
    settle(&mut d.s);
    let msgs = d.c.recv();
    let press = msgs.iter().find(|m| (m.id, m.op) == (pointer, 3));
    let serial = press.unwrap().body[0];
    d.c.send(d.roles[1].1, 5, &[seat, serial]); // xdg_toplevel.move
    settle(&mut d.s);
    for (x, y) in [(300.0, 5.0), (300.0, -200.0)] {
        d.mouse(x, y);
    }
    d.s.with_seat(|seat, s| seat.button(s, LEFT, false, 2));
    d.turn();
    assert_eq!((d.seen("HDMI-A-1"), d.seen("LVDS-1")), (vec![b], vec![a]));
    let (x, _) = d.shell().position_of(b).unwrap();
    assert_eq!(x, 250.0, "stays under the mouse");
    assert_eq!(
        (d.active(), d.shell().active_window()),
        ("HDMI-A-1", Some(b))
    );
}

#[test]
fn fullscreen_covers_one_output() {
    let mut d = desk(&[HDMI, LVDS]);
    d.mouse(100.0, 100.0);
    let a = d.open();
    d.mouse(100.0, -500.0);
    let b = d.open();
    d.act(Action::FullscreenWindow);
    assert_eq!(d.roles[1].2, (1920, 1080));
    let id = d.id("HDMI-A-1");
    let full = d.shell().scene_of(id);
    assert_eq!(full.last().unwrap().rect, [0.0, 0.0, 1920.0, 1080.0]);
    assert_eq!((d.seen("HDMI-A-1"), d.seen("LVDS-1")), (vec![b], vec![a]));
}

#[test]
fn unchanged_output_does_not_move() {
    let mut d = desk(&[HDMI, LVDS]);
    d.mouse(100.0, 100.0);
    d.open();
    let (id, scene) = (d.id("LVDS-1"), d.shell().scene_of(d.id("LVDS-1")));
    d.plug(&[LVDS]);
    d.plug(&[LVDS, HDMI]);
    assert_eq!((d.id("LVDS-1"), d.shell().scene_of(id)), (id, scene));
}

/// focusing a window on another screen moves the cursor there too; on the same screen it doesn't move.
#[test]
fn cursor_follows_focus_to_another_output() {
    let cursor = |d: &Desk| d.s.seat.as_ref().unwrap().position().unwrap();
    let mut d = desk(&[HDMI, LVDS]);
    d.mouse(100.0, 100.0);
    let a = d.open();
    let c = d.open();
    d.mouse(100.0, -500.0);
    let b = d.open();
    assert!(d.s.focus_window(a));
    d.turn();
    assert_eq!((d.active(), cursor(&d)), ("LVDS-1", (683.0, 384.0)));
    assert_eq!(d.shell().active_window(), Some(a));
    d.mouse(200.0, 200.0);
    assert!(d.s.focus_window(c));
    d.turn();
    assert_eq!(cursor(&d), (200.0, 200.0), "same screen");
    assert!(d.s.focus_window(b));
    d.turn();
    assert_eq!((d.active(), cursor(&d)), ("HDMI-A-1", (683.0, -540.0)));
}
