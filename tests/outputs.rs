//! per-screen protocols: `wl_output`, layers, frame permission, workspace groups, IPC,
//! capture, picker, drag, popup.

mod common;

use common::*;
use serde_json::{Value, json};
use std::io::{Read, Write};
use std::os::unix::net::UnixStream;
use std::sync::Arc;
use zeppelin::backend::{Mode, OutputInfo};
use zeppelin::capture::Source;
use zeppelin::compose;
use zeppelin::config::{Action, Config};
use zeppelin::picker::Kinds;
use zeppelin::screens::{OutputId, Side};
use zeppelin::seat::Seat;
use zeppelin::server::Server;
use zeppelin::shell::Shell;
use zeppelin::vk::offscreen::Offscreen;
use zeppelin::vk::{Gpu, GpuKind, Pass};

type Ptr = *mut zeppelin::abi::Surface;

const A: (&str, u32, u32) = ("A-1", 640, 480);
const B: (&str, u32, u32) = ("B-1", 800, 600);
const CONFIG: &str = r#"
layout { gaps 0; struts { left 0; right 0; top 0; bottom 0; }; default-column-width { proportion 1.0; }; }
input { focus-follows-mouse; }
output "A-1" { position x=0 y=0; }
output "B-1" { position x=640 y=0; }
"#;
/// points inside the screens.
const IN_A: (f64, f64) = (300.0, 300.0);
const IN_B: (f64, f64) = (1000.0, 300.0);

fn info((name, width, height): (&str, u32, u32)) -> OutputInfo {
    let mode = Mode {
        width,
        height,
        mhz: 60_000,
    };
    OutputInfo {
        name: name.into(),
        make: "Yapımcı".into(),
        model: "Model".into(),
        mm: (340, 190),
        mode,
        modes: vec![mode],
        ..OutputInfo::default()
    }
}

struct Desk {
    s: Box<Server>,
    c: RawClient,
    ids: Ids,
    shm: Shm,
    pool: u32,
    used: i32,
    gpu: Arc<Gpu>,
    now: u64,
    log: Vec<Msg>,
}

struct Win {
    surface: u32,
    xdg: u32,
    ptr: Ptr,
}

fn desk() -> Desk {
    let gpu = Gpu::new(GpuKind::Llvmpipe, &[], true).unwrap();
    let mut s = Server::new().unwrap();
    let (config, _) = Config::parse(CONFIG).unwrap();
    s.shell = Some(Box::new(Shell::new(&config, 0)));
    s.seat = Some(Box::new(Seat::new(&config.input).unwrap()));
    s.set_outputs(&[info(A), info(B)]);
    let mut c = connect(&mut s);
    let ids = c.bind_all();
    let shm = Shm::new(1 << 23);
    let pool = c.pool(&ids, &shm);
    let mut d = Desk {
        s,
        c,
        ids,
        shm,
        pool,
        used: 0,
        gpu,
        now: 0,
        log: Vec::new(),
    };
    d.read();
    d
}

impl Desk {
    fn plug(&mut self, all: &[(&str, u32, u32)]) {
        let infos: Vec<_> = all.iter().map(|&o| info(o)).collect();
        self.s.set_outputs(&infos);
        self.step();
    }

    fn read(&mut self) {
        settle(&mut self.s);
        let m = self.c.recv();
        assert_eq!(error_of(&m), None);
        self.log.extend(m);
    }

    /// what arrived for `id` since the last `read`; the log is emptied.
    fn take(&mut self, id: u32) -> Vec<(u32, Vec<u32>)> {
        self.read();
        let all = std::mem::take(&mut self.log);
        let mine = all.into_iter().filter(|m| m.id == id);
        mine.map(|m| (m.op, m.body)).collect()
    }

    fn step(&mut self) {
        self.read();
        for _ in 0..2 {
            self.now += 3_000_000_000;
            self.s.advance(self.now);
        }
        self.read();
    }

    fn id(&self, name: &str) -> OutputId {
        let all = self.s.shell.as_ref().unwrap().outputs();
        all.iter().find(|s| s.info.name == name).unwrap().id
    }

