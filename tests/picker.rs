//! sharing picker: list, keyboard, mouse and socket.

mod common;

use common::*;
use serde_json::{Value, json};
use std::cell::RefCell;
use std::io::{Read, Write};
use std::os::unix::net::UnixStream;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;
use zeppelin::capture::Source;
use zeppelin::compose::{self, BACKGROUND};
use zeppelin::config::{Config, Width};
use zeppelin::identity::Identity;
use zeppelin::picker::Kinds;
use zeppelin::seat::{KeyResult, Seat};
use zeppelin::server::Server;
use zeppelin::shell::Shell;
use zeppelin::vk::offscreen::Offscreen;
use zeppelin::vk::{Gpu, GpuKind};

const SIZE: (u32, u32) = (1000, 600);
const ESC: u32 = 1;
const TAB: u32 = 15;
const ENTER: u32 = 28;
const KEY_A: u32 = 30;
const UP: u32 = 103;
const LEFT: u32 = 105;
const RIGHT: u32 = 106;
const DOWN: u32 = 108;

type Picked = Rc<RefCell<Vec<Option<Source>>>>;

struct Desk {
    s: Box<Server>,
    now: u64,
    gpu: Arc<Gpu>,
    target: Offscreen,
    apps: Vec<App>,
    picked: Picked,
}

struct App {
    c: RawClient,
    keyboard: u32,
    _shm: Shm,
}

fn desk(windows: usize) -> Desk {
    let gpu = Gpu::new(GpuKind::Llvmpipe, &[], true).unwrap();
    let target = Offscreen::new(&gpu, SIZE.0, SIZE.1).unwrap();
    let mut config = Config::default();
    config.layout.default_width = Width::Proportion(1.0);
    let mut s = Server::new().unwrap();
    s.shell = Some(Box::new(Shell::new(&config, 0)));
    s.seat = Some(Box::new(Seat::new(&config.input).unwrap()));
    let mut d = Desk {
        s,
        now: 0,
        gpu,
        target,
        apps: Vec::new(),
        picked: Picked::default(),
    };
    d.step();
    for i in 0..windows {
        d.open((i % 8) as u8 * 20 + 40);
    }
    d
}

impl Desk {
    fn step(&mut self) -> Vec<u8> {
        self.now += 3_000_000_000;
        self.s.step(self.now, SIZE);
        let f = compose::frame(&mut self.s, &self.gpu, SIZE);
        let out = self
            .target
            .render(&f.uploads, &f.foreign, &f.draws, BACKGROUND);
        settle(&mut self.s);
        assert_eq!(self.gpu.validation_errors(), 0);
        out.unwrap()
    }

    /// a plain gray window.
    fn open(&mut self, gray: u8) {
        let mut c = connect(&mut self.s);
        let ids = c.bind_all();
        let seat = c.bind(ids.registry, 5, "wl_seat", 7);
        let keyboard = c.id();
        c.send(seat, 1, &[keyboard]);
        let surface = c.window(&mut self.s, &ids);
        let shm = Shm::new((SIZE.0 * SIZE.1 * 4) as usize);
        shm.write(0, &vec![gray; shm.size]);
        let pool = c.pool(&ids, &shm);
        let b = c.buffer(pool, 0, SIZE.0 as i32, SIZE.1 as i32, XRGB);
        c.attach(surface, b);
        c.commit(surface);
        settle(&mut self.s);
        self.step();
        self.step();
        c.recv();
        self.apps.push(App {
            c,
            keyboard,
            _shm: shm,
        });
    }

    fn pick(&mut self, kinds: Kinds) {
        let picked = self.picked.clone();
        self.s.pick(kinds, move |_, s| picked.borrow_mut().push(s));
        self.step();
    }

    /// opens the picker and waits for its protection time.
    fn ready(&mut self, kinds: Kinds) {
        self.pick(kinds);
        std::thread::sleep(Duration::from_millis(420));
    }

    fn key(&mut self, code: u32) -> KeyResult {
        let down = self.s.with_seat(|seat, s| seat.key(s, code, true, 1));
        self.s.with_seat(|seat, s| seat.key(s, code, false, 1));
        self.step();
        down.unwrap()
    }

    fn click(&mut self, (x, y): (f64, f64)) {
        self.s.with_seat(|seat, s| {
            seat.motion(s, x, y, 1);
            seat.button(s, 0x110, true, 1);
            seat.button(s, 0x110, false, 1);
        });
        self.step();
    }

    fn picked(&self) -> Vec<Option<Source>> {
        self.picked.take()
    }

    fn sources(&self) -> Vec<Source> {
        let (all, _) = self.s.picker.shown();
        all.into_iter().map(|s| s.0).collect()
    }

    fn selected(&self) -> usize {
        self.s.picker.shown().1
    }
}

