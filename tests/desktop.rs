//! clipboard, screen info and borders: the interfaces real programs want in order to start.

mod common;

use common::*;
use std::io::{Read, Write};
use std::os::fd::AsRawFd;
use zeppelin::binds::MainMod;
use zeppelin::compose::{self, BACKGROUND};
use zeppelin::config::{Action, Config};
use zeppelin::seat::Seat;
use zeppelin::server::Server;
use zeppelin::shell::Shell;
use zeppelin::vk::offscreen::Offscreen;
use zeppelin::vk::{Gpu, GpuKind};

const SIZE: (u32, u32) = (640, 360);

struct App {
    c: RawClient,
    device: u32,
    manager: u32,
    surface: u32,
}

struct Desk {
    s: Box<Server>,
    now: u64,
}

fn desk() -> Desk {
    let config = Config::default();
    let mut s = Server::new().unwrap();
    s.shell = Some(Box::new(Shell::new(&config, 0)));
    s.seat = Some(Box::new(Seat::new(&config.input).unwrap()));
    let mut d = Desk { s, now: 0 };
    d.step();
    d
}

/// names in the registry: interface -> (name, version).
fn globals(c: &mut RawClient) -> std::collections::HashMap<String, (u32, u32)> {
    let m = c.recv();
    m.iter()
        .filter(|m| m.id == 2 && m.op == 0)
        .map(|m| {
            (
                read_string(&m.body[1..]),
                (m.body[0], *m.body.last().unwrap()),
            )
        })
        .collect()
}

impl Desk {
    fn step(&mut self) {
        self.now += 3_000_000_000;
        self.s.step(self.now, SIZE);
        settle(&mut self.s);
    }

    fn app(&mut self) -> App {
        let mut c = connect(&mut self.s);
        let ids = c.bind_all();
        settle(&mut self.s);
        let g = globals(&mut c);
        let seat = c.bind(ids.registry, g["wl_seat"].0, "wl_seat", 7);
        let kb = c.id();
        c.send(seat, 1, &[kb]);
        let name = g["wl_data_device_manager"].0;
        let manager = c.bind(ids.registry, name, "wl_data_device_manager", 3);
        let device = c.id();
        c.send(manager, 1, &[device, seat]);
        let surface = c.window(&mut self.s, &ids);
        let pool = c.pool(&ids, &Shm::new(4096));
        let b = c.buffer(pool, 0, 32, 32, XRGB);
        c.attach(surface, b);
        c.commit(surface);
        settle(&mut self.s);
        self.step();
        c.recv();
        App {
            c,
            device,
            manager,
            surface,
        }
    }

    fn act(&mut self, a: Action) {
        self.s.act(&a);
        settle(&mut self.s);
    }
}

impl App {
    /// puts a source with the given types on the clipboard.
    fn copy(&mut self, s: &mut Server, types: &[&str]) -> u32 {
        let source = self.c.id();
        self.c.send(self.manager, 0, &[source]);
        for t in types {
            self.c.send(source, 0, &string(t));
        }
        self.c.send(self.device, 1, &[source, 0]);
        settle(s);
        source
    }

    /// the last announced clipboard: offer id (0 empty) and its types.
    fn selection(&mut self) -> Option<(u32, Vec<String>)> {
        let m = self.c.recv();
        assert_eq!(error_of(&m), None);
        let last = m.iter().rfind(|m| (m.id, m.op) == (self.device, 5))?;
        let id = last.body[0];
        let types = m.iter().filter(|m| m.id == id && m.op == 0 && id != 0);
        Some((id, types.map(|m| read_string(&m.body)).collect()))
    }

    fn paste(&mut self, s: &mut Server, offer: u32, mime: &str) -> std::io::PipeReader {
        let (r, w) = std::io::pipe().unwrap();
        self.c.send_fd(offer, 1, &string(mime), w.as_raw_fd());
        drop(w);
        settle(s);
        r
    }
}

fn read_end(mut r: std::io::PipeReader) -> Vec<u8> {
    let mut out = Vec::new();
    r.read_to_end(&mut out).unwrap();
    out
}