    /// the screen's image.
    fn draw(&mut self, (name, w, h): (&str, u32, u32)) -> Vec<u8> {
        let id = self.id(name);
        let f = compose::frame_on(&mut self.s, &self.gpu, id).unwrap();
        let mut target = Offscreen::new(&self.gpu, w, h).unwrap();
        let pass = Pass {
            uploads: &f.uploads,
            foreign: &f.foreign,
            draws: &f.draws,
            clear: compose::BACKGROUND,
            damage: None,
        };
        let out = target.render_with(&pass, &f.shots).unwrap();
        self.s.finish_captures();
        self.read();
        out
    }

    fn mouse(&mut self, (x, y): (f64, f64)) {
        self.s.with_seat(|seat, s| seat.motion(s, x, y, 1));
        self.read();
    }

    fn button(&mut self, down: bool) {
        self.s.with_seat(|seat, s| seat.button(s, 272, down, 2));
        self.read();
    }

    fn buffer(&mut self, w: i32, h: i32, gray: u8) -> u32 {
        self.shm
            .write(self.used as u64, &vec![gray; (w * h * 4) as usize]);
        let b = self.c.buffer(self.pool, self.used, w, h, XRGB);
        self.used += w * h * 4;
        b
    }

    fn output(&mut self, name: &str) -> u32 {
        let id = self.id(name).0;
        let global = if id == 1 { 8 } else { 1000 + id };
        self.c.bind(self.ids.registry, global, "wl_output", 4)
    }

    /// the window filling the screen the mouse is on.
    fn window(&mut self, at: (f64, f64), gray: u8) -> Win {
        self.mouse(at);
        let surface = self.c.surface(&self.ids);
        let (xdg, top) = (self.c.id(), self.c.id());
        self.c.send(self.ids.wm_base, 2, &[xdg, surface]);
        self.c.send(xdg, 1, &[top]);
        self.c.commit(surface);
        self.read();
        let ptr = *self.s.surfaces().last().unwrap();
        let ack = self.take(xdg);
        self.c.send(xdg, 4, &ack[0].1);
        let (w, h) = if at == IN_A { (640, 480) } else { (800, 600) };
        let b = self.buffer(w, h, gray);
        self.c.attach(surface, b);
        self.c.commit(surface);
        self.read();
        self.step();
        Win { surface, xdg, ptr }
    }

    /// a 20-pixel bar on the screen. `output`: the `wl_output` object.
    fn bar(&mut self, output: u32) -> (u32, u32) {
        let shell = self.c.bind(self.ids.registry, 18, "zwlr_layer_shell_v1", 4);
        let surface = self.c.surface(&self.ids);
        let id = self.c.id();
        let mut args = vec![id, surface, output, 2];
        args.extend(string("bar"));
        self.c.send(shell, 0, &args);
        self.c.send(id, 0, &[0, 20]);
        self.c.send(id, 1, &[1 | 4 | 8]);
        self.c.send(id, 2, &[20]);
        self.c.commit(surface);
        self.read();
        (surface, id)
    }

    /// shows the bar at the reported size; returns the size.
    fn show_bar(&mut self, (surface, id): (u32, u32)) -> (i32, i32) {
        let e = self.take(id);
        let [serial, w, h] = e.last().unwrap().1[..] else {
            panic!("{e:?}")
        };
        self.c.send(id, 6, &[serial]);
        let b = self.buffer(w as i32, h as i32, 200);
        self.c.attach(surface, b);
        self.c.commit(surface);
        self.step();
        (w as i32, h as i32)
    }

    fn place(&self, w: &Win) -> Option<(f64, f64)> {
        self.s.shell.as_ref().unwrap().position_of(w.ptr)
    }

    fn ask(&mut self, request: Value) -> Value {
        let path = self.s.ipc.as_ref().unwrap().path().to_owned();
        let mut stream = UnixStream::connect(path).unwrap();
        stream.set_nonblocking(true).unwrap();
        writeln!(stream, "{request}").unwrap();
        settle(&mut self.s);
        let mut text = String::new();
        let _ = stream.read_to_string(&mut text);
        serde_json::from_str::<Value>(text.lines().next().unwrap()).unwrap()["Ok"].clone()
    }
}

fn ops(e: &[(u32, Vec<u32>)]) -> Vec<u32> {
    e.iter().map(|e| e.0).collect()
}

