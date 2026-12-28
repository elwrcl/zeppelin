//! from the client's SHM pixels to the finished frame.

mod common;

use common::*;
use std::sync::Arc;
use zeppelin::abi::Rect;
use zeppelin::compose::{self, BACKGROUND};
use zeppelin::server::Server;
use zeppelin::vk::offscreen::Offscreen;
use zeppelin::vk::{DamageRing, Gpu, GpuKind, Pass};

const BOTH: [GpuKind; 2] = [GpuKind::Hasvk, GpuKind::Llvmpipe];
const BG: [u8; 4] = [0x2e, 0x1e, 0x1e, 0xff];
const SIZE: (u32, u32) = (640, 480);

struct Setup {
    gpu: Arc<Gpu>,
    target: Offscreen,
    s: Box<Server>,
    c: RawClient,
    ids: Ids,
    shm: Shm,
    pool: u32,
    window: u32,
}

fn setup(kind: GpuKind) -> Setup {
    let gpu = Gpu::new(kind, &[], true).unwrap();
    let target = Offscreen::new(&gpu, SIZE.0, SIZE.1).unwrap();
    let (mut s, mut c) = pair();
    let ids = c.bind_all();
    let shm = Shm::new(1 << 20);
    let pool = c.pool(&ids, &shm);
    let window = c.window(&mut s, &ids);
    Setup {
        gpu,
        target,
        s,
        c,
        ids,
        shm,
        pool,
        window,
    }
}

fn pattern(w: usize, h: usize, seed: usize) -> Vec<u8> {
    let px = |i: usize| [(i * 7 + seed) as u8, (i / w * 3) as u8, (i % w) as u8, 255];
    (0..w * h).flat_map(px).collect()
}

impl Setup {
    /// writes the pattern into the pool and commits it as a `w`x`h` buffer.
    fn show(&mut self, w: i32, h: i32, px: &[u8]) -> u32 {
        self.shm.write(0, px);
        let b = self.c.buffer(self.pool, 0, w, h, ARGB);
        self.c.attach(self.window, b);
        self.c.damage_buffer(self.window, 0, 0, w, h);
        self.c.commit(self.window);
        settle(&mut self.s);
        b
    }

    fn frame(&mut self) -> Vec<u8> {
        let f = compose::frame(&mut self.s, &self.gpu, SIZE);
        let out = self
            .target
            .render(&f.uploads, &f.foreign, &f.draws, BACKGROUND)
            .unwrap();
        settle(&mut self.s);
        assert_eq!(self.gpu.validation_errors(), 0);
        out
    }
}

/// `px` sits one-to-one at (x, y), and the outside is background.
fn assert_shown(out: &[u8], px: &[u8], (w, h): (usize, usize), what: &str) {
    let (x0, y0) = ((SIZE.0 as usize - w) / 2, (SIZE.1 as usize - h) / 2);
    for (i, got) in out.as_chunks::<4>().0.iter().enumerate() {
        let (x, y) = (i % SIZE.0 as usize, i / SIZE.0 as usize);
        let inside = (x0..x0 + w).contains(&x) && (y0..y0 + h).contains(&y);
        let want = if inside {
            &px[((y - y0) * w + x - x0) * 4..][..4]
        } else {
            &BG[..]
        };
        assert_eq!(got, want, "{what} ({x},{y})");
    }
}

#[test]
fn client_pixels_reach_the_target() {
    for kind in BOTH {
        let mut t = setup(kind);
        let px = pattern(256, 256, 0);
        t.show(256, 256, &px);
        let out = t.frame();
        assert_shown(&out, &px, (256, 256), &format!("{kind:?}"));
    }
}

#[test]
fn content_survives_frames_without_commits() {
    let mut t = setup(GpuKind::Hasvk);
    let px = pattern(100, 60, 5);
    t.show(100, 60, &px);
    t.frame();
    let out = t.frame();
    assert_shown(&out, &px, (100, 60), "ikinci kare");
}

