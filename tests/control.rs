//! clipboard manager (`ext_data_control`): sees, reads and changes without looking at focus.

mod common;

use common::*;
use std::io::{Read, Write};
use std::os::fd::AsRawFd;
use zeppelin::config::Config;
use zeppelin::permit::Answer;
use zeppelin::seat::Seat;
use zeppelin::server::Server;
use zeppelin::shell::Shell;

struct Desk {
    s: Box<Server>,
    now: u64,
}

struct App {
    c: RawClient,
    data: u32,
    device: u32,
    primaries: u32,
    primary: u32,
}

struct Manager {
    c: RawClient,
    id: u32,
    device: u32,
}

const OFFER: u32 = 0;
const SELECTION: u32 = 1;
const PRIMARY: u32 = 3;

fn desk() -> Desk {
    let config = Config::default();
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
        self.s.step(self.now, (640, 360));
        settle(&mut self.s);
    }

    /// the windowed application that took focus.
    fn app(&mut self) -> App {
        let mut c = connect(&mut self.s);
        let ids = c.bind_all();
        settle(&mut self.s);
        let seat = c.bind(ids.registry, 5, "wl_seat", 7);
        let data = c.bind(ids.registry, 7, "wl_data_device_manager", 3);
        let name = "zwp_primary_selection_device_manager_v1";
        let primaries = c.bind(ids.registry, 16, name, 1);
        let (device, primary) = (c.id(), c.id());
        c.send(data, 1, &[device, seat]);
        c.send(primaries, 1, &[primary, seat]);
        let surface = c.window(&mut self.s, &ids);
        let pool = c.pool(&ids, &Shm::new(4096));
        let b = c.buffer(pool, 0, 8, 8, XRGB);
        c.attach(surface, b);
        c.commit(surface);
        settle(&mut self.s);
        self.step();
        c.recv();
        App {
            c,
            data,
            device,
            primaries,
            primary,
        }
    }

    fn manager(&mut self) -> Manager {
        let mut c = connect(&mut self.s);
        let registry = c.id();
        c.send(1, 1, &[registry]);
        let seat = c.bind(registry, 5, "wl_seat", 7);
        let id = c.bind(registry, 22, "ext_data_control_manager_v1", 1);
        let device = c.id();
        c.send(id, 1, &[device, seat]);
        settle(&mut self.s);
        Manager { c, id, device }
    }
}

impl App {
    fn copy(&mut self, d: &mut Desk, primary: bool, mime: &str) -> u32 {
        let source = self.c.id();
        let (manager, device, op) = match primary {
            true => (self.primaries, self.primary, 0),
            false => (self.data, self.device, 1),
        };
        self.c.send(manager, 0, &[source]);
        self.c.send(source, 0, &string(mime));
        self.c.send(device, op, &[source, 0]);
        settle(&mut d.s);
        source
    }
}

impl Manager {
    fn copy(&mut self, d: &mut Desk, op: u32, mime: &str) -> u32 {
        let source = self.c.id();
        self.c.send(self.id, 0, &[source]);
        self.c.send(source, 0, &string(mime));
        self.c.send(self.device, op, &[source]);
        settle(&mut d.s);
        source
    }

    /// last content announced: the offer and types; `Some((0, []))` if empty.
    fn latest(&mut self, d: &mut Desk, op: u32) -> Option<(u32, Vec<String>)> {
        settle(&mut d.s);
        let m = self.c.recv();
        assert_eq!(error_of(&m), None);
        latest(&m, self.device, op)
    }
}

fn latest(m: &[Msg], device: u32, op: u32) -> Option<(u32, Vec<String>)> {
    let id = m.iter().rfind(|m| (m.id, m.op) == (device, op))?.body[0];
    let types = m.iter().filter(|m| m.id == id && m.op == OFFER && id != 0);
    Some((id, types.map(|m| read_string(&m.body)).collect()))
}

/// the writer answers; the reader returns what it received.
fn deliver(owner: &mut RawClient, r: std::io::PipeReader, text: &str) -> String {
    let (_, fds) = owner.recv_with_fds();
    for fd in fds {
        std::fs::File::from(fd).write_all(text.as_bytes()).unwrap();
    }
    let (mut r, mut out) = (r, String::new());
    r.read_to_string(&mut out).unwrap();
    out
}

