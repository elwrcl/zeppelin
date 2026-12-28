//! SHM and surface state.

mod common;

use common::*;
use zeppelin::abi::{Rect, Surface};
use zeppelin::asm::zp_surface_frame_done;
use zeppelin::server::Server;
use zeppelin::shm::{ShmFault, read_guarded, report_fault};

const W: i32 = 100;
const SIZE: usize = (W * W * 4) as usize;

struct Setup {
    s: Box<Server>,
    c: RawClient,
    ids: Ids,
    shm: Shm,
    pool: u32,
    surface: u32,
}

/// a pool with room for two 100x100 buffers, and a surface.
fn setup() -> Setup {
    let (mut s, mut c) = pair();
    let ids = c.bind_all();
    let shm = Shm::new(2 * SIZE);
    let pool = c.pool(&ids, &shm);
    let surface = c.surface(&ids);
    settle(&mut s);
    assert_eq!(error_of(&c.recv()), None);
    Setup {
        s,
        c,
        ids,
        shm,
        pool,
        surface,
    }
}

impl Setup {
    fn state(&self) -> &Surface {
        unsafe { &*self.s.surfaces()[0] }
    }

    fn buffer(&mut self, index: i32) -> u32 {
        self.c.buffer(self.pool, index * SIZE as i32, W, W, ARGB)
    }

    fn turn(&mut self) -> Vec<Msg> {
        settle(&mut self.s);
        self.c.recv()
    }
}

fn rect(x1: i32, y1: i32, x2: i32, y2: i32) -> Rect {
    Rect { x1, y1, x2, y2 }
}

#[test]
fn shm_announces_formats() {
    let (mut s, mut c) = pair();
    let ids = c.bind_all();
    settle(&mut s);
    let formats: Vec<_> = c.recv().into_iter().filter(|m| m.id == ids.shm).collect();
    assert_eq!(
        formats,
        [msg(ids.shm, 0, &[ARGB]), msg(ids.shm, 0, &[XRGB])]
    );
}

#[test]
fn pending_is_invisible_until_commit() {
    let mut t = setup();
    let b = t.buffer(0);
    t.c.attach(t.surface, b);
    t.c.damage_buffer(t.surface, 1, 2, 3, 4);
    t.turn();
    assert!(t.state().current.buffer.is_null());
    assert_eq!((t.state().mapped, t.s.core.dirty), (0, 0));
    t.c.commit(t.surface);
    assert_eq!(t.turn(), []);
    let cur = &t.state().current;
    assert_eq!(unsafe { (*cur.buffer).id }, b);
    assert_eq!(cur.damage, rect(1, 2, 4, 6));
    assert_eq!(
        (t.state().mapped, t.state().width, t.state().height),
        (1, W, W)
    );
    assert_eq!(t.state().pending.damage, Rect::default());
}

#[test]
fn damage_unions_and_clips() {
    for op in [2, 9] {
        let mut t = setup();
        let b = t.buffer(0);
        t.c.attach(t.surface, b);
        for d in [
            [10, 10, 5, 5],
            [90, 90, 50, 50],
            [0, 0, 0, 9],
            [0, 0, 9, -9],
        ] {
            t.c.send(t.surface, op, &d.map(|v: i32| v as u32));
        }
        t.c.commit(t.surface);
        t.turn();
        assert_eq!(t.state().current.damage, rect(10, 10, 100, 100));
    }
}

#[test]
fn infinite_damage_does_not_overflow() {
    let mut t = setup();
    let b = t.buffer(0);
    t.c.attach(t.surface, b);
    t.c.damage_buffer(t.surface, 5, 5, i32::MAX, i32::MAX);
    t.c.damage_buffer(t.surface, i32::MIN, 20, i32::MAX, 5);
    t.c.commit(t.surface);
    t.turn();
    assert_eq!(t.state().current.damage, rect(5, 5, 100, 100));
}

