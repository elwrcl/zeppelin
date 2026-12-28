//! a screen's presentation state: which buffer is on screen, which is next. it doesn't talk to the kernel;
//! the caller's function makes the request.

/// buffers per screen. two would be enough; the third is so that a frame isn't drawn over a buffer the
/// kernel is still scanning after the flip event was lost.
pub const BUFFERS: usize = 3;

/// instead of a buffer number: the frame is not ours, the program's buffer is being scanned from the top layer.
/// the layer below keeps scanning our last frame.
pub const DIRECT: usize = usize::MAX;

/// a flip event this late counts as having arrived.
pub const LOST_NS: u64 = 1_000_000_000;

#[derive(Clone, Copy, Debug, PartialEq)]
struct Flight {
    buffer: usize,
    seq: u32,
    at_ns: u64,
}

/// the request to give the kernel.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Commit {
    pub buffer: usize,
    /// not only the buffer: the connector, mode and plane are set up too.
    pub full: bool,
    pub seq: u32,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Sent {
    /// Kabul edildi; olay beklenir.
    Queued,
    /// the previous job is running: the buffer waits ready, then is tried again.
    Busy,
    /// waits for the running flip's event, then is given.
    Later,
    /// the screen is not ours right now (we're on another terminal): the frame was dropped.
    Away,
    /// not even with a full setup: this screen closed.
    Failed(i32),
}

pub struct Flips {
    front: Option<usize>,
    /// on screen before the flip event was lost: it may still be scanning.
    suspect: Option<usize>,
    queued: Option<Flight>,
    /// drawn, not yet given.
    ready: Option<usize>,
    full: bool,
    seq: u32,
    dead: bool,
}

impl Default for Flips {
    fn default() -> Flips {
        Flips {
            front: None,
            suspect: None,
            queued: None,
            ready: None,
            full: true,
            seq: 0,
            dead: false,
        }
    }
}

impl Flips {
    /// can a new frame be drawn; into which buffer?
    pub fn next(&self) -> Option<usize> {
        if self.dead || self.queued.is_some() || self.ready.is_some() {
            return None;
        }
        (0..BUFFERS).find(|&b| Some(b) != self.front && Some(b) != self.suspect)
    }

    /// like `next`, but the running flip's event is not waited for: the frame joins the queue once drawn.
    pub fn next_early(&self) -> Option<usize> {
        if self.dead || self.ready.is_some() {
            return None;
        }
        let queued = self.queued.map(|f| f.buffer);
        (0..BUFFERS).find(|&b| ![self.front, self.suspect, queued].contains(&Some(b)))
    }

    /// frame drawn and finished on the gpu: given.
    pub fn drawn(
        &mut self,
        buffer: usize,
        now: u64,
        commit: &mut dyn FnMut(Commit) -> i32,
    ) -> Sent {
        self.ready = Some(buffer);
        if self.queued.is_some() {
            return Sent::Later;
        }
        self.send(buffer, now, commit)
    }

    /// the top layer's request. not called while another frame is on the way; if not, the screen doesn't close and
    /// we draw the frame ourselves.
    pub fn direct(&mut self, now: u64, commit: &mut dyn FnMut(Commit) -> i32) -> Sent {
        debug_assert!(self.queued.is_none() && self.ready.is_none() && !self.full);
        self.seq = self.seq.wrapping_add(1);
        let (buffer, seq) = (DIRECT, self.seq);
        let ask = Commit {
            buffer,
            full: false,
            seq,
        };
        match commit(ask) {
            0 => {
                self.queued = Some(Flight {
                    buffer,
                    seq,
                    at_ns: now,
                });
                Sent::Queued
            }
            e if e == -libc::EBUSY => Sent::Busy,
            e if e == -libc::EACCES || e == -libc::EPERM => {
                self.full = true;
                Sent::Away
            }
            e => Sent::Failed(e),
        }
    }

    /// `Busy` kalan kareyi yeniden dener; bekleyen yoksa `None`.
    pub fn retry(&mut self, now: u64, commit: &mut dyn FnMut(Commit) -> i32) -> Option<Sent> {
        let buffer = self.ready.filter(|_| self.queued.is_none())?;
        Some(self.send(buffer, now, commit))
    }

