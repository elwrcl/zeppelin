//! `zwp_linux_dmabuf_v1`, without a gpu: the importing side is a fake.

mod common;

use common::*;
use std::cell::RefCell;
use std::os::fd::AsRawFd;
use std::rc::Rc;
use zeppelin::dmabuf::{ABGR8888, ARGB8888, Attributes, Importer, NV12, XRGB8888};
use zeppelin::server::Server;
use zeppelin::vk::import::Imported;

const LINEAR: u64 = 0;
const Y_TILED: u64 = 0x100_0000_0000_0002;
const FORMATS: [(u32, u64); 4] = [
    (XRGB8888, LINEAR),
    (XRGB8888, Y_TILED),
    (ARGB8888, LINEAR),
    (NV12, LINEAR),
];

type Seen = Rc<RefCell<Vec<(i32, i32, u32, u64, usize)>>>;

struct Fake {
    seen: Seen,
    fail: bool,
}

impl Importer for Fake {
    fn formats(&self) -> &[(u32, u64)] {
        &FORMATS
    }
    fn device(&self) -> u64 {
        0xe280
    }
    fn max_size(&self) -> u32 {
        8192
    }
    fn import(&self, a: Attributes) -> Result<Imported, String> {
        self.seen
            .borrow_mut()
            .push((a.width, a.height, a.format, a.modifier, a.planes.len()));
        if self.fail {
            Err("olmaz".into())
        } else {
            Ok(Imported::placeholder(a))
        }
    }
}

struct Setup {
    s: Box<Server>,
    c: RawClient,
    ids: Ids,
    dmabuf: u32,
    seen: Seen,
}

fn setup(version: u32, fail: bool) -> Setup {
    let (mut s, mut c) = pair();
    let seen = Seen::default();
    s.set_importer(Box::new(Fake {
        seen: seen.clone(),
        fail,
    }))
    .unwrap();
    let ids = c.bind_all();
    let dmabuf = c.bind(ids.registry, 4, "zwp_linux_dmabuf_v1", version);
    settle(&mut s);
    Setup {
        s,
        c,
        ids,
        dmabuf,
        seen,
    }
}

struct P {
    size: usize,
    offset: u32,
    stride: u32,
}

impl Setup {
    fn turn(&mut self) -> Vec<Msg> {
        settle(&mut self.s);
        self.c.recv()
    }

    fn params(&mut self, planes: &[P], modifier: u64) -> u32 {
        let id = self.c.id();
        self.c.send(self.dmabuf, 1, &[id]);
        for (i, p) in planes.iter().enumerate() {
            let shm = Shm::new(p.size);
            let body = [
                i as u32,
                p.offset,
                p.stride,
                (modifier >> 32) as u32,
                modifier as u32,
            ];
            self.c.send_fd(id, 1, &body, shm.file.as_raw_fd());
        }
        id
    }

    /// error code after `create`.
    fn error(mut self, planes: &[P], modifier: u64, w: i32, h: i32, format: u32) -> Option<u32> {
        let id = self.params(planes, modifier);
        self.c.send(id, 2, &[w as u32, h as u32, format, 0]);
        let msgs = self.turn();
        assert_eq!(self.seen.borrow().len(), 0, "must not reach the driver");
        error_of(&msgs)
            .inspect(|e| assert_eq!(e.0, id))
            .map(|e| e.1)
    }
}

const GOOD: P = P {
    size: 64 * 256,
    offset: 0,
    stride: 256,
};

#[test]
fn hidden_without_an_importer() {
    let (mut s, mut c) = pair();
    let ids = c.bind_all();
    c.bind(ids.registry, 4, "zwp_linux_dmabuf_v1", 4);
    settle(&mut s);
    assert_eq!(s.client_count(), 0);
}