#[test]
fn only_damaged_rows_are_uploaded() {
    let mut t = setup(GpuKind::Hasvk);
    let mut px = pattern(256, 256, 0);
    t.show(256, 256, &px);
    t.frame();
    let new = pattern(256, 256, 90);
    t.shm.write(0, &new);
    let b = t.c.buffer(t.pool, 0, 256, 256, ARGB);
    t.c.attach(t.window, b);
    t.c.damage_buffer(t.window, 0, 10, 256, 4);
    t.c.commit(t.window);
    settle(&mut t.s);
    let f = compose::frame(&mut t.s, &t.gpu, SIZE);
    assert_eq!(f.uploads.len(), 1);
    let region = &f.uploads[0].region;
    assert_eq!(
        (region.image_extent.width, region.image_extent.height),
        (256, 4)
    );
    assert_eq!(region.image_offset.y, 10);
    let out = t
        .target
        .render(&f.uploads, &f.foreign, &f.draws, BACKGROUND)
        .unwrap();
    px[10 * 1024..14 * 1024].copy_from_slice(&new[10 * 1024..14 * 1024]);
    assert_shown(&out, &px, (256, 256), "partial load");
}

#[test]
fn resize_recreates_texture() {
    for kind in BOTH {
        let mut t = setup(kind);
        t.show(256, 256, &pattern(256, 256, 0));
        t.frame();
        let px = pattern(100, 50, 3);
        t.show(100, 50, &px);
        let out = t.frame();
        assert_shown(&out, &px, (100, 50), &format!("{kind:?}"));
    }
}

#[test]
fn scale_halves_the_logical_size() {
    let mut t = setup(GpuKind::Hasvk);
    t.c.send(t.window, 8, &[2]);
    t.show(200, 100, &[9, 9, 9, 255].repeat(200 * 100));
    let out = t.frame();
    assert_shown(&out, &[9, 9, 9, 255].repeat(100 * 50), (100, 50), "scale 2");
}

#[test]
fn window_bigger_than_the_screen_is_centered() {
    let mut t = setup(GpuKind::Hasvk);
    let px = pattern(700, 300, 1);
    t.show(700, 300, &px);
    let out = t.frame();
    // from the left (700-640)/2 = 30 columns overflow; 90 rows from the top stay empty.
    assert_eq!(out[90 * 640 * 4..][..4], px[30 * 4..][..4]);
}

#[test]
fn shown_frame_fires_callbacks_and_release() {
    let mut t = setup(GpuKind::Llvmpipe);
    let cb = t.c.id();
    t.c.send(t.window, 3, &[cb]);
    let b = t.show(16, 16, &pattern(16, 16, 0));
    assert_eq!(t.c.recv(), []);
    t.frame();
    assert_eq!(t.c.recv(), [msg(b, 0, &[])]);
    compose::frame_shown(&mut t.s, 1234);
    settle(&mut t.s);
    assert_eq!(t.c.recv(), [msg(cb, 0, &[1234]), delete_id(cb)]);
}

#[test]
fn client_death_frees_texture() {
    let mut t = setup(GpuKind::Hasvk);
    t.show(64, 64, &pattern(64, 64, 0));
    t.frame();
    t.c = connect(&mut t.s);
    settle(&mut t.s);
    let out = t.frame();
    assert_shown(&out, &[], (0, 0), "client died");
}

#[test]
fn truncated_pool_drops_only_that_client() {
    let mut t = setup(GpuKind::Hasvk);
    let mut other = connect(&mut t.s);
    t.show(256, 256, &pattern(256, 256, 0));
    t.shm.file.set_len(0).unwrap();
    let out = t.frame();
    assert_shown(&out, &[], (0, 0), "shrinking pool");
    assert_eq!(t.s.client_count(), 1);
    other.send(1, 0, &[2]);
    settle(&mut t.s);
    assert_eq!(other.recv().len(), 2);
}

#[test]
fn oversized_buffer_is_refused() {
    let mut t = setup(GpuKind::Hasvk);
    let b = t.c.buffer(t.pool, 0, 8193, 1, ARGB);
    t.c.attach(t.window, b);
    t.c.commit(t.window);
    settle(&mut t.s);
    let out = t.frame();
    assert_shown(&out, &[], (0, 0), "very large buffer");
    assert_eq!(error_of(&t.c.recv()), Some((1, 2)));
    assert!(t.ids.shm > 0);
}

#[test]
fn undrawn_bigger_size_in_between_is_harmless() {
    for kind in BOTH {
        let mut t = setup(kind);
        t.show(50, 50, &pattern(50, 50, 0));
        t.frame();
        t.show(400, 400, &pattern(400, 400, 1));
        let px = pattern(50, 50, 2);
        t.show(50, 50, &px);
        let out = t.frame();
        assert_shown(&out, &px, (50, 50), &format!("{kind:?}"));
    }
}

