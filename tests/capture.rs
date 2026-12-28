//! screen capture (`ext_image_copy_capture`): image, damage, errors and lifetime.

mod common;

use common::*;
use std::os::fd::AsRawFd;
use std::sync::Arc;
use std::time::{Duration, Instant};
use zeppelin::compose::{self, BACKGROUND};
use zeppelin::config::{Config, Width};
use zeppelin::dmabuf::{ARGB8888, XRGB8888};
use zeppelin::permit::Answer;
use zeppelin::seat::Seat;
use zeppelin::server::Server;
use zeppelin::shell::Shell;
use zeppelin::vk::export::Exported;
use zeppelin::vk::import::{Imported, VkImporter};
use zeppelin::vk::offscreen::Offscreen;
use zeppelin::vk::{Draw, Fault, Gpu, GpuKind, PIPE_TEXTURE, Pass, Push};

const SIZE: (u32, u32) = (320, 200);
const W: i32 = SIZE.0 as i32;
const H: i32 = SIZE.1 as i32;

// ext_image_copy_capture_session_v1
const BUFFER_SIZE: u32 = 0;
const SHM_FORMAT: u32 = 1;
const DMABUF_FORMAT: u32 = 3;
const DONE: u32 = 4;
const STOPPED: u32 = 5;
// ext_image_copy_capture_frame_v1
const DAMAGE: u32 = 1;
const READY: u32 = 3;
const FAILED: u32 = 4;
const CONSTRAINTS: u32 = 1;
const GONE: u32 = 2;

struct Desk {
    s: Box<Server>,
    now: u64,
    gpu: Arc<Gpu>,
    target: Offscreen,
    /// the capture count in the last frame.
    shots: usize,
    /// the area of the last capture's region.
    area: i32,
}

fn desk(kind: GpuKind) -> Desk {
    desk_with(kind, 1.0)
}

fn desk_with(kind: GpuKind, width: f64) -> Desk {
    let gpu = Gpu::new(kind, &[], true).unwrap();
    let target = Offscreen::new(&gpu, SIZE.0, SIZE.1).unwrap();
    let mut config = Config::default();
    config.layout.default_width = Width::Proportion(width);
    config.layout.gaps = 0.0;
    config.layout.struts = Default::default();
    let mut s = Server::new().unwrap();
    if let Some(i) = VkImporter::new(&gpu) {
        s.set_importer(Box::new(i)).unwrap();
    }
    s.shell = Some(Box::new(Shell::new(&config, 0)));
    s.seat = Some(Box::new(Seat::new(&config.input).unwrap()));
    let mut d = Desk {
        s,
        now: 0,
        gpu,
        target,
        shots: 0,
        area: 0,
    };
    d.step();
    d
}

impl Desk {
    /// prepares and draws the frame; the captures are done on the gpu but not yet reported to the client.
    fn draw(&mut self) -> Vec<u8> {
        self.now += 3_000_000_000;
        self.s.step(self.now, SIZE);
        let f = compose::frame(&mut self.s, &self.gpu, SIZE);
        self.shots = f.shots.len();
        self.area = f
            .shots
            .first()
            .map_or(0, |s| (s.area.x2 - s.area.x1) * (s.area.y2 - s.area.y1));
        let pass = Pass {
            uploads: &f.uploads,
            foreign: &f.foreign,
            draws: &f.draws,
            clear: BACKGROUND,
            damage: None,
        };
        let out = self.target.render_with(&pass, &f.shots).unwrap();
        assert_eq!(self.gpu.validation_errors(), 0);
        out
    }

    fn step(&mut self) -> Vec<u8> {
        let out = self.draw();
        self.s.finish_captures();
        settle(&mut self.s);
        out
    }

    fn motion(&mut self, x: f64, y: f64) {
        self.s.with_seat(|seat, s| seat.motion(s, x, y, 1));
    }
}

/// a window whose content can change.
struct App {
    c: RawClient,
    surface: u32,
    buffer: u32,
    shm: Shm,
}

fn pattern(seed: usize) -> Vec<u8> {
    let n = (W * H * 4) as usize;
    (0..n)
        .map(|i| ((i * 7 + i / 1280 * 13 + seed) % 251) as u8)
        .collect()
}

impl App {
    fn new(d: &mut Desk) -> App {
        let mut c = connect(&mut d.s);
        let ids = c.bind_all();
        let surface = c.window(&mut d.s, &ids);
        let shm = Shm::new((W * H * 4) as usize);
        shm.write(0, &pattern(0));
        let pool = c.pool(&ids, &shm);
        let buffer = c.buffer(pool, 0, W, H, XRGB);
        let mut a = App {
            c,
            surface,
            buffer,
            shm,
        };
        a.damage(d, [0, 0, W, H]);
        d.step();
        d.step();
        a
    }

