//! taking client dmabufs into the gpu. the source image is allocated on the same gpu and exported.

mod common;

use ash::vk;
use common::*;
use std::sync::Arc;
use zeppelin::compose::{self, BACKGROUND};
use zeppelin::dmabuf::{ABGR8888, ARGB8888, NV12, XRGB8888};
use zeppelin::server::Server;
use zeppelin::vk::export::Exported;
use zeppelin::vk::import::{Imported, VkImporter};
use zeppelin::vk::offscreen::Offscreen;
use zeppelin::vk::{Draw, Gpu, GpuKind, PIPE_TEXTURE, PIPE_YUV, Pass, Push};

const LINEAR: u64 = 0;
const X_TILED: u64 = 0x100_0000_0000_0001;
const Y_TILED: u64 = 0x100_0000_0000_0002;
const CASES: [(GpuKind, u64); 4] = [
    (GpuKind::Hasvk, LINEAR),
    (GpuKind::Hasvk, X_TILED),
    (GpuKind::Hasvk, Y_TILED),
    (GpuKind::Llvmpipe, LINEAR),
];
const N: u32 = 64;

fn noise(len: usize) -> Vec<u8> {
    let mut x = 0x1234_5678u32;
    let mut next = || {
        x ^= x << 13;
        x ^= x >> 17;
        x ^= x << 5;
        x as u8
    };
    (0..len).map(|_| next()).collect()
}

fn gpu(kind: GpuKind) -> Arc<Gpu> {
    Gpu::new(kind, &[], true).unwrap()
}

fn show(gpu: &Arc<Gpu>, i: &Imported) -> Vec<u8> {
    let size = [i.attributes.width as f32, i.attributes.height as f32];
    let draw = Draw {
        view: i.view,
        push: Push {
            dst: [0.0, 0.0, size[0], size[1]],
            src: [0.0, 0.0, 1.0, 1.0],
            color: [1.0; 4],
            target: size,
            pad: [0.0; 2],
        },
        pipe: if i.yuv { PIPE_YUV } else { PIPE_TEXTURE },
    };
    let mut t = Offscreen::new(gpu, size[0] as u32, size[1] as u32).unwrap();
    t.render(&[], &[i.image], &[draw], [0.0; 4]).unwrap()
}

#[test]
fn imported_pixels_are_exact() {
    for (kind, modifier) in CASES {
        for format in [XRGB8888, ARGB8888, ABGR8888] {
            let gpu = gpu(kind);
            let mut px = noise((N * N * 4) as usize);
            if format != XRGB8888 {
                px.as_chunks_mut::<4>()
                    .0
                    .iter_mut()
                    .for_each(|p| p[3] = 255);
            }
            let e = Exported::new(&gpu, N, N, format, modifier).unwrap();
            e.fill(&px).unwrap();
            let i = Imported::new(&gpu, e.attributes()).unwrap();
            for p in px.as_chunks_mut::<4>().0 {
                p[3] = 255;
                if format == ABGR8888 {
                    p.swap(0, 2);
                }
            }
            assert_eq!(show(&gpu, &i), px, "{kind:?} {modifier:#x} {format:#x}");
            // a second read is the same: the queue transfer doesn't damage the content.
            assert_eq!(show(&gpu, &i), px, "{kind:?} {modifier:#x} ikinci");
            assert_eq!(gpu.validation_errors(), 0);
        }
    }
}

/// BT.709, limited range.
fn to_bgr(y: u8, u: u8, v: u8) -> [f32; 3] {
    let y = 255.0 * (y as f32 - 16.0) / 219.0;
    let (cb, cr) = (
        255.0 * (u as f32 - 128.0) / 224.0,
        255.0 * (v as f32 - 128.0) / 224.0,
    );
    [
        y + 1.8556 * cb,
        y - 0.18732 * cb - 0.46812 * cr,
        y + 1.5748 * cr,
    ]
    .map(|c| c.clamp(0.0, 255.0))
}

