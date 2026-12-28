//! hardware cursor: the cursor drawn by the card isn't part of the frames.

mod common;

use common::*;
use std::sync::Arc;
use zeppelin::binds::{Binds, MainMod};
use zeppelin::compose::{self, CursorImage, Frame};
use zeppelin::config::{Config, Width};
use zeppelin::screens::OutputId;
use zeppelin::seat::{Cursor, Seat};
use zeppelin::server::{POINTER, Server};
use zeppelin::shell::Shell;
use zeppelin::vk::{Gpu, GpuKind};

const SIZE: (u32, u32) = (640, 360);

struct Desk {
    s: Box<Server>,
    c: RawClient,
    ids: Ids,
    pool: u32,
    shm: Shm,
    gpu: Arc<Gpu>,
    now: u64,
    pointer: u32,
    window: u32,
}

fn desk() -> Desk {
    let gpu = Gpu::new(GpuKind::Llvmpipe, &[], true).unwrap();
    let (mut s, mut c) = pair();
    let mut config = Config::default();
    config.layout.default_width = Width::Proportion(1.0);
    s.shell = Some(Box::new(Shell::new(&config, 0)));
    s.seat = Some(Box::new(Seat::new(&config.input).unwrap()));
    s.binds = Some(Binds::new(&mut s).unwrap());
    s.configure(&config, MainMod::Super);
    s.step(0, SIZE);
    let ids = c.bind_all();
    let shm = Shm::new(1 << 20);
    let pool = c.pool(&ids, &shm);
    let seat = c.bind(ids.registry, 5, "wl_seat", 5);
    let pointer = c.id();
    c.send(seat, 0, &[pointer]);
    let window = c.window(&mut s, &ids);
    let b = c.buffer(pool, 0, 300, 200, XRGB);
    c.attach(window, b);
    c.commit(window);
    settle(&mut s);
    let mut d = Desk {
        s,
        c,
        ids,
        pool,
        shm,
        gpu,
        now: 0,
        pointer,
        window,
    };
    d.frame();
    d.frame();
    d.motion(100.0, 100.0);
    d
}

impl Desk {
    fn id(&self) -> OutputId {
        self.s.shell.as_ref().unwrap().outputs()[0].id
    }

    fn frame(&mut self) -> Frame {
        self.now += 3_000_000_000;
        self.s.step(self.now, SIZE);
        let f = compose::frame(&mut self.s, &self.gpu, SIZE);
        settle(&mut self.s);
        f
    }

    fn motion(&mut self, x: f64, y: f64) {
        self.s.with_seat(|seat, s| seat.motion(s, x, y, 1));
        settle(&mut self.s);
    }

    fn image(&mut self, known: (u64, u64)) -> CursorImage {
        compose::cursor_image(&mut self.s, &self.gpu, 256, known)
    }

    /// the client gives its own cursor; returns the surface.
    fn client_cursor(&mut self, w: i32, h: i32, format: u32) -> u32 {
        let surface = self.c.surface(&self.ids);
        let pixels = [10u8, 20, 30, 40].repeat((w * h) as usize);
        self.shm.write(300 * 200 * 4, &pixels);
        let b = self.c.buffer(self.pool, 300 * 200 * 4, w, h, format);
        self.c.attach(surface, b);
        self.c.commit(surface);
        let enter = self.c.recv();
        let enter = enter.iter().rfind(|m| (m.id, m.op) == (self.pointer, 0));
        let serial = enter.expect("fare pencerede").body[0];
        self.c.send(self.pointer, 0, &[serial, surface, 3, 4]);
        settle(&mut self.s);
        assert_eq!(error_of(&self.c.recv()), None);
        surface
    }
}