    fn send(&mut self, buffer: usize, now: u64, commit: &mut dyn FnMut(Commit) -> i32) -> Sent {
        loop {
            self.seq = self.seq.wrapping_add(1);
            let (full, seq) = (self.full, self.seq);
            let sent = match commit(Commit { buffer, full, seq }) {
                0 => {
                    self.queued = Some(Flight {
                        buffer,
                        seq,
                        at_ns: now,
                    });
                    self.full = false;
                    Sent::Queued
                }
                e if e == -libc::EBUSY => return Sent::Busy,
                e if e == -libc::EACCES || e == -libc::EPERM => {
                    self.full = true;
                    Sent::Away
                }
                _ if !full => {
                    self.full = true;
                    continue;
                }
                e => {
                    self.dead = true;
                    Sent::Failed(e)
                }
            };
            self.ready = None;
            return sent;
        }
    }

    /// flip event arrived. `true` if the expected frame reached the screen.
    pub fn flipped(&mut self, seq: u32) -> bool {
        let Some(f) = self.queued.take_if(|f| f.seq == seq) else {
            return false;
        };
        if f.buffer != DIRECT {
            (self.front, self.suspect) = (Some(f.buffer), None);
        }
        true
    }

    /// if a flip event was lost, counts it as arrived.
    pub fn give_up(&mut self, now: u64) -> bool {
        let Some(f) = self
            .queued
            .take_if(|f| now.saturating_sub(f.at_ns) >= LOST_NS)
        else {
            return false;
        };
        if f.buffer != DIRECT {
            self.suspect = self.front;
            self.front = Some(f.buffer);
        }
        true
    }

    /// Olay bekleniyor.
    pub fn waiting(&self) -> bool {
        self.queued.is_some()
    }

    /// there is a frame that could not be given.
    pub fn stuck(&self) -> bool {
        self.ready.is_some()
    }

    /// the next frame sets everything up from scratch.
    pub fn is_full(&self) -> bool {
        self.full
    }

    pub fn is_dead(&self) -> bool {
        self.dead
    }