#[test]
fn nv12_matches_reference() {
    for (kind, modifier) in CASES {
        let gpu = gpu(kind);
        for (u, v) in [(128, 128), (90, 200), (200, 60)] {
            let luma: Vec<u8> = (0..N * N).map(|i| 16 + (i % 220) as u8).collect();
            let mut px = luma.clone();
            px.extend([u, v].repeat((N * N / 4) as usize));
            let mut e = Exported::new(&gpu, N, N, NV12, modifier).unwrap();
            if kind == GpuKind::Llvmpipe {
                // lavapipe reports the second plane's offset as 0.
                assert_eq!(e.planes[1].0, 0, "lavapipe fixed it, remove this detour");
                e.planes[1].0 = N * N;
            }
            e.fill(&px).unwrap();
            let i = Imported::new(&gpu, e.attributes()).unwrap();
            let out = show(&gpu, &i);
            let mut worst = 0.0f32;
            for (got, &y) in out.as_chunks::<4>().0.iter().zip(&luma) {
                for (g, w) in got.iter().zip(to_bgr(y, u, v)) {
                    worst = worst.max((*g as f32 - w).abs());
                }
                assert_eq!(got[3], 255);
            }
            println!("{kind:?} {modifier:#x} uv {u},{v}: largest difference {worst:.2}");
            assert!(worst <= 2.0, "{kind:?} {modifier:#x} uv {u},{v}: {worst}");
        }
        assert_eq!(gpu.validation_errors(), 0);
    }
}

#[test]
fn lying_stride_is_refused_by_the_importer() {
    let gpu = gpu(GpuKind::Hasvk);
    let e = Exported::new(&gpu, N, N, XRGB8888, Y_TILED).unwrap();
    let mut a = e.attributes();
    a.planes[0].stride *= 64; // the image does not fit the buffer
    assert!(Imported::new(&gpu, a).is_err());
}

struct Setup {
    gpu: Arc<Gpu>,
    target: Offscreen,
    s: Box<Server>,
    c: RawClient,
    ids: Ids,
    dmabuf: u32,
    window: u32,
}

const SIZE: (u32, u32) = (200, 150);

fn setup() -> Setup {
    let gpu = gpu(GpuKind::Hasvk);
    let target = Offscreen::new(&gpu, SIZE.0, SIZE.1).unwrap();
    let (mut s, mut c) = pair();
    s.set_importer(Box::new(VkImporter::new(&gpu).unwrap()))
        .unwrap();
    let ids = c.bind_all();
    let dmabuf = c.bind(ids.registry, 4, "zwp_linux_dmabuf_v1", 4);
    let window = c.window(&mut s, &ids);
    c.recv();
    Setup {
        gpu,
        target,
        s,
        c,
        ids,
        dmabuf,
        window,
    }
}

impl Setup {
    /// makes a flat-colored 64x64 image into a client buffer.
    fn buffer(&mut self, color: [u8; 4]) -> (Exported, u32) {
        use std::os::fd::AsRawFd;
        let e = Exported::new(&self.gpu, N, N, XRGB8888, Y_TILED).unwrap();
        e.fill(&color.repeat((N * N) as usize)).unwrap();
        let (params, b) = (self.c.id(), self.c.id());
        self.c.send(self.dmabuf, 1, &[params]);
        let m = [(Y_TILED >> 32) as u32, Y_TILED as u32];
        let body = [0, e.planes[0].0, e.planes[0].1, m[0], m[1]];
        self.c.send_fd(params, 1, &body, e.fd.as_raw_fd());
        self.c.send(params, 3, &[b, N, N, XRGB8888, 0]);
        (e, b)
    }

    fn commit(&mut self, b: u32) {
        self.c.attach(self.window, b);
        self.c.commit(self.window);
        settle(&mut self.s);
    }

    fn frame(&mut self) -> [u8; 4] {
        let f = compose::frame(&mut self.s, &self.gpu, SIZE);
        let out = self
            .target
            .render(&f.uploads, &f.foreign, &f.draws, BACKGROUND)
            .unwrap();
        settle(&mut self.s);
        assert_eq!(self.gpu.validation_errors(), 0);
        let middle = (SIZE.1 / 2 * SIZE.0 + SIZE.0 / 2) as usize * 4;
        out[middle..middle + 4].try_into().unwrap()
    }

    fn released(&mut self) -> Vec<u32> {
        settle(&mut self.s);
        let m = self.c.recv();
        assert_eq!(error_of(&m), None);
        m.iter()
            .filter(|m| m.op == 0 && m.body.is_empty())
            .map(|m| m.id)
            .collect()
    }
}

#[test]
fn window_shows_the_clients_image() {
    let mut t = setup();
    let (_a, a) = t.buffer([1, 2, 3, 0]);
    t.commit(a);
    assert_eq!(t.frame(), [1, 2, 3, 255]);
    assert_eq!(t.frame(), [1, 2, 3, 255], "commit'siz kare");
}

#[test]
fn release_waits_for_the_frame() {
    let mut t = setup();
    let (_a, a) = t.buffer([1, 1, 1, 0]);
    let (_b, b) = t.buffer([2, 2, 2, 0]);
    t.commit(a);
    t.frame();
    assert_eq!(t.released(), [0u32; 0], "a buffer on screen is not released");
    t.commit(b);
    assert_eq!(
        t.released(),
        [0u32; 0],
        "not released until a new one is drawn in its place"
    );
    assert_eq!(t.frame(), [2, 2, 2, 255]);
    assert_eq!(t.released(), [a]);
}

