//! window and workspace lists: what a bar client sees.

mod common;

use common::*;
use std::collections::BTreeMap;
use zeppelin::config::{Action, Config, Width};
use zeppelin::seat::Seat;
use zeppelin::server::Server;
use zeppelin::shell::Shell;

const SIZE: (u32, u32) = (640, 360);

struct App {
    c: RawClient,
    ids: Ids,
    pool: u32,
}

struct Win {
    surface: u32,
    xdg: u32,
    top: u32,
}

struct Desk {
    s: Box<Server>,
    now: u64,
}

fn desk() -> Desk {
    let mut config = Config::default();
    config.layout.default_width = Width::Proportion(1.0);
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

    fn act(&mut self, a: Action) {
        assert!(self.s.act(&a));
        self.step();
    }

    fn app(&mut self) -> App {
        let mut c = connect(&mut self.s);
        let ids = c.bind_all();
        let pool = c.pool(&ids, &Shm::new(4096));
        settle(&mut self.s);
        c.recv();
        App { c, ids, pool }
    }

    fn bar(&mut self) -> Bar {
        let mut c = connect(&mut self.s);
        let registry = c.id();
        c.send(1, 1, &[registry]);
        let output = c.bind(registry, 8, "wl_output", 4);
        let seat = c.bind(registry, 5, "wl_seat", 7);
        let ext = c.bind(registry, 19, "ext_foreign_toplevel_list_v1", 1);
        let wlr = c.bind(registry, 20, "zwlr_foreign_toplevel_manager_v1", 3);
        let spaces = c.bind(registry, 21, "ext_workspace_manager_v1", 1);
        settle(&mut self.s);
        let mut b = Bar {
            c,
            registry,
            seat,
            output,
            ext,
            wlr,
            spaces,
            windows: BTreeMap::new(),
            boards: BTreeMap::new(),
            group: 0,
            done: 0,
        };
        b.read(self);
        b
    }
}

impl App {
    fn open(&mut self, d: &mut Desk, title: &str) -> Win {
        let surface = self.c.surface(&self.ids);
        let (xdg, top) = (self.c.id(), self.c.id());
        self.c.send(self.ids.wm_base, 2, &[xdg, surface]);
        self.c.send(xdg, 1, &[top]);
        self.c.send(top, 2, &string(title));
        self.c.send(top, 3, &string("uygulama"));
        self.c.commit(surface);
        settle(&mut d.s);
        let m = self.c.recv();
        let ack = m.iter().rfind(|m| (m.id, m.op) == (xdg, 0)).unwrap();
        self.c.send(xdg, 4, &ack.body);
        let b = self.c.buffer(self.pool, 0, 8, 8, XRGB);
        self.c.attach(surface, b);
        self.c.commit(surface);
        settle(&mut d.s);
        d.step();
        Win { surface, xdg, top }
    }

    fn close(&mut self, d: &mut Desk, w: &Win) {
        for id in [w.top, w.xdg, w.surface] {
            self.c.send(id, 0, &[]);
        }
        settle(&mut d.s);
        d.step();
        self.c.recv();
    }
}

/// a window's state merged from the two lists.
#[derive(Clone, Debug, Default, PartialEq)]
struct Seen {
    title: String,
    app_id: String,
    identifier: String,
    states: Vec<u32>,
    outputs: Vec<u32>,
    closed: bool,
    wlr: bool,
    done: usize,
}

#[derive(Clone, Debug, Default, PartialEq)]
struct Board {
    name: String,
    at: Vec<u32>,
    state: u32,
    grouped: bool,
}

struct Bar {
    c: RawClient,
    registry: u32,
    seat: u32,
    output: u32,
    ext: u32,
    wlr: u32,
    spaces: u32,
    windows: BTreeMap<u32, Seen>,
    boards: BTreeMap<u32, Board>,
    group: u32,
    done: usize,
}

impl Bar {
    /// processes events; returns how many messages came.
    fn read(&mut self, d: &mut Desk) -> usize {
        settle(&mut d.s);
        let m = self.c.recv();
        assert_eq!(error_of(&m), None);
        for m in &m {
            let id = m.id;
            if (id, m.op) == (self.ext, 0) || (id, m.op) == (self.wlr, 0) {
                let new = Seen {
                    wlr: id == self.wlr,
                    ..Seen::default()
                };
                self.windows.insert(m.body[0], new);
            } else if (id, m.op) == (self.spaces, 0) {
                self.group = m.body[0];
            } else if (id, m.op) == (self.spaces, 1) {
                self.boards.insert(m.body[0], Board::default());
            } else if (id, m.op) == (self.spaces, 2) {
                self.done += 1;
            } else if id == self.group && m.op == 3 {
                self.boards.get_mut(&m.body[0]).unwrap().grouped = true;
            } else if let Some(b) = self.boards.get_mut(&id) {
                match m.op {
                    1 => b.name = read_string(&m.body),
                    2 => b.at = m.body[1..].to_vec(),
                    3 => b.state = m.body[0],
                    5 => {
                        self.boards.remove(&id);
                    }
                    _ => {}
                }
            } else if let Some(w) = self.windows.get_mut(&id) {
                match (w.wlr, m.op) {
                    (true, 0) | (false, 2) => w.title = read_string(&m.body),
                    (true, 1) | (false, 3) => w.app_id = read_string(&m.body),
                    (true, 2) => w.outputs.push(m.body[0]),
                    (true, 4) => w.states = m.body[1..].to_vec(),
                    (true, 5) | (false, 1) => w.done += 1,
                    (true, 6) | (false, 0) => w.closed = true,
                    (false, 4) => w.identifier = read_string(&m.body),
                    _ => {}
                }
            }
        }
        m.len()
    }