#[test]
fn scaled_surface_damage_covers_everything() {
    let mut t = setup();
    let b = t.buffer(0);
    t.c.attach(t.surface, b);
    t.c.send(t.surface, 8, &[2]);
    t.c.send(t.surface, 2, &[1, 1, 1, 1]);
    t.c.commit(t.surface);
    t.turn();
    assert_eq!(t.state().current.damage, rect(0, 0, W, W));
    assert_eq!(t.state().current.scale, 2);
}

#[test]
fn replaced_buffer_is_released() {
    let mut t = setup();
    let (a, b) = (t.buffer(0), t.buffer(1));
    for buffer in [a, b] {
        t.c.attach(t.surface, buffer);
        t.c.commit(t.surface);
    }
    assert_eq!(t.turn(), [msg(a, 0, &[])]);
}

#[test]
fn null_attach_unmaps() {
    let mut t = setup();
    let a = t.buffer(0);
    for buffer in [a, 0] {
        t.c.attach(t.surface, buffer);
        t.c.commit(t.surface);
    }
    assert_eq!(t.turn(), [msg(a, 0, &[])]);
    assert_eq!(t.state().mapped, 0);
}

#[test]
fn buffer_destroyed_after_commit_stays_readable() {
    let mut t = setup();
    t.shm.write(SIZE as u64, &[1, 2, 3, 4]);
    let b = t.buffer(1);
    t.c.attach(t.surface, b);
    t.c.commit(t.surface);
    t.c.send(b, 0, &[]);
    t.c.send(t.pool, 1, &[]);
    assert_eq!(t.turn(), [delete_id(b), delete_id(t.pool)]);
    let buffer = unsafe { &*t.state().current.buffer };
    let mut px = [0u8; 4];
    read_guarded(buffer, || unsafe {
        px.copy_from_slice(std::slice::from_raw_parts(buffer.data, 4))
    })
    .unwrap();
    assert_eq!(px, [1, 2, 3, 4]);
    // a release isn't sent for a buffer with an invalid id.
    t.c.attach(t.surface, 0);
    t.c.commit(t.surface);
    assert_eq!(t.turn(), []);
}

#[test]
fn buffer_destroyed_before_commit_is_safe() {
    let mut t = setup();
    let b = t.buffer(0);
    t.c.attach(t.surface, b);
    t.c.send(b, 0, &[]);
    t.c.commit(t.surface);
    assert_eq!(t.turn(), [delete_id(b)]);
    assert_eq!(t.state().mapped, 1);
}

#[test]
fn create_buffer_rejects_bad_geometry() {
    for (off, w, h, stride, format, want) in [
        (0, 32, 32, 128, ARGB, None),
        (-4, 1, 1, 4, ARGB, Some(1)),
        (0, 0, 1, 4, ARGB, Some(1)),
        (0, 1, 0, 4, ARGB, Some(1)),
        (0, 1, -1, 4, ARGB, Some(1)),
        (0, 2, 1, 4, ARGB, Some(1)),
        (0, 1, i32::MAX, i32::MAX, ARGB, Some(1)),
        (0, i32::MAX, 1, i32::MAX, ARGB, Some(1)),
        (4096, 1, 1, 4, ARGB, Some(1)),
        (0, 1, 1, 4, 0x34325258, Some(0)),
    ] {
        let (mut s, mut c) = pair();
        let ids = c.bind_all();
        let pool = c.pool(&ids, &Shm::new(4096));
        let id = c.id();
        let dims = [off, w, h, stride].map(|v: i32| v as u32);
        c.send(pool, 0, &[id, dims[0], dims[1], dims[2], dims[3], format]);
        settle(&mut s);
        let code = error_of(&c.recv()).map(|e| e.1);
        assert_eq!(code, want, "{off} {w} {h} {stride} {format}");
    }
}

