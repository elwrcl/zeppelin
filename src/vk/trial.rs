//! checks a new vulkan driver before it is taken into the session: draws a small scene and looks for
//! the pixels it knows. runs in a separate process; if the driver crashes or locks the gpu, the session is unaffected.

use super::export::Exported;
use super::import::VkImporter;
use super::offscreen::Offscreen;
use super::texture::Texture;
use super::*;
use crate::dmabuf::{Importer, XRGB8888};
use std::path::Path;

const SIDE: u32 = 128;
const X_TILED: u64 = 0x100_0000_0000_0001;

/// color at (x, y); each pixel differs from its neighbors.
fn pattern(w: u32, h: u32) -> Vec<u8> {
    let px = |i: u32| {
        let (x, y) = (i % w, i / w);
        [(x * 3) as u8, (y * 5) as u8, (x ^ y) as u8, 255]
    };
    (0..w * h).flat_map(px).collect()
}

/// the driver's name and version; an error if the scene came out wrong.
pub fn run(kind: GpuKind, driver: Option<&Path>) -> Result<String> {
    let gpu = Gpu::with_driver(kind, &[], false, driver)?;
    let mut target = Offscreen::new(&gpu, SIDE, SIDE)?;
    let quad = |view, pipe, dst: [f32; 4], color| Draw {
        view,
        pipe,
        push: Push {
            dst,
            src: [0.0, 0.0, 1.0, 1.0],
            color,
            target: [SIDE as f32; 2],
            pad: [0.0; 2],
        },
    };
    let px = pattern(32, 32);
    let mut texture = Texture::new(&gpu, 32, 32, false)?;
    texture.staging().copy_from_slice(&px);
    let upload = texture.upload(Rect {
        x1: 0,
        y1: 0,
        x2: 32,
        y2: 32,
    });
    // the window path: dmabuf from another image. the software driver doesn't have this path.
    let given = match kind {
        GpuKind::Hasvk => {
            let given = Exported::new(&gpu, 32, 32, XRGB8888, X_TILED)?;
            given
                .fill(&px)
                .map_err(|e| format!("filling a dmabuf: {e}"))?;
            let importer = VkImporter::new(&gpu).ok_or("cannot import dmabufs")?;
            Some(importer.import(given.attributes())?)
        }
        GpuKind::Llvmpipe => None,
    };
    let white = [1.0; 4];
    let draws = [
        quad(
            vk::ImageView::null(),
            PIPE_SOLID,
            [0.0, 0.0, 64.0, 64.0],
            [0.0, 0.0, 1.0, 1.0],
        ),
        quad(texture.view, PIPE_TEXTURE, [64.0, 0.0, 32.0, 32.0], white),
        quad(
            given.as_ref().map_or(texture.view, |g| g.view),
            PIPE_TEXTURE,
            [0.0, 64.0, 32.0, 32.0],
            white,
        ),
        quad(
            texture.view,
            PIPE_SHRINK,
            [64.0, 64.0, 16.0, 16.0],
            [0.5; 4],
        ),
    ];
    let clear = [1.0, 0.0, 0.0, 1.0];
    let foreign: Vec<_> = given.iter().map(|g| g.image).collect();
    let out = target.render(&[upload], &foreign, &draws, clear)?;
    let at = |x: u32, y: u32| {
        let i = ((y * SIDE + x) * 4) as usize;
        [out[i], out[i + 1], out[i + 2]]
    };
    let same = |what: &str, got: [u8; 3], want: [u8; 3]| match got == want {
        true => Ok(()),
        false => Err(format!("wrong picture: {what} is {got:?}, not {want:?}")),
    };
    same("the background", at(127, 127), [0, 0, 255])?;
    same("a solid color", at(10, 50), [255, 0, 0])?;
    for i in 0..32 * 32u32 {
        let (x, y) = (i % 32, i / 32);
        let c = &px[i as usize * 4..];
        let want = [c[0], c[1], c[2]];
        same("a texture", at(64 + x, y), want)?;
        same("a dmabuf", at(x, 64 + y), want)?;
    }
    if at(72, 72) == [0, 0, 255] {
        return Err("wrong picture: a scaled texture is missing".into());
    }
    if gpu.is_lost() {
        return Err("the GPU was lost".into());
    }
    Ok(format!("{} ({})", gpu.name, gpu.driver))
}