#[test]
fn feedback_describes_the_table() {
    let mut t = setup(4, false);
    t.c.recv();
    let fb = t.c.id();
    t.c.send(t.dmabuf, 2, &[fb]);
    settle(&mut t.s);
    let (msgs, fds) = t.c.recv_with_fds();
    assert_eq!(
        msgs.iter().map(|m| (m.id, m.op)).collect::<Vec<_>>(),
        [1, 2, 4, 6, 5, 3, 0].map(|op| (fb, op))
    );
    let size = msgs[0].body[0] as usize;
    assert_eq!((fds.len(), size), (1, FORMATS.len() * 16));
    let map = unsafe {
        libc::mmap(
            std::ptr::null_mut(),
            size,
            libc::PROT_READ,
            libc::MAP_PRIVATE,
            fds[0].as_raw_fd(),
            0,
        )
    };
    assert_ne!(map, libc::MAP_FAILED);
    let table = unsafe { std::slice::from_raw_parts(map.cast::<[u32; 4]>(), FORMATS.len()) };
    let got: Vec<_> = table
        .iter()
        .map(|e| (e[0], e[2] as u64 | (e[3] as u64) << 32))
        .collect();
    assert_eq!(got, FORMATS);
    assert_eq!(msgs[1].body, [8, 0xe280, 0]);
    let indices: Vec<u16> = msgs[4].body[1..]
        .iter()
        .flat_map(|w| [*w as u16, (*w >> 16) as u16])
        .collect();
    assert_eq!((msgs[4].body[0], &indices[..]), (8, &[0, 1, 2, 3][..]));
}

#[test]
fn many_feedbacks_in_one_burst() {
    let mut t = setup(4, false);
    let burst: Vec<u8> = (0..100)
        .flat_map(|_| encode(t.dmabuf, 2, &[t.c.id()]))
        .collect();
    std::io::Write::write_all(&mut t.c.sock, &burst).unwrap();
    settle(&mut t.s);
    assert_eq!(t.s.client_count(), 1);
    assert_eq!(t.c.recv_with_fds().1.len(), 100);
}

#[test]
fn old_versions_get_events_instead() {
    let mut t = setup(3, false);
    let got: Vec<_> = t.turn().into_iter().filter(|m| m.id == t.dmabuf).collect();
    assert_eq!(got.len(), 4);
    assert_eq!(
        got[1],
        msg(
            t.dmabuf,
            1,
            &[XRGB8888, (Y_TILED >> 32) as u32, Y_TILED as u32]
        )
    );
}

#[test]
fn valid_buffer_is_created_and_attached() {
    let mut t = setup(4, false);
    t.turn();
    let p = t.params(&[GOOD], Y_TILED);
    t.c.send(p, 2, &[64, 64, XRGB8888, 0]);
    let m = t.turn();
    assert_eq!(m, [msg(p, 0, &[0xff00_0000])]);
    assert_eq!(*t.seen.borrow(), [(64, 64, XRGB8888, Y_TILED, 1)]);
    let surface = t.c.surface(&t.ids);
    t.c.attach(surface, 0xff00_0000);
    t.c.commit(surface);
    t.c.send(0xff00_0000, 0, &[]);
    assert_eq!(t.turn(), []);
    let s = unsafe { &*t.s.surfaces()[0] };
    assert_eq!((s.width, s.height, s.mapped), (64, 64, 1));
}

#[test]
fn immediate_buffer_uses_the_client_id() {
    let mut t = setup(4, false);
    t.turn();
    let planes = [
        P {
            size: 64 * 96,
            offset: 0,
            stride: 64,
        },
        P {
            size: 64 * 96,
            offset: 64 * 64,
            stride: 64,
        },
    ];
    let p = t.params(&planes, LINEAR);
    let b = t.c.id();
    t.c.send(p, 3, &[b, 64, 64, NV12, 0]);
    t.c.send(p, 0, &[]);
    t.c.send(b, 0, &[]);
    assert_eq!(t.turn(), [delete_id(p), delete_id(b)]);
    assert_eq!(t.seen.borrow()[0].4, 2);
}