/// an extra window with a single buffer.
fn extra_window(t: &mut Setup) -> u32 {
    t.c.window(&mut t.s, &t.ids)
}

fn show_in(t: &mut Setup, window: u32, w: i32, h: i32, px: &[u8], damage: [i32; 4], format: u32) {
    t.shm.write(0, px);
    let b = t.c.buffer(t.pool, 0, w, h, format);
    t.c.attach(window, b);
    t.c.damage_buffer(window, damage[0], damage[1], damage[2], damage[3]);
    t.c.commit(window);
    settle(&mut t.s);
}

#[test]
fn partial_equals_full() {
    for kind in BOTH {
        let mut t = setup(kind);
        let windows = [t.window, extra_window(&mut t), extra_window(&mut t)];
        // like a three-image swapchain: each one only fills what it's missing.
        let mut images: Vec<_> = (0..3)
            .map(|_| Offscreen::new(&t.gpu, SIZE.0, SIZE.1).unwrap())
            .collect();
        let mut ring = DamageRing::new(3);
        let mut x = 0x9e37_79b9u32;
        let mut rnd = move |n: u32| {
            x ^= x << 13;
            x ^= x >> 17;
            x ^= x << 5;
            (x >> 8) % n
        };
        let mut sizes = [(0, 0); 3];
        for step in 0..100usize {
            let i = rnd(3) as usize;
            match rnd(6) {
                0 if sizes[i].0 > 0 => {
                    t.c.attach(windows[i], 0);
                    t.c.commit(windows[i]);
                    settle(&mut t.s);
                    sizes[i] = (0, 0);
                    // to appear again it asks for a configure from the start.
                    t.c.commit(windows[i]);
                    settle(&mut t.s);
                    let m =
                        t.c.recv()
                            .into_iter()
                            .rfind(|m| m.op == 0 && m.id == windows[i] + 1);
                    t.c.send(windows[i] + 1, 4, &m.unwrap().body);
                }
                1 | 2 => {
                    let (w, h) = (20 + rnd(300) as i32, 20 + rnd(300) as i32);
                    let px = pattern(w as usize, h as usize, step);
                    show_in(&mut t, windows[i], w, h, &px, [0, 0, w, h], rnd(2));
                    sizes[i] = (w, h);
                }
                _ if sizes[i].0 > 0 => {
                    let (w, h) = sizes[i];
                    let d = [rnd(w as u32) as i32, rnd(h as u32) as i32];
                    let px = pattern(w as usize, h as usize, step);
                    show_in(&mut t, windows[i], w, h, &px, [d[0], d[1], 15, 9], rnd(2));
                }
                _ => {}
            }
            let f = compose::frame(&mut t.s, &t.gpu, SIZE);
            ring.add(f.damage);
            let n = step % 3;
            let mut pass = Pass {
                uploads: &f.uploads,
                foreign: &f.foreign,
                draws: &f.draws,
                clear: BACKGROUND,
                damage: ring.take(n),
            };
            let partial = images[n].render_pass(&pass).unwrap();
            pass.uploads = &[];
            pass.damage = None;
            let full = t.target.render_pass(&pass).unwrap();
            if let Some(at) = (0..full.len()).find(|&i| full[i] != partial[i]) {
                let (x, y) = (at / 4 % SIZE.0 as usize, at / 4 / SIZE.0 as usize);
                panic!(
                    "{kind:?} step {step}: ({x},{y}) {} != {}",
                    partial[at], full[at]
                );
            }
        }
        assert_eq!(t.gpu.validation_errors(), 0);
    }
}

#[test]
fn small_change_gives_small_damage() {
    let mut t = setup(GpuKind::Hasvk);
    let px = pattern(256, 256, 0);
    t.show(256, 256, &px);
    let f = compose::frame(&mut t.s, &t.gpu, SIZE);
    assert_eq!(
        f.damage,
        Rect {
            x1: 0,
            y1: 0,
            x2: 640,
            y2: 480
        },
        "ilk kare"
    );
    let window = t.window;
    show_in(&mut t, window, 256, 256, &px, [5, 7, 10, 4], ARGB);
    let f = compose::frame(&mut t.s, &t.gpu, SIZE);
    // window at (192, 112).
    assert_eq!(
        f.damage,
        Rect {
            x1: 197,
            y1: 119,
            x2: 207,
            y2: 123
        }
    );
}