fn gray(out: &[u8], (x, y): (f64, f64)) -> u8 {
    out[((y as usize * SIZE.0 as usize + x as usize) * 4) + 1]
}

/// screens and windows are on two tabs (all together they took too much
/// room). `Tab` or clicking its title switches.
#[test]
fn screens_and_windows_are_on_two_tabs() {
    let mut d = desk(3);
    d.pick(Kinds::All);
    assert!(matches!(d.sources()[..], [Source::Output(_)]));
    let small = d.s.picker.rect().unwrap();
    d.key(TAB);
    let all = d.sources();
    assert!(all.len() == 3 && all.iter().all(|s| matches!(s, Source::Window(_))));
    // the most recently opened (focused) window first.
    let out = d.step();
    let (spots, _) = d.s.picker.shown();
    let above = |i: usize| (spots[i].1.0, spots[i].1.1 - 22.0);
    let shades: Vec<u8> = (0..3).map(|i| gray(&out, above(i))).collect();
    assert_eq!(shades, [80, 60, 40], "live small images");
    if let Some(dir) = std::env::var_os("ZP_SHOTS") {
        let mut ppm = format!("P6 {} {} 255\n", SIZE.0, SIZE.1).into_bytes();
        ppm.extend(out.chunks(4).flat_map(|p| [p[2], p[1], p[0]]));
        std::fs::write(std::path::Path::new(&dir).join("picker.ppm"), ppm).unwrap();
    }
    d.key(TAB);
    assert!(matches!(d.sources()[..], [Source::Output(_)]));
    assert_eq!(d.s.picker.rect(), Some(small));
    let [displays, windows] = d.s.picker.tabs().unwrap();
    d.click(windows);
    assert_eq!(d.sources().len(), 3);
    d.click(displays);
    assert_eq!(d.sources().len(), 1);
    assert_eq!(d.picked().len(), 0, "a tab is not a choice");
    d.key(ESC);
    // if only windows are wanted there is no tab.
    d.pick(Kinds::Windows);
    assert_eq!((d.sources().len(), d.s.picker.tabs()), (3, None));
}

#[test]
fn arrows_and_enter_pick() {
    let mut d = desk(5);
    d.ready(Kinds::Windows);
    let all = d.sources();
    assert_eq!(all.len(), 5);
    let at = |d: &mut Desk, code| {
        d.key(code);
        d.selected()
    };
    assert_eq!(at(&mut d, LEFT), 0);
    assert_eq!(at(&mut d, RIGHT), 1);
    assert_eq!(at(&mut d, DOWN), 4);
    assert_eq!(at(&mut d, DOWN), 4);
    assert_eq!(at(&mut d, UP), 1);
    assert_eq!(at(&mut d, RIGHT), 2);
    assert_eq!(at(&mut d, DOWN), 4, "the missing last row");
    d.key(ENTER);
    assert_eq!(d.picked(), [Some(all[4])]);
    assert!(!d.s.picker.is_open());
}

#[test]
fn click_picks_the_tile() {
    let mut d = desk(2);
    d.ready(Kinds::Windows);
    let (spots, _) = d.s.picker.shown();
    d.click(spots[1].1);
    assert_eq!(d.picked(), [Some(spots[1].0)]);
}

#[test]
fn escape_and_outside_click_cancel() {
    let mut d = desk(1);
    d.pick(Kinds::All);
    d.key(ESC);
    assert_eq!(d.picked(), [None]);
    d.ready(Kinds::All);
    let [x, y, ..] = d.s.picker.rect().unwrap();
    d.click((x as f64 + 3.0, y as f64 + 3.0)); // the empty place on the panel
    assert!(d.s.picker.is_open());
    d.click((2.0, 2.0));
    assert_eq!(d.picked(), [None]);
}

#[test]
fn early_enter_and_click_do_nothing() {
    let mut d = desk(1);
    let begin = std::time::Instant::now();
    d.pick(Kinds::All);
    d.key(ENTER);
    let (spots, _) = d.s.picker.shown();
    d.click(spots[0].1);
    if begin.elapsed() > Duration::from_millis(380) {
        return; // machine is loaded: the protection time ran out before the test
    }
    assert!(d.s.picker.is_open());
    assert_eq!(d.picked().len(), 0);
}

#[test]
fn nothing_reaches_the_window_below() {
    let mut d = desk(1);
    d.ready(Kinds::All);
    d.apps[0].c.recv();
    assert_eq!(d.key(KEY_A), KeyResult::Dropped);
    d.click((3.0, 300.0));
    let keyboard = d.apps[0].keyboard;
    let m = d.apps[0].c.recv();
    assert!(!m.iter().any(|m| m.id == keyboard && m.op == 3));
    // writing after closing still goes to the window.
    assert_eq!(d.key(KEY_A), KeyResult::Sent);
}