#[test]
fn copy_paste_between_two_clients() {
    let mut d = desk();
    let (mut a, mut b) = (d.app(), d.app());
    let source = b.copy(&mut d.s, &["text/plain", "text/html"]);
    assert_eq!(b.selection().unwrap().1, ["text/plain", "text/html"]);
    assert_eq!(a.selection(), None, "odakta olmayan panodan haberdar olmaz");
    d.act(Action::FocusColumnLeft);
    let (offer, types) = a.selection().unwrap();
    assert_eq!(types, ["text/plain", "text/html"]);
    let r = a.paste(&mut d.s, offer, "text/plain");
    let (msgs, fds) = b.c.recv_with_fds();
    let send = msgs.iter().find(|m| (m.id, m.op) == (source, 1)).unwrap();
    assert_eq!(read_string(&send.body), "text/plain");
    std::fs::File::from(fds.into_iter().next().unwrap())
        .write_all("ığüşöç".as_bytes())
        .unwrap();
    assert_eq!(read_end(r), "ığüşöç".as_bytes());
    // a type that wasn't announced: the reader gets empty data and doesn't wait.
    assert_eq!(read_end(a.paste(&mut d.s, offer, "image/png")), b"");
}

#[test]
fn unfocused_client_cannot_read_or_set() {
    let mut d = desk();
    let (mut a, mut b) = (d.app(), d.app());
    let source = b.copy(&mut d.s, &["text/plain"]);
    let (offer, _) = b.selection().unwrap();
    d.act(Action::FocusColumnLeft);
    a.selection();
    let r = b.paste(&mut d.s, offer, "text/plain");
    assert_eq!(read_end(r), b"");
    // b without focus can't change the clipboard; its source is cancelled.
    let other = b.copy(&mut d.s, &["x"]);
    let m = b.c.recv();
    assert!(m.contains(&msg(other, 2, &[])), "{m:?}");
    assert!(!m.contains(&msg(source, 2, &[])));
    assert_eq!(a.selection(), None);
    // when a puts a new one, b's is cancelled.
    a.copy(&mut d.s, &["y"]);
    assert!(b.c.recv().contains(&msg(source, 2, &[])));
    assert_eq!(a.selection().unwrap().1, ["y"]);
}

#[test]
fn owner_death_clears_the_clipboard() {
    let mut d = desk();
    let (mut a, mut b) = (d.app(), d.app());
    b.copy(&mut d.s, &["text/plain"]);
    d.act(Action::FocusColumnLeft);
    let (offer, _) = a.selection().unwrap();
    drop(b);
    settle(&mut d.s);
    d.step();
    assert_eq!(a.selection(), Some((0, vec![])));
    assert_eq!(
        read_end(a.paste(&mut d.s, offer, "text/plain")),
        b"",
        "old offer is dead"
    );
    let s = a.copy(&mut d.s, &["z"]);
    a.c.send(s, 1, &[]); // the source is destroyed
    settle(&mut d.s);
    assert_eq!(a.selection().unwrap().0, 0);
}

#[test]
fn drag_is_cancelled_and_sources_are_single_use() {
    let mut d = desk();
    let mut a = d.app();
    let source = a.c.id();
    a.c.send(a.manager, 0, &[source]);
    a.c.send(a.device, 0, &[source, a.surface, 0, 0]);
    settle(&mut d.s);
    assert!(a.c.recv().contains(&msg(source, 2, &[])));
    let used = a.copy(&mut d.s, &["t"]);
    a.c.send(a.device, 1, &[used, 0]);
    settle(&mut d.s);
    assert_eq!(error_of(&a.c.recv()), Some((a.device, 1)));
}

#[test]
fn no_fd_leaks_on_refused_paste() {
    let count = || std::fs::read_dir("/proc/self/fd").unwrap().count();
    let mut d = desk();
    let (mut a, mut b) = (d.app(), d.app());
    b.copy(&mut d.s, &["text/plain"]);
    let (offer, _) = b.selection().unwrap();
    d.act(Action::FocusColumnLeft);
    a.selection();
    let before = count();
    for _ in 0..50 {
        drop(b.paste(&mut d.s, offer, "text/plain"));
        drop(b.paste(&mut d.s, offer, "yok"));
    }
    assert_eq!(count(), before);
}

#[test]
fn output_describes_the_window() {
    let mut d = desk();
    let mut a = d.app();
    a.c.send(1, 1, &[a.c.next_id]);
    let registry = a.c.id();
    settle(&mut d.s);
    let m = a.c.recv();
    let find = |n: &str| {
        m.iter()
            .find(|m| m.id == registry && read_string(&m.body[1..]) == n)
            .unwrap()
            .body[0]
    };
    let (out, xdg) = (find("wl_output"), find("zxdg_output_manager_v1"));
    let output = a.c.bind(registry, out, "wl_output", 4);
    let manager = a.c.bind(registry, xdg, "zxdg_output_manager_v1", 3);
    let logical = a.c.id();
    a.c.send(manager, 1, &[logical, output]);
    settle(&mut d.s);
    let m = a.c.recv();
    assert!(m.contains(&msg(output, 1, &[3, 640, 360, 60_000])));
    assert!(m.contains(&msg(output, 3, &[1])));
    assert!(
        m.contains(&msg(a.surface, 0, &[output])),
        "an open window learns the screen"
    );
    assert!(m.contains(&msg(logical, 1, &[640, 360])));
    d.now += 1;
    d.s.step(d.now, (800, 600));
    settle(&mut d.s);
    let m = a.c.recv();
    assert!(m.contains(&msg(output, 1, &[3, 800, 600, 60_000])));
    assert!(m.contains(&msg(logical, 1, &[800, 600])));
}

