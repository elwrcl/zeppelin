//! mouse movements with Mod: the middle button moves, the right button resizes, the left button drags.

mod common;

use common::*;
use zeppelin::backend::{Mode, OutputInfo};
use zeppelin::binds::{Binds, MainMod};
use zeppelin::config::{Action, Config};
use zeppelin::picker::Kinds;
use zeppelin::seat::{Relative, Seat};
use zeppelin::server::Server;
use zeppelin::shell::Shell;

const SIZE: (u32, u32) = (1000, 600);
const LEFT: u32 = 0x110;
const RIGHT: u32 = 0x111;
const MIDDLE: u32 = 0x112;
const SUPER: u32 = 125;

type Ptr = *mut zeppelin::abi::Surface;

struct Win {
    ptr: Ptr,
    top: u32,
    xdg: u32,
    size: (i32, i32),
}

struct Desk {
    s: Box<Server>,
    c: RawClient,
    ids: Ids,
    pool: u32,
    _shm: Shm,
    now: u64,
    pointer: u32,
    seat: u32,
    wins: Vec<Win>,
    log: Vec<Msg>,
}

fn output(name: &str, (width, height): (u32, u32)) -> OutputInfo {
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

/// one or two (side by side) screens; columns at the given ratio of the screen.
fn desk(outputs: usize, width: f64) -> Desk {
    let (mut s, mut c) = pair();
    let text = format!(
        "layout {{ gaps 0; struts {{ left 0; right 0; top 0; bottom 0; }}; \
         default-column-width {{ proportion {width:.3}; }}; }}\ninput {{ focus-follows-mouse; }}"
    );
    let (config, warnings) = Config::parse(&text).unwrap();
    assert_eq!(warnings, [""; 0]);
    s.shell = Some(Box::new(Shell::new(&config, 0)));
    s.seat = Some(Box::new(Seat::new(&config.input).unwrap()));
    s.binds = Some(Binds::new(&mut s).unwrap());
    s.configure(&config, MainMod::Super);
    let infos = [output("A-1", SIZE), output("B-1", SIZE)];
    s.set_outputs(&infos[..outputs]);
    let ids = c.bind_all();
    let shm = Shm::new(1 << 16);
    let pool = c.pool(&ids, &shm);
    let seat = c.bind(ids.registry, 5, "wl_seat", 5);
    let pointer = c.id();
    c.send(seat, 0, &[pointer]);
    let mut d = Desk {
        s,
        c,
        ids,
        pool,
        _shm: shm,
        now: 0,
        pointer,
        seat,
        wins: Vec::new(),
        log: Vec::new(),
    };
    d.step();
    d
}

impl Desk {
    fn read(&mut self) {
        settle(&mut self.s);
        let msgs = self.c.recv();
        assert_eq!(error_of(&msgs), None);
        for m in &msgs {
            for w in &mut self.wins {
                if (m.id, m.op) == (w.top, 0) {
                    w.size = (m.body[0] as i32, m.body[1] as i32);
                } else if (m.id, m.op) == (w.xdg, 0) {
                    self.c.send(w.xdg, 4, &m.body);
                }
            }
        }
        self.log.extend(msgs);
        settle(&mut self.s);
    }

    /// finishes all animations.
    fn step(&mut self) {
        self.read();
        for _ in 0..2 {
            self.now += 3_000_000_000;
            self.s.advance(self.now);
        }
        self.read();
    }

    fn open(&mut self, parent: Option<usize>) -> usize {
        let surface = self.c.surface(&self.ids);
        let (xdg, top) = (self.c.id(), self.c.id());
        self.c.send(self.ids.wm_base, 2, &[xdg, surface]);
        self.c.send(xdg, 1, &[top]);
        if let Some(p) = parent {
            self.c.send(top, 1, &[self.wins[p].top]);
        }
        self.c.commit(surface);
        settle(&mut self.s);
        self.wins.push(Win {
            ptr: *self.s.surfaces().last().unwrap(),
            top,
            xdg,
            size: (0, 0),
        });
        self.read();
        let b = self.c.buffer(self.pool, 0, 120, 80, 1);
        self.c.attach(surface, b);
        self.c.commit(surface);
        self.step();
        self.wins.len() - 1
    }

    fn at(&self, i: usize) -> Option<(f64, f64)> {
        self.s.shell.as_ref().unwrap().position_of(self.wins[i].ptr)
    }

    fn active(&self) -> Option<Ptr> {
        self.s.shell.as_ref().unwrap().active_window()
    }

    fn mouse(&mut self, x: f64, y: f64) {
        self.s.with_seat(|seat, s| seat.motion(s, x, y, 1));
        self.read();
    }

    fn cursor(&self) -> (f64, f64) {
        self.s.seat.as_ref().unwrap().position().unwrap()
    }

    fn mods(&mut self, down: bool) {
        self.s.input_key(SUPER, down, 1);
        self.read();
    }

    fn button(&mut self, b: u32, down: bool) {
        self.s.with_seat(|seat, s| seat.button(s, b, down, 1));
        self.read();
    }

    /// a slow-ending motion whose total is the given amount.
    fn push(&mut self, dx: f64, dy: f64) {
        for i in 0..20u64 {
            let part = if i < 10 { 0.1 } else { 0.0 };
            let d = Relative {
                dx: dx * part,
                dy: dy * part,
                time_us: self.now / 1000 + i * 50_000,
                ..Relative::default()
            };
            self.s.with_seat(|seat, s| seat.travel(s, d));
        }
        self.read();
    }

    /// drags with the button while Mod is held, releases, waits for it to settle.
    fn drag(&mut self, b: u32, dx: f64, dy: f64) {
        self.mods(true);
        self.button(b, true);
        self.push(dx, dy);
        self.button(b, false);
        self.mods(false);
        self.step();
    }

    fn act(&mut self, a: Action) {
        assert!(self.s.act(&a));
        self.step();
    }

    fn workspace(&self) -> usize {
        self.s.shell.as_ref().unwrap().workspace()
    }
}

#[test]
fn middle_drag_scrolls_columns() {
    let mut d = desk(1, 1.0);
    let (a, b, c) = (d.open(None), d.open(None), d.open(None));
    assert_eq!(d.at(c), Some((0.0, 0.0)));
    d.mouse(500.0, 300.0);
    d.mods(true);
    d.button(MIDDLE, true);
    d.push(300.0, 5.0);
    // windows slide with the mouse; the cursor stays in place.
    assert_eq!(d.at(c), Some((300.0, 0.0)));
    assert_eq!(d.at(b), Some((-700.0, 0.0)));
    d.push(300.0, 0.0);
    d.button(MIDDLE, false);
    d.mods(false);
    d.step();
    assert_eq!(
        (d.at(b), d.active()),
        (Some((0.0, 0.0)), Some(d.wins[b].ptr))
    );
    // if pulled a little it settles back; it doesn't go past the end.
    d.drag(MIDDLE, 200.0, 0.0);
    assert_eq!(d.at(b), Some((0.0, 0.0)));
    d.drag(MIDDLE, 5000.0, 0.0);
    assert_eq!(
        (d.at(a), d.active()),
        (Some((0.0, 0.0)), Some(d.wins[a].ptr))
    );
}

#[test]
fn grab_is_not_stopped_by_the_edge() {
    let mut d = desk(1, 1.0);
    let wins: Vec<_> = (0..5).map(|_| d.open(None)).collect();
    d.mouse(990.0, 300.0); // 9 pixels of room to the right
    d.mods(true);
    d.button(MIDDLE, true);
    d.push(3100.0, 0.0);
    assert_eq!(d.at(wins[4]), Some((3100.0, 0.0)));
    d.button(MIDDLE, false);
    d.mods(false);
    d.step();
    assert_eq!(d.at(wins[1]), Some((0.0, 0.0)));
    assert_eq!(d.cursor(), (990.0, 300.0));
}

#[test]
fn middle_drag_switches_workspaces() {
    let mut d = desk(1, 1.0);
    let a = d.open(None);
    d.act(Action::FocusWorkspaceDown);
    let b = d.open(None);
    d.mouse(500.0, 300.0);
    d.mods(true);
    d.button(MIDDLE, true);
    d.push(5.0, 200.0);
    assert_eq!(
        (d.at(b), d.at(a)),
        (Some((0.0, 200.0)), Some((0.0, -400.0)))
    );
    d.push(0.0, 200.0);
    d.button(MIDDLE, false);
    d.mods(false);
    d.step();
    assert_eq!((d.workspace(), d.at(a)), (0, Some((0.0, 0.0))));
    d.drag(MIDDLE, 0.0, 900.0);
    assert_eq!(d.workspace(), 0, "nothing above the first");
    d.drag(MIDDLE, 0.0, -250.0);
    assert_eq!(d.workspace(), 0, "less than half");
    d.drag(MIDDLE, 0.0, -400.0);
    assert_eq!((d.workspace(), d.active()), (1, Some(d.wins[b].ptr)));
}

#[test]
fn right_drag_resizes() {
    let mut d = desk(1, 0.5);
    let (a, b) = (d.open(None), d.open(None));
    assert_eq!((d.wins[a].size, d.at(b)), ((500, 600), Some((500.0, 0.0))));
    d.mouse(450.0, 300.0); // near the right edge of a
    d.drag(RIGHT, -200.0, 50.0);
    assert_eq!((d.wins[a].size, d.at(b)), ((300, 600), Some((300.0, 0.0))));
    // from the left edge: the right edge stays in place.
    let mut d = desk(1, 0.5);
    let (_, b) = (d.open(None), d.open(None));
    d.mouse(550.0, 300.0);
    d.mods(true);
    d.button(RIGHT, true);
    d.push(100.0, 0.0);
    assert_eq!((d.wins[b].size, d.at(b)), ((400, 600), Some((600.0, 0.0))));
    d.button(RIGHT, false);
    d.mods(false);
    // a floating window on both axes.
    let mut d = desk(1, 1.0);
    let a = d.open(None);
    let f = d.open(Some(a));
    assert_eq!(d.at(f), Some((440.0, 260.0)));
    d.mouse(550.0, 330.0); // bottom right corner
    d.drag(RIGHT, 60.0, 40.0);
    assert_eq!(
        (d.wins[f].size, d.at(f)),
        ((180, 120), Some((440.0, 260.0)))
    );
}

#[test]
fn mod_d_restores_a_resized_window() {
    let mut d = desk(1, 1.0);
    let a = d.open(None);
    d.mouse(900.0, 300.0);
    d.drag(RIGHT, -400.0, 0.0);
    assert_eq!(d.wins[a].size, (600, 600));
    d.act(Action::MaximizeColumn);
    assert_eq!((d.wins[a].size, d.at(a)), ((1000, 600), Some((0.0, 0.0))));
    // resizing while enlarged gives the new size.
    d.mouse(900.0, 300.0);
    d.drag(RIGHT, -300.0, 0.0);
    assert_eq!(d.wins[a].size, (700, 600));
}

#[test]
fn left_drag_moves() {
    use zeppelin::shell::What;
    let mut d = desk(2, 0.5);
    let (a, b, c) = (d.open(None), d.open(None), d.open(None));
    d.s.with_shell(|sh, _| sh.focus(d.wins[a].ptr, f64::INFINITY));
    d.step();
    assert_eq!((d.at(a), d.at(b)), (Some((0.0, 0.0)), Some((500.0, 0.0))));
    let scene = |d: &Desk| d.s.shell.as_ref().unwrap().scene();
    let hint = |d: &Desk| {
        scene(d)
            .iter()
            .find(|p| p.what == What::Hint)
            .map(|p| p.rect)
    };
    d.mouse(100.0, 300.0);
    d.mods(true);
    d.button(LEFT, true);
    // a shaking hand doesn't pull the window out of its place.
    d.mouse(103.0, 302.0);
    d.step();
    assert_eq!((d.at(a), hint(&d)), (Some((0.0, 0.0)), None));
    // the torn-out window is at the tip of the mouse, translucent and on top; the others fill its place.
    d.mouse(450.0, 320.0);
    d.step();
    assert_eq!((d.at(a), d.at(b)), (Some((350.0, 20.0)), Some((0.0, 0.0))));
    assert_eq!(d.wins[a].size, (500, 600), "size does not change");
    let all = scene(&d);
    let last = all.last().unwrap();
    assert_eq!(last.what, What::Window(d.wins[a].ptr));
    assert!(last.alpha < 1.0 && last.alpha > 0.5);
    // the line is really drawn.
    {
        use zeppelin::compose::{self, BACKGROUND};
        use zeppelin::vk::{Gpu, GpuKind, offscreen::Offscreen};
        let gpu = Gpu::new(GpuKind::Llvmpipe, &[], true).unwrap();
        let f = compose::frame(&mut d.s, &gpu, SIZE);
        let mut target = Offscreen::new(&gpu, SIZE.0, SIZE.1).unwrap();
        let out = target.render(&f.uploads, &f.foreign, &f.draws, BACKGROUND);
        let out = out.unwrap();
        // inside translucent, edge solid; outside empty.
        let red = |x: usize| out[(580 * SIZE.0 as usize + x) * 4 + 2];
        let seen = [345, 351, 500, 648, 655].map(red);
        let [before, left, inside, right, after] = seen;
        assert!(
            before == after && before < inside && inside < left,
            "{seen:?}"
        );
        assert_eq!(left, right);
        assert_eq!(gpu.validation_errors(), 0);
    }
    // the drop place: between b and c if it's in the right half of b.
    assert_eq!(hint(&d).map(|r| r[0]), Some(350.0));
    d.mouse(100.0, 300.0);
    assert_eq!(hint(&d).map(|r| r[0]), Some(0.0), "before b");
    d.mouse(450.0, 300.0);
    d.button(LEFT, false);
    d.mods(false);
    d.step();
    assert_eq!(hint(&d), None);
    let order = |d: &Desk| [b, a, c].map(|i| d.at(i).unwrap().0);
    assert_eq!(order(&d), [0.0, 500.0, 1000.0]);
    assert_eq!(scene(&d).iter().map(|p| p.alpha).fold(1.0, f64::min), 1.0);

    // dropped on the other screen.
    d.mouse(600.0, 300.0);
    d.mods(true);
    d.button(LEFT, true);
    d.mouse(1500.0, 300.0);
    d.button(LEFT, false);
    d.mods(false);
    d.step();
    assert_eq!(
        (d.at(a), d.active()),
        (Some((1000.0, 0.0)), Some(d.wins[a].ptr))
    );
    assert_eq!(d.at(c), Some((500.0, 0.0)));

    // a floating window stays floating.
    let f = d.open(Some(b));
    let (x, y) = d.at(f).unwrap();
    d.mouse(x + 10.0, y + 10.0);
    d.mods(true);
    d.button(LEFT, true);
    d.mouse(x + 60.0, y + 30.0);
    assert_eq!(hint(&d), None);
    d.button(LEFT, false);
    d.mods(false);
    assert_eq!(d.at(f), Some((x + 50.0, y + 20.0)));
}

#[test]
fn client_never_sees_the_grab() {
    let mut d = desk(1, 1.0);
    d.open(None);
    d.open(None);
    d.mouse(500.0, 300.0);
    d.log.clear();
    for b in [MIDDLE, RIGHT] {
        d.drag(b, 10.0, 0.0);
    }
    d.mouse(950.0, 300.0); // middle; it would drop into the column behind
    d.drag(LEFT, 10.0, 0.0);
    let buttons = |d: &Desk| {
        d.log
            .iter()
            .filter(|m| (m.id, m.op) == (d.pointer, 3))
            .count()
    };
    assert_eq!(buttons(&d), 0);
    // even if Mod is released first, the drag lasts until the button is released, and its release doesn't go either.
    d.mods(true);
    d.button(MIDDLE, true);
    d.mods(false);
    d.push(100.0, 0.0);
    assert_eq!(d.at(1), Some((100.0, 0.0)));
    d.button(MIDDLE, false);
    assert_eq!(buttons(&d), 0);
    // a button without Mod belongs to the client.
    d.step();
    d.button(MIDDLE, true);
    d.button(MIDDLE, false);
    assert_eq!(buttons(&d), 2);
    let _ = d.seat;
}

#[test]
fn window_dies_mid_grab() {
    for b in [MIDDLE, RIGHT, LEFT] {
        let mut d = desk(1, 1.0);
        d.open(None);
        let w = d.open(None);
        d.mouse(900.0, 300.0);
        d.mods(true);
        d.button(b, true);
        d.push(20.0, 0.0);
        let (top, xdg) = (d.wins[w].top, d.wins[w].xdg);
        d.c.send(top, 0, &[]);
        d.c.send(xdg, 0, &[]);
        d.step();
        d.push(20.0, 0.0);
        d.mouse(400.0, 300.0);
        d.button(b, false);
        d.mods(false);
        d.step();
        assert_eq!(d.at(0), Some((0.0, 0.0)), "{b:#x}");
    }
}

#[test]
fn output_leaves_mid_grab() {
    for b in [MIDDLE, RIGHT, LEFT] {
        let mut d = desk(2, 1.0);
        d.mouse(1900.0, 300.0);
        let w = d.open(None);
        assert_eq!(d.at(w), Some((1000.0, 0.0)));
        d.mods(true);
        d.button(b, true);
        d.push(-20.0, 0.0);
        d.s.set_outputs(&[output("A-1", SIZE)]);
        d.push(-20.0, 0.0);
        d.button(b, false);
        d.mods(false);
        d.step();
        assert_eq!(d.at(w), Some((0.0, 0.0)), "{b:#x}");
    }
}

/// even a small slide while moving doesn't cross to the other screen; resizing doesn't catch at the edge.
#[test]
fn shared_edge_resists_a_carried_window() {
    let mut d = desk(2, 0.5);
    let w = d.open(None);
    d.mouse(400.0, 300.0);
    d.mods(true);
    d.button(LEFT, true);
    d.mouse(980.0, 300.0);
    d.push(60.0, 0.0);
    assert_eq!((d.cursor(), d.at(w)), ((999.0, 300.0), Some((599.0, 0.0))));
    d.push(60.0, 0.0);
    assert!(d.cursor().0 >= 1000.0);
    d.button(LEFT, false);
    d.mods(false);
    d.step();
    assert_eq!(d.at(w), Some((1000.0, 0.0)));

    let mut d = desk(2, 1.0);
    d.open(None);
    d.mouse(980.0, 300.0);
    d.mods(true);
    d.button(RIGHT, true);
    d.push(40.0, 0.0);
    assert_eq!(d.cursor().0.round(), 1020.0);
}

/// a moved window also comes to the workspace reached with a shortcut or the wheel.
#[test]
fn carried_window_follows_the_workspace() {
    use zeppelin::shell::What;
    let mut d = desk(1, 1.0);
    let (a, b) = (d.open(None), d.open(None));
    d.mouse(500.0, 300.0);
    d.mods(true);
    d.button(LEFT, true);
    d.mouse(520.0, 320.0);
    d.act(Action::FocusWorkspaceDown);
    assert_eq!((d.workspace(), d.at(b)), (1, Some((20.0, 20.0))));
    let scene = d.s.shell.as_ref().unwrap().scene();
    let seen = |i: usize| scene.iter().any(|p| p.what == What::Window(d.wins[i].ptr));
    assert!(seen(b) && !seen(a));
    d.mouse(540.0, 340.0);
    assert_eq!(d.at(b), Some((40.0, 40.0)));
    d.button(LEFT, false);
    d.mods(false);
    d.step();
    assert_eq!(
        (d.workspace(), d.at(b), d.active()),
        (1, Some((0.0, 0.0)), Some(d.wins[b].ptr))
    );
    d.act(Action::FocusWorkspaceUp);
    assert_eq!(d.active(), Some(d.wins[a].ptr));
}

/// a window returned to its column by shortcut while moving doesn't get placed twice; no trace is left when it closes.
#[test]
fn shortcut_mid_carry_places_the_window_once() {
    for action in [Action::FullscreenWindow, Action::ToggleFloating] {
        let mut d = desk(1, 1.0);
        let (a, b) = (d.open(None), d.open(None));
        d.mouse(500.0, 300.0);
        d.mods(true);
        d.button(LEFT, true);
        d.mouse(540.0, 340.0);
        d.act(action.clone());
        d.mouse(560.0, 360.0);
        d.button(LEFT, false);
        d.mods(false);
        d.step();
        let view = d.s.shell.as_ref().unwrap().view();
        assert_eq!(view.windows.len(), 2);
        let (top, xdg) = (d.wins[b].top, d.wins[b].xdg);
        d.c.send(top, 0, &[]);
        d.c.send(xdg, 0, &[]);
        d.step();
        assert_eq!(d.active(), Some(d.wins[a].ptr), "{action:?}");
        d.act(Action::FocusColumnRight);
        assert_eq!(
            d.active(),
            Some(d.wins[a].ptr),
            "{action:?}: kapanan pencere geri gelmez"
        );
    }
}

/// a share request arriving during a drag doesn't lose the button release in the picker.
#[test]
fn picker_mid_drag_does_not_swallow_the_release() {
    let mut d = desk(1, 0.5);
    let w = d.open(None);
    let floats = |d: &Desk| d.s.shell.as_ref().unwrap().is_floating(d.wins[w].ptr);
    d.mouse(100.0, 100.0);
    d.mods(true);
    d.button(LEFT, true);
    d.push(60.0, 40.0);
    assert!(floats(&d), "moving");
    d.s.pick(Kinds::Windows, |_, _| panic!("a release is not a choice"));
    d.step();
    d.button(LEFT, false);
    d.mods(false);
    d.step();
    assert!(!floats(&d), "settles in place on release");
    assert!(d.s.picker.is_open());
    let before = d.at(w);
    d.push(80.0, 0.0);
    assert_eq!(d.at(w), before, "no longer follows the mouse");
}

impl Desk {
    /// takes `i` from (`x`, `y`) and drops it there.
    fn drop_at(&mut self, i: usize, to: (f64, f64)) {
        let (x, y) = self.at(i).unwrap();
        self.mouse(x + 10.0, y + 10.0);
        self.mods(true);
        self.button(LEFT, true);
        self.mouse(to.0, to.1);
        self.button(LEFT, false);
        self.mods(false);
        self.step();
    }

    fn hint(&self) -> Option<[f64; 4]> {
        use zeppelin::shell::What;
        let scene = self.s.shell.as_ref().unwrap().scene();
        let mine = scene.iter().find(|p| p.what == What::Hint);
        mine.map(|p| p.rect)
    }
}

const LEFTWARD: Action = Action::ConsumeOrExpel { right: false };
const RIGHTWARD: Action = Action::ConsumeOrExpel { right: true };
const UP: Action = Action::FocusWindow { down: false };
const DOWN: Action = Action::FocusWindow { down: true };

#[test]
fn window_dropped_on_a_column_joins_it() {
    let mut d = desk(1, 0.5);
    let (a, b) = (d.open(None), d.open(None));
    d.drop_at(b, (250.0, 500.0));
    assert_eq!((d.at(a), d.at(b)), (Some((0.0, 0.0)), Some((0.0, 300.0))));
    assert_eq!((d.wins[a].size, d.wins[b].size), ((500, 300), (500, 300)));
    assert_eq!(d.active(), Some(d.wins[b].ptr));
    // dropping on the upper half goes in front.
    let c = d.open(None);
    d.drop_at(c, (250.0, 50.0));
    let rows = [c, a, b].map(|i| d.at(i).unwrap());
    assert_eq!(rows, [(0.0, 0.0), (0.0, 200.0), (0.0, 400.0)]);
    // dropped on a column edge still goes to its own column.
    d.drop_at(c, (490.0, 300.0));
    assert_eq!(d.at(c), Some((500.0, 0.0)));
    assert_eq!((d.wins[a].size, d.wins[c].size), ((500, 300), (500, 600)));
}

#[test]
fn hint_shows_the_row_inside_a_column() {
    let mut d = desk(1, 0.5);
    let (_a, b) = (d.open(None), d.open(None));
    let (x, y) = d.at(b).unwrap();
    d.mouse(x + 10.0, y + 10.0);
    d.mods(true);
    d.button(LEFT, true);
    d.mouse(250.0, 100.0);
    assert_eq!(d.hint(), Some([0.0, 0.0, 500.0, 150.0]));
    d.mouse(250.0, 400.0);
    assert_eq!(d.hint(), Some([0.0, 450.0, 500.0, 150.0]));
    d.mouse(20.0, 400.0);
    assert_eq!(d.hint(), Some([0.0, 0.0, 300.0, 600.0]));
    d.button(LEFT, false);
    d.mods(false);
}

#[test]
fn keys_walk_and_reorder_the_column() {
    let mut d = desk(1, 0.5);
    let (a, b, c) = (d.open(None), d.open(None), d.open(None));
    d.act(LEFTWARD);
    assert_eq!(
        d.at(c),
        Some((500.0, 300.0)),
        "goes under the column beside it"
    );
    d.act(UP);
    assert_eq!(d.active(), Some(d.wins[b].ptr));
    d.act(UP);
    assert_eq!(d.active(), Some(d.wins[b].ptr), "nobody is above");
    d.act(Action::MoveWindow { down: true });
    let rows = |d: &Desk| [b, c].map(|i| d.at(i).unwrap().1);
    assert_eq!((rows(&d), d.active()), ([300.0, 0.0], Some(d.wins[b].ptr)));
    // changing column and coming back is the same window.
    d.act(Action::FocusColumnLeft);
    assert_eq!(d.active(), Some(d.wins[a].ptr));
    d.act(Action::FocusColumnRight);
    assert_eq!(d.active(), Some(d.wins[b].ptr));
    // the window that leaves takes its own column.
    d.act(RIGHTWARD);
    assert_eq!((d.wins[b].size, d.wins[c].size), ((500, 600), (500, 600)));
    let columns = [a, c, b].map(|i| d.at(i).map_or(-1.0, |p| p.0));
    assert!(columns.is_sorted(), "{columns:?}");
    d.act(DOWN);
    assert_eq!(d.active(), Some(d.wins[b].ptr));
}

#[test]
fn closing_a_tile_gives_its_room_to_the_rest() {
    let mut d = desk(1, 0.5);
    let (a, b) = (d.open(None), d.open(None));
    d.act(LEFTWARD);
    let top = d.wins[b].top;
    d.c.send(top, 0, &[]);
    d.step();
    assert_eq!((d.at(a), d.wins[a].size), (Some((0.0, 0.0)), (500, 600)));
    assert_eq!(d.active(), Some(d.wins[a].ptr));
}

#[test]
fn fullscreen_leaves_the_stack() {
    let mut d = desk(1, 0.5);
    let (a, b) = (d.open(None), d.open(None));
    d.act(LEFTWARD);
    d.act(Action::FullscreenWindow);
    assert_eq!((d.wins[b].size, d.wins[a].size), ((1000, 600), (500, 600)));
    d.act(Action::FullscreenWindow);
    assert_eq!((d.wins[b].size, d.wins[a].size), ((500, 600), (500, 600)));
    assert_eq!(d.active(), Some(d.wins[b].ptr));
}

#[test]
fn one_tile_moves_to_another_workspace() {
    let mut d = desk(1, 0.5);
    let (a, b) = (d.open(None), d.open(None));
    d.act(LEFTWARD);
    d.act(Action::MoveToWorkspaceDown);
    assert_eq!((d.at(b), d.wins[b].size), (Some((0.0, 0.0)), (500, 600)));
    assert_eq!(d.wins[a].size, (500, 600));
    d.act(Action::FocusWorkspaceUp);
    assert_eq!(d.active(), Some(d.wins[a].ptr));
}

#[test]
fn right_drag_resizes_the_row_too() {
    let mut d = desk(1, 0.5);
    let (a, b) = (d.open(None), d.open(None));
    d.act(LEFTWARD);
    // the bottom-right corner of the window above.
    d.mouse(400.0, 250.0);
    d.mods(true);
    d.button(RIGHT, true);
    d.mouse(450.0, 330.0);
    d.button(RIGHT, false);
    d.mods(false);
    d.step();
    assert_eq!((d.wins[a].size, d.wins[b].size), ((550, 380), (550, 220)));
    assert_eq!(d.at(b), Some((0.0, 380.0)));
}

/// after random operations each window is in exactly one place: if one stayed in a closed column it would
/// write to dead memory.
#[test]
fn random_stacking_keeps_every_window_once() {
    for seed in 1..=12u64 {
        let mut d = desk(2, 0.5);
        let mut n = seed.wrapping_mul(0x9e37_79b9_7f4a_7c15);
        let mut next = |most: u64| {
            n ^= n << 13;
            n ^= n >> 7;
            n ^= n << 17;
            n % most
        };
        let mut alive: Vec<usize> = Vec::new();
        for step in 0..120 {
            match next(14) {
                0..=2 if alive.len() < 8 => alive.push(d.open(None)),
                3 if !alive.is_empty() => {
                    let i = alive.swap_remove(next(alive.len() as u64) as usize);
                    let top = d.wins[i].top;
                    d.c.send(top, 0, &[]);
                    d.step();
                }
                4 | 5 => {
                    let at = d
                        .active()
                        .and_then(|a| d.wins.iter().position(|w| w.ptr == a));
                    let seen = at.filter(|i| alive.contains(i) && d.at(*i).is_some());
                    let to = (next(2000) as f64, next(600) as f64);
                    if let Some(i) = seen {
                        d.drop_at(i, to);
                    }
                }
                k => d.act(match k {
                    6 => LEFTWARD,
                    7 => RIGHTWARD,
                    8 => Action::MoveWindow { down: next(2) == 0 },
                    9 => Action::FocusWindow { down: next(2) == 0 },
                    10 => Action::FullscreenWindow,
                    11 => Action::ToggleFloating,
                    12 => Action::MoveToWorkspaceDown,
                    _ => Action::FocusColumnLeft,
                }),
            }
            let view = d.s.shell.as_ref().unwrap().view();
            assert_eq!(view.windows.len(), alive.len(), "{seed}/{step}");
            let mut places: Vec<_> = view.windows.iter().map(|w| (w.space, w.column)).collect();
            places.retain(|p| p.1.is_some());
            places.sort_unstable();
            let all = places.len();
            places.dedup();
            assert_eq!(places.len(), all, "{seed}/{step}: two windows in the same place");
            for w in &view.windows {
                assert!(w.rect[2] >= 1.0 && w.rect[3] >= 1.0, "{seed}/{step}: {w:?}");
            }
        }
    }
}