#[test]
fn window_closing_leaves_the_list() {
    let mut d = desk(4);
    d.ready(Kinds::Windows);
    d.key(RIGHT);
    d.key(RIGHT);
    let chosen = d.sources()[2];
    d.apps.pop(); // the first window in the list
    settle(&mut d.s);
    d.step();
    let all = d.sources();
    assert_eq!(all.len(), 3);
    assert_eq!(all[d.selected()], chosen, "the selection stays on the same window");
    d.key(ENTER);
    assert_eq!(d.picked(), [Some(chosen)]);
}

#[test]
fn many_windows_scroll() {
    let mut d = desk(14);
    d.ready(Kinds::Windows);
    let seen = d.sources().len();
    assert!(seen < 14, "not everything fits: {seen}");
    for _ in 0..14 {
        d.key(RIGHT);
    }
    let last = *d.sources().last().unwrap();
    d.key(ENTER);
    assert_eq!(d.picked(), [Some(last)]);
}

#[test]
fn second_picker_is_refused() {
    let mut d = desk(1);
    d.pick(Kinds::All);
    d.pick(Kinds::All);
    assert_eq!(d.picked(), [None]);
    assert!(d.s.picker.is_open());
}

// ---- soket ----

struct Room(std::path::PathBuf);

impl Drop for Room {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn listen(d: &mut Desk, name: &str) -> Room {
    let dir = std::env::temp_dir().join(format!("zp-pick-{name}-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    d.s.listen(Some(&dir.join("s"))).unwrap();
    d.s.open_ipc().unwrap();
    Room(dir)
}

fn dial(d: &mut Desk) -> UnixStream {
    let path = d.s.session().ipc.unwrap();
    let c = UnixStream::connect(path).unwrap();
    c.set_nonblocking(true).unwrap();
    settle(&mut d.s);
    c
}

fn say(d: &mut Desk, c: &mut UnixStream, text: &str) -> Vec<Value> {
    c.write_all(text.as_bytes()).unwrap();
    settle(&mut d.s);
    d.step();
    hear(c)
}

fn hear(c: &mut UnixStream) -> Vec<Value> {
    let mut all = vec![0; 1 << 16];
    let n = c.read(&mut all).unwrap_or(0);
    let lines = all[..n].split(|&b| b == b'\n').filter(|l| !l.is_empty());
    lines.map(|l| serde_json::from_slice(l).unwrap()).collect()
}

#[test]
fn socket_answers_others_while_picking() {
    let mut d = desk(1);
    let _r = listen(&mut d, "soket");
    let (mut a, mut b) = (dial(&mut d), dial(&mut d));
    // until the reply, the same connection's next request waits too.
    assert_eq!(
        say(&mut d, &mut a, "\"PickCapture\"\n\"Version\"\n").len(),
        0
    );
    assert!(d.s.picker.is_open());
    assert_eq!(say(&mut d, &mut b, "\"Version\"\n").len(), 1);
    let busy = say(&mut d, &mut b, "\"PickCapture\"\n");
    assert_eq!(busy, [json!({ "Ok": { "PickedCapture": null } })]);
    std::thread::sleep(Duration::from_millis(420));
    d.key(ENTER);
    settle(&mut d.s);
    let got = hear(&mut a);
    assert_eq!(
        got[0],
        json!({ "Ok": { "PickedCapture": "Monitor: ZEPPELIN-1" } })
    );
    assert!(got[1]["Ok"]["Version"].is_string());
}

#[test]
fn pick_window_matches_niris_shape() {
    let mut d = desk(2);
    let _r = listen(&mut d, "pencere");
    let mut a = dial(&mut d);
    say(&mut d, &mut a, "\"PickWindow\"\n");
    std::thread::sleep(Duration::from_millis(420));
    let Source::Window(id) = d.sources()[1] else {
        panic!()
    };
    d.key(RIGHT);
    d.key(ENTER);
    settle(&mut d.s);
    let got = hear(&mut a);
    let mut b = dial(&mut d);
    let all = say(&mut d, &mut b, "\"Windows\"\n");
    let all = all[0]["Ok"]["Windows"].as_array().unwrap().clone();
    let window = all.iter().find(|w| w["id"] == id).unwrap();
    assert_eq!(&got[0]["Ok"]["PickedWindow"], window);
    say(&mut d, &mut a, "\"PickWindow\"\n");
    d.key(ESC);
    settle(&mut d.s);
    assert_eq!(hear(&mut a), [json!({ "Ok": { "PickedWindow": null } })]);
}

#[test]
fn closed_asker_closes_the_picker() {
    let mut d = desk(1);
    let _r = listen(&mut d, "giden");
    let mut a = dial(&mut d);
    say(&mut d, &mut a, "\"PickCapture\"\n");
    assert!(d.s.picker.is_open());
    drop(a);
    settle(&mut d.s);
    d.step();
    assert!(!d.s.picker.is_open());
    let mut b = dial(&mut d);
    say(&mut d, &mut b, "\"PickCapture\"\n");
    assert!(d.s.picker.is_open(), "a new one can open");
}

/// the portal's session; did the question come out?
fn portal_asks(d: &mut Desk, program: &str) -> bool {
    let mut c = connect(&mut d.s);
    let who = Identity {
        program: program.into(),
        ..Identity::of(std::process::id() as i32)
    };
    d.s.identify(d.s.core.clients, who);
    let registry = c.id();
    c.send(1, 1, &[registry]);
    let output = c.bind(registry, 8, "wl_output", 4);
    let sources = c.bind(
        registry,
        23,
        "ext_output_image_capture_source_manager_v1",
        1,
    );
    let manager = c.bind(registry, 24, "ext_image_copy_capture_manager_v1", 1);
    let (source, session) = (c.id(), c.id());
    c.send(sources, 0, &[source, output]);
    c.send(manager, 0, &[session, source, 0]);
    settle(&mut d.s);
    d.step();
    let done = c.recv().iter().any(|m| (m.id, m.op) == (session, 4));
    let asked = d.s.prompt.is_open();
    assert_ne!(done, asked);
    drop(c);
    settle(&mut d.s);
    d.step();
    asked
}

#[test]
fn picked_source_is_captured_without_asking() {
    const PORTAL: &str = "xdg-desktop-portal-wlr/xdg-desktop-portal-wlr";
    let mut d = desk(1);
    d.s.permits = asking();
    let _r = listen(&mut d, "portal");
    assert!(portal_asks(&mut d, PORTAL), "asked when nothing is selected");
    let choose = |d: &mut Desk, window: bool| {
        let mut a = dial(d);
        say(d, &mut a, "\"PickCapture\"\n");
        std::thread::sleep(Duration::from_millis(420));
        if window {
            d.key(TAB);
        }
        d.key(ENTER);
    };
    choose(&mut d, false);
    assert!(portal_asks(&mut d, "grim/grim"), "another cannot benefit");
    assert!(!portal_asks(&mut d, PORTAL));
    assert!(
        !portal_asks(&mut d, PORTAL),
        "the preview and the stream are separate sessions"
    );
    choose(&mut d, true);
    assert!(
        portal_asks(&mut d, PORTAL),
        "a window was selected, the screen was requested"
    );
    choose(&mut d, false);
    let mut a = dial(&mut d);
    say(&mut d, &mut a, "\"PickCapture\"\n");
    d.key(ESC);
    assert!(
        portal_asks(&mut d, PORTAL),
        "when cancelled the previous selection also ends"
    );
}

/// a still mouse doesn't undo the arrows' selection.
#[test]
fn resting_pointer_does_not_undo_the_arrows() {
    let mut d = desk(4);
    d.ready(Kinds::Windows);
    let (spots, _) = d.s.picker.shown();
    let (x, y) = spots[0].1;
    d.s.with_seat(|seat, s| seat.motion(s, x, y, 1));
    d.step();
    d.key(RIGHT);
    d.key(DOWN);
    d.step();
    assert_eq!(d.selected(), 3);
    d.s.with_seat(|seat, s| seat.motion(s, x + 1.0, y, 1));
    d.step();
    assert_eq!(d.selected(), 0, "moving again selects by mouse");
}

/// a window arriving while open is added at the end: the pressed and released place is the same source.
#[test]
fn new_window_does_not_shift_the_tiles() {
    let mut d = desk(3);
    d.ready(Kinds::Windows);
    let before = d.sources();
    let (spots, _) = d.s.picker.shown();
    let (x, y) = spots[1].1;
    d.s.with_seat(|seat, s| {
        seat.motion(s, x, y, 1);
        seat.button(s, 0x110, true, 1);
    });
    d.open(200);
    let after = d.sources();
    assert_eq!((after.len(), &after[..3]), (4, &before[..]));
    d.s.with_seat(|seat, s| seat.button(s, 0x110, false, 1));
    d.step();
    assert_eq!(d.picked(), [Some(before[1])]);
}

/// when the selected window closes, its neighbor is not selected automatically.
#[test]
fn closed_choice_must_be_chosen_again() {
    let mut d = desk(3);
    d.ready(Kinds::Windows);
    d.apps.pop(); // the selected one, the most recently opened window
    settle(&mut d.s);
    d.step();
    d.key(ENTER);
    assert!(d.s.picker.is_open());
    assert_eq!(d.picked().len(), 0);
    let chosen = d.sources()[0];
    d.key(RIGHT);
    d.key(ENTER);
    assert_eq!(d.picked(), [Some(chosen)]);
}