#[test]
fn lies_are_refused_before_import() {
    let e = |planes: &[P], m, w, h, f| setup(4, false).error(planes, m, w, h, f);
    let small = P { size: 4096, ..GOOD };
    assert_eq!(e(&[small], LINEAR, 64, 64, XRGB8888), Some(6));
    assert_eq!(
        e(
            &[P {
                stride: 252,
                ..GOOD
            }],
            LINEAR,
            64,
            64,
            XRGB8888
        ),
        Some(6)
    );
    assert_eq!(
        e(
            &[P {
                stride: u32::MAX,
                ..GOOD
            }],
            LINEAR,
            64,
            64,
            XRGB8888
        ),
        Some(6)
    );
    assert_eq!(
        e(
            &[P {
                offset: u32::MAX,
                ..GOOD
            }],
            LINEAR,
            64,
            64,
            XRGB8888
        ),
        Some(6)
    );
    assert_eq!(e(&[GOOD], LINEAR, 0, 64, XRGB8888), Some(5));
    assert_eq!(e(&[GOOD], LINEAR, 64, -1, XRGB8888), Some(5));
    assert_eq!(e(&[GOOD], LINEAR, 8193, 1, XRGB8888), Some(5));
    assert_eq!(e(&[GOOD], 77, 64, 64, XRGB8888), Some(4));
    assert_eq!(e(&[GOOD], LINEAR, 64, 64, ABGR8888), Some(4));
    assert_eq!(e(&[GOOD, GOOD], LINEAR, 64, 64, XRGB8888), Some(3));
    assert_eq!(e(&[GOOD], LINEAR, 64, 64, NV12), Some(3));
    assert_eq!(e(&[], LINEAR, 64, 64, XRGB8888), Some(3));
    // in NV12 the color plane is half size: no odd edge.
    let nv = || {
        [
            P {
                size: 64 * 64,
                offset: 0,
                stride: 64,
            },
            P {
                size: 64 * 32,
                offset: 0,
                stride: 64,
            },
        ]
    };
    assert_eq!(e(&nv(), LINEAR, 63, 64, NV12), Some(5));
    assert_eq!(e(&nv(), LINEAR, 64, 63, NV12), Some(5));
    let small = [
        P {
            size: 64 * 64,
            offset: 0,
            stride: 64,
        },
        P {
            size: 64 * 31,
            offset: 0,
            stride: 64,
        },
    ];
    assert_eq!(e(&small, LINEAR, 64, 64, NV12), Some(6));
}

#[test]
fn plane_rules() {
    for (idx, twice, want) in [(4, false, 1), (0, true, 2)] {
        let mut t = setup(4, false);
        let p = t.params(&[], LINEAR);
        let shm = Shm::new(4096);
        for _ in 0..1 + twice as u32 {
            t.c.send_fd(p, 1, &[idx, 0, 256, 0, 0], shm.file.as_raw_fd());
        }
        assert_eq!(error_of(&t.turn()), Some((p, want)));
    }
}

#[test]
fn params_can_be_used_once() {
    let mut t = setup(4, false);
    let p = t.params(&[GOOD], LINEAR);
    t.c.send(p, 2, &[64, 64, XRGB8888, 0]);
    t.c.send(p, 2, &[64, 64, XRGB8888, 0]);
    assert_eq!(error_of(&t.turn()), Some((p, 0)));
}

#[test]
fn failed_import_reports() {
    let mut t = setup(4, true);
    t.turn();
    let p = t.params(&[GOOD], LINEAR);
    t.c.send(p, 2, &[64, 64, XRGB8888, 0]);
    assert_eq!(t.turn(), [msg(p, 1, &[])]);
    let p = t.params(&[GOOD], LINEAR);
    let b = t.c.id();
    t.c.send(p, 3, &[b, 64, 64, XRGB8888, 0]);
    assert_eq!(error_of(&t.turn()), Some((p, 7)));
}

#[test]
fn no_fd_leaks() {
    let count = || std::fs::read_dir("/proc/self/fd").unwrap().count();
    let mut t = setup(4, false);
    t.turn();
    let before = count();
    for i in 0..100 {
        let p = t.params(&[GOOD], LINEAR);
        if i % 2 == 0 {
            let b = t.c.id();
            t.c.send(p, 3, &[b, 64, 64, XRGB8888, 0]);
            t.c.send(b, 0, &[]);
        }
        t.c.send(p, 0, &[]);
        t.turn();
    }
    let p = t.params(&[GOOD], LINEAR);
    t.c.send(p, 2, &[64, 64, XRGB8888, 0]);
    t.turn();
    t.s.empty_trash();
    assert_eq!(count(), before + 1); // the last params' buffer is alive
    drop(t.c);
    settle(&mut t.s);
    t.s.empty_trash();
    assert_eq!(count(), before - 2); // both ends of the client were closed
}