#[test]
fn nothing_changed_is_empty() {
    let mut t = setup(GpuKind::Hasvk);
    let px = pattern(64, 64, 0);
    t.show(64, 64, &px);
    assert!(!compose::frame(&mut t.s, &t.gpu, SIZE).is_empty());
    let cb = t.c.id();
    t.c.send(t.window, 3, &[cb]);
    let window = t.window;
    show_in(&mut t, window, 64, 64, &px, [0, 0, 0, 0], ARGB);
    assert!(compose::frame(&mut t.s, &t.gpu, SIZE).is_empty());
    settle(&mut t.s);
    t.c.recv();
    compose::frame_shown(&mut t.s, 9);
    settle(&mut t.s);
    assert_eq!(t.c.recv(), [msg(cb, 0, &[9]), delete_id(cb)]);
}

#[test]
fn covered_window_is_skipped() {
    for (format, want) in [(XRGB, 1), (ARGB, 2)] {
        let mut t = setup(GpuKind::Hasvk);
        t.show(64, 64, &pattern(64, 64, 0));
        let top = extra_window(&mut t);
        show_in(
            &mut t,
            top,
            100,
            100,
            &pattern(100, 100, 1),
            [0, 0, 100, 100],
            format,
        );
        let f = compose::frame(&mut t.s, &t.gpu, SIZE);
        assert_eq!((f.draws.len(), f.uploads.len()), (want, 2));
    }
}

#[test]
fn closed_window_damages_its_place() {
    let mut t = setup(GpuKind::Hasvk);
    t.show(64, 64, &pattern(64, 64, 0));
    compose::frame(&mut t.s, &t.gpu, SIZE);
    t.c = connect(&mut t.s);
    settle(&mut t.s);
    let f = compose::frame(&mut t.s, &t.gpu, SIZE);
    assert_eq!(
        f.damage,
        Rect {
            x1: 288,
            y1: 208,
            x2: 352,
            y2: 272
        }
    );
}

/// a fully covered window loads when updated, but nothing is damaged on screen.
#[test]
fn covered_update_is_a_valid_pass() {
    let mut t = setup(GpuKind::Hasvk);
    let below = t.window;
    t.show(64, 64, &pattern(64, 64, 0));
    let top = extra_window(&mut t);
    show_in(
        &mut t,
        top,
        100,
        100,
        &pattern(100, 100, 1),
        [0, 0, 100, 100],
        XRGB,
    );
    let f = compose::frame(&mut t.s, &t.gpu, SIZE);
    let before = t
        .target
        .render(&f.uploads, &f.foreign, &f.draws, BACKGROUND)
        .unwrap();
    show_in(
        &mut t,
        below,
        64,
        64,
        &pattern(64, 64, 9),
        [0, 0, 64, 64],
        ARGB,
    );
    let f = compose::frame(&mut t.s, &t.gpu, SIZE);
    assert_eq!((f.damage, f.uploads.len()), (Rect::default(), 1));
    let pass = Pass {
        uploads: &f.uploads,
        foreign: &f.foreign,
        draws: &f.draws,
        clear: BACKGROUND,
        damage: Some(f.damage),
    };
    assert!(t.target.render_pass(&pass).unwrap() == before);
    assert_eq!(t.gpu.validation_errors(), 0);
}

/// a full frame is drawn in place of the frame that couldn't be presented.
#[test]
fn invalidated_screen_is_drawn_again() {
    let mut t = setup(GpuKind::Hasvk);
    t.show(64, 64, &pattern(64, 64, 0));
    compose::frame(&mut t.s, &t.gpu, SIZE);
    assert!(compose::frame(&mut t.s, &t.gpu, SIZE).is_empty());
    t.s.invalidate();
    let f = compose::frame(&mut t.s, &t.gpu, SIZE);
    assert_eq!((f.damage.x2, f.damage.y2), (640, 480));
}

/// the setup where the window is scaled to 100x60 logical size.
fn viewport(t: &mut Setup) -> u32 {
    let manager = t.c.bind(t.ids.registry, 12, "wp_viewporter", 1);
    let v = t.c.id();
    t.c.send(manager, 1, &[v, t.window]);
    v
}