    fn live(&self, wlr: bool) -> Vec<(u32, &Seen)> {
        let all = self.windows.iter().map(|(k, v)| (*k, v));
        all.filter(|(_, w)| w.wlr == wlr && !w.closed).collect()
    }

    fn titles(&self, wlr: bool) -> Vec<&str> {
        self.live(wlr).iter().map(|w| w.1.title.as_str()).collect()
    }

    fn handle(&self, wlr: bool, title: &str) -> u32 {
        let live = self.live(wlr);
        live.iter().find(|w| w.1.title == title).unwrap().0
    }

    /// in order: (name, is active).
    fn names(&self) -> Vec<(&str, bool)> {
        let mut all: Vec<_> = self.boards.values().collect();
        all.sort_by_key(|b| b.at.clone());
        all.iter()
            .map(|b| (b.name.as_str(), b.state == 1))
            .collect()
    }
}

const ACTIVATED: u32 = 2;
const FULLSCREEN: u32 = 3;

#[test]
fn lists_follow_the_windows() {
    let mut d = desk();
    let mut a = d.app();
    let first = a.open(&mut d, "bir");
    let mut b = d.bar();
    assert_eq!(
        (b.titles(true), b.titles(false)),
        (vec!["bir"], vec!["bir"])
    );
    a.open(&mut d, "iki");
    b.read(&mut d);
    assert_eq!(b.titles(true), ["bir", "iki"]);
    let w = b.windows[&b.handle(true, "iki")].clone();
    assert_eq!(
        (w.app_id.as_str(), &w.states[..]),
        ("uygulama", &[ACTIVATED][..])
    );
    assert_eq!(w.outputs, [b.output]);
    assert_eq!(b.windows[&b.handle(true, "bir")].states, [0u32; 0]);
    // a title change gives a single `done`.
    let h = b.handle(true, "bir");
    let before = b.windows[&h].done;
    a.c.send(first.top, 2, &string("half"));
    a.c.send(first.top, 2, &string("yeni"));
    a.c.commit(first.surface);
    settle(&mut d.s);
    d.step();
    b.read(&mut d);
    assert_eq!(
        (b.windows[&h].title.as_str(), b.windows[&h].done),
        ("yeni", before + 1)
    );
    a.close(&mut d, &first);
    b.read(&mut d);
    assert_eq!(
        (b.titles(true), b.titles(false)),
        (vec!["iki"], vec!["iki"])
    );
    // a screen object bound later also learns.
    let late = b.c.bind(b.registry, 8, "wl_output", 4);
    b.read(&mut d);
    let h = b.handle(true, "iki");
    assert_eq!(b.windows[&h].outputs, [b.output, late]);
}

#[test]
fn identifier_is_the_window_number() {
    let mut d = desk();
    let mut a = d.app();
    let mut b = d.bar();
    let w = a.open(&mut d, "x");
    a.close(&mut d, &w);
    a.open(&mut d, "y");
    b.read(&mut d);
    let view = zeppelin::view::View::of(&d.s);
    let id = view.windows[0].id.to_string();
    assert_eq!(b.windows[&b.handle(false, "y")].identifier, id);
    let ids: Vec<_> = b.windows.values().filter(|w| !w.wlr).collect();
    assert_ne!(ids[0].identifier, ids[1].identifier, "numara yinelenmez");
}

#[test]
fn activate_switches_the_workspace() {
    let mut d = desk();
    let mut a = d.app();
    a.open(&mut d, "bir");
    d.act(Action::FocusWorkspaceDown);
    a.open(&mut d, "iki");
    let mut b = d.bar();
    assert_eq!(b.names(), [("1", false), ("2", true), ("3", false)]);
    assert!(b.boards.values().all(|b| b.grouped));
    let h = b.handle(true, "bir");
    b.c.send(h, 4, &[b.seat]);
    settle(&mut d.s);
    d.step();
    b.read(&mut d);
    assert_eq!(b.names()[0], ("1", true));
    assert_eq!(b.windows[&h].states, [ACTIVATED]);
    // fullscreen and back; the close request goes to the app.
    b.c.send(h, 8, &[0]);
    settle(&mut d.s);
    d.step();
    b.read(&mut d);
    assert_eq!(b.windows[&h].states, [ACTIVATED, FULLSCREEN]);
    b.c.send(h, 9, &[]);
    settle(&mut d.s);
    d.step();
    b.read(&mut d);
    assert_eq!(b.windows[&h].states, [ACTIVATED]);
    a.c.recv();
    b.c.send(h, 5, &[]);
    settle(&mut d.s);
    let m = a.c.recv();
    assert_eq!(
        m.iter().filter(|m| m.op == 1 && m.body.is_empty()).count(),
        1
    );
}

