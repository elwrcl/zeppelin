//! debug overlay: produced and shown frames are counted separately.

mod common;

use common::*;
use std::sync::Arc;
use std::time::Duration;
use zeppelin::binds::{Binds, MainMod};
use zeppelin::compose::{self, BACKGROUND};
use zeppelin::config::{Config, Width};
use zeppelin::seat::Seat;
use zeppelin::server::Server;
use zeppelin::shell::Shell;
use zeppelin::vk::offscreen::Offscreen;
use zeppelin::vk::{Gpu, GpuKind};

const SIZE: (u32, u32) = (900, 400);

struct Desk {
    s: Box<Server>,
    c: RawClient,
    ids: Ids,
    pool: u32,
    _shm: Shm,
    gpu: Arc<Gpu>,
    now: u64,
}

fn desk() -> Desk {
    let gpu = Gpu::new(GpuKind::Llvmpipe, &[], true).unwrap();
    let (mut s, mut c) = pair();
    let mut config = Config::default();
    config.layout.default_width = Width::Proportion(0.4);
    s.shell = Some(Box::new(Shell::new(&config, 0)));
    s.seat = Some(Box::new(Seat::new(&config.input).unwrap()));
    s.binds = Some(Binds::new(&mut s).unwrap());
    s.configure(&config, MainMod::Super);
    s.step(0, SIZE);
    let ids = c.bind_all();
    let shm = Shm::new(1 << 16);
    let pool = c.pool(&ids, &shm);
    Desk {
        s,
        c,
        ids,
        pool,
        _shm: shm,
        gpu,
        now: 0,
    }
}

impl Desk {
    fn window(&mut self) -> u32 {
        let w = self.c.window(&mut self.s, &self.ids);
        self.commit(w);
        self.frame();
        self.frame();
        w
    }

    fn commit(&mut self, w: u32) {
        let b = self.c.buffer(self.pool, 0, 64, 64, XRGB);
        self.c.attach(w, b);
        self.c.damage_buffer(w, 0, 0, 64, 64);
        self.c.commit(w);
        settle(&mut self.s);
    }

    /// draws a frame and shows it on screen.
    fn frame(&mut self) -> Vec<u8> {
        self.now += 3_000_000_000;
        self.s.step(self.now, SIZE);
        let f = compose::frame(&mut self.s, &self.gpu, SIZE);
        let mut target = Offscreen::new(&self.gpu, SIZE.0, SIZE.1).unwrap();
        let out = target.render(&f.uploads, &f.foreign, &f.draws, BACKGROUND);
        compose::frame_shown(&mut self.s, 1);
        settle(&mut self.s);
        assert_eq!(self.gpu.validation_errors(), 0);
        out.unwrap()
    }

    fn f12(&mut self) {
        for (key, down) in [(125, true), (88, true), (88, false), (125, false)] {
            self.s.input_key(key, down, 1);
        }
    }
}

#[test]
fn made_and_shown_frames_are_counted_apart() {
    let mut d = desk();
    let (_still, busy) = (d.window(), d.window());
    d.f12();
    assert!(d.s.debug.is_open());
    d.frame();
    // three commits per screen frame: two are never visible.
    for _ in 0..6 {
        for _ in 0..3 {
            d.commit(busy);
        }
        d.frame();
    }
    std::thread::sleep(Duration::from_millis(520));
    d.s.refresh_debug();
    let r = d.s.debug.report().unwrap().clone();
    assert_eq!(r.windows.len(), 2, "{r:?}");
    let (first, second) = (&r.windows[0], &r.windows[1]);
    assert!((first.made / first.shown - 3.0).abs() < 0.01, "{r:?}");
    assert_eq!((second.made, second.shown), (0.0, 0.0));
    assert_eq!((first.size, first.kind), ((64, 64), "SHM"));
    let out = d.frame();
    let ink = out.chunks(4).filter(|p| p[1] > 120).count();
    assert!(ink > 300, "panel has no text: {ink}");
    if let Some(dir) = std::env::var_os("ZP_SHOTS") {
        let mut ppm = format!("P6 {} {} 255\n", SIZE.0, SIZE.1).into_bytes();
        ppm.extend(out.chunks(4).flat_map(|p| [p[2], p[1], p[0]]));
        std::fs::write(std::path::Path::new(&dir).join("debug.ppm"), ppm).unwrap();
    }
    d.f12();
    assert!(!d.s.debug.is_open());
    d.frame();
}

#[test]
fn text_report_counts_without_a_panel() {
    let mut d = desk();
    let (_still, busy) = (d.window(), d.window());
    assert!(d.s.debug_text().is_err(), "nothing was measured");
    d.s.watch_debug();
    assert!(!d.s.debug.is_open());
    d.frame();
    for _ in 0..6 {
        for _ in 0..3 {
            d.commit(busy);
        }
        d.frame();
    }
    std::thread::sleep(Duration::from_millis(200));
    let text = d.s.debug_text().unwrap();
    let rows = text
        .lines()
        .skip_while(|l| !l.starts_with("window"))
        .skip(1);
    let rows: Vec<Vec<&str>> = rows.map(|l| l.split_whitespace().rev().collect()).collect();
    assert_eq!(rows.len(), 2, "{text}");
    // from the right: buffer, size, gpu, shown, made.
    let number = |t: &str| t.parse::<f64>().unwrap();
    let (made, shown) = (number(rows[0][4]), number(rows[0][3]));
    assert!((made / shown - 3.0).abs() < 0.1, "{text}");
    assert_eq!(rows[0][..2], ["SHM", "64x64"]);
    assert!(d.s.debug_text().is_err(), "the measurement is over");
}

#[test]
fn users_own_f12_is_kept() {
    let mut d = desk();
    let (config, _) = Config::parse("binds { Mod+F12 { close-window; }; }").unwrap();
    d.s.configure(&config, MainMod::Super);
    d.f12();
    assert!(!d.s.debug.is_open());
}