    /// the display controller's state is unknown: it is set up from scratch.
    pub fn reset(&mut self) {
        *self = Flips {
            seq: self.seq,
            ..Flips::default()
        };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MS: u64 = 1_000_000;

    /// fake kernel: returns the given replies in order, and notes the requests.
    struct Kernel {
        answers: Vec<i32>,
        asked: Vec<Commit>,
    }

    fn kernel(answers: &[i32]) -> Kernel {
        Kernel {
            answers: answers.iter().rev().copied().collect(),
            asked: Vec::new(),
        }
    }

    impl Kernel {
        fn call(&mut self) -> impl FnMut(Commit) -> i32 {
            |c| {
                self.asked.push(c);
                self.answers.pop().unwrap_or(0)
            }
        }
    }

    #[test]
    fn frames_rotate_through_the_buffers() {
        let (mut f, mut k) = (Flips::default(), kernel(&[]));
        let mut shown = Vec::new();
        for i in 0..4 {
            let b = f.next().unwrap();
            assert_eq!(f.drawn(b, i * 16 * MS, &mut k.call()), Sent::Queued);
            assert_eq!(f.next(), None, "one request per screen");
            let seq = k.asked.last().unwrap().seq;
            assert!(!f.flipped(seq.wrapping_add(7)), "someone else's event");
            assert!(f.flipped(seq));
            assert!(!f.flipped(seq), "an event counts once");
            shown.push(b);
            assert_ne!(f.next(), Some(b), "not drawn onto the one on screen");
        }
        assert_eq!(
            k.asked.iter().map(|c| c.full).collect::<Vec<_>>(),
            [true, false, false, false]
        );
        assert_eq!(shown.len(), 4);
    }

    #[test]
    fn early_frame_waits_for_the_flip() {
        let (mut f, mut k) = (Flips::default(), kernel(&[]));
        assert_eq!(f.drawn(f.next().unwrap(), 0, &mut k.call()), Sent::Queued);
        let first = k.asked[0].seq;
        f.flipped(first);
        let b = f.next().unwrap();
        f.drawn(b, 16 * MS, &mut k.call());
        assert_eq!(f.next(), None);
        // one on screen, one next: the third is drawn into and not given to the kernel yet.
        let c = f.next_early().unwrap();
        assert!(c != b && c != k.asked[0].buffer);
        assert_eq!(f.drawn(c, 20 * MS, &mut k.call()), Sent::Later);
        assert_eq!(k.asked.len(), 2);
        assert_eq!(f.next_early(), None, "bir tane bekler");
        assert_eq!(f.retry(21 * MS, &mut k.call()), None);
        let second = k.asked[1].seq;
        assert!(f.flipped(second));
        assert_eq!(f.retry(32 * MS, &mut k.call()), Some(Sent::Queued));
        assert_eq!(k.asked[2].buffer, c);
    }

    #[test]
    fn direct_frames_leave_our_buffers_alone() {
        let (mut f, mut k) = (Flips::default(), kernel(&[0, 0, 0, -libc::EINVAL, 0]));
        f.drawn(0, 0, &mut k.call());
        f.flipped(k.asked[0].seq);
        for i in 1..3 {
            assert_eq!(f.direct(i * MS, &mut k.call()), Sent::Queued);
            assert!(f.waiting() && f.next().is_none());
            assert!(f.flipped(k.asked[i as usize].seq));
            assert_ne!(f.next(), Some(0), "still being scanned below");
        }
        // if the card rejects it the screen stays open, and we draw the frame ourselves.
        assert_eq!(f.direct(4 * MS, &mut k.call()), Sent::Failed(-libc::EINVAL));
        assert!(!f.is_dead() && !f.is_full());
        let b = f.next().unwrap();
        assert_eq!(f.drawn(b, 5 * MS, &mut k.call()), Sent::Queued);
        assert!(f.flipped(k.asked[4].seq));
        assert_eq!(f.next(), Some(0));
    }

    #[test]
    fn lost_flip_does_not_freeze() {
        let (mut f, mut k) = (Flips::default(), kernel(&[]));
        f.drawn(0, 0, &mut k.call());
        assert!(!f.give_up(999 * MS));
        assert!(f.waiting());
        assert!(f.give_up(1000 * MS));
        assert!(!f.waiting());
        let b = f.next().unwrap();
        assert_ne!(b, 0);
        assert_eq!(f.drawn(b, 1001 * MS, &mut k.call()), Sent::Queued);
        // a late old event is not mistaken for the new frame's event.
        let first = k.asked[0].seq;
        assert!(!f.flipped(first));
        assert!(f.waiting());
    }

    #[test]
    fn busy_waits_for_the_event() {
        let (mut f, mut k) = (Flips::default(), kernel(&[-libc::EBUSY, -libc::EBUSY, 0]));
        assert_eq!(f.drawn(0, 0, &mut k.call()), Sent::Busy);
        assert!(f.stuck() && !f.waiting());
        assert_eq!(f.next(), None, "a new one is not drawn while a ready frame waits");
        assert_eq!(f.retry(MS, &mut k.call()), Some(Sent::Busy));
        assert_eq!(f.retry(2 * MS, &mut k.call()), Some(Sent::Queued));
        assert_eq!(f.retry(3 * MS, &mut k.call()), None);
        assert!(k.asked.iter().all(|c| c.buffer == 0 && c.full));
        assert!(!f.is_dead());
    }

    #[test]
    fn rejected_output_does_not_stop_the_other() {
        let mut good = (Flips::default(), kernel(&[]));
        let mut bad = (Flips::default(), kernel(&[0, -libc::EINVAL, -libc::EINVAL]));
        for f in [&mut good, &mut bad] {
            f.0.drawn(0, 0, &mut f.1.call());
            let seq = f.1.asked[0].seq;
            f.0.flipped(seq);
        }
        let sent = bad.0.drawn(1, MS, &mut bad.1.call());
        assert_eq!(sent, Sent::Failed(-libc::EINVAL));
        let full: Vec<_> = bad.1.asked.iter().map(|c| c.full).collect();
        assert_eq!(full, [true, false, true], "bir kez de tam kurulumla");
        assert!(bad.0.is_dead() && bad.0.next().is_none());
        assert_eq!(good.0.drawn(1, MS, &mut good.1.call()), Sent::Queued);
        // it continues once fixed by the setup.
        let mut f = (Flips::default(), kernel(&[0, -libc::EINVAL, 0]));
        f.0.drawn(0, 0, &mut f.1.call());
        f.0.flipped(f.1.asked[0].seq);
        assert_eq!(f.0.drawn(1, MS, &mut f.1.call()), Sent::Queued);
        assert!(!f.0.is_full());
    }

    #[test]
    fn away_drops_the_frame_and_rebuilds_later() {
        let (mut f, mut k) = (Flips::default(), kernel(&[0, -libc::EACCES]));
        f.drawn(0, 0, &mut k.call());
        f.flipped(k.asked[0].seq);
        assert_eq!(f.drawn(1, MS, &mut k.call()), Sent::Away);
        assert!(!f.is_dead() && !f.stuck() && f.is_full());
        let before = k.asked[0].seq;
        f.reset();
        assert_eq!(f.next(), Some(0));
        f.drawn(0, 2 * MS, &mut k.call());
        assert!(k.asked[2].full && k.asked[2].seq != before);
    }
}