#[test]
fn workspace_activate_waits_for_commit() {
    let mut d = desk();
    let mut a = d.app();
    a.open(&mut d, "bir");
    let mut b = d.bar();
    let second = b.boards.iter().find(|x| x.1.name == "2").unwrap();
    let second = *second.0;
    b.c.send(second, 1, &[]);
    settle(&mut d.s);
    assert_eq!(d.s.shell.as_ref().unwrap().workspace(), 0);
    let done = b.done;
    b.c.send(b.spaces, 0, &[]);
    settle(&mut d.s);
    d.step();
    b.read(&mut d);
    assert_eq!(b.names(), [("1", false), ("2", true)]);
    assert_eq!(b.done, done + 1);
}

#[test]
fn closed_handles_are_inert() {
    let mut d = desk();
    let mut a = d.app();
    let w = a.open(&mut d, "bir");
    let mut b = d.bar();
    let (wlr, ext) = (b.handle(true, "bir"), b.handle(false, "bir"));
    a.close(&mut d, &w);
    b.read(&mut d);
    for op in [0, 1, 2, 3, 5, 9] {
        b.c.send(wlr, op, &[]);
    }
    b.c.send(wlr, 4, &[b.seat]);
    b.c.send(wlr, 8, &[0]);
    b.c.send(wlr, 7, &[]);
    b.c.send(ext, 0, &[]);
    settle(&mut d.s);
    b.read(&mut d);
    // the destroyed area object too.
    let ids: Vec<u32> = b.boards.keys().copied().collect();
    for id in ids {
        b.c.send(id, 0, &[]);
    }
    b.boards.clear();
    b.c.send(b.group, 1, &[]);
    b.group = 0; // its id can be reused
    settle(&mut d.s);
    a.open(&mut d, "iki");
    d.act(Action::FocusWorkspaceDown);
    b.read(&mut d);
}

#[test]
fn stopped_manager_gets_nothing_new() {
    let mut d = desk();
    let mut a = d.app();
    let mut b = d.bar();
    for (id, op) in [(b.ext, 0), (b.wlr, 0), (b.spaces, 1)] {
        b.c.send(id, op, &[]);
    }
    settle(&mut d.s);
    let m = b.c.recv();
    assert!(m.contains(&msg(b.ext, 1, &[])) && m.contains(&msg(b.wlr, 1, &[])));
    assert!(m.contains(&msg(b.spaces, 3, &[])) && m.contains(&delete_id(b.spaces)));
    a.open(&mut d, "bir");
    d.act(Action::FocusWorkspaceDown);
    assert_eq!(b.c.recv(), []);
    b.c.send(b.ext, 1, &[]);
    settle(&mut d.s);
    assert_eq!(error_of(&b.c.recv()), None);
}

#[test]
fn idle_desktop_sends_nothing() {
    let mut d = desk();
    let mut a = d.app();
    let w = a.open(&mut d, "bir");
    let mut b = d.bar();
    for _ in 0..5 {
        a.c.commit(w.surface);
        settle(&mut d.s);
        d.step();
    }
    assert_eq!(b.read(&mut d), 0);
}

#[test]
fn sixty_windows_open_and_close() {
    let mut d = desk();
    let mut a = d.app();
    let mut b = d.bar();
    let mut open = Vec::new();
    for i in 0..60 {
        open.push(a.open(&mut d, &format!("p{i}")));
        if i % 3 == 0 {
            let w = open.remove(open.len() / 2);
            a.close(&mut d, &w);
        }
        if i % 7 == 0 {
            b.read(&mut d);
        }
    }
    b.read(&mut d);
    let view = zeppelin::view::View::of(&d.s);
    let mut want: Vec<_> = view.windows.iter().map(|w| w.title.as_str()).collect();
    let mut got = b.titles(true);
    want.sort();
    got.sort();
    assert_eq!((got.len(), &got), (40, &want));
    let focused = b
        .live(true)
        .iter()
        .filter(|w| w.1.states == [ACTIVATED])
        .count();
    assert_eq!(focused, 1);
    // the bar dies, the desktop goes on.
    drop(b);
    settle(&mut d.s);
    for w in &open {
        a.close(&mut d, w);
    }
    assert_eq!(d.s.toplevels().len(), 0);
}
