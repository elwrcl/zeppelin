//! drawing to the image that will be scanned out: hasvk allocates the target. not given to the screen, read back.

use std::sync::Arc;
use zeppelin::abi::Rect;
use zeppelin::dmabuf::XRGB8888;
use zeppelin::vk::export::Exported;
use zeppelin::vk::import::Imported;
use zeppelin::vk::offscreen::Offscreen;
use zeppelin::vk::scanout::Scanout;
use zeppelin::vk::shot::{Canvas, Shot};
use zeppelin::vk::texture::Texture;
use zeppelin::vk::{Draw, Gpu, GpuKind, PIPE_TEXTURE, Push};

const SIZE: (u32, u32) = (1366, 768);

fn texture(view: ash::vk::ImageView, dst: [f32; 4]) -> Draw {
    Draw {
        view,
        push: Push {
            dst,
            src: [0.0, 0.0, 1.0, 1.0],
            color: [1.0; 4],
            target: [SIZE.0 as f32, SIZE.1 as f32],
            pad: [0.0; 2],
        },
        pipe: PIPE_TEXTURE,
    }
}

fn look(gpu: &Arc<Gpu>, image: &Exported) -> Vec<u8> {
    let i = Imported::new(gpu, image.attributes()).unwrap();
    let draw = texture(i.view, [0.0, 0.0, SIZE.0 as f32, SIZE.1 as f32]);
    let mut target = Offscreen::new(gpu, SIZE.0, SIZE.1).unwrap();
    target.render(&[], &[i.image], &[draw], [0.0; 4]).unwrap()
}

#[test]
fn frames_land_in_scannable_memory() {
    const X_TILED: u64 = 0x100_0000_0000_0001;
    let gpu = Gpu::new(GpuKind::Hasvk, &[], true).unwrap();
    for modifier in [X_TILED, 0] {
        let image = Exported::new(&gpu, SIZE.0, SIZE.1, XRGB8888, modifier).unwrap();
        let canvas = Canvas::import(&gpu, &image.attributes()).unwrap();
        let mut scanout = Scanout::new(&gpu).unwrap();
        let mut tile = Texture::new(&gpu, 64, 64, true).unwrap();
        let all = Rect {
            x1: 0,
            y1: 0,
            x2: SIZE.0 as i32,
            y2: SIZE.1 as i32,
        };
        let small = Rect {
            x1: 0,
            y1: 0,
            x2: 64,
            y2: 64,
        };
        let mut go = |tile: &mut Texture, gray: u8, at: [f32; 4], area, fresh| {
            tile.staging().fill(gray);
            let mut shot = Shot::new(&canvas, area, fresh);
            shot.clear = [0.2, 0.2, 0.2, 1.0];
            shot.uploads = vec![tile.upload(small)];
            shot.draws = vec![texture(tile.view, at)];
            scanout.submit(std::slice::from_ref(&shot), &[]).unwrap();
            while !scanout.all_done().unwrap() {}
        };
        go(&mut tile, 200, [100.0, 100.0, 64.0, 64.0], all, true);
        let out = look(&gpu, &image);
        let px = |out: &[u8], x: usize, y: usize| out[(y * SIZE.0 as usize + x) * 4];
        assert_eq!(
            (px(&out, 110, 110), px(&out, 10, 10)),
            (200, 51),
            "{modifier:#x}"
        );
        assert_eq!(px(&out, 1365, 767), 51);
        // a second frame changes only the damaged place; the rest is kept.
        let area = Rect {
            x1: 300,
            y1: 300,
            x2: 364,
            y2: 364,
        };
        go(&mut tile, 90, [300.0, 300.0, 64.0, 64.0], area, false);
        let out = look(&gpu, &image);
        assert_eq!(
            (px(&out, 310, 310), px(&out, 110, 110), px(&out, 10, 10)),
            (90, 200, 51)
        );
    }
    assert_eq!(gpu.validation_errors(), 0);
}