#[test]
fn killed_reader_leaks_no_table_fds() {
    let count = || std::fs::read_dir("/proc/self/fd").unwrap().count();
    let mut t = setup(4, false);
    t.turn();
    let before = count();
    for _ in 0..3 {
        let (ours, theirs) = std::os::unix::net::UnixStream::pair().unwrap();
        t.s.add_client(theirs).unwrap();
        let mut c = RawClient::new(ours);
        let ids = c.bind_all();
        let dmabuf = c.bind(ids.registry, 4, "zwp_linux_dmabuf_v1", 4);
        settle(&mut t.s);
        // replies aren't read; the client is dropped when the fd queue fills.
        while t.s.client_count() == 2 {
            let burst: Vec<u8> = (0..8).flat_map(|_| encode(dmabuf, 2, &[c.id()])).collect();
            if std::io::Write::write_all(&mut c.sock, &burst).is_err() {
                break;
            }
            settle(&mut t.s);
        }
        settle(&mut t.s);
        drop(c);
    }
    assert_eq!((t.s.client_count(), count()), (1, before));
}

#[test]
fn fullscreen_window_is_told_what_the_display_can_scan() {
    use zeppelin::config::{Action, Config};
    use zeppelin::shell::Shell;
    let mut t = setup(4, false);
    t.s.shell = Some(Box::new(Shell::new(&Config::default(), 0)));
    let window = t.c.window(&mut t.s, &t.ids);
    let pool = t.c.pool(&t.ids, &Shm::new(1 << 16));
    let b = t.c.buffer(pool, 0, 64, 64, 1);
    t.c.attach(window, b);
    t.c.commit(window);
    settle(&mut t.s);
    let mut now = 0;
    let mut step = |t: &mut Setup| {
        now += 3_000_000_000;
        t.s.step(now, (640, 480));
        settle(&mut t.s);
    };
    step(&mut t);
    let id = t.s.shell.as_ref().unwrap().outputs()[0].id;
    t.s.scanout = vec![(id, vec![(XRGB8888, LINEAR), (ARGB8888, Y_TILED)])];
    let (plain, own) = (t.c.id(), t.c.id());
    t.c.send(t.dmabuf, 2, &[plain]);
    t.c.send(t.dmabuf, 3, &[own, window]);
    let ops = |t: &mut Setup, id: u32| -> Vec<Msg> {
        settle(&mut t.s);
        let (msgs, _) = t.c.recv_with_fds();
        assert_eq!(error_of(&msgs), None);
        msgs.into_iter().filter(|m| m.id == id).collect()
    };
    let first = ops(&mut t, own);
    assert_eq!(first.len(), 7, "one set at the start");
    t.s.act(&Action::FullscreenWindow);
    step(&mut t);
    let told = ops(&mut t, own);
    let order: Vec<_> = told.iter().map(|m| m.op).collect();
    assert_eq!(order, [1, 2, 4, 6, 5, 3, 4, 6, 5, 3, 0]);
    assert_eq!(told[3].body, [1], "the scannable set comes first");
    assert_eq!(told[4].body, [2, 0], "XRGB only, linear");
    step(&mut t);
    assert_eq!(ops(&mut t, own).len(), 0, "said once");
    t.s.act(&Action::FullscreenWindow);
    step(&mut t);
    assert_eq!(ops(&mut t, own).len(), 7, "tam ekran bitti");
    // no surface or object that is going away is referred to.
    t.c.send(own, 0, &[]);
    settle(&mut t.s);
    t.s.act(&Action::FullscreenWindow);
    step(&mut t);
    assert_eq!(ops(&mut t, own).len(), 0);
}
