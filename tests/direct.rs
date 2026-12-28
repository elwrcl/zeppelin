//! when is a window chosen that the card can show directly?

mod common;

use common::*;
use std::os::fd::AsRawFd;
use std::sync::Arc;
use zeppelin::binds::{Binds, MainMod};
use zeppelin::compose::{self, Direct};
use zeppelin::config::{Action, Config};
use zeppelin::dmabuf::{ARGB8888, XRGB8888, modifier_of};
use zeppelin::screens::OutputId;
use zeppelin::seat::{Cursor, Seat};
use zeppelin::server::Server;
use zeppelin::shell::Shell;
use zeppelin::vk::export::Exported;
use zeppelin::vk::import::VkImporter;
use zeppelin::vk::{Gpu, GpuKind};

const SIZE: (u32, u32) = (640, 480);
const X_TILED: u64 = 0x100_0000_0000_0001;

struct Desk {
    s: Box<Server>,
    c: RawClient,
    ids: Ids,
    gpu: Arc<Gpu>,
    dmabuf: u32,
    window: u32,
    top: u32,
    now: u64,
    kept: Vec<Exported>,
}

fn desk() -> Desk {
    let gpu = Gpu::new(GpuKind::Hasvk, &[], true).unwrap();
    let (mut s, mut c) = pair();
    s.set_importer(Box::new(VkImporter::new(&gpu).unwrap()))
        .unwrap();
    let mut config = Config::default();
    config.layout.default_width = zeppelin::config::Width::Proportion(0.5);
    s.shell = Some(Box::new(Shell::new(&config, 0)));
    s.seat = Some(Box::new(Seat::new(&config.input).unwrap()));
    s.binds = Some(Binds::new(&mut s).unwrap());
    s.configure(&config, MainMod::Super);
    s.step(0, SIZE);
    let ids = c.bind_all();
    let dmabuf = c.bind(ids.registry, 4, "zwp_linux_dmabuf_v1", 3);
    let window = c.surface(&ids);
    let (xdg, top) = (c.id(), c.id());
    c.send(ids.wm_base, 2, &[xdg, window]);
    c.send(xdg, 1, &[top]);
    c.commit(window);
    settle(&mut s);
    let m = c.recv();
    let serial = m.iter().rfind(|m| (m.id, m.op) == (xdg, 0)).unwrap();
    c.send(xdg, 4, &serial.body);
    let mut d = Desk {
        s,
        c,
        ids,
        gpu,
        dmabuf,
        window,
        top,
        now: 0,
        kept: Vec::new(),
    };
    let b = d.buffer(SIZE, XRGB8888);
    d.show(b);
    d.s.act(&Action::FullscreenWindow);
    d.step();
    d.step();
    d
}

impl Desk {
    fn id(&self) -> OutputId {
        self.s.shell.as_ref().unwrap().outputs()[0].id
    }

    fn step(&mut self) {
        self.now += 3_000_000_000;
        self.s.step(self.now, SIZE);
        settle(&mut self.s);
        assert_eq!(error_of(&self.c.recv()), None);
    }

    fn buffer(&mut self, (w, h): (u32, u32), format: u32) -> u32 {
        let e = Exported::new(&self.gpu, w, h, format, X_TILED).unwrap();
        e.fill(&[9u8, 9, 9, 255].repeat((w * h) as usize)).unwrap();
        let (params, b) = (self.c.id(), self.c.id());
        self.c.send(self.dmabuf, 1, &[params]);
        let m = [(X_TILED >> 32) as u32, X_TILED as u32];
        let body = [0, e.planes[0].0, e.planes[0].1, m[0], m[1]];
        self.c.send_fd(params, 1, &body, e.fd.as_raw_fd());
        self.c.send(params, 3, &[b, w, h, format, 0]);
        self.kept.push(e);
        b
    }

    fn show(&mut self, b: u32) {
        self.c.attach(self.window, b);
        self.c.damage_buffer(self.window, 0, 0, 4096, 4096);
        self.c.commit(self.window);
        settle(&mut self.s);
        self.step();
    }

    fn direct(&mut self) -> Option<Direct> {
        let id = self.id();
        compose::direct(&mut self.s, &self.gpu, id)
    }
}

#[test]
fn lone_fullscreen_window_goes_to_the_display() {
    let mut d = desk();
    let got = d.direct().expect("direct");
    assert_eq!(
        (got.src, got.dst),
        ([0.0, 0.0, 640.0, 480.0], [0, 0, 640, 480])
    );
    assert_eq!(modifier_of(unsafe { &*got.buffer }), Some(X_TILED));
    assert_eq!(d.direct(), Some(got), "same content, same version");
    let b = d.buffer(SIZE, XRGB8888);
    d.show(b);
    let next = d.direct().unwrap();
    assert!(next.buffer != got.buffer && next.stamp != got.stamp);
    d.s.act(&Action::FullscreenWindow);
    d.step();
    assert_eq!(d.direct(), None, "not fullscreen");
}

#[test]
fn small_picture_is_stretched_by_the_display() {
    let mut d = desk();
    let viewporter = d.c.bind(d.ids.registry, 12, "wp_viewporter", 1);
    let viewport = d.c.id();
    d.c.send(viewporter, 1, &[viewport, d.window]);
    d.c.send(viewport, 2, &[640, 480]);
    let b = d.buffer((320, 240), XRGB8888);
    d.show(b);
    let got = d.direct().expect("gerilir");
    assert_eq!(
        (got.src, got.dst),
        ([0.0, 0.0, 320.0, 240.0], [0, 0, 640, 480])
    );
}

#[test]
fn anything_on_top_brings_our_frames_back() {
    let mut d = desk();
    assert!(d.direct().is_some());
    // if drawing the cursor is left to us, the frame is ours too; if the card draws it, it isn't.
    d.s.with_seat(|seat, s| seat.motion(s, 10.0, 10.0, 1));
    assert_eq!(d.direct(), None);
    d.s.cursor_planes = vec![d.id()];
    assert!(d.direct().is_some());
    d.s.cursor_planes.clear();
    d.s.with_seat(|seat, _| seat.cursor = Cursor::Hidden);
    assert!(d.direct().is_some());
    d.s.cursor_planes = vec![d.id()]; // the cursor becomes visible again when back from the map
    d.s.act(&Action::ToggleOverview);
    assert_eq!(d.direct(), None, "harita");
    d.s.act(&Action::CloseOverview);
    d.step();
    d.step();
    assert!(d.direct().is_some());
    d.s.toggle_debug();
    assert_eq!(d.direct(), None, "on a single screen the indicator is on top");
    d.s.toggle_debug();
    assert!(d.direct().is_some());
    d.s.watch_debug();
    assert!(d.direct().is_some(), "measuring does not get in the way");
    d.s.debug_text().unwrap();
    let b = d.buffer(SIZE, ARGB8888);
    d.show(b);
    assert_eq!(d.direct(), None, "saydam olabilir");
    let _ = d.top;
}

#[test]
fn our_frame_after_direct_ones_is_whole() {
    let mut d = desk();
    let first = compose::frame(&mut d.s, &d.gpu, SIZE);
    assert!(!first.is_empty());
    for _ in 0..3 {
        let b = d.buffer(SIZE, XRGB8888);
        d.show(b);
        assert!(d.direct().is_some());
    }
    // changes to directly shown content are not missing from our frame.
    let f = compose::frame(&mut d.s, &d.gpu, SIZE);
    let r = f.damage;
    assert_eq!((r.x1, r.y1, r.x2, r.y2), (0, 0, 640, 480));
}
