//! double drawing: each scene is drawn on hasvk and on llvmpipe.

use ash::vk;
use std::sync::Arc;
use zeppelin::abi::Rect;
use zeppelin::vk::offscreen::Offscreen;
use zeppelin::vk::texture::Texture;
use zeppelin::vk::{Draw, Gpu, GpuKind, Push, Upload};

const BOTH: [GpuKind; 2] = [GpuKind::Hasvk, GpuKind::Llvmpipe];
const WHITE: [f32; 4] = [1.0; 4];

fn gpu(kind: GpuKind) -> Arc<Gpu> {
    Gpu::new(kind, &[], true).unwrap()
}

/// repeatable pseudo-random bytes.
fn noise(len: usize, mut x: u32) -> Vec<u8> {
    let mut next = || {
        x ^= x << 13;
        x ^= x >> 17;
        x ^= x << 5;
        x as u8
    };
    (0..len).map(|_| next()).collect()
}

/// a `w`x`h` BGRA texture; the alpha byte is `alpha`, the color is premultiplied by it.
fn pixels(w: u32, h: u32, alpha: u8, seed: u32) -> Vec<u8> {
    let mut p = noise((w * h * 4) as usize, seed);
    for px in p.as_chunks_mut::<4>().0 {
        for c in &mut px[..3] {
            *c = (*c as u32 * alpha as u32 / 255) as u8;
        }
        px[3] = alpha;
    }
    p
}

fn quad(view: vk::ImageView, dst: [f32; 4], color: [f32; 4], target: (u32, u32)) -> Draw {
    Draw {
        view,
        push: Push {
            dst,
            src: [0.0, 0.0, 1.0, 1.0],
            color,
            target: [target.0 as f32, target.1 as f32],
            pad: [0.0; 2],
        },
        pipe: (view != vk::ImageView::null()) as u32,
    }
}

fn full(t: &Texture) -> Rect {
    Rect {
        x1: 0,
        y1: 0,
        x2: t.width as i32,
        y2: t.height as i32,
    }
}

struct Item {
    /// a texture (width, height, alpha) or otherwise a flat color.
    tex: Option<(u32, u32, u8)>,
    dst: [f32; 4],
    color: [f32; 4],
}

struct Scene {
    name: &'static str,
    items: Vec<Item>,
}

const SIZE: (u32, u32) = (320, 200);

fn scenes() -> Vec<Scene> {
    let tex = |w: u32, h: u32, a: u8, x: f32, y: f32| Item {
        tex: Some((w, h, a)),
        dst: [x, y, w as f32, h as f32],
        color: WHITE,
    };
    let solid = |dst, color| Item {
        tex: None,
        dst,
        color,
    };
    let n = noise(200 * 7, 99);
    let many = n.as_chunks::<7>().0.iter().map(|r| {
        let v = r.map(|b| b as f32);
        solid(
            [v[0], v[1] / 2.0, 1.0 + v[2] / 4.0, 1.0 + v[3] / 4.0].map(f32::floor),
            [v[4] / 255.0, v[5] / 255.0, v[6] / 255.0, 1.0],
        )
    });
    vec![
        Scene {
            name: "flat color",
            items: vec![solid([10.0, 20.0, 50.0, 60.0], [0.2, 0.4, 0.6, 1.0])],
        },
        Scene {
            name: "opak doku",
            items: vec![tex(64, 64, 255, 33.0, 17.0)],
        },
        Scene {
            name: "translucent, stacked",
            items: vec![
                tex(100, 100, 255, 10.0, 10.0),
                tex(100, 100, 128, 50.0, 50.0),
                solid([80.0, 20.0, 90.0, 150.0], [0.25, 0.0, 0.1, 0.5]),
            ],
        },
        Scene {
            name: "partly off screen",
            items: vec![
                tex(128, 128, 255, -40.0, -70.0),
                tex(128, 128, 255, 280.0, 150.0),
            ],
        },
        Scene {
            name: "1x1",
            items: vec![tex(1, 1, 255, 5.0, 5.0)],
        },
        Scene {
            name: "garip boyutlar",
            items: vec![tex(37, 91, 255, 3.0, 4.0), tex(255, 3, 200, 9.0, 99.0)],
        },
        Scene {
            name: "200 rectangles",
            items: many.collect(),
        },
    ]
}