#[test]
fn outputs_come_and_go() {
    let mut d = desk();
    let outputs = |e: Vec<(u32, Vec<u32>)>| -> Vec<u32> {
        let is = |b: &[u32]| read_string(&b[1..]) == "wl_output";
        let new = e.iter().filter(|e| e.0 == 0 && is(&e.1));
        new.map(|e| e.1[0]).collect()
    };
    let registry = d.ids.registry;
    assert_eq!(outputs(d.take(registry)), [8, 1002]);
    let b = d.output("B-1");
    let xdg = d.c.bind(registry, 9, "zxdg_output_manager_v1", 3);
    let logical = d.c.id();
    d.c.send(xdg, 1, &[logical, b]);
    d.read();
    let log = std::mem::take(&mut d.log);
    let of = |id: u32, op: u32| log.iter().find(|m| (m.id, m.op) == (id, op)).unwrap();
    assert_eq!(of(b, 0).body[..4], [640, 0, 340, 190]);
    assert_eq!(of(b, 1).body, [3, 800, 600, 60_000]);
    assert_eq!(read_string(&of(b, 4).body), "B-1");
    assert_eq!(of(logical, 0).body, [640, 0]);
    assert_eq!(of(logical, 1).body, [800, 600]);

    d.plug(&[A]);
    let log = std::mem::take(&mut d.log);
    assert!(log.contains(&msg(registry, 1, &[1002])));
    assert!(!log.iter().any(|m| m.id == b || m.id == logical));
    d.plug(&[A, B]);
    assert_eq!(outputs(d.take(registry)), [1003], "yeni numara");
    // when the mode changes only that screen's objects hear.
    let (a, b) = (d.output("A-1"), d.output("B-1"));
    d.read();
    d.log.clear();
    d.plug(&[A, ("B-1", 1024, 768)]);
    let log = std::mem::take(&mut d.log);
    assert!(log.contains(&msg(b, 1, &[3, 1024, 768, 60_000])));
    assert!(!log.iter().any(|m| m.id == a));
}

/// xwayland-satellite passes on the last mode's size when the logical size arrives: if that came first, X11
/// games would see the previous mode.
#[test]
fn mode_change_is_told_mode_first_and_done_last() {
    let mut d = desk();
    let b = d.output("B-1");
    let xdg = d.c.bind(d.ids.registry, 9, "zxdg_output_manager_v1", 3);
    let logical = d.c.id();
    d.c.send(xdg, 1, &[logical, b]);
    d.read();
    d.log.clear();
    d.plug(&[A, ("B-1", 1024, 768)]);
    let log = std::mem::take(&mut d.log);
    let mine = log.iter().filter(|m| m.id == b || m.id == logical);
    let told: Vec<_> = mine.map(|m| (m.id, m.op, m.body.clone())).collect();
    let expected = [
        (b, 1, vec![3, 1024, 768, 60_000]),
        (logical, 1, vec![1024, 768]),
        (b, 2, vec![]),
    ];
    assert_eq!(told, expected);
}

/// Noctalia asks for a screen's logical size if it saw `zxdg_output_manager_v1` before it.
#[test]
fn outputs_are_announced_after_everything_else() {
    let mut d = desk();
    let registry = d.c.id();
    d.c.send(1, 1, &[registry]);
    let all = d.take(registry);
    let names: Vec<String> = all.iter().map(|m| read_string(&m.1[1..])).collect();
    let first = names.iter().position(|n| n == "wl_output").unwrap();
    assert!(names[first..].iter().all(|n| n == "wl_output"), "{names:?}");
    assert_eq!(names.len() - first, 2);
}

#[test]
fn late_bind_of_a_removed_output_is_harmless() {
    let mut d = desk();
    d.plug(&[A]);
    let registry = d.ids.registry;
    let gone = d.c.bind(registry, 1002, "wl_output", 4);
    let xdg = d.c.bind(registry, 9, "zxdg_output_manager_v1", 3);
    let logical = d.c.id();
    d.c.send(xdg, 1, &[logical, gone]);
    let (_, bar) = d.bar(gone);
    let log = std::mem::take(&mut d.log);
    let ids = |id: u32| log.iter().filter(|m| m.id == id).count();
    assert_eq!((ids(gone), ids(logical)), (0, 0));
    assert!(log.contains(&msg(bar, 1, &[])), "the layer closes at once");
    d.c.send(gone, 0, &[]);
    d.read();
    // a screen that never existed is still an error.
    d.c.bind(registry, 1077, "wl_output", 4);
    settle(&mut d.s);
    assert!(error_of(&d.c.recv()).is_some());
}