#[test]
fn create_pool_rejects_bad_fd_and_size() {
    let (r, _w) = std::io::pipe().unwrap();
    let (mut s, mut c) = pair();
    let ids = c.bind_all();
    c.send_fd(
        ids.shm,
        0,
        &[c.next_id, 4096],
        std::os::fd::AsRawFd::as_raw_fd(&r),
    );
    settle(&mut s);
    assert_eq!(error_of(&c.recv()).map(|e| e.1), Some(2));

    let mut c = connect(&mut s);
    let ids = c.bind_all();
    let shm = Shm {
        size: 0,
        ..Shm::new(4096)
    };
    c.pool(&ids, &shm);
    settle(&mut s);
    assert_eq!(error_of(&c.recv()).map(|e| e.1), Some(1));
}

#[test]
fn pool_grows_but_never_shrinks() {
    let mut t = setup();
    let old = t.buffer(0);
    t.c.attach(t.surface, old);
    t.c.commit(t.surface);
    t.shm.write(0, &[9]);
    t.shm.file.set_len(4 * SIZE as u64).unwrap();
    t.c.send(t.pool, 2, &[4 * SIZE as u32]);
    t.buffer(3);
    assert_eq!(error_of(&t.turn()), None);
    assert_eq!(unsafe { *(*t.state().current.buffer).data }, 9);
    t.c.send(t.pool, 2, &[SIZE as u32]);
    assert_eq!(error_of(&t.turn()).map(|e| e.1), Some(2));
}

#[test]
fn shrunk_pool_kills_only_that_client() {
    let mut t = setup();
    let mut other = connect(&mut t.s);
    let b = t.buffer(0);
    t.c.attach(t.surface, b);
    t.c.commit(t.surface);
    t.turn();
    t.shm.file.set_len(0).unwrap();
    let buffer = unsafe { &*t.state().current.buffer };
    let got = read_guarded(buffer, || unsafe {
        buffer.data.add(5000).read_volatile();
    });
    assert_eq!(got, Err(ShmFault));
    report_fault(buffer);
    other.send(1, 0, &[2]);
    let msgs = t.turn();
    assert_eq!(error_of(&msgs), Some((b, 2)));
    assert_eq!(other.recv().len(), 2);
    assert_eq!((t.s.client_count(), t.s.surfaces().len()), (1, 0));
}

#[test]
fn frame_callback_fires_once() {
    let mut t = setup();
    let cb = t.c.id();
    t.c.send(t.surface, 3, &[cb]);
    t.turn();
    let s = t.s.surfaces()[0];
    unsafe { zp_surface_frame_done(s, 5) };
    assert_eq!(t.turn(), [], "an uncommitted callback does not fire");
    t.c.commit(t.surface);
    t.turn();
    unsafe { zp_surface_frame_done(s, 7) };
    unsafe { zp_surface_frame_done(s, 8) };
    assert_eq!(t.turn(), [msg(cb, 0, &[7]), delete_id(cb)]);
}

#[test]
fn unshown_frames_do_not_kill_the_client() {
    let mut t = setup();
    for _ in 0..40 {
        let cb = t.c.id();
        t.c.send(t.surface, 3, &[cb]);
        t.c.commit(t.surface);
    }
    let msgs = t.turn();
    assert_eq!(error_of(&msgs), None);
    let pending = t.state().current.n_frames as usize;
    assert_eq!(msgs.len() / 2 + pending, 40);
}

#[test]
fn too_many_callbacks_in_one_commit() {
    let mut t = setup();
    for _ in 0..17 {
        let cb = t.c.id();
        t.c.send(t.surface, 3, &[cb]);
    }
    assert_eq!(error_of(&t.turn()), Some((1, 2)));
}

#[test]
fn bad_scale_and_transform() {
    for (op, value, code) in [(8, 0, 0), (8, -1, 0), (7, 8, 1), (7, -1, 1)] {
        let mut t = setup();
        t.c.send(t.surface, op, &[value as u32]);
        assert_eq!(error_of(&t.turn()), Some((t.surface, code)));
    }
}

