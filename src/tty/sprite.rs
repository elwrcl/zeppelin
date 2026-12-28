//! hardware cursor: the card draws the cursor on top of the frame it scans itself. its place, and the GPU and
//! the running flip, can change without waiting.
//!
//! in the kernel the fast path only changes the place or an image of the same size; opening,
//! closing and changing size wait for a frame. so the cursor is opened once, moved off the screen while it's hidden,
//! and image sizes only grow.

use super::kms::Card;
use drm::buffer::{Buffer as _, DrmFourcc};
use drm::control::dumbbuffer::DumbBuffer;
use drm::control::{Device as _, crtc, from_u32};
use std::io;
use std::rc::Rc;

/// the old image may still be scanned for one more frame.
const RING: usize = 3;
/// sizes the kernel accepts; none smaller than 64.
const SIDES: [u32; 3] = [64, 128, 256];

/// the smallest frame that holds the image; `None` if it doesn't fit.
fn side_for((w, h): (u32, u32), most: u32) -> Option<u32> {
    let fits = |s: &u32| w.max(h) <= *s && *s <= most;
    SIDES.into_iter().find(fits)
}

/// the cursor's top-left on screen; if it's off the screen, always the same place so that no useless request is made.
/// `at`: cursor on the common plane, `None` if hidden.
pub(super) fn place(
    at: Option<(f64, f64)>,
    hot: (f64, f64),
    corner: (i32, i32),
    (w, h): (u32, u32),
    side: u32,
) -> (i32, i32) {
    let side = side as i32;
    let away = (-side, -side);
    let Some((x, y)) = at else { return away };
    let x = (x - corner.0 as f64 - hot.0).round() as i32;
    let y = (y - corner.1 as f64 - hot.1).round() as i32;
    let seen = x > -side && y > -side && x < w as i32 && y < h as i32;
    if seen { (x, y) } else { away }
}

/// the screen's cursor layer.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) struct Layer {
    /// the image it shows (`Sprite::version`); 0: layer off or state unknown.
    version: u64,
    at: (i32, i32),
    /// the card rejected it: on this screen we draw the cursor ourselves.
    pub refused: bool,
}

/// the cursor image all screens show.
pub(super) struct Sprite {
    card: Rc<Card>,
    most: u32,
    pub side: u32,
    ring: Vec<DumbBuffer>,
    now: usize,
    /// increases with every new image; 0: no more.
    version: u64,
    pub key: (u64, u64),
    pub hot: (f64, f64),
}

impl Sprite {
    pub fn new(card: &Rc<Card>) -> Sprite {
        let cap = |c| drm::Device::get_driver_capability(&**card, c).unwrap_or(64);
        let (w, h) = (
            cap(drm::DriverCapability::CursorWidth),
            cap(drm::DriverCapability::CursorHeight),
        );
        Sprite {
            card: card.clone(),
            most: w.min(h).min(SIDES[2] as u64) as u32,
            side: 0,
            ring: Vec::new(),
            now: 0,
            version: 0,
            key: (0, 0),
            hot: (0.0, 0.0),
        }
    }

    pub fn most(&self) -> u32 {
        self.most
    }

    pub fn is_ready(&self) -> bool {
        self.version > 0
    }

    /// new image: `data` is premultiplied BGRA.
    pub fn load(&mut self, size: (u32, u32), data: &[u8]) -> io::Result<()> {
        let side = side_for(size, self.most).ok_or(io::ErrorKind::InvalidInput)?;
        if side > self.side {
            self.clear();
            for _ in 0..RING {
                let b = self
                    .card
                    .create_dumb_buffer((side, side), DrmFourcc::Argb8888, 32)?;
                self.ring.push(b);
            }
            self.side = side;
        }
        self.now = (self.now + 1) % RING;
        let buffer = &mut self.ring[self.now];
        let pitch = buffer.pitch() as usize;
        let mut map = self.card.map_dumb_buffer(buffer)?;
        let row = size.0 as usize * 4;
        let mut rows = data.chunks(row);
        for line in map.chunks_mut(pitch).take(side as usize) {
            line.fill(0);
            if let Some(from) = rows.next() {
                line[..row].copy_from_slice(from);
            }
        }
        self.version += 1;
        Ok(())
    }

    fn clear(&mut self) {
        for b in self.ring.drain(..) {
            let _ = self.card.destroy_dumb_buffer(b);
        }
    }

    /// makes the layer what is wanted. if nothing changed, the kernel isn't called.
    #[allow(deprecated)] // atomic istek kareyi beklerdi
    pub fn show(&self, crtc: u32, layer: &mut Layer, at: (i32, i32)) -> io::Result<()> {
        let crtc: crtc::Handle = from_u32(crtc).ok_or(io::ErrorKind::InvalidInput)?;
        if layer.version == 0 || layer.at != at {
            self.card.move_cursor(crtc, at)?;
            layer.at = at;
        }
        if layer.version != self.version {
            self.card.set_cursor(crtc, Some(&self.ring[self.now]))?;
            layer.version = self.version;
        }
        Ok(())
    }

    /// closes the layer; also needed before the screen is closed.
    pub fn hide(&self, crtc: u32, layer: &mut Layer) {
        if layer.version != 0 {
            self.erase(crtc);
        }
        layer.version = 0;
    }

    /// deletes without checking who left it.
    #[allow(deprecated)]
    pub fn erase(&self, crtc: u32) {
        if let Some(crtc) = from_u32::<crtc::Handle>(crtc) {
            let _ = self.card.set_cursor(crtc, None::<&DumbBuffer>);
        }
    }
}

impl Layer {
    /// the display controller was someone else's: the layer's state is unknown.
    pub fn forget(&mut self) {
        *self = Layer::default();
    }
}

impl Drop for Sprite {
    fn drop(&mut self) {
        self.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sides_are_the_ones_the_hardware_takes() {
        assert_eq!(side_for((24, 32), 256), Some(64));
        assert_eq!(side_for((64, 64), 256), Some(64));
        assert_eq!(side_for((65, 10), 256), Some(128));
        assert_eq!(side_for((200, 256), 256), Some(256));
        assert_eq!(side_for((257, 10), 256), None);
        assert_eq!(side_for((100, 100), 64), None);
    }

    #[test]
    fn cursor_straddles_outputs_and_waits_outside_the_others() {
        let on = |at, corner| place(at, (4.0, 4.0), corner, (1366, 768), 64);
        assert_eq!(on(Some((100.4, 50.0)), (0, 0)), (96, 46));
        assert_eq!(on(Some((0.0, 0.0)), (0, 0)), (-4, -4), "cropped at the edge");
        // the part overflowing from the bottom left of the screen above.
        assert_eq!(on(Some((100.0, 0.0)), (0, -768)), (96, 764));
        assert_eq!(on(Some((100.0, 50.0)), (0, -768)), (-64, -64));
        assert_eq!(on(None, (0, 0)), (-64, -64));
        assert_eq!(on(Some((5000.0, 50.0)), (0, 0)), (-64, -64));
    }
}