#[test]
fn surface_enters_and_leaves_outputs() {
    let mut d = desk();
    let (a, b) = (d.output("A-1"), d.output("B-1"));
    let w = d.window(IN_A, 80);
    d.draw(A);
    let crossing = |e: Vec<(u32, Vec<u32>)>| -> Vec<(u32, u32)> {
        let e = e.into_iter().filter(|e| e.0 < 2);
        e.map(|e| (e.0, e.1[0])).collect()
    };
    let e = d.take(w.surface);
    assert_eq!(crossing(e), [(0, a)]);
    d.s.act(&Action::MoveToMonitor(Side::Right));
    d.step();
    d.draw(A);
    d.draw(B);
    let e = d.take(w.surface);
    assert_eq!(crossing(e), [(1, a), (0, b)]);
    d.plug(&[A]);
    d.s.act(&Action::FocusWorkspace(1));
    d.step();
    d.draw(A);
    let e = d.take(w.surface);
    assert_eq!(crossing(e), [(1, b), (0, a)]);
}

#[test]
fn bar_on_every_output() {
    let mut d = desk();
    let (a, b) = (d.output("A-1"), d.output("B-1"));
    let (wa, wb) = (d.window(IN_A, 80), d.window(IN_B, 60));
    assert_eq!(
        (d.place(&wa), d.place(&wb)),
        (Some((0.0, 0.0)), Some((640.0, 0.0)))
    );
    let bar = d.bar(b);
    assert_eq!(d.show_bar(bar), (800, 20));
    assert_eq!(d.place(&wa), Some((0.0, 0.0)), "the other screen does not move");
    assert_eq!(d.place(&wb), Some((640.0, 20.0)));
    let bar = d.bar(a);
    assert_eq!(d.show_bar(bar), (640, 20));
    assert_eq!(d.place(&wa), Some((0.0, 20.0)));
    for o in [A, B] {
        let out = d.draw(o);
        assert_eq!(
            (out[0], out[(o.1 * 30 * 4) as usize]),
            (200, if o == A { 80 } else { 60 })
        );
    }
    // a layer that doesn't choose a screen goes to the active screen.
    d.mouse(IN_B);
    let free = d.bar(0);
    assert_eq!(d.show_bar(free).0, 800);
}

#[test]
fn layer_surface_closes_with_its_output() {
    let mut d = desk();
    let (a, b) = (d.output("A-1"), d.output("B-1"));
    let bars = [d.bar(a), d.bar(b)];
    d.log.clear();
    d.plug(&[A]);
    let log = std::mem::take(&mut d.log);
    assert!(log.contains(&msg(bars[1].1, 1, &[])));
    assert!(!log.iter().any(|m| m.id == bars[0].1));
    // a closed surface doesn't appear on the returning screen; the client opens a new one.
    d.plug(&[A, B]);
    d.c.commit(bars[1].0);
    d.step();
    assert!(!d.log.iter().any(|m| m.id == bars[1].1));
    d.c.send(bars[1].1, 7, &[]);
    d.read();
    // a layer opened with no screen settles on the first one that comes.
    d.plug(&[]);
    let waiting = d.bar(0);
    d.plug(&[B]);
    assert_eq!(d.show_bar(waiting), (800, 20));
}

#[test]
fn frame_callback_follows_the_output() {
    let mut d = desk();
    let (wa, wb) = (d.window(IN_A, 80), d.window(IN_B, 60));
    d.draw(A);
    d.draw(B);
    let ask = |d: &mut Desk, w: &Win| {
        let cb = d.c.id();
        d.c.send(w.surface, 3, &[cb]);
        d.c.commit(w.surface);
        d.read();
        cb
    };
    let (ca, cb) = (ask(&mut d, &wa), ask(&mut d, &wb));
    let (a, b) = (d.id("A-1"), d.id("B-1"));
    compose::frame_shown_on(&mut d.s, b, 5);
    d.read();
    let has = |d: &Desk, cb: u32| d.log.contains(&msg(cb, 0, &[5]));
    assert!(has(&d, cb) && !has(&d, ca));
    compose::frame_shown_on(&mut d.s, a, 5);
    d.read();
    assert!(has(&d, ca));
}

