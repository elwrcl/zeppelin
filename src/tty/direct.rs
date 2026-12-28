//! giving the full-screen window directly to the screen: the card scans the program's buffer from the top layer, and
//! regrades it if needed. no gpu work is given for that screen, so behind a heavy game the turn is not
//! beklenmez.

use super::kms::Card;
use crate::abi::Buffer;
use crate::asm::zp_buffer_release;
use crate::vk::import::Imported;
use std::rc::{Rc, Weak};

/// does not give the buffer back to the client while it stays on screen.
pub(super) struct Held(*mut Buffer);

impl Held {
    pub fn new(buffer: *mut Buffer) -> Held {
        unsafe {
            (*buffer).refs += 1;
            (*buffer).uses += 1;
        }
        Held(buffer)
    }
}

impl Drop for Held {
    fn drop(&mut self) {
        // if its owner died only the memory is kept: `id` has been reset.
        unsafe { zp_buffer_release(self.0) };
    }
}

/// the newest frame at the moment is given when this close to the next flip.
const LEAST_NS: u64 = 2_500_000;
const MOST_NS: u64 = 8_000_000;

/// the latest time the request can be given: it slides earlier when missed, later when hit.
pub(super) struct Deadline(u64);

impl Default for Deadline {
    fn default() -> Deadline {
        Deadline(LEAST_NS)
    }
}

impl Deadline {
    /// if the next scan is `scan`: the time still to wait, or the moment it leaves if given now.
    /// if it can't keep up any more, aims at the next scan; a newer frame finishes before then.
    pub fn wait(&self, now: u64, scan: u64, period: u64) -> Result<u64, u64> {
        let late = scan.saturating_sub(now) < self.0 / 2;
        let scan = if late { scan + period } else { scan };
        let at = scan.saturating_sub(self.0);
        if at > now { Ok(at - now) } else { Err(scan) }
    }

    /// the expected and the actual flip time.
    pub fn learn(&mut self, expected: u64, shown: u64, period: u64) {
        self.0 = match shown > expected + period / 2 {
            true => (self.0 + 1_000_000).min(MOST_NS),
            false => (self.0 - 10_000).max(LEAST_NS),
        };
    }
}

/// a rejected request must not repeat: the buffer's format, layout, size, row step and target.
pub(super) type Kind = (u32, u64, (i32, i32), i32, [i32; 4]);

/// a screen's top layer.
#[derive(Default)]
pub(super) struct Layer {
    pub front: Option<Held>,
    pub queued: Option<Held>,
    /// the layer is open or opening; until the closing request is accepted, it counts as open.
    pub on: bool,
    /// the last content given: surface and its version.
    pub stamp: (u64, u64),
    pub refused: Option<Kind>,
    pub deadline: Deadline,
    /// the moment the running flip was expected.
    pub expected: u64,
}

impl Layer {
    /// flip finished: the previous buffer is no longer scanned.
    pub fn flipped(&mut self, time_ns: u64, period: u64) {
        if self.queued.is_some() {
            self.deadline.learn(self.expected, time_ns, period);
        }
        self.front = self.queued.take();
    }

    /// the layer closed or its state is unknown.
    pub fn clear(&mut self) {
        (self.front, self.queued) = (None, None);
        (self.on, self.stamp) = (false, (0, 0));
    }
}

/// the kernel-side counterparts of the programs' buffers; they are deleted together with the buffer.
pub(super) struct Frames {
    card: Rc<Card>,
    all: Vec<(Weak<Imported>, u32)>,
}

impl Frames {
    pub fn new(card: &Rc<Card>) -> Frames {
        Frames {
            card: card.clone(),
            all: Vec::new(),
        }
    }

    pub fn of(&mut self, buffer: *mut Buffer) -> Result<u32, String> {
        let raw = unsafe { (*buffer).image }.cast_const().cast::<Imported>();
        if raw.is_null() {
            return Err("not a dmabuf".into());
        }
        let card = &self.card;
        self.all.retain(|(owner, fb)| {
            let alive = owner.strong_count() > 0;
            if !alive {
                card.free_framebuffer(*fb);
            }
            alive
        });
        if let Some(known) = self.all.iter().find(|f| f.0.as_ptr() == raw) {
            return Ok(known.1);
        }
        let image = unsafe {
            Rc::increment_strong_count(raw);
            Rc::from_raw(raw)
        };
        let fb = card.framebuffer(&image.attributes)?;
        self.all.push((Rc::downgrade(&image), fb));
        Ok(fb)
    }
}

impl Drop for Frames {
    fn drop(&mut self) {
        for (_, fb) in &self.all {
            self.card.free_framebuffer(*fb);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MS: u64 = 1_000_000;

    #[test]
    fn deadline_moves_away_from_missed_flips() {
        let mut d = Deadline::default();
        let wait = |d: &Deadline, now| d.wait(now, 16 * MS, 16 * MS);
        assert_eq!(wait(&d, 0), Ok(16 * MS - LEAST_NS));
        assert_eq!(wait(&d, 16 * MS - LEAST_NS), Err(16 * MS), "hemen ver");
        assert_eq!(wait(&d, 14 * MS), Err(16 * MS));
        // not reached in half a millisecond: it waits until the end of the next one.
        assert_eq!(wait(&d, 15_500_000), Ok(16_500_000 - LEAST_NS));
        d.learn(16 * MS, 33 * MS, 16 * MS);
        assert_eq!(wait(&d, 0), Ok(16 * MS - LEAST_NS - MS));
        (0..50).for_each(|_| d.learn(16 * MS, 33 * MS, 16 * MS));
        assert_eq!(wait(&d, 0), Ok(8 * MS));
        (0..1000).for_each(|_| d.learn(16 * MS, 16 * MS + 100, 16 * MS));
        assert_eq!(wait(&d, 0), Ok(16 * MS - LEAST_NS));
    }
}
