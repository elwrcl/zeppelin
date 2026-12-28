//! permission question: appearance, input and waiting ones.

mod common;

use common::*;
use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;
use zeppelin::abi::{Client, Surface};
use zeppelin::compose::{self, BACKGROUND};
use zeppelin::config::{Action, Config, Width};
use zeppelin::identity::Identity;
use zeppelin::permit::{Answer, Cap, Permits};
use zeppelin::seat::Seat;
use zeppelin::server::Server;
use zeppelin::shell::Shell;
use zeppelin::vk::offscreen::Offscreen;
use zeppelin::vk::{Gpu, GpuKind};

const SIZE: (u32, u32) = (800, 480);
const LEFT: u32 = 0x110;

type Answers = Rc<RefCell<Vec<(&'static str, bool)>>>;

struct Desk {
    s: Box<Server>,
    c: RawClient,
    client: *mut Client,
    window: *mut Surface,
    ids: Ids,
    pointer: u32,
    keyboard: u32,
    now: u64,
    gpu: Arc<Gpu>,
    target: Offscreen,
    /// whether anything was drawn in the last frame and whether there was damage.
    idle: bool,
    answers: Answers,
    dir: std::path::PathBuf,
    _shm: Shm,
}

impl Drop for Desk {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn who(program: &str, pid: i32) -> Identity {
    Identity {
        program: program.into(),
        exe: format!("/nix/store/abc-{program}").into(),
        pid,
        ..Identity::of(std::process::id() as i32)
    }
}

/// a white window covering the screen; its client counts as `grim/grim`.
fn desk(name: &str) -> Desk {
    let gpu = Gpu::new(GpuKind::Llvmpipe, &[], true).unwrap();
    let target = Offscreen::new(&gpu, SIZE.0, SIZE.1).unwrap();
    let mut config = Config::default();
    config.layout.default_width = Width::Proportion(1.0);
    config.layout.gaps = 0.0;
    config.layout.struts = Default::default();
    let mut s = Server::new().unwrap();
    s.shell = Some(Box::new(Shell::new(&config, 0)));
    let mut seat = Seat::new(&config.input).unwrap();
    seat.can_constrain = true;
    s.seat = Some(Box::new(seat));
    let dir = std::env::temp_dir().join(format!("zp-prompt-{name}-{}", std::process::id()));
    s.permits = Some(Permits::open(&dir.join("p.json")));
    s.step(1, SIZE);
    let mut c = connect(&mut s);
    let client = s.core.clients;
    s.identify(client, who("grim/grim", 10));
    let registry = c.id();
    c.send(1, 1, &[registry]);
    let ids = Ids {
        registry,
        compositor: c.bind(registry, 1, "wl_compositor", 4),
        shm: c.bind(registry, 2, "wl_shm", 1),
        wm_base: c.bind(registry, 3, "xdg_wm_base", 3),
    };
    let seat = c.bind(registry, 5, "wl_seat", 7);
    let (pointer, keyboard) = (c.id(), c.id());
    c.send(seat, 0, &[pointer]);
    c.send(seat, 1, &[keyboard]);
    let shm = Shm::new(1 << 22);
    shm.write(0, &vec![255; (SIZE.0 * SIZE.1 * 4) as usize]);
    let pool = c.pool(&ids, &shm);
    let surface = c.window(&mut s, &ids);
    let window = *s.surfaces().last().unwrap();
    let b = c.buffer(pool, 0, SIZE.0 as i32, SIZE.1 as i32, XRGB);
    c.attach(surface, b);
    c.commit(surface);
    settle(&mut s);
    let mut d = Desk {
        s,
        c,
        client,
        window,
        ids,
        pointer,
        keyboard,
        now: 0,
        gpu,
        target,
        idle: false,
        answers: Answers::default(),
        dir,
        _shm: shm,
    };
    d.step();
    d.step();
    d.c.recv();
    d
}

impl Desk {
    fn step(&mut self) -> Vec<u8> {
        self.now += 3_000_000_000;
        self.s.step(self.now, SIZE);
        let f = compose::frame(&mut self.s, &self.gpu, SIZE);
        self.idle = f.is_empty();
        let out = self
            .target
            .render(&f.uploads, &f.foreign, &f.draws, BACKGROUND)
            .unwrap();
        settle(&mut self.s);
        assert_eq!(self.gpu.validation_errors(), 0);
        out
    }

    fn ask(&mut self, c: *mut Client, cap: Cap, tag: &'static str) {
        let answers = self.answers.clone();
        self.s
            .ask(c, cap, move |_, yes| answers.borrow_mut().push((tag, yes)));
    }

    fn answers(&self) -> Vec<(&'static str, bool)> {
        self.answers.take()
    }

    /// waits until the question's protection time runs out.
    fn ready(&mut self) {
        self.step();
        std::thread::sleep(Duration::from_millis(420));
    }

    fn motion(&mut self, (x, y): (f64, f64)) {
        self.s.with_seat(|seat, s| seat.motion(s, x, y, 1));
        settle(&mut self.s);
    }

    fn button(&mut self, down: bool) {
        self.s.with_seat(|seat, s| seat.button(s, LEFT, down, 1));
        settle(&mut self.s);
    }

    fn click(&mut self, a: Answer) {
        let at = self.s.prompt.button_at(a).expect("no button");
        self.motion(at);
        self.button(true);
        self.button(false);
        self.step();
    }

    /// a second, separate program.
    fn other(&mut self, program: &str, pid: i32) -> (RawClient, *mut Client) {
        let c = connect(&mut self.s);
        let client = self.s.core.clients;
        self.s.identify(client, who(program, pid));
        (c, client)
    }

    fn events(&mut self, id: u32) -> Vec<u32> {
        let m = self.c.recv();
        m.iter().filter(|m| m.id == id).map(|m| m.op).collect()
    }
}

fn pixel(out: &[u8], x: i32, y: i32) -> [u8; 3] {
    let at = ((y * SIZE.0 as i32 + x) * 4) as usize;
    [out[at], out[at + 1], out[at + 2]]
}

const WHITE: [u8; 3] = [255; 3];

#[test]
fn prompt_is_drawn_above_fullscreen() {
    let mut d = desk("ustte");
    d.s.act(&Action::FullscreenWindow);
    d.step();
    assert_eq!(d.s.prompt.rect(), None);
    d.ask(d.client, Cap::Capture, "a");
    let out = d.step();
    let [x, y, w, h] = d.s.prompt.rect().unwrap();
    assert_eq!((w, y), (560, 12));
    assert_ne!(pixel(&out, x + 4, y + 4), WHITE);
    assert_eq!(pixel(&out, x - 1, y + h / 2), WHITE);
    assert_eq!(pixel(&out, x + w, y + h / 2), WHITE);
    if let Some(dir) = std::env::var_os("ZP_SHOTS") {
        let mut ppm = format!("P6 {} {} 255\n", SIZE.0, SIZE.1).into_bytes();
        ppm.extend(out.chunks(4).flat_map(|p| [p[2], p[1], p[0]]));
        std::fs::write(std::path::Path::new(&dir).join("prompt.ppm"), ppm).unwrap();
    }
    d.ready();
    d.click(Answer::Once);
    assert_eq!(d.answers(), [("a", true)]);
    let out = d.step();
    assert_eq!(pixel(&out, x + 4, y + 4), WHITE, "closed");
}

#[test]
fn early_click_does_nothing() {
    let mut d = desk("erken");
    d.ask(d.client, Cap::Capture, "a");
    d.step();
    d.click(Answer::Always);
    assert_eq!(d.answers(), vec![]);
    assert!(d.s.prompt.is_open());
    d.ready();
    d.click(Answer::Always);
    assert_eq!(d.answers(), [("a", true)]);
    d.ask(d.client, Cap::Capture, "b");
    assert_eq!(d.answers(), [("b", true)], "saved, not asked");
}

#[test]
fn press_and_release_must_match() {
    let mut d = desk("basma");
    d.ask(d.client, Cap::Capture, "a");
    d.ready();
    let at = |d: &Desk, a| d.s.prompt.button_at(a).unwrap();
    d.motion(at(&d, Answer::Always));
    d.button(true);
    d.motion(at(&d, Answer::Never));
    d.button(false);
    d.step();
    d.motion((400.0, 400.0));
    d.button(true);
    d.motion(at(&d, Answer::Always));
    d.button(false);
    d.step();
    assert_eq!(d.answers(), vec![]);
}

#[test]
fn keys_go_to_the_window_while_asking() {
    let mut d = desk("tus");
    d.ask(d.client, Cap::Capture, "a");
    d.ready();
    d.motion(d.s.prompt.button_at(Answer::Always).unwrap());
    d.c.recv();
    for code in [28, 1, 57] {
        for down in [true, false] {
            d.s.with_seat(|seat, s| seat.key(s, code, down, 1));
        }
    }
    settle(&mut d.s);
    assert_eq!(d.events(d.keyboard), [3; 6]);
    d.step();
    assert_eq!(d.answers(), vec![]);
    let focus = d.s.seat.as_ref().unwrap().keyboard_focus();
    assert_eq!(focus, Some(d.window));
}

#[test]
fn pointer_does_not_reach_the_window_below() {
    let mut d = desk("fare");
    d.motion((400.0, 60.0));
    d.c.recv();
    d.ask(d.client, Cap::Capture, "a");
    d.ready();
    assert_eq!(d.events(d.pointer), [1, 5], "the question takes the mouse under it");
    d.button(true);
    d.button(false);
    assert_eq!(d.events(d.pointer), [0u32; 0]);
    d.motion((400.0, 400.0));
    assert_eq!(d.events(d.pointer)[0], 0, "outside, still the window's");
    // a drag starting on the window continues above the question too.
    d.button(true);
    d.c.recv();
    d.motion((400.0, 60.0));
    d.button(false);
    let e = d.events(d.pointer);
    assert!(e.contains(&2) && e.contains(&3), "{e:?}");
}

#[test]
fn locked_pointer_cannot_answer() {
    let mut d = desk("kilit");
    d.ask(d.client, Cap::Capture, "a");
    d.step();
    let at = d.s.prompt.button_at(Answer::Once).unwrap();
    d.click(Answer::Deny); // too early: does not count
    d.ready();
    d.motion((400.0, 400.0));
    let pins =
        d.c.bind(d.ids.registry, 14, "zwp_pointer_constraints_v1", 1);
    let lock = d.c.id();
    let surface = unsafe { (*d.window).id };
    d.c.send(pins, 1, &[lock, surface, d.pointer, 0, 2]);
    settle(&mut d.s);
    d.step();
    assert!(d.events(lock).contains(&0), "kilitlendi");
    d.motion(at);
    d.button(true);
    d.button(false);
    d.step();
    assert_eq!(d.answers(), vec![]);
    assert!(d.events(d.pointer).contains(&3), "the click is the game's");
}

#[test]
fn requests_of_one_program_merge() {
    let mut d = desk("birlesme");
    d.ask(d.client, Cap::Capture, "a");
    d.ask(d.client, Cap::Capture, "b");
    d.ready();
    d.click(Answer::Deny);
    assert_eq!(d.answers(), [("a", false), ("b", false)]);
    assert!(!d.s.prompt.is_open());
    d.ask(d.client, Cap::Capture, "c");
    assert_eq!(d.answers(), [("c", false)], "valid for the process");
}

#[test]
fn second_program_waits_its_turn() {
    let mut d = desk("sira");
    let (_c, other) = d.other("b/b", 11);
    let (_e, twin) = d.other("grim/grim", 12);
    d.ask(d.client, Cap::Capture, "a");
    d.ask(other, Cap::Capture, "b");
    d.ask(twin, Cap::Capture, "ikiz");
    d.ready();
    d.click(Answer::Never);
    // the record also answers the other process of the same program; another waits its turn.
    assert_eq!(d.answers(), [("a", false), ("ikiz", false)]);
    assert!(d.s.prompt.is_open());
    d.click(Answer::Once);
    assert_eq!(d.answers(), vec![], "the new question also has a protection time");
    d.ready();
    d.click(Answer::Once);
    assert_eq!(d.answers(), [("b", true)]);
}

#[test]
fn dead_asker_takes_the_prompt_away() {
    let mut d = desk("olu");
    let (c, other) = d.other("b/b", 11);
    d.ask(other, Cap::Capture, "b");
    d.ask(d.client, Cap::Capture, "a");
    d.ready();
    drop(c);
    settle(&mut d.s);
    d.step();
    assert!(d.s.prompt.is_open(), "the next question arrived");
    d.click(Answer::Once);
    assert_eq!(d.answers(), vec![], "a click on the old question does not count");
    d.ready();
    d.click(Answer::Once);
    assert_eq!(d.answers(), [("a", true)]);
}

#[test]
fn idle_prompt_draws_no_frames() {
    let mut d = desk("bos");
    d.ask(d.client, Cap::Capture, "a");
    d.step();
    d.step();
    assert!(d.idle);
    assert!(!d.s.is_animating());
    d.motion(d.s.prompt.button_at(Answer::Once).unwrap());
    assert!(d.s.is_animating(), "button is filling");
    std::thread::sleep(Duration::from_millis(250));
    assert!(!d.s.is_animating());
    d.step();
    assert!(!d.idle);
    d.step();
    assert!(d.idle);
}

#[test]
fn unknown_program_cannot_be_remembered() {
    let mut d = desk("adsiz");
    d.s.identify(d.client, who("", 10));
    d.ask(d.client, Cap::Layer, "a");
    d.step();
    assert_eq!(d.s.prompt.button_at(Answer::Always), None);
    assert!(d.s.prompt.button_at(Answer::Once).is_some());
}