    fn damage(&mut self, d: &mut Desk, [x, y, w, h]: [i32; 4]) {
        self.c.attach(self.surface, self.buffer);
        self.c.damage_buffer(self.surface, x, y, w, h);
        self.c.commit(self.surface);
        settle(&mut d.s);
    }

    /// changes its 10x10 square starting at the window's (x, y).
    fn dot(&mut self, d: &mut Desk, x: i32, y: i32, v: u8) {
        for row in y..y + 10 {
            self.shm.write(((row * W + x) * 4) as u64, &[v; 40]);
        }
        self.damage(d, [x, y, 10, 10]);
    }
}

/// the capturing client.
struct Cam {
    c: RawClient,
    ids: Ids,
    sources: u32,
    manager: u32,
    shm: Shm,
    pool: u32,
}

#[derive(Clone, Copy)]
struct Target {
    id: u32,
}

impl Cam {
    fn new(d: &mut Desk) -> Cam {
        let mut c = connect(&mut d.s);
        let ids = c.bind_all();
        let name = "ext_output_image_capture_source_manager_v1";
        let sources = c.bind(ids.registry, 23, name, 1);
        let manager = c.bind(ids.registry, 24, "ext_image_copy_capture_manager_v1", 1);
        let shm = Shm::new((W * H * 4 * 3) as usize);
        let pool = c.pool(&ids, &shm);
        settle(&mut d.s);
        c.recv();
        Cam {
            c,
            ids,
            sources,
            manager,
            shm,
            pool,
        }
    }

    fn session(&mut self, d: &mut Desk, options: u32) -> u32 {
        let output = self.c.bind(self.ids.registry, 8, "wl_output", 4);
        let (source, session) = (self.c.id(), self.c.id());
        self.c.send(self.sources, 0, &[source, output]);
        self.c.send(self.manager, 0, &[session, source, options]);
        // the session doesn't belong to the source's object.
        self.c.send(source, 0, &[]);
        settle(&mut d.s);
        session
    }

    fn slot(&mut self, i: i32) -> Target {
        let id = self.c.buffer(self.pool, i * W * H * 4, W, H, XRGB);
        Target { id }
    }

    fn capture(&mut self, d: &mut Desk, session: u32, t: Target, damage: Option<[u32; 4]>) -> u32 {
        let frame = self.c.id();
        self.c.send(session, 0, &[frame]);
        self.c.send(frame, 1, &[t.id]);
        if let Some(r) = damage {
            self.c.send(frame, 2, &r);
        }
        self.c.send(frame, 3, &[]);
        settle(&mut d.s);
        frame
    }

    /// the events `id` received.
    fn events(&mut self, d: &mut Desk, id: u32) -> Vec<(u32, Vec<u32>)> {
        settle(&mut d.s);
        let m = self.c.recv();
        assert_eq!(error_of(&m), None);
        let mine = m.into_iter().filter(|m| m.id == id);
        mine.map(|m| (m.op, m.body)).collect()
    }

    fn drop_frame(&mut self, d: &mut Desk, frame: u32) {
        self.c.send(frame, 0, &[]);
        settle(&mut d.s);
    }

    fn pixels(&self, i: i32) -> Vec<u8> {
        let mut out = vec![0; (W * H * 4) as usize];
        self.shm.read((i * W * H * 4) as u64, &mut out);
        out
    }
}

fn ops(e: &[(u32, Vec<u32>)]) -> Vec<u32> {
    e.iter().map(|e| e.0).collect()
}

/// the same except alpha? the biggest difference is `near`.
fn same(a: &[u8], b: &[u8], near: u8) {
    let worst = a
        .chunks(4)
        .zip(b.chunks(4))
        .enumerate()
        .flat_map(|(i, (a, b))| (0..3).map(move |k| (a[k].abs_diff(b[k]), i)))
        .max()
        .unwrap();
    let (x, y) = (worst.1 as i32 % W, worst.1 as i32 / W);
    assert!(worst.0 <= near, "({x}, {y}) difference {}", worst.0);
}

/// the dmabuf's content: drawn one-to-one and read back.
fn look(gpu: &Arc<Gpu>, image: &Exported) -> Vec<u8> {
    let i = Imported::new(gpu, image.attributes()).unwrap();
    let (w, h) = (SIZE.0 as f32, SIZE.1 as f32);
    let draw = Draw {
        view: i.view,
        push: Push {
            dst: [0.0, 0.0, w, h],
            src: [0.0, 0.0, 1.0, 1.0],
            color: [1.0; 4],
            target: [w, h],
            pad: [0.0; 2],
        },
        pipe: PIPE_TEXTURE,
    };
    let mut target = Offscreen::new(gpu, SIZE.0, SIZE.1).unwrap();
    let out = target.render(&[], &[i.image], &[draw], [0.0; 4]);
    out.unwrap()
}

