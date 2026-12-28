//! writes the images the screen controller is scanning at that moment to a file: `zp-grab CARD DIR`.
//! not asked from the compositor, read from the kernel; for tests and needs root.

use drm::Device as _;
use drm::control::{Device as _, connector, framebuffer, from_u32};
use std::fs::File;
use std::io::Write;
use std::os::fd::{AsFd, AsRawFd, BorrowedFd};
use std::path::Path;

struct Card(File);

impl AsFd for Card {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.0.as_fd()
    }
}

impl drm::Device for Card {}
impl drm::control::Device for Card {}

type Image = ((u32, u32), Vec<u8>);

/// a packed copy of the scanned memory.
fn pixels(card: &Card, fb: framebuffer::Handle) -> Result<Image, Box<dyn std::error::Error>> {
    let fb = card.get_framebuffer(fb)?;
    let ((w, h), pitch) = (fb.size(), fb.pitch() as usize);
    let handle = fb
        .buffer()
        .ok_or("the framebuffer hides its memory; run as root")?;
    let fd = card.buffer_to_prime_fd(handle, libc::O_CLOEXEC as u32)?;
    let len = pitch * h as usize;
    let map = unsafe {
        libc::mmap(
            std::ptr::null_mut(),
            len,
            libc::PROT_READ,
            libc::MAP_SHARED,
            fd.as_raw_fd(),
            0,
        )
    };
    if map == libc::MAP_FAILED {
        return Err(std::io::Error::last_os_error().into());
    }
    let data = unsafe { std::slice::from_raw_parts(map.cast::<u8>(), len) };
    let rows = data.chunks(pitch).flat_map(|r| &r[..w as usize * 4]);
    let out = rows.copied().collect();
    unsafe { libc::munmap(map, len) };
    Ok(((w, h), out))
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<_> = std::env::args().collect();
    let [_, card, dir] = args.as_slice() else {
        return Err("usage: zp-grab CARD DIR".into());
    };
    let card = Card(File::options().read(true).write(true).open(card)?);
    let _ = card.release_master_lock(); // if we were the first to open it, release the screen
    card.set_client_capability(drm::ClientCapability::UniversalPlanes, true)?;
    card.set_client_capability(drm::ClientCapability::Atomic, true)?;
    for id in card.resource_handles()?.connectors() {
        let info = card.get_connector(*id, false)?;
        let name = format!("{}-{}", info.interface().as_str(), info.interface_id());
        let mut on = None;
        for (&p, &v) in card.get_properties(*id)?.iter() {
            if card.get_property(p)?.name() == c"CRTC_ID" {
                on = from_u32::<drm::control::crtc::Handle>(v as u32);
            }
        }
        let Some(crtc) = on.filter(|_| info.state() == connector::State::Connected) else {
            println!("{name} off");
            continue;
        };
        for (&p, &v) in card.get_properties(crtc)?.iter() {
            if card.get_property(p)?.name() == c"GAMMA_LUT" && v != 0 {
                // last input: the screen color of white.
                let table = card.get_property_blob(v)?;
                let last: Vec<_> = table[table.len() - 8..table.len() - 2].chunks(2).collect();
                let [r, g, b] = [0, 1, 2].map(|i| u16::from_ne_bytes([last[i][0], last[i][1]]));
                println!("{name} white {r} {g} {b}");
            }
        }
        let mut found = None;
        let mut cursor = None;
        for id in card.plane_handles()? {
            let plane = card.get_plane(id)?;
            if plane.crtc() != Some(crtc) {
                continue;
            }
            let (mut x, mut y, mut kind) = (0, 0, 0);
            for (&p, &v) in card.get_properties(id)?.iter() {
                match card.get_property(p)?.name().to_bytes() {
                    b"CRTC_X" => x = v as i64 as i32,
                    b"CRTC_Y" => y = v as i64 as i32,
                    b"type" => kind = v,
                    _ => {}
                }
            }
            const CURSOR: u64 = 2;
            if kind == CURSOR {
                cursor = plane.framebuffer().map(|fb| (fb, x, y));
            } else {
                found = found.or(plane.framebuffer());
            }
        }
        let Some(fb) = found else {
            println!("{name} blank");
            continue;
        };
        let ((w, h), mut data) = pixels(&card, fb)?;
        if let Some((fb, left, top)) = cursor {
            let ((cw, ch), over) = pixels(&card, fb)?;
            println!("{name} cursor {left} {top} {cw}");
            for (i, p) in over.chunks(4).enumerate() {
                let (x, y) = (left + (i as u32 % cw) as i32, top + (i as u32 / cw) as i32);
                if i as u32 / cw < ch && x >= 0 && y >= 0 && x < w as i32 && y < h as i32 {
                    let at = (y as usize * w as usize + x as usize) * 4;
                    for (to, from) in data[at..at + 3].iter_mut().zip(p) {
                        // colors are already multiplied in advance.
                        *to = from.saturating_add((*to as u32 * (255 - p[3] as u32) / 255) as u8);
                    }
                }
            }
        }
        let mut out = format!("P6 {w} {h} 255\n").into_bytes();
        out.extend(data.chunks(4).flat_map(|p| [p[2], p[1], p[0]]));
        File::create(Path::new(dir).join(format!("{name}.ppm")))?.write_all(&out)?;
        println!("{name} {w}x{h}");
    }
    Ok(())
}