#[test]
fn manager_sees_every_copy() {
    let mut d = desk();
    let mut a = d.app();
    a.copy(&mut d, false, "text/a");
    let mut m = d.manager();
    let all = m.c.recv();
    assert_eq!(latest(&all, m.device, SELECTION).unwrap().1, ["text/a"]);
    assert_eq!(latest(&all, m.device, PRIMARY), Some((0, vec![])));
    a.copy(&mut d, true, "text/b");
    assert_eq!(m.latest(&mut d, PRIMARY).unwrap().1, ["text/b"]);
    a.copy(&mut d, false, "text/c");
    assert_eq!(m.latest(&mut d, SELECTION).unwrap().1, ["text/c"]);
    // a focus change is not an event for the manager.
    d.app();
    assert_eq!(m.latest(&mut d, SELECTION), None);
    // empties when its owner dies.
    drop(a);
    assert_eq!(m.latest(&mut d, SELECTION), Some((0, vec![])));
}

#[test]
fn manager_reads_without_focus() {
    let mut d = desk();
    let mut a = d.app();
    a.copy(&mut d, false, "text/plain");
    let _other = d.app(); // focus is now on someone else
    let mut m = d.manager();
    let (offer, _) = m.latest(&mut d, SELECTION).unwrap();
    let (r, w) = std::io::pipe().unwrap();
    m.c.send_fd(offer, 0, &string("text/plain"), w.as_raw_fd());
    drop(w);
    settle(&mut d.s);
    assert_eq!(deliver(&mut a.c, r, "ığü"), "ığü");
}

#[test]
fn manager_sets_the_clipboard_for_the_focused_app() {
    let mut d = desk();
    let mut a = d.app();
    let mut m = d.manager();
    let source = m.copy(&mut d, 0, "text/eski");
    let all = a.c.recv();
    let id = all
        .iter()
        .rfind(|x| (x.id, x.op) == (a.device, 5))
        .unwrap()
        .body[0];
    let (r, w) = std::io::pipe().unwrap();
    a.c.send_fd(id, 1, &string("text/eski"), w.as_raw_fd());
    drop(w);
    settle(&mut d.s);
    assert_eq!(deliver(&mut m.c, r, "geçmiş"), "geçmiş");
    let _ = source;
    // the middle-button clipboard too; an empty source clears it.
    m.copy(&mut d, 2, "text/orta");
    let all = a.c.recv();
    let set = all
        .iter()
        .rfind(|x| (x.id, x.op) == (a.primary, 1))
        .unwrap();
    assert_ne!(set.body[0], 0);
    m.c.send(m.device, 0, &[0]);
    settle(&mut d.s);
    let all = a.c.recv();
    let set = all.iter().rfind(|x| (x.id, x.op) == (a.device, 5)).unwrap();
    assert_eq!(set.body[0], 0);
}

#[test]
fn manager_and_app_sources_replace_each_other() {
    let mut d = desk();
    let mut a = d.app();
    let mut m = d.manager();
    let theirs = a.copy(&mut d, false, "a");
    let ours = m.copy(&mut d, 0, "b");
    assert!(a.c.recv().contains(&msg(theirs, 2, &[])));
    // it also sees what it put itself.
    let (_, types) = m.latest(&mut d, SELECTION).unwrap();
    assert_eq!(types, ["b"]);
    a.copy(&mut d, false, "c");
    settle(&mut d.s);
    assert!(m.c.recv().contains(&msg(ours, 1, &[])));
}

#[test]
fn manager_death_clears_only_its_own() {
    let mut d = desk();
    let mut a = d.app();
    let mut m = d.manager();
    a.copy(&mut d, false, "a");
    m.copy(&mut d, 2, "b");
    a.c.recv();
    drop(m);
    settle(&mut d.s);
    d.step();
    let all = a.c.recv();
    let of = |device, op| all.iter().rfind(|x| (x.id, x.op) == (device, op));
    assert_eq!(of(a.primary, 1).unwrap().body, [0]);
    assert!(of(a.device, 5).is_none());
    let mut m = d.manager();
    assert_eq!(m.latest(&mut d, SELECTION).unwrap().1, ["a"]);
}

#[test]
fn data_control_errors() {
    let mut d = desk();
    let mut m = d.manager();
    let s = m.copy(&mut d, 0, "a");
    m.c.send(m.device, 2, &[s]);
    settle(&mut d.s);
    assert_eq!(error_of(&m.c.recv()), Some((m.device, 1)));
    let mut m = d.manager();
    let s = m.copy(&mut d, 0, "a");
    m.c.send(s, 0, &string("b"));
    settle(&mut d.s);
    assert_eq!(error_of(&m.c.recv()), Some((s, 1)));
    // a dropped device no longer hears.
    let mut m = d.manager();
    m.c.send(m.device, 1, &[]);
    settle(&mut d.s);
    m.c.recv();
    let mut a = d.app();
    a.copy(&mut d, false, "x");
    assert_eq!(m.c.recv(), []);
}