#[test]
fn imported_and_shm_mix() {
    let mut t = setup();
    let (_a, a) = t.buffer([9, 8, 7, 0]);
    t.commit(a);
    assert_eq!(t.frame(), [9, 8, 7, 255]);
    let shm = Shm::new(4096);
    shm.write(0, &[5; 4096]);
    let pool = t.c.pool(&t.ids, &shm);
    let s = t.c.buffer(pool, 0, 32, 32, XRGB);
    t.commit(s);
    assert_eq!(t.frame(), [5, 5, 5, 255]);
    let mut released = t.released();
    released.sort();
    assert_eq!(released, [a, s]);
    t.commit(a);
    assert_eq!(t.frame(), [9, 8, 7, 255]);
}

#[test]
fn buffer_outlives_its_client() {
    let mut t = setup();
    let (_a, a) = t.buffer([4, 5, 6, 0]);
    t.commit(a);
    // the client dies while the frame runs on the gpu.
    let f = compose::frame(&mut t.s, &t.gpu, SIZE);
    let pass = Pass {
        uploads: &f.uploads,
        foreign: &f.foreign,
        draws: &f.draws,
        clear: BACKGROUND,
        damage: None,
    };
    t.target.submit(&pass).unwrap();
    t.c = connect(&mut t.s);
    settle(&mut t.s);
    assert_eq!(t.s.client_count(), 1);
    t.target.wait().unwrap();
    assert_eq!(
        t.gpu.validation_errors(),
        0,
        "an image in use must not be deleted"
    );
    assert_eq!(t.frame(), [0x2e, 0x1e, 0x1e, 0xff]);
}

#[test]
fn destroyed_buffer_stays_on_screen() {
    let mut t = setup();
    let (_a, a) = t.buffer([7, 7, 7, 0]);
    t.commit(a);
    t.c.send(a, 0, &[]);
    settle(&mut t.s);
    assert_eq!(t.frame(), [7, 7, 7, 255]);
    let (_b, b) = t.buffer([8, 8, 8, 0]);
    t.commit(b);
    assert_eq!(t.frame(), [8, 8, 8, 255]);
    assert_eq!(t.released(), [0u32; 0]);
}

#[test]
fn formats_match_the_driver() {
    use zeppelin::dmabuf::Importer;
    let gpu = gpu(GpuKind::Hasvk);
    let i = VkImporter::new(&gpu).unwrap();
    for m in [LINEAR, X_TILED, Y_TILED] {
        assert!(i.formats().contains(&(NV12, m)) && i.formats().contains(&(XRGB8888, m)));
    }
    use std::os::unix::fs::MetadataExt;
    assert_eq!(
        i.device(),
        std::fs::metadata("/dev/dri/renderD128").unwrap().rdev()
    );
    let _ = vk::Format::UNDEFINED;
}

#[test]
fn recommitted_buffer_is_released_once_at_the_end() {
    let mut t = setup();
    let (_a, a) = t.buffer([1, 1, 1, 0]);
    let (_b, b) = t.buffer([2, 2, 2, 0]);
    for _ in 0..3 {
        t.commit(a);
        assert_eq!(t.frame(), [1, 1, 1, 255]);
        assert_eq!(t.released(), [0u32; 0], "hâlâ ekranda");
    }
    t.commit(b);
    t.frame();
    assert_eq!(t.released(), [a]);
}

#[test]
fn buffer_on_two_surfaces_is_released_after_both() {
    let mut t = setup();
    let (_a, a) = t.buffer([1, 1, 1, 0]);
    let first = t.window;
    let second = t.c.window(&mut t.s, &t.ids);
    t.commit(a);
    t.window = second;
    t.commit(a);
    t.frame();
    t.commit(0);
    t.frame();
    assert_eq!(t.released(), [0u32; 0]);
    t.window = first;
    t.commit(0);
    t.frame();
    assert_eq!(t.released(), [a]);
}

#[test]
fn scale_can_change_without_a_new_buffer() {
    let mut t = setup();
    let (_a, a) = t.buffer([1, 1, 1, 0]);
    t.commit(a);
    t.frame();
    t.c.send(t.window, 8, &[2]);
    t.c.commit(t.window);
    settle(&mut t.s);
    let f = compose::frame(&mut t.s, &t.gpu, SIZE);
    assert_eq!(f.draws[0].push.dst[2..], [N as f32 / 2.0; 2]);
    assert!(!f.is_empty());
}