#[test]
fn destroyed_surface_is_forgotten() {
    let mut t = setup();
    let b = t.buffer(0);
    let cb = t.c.id();
    t.c.attach(t.surface, b);
    t.c.send(t.surface, 3, &[cb]);
    t.c.commit(t.surface);
    t.c.send(t.surface, 0, &[]);
    assert_eq!(
        t.turn(),
        [msg(b, 0, &[]), delete_id(cb), delete_id(t.surface)]
    );
    assert_eq!(t.s.surfaces().len(), 0);
    let again = t.c.surface(&t.ids);
    assert_eq!(error_of(&t.turn()), None);
    assert!(again > 0);
}

#[test]
fn regions_are_accepted() {
    let mut t = setup();
    let r = t.c.id();
    t.c.send(t.ids.compositor, 1, &[r]);
    t.c.send(r, 1, &[0, 0, 5, 5]);
    t.c.send(r, 2, &[0, 0, 2, 2]);
    t.c.send(t.surface, 4, &[r]);
    t.c.send(t.surface, 5, &[0]);
    t.c.send(r, 0, &[]);
    assert_eq!(t.turn(), [delete_id(r)]);
}

/// if the output buffer overflows during destruction, the object must not be left hanging in the table.
#[test]
fn overflow_inside_a_destructor_is_safe() {
    for padding in 0..6 {
        let mut t = setup();
        for _ in 0..padding {
            t.c.send(1, 0, &[t.c.next_id]);
        }
        let s = t.c.id();
        let cb: Vec<u32> = (0..8).map(|_| t.c.id()).collect();
        let mut round = encode(t.ids.compositor, 0, &[s]);
        for &id in &cb {
            round.extend(encode(s, 3, &[id]));
        }
        round.extend(encode(s, 6, &[]));
        round.extend(encode(s, 0, &[]));
        for _ in 0..20_000 {
            use std::io::Write;
            // replies are never read.
            if t.s.client_count() == 0 || t.c.sock.write_all(&round).is_err() {
                break;
            }
            settle(&mut t.s);
        }
        assert_eq!((t.s.client_count(), t.s.surfaces().len()), (0, 0));
    }
}

#[test]
fn old_damage_is_clipped_to_a_smaller_buffer() {
    let mut t = setup();
    let big = t.buffer(0);
    let small = t.c.buffer(t.pool, 0, 10, 10, ARGB);
    for (b, size) in [(big, 100), (small, 10)] {
        t.c.attach(t.surface, b);
        t.c.damage_buffer(t.surface, 0, 0, size, size);
        t.c.commit(t.surface);
    }
    t.turn();
    assert_eq!(t.state().current.damage, rect(0, 0, 10, 10));
}

fn fixed(v: [f64; 4]) -> [u32; 4] {
    v.map(|v| (v * 256.0) as i32 as u32)
}

/// the surface's viewport and its manager.
fn viewport(t: &mut Setup) -> (u32, u32) {
    let manager = t.c.bind(t.ids.registry, 12, "wp_viewporter", 1);
    let v = t.c.id();
    t.c.send(manager, 1, &[v, t.surface]);
    (manager, v)
}