// ---- izin ----

/// the manager's request to read from `offer`; the readable end of the pipe.
fn ask_read(m: &mut Manager, offer: u32) -> std::io::PipeReader {
    let (r, w) = std::io::pipe().unwrap();
    m.c.send_fd(offer, 0, &string("text/plain"), w.as_raw_fd());
    r
}

/// written but still open? `Some(text)`: closed.
fn closed(r: &std::io::PipeReader) -> bool {
    let mut p = libc::pollfd {
        fd: r.as_raw_fd(),
        events: libc::POLLIN,
        revents: 0,
    };
    unsafe { libc::poll(&mut p, 1, 0) };
    p.revents & libc::POLLHUP != 0
}

/// a copied text, and an unrecognized manager that saw it.
fn stranger() -> (Desk, App, Manager, u32) {
    let mut d = desk();
    d.s.permits = asking();
    let mut a = d.app();
    a.copy(&mut d, false, "text/plain");
    a.c.recv();
    let mut m = d.manager();
    let (offer, types) = m.latest(&mut d, SELECTION).unwrap();
    assert_eq!(types, ["text/plain"], "offer is visible without asking");
    (d, a, m, offer)
}

#[test]
fn reading_the_clipboard_asks_once() {
    let (mut d, mut a, mut m, offer) = stranger();
    let r = ask_read(&mut m, offer);
    settle(&mut d.s);
    d.step();
    assert!(d.s.prompt.is_open());
    assert!(!closed(&r), "waiting for a reply");
    assert!(a.c.recv_with_fds().1.is_empty(), "sahibine istek gitmedi");
    answer(&mut d.s, Answer::Once);
    d.step();
    assert_eq!(deliver(&mut a.c, r, "gizli"), "gizli");
    let r = ask_read(&mut m, offer);
    settle(&mut d.s);
    assert!(!d.s.prompt.is_open(), "bir kez sorulur");
    assert_eq!(deliver(&mut a.c, r, "yine"), "yine");
}

#[test]
fn copying_never_asks() {
    let (mut d, mut a, mut m, _) = stranger();
    let source = m.copy(&mut d, 0, "text/plain");
    d.step();
    assert!(!d.s.prompt.is_open());
    assert_eq!(latest(&a.c.recv(), a.device, 5).unwrap().1, ["text/plain"]);
    // reading one's own copy is not asked either.
    let (offer, _) = m.latest(&mut d, SELECTION).unwrap();
    let r = ask_read(&mut m, offer);
    settle(&mut d.s);
    d.step();
    assert!(!d.s.prompt.is_open());
    assert_eq!(deliver(&mut m.c, r, "benim"), "benim");
    let _ = source;
}

#[test]
fn denied_reader_gets_nothing() {
    let (mut d, mut a, mut m, offer) = stranger();
    let r = ask_read(&mut m, offer);
    settle(&mut d.s);
    d.step();
    answer(&mut d.s, Answer::Deny);
    d.step();
    assert_eq!(deliver(&mut a.c, r, "gizli"), "");
    let r = ask_read(&mut m, offer);
    settle(&mut d.s);
    assert!(closed(&r), "a refusal is valid for the whole process");
}

#[test]
fn waiting_reads_are_bounded() {
    let (mut d, _a, mut m, offer) = stranger();
    let all: Vec<_> = (0..20).map(|_| ask_read(&mut m, offer)).collect();
    settle(&mut d.s);
    d.step();
    assert_eq!(all.iter().filter(|r| !closed(r)).count(), 16);
    // when the client dies, everything closes, and the request goes out.
    drop(m);
    settle(&mut d.s);
    d.step();
    assert!(all.iter().all(closed));
    assert!(!d.s.prompt.is_open());
}

/// if the clipboard changed while waiting for a reply, the old offer is read as empty.
#[test]
fn clipboard_changed_while_asking() {
    let (mut d, mut a, mut m, offer) = stranger();
    let r = ask_read(&mut m, offer);
    settle(&mut d.s);
    d.step();
    a.copy(&mut d, false, "text/plain");
    answer(&mut d.s, Answer::Once);
    d.step();
    assert_eq!(deliver(&mut a.c, r, "yeni"), "");
}