#[test]
fn workspace_groups_per_output() {
    let mut d = desk();
    let (a, b) = (d.output("A-1"), d.output("B-1"));
    let _w = d.window(IN_B, 60);
    d.log.clear();
    let manager = d.c.bind(d.ids.registry, 21, "ext_workspace_manager_v1", 1);
    d.read();
    let log = std::mem::take(&mut d.log);
    let new = |op: u32| -> Vec<u32> {
        let of = log.iter().filter(|m| (m.id, m.op) == (manager, op));
        of.map(|m| m.body[0]).collect()
    };
    let (groups, spaces) = (new(0), new(1));
    assert_eq!((groups.len(), spaces.len()), (2, 3));
    let bodies = |id: u32, op: u32| -> Vec<u32> {
        let of = log.iter().filter(|m| (m.id, m.op) == (id, op));
        of.map(|m| m.body[0]).collect()
    };
    assert_eq!(
        (bodies(groups[0], 1), bodies(groups[1], 1)),
        (vec![a], vec![b])
    );
    assert_eq!(bodies(groups[0], 3), spaces[..1]);
    assert_eq!(bodies(groups[1], 3), spaces[1..]);
    // each screen has its own active area.
    let states = |s: &u32| bodies(*s, 3);
    assert_eq!(
        spaces.iter().map(states).collect::<Vec<_>>(),
        [[1], [1], [0]]
    );
    // when a screen leaves, its filled area moves to the other group.
    d.plug(&[A]);
    let log = std::mem::take(&mut d.log);
    assert!(log.contains(&msg(groups[1], 4, &[spaces[1]])));
    assert!(log.contains(&msg(groups[0], 3, &[spaces[1]])));
    assert!(log.contains(&msg(groups[1], 5, &[])));
    // moving to another screen's area also changes the screen.
    d.plug(&[A, B]);
    d.mouse(IN_A);
    d.c.send(spaces[1], 1, &[]);
    d.c.send(manager, 0, &[]);
    d.read();
    let active = d.s.shell.as_ref().unwrap().active_output();
    assert_eq!(active, Some(d.id("B-1")));
}