/// four corners in different colors, in 2x2 blocks.
fn quarters(w: usize, h: usize) -> Vec<u8> {
    let px = |i: usize| {
        let (right, low) = (i % w >= w / 2, i / w >= h / 2);
        [right as u8 * 200, low as u8 * 200, 100, 255]
    };
    (0..w * h).flat_map(px).collect()
}

fn at(out: &[u8], x: u32, y: u32) -> [u8; 4] {
    let i = (y * SIZE.0 + x) as usize * 4;
    out[i..i + 4].try_into().unwrap()
}

#[test]
fn scaled_buffer_fills_the_destination() {
    let mut frames = Vec::new();
    for kind in BOTH {
        let mut t = setup(kind);
        let v = viewport(&mut t);
        t.c.send(v, 2, &[100, 60]);
        t.show(20, 20, &quarters(20, 20));
        let out = t.frame();
        let (x0, y0) = ((SIZE.0 - 100) / 2, (SIZE.1 - 60) / 2);
        assert_eq!(at(&out, x0, y0), [0, 0, 100, 255]);
        assert_eq!(at(&out, x0 + 99, y0), [200, 0, 100, 255]);
        assert_eq!(at(&out, x0 + 99, y0 + 59), [200, 200, 100, 255]);
        assert_eq!(at(&out, x0 + 100, y0), BG);
        assert_eq!(at(&out, x0, y0 + 60), BG);
        frames.push(out);
    }
    let far = frames[0].iter().zip(&frames[1]);
    assert!(far.map(|(a, b)| a.abs_diff(*b)).max().unwrap() <= 2);
}

#[test]
fn source_rectangle_is_cropped() {
    for kind in BOTH {
        let mut t = setup(kind);
        let v = viewport(&mut t);
        // the bottom-right quarter, one-to-one.
        t.c.send(v, 1, &[10, 10, 10, 10].map(|n| n * 256));
        t.show(20, 20, &quarters(20, 20));
        let out = t.frame();
        let want = [200, 200, 100, 255].repeat(100);
        assert_shown(&out, &want, (10, 10), &format!("{kind:?}"));
        // when the viewport goes, the whole buffer is visible.
        t.c.send(v, 0, &[]);
        t.c.commit(t.window);
        settle(&mut t.s);
        let out = t.frame();
        assert_shown(&out, &quarters(20, 20), (20, 20), "viewport'suz");
    }
}

#[test]
fn viewport_damage_covers_the_change() {
    // no pixel outside the damage should change.
    let mut t = setup(GpuKind::Hasvk);
    let v = viewport(&mut t);
    t.c.send(v, 1, &[4, 4, 56, 40].map(|n| n * 256));
    t.c.send(v, 2, &[333, 171]);
    let mut px = quarters(64, 64);
    t.show(64, 64, &px);
    t.frame();
    for y in 20..23 {
        px[(y * 64 + 30) * 4..][..12].fill(255);
    }
    t.shm.write(0, &px);
    let b = t.c.buffer(t.pool, 0, 64, 64, ARGB);
    t.c.attach(t.window, b);
    t.c.damage_buffer(t.window, 30, 20, 3, 3);
    t.c.commit(t.window);
    settle(&mut t.s);
    let f = compose::frame(&mut t.s, &t.gpu, SIZE);
    let d = f.damage;
    assert!(d.x2 - d.x1 < 40 && d.y2 - d.y1 < 40, "{d:?}");
    let new = t
        .target
        .render(&f.uploads, &f.foreign, &f.draws, BACKGROUND)
        .unwrap();
    let mut old = setup(GpuKind::Hasvk);
    let v = viewport(&mut old);
    old.c.send(v, 1, &[4, 4, 56, 40].map(|n| n * 256));
    old.c.send(v, 2, &[333, 171]);
    old.show(64, 64, &quarters(64, 64));
    let old = old.frame();
    for (i, (a, b)) in new.chunks(4).zip(old.chunks(4)).enumerate() {
        let (x, y) = (i as i32 % SIZE.0 as i32, i as i32 / SIZE.0 as i32);
        let inside = (d.x1..d.x2).contains(&x) && (d.y1..d.y2).contains(&y);
        assert!(a == b || inside, "({x},{y}) hasar disinda degisti: {d:?}");
    }
}