#[test]
fn viewport_errors() {
    const SOURCE: u32 = 1;
    const DESTINATION: u32 = 2;
    let fails = |f: &dyn Fn(&mut Setup, u32, u32)| {
        let mut t = setup();
        let (manager, v) = viewport(&mut t);
        f(&mut t, manager, v);
        let b = t.buffer(0);
        t.c.attach(t.surface, b);
        t.c.commit(t.surface);
        let e = error_of(&t.turn());
        e.map(|(id, code)| (if id == v { "viewport" } else { "manager" }, code))
    };
    let source = |t: &mut Setup, v, r| t.c.send(v, SOURCE, &fixed(r));
    // a second viewport on the same surface.
    let twice = fails(&|t, manager, _| {
        let id = t.c.id();
        t.c.send(manager, 1, &[id, t.surface]);
    });
    assert_eq!(twice, Some(("manager", 0)));
    for bad in [
        [-1.0, 0.0, 5.0, 5.0],
        [0.0, 0.0, 0.0, 5.0],
        [-1.0, -1.0, -1.0, 5.0],
    ] {
        let e = fails(&|t, _, v| source(t, v, bad));
        assert_eq!(e, Some(("viewport", 0)), "{bad:?}");
    }
    let zero = fails(&|t, _, v| t.c.send(v, DESTINATION, &[0, 5]));
    assert_eq!(zero, Some(("viewport", 0)));
    let fraction = fails(&|t, _, v| source(t, v, [0.0, 0.0, 5.5, 5.0]));
    assert_eq!(fraction, Some(("viewport", 1)));
    let outside = fails(&|t, _, v| source(t, v, [60.0, 0.0, 41.0, 5.0]));
    assert_eq!(outside, Some(("viewport", 2)));
    // a dead surface's viewport can't be set but can be destroyed.
    let orphan = fails(&|t, _, v| {
        t.c.send(t.surface, 0, &[]);
        t.c.send(v, DESTINATION, &[5, 5]);
    });
    assert_eq!(orphan, Some(("viewport", 3)));

    let mut t = setup();
    let (_, v) = viewport(&mut t);
    source(&mut t, v, [60.0, 0.0, 40.0, 5.5]);
    t.c.send(v, DESTINATION, &[7, 9]);
    let b = t.buffer(0);
    t.c.attach(t.surface, b);
    t.c.commit(t.surface);
    // minus-one values remove the setting.
    source(&mut t, v, [-1.0; 4]);
    t.c.send(v, DESTINATION, &[u32::MAX; 2]);
    t.c.commit(t.surface);
    t.c.send(t.surface, 0, &[]);
    t.c.send(v, 0, &[]);
    assert_eq!(error_of(&t.turn()), None);
}

#[test]
fn region_add_then_subtract() {
    let mut t = setup();
    let region = t.c.id();
    t.c.send(t.ids.compositor, 1, &[region]);
    t.c.send(region, 1, &[0, 0, 50, 50]);
    t.c.send(region, 2, &[10, 10, 10, 10]);
    t.c.send(region, 1, &[15, 15, 2, 2]);
    t.c.send(t.surface, 5, &[region]);
    // it's copied: later changes and destruction don't affect it.
    t.c.send(region, 2, &[0, 0, 50, 50]);
    t.c.send(region, 0, &[]);
    t.turn();
    assert!(t.state().current.input.is_null(), "commit'i bekler");
    t.c.commit(t.surface);
    t.turn();
    let inside = |t: &Setup, x, y| t.state().current.input().is_none_or(|r| r.contains(x, y));
    assert!(inside(&t, 0.0, 49.9) && !inside(&t, 50.0, 0.0) && !inside(&t, -0.1, 5.0));
    assert!(!inside(&t, 12.0, 12.0) && inside(&t, 16.0, 16.0));
    t.c.send(t.surface, 5, &[0]);
    t.c.commit(t.surface);
    assert_eq!(error_of(&t.turn()), None);
    assert!(inside(&t, 500.0, 500.0));
}

/// all X11 apps are a single client: a detailed window shape must not drop it.
#[test]
fn detailed_region_is_not_an_error() {
    let mut t = setup();
    let region = t.c.id();
    t.c.send(t.ids.compositor, 1, &[region]);
    for i in 0..20_000u32 {
        t.c.send(region, 1, &[i % 7, i, 3, 1]);
        if i % 100 == 0 {
            settle(&mut t.s);
        }
    }
    t.c.send(t.surface, 5, &[region]);
    t.c.commit(t.surface);
    assert_eq!(error_of(&t.turn()), None);
    let inside = |x, y| t.state().current.input().unwrap().contains(x, y);
    assert!(inside(3.0, 2.5) && inside(1.5, 19_999.0));
    assert!(!inside(50.0, 5.0));
}