/// draws the scene; drops if the validation layer reports anything.
fn render(kind: GpuKind, scene: &Scene) -> Vec<u8> {
    let gpu = gpu(kind);
    let mut target = Offscreen::new(&gpu, SIZE.0, SIZE.1).unwrap();
    let mut textures = Vec::new();
    let (mut uploads, mut draws) = (Vec::new(), Vec::new());
    for (i, item) in scene.items.iter().enumerate() {
        let view = match item.tex {
            Some((w, h, alpha)) => {
                let mut t = Texture::new(&gpu, w, h, false).unwrap();
                t.staging()
                    .copy_from_slice(&pixels(w, h, alpha, i as u32 + 1));
                let area = full(&t);
                uploads.push(t.upload(area));
                textures.push(t);
                textures.last().unwrap().view
            }
            None => vk::ImageView::null(),
        };
        draws.push(quad(view, item.dst, item.color, SIZE));
    }
    let out = target
        .render(&uploads, &[], &draws, [0.1, 0.1, 0.2, 1.0])
        .unwrap();
    assert_eq!(gpu.validation_errors(), 0, "{kind:?}: {}", scene.name);
    out
}

fn single(gpu: &Arc<Gpu>, uploads: &[Upload], draws: &[Draw], size: (u32, u32)) -> Vec<u8> {
    let mut target = Offscreen::new(gpu, size.0, size.1).unwrap();
    target
        .render(uploads, &[], draws, [0.0, 0.0, 0.0, 1.0])
        .unwrap()
}

#[test]
fn clear_color_is_exact() {
    for kind in BOTH {
        let gpu = gpu(kind);
        let mut target = Offscreen::new(&gpu, 16, 16).unwrap();
        let out = target.render(&[], &[], &[], [0.0, 0.0, 1.0, 1.0]).unwrap();
        assert_eq!(out, [255, 0, 0, 255].repeat(256), "{kind:?}");
        assert_eq!(gpu.validation_errors(), 0);
    }
}

#[test]
fn textured_quad_is_pixel_exact() {
    for kind in BOTH {
        let gpu = gpu(kind);
        let want = pixels(64, 64, 255, 7);
        let mut t = Texture::new(&gpu, 64, 64, false).unwrap();
        t.staging().copy_from_slice(&want);
        let area = full(&t);
        let up = [t.upload(area)];
        let out = single(
            &gpu,
            &up,
            &[quad(t.view, [10.0, 20.0, 64.0, 64.0], WHITE, (100, 100))],
            (100, 100),
        );
        for y in 0..64 {
            let row = &out[((y + 20) * 100 + 10) * 4..][..256];
            assert_eq!(row, &want[y * 256..][..256], "{kind:?} row {y}");
        }
        assert_eq!(out[..4], [0, 0, 0, 255]);
        assert_eq!(gpu.validation_errors(), 0);
    }
}

#[test]
fn xrgb_ignores_alpha_byte() {
    for kind in BOTH {
        let gpu = gpu(kind);
        let mut t = Texture::new(&gpu, 4, 4, true).unwrap();
        t.staging().copy_from_slice(&[10, 20, 30, 0].repeat(16));
        let area = full(&t);
        let up = [t.upload(area)];
        let out = single(
            &gpu,
            &up,
            &[quad(t.view, [0.0, 0.0, 4.0, 4.0], WHITE, (4, 4))],
            (4, 4),
        );
        assert_eq!(out, [10, 20, 30, 255].repeat(16), "{kind:?}");
    }
}

#[test]
fn hasvk_matches_llvmpipe() {
    let mut bad = Vec::new();
    for scene in scenes() {
        let (a, b) = (
            render(GpuKind::Hasvk, &scene),
            render(GpuKind::Llvmpipe, &scene),
        );
        let diffs: Vec<_> = (0..a.len()).filter(|&i| a[i].abs_diff(b[i]) > 1).collect();
        let max = a.iter().zip(&b).map(|(a, b)| a.abs_diff(*b)).max().unwrap();
        println!(
            "{}: largest difference {max}, bytes over the threshold {}",
            scene.name,
            diffs.len()
        );
        if let Some(&i) = diffs.first() {
            let (x, y) = (i / 4 % SIZE.0 as usize, i / 4 / SIZE.0 as usize);
            bad.push(format!(
                "{}: {} bayt, ilki ({x},{y}) {} != {}",
                scene.name,
                diffs.len(),
                a[i],
                b[i]
            ));
        }
    }
    assert!(bad.is_empty(), "{bad:#?}");
}