#[test]
fn motion_costs_no_frame_when_the_plane_shows_the_cursor() {
    let mut d = desk();
    d.frame();
    d.motion(120.0, 100.0);
    assert!(!d.frame().is_empty(), "the software cursor is drawn");
    d.s.cursor_planes = vec![d.id()];
    let f = d.frame();
    assert!(!f.is_empty(), "the old cursor is erased");
    let n = f.draws.len();
    d.motion(200.0, 150.0);
    let f = d.frame();
    assert!(f.is_empty() && f.draws.len() == n);
    // when it returns it is drawn again, even if its place didn't change.
    d.s.cursor_planes.clear();
    let f = d.frame();
    assert!(!f.is_empty() && f.draws.len() == n + 1);
}

#[test]
fn motion_only_marks_the_pointer() {
    let mut d = desk();
    d.frame();
    d.s.core.dirty = 0;
    d.s.with_seat(|seat, s| seat.motion(s, 130.0, 100.0, 1));
    assert_eq!(d.s.core.dirty, POINTER);
}

#[test]
fn image_is_sent_once() {
    let mut d = desk();
    let CursorImage::New {
        key, size, data, ..
    } = d.image((0, 0))
    else {
        panic!("tema imleci");
    };
    assert_eq!(data.len(), (size.0 * size.1 * 4) as usize);
    assert!(data.chunks(4).any(|p| p[3] > 0));
    assert!(matches!(d.image(key), CursorImage::Same { .. }));
    let surface = d.client_cursor(24, 32, ARGB);
    let CursorImage::New {
        key,
        size,
        hot,
        data,
    } = d.image(key)
    else {
        panic!("istemcinin imleci");
    };
    assert_eq!((size, hot), ((24, 32), (3.0, 4.0)));
    assert_eq!(data[..4], [10, 20, 30, 40]);
    assert!(matches!(d.image(key), CursorImage::Same { .. }));
    // new content is a new image.
    let b = d.c.buffer(d.pool, 300 * 200 * 4, 24, 32, ARGB);
    d.c.attach(surface, b);
    d.c.damage_buffer(surface, 0, 0, 24, 32);
    d.c.commit(surface);
    settle(&mut d.s);
    assert!(matches!(d.image(key), CursorImage::New { .. }));
}

#[test]
fn unfit_images_are_drawn_by_us() {
    let mut d = desk();
    d.client_cursor(24, 24, XRGB);
    assert!(matches!(d.image((0, 0)), CursorImage::Unfit), "no alpha");
    let mut d = desk();
    d.client_cursor(300, 24, ARGB);
    assert!(matches!(d.image((0, 0)), CursorImage::Unfit), "large");
    let mut d = desk();
    d.s.with_seat(|seat, _| seat.cursor = Cursor::Hidden);
    assert!(matches!(d.image((0, 0)), CursorImage::Hidden));
}

#[test]
fn image_read_for_the_plane_still_reaches_the_gpu_later() {
    let mut d = desk();
    d.s.cursor_planes = vec![d.id()];
    d.client_cursor(24, 24, ARGB);
    let CursorImage::New { key, .. } = d.image((0, 0)) else {
        panic!();
    };
    assert!(d.frame().uploads.is_empty(), "no work for the GPU");
    let _ = key;
    d.s.cursor_planes.clear();
    let f = d.frame();
    assert_eq!(f.uploads.len(), 1, "the software cursor is filled");
    let _ = d.window;
}

#[test]
fn moving_client_cursor_keeps_its_frames() {
    let mut d = desk();
    d.s.cursor_planes = vec![d.id()];
    let surface = d.client_cursor(24, 24, ARGB);
    let callback = d.c.id();
    d.c.send(surface, 3, &[callback]);
    d.c.commit(surface);
    settle(&mut d.s);
    let id = d.id();
    assert!(compose::is_awaited(&d.s, id));
    compose::frame_shown(&mut d.s, 1);
    settle(&mut d.s);
    let got = d.c.recv();
    assert!(got.iter().any(|m| (m.id, m.op) == (callback, 0)));
}