#[test]
fn ipc_reports_both_outputs() {
    let mut d = desk();
    let dir = std::env::temp_dir().join(format!("zp-outputs-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    d.s.listen(Some(&dir.join("s"))).unwrap();
    d.s.open_ipc().unwrap();
    let _w = d.window(IN_B, 60);
    let all = d.ask(json!("Outputs"))["Outputs"].clone();
    assert_eq!(all.as_object().unwrap().len(), 2);
    let b = &all["B-1"];
    assert_eq!(
        (&b["logical"]["x"], &b["logical"]["width"]),
        (&json!(640), &json!(800))
    );
    assert_eq!(
        (&b["make"], &b["physical_size"]),
        (&json!("Yapımcı"), &json!([340, 190]))
    );
    assert_eq!(b["modes"][0]["refresh_rate"], 60_000);
    assert_eq!(
        d.ask(json!("FocusedOutput"))["FocusedOutput"]["name"],
        "B-1"
    );
    let spaces = d.ask(json!("Workspaces"))["Workspaces"].clone();
    let row = |s: &Value| {
        let flag = |k: &str| s[k].as_bool().unwrap();
        let output = s["output"].as_str().unwrap().to_owned();
        (
            output,
            s["idx"].as_u64().unwrap(),
            flag("is_active"),
            flag("is_focused"),
        )
    };
    let rows: Vec<_> = spaces.as_array().unwrap().iter().map(row).collect();
    let want = [
        ("A-1", 1, true, false),
        ("B-1", 1, true, true),
        ("B-1", 2, false, false),
    ];
    assert_eq!(rows, want.map(|(o, i, a, f)| (o.to_owned(), i, a, f)));
    // switching by number also makes the other screen active.
    let first = spaces[0]["id"].clone();
    d.ask(json!({ "Action": { "FocusWorkspace": { "reference": { "Id": first } } } }));
    assert_eq!(
        d.ask(json!("FocusedOutput"))["FocusedOutput"]["name"],
        "A-1"
    );
    d.plug(&[]);
    assert_eq!(d.ask(json!("FocusedOutput"))["FocusedOutput"], Value::Null);
    std::fs::remove_dir_all(&dir).unwrap();
}

struct Cam {
    sources: u32,
    manager: u32,
}

impl Desk {
    fn cam(&mut self) -> Cam {
        let r = self.ids.registry;
        let name = "ext_output_image_capture_source_manager_v1";
        Cam {
            sources: self.c.bind(r, 23, name, 1),
            manager: self.c.bind(r, 24, "ext_image_copy_capture_manager_v1", 1),
        }
    }

    fn session(&mut self, cam: &Cam, output: u32) -> u32 {
        let (source, session) = (self.c.id(), self.c.id());
        self.c.send(cam.sources, 0, &[source, output]);
        self.c.send(cam.manager, 0, &[session, source, 0]);
        self.read();
        session
    }

    fn capture(&mut self, session: u32, buffer: u32) -> u32 {
        let frame = self.c.id();
        self.c.send(session, 0, &[frame]);
        self.c.send(frame, 1, &[buffer]);
        self.c.send(frame, 3, &[]);
        self.read();
        frame
    }
}

#[test]
fn each_output_is_captured_alone() {
    let mut d = desk();
    let b = d.output("B-1");
    let _wins = [d.window(IN_A, 80), d.window(IN_B, 60)];
    d.mouse(IN_A); // the cursor is not captured but is visible on the screen
    let cam = d.cam();
    let session = d.session(&cam, b);
    let sizes = d.take(session);
    assert_eq!(sizes[0], (0, vec![800, 600]));
    let at = d.used as u64;
    let buffer = d.buffer(800, 600, 0);
    let frame = d.capture(session, buffer);
    d.draw(A);
    assert_eq!(d.take(frame), [], "the other screen's frame does not satisfy this");
    let screen = d.draw(B);
    assert_eq!(ops(&d.take(frame)), [0, 1, 2, 3]);
    let mut got = vec![0; 800 * 600 * 4];
    d.shm.read(at, &mut got);
    assert!(
        got.chunks(4)
            .zip(screen.chunks(4))
            .all(|(a, b)| a[..3] == b[..3])
    );
    assert_eq!(got[4 * 1000], 60);
}

#[test]
fn capture_stops_with_its_output() {
    const STOPPED: u32 = 5;
    let mut d = desk();
    let (a, b) = (d.output("A-1"), d.output("B-1"));
    let cam = d.cam();
    let sessions = [d.session(&cam, a), d.session(&cam, b)];
    let buffer = d.buffer(800, 600, 0);
    let frame = d.capture(sessions[1], buffer);
    d.log.clear();
    d.plug(&[A]);
    let log = std::mem::take(&mut d.log);
    assert!(log.contains(&msg(sessions[1], STOPPED, &[])));
    assert!(log.contains(&msg(frame, 4, &[2])), "neden: durdu");
    assert!(!log.iter().any(|m| m.id == sessions[0]));
    // a session opened with a left screen's object also ends at once.
    let late = d.session(&cam, b);
    assert!(ops(&d.take(late)).contains(&STOPPED));
}

#[test]
fn picker_lists_every_output() {
    let mut d = desk();
    let _wins = [d.window(IN_A, 80), d.window(IN_B, 60)];
    d.s.pick(Kinds::All, |_, _| {});
    d.step();
    let (spots, _) = d.s.picker.shown();
    let (a, b) = (d.id("A-1"), d.id("B-1"));
    assert_eq!(
        (spots[0].0, spots[1].0),
        (Source::Output(a), Source::Output(b))
    );
    assert_eq!(spots.len(), 2);
    // it leaves on the active screen; the other screen's small image is live too.
    assert!(spots.iter().all(|s| s.1.0 > 640.0));
    let out = d.draw(B);
    let gray = |i: usize| {
        let (x, y) = (spots[i].1.0 as usize - 640, spots[i].1.1 as usize - 22);
        out[(y * 800 + x) * 4]
    };
    assert_eq!((gray(0), gray(1)), (80, 60));
    let other = d.draw(A);
    assert!(
        other.chunks(4).all(|p| p[0] == 80),
        "no panel on the other screen"
    );
    // if it leaves a screen it keeps running on the remaining one.
    d.plug(&[A]);
    let (spots, _) = d.s.picker.shown();
    assert_eq!(spots[0].0, Source::Output(a));
    assert!(spots.iter().all(|s| s.1.0 < 640.0));
}

#[test]
fn drag_across_outputs() {
    let mut d = desk();
    let (wa, wb) = (d.window(IN_A, 80), d.window(IN_B, 60));
    let seat = d.c.bind(d.ids.registry, 5, "wl_seat", 5);
    let pointer = d.c.id();
    d.c.send(seat, 0, &[pointer]);
    let manager = d.c.bind(d.ids.registry, 7, "wl_data_device_manager", 3);
    let (source, device) = (d.c.id(), d.c.id());
    d.c.send(manager, 0, &[source]);
    d.c.send(source, 0, &string("text/plain"));
    d.c.send(manager, 1, &[device, seat]);
    d.read();
    d.mouse(IN_A);
    d.log.clear();
    d.button(true);
    let press = d.log.iter().find(|m| (m.id, m.op) == (pointer, 3));
    let serial = press.unwrap().body[0];
    d.c.send(device, 0, &[source, wa.surface, 0, serial]);
    d.read();
    d.log.clear();
    d.mouse(IN_B);
    let enter = d.log.iter().find(|m| (m.id, m.op) == (device, 1)).unwrap();
    assert_eq!(enter.body[1], wb.surface);
    assert_eq!(enter.body[2], (1000 - 640) * 256, "the place inside the window");
    // if a screen leaves in the middle of a drag, no one looks at the dead screen.
    d.plug(&[A]);
    d.mouse((10.0, 10.0));
    d.button(false);
    d.step();
    d.draw(A);
}

#[test]
fn popup_dies_with_its_output() {
    let mut d = desk();
    let _wa = d.window(IN_A, 80);
    let wb = d.window(IN_B, 60);
    let positioner = d.c.id();
    d.c.send(d.ids.wm_base, 1, &[positioner]);
    d.c.send(positioner, 1, &[50, 40]);
    d.c.send(positioner, 2, &[10, 10, 20, 20]);
    let surface = d.c.surface(&d.ids);
    let (xdg, popup) = (d.c.id(), d.c.id());
    d.c.send(d.ids.wm_base, 2, &[xdg, surface]);
    d.c.send(xdg, 2, &[popup, wb.xdg, positioner]);
    d.c.commit(surface);
    let ack = d.take(xdg);
    d.c.send(xdg, 4, &ack[0].1);
    let b = d.buffer(50, 40, 30);
    d.c.attach(surface, b);
    d.c.commit(surface);
    d.step();
    assert_eq!(d.s.shell.as_ref().unwrap().popups.len(), 1);
    d.log.clear();
    d.plug(&[A]);
    assert_eq!(d.s.shell.as_ref().unwrap().popups.len(), 0);
    assert!(d.log.contains(&msg(popup, 1, &[])));
}

/// a cursor at the edge is visible on both screens; the prompt only on the screen it opened on.
#[test]
fn cursor_straddles_and_the_prompt_does_not() {
    let mut d = desk();
    d.s.permits = asking();
    d.mouse((637.0, 100.0));
    let (a, b) = (d.draw(A), d.draw(B));
    let ink = |out: &[u8]| out.chunks(4).filter(|p| p[..3] != out[..3]).count();
    assert!(ink(&a) > 0 && ink(&b) > 0, "{} {}", ink(&a), ink(&b));
    d.mouse(IN_B);
    let output = d.output("A-1");
    let cam = d.cam();
    d.session(&cam, output);
    d.step();
    let at = d.s.prompt.rect().unwrap();
    assert!(at[0] > 640, "{at:?}");
    d.mouse(IN_A);
    d.step();
    assert_eq!(d.s.prompt.rect(), Some(at), "does not change place when the mouse moves");
    let (a, b) = (d.draw(A), d.draw(B));
    assert!(ink(&b) > 1000 && ink(&a) < 1000);
}