#[test]
fn partial_upload_keeps_rest() {
    for kind in BOTH {
        let gpu = gpu(kind);
        let mut t = Texture::new(&gpu, 32, 32, true).unwrap();
        let mut target = Offscreen::new(&gpu, 32, 32).unwrap();
        let draw = [quad(t.view, [0.0, 0.0, 32.0, 32.0], WHITE, (32, 32))];
        t.staging().fill(50);
        let area = full(&t);
        let up = [t.upload(area)];
        target.render(&up, &[], &draw, [0.0; 4]).unwrap();
        t.staging().fill(200);
        let up = [t.upload(Rect {
            x1: 8,
            y1: 16,
            x2: 16,
            y2: 24,
        })];
        let out = target.render(&up, &[], &draw, [0.0; 4]).unwrap();
        for y in 0..32 {
            for x in 0..32 {
                let want = if (8..16).contains(&x) && (16..24).contains(&y) {
                    200
                } else {
                    50
                };
                assert_eq!(out[(y * 32 + x) * 4], want, "{kind:?} ({x},{y})");
            }
        }
        assert_eq!(gpu.validation_errors(), 0);
    }
}

#[test]
fn hasvk_sync_fd_roundtrip() {
    let gpu = gpu(GpuKind::Hasvk);
    let d = &gpu.device;
    let kind = vk::ExternalSemaphoreHandleTypeFlags::SYNC_FD;
    unsafe {
        let mut export = vk::ExportSemaphoreCreateInfo::default().handle_types(kind);
        let info = vk::SemaphoreCreateInfo::default().push_next(&mut export);
        let a = d.create_semaphore(&info, None).unwrap();
        let b = d.create_semaphore(&Default::default(), None).unwrap();
        let fence = d.create_fence(&Default::default(), None).unwrap();
        let ext = ash::khr::external_semaphore_fd::Device::new(&gpu.instance, d);

        let signal = [a];
        let submit = vk::SubmitInfo::default().signal_semaphores(&signal);
        d.queue_submit(gpu.queue, &[submit], vk::Fence::null())
            .unwrap();
        let get = vk::SemaphoreGetFdInfoKHR::default()
            .semaphore(a)
            .handle_type(kind);
        let fd = ext.get_semaphore_fd(&get).unwrap();
        let import = vk::ImportSemaphoreFdInfoKHR::default()
            .semaphore(b)
            .handle_type(kind)
            .flags(vk::SemaphoreImportFlags::TEMPORARY)
            .fd(fd);
        ext.import_semaphore_fd(&import).unwrap();

        let (wait, stage) = ([b], [vk::PipelineStageFlags::ALL_COMMANDS]);
        let submit = vk::SubmitInfo::default()
            .wait_semaphores(&wait)
            .wait_dst_stage_mask(&stage);
        d.queue_submit(gpu.queue, &[submit], fence).unwrap();
        d.wait_for_fences(&[fence], true, 1_000_000_000).unwrap();
        d.destroy_fence(fence, None);
        d.destroy_semaphore(a, None);
        d.destroy_semaphore(b, None);
    }
    assert_eq!(gpu.validation_errors(), 0);
}

/// "0 errors" in other tests only means something if the layer really listens.
#[test]
fn validation_layer_is_listening() {
    let gpu = gpu(GpuKind::Llvmpipe);
    let info = vk::BufferCreateInfo::default().usage(vk::BufferUsageFlags::TRANSFER_SRC); // boyut 0
    unsafe {
        if let Ok(b) = gpu.device.create_buffer(&info, None) {
            gpu.device.destroy_buffer(b, None);
        }
    }
    assert!(gpu.validation_errors() > 0);
}

/// a long job is not an error: it is waited for until the kernel resets the locked GPU.
#[test]
fn slow_gpu_is_not_an_error() {
    let gpu = gpu(GpuKind::Llvmpipe);
    let timeline = gpu.timeline().unwrap();
    assert_eq!(gpu.wait_timeline(timeline, 1, 50_000_000), Ok(false));
    assert!(!gpu.is_lost());
    let info = vk::SemaphoreSignalInfo::default()
        .semaphore(timeline)
        .value(1);
    unsafe { gpu.device.signal_semaphore(&info).unwrap() };
    assert_eq!(gpu.wait_timeline(timeline, 1, 50_000_000), Ok(true));
    unsafe { gpu.device.destroy_semaphore(timeline, None) };
}