#[test]
fn decoration_is_server_side() {
    for (no_csd, mode) in [(true, 2), (false, 1)] {
        let mut d = desk();
        d.s.prefer_no_csd = no_csd;
        let mut a = d.app();
        a.c.send(1, 1, &[a.c.next_id]);
        let registry = a.c.id();
        settle(&mut d.s);
        let m = a.c.recv();
        let name = m
            .iter()
            .find(|m| m.id == registry && read_string(&m.body[1..]) == "zxdg_decoration_manager_v1")
            .unwrap()
            .body[0];
        let manager = a.c.bind(registry, name, "zxdg_decoration_manager_v1", 1);
        let deco = a.c.id();
        a.c.send(manager, 1, &[deco, a.surface + 2]);
        a.c.send(deco, 1, &[1]); // even if the client wants to draw its own
        settle(&mut d.s);
        let got: Vec<_> = a.c.recv().into_iter().filter(|m| m.id == deco).collect();
        assert_eq!(got, [msg(deco, 0, &[mode]), msg(deco, 0, &[mode])]);
    }
}

#[test]
fn tiled_states_reach_new_clients() {
    let mut d = desk();
    let mut c = connect(&mut d.s);
    let ids = c.bind_all();
    settle(&mut d.s);
    let g = globals(&mut c);
    assert_eq!(g["xdg_wm_base"].1, 3);
    let wm = c.bind(ids.registry, g["xdg_wm_base"].0, "xdg_wm_base", 3);
    let surface = c.surface(&ids);
    let (xdg, top) = (c.id(), c.id());
    c.send(wm, 2, &[xdg, surface]);
    c.send(xdg, 1, &[top]);
    c.commit(surface);
    settle(&mut d.s);
    let m = c.recv();
    let conf = m.iter().find(|m| (m.id, m.op) == (top, 0)).unwrap();
    assert_eq!(conf.body, [640, 360, 20, 4, 5, 6, 7, 8]);
}

#[test]
fn huge_type_list_does_not_kill_the_next_window() {
    let mut d = desk();
    let (mut a, mut b) = (d.app(), d.app());
    // a source whose announcement alone fills the 64 KiB output buffer.
    let source = b.c.id();
    b.c.send(b.manager, 0, &[source]);
    b.c.send(source, 0, &string("text/plain"));
    let mut left = 65536 - 24 - 24;
    while left >= 16 {
        let size = if left < 4096 + 16 {
            left.min(4080)
        } else {
            4096
        };
        b.c.send(source, 0, &string(&"x".repeat(size - 12 - 1)));
        settle(&mut d.s);
        left -= size;
    }
    b.c.send(b.device, 1, &[source, 0]);
    settle(&mut d.s);
    b.c.recv();
    assert_eq!(d.s.client_count(), 2);
    d.act(Action::FocusColumnLeft);
    assert_eq!(d.s.client_count(), 2);
    let (_, types) = a.selection().unwrap();
    assert_eq!(types[0], "text/plain");
}

#[test]
fn new_cursor_size_keeps_the_frame_in_flight_valid() {
    let gpu = Gpu::new(GpuKind::Llvmpipe, &[], true).unwrap();
    let mut target = Offscreen::new(&gpu, SIZE.0, SIZE.1).unwrap();
    let mut d = desk();
    let mut config = Config::default();
    d.s.configure(&config, MainMod::Alt);
    d.s.with_seat(|seat, s| seat.motion(s, 50.0, 50.0, 1));
    let f = compose::frame(&mut d.s, &gpu, SIZE);
    assert!(!f.draws.is_empty());
    config.cursor.size *= 2;
    d.s.configure(&config, MainMod::Alt); // the draw thread has not yet recorded the frame
    target
        .render(&f.uploads, &f.foreign, &f.draws, BACKGROUND)
        .unwrap();
    assert_eq!(gpu.validation_errors(), 0);
}