const KINDS: [GpuKind; 2] = [GpuKind::Hasvk, GpuKind::Llvmpipe];

#[test]
fn captured_screen_matches_the_frame() {
    for kind in KINDS {
        let mut d = desk(kind);
        let mut a = App::new(&mut d);
        let mut cam = Cam::new(&mut d);
        let s = cam.session(&mut d, 0);
        let t = cam.slot(0);
        let f = cam.capture(&mut d, s, t, None);
        let screen = d.step();
        let e = cam.events(&mut d, f);
        assert_eq!(ops(&e), [0, DAMAGE, 2, READY]);
        assert_eq!(e[1].1, [0, 0, SIZE.0, SIZE.1], "first frame is fully damaged");
        same(&cam.pixels(0), &screen, 0);
        cam.drop_frame(&mut d, f);

        // the second frame updates only the changed place, but the result is still the same as the screen.
        a.dot(&mut d, 40, 60, 200);
        let f = cam.capture(&mut d, s, t, None);
        let screen = d.step();
        let e = cam.events(&mut d, f);
        assert_eq!(e[1].1, [40, 60, 10, 10]);
        same(&cam.pixels(0), &screen, 0);
    }
}

#[test]
fn dmabuf_target_matches_the_frame() {
    const TILINGS: [u64; 3] = [0, 0x100_0000_0000_0001, 0x100_0000_0000_0002];
    let mut d = desk(GpuKind::Hasvk);
    let mut a = App::new(&mut d);
    let mut cam = Cam::new(&mut d);
    let dmabuf = cam.c.bind(cam.ids.registry, 4, "zwp_linux_dmabuf_v1", 4);
    let s = cam.session(&mut d, 0);
    let offered = cam.events(&mut d, s);
    let known = |format: u32, m: u64| {
        let of = |e: &&(u32, Vec<u32>)| e.0 == DMABUF_FORMAT && e.1[0] == format;
        let all = offered.iter().filter(of);
        let mut pairs = all.flat_map(|e| e.1[2..].chunks(2));
        pairs.any(|p| p[0] as u64 | (p[1] as u64) << 32 == m)
    };
    let mut tried = 0;
    for (i, (format, tiling)) in [XRGB8888, ARGB8888]
        .into_iter()
        .flat_map(|f| TILINGS.map(|t| (f, t)))
        .enumerate()
    {
        if !known(format, tiling) {
            println!("sunulmuyor: {tiling:#x}");
            continue;
        }
        tried += 1;
        let image = Exported::new(&d.gpu, SIZE.0, SIZE.1, format, tiling).unwrap();
        let (params, id) = (cam.c.id(), cam.c.id());
        cam.c.send(dmabuf, 1, &[params]);
        let m = [(tiling >> 32) as u32, tiling as u32];
        let body = [0, image.planes[0].0, image.planes[0].1, m[0], m[1]];
        cam.c.send_fd(params, 1, &body, image.fd.as_raw_fd());
        cam.c.send(params, 3, &[id, SIZE.0, SIZE.1, format, 0]);
        a.dot(&mut d, 10 + 20 * i as i32, 10, 90);
        let whole = Some([0, 0, SIZE.0, SIZE.1]);
        for _ in 0..2 {
            let f = cam.capture(&mut d, s, Target { id }, whole);
            let screen = d.step();
            assert!(ops(&cam.events(&mut d, f)).contains(&READY), "{tiling:#x}");
            same(&look(&d.gpu, &image), &screen, 0);
            cam.drop_frame(&mut d, f);
            a.dot(&mut d, 200, 100, 30 + i as u8);
        }
    }
    assert!(tried >= 4, "too few drawable layouts: {tried}");
}

#[test]
fn cursor_only_when_asked() {
    let mut d = desk(GpuKind::Llvmpipe);
    let _a = App::new(&mut d);
    let mut cam = Cam::new(&mut d);
    let (plain, with) = (cam.session(&mut d, 0), cam.session(&mut d, 1));
    let without = d.step();
    d.motion(100.0, 100.0);
    let (t0, t1) = (cam.slot(0), cam.slot(1));
    let f0 = cam.capture(&mut d, plain, t0, None);
    let f1 = cam.capture(&mut d, with, t1, None);
    let screen = d.step();
    assert_ne!(screen, without, "cursor on the screen");
    same(&cam.pixels(0), &without, 0);
    same(&cam.pixels(1), &screen, 0);
    cam.c.recv();
    for f in [f0, f1] {
        cam.drop_frame(&mut d, f);
    }
    // when the cursor moves, only the client that asked for it gets a frame.
    d.motion(150.0, 100.0);
    let f0 = cam.capture(&mut d, plain, t0, None);
    let f1 = cam.capture(&mut d, with, t1, None);
    d.step();
    settle(&mut d.s);
    let m = cam.c.recv();
    let ready = |id| m.iter().any(|m| (m.id, m.op) == (id, READY));
    assert_eq!((ready(f0), ready(f1)), (false, true));
}

