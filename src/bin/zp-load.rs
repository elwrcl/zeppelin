//! synthetic load: fills 1080p frames with no screen by stacking translucent rectangles.
//! to measure the compositor under heavy gpu load.

use ash::vk;
use std::time::Instant;
use zeppelin::abi::Rect;
use zeppelin::vk::offscreen::Offscreen;
use zeppelin::vk::texture::Texture;
use zeppelin::vk::{Draw, Gpu, GpuKind, PIPE_TEXTURE, Pass, Push};

const SIZE: (u32, u32) = (1920, 1080);
const USAGE: &str = "usage: zp-load [--layers N] [--depth D] [--seconds S]";

fn parse() -> Result<(usize, usize, f64), String> {
    let (mut layers, mut depth, mut seconds) = (8, 2, 20.0);
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        let value = args.next().ok_or(USAGE)?;
        let bad = |_| USAGE.to_string();
        match arg.as_str() {
            "--layers" => layers = value.parse().map_err(bad)?,
            "--depth" => depth = value.parse().map_err(bad)?,
            "--seconds" => seconds = value.parse().map_err(|_| USAGE)?,
            _ => return Err(USAGE.into()),
        }
    }
    if depth == 0 {
        Err(USAGE.into())
    } else {
        Ok((layers, depth, seconds))
    }
}

fn main() -> Result<(), String> {
    let (layers, depth, seconds) = parse()?;
    let gpu = Gpu::new(GpuKind::Hasvk, &[], false)?;
    let mut texture = Texture::new(&gpu, SIZE.0, SIZE.1, false)?;
    texture.staging().fill(90);
    let area = Rect {
        x1: 0,
        y1: 0,
        x2: SIZE.0 as i32,
        y2: SIZE.1 as i32,
    };
    let mut uploads = vec![texture.upload(area)];
    let (w, h) = (SIZE.0 as f32, SIZE.1 as f32);
    let push = Push {
        dst: [0.0, 0.0, w, h],
        src: [0.0, 0.0, 1.0, 1.0],
        color: [0.5; 4],
        target: [w, h],
        pad: [0.0; 2],
    };
    let draws = vec![
        Draw {
            view: texture.view,
            push,
            pipe: PIPE_TEXTURE,
        };
        layers
    ];
    // a separate target for each frame in the queue.
    let mut targets = (0..depth)
        .map(|_| Offscreen::new(&gpu, SIZE.0, SIZE.1))
        .collect::<Result<Vec<_>, _>>()?;
    let start = Instant::now();
    let mut frames = 0;
    while start.elapsed().as_secs_f64() < seconds {
        let target = &mut targets[frames % depth];
        target.wait()?;
        target.submit(&Pass {
            uploads: &uploads,
            foreign: &[],
            draws: &draws,
            clear: [0.0; 4],
            damage: None,
        })?;
        uploads.clear();
        frames += 1;
    }
    for t in &targets {
        t.wait()?;
    }
    println!("fps {:.1}", frames as f64 / start.elapsed().as_secs_f64());
    unsafe { gpu.device.device_wait_idle() }.map_err(|e: vk::Result| e.to_string())
}