#[test]
fn idle_screen_sends_no_second_frame() {
    let mut d = desk(GpuKind::Llvmpipe);
    let mut a = App::new(&mut d);
    d.step();
    let mut cam = Cam::new(&mut d);
    let s = cam.session(&mut d, 0);
    let t = cam.slot(0);
    let f = cam.capture(&mut d, s, t, None);
    d.step();
    assert_eq!(d.shots, 1, "ilk kare beklemez");
    cam.drop_frame(&mut d, f);
    cam.c.recv();
    let f = cam.capture(&mut d, s, t, None);
    for _ in 0..3 {
        d.step();
        assert_eq!(d.shots, 0);
    }
    assert!(cam.events(&mut d, f).is_empty());
    a.dot(&mut d, 0, 0, 9);
    d.step();
    assert!(ops(&cam.events(&mut d, f)).contains(&READY));
}

#[test]
fn only_damage_is_drawn_and_nothing_is_lost() {
    let mut d = desk(GpuKind::Llvmpipe);
    let mut a = App::new(&mut d);
    let mut cam = Cam::new(&mut d);
    let s = cam.session(&mut d, 0);
    let (t0, t1) = (cam.slot(0), cam.slot(1));
    let whole = Some([0, 0, SIZE.0, SIZE.1]);
    let f = cam.capture(&mut d, s, t0, whole);
    d.step();
    cam.drop_frame(&mut d, f);
    // changes made while no capture was requested pile up.
    a.dot(&mut d, 20, 20, 1);
    d.step();
    a.dot(&mut d, 100, 20, 2);
    d.step();
    cam.c.recv();
    let f = cam.capture(&mut d, s, t0, None);
    let screen = d.step();
    assert_eq!(d.area, 90 * 10);
    assert_eq!(cam.events(&mut d, f)[1].1, [20, 20, 90, 10]);
    same(&cam.pixels(0), &screen, 0);
    cam.drop_frame(&mut d, f);
    // a second buffer never used: the client asks for all of it.
    a.dot(&mut d, 0, 0, 3);
    let f = cam.capture(&mut d, s, t1, whole);
    let screen = d.step();
    assert_eq!(
        cam.events(&mut d, f)[1].1,
        [0, 0, 10, 10],
        "only the changed place"
    );
    same(&cam.pixels(1), &screen, 0);
}

#[test]
fn late_frames_skip_the_capture_first() {
    let mut d = desk(GpuKind::Llvmpipe);
    let mut a = App::new(&mut d);
    let mut cam = Cam::new(&mut d);
    let s = cam.session(&mut d, 0);
    let t = cam.slot(0);
    let f = cam.capture(&mut d, s, t, None);
    d.s.captures.late = true;
    d.step();
    assert_eq!(d.shots, 1, "ilk kare yine verilir");
    let since = Instant::now();
    cam.drop_frame(&mut d, f);
    let f = cam.capture(&mut d, s, t, None);
    a.dot(&mut d, 5, 5, 77);
    d.step();
    if since.elapsed() < Duration::from_millis(25) {
        assert_eq!(d.shots, 0, "skipped in a late frame");
        assert!(cam.events(&mut d, f).is_empty());
    }
    // even if nothing else changes, the skipped frame arrives.
    std::thread::sleep(Duration::from_millis(40));
    let screen = d.step();
    assert!(ops(&cam.events(&mut d, f)).contains(&READY));
    same(&cam.pixels(0), &screen, 0);
}

#[test]
fn capture_errors() {
    type Case = (&'static str, fn(&mut Cam, &mut Desk, u32) -> u32, u32);
    let cases: [Case; 8] = [
        (
            "iki kare",
            |cam, _, s| {
                let (a, b) = (cam.c.id(), cam.c.id());
                cam.c.send(s, 0, &[a]);
                cam.c.send(s, 0, &[b]);
                s
            },
            1,
        ),
        (
            "arabelleksiz",
            |cam, _, s| {
                let f = cam.c.id();
                cam.c.send(s, 0, &[f]);
                cam.c.send(f, 3, &[]);
                f
            },
            1,
        ),
        (
            "empty damage",
            |cam, _, s| {
                let f = cam.c.id();
                cam.c.send(s, 0, &[f]);
                cam.c.send(f, 2, &[0, 0, 0, 5]);
                f
            },
            2,
        ),
        (
            "eksi hasar",
            |cam, _, s| {
                let f = cam.c.id();
                cam.c.send(s, 0, &[f]);
                cam.c.send(f, 2, &[-1i32 as u32, 0, 5, 5]);
                f
            },
            2,
        ),
        (
            "ikinci capture",
            |cam, d, s| {
                let t = cam.slot(0);
                let f = cam.capture(d, s, t, None);
                cam.c.send(f, 3, &[]);
                f
            },
            3,
        ),
        (
            "sonradan attach",
            |cam, d, s| {
                let t = cam.slot(0);
                let f = cam.capture(d, s, t, None);
                cam.c.send(f, 1, &[t.id]);
                f
            },
            3,
        ),
        (
            "sonradan hasar",
            |cam, d, s| {
                let t = cam.slot(0);
                let f = cam.capture(d, s, t, None);
                cam.c.send(f, 2, &[0, 0, 1, 1]);
                f
            },
            3,
        ),
        (
            "unknown option",
            |cam, _, _| {
                let output = cam.c.bind(cam.ids.registry, 8, "wl_output", 4);
                let (source, session) = (cam.c.id(), cam.c.id());
                cam.c.send(cam.sources, 0, &[source, output]);
                cam.c.send(cam.manager, 0, &[session, source, 2]);
                cam.manager
            },
            1,
        ),
    ];
    let mut d = desk(GpuKind::Llvmpipe);
    for (name, act, code) in cases {
        let mut cam = Cam::new(&mut d);
        let s = cam.session(&mut d, 0);
        cam.c.recv();
        let id = act(&mut cam, &mut d, s);
        settle(&mut d.s);
        assert_eq!(error_of(&cam.c.recv()), Some((id, code)), "{name}");
    }
}

#[test]
fn wrong_buffer_fails_softly() {
    let mut d = desk(GpuKind::Llvmpipe);
    let _a = App::new(&mut d);
    let mut cam = Cam::new(&mut d);
    let s = cam.session(&mut d, 0);
    let e = cam.events(&mut d, s);
    assert_eq!(e[0], (BUFFER_SIZE, vec![SIZE.0, SIZE.1]));
    assert_eq!(e.iter().filter(|e| e.0 == SHM_FORMAT).count(), 2);
    assert_eq!(e.last().unwrap().0, DONE);
    let small = Target {
        id: cam.c.buffer(cam.pool, 0, W - 1, H, XRGB),
    };
    let f = cam.capture(&mut d, s, small, None);
    assert_eq!(cam.events(&mut d, f), [(FAILED, vec![CONSTRAINTS])]);
    cam.drop_frame(&mut d, f);
    // the session keeps living.
    let t = cam.slot(0);
    let f = cam.capture(&mut d, s, t, None);
    d.step();
    assert!(ops(&cam.events(&mut d, f)).contains(&READY));
}

#[test]
fn shrunk_pool_kills_only_its_client() {
    let mut d = desk(GpuKind::Llvmpipe);
    let mut a = App::new(&mut d);
    let mut cam = Cam::new(&mut d);
    let s = cam.session(&mut d, 0);
    let t = cam.slot(0);
    cam.capture(&mut d, s, t, None);
    cam.shm.file.set_len(4096).unwrap();
    d.step();
    assert!(error_of(&cam.c.recv()).is_some());
    a.dot(&mut d, 0, 0, 1);
    d.step();
    assert_eq!(error_of(&a.c.recv()), None);
    assert_eq!(d.s.client_count(), 1);
}

/// the client drops everything or dies while the gpu is still writing.
#[test]
fn everything_destroyed_while_drawing() {
    for kind in KINDS {
        for how in 0..4 {
            let mut d = desk(kind);
            let _a = App::new(&mut d);
            let mut cam = Cam::new(&mut d);
            let s = cam.session(&mut d, 0);
            let t = cam.slot(0);
            let f = cam.capture(&mut d, s, t, None);
            cam.c.recv();
            d.draw();
            assert_eq!(d.shots, 1);
            match how {
                0 => cam.c.send(t.id, 0, &[]),
                1 => cam.c.send(f, 0, &[]),
                2 => cam.c.send(s, 1, &[]),
                _ => {
                    drop(cam);
                    settle(&mut d.s);
                    d.s.finish_captures();
                    d.step();
                    continue;
                }
            }
            settle(&mut d.s);
            d.s.finish_captures();
            let e = cam.events(&mut d, f);
            assert_eq!(ops(&e).contains(&READY), how != 1, "{how}");
            d.step();
        }
    }
}

#[test]
fn session_end_fails_the_waiting_frame() {
    let mut d = desk(GpuKind::Llvmpipe);
    let mut cam = Cam::new(&mut d);
    let s = cam.session(&mut d, 0);
    let t = cam.slot(0);
    let f = cam.capture(&mut d, s, t, None);
    cam.c.send(s, 1, &[]);
    assert_eq!(cam.events(&mut d, f), [(FAILED, vec![GONE])]);
}

#[test]
fn session_waits_for_the_answer() {
    for (reply, ok) in [(Answer::Once, true), (Answer::Deny, false)] {
        let mut d = desk(GpuKind::Llvmpipe);
        let _a = App::new(&mut d);
        d.s.permits = asking();
        let mut cam = Cam::new(&mut d);
        let s = cam.session(&mut d, 0);
        d.step();
        assert!(d.s.prompt.is_open());
        assert!(cam.events(&mut d, s).is_empty(), "no reply, no size");
        let t = cam.slot(0);
        let f = cam.capture(&mut d, s, t, None);
        d.step();
        assert!(cam.events(&mut d, f).is_empty());
        answer(&mut d.s, reply);
        d.step();
        settle(&mut d.s);
        let m = cam.c.recv();
        let got = |id, op| m.iter().any(|m| (m.id, m.op) == (id, op));
        assert!(got(s, DONE), "even if the reply comes, it learns the size");
        assert_eq!(got(f, READY), ok);
        assert_eq!((got(s, STOPPED), got(f, FAILED)), (!ok, !ok));
    }
}

#[test]
fn separate_cursor_session_is_inert() {
    let mut d = desk(GpuKind::Llvmpipe);
    let mut cam = Cam::new(&mut d);
    let output = cam.c.bind(cam.ids.registry, 8, "wl_output", 4);
    let seat = cam.c.bind(cam.ids.registry, 5, "wl_seat", 7);
    let (pointer, source) = (cam.c.id(), cam.c.id());
    cam.c.send(seat, 0, &[pointer]);
    cam.c.send(cam.sources, 0, &[source, output]);
    let (cursor, inner) = (cam.c.id(), cam.c.id());
    cam.c.send(cam.manager, 1, &[cursor, source, pointer]);
    cam.c.send(cursor, 1, &[inner]);
    assert_eq!(cam.events(&mut d, inner), [(STOPPED, vec![])]);
    let t = cam.slot(0);
    let f = cam.capture(&mut d, inner, t, None);
    assert_eq!(cam.events(&mut d, f), [(FAILED, vec![GONE])]);
    let again = cam.c.id();
    cam.c.send(cursor, 1, &[again]);
    settle(&mut d.s);
    assert_eq!(error_of(&cam.c.recv()), Some((cursor, 1)));
}

#[test]
fn capture_survives_gpu_loss() {
    let mut d = desk(GpuKind::Hasvk);
    let _a = App::new(&mut d);
    let mut cam = Cam::new(&mut d);
    let s = cam.session(&mut d, 0);
    let t = cam.slot(0);
    let f = cam.capture(&mut d, s, t, None);
    d.now += 3_000_000_000;
    d.s.step(d.now, SIZE);
    let frame = compose::frame(&mut d.s, &d.gpu, SIZE);
    assert_eq!(frame.shots.len(), 1);
    d.gpu.simulate_loss(Fault::Submit);
    let pass = Pass {
        uploads: &frame.uploads,
        foreign: &frame.foreign,
        draws: &frame.draws,
        clear: BACKGROUND,
        damage: None,
    };
    assert!(d.target.render_with(&pass, &frame.shots).is_err());
    drop(frame);
    let fresh = Gpu::new(GpuKind::Hasvk, &[], true).unwrap();
    d.s.rebuild_gpu(&fresh).unwrap();
    d.s.empty_trash();
    d.target = Offscreen::new(&fresh, SIZE.0, SIZE.1).unwrap();
    let old = std::mem::replace(&mut d.gpu, fresh);
    assert_eq!(Arc::strong_count(&old), 1, "no resource may stay on the old device");
    drop(old);
    let screen = d.step();
    assert!(ops(&cam.events(&mut d, f)).contains(&READY));
    same(&cam.pixels(0), &screen, 0);
}

// ---- single window ----

/// two windows side by side, the second (right one) focused; their numbers and the capturing client.
struct Pair {
    d: Desk,
    a: App,
    b: App,
    cam: Cam,
    windows: u32,
    list: u32,
}

fn pair_of_windows() -> Pair {
    let mut d = desk(GpuKind::Llvmpipe);
    let a = App::new(&mut d);
    let b = App::new(&mut d);
    let mut cam = Cam::new(&mut d);
    let list = cam
        .c
        .bind(cam.ids.registry, 19, "ext_foreign_toplevel_list_v1", 1);
    let name = "ext_foreign_toplevel_image_capture_source_manager_v1";
    let windows = cam.c.bind(cam.ids.registry, 25, name, 1);
    settle(&mut d.s);
    Pair {
        d,
        a,
        b,
        cam,
        windows,
        list,
    }
}

impl Pair {
    /// Listedeki `i`. pencerenin oturumu.
    fn session(&mut self, i: usize, options: u32) -> u32 {
        settle(&mut self.d.s);
        let m = self.cam.c.recv();
        let handles = m.iter().filter(|m| (m.id, m.op) == (self.list, 0));
        let handles: Vec<u32> = handles.map(|m| m.body[0]).collect();
        let c = &mut self.cam.c;
        let (source, session) = (c.id(), c.id());
        c.send(self.windows, 0, &[source, handles[i]]);
        c.send(self.cam.manager, 0, &[session, source, options]);
        self.d.step();
        session
    }
}

#[test]
fn captured_window_has_only_itself() {
    let mut p = pair_of_windows();
    // the second window covers the first on screen.
    p.b.dot(&mut p.d, 0, 0, 255);
    let s = p.session(0, 0);
    let e = p.cam.events(&mut p.d, s);
    assert_eq!(e[0], (BUFFER_SIZE, vec![SIZE.0, SIZE.1]));
    let t = p.cam.slot(0);
    let f = p.cam.capture(&mut p.d, s, t, None);
    let screen = p.d.step();
    assert!(ops(&p.cam.events(&mut p.d, f)).contains(&READY));
    same(&p.cam.pixels(0), &pattern(0), 0);
    assert_ne!(screen[..40], pattern(0)[..40], "the other one is on screen");
}

#[test]
fn covered_window_stays_live() {
    let mut p = pair_of_windows();
    let s = p.session(0, 0);
    let t = p.cam.slot(0);
    let f = p.cam.capture(&mut p.d, s, t, None);
    p.d.step();
    p.cam.drop_frame(&mut p.d, f);
    p.cam.c.recv();
    // even if not visible it gets a frame permission and the change goes to the stream.
    let cb = p.a.c.id();
    p.a.c.send(p.a.surface, 3, &[cb]);
    p.a.dot(&mut p.d, 50, 50, 5);
    let f = p.cam.capture(&mut p.d, s, t, None);
    p.d.step();
    compose::frame_shown(&mut p.d.s, 1);
    settle(&mut p.d.s);
    assert!(p.a.c.recv().iter().any(|m| (m.id, m.op) == (cb, 0)));
    assert!(ops(&p.cam.events(&mut p.d, f)).contains(&READY));
    let at = ((55 * W + 55) * 4) as usize;
    assert_eq!(p.cam.pixels(0)[at], 5);
    p.cam.drop_frame(&mut p.d, f);
    // only when the other window changes, nothing is sent to this stream.
    let f = p.cam.capture(&mut p.d, s, t, None);
    p.b.dot(&mut p.d, 0, 0, 1);
    p.d.step();
    assert_eq!(p.d.shots, 0);
    assert!(p.cam.events(&mut p.d, f).is_empty());
}

#[test]
fn window_cursor_only_over_that_window() {
    let mut p = pair_of_windows();
    let first = p.session(0, 1);
    p.d.motion(100.0, 100.0); // over the second window
    let t = p.cam.slot(0);
    let f = p.cam.capture(&mut p.d, first, t, None);
    p.d.step();
    assert!(ops(&p.cam.events(&mut p.d, f)).contains(&READY));
    same(&p.cam.pixels(0), &pattern(0), 0);
}

#[test]
fn resized_window_sends_new_constraints() {
    let mut p = pair_of_windows();
    let s = p.session(0, 0);
    let t = p.cam.slot(0);
    let f = p.cam.capture(&mut p.d, s, t, None);
    p.d.step();
    p.cam.drop_frame(&mut p.d, f);
    p.cam.c.recv();
    let f = p.cam.capture(&mut p.d, s, t, None);
    let ids = p.a.c.bind_all();
    let pool = p.a.c.pool(&ids, &p.a.shm);
    let small = p.a.c.id();
    p.a.c
        .send(pool, 0, &[small, 0, 100, 80, W as u32 * 4, XRGB]);
    p.a.c.attach(p.a.surface, small);
    p.a.c.damage_buffer(p.a.surface, 0, 0, 100, 80);
    p.a.c.commit(p.a.surface);
    settle(&mut p.d.s);
    p.d.s.core.dirty = 0;
    p.d.step();
    p.d.step();
    settle(&mut p.d.s);
    let m = p.cam.c.recv();
    let of = |id: u32| {
        m.iter()
            .filter(move |m| m.id == id)
            .map(|m| (m.op, m.body.clone()))
    };
    assert_eq!(of(s).next(), Some((BUFFER_SIZE, vec![100, 80])));
    let e: Vec<_> = of(f).collect();
    assert_eq!(e, [(FAILED, vec![CONSTRAINTS])]);
    p.cam.drop_frame(&mut p.d, f);
    let id = p.cam.c.buffer(p.cam.pool, 0, 100, 80, XRGB);
    let f = p.cam.capture(&mut p.d, s, Target { id }, None);
    p.d.step();
    assert!(ops(&p.cam.events(&mut p.d, f)).contains(&READY));
}

#[test]
fn closed_window_stops_the_session() {
    let mut p = pair_of_windows();
    let s = p.session(0, 0);
    let t = p.cam.slot(0);
    let f = p.cam.capture(&mut p.d, s, t, None);
    p.d.step();
    p.cam.drop_frame(&mut p.d, f);
    let f = p.cam.capture(&mut p.d, s, t, None);
    p.cam.c.recv();
    drop(p.a);
    settle(&mut p.d.s);
    p.d.step();
    settle(&mut p.d.s);
    let m = p.cam.c.recv();
    assert!(m.iter().any(|m| (m.id, m.op) == (s, STOPPED)));
    assert!(
        m.iter()
            .any(|m| (m.id, m.op) == (f, FAILED) && m.body == [GONE])
    );
}

#[test]
fn window_menu_is_in_the_picture_and_clipped() {
    let mut p = pair_of_windows();
    let ids = p.b.c.bind_all();
    // a menu at the bottom right of the window, overflowing its border.
    let positioner = p.b.c.id();
    p.b.c.send(ids.wm_base, 1, &[positioner]);
    p.b.c.send(positioner, 1, &[60, 60]);
    p.b.c.send(positioner, 2, &[300, 180, 1, 1]);
    let menu = p.b.c.surface(&ids);
    let (xdg, popup) = (p.b.c.id(), p.b.c.id());
    p.b.c.send(ids.wm_base, 2, &[xdg, menu]);
    let parent = p.b.surface + 1; // pencerenin `xdg_surface`'i
    p.b.c.send(xdg, 2, &[popup, parent, positioner]);
    p.b.c.commit(menu);
    settle(&mut p.d.s);
    let m = p.b.c.recv();
    assert_eq!(error_of(&m), None);
    let ack = m.iter().find(|m| (m.id, m.op) == (xdg, 0)).unwrap();
    let place = m.iter().find(|m| (m.id, m.op) == (popup, 0)).unwrap();
    let (x, y) = (place.body[0] as i32, place.body[1] as i32);
    p.b.c.send(xdg, 4, &[ack.body[0]]);
    let shm = Shm::new(60 * 60 * 4);
    shm.write(0, &[99; 60 * 60 * 4]);
    let pool = p.b.c.pool(&ids, &shm);
    let b = p.b.c.buffer(pool, 0, 60, 60, XRGB);
    p.b.c.attach(menu, b);
    p.b.c.commit(menu);
    settle(&mut p.d.s);
    p.d.step();
    let s = p.session(1, 0);
    let t = p.cam.slot(0);
    let f = p.cam.capture(&mut p.d, s, t, None);
    p.d.step();
    assert!(ops(&p.cam.events(&mut p.d, f)).contains(&READY));
    let shot = p.cam.pixels(0);
    let at = |x: i32, y: i32| shot[((y * W + x) * 4) as usize];
    let (cx, cy) = ((x + 5).clamp(0, W - 1), (y + 5).clamp(0, H - 1));
    assert_eq!(at(cx, cy), 99, "menu ({x}, {y})");
    assert_eq!(at(0, 0), pattern(0)[0]);
}

/// a column half outside the screen: changes outside don't concern the stream.
#[test]
fn damage_outside_the_screen_is_ignored() {
    for kind in KINDS {
        // two columns of 240 pixels each: the left one has only its right 80 on screen.
        let mut d = desk_with(kind, 0.75);
        let mut a = App::new(&mut d);
        let mut b = App::new(&mut d);
        let left = d.s.surfaces()[0];
        let x = d.s.shell.as_ref().unwrap().position_of(left).unwrap().0;
        assert_eq!(x, -160.0);
        let mut cam = Cam::new(&mut d);
        let s = cam.session(&mut d, 0);
        let t = cam.slot(0);
        let f = cam.capture(&mut d, s, t, None);
        d.step();
        cam.drop_frame(&mut d, f);
        cam.c.recv();
        let f = cam.capture(&mut d, s, t, None);
        a.dot(&mut d, 20, 20, 1);
        d.step();
        assert_eq!(d.shots, 0, "a change outside the view changed");
        assert!(cam.events(&mut d, f).is_empty());
        a.dot(&mut d, 155, 20, 2);
        let screen = d.step();
        let e = cam.events(&mut d, f);
        assert_eq!(e[1], (DAMAGE, vec![0, 20, 5, 10]));
        same(&cam.pixels(0), &screen, 0);
        b.c.recv();
    }
}
