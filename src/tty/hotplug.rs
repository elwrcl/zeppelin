//! screens plugged and unplugged, and waking from sleep.

use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};

/// after the last event, this long is waited: a loose cable gets plugged and unplugged repeatedly.
const QUIET_NS: u64 = 200_000_000;

/// the card is read at most this many times in a row; the gaps between are `QUIET_NS`.
const TRIES: u32 = 10;

/// gathers events arriving one after another into one job.
#[derive(Default)]
pub struct Settle(Option<u64>);

impl Settle {
    pub fn poke(&mut self, now: u64) {
        self.0 = Some(now + QUIET_NS);
    }

    /// the expected time has run out; `true` once.
    pub fn is_due(&mut self, now: u64) -> bool {
        self.0.take_if(|due| *due <= now).is_some()
    }

    /// the time left until it runs out.
    pub fn left(&self, now: u64) -> Option<u64> {
        self.0.map(|due| due.saturating_sub(now).max(1))
    }
}

/// the card could not be read: what to do now?
#[derive(Debug, PartialEq)]
pub enum Unread {
    /// never read: the session cannot start.
    Fail,
    Again,
    /// keeps driving with the screens at hand until a new reason appears.
    GiveUp,
}

/// the card's read failures in a row.
#[derive(Default)]
pub struct Reads {
    worked: bool,
    failures: u32,
}

impl Reads {
    pub fn worked(&mut self) {
        (self.worked, self.failures) = (true, 0);
    }

    pub fn failed(&mut self) -> Unread {
        if !self.worked {
            return Unread::Fail;
        }
        self.failures += 1;
        if self.failures < TRIES {
            return Unread::Again;
        }
        self.failures = 0;
        Unread::GiveUp
    }
}

/// the card's "something changed" news.
pub struct Monitor(udev::MonitorSocket);

impl Monitor {
    pub fn open() -> io::Result<Monitor> {
        let all = udev::MonitorBuilder::new()?.match_subsystem("drm")?;
        Ok(Monitor(all.listen()?))
    }

    pub fn fd(&self) -> RawFd {
        self.0.as_raw_fd()
    }

    /// consumes the pending news; `true` if it includes a connection change.
    pub fn read(&self) -> bool {
        let hotplug = |e: udev::Event| e.property_value("HOTPLUG").is_some_and(|v| v == "1");
        self.0
            .iter()
            .filter(|_| true)
            .map(hotplug)
            .fold(false, |a, b| a | b)
    }
}

/// wakes on waking from sleep. a timer that is cancelled when the wall clock jumps: the kernel
/// also jumps it when waking from sleep.
pub struct Sleep {
    fd: OwnedFd,
    /// total time spent asleep.
    slept_ns: i64,
}

fn slept_ns() -> i64 {
    let read = |clock| unsafe {
        let mut t: libc::timespec = std::mem::zeroed();
        libc::clock_gettime(clock, &mut t);
        t.tv_sec * 1_000_000_000 + t.tv_nsec
    };
    read(libc::CLOCK_BOOTTIME) - read(libc::CLOCK_MONOTONIC)
}

impl Sleep {
    pub fn open() -> io::Result<Sleep> {
        let flags = libc::TFD_CLOEXEC | libc::TFD_NONBLOCK;
        let fd = unsafe { libc::timerfd_create(libc::CLOCK_REALTIME, flags) };
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        let sleep = Sleep {
            fd: unsafe { OwnedFd::from_raw_fd(fd) },
            slept_ns: slept_ns(),
        };
        sleep.arm();
        Ok(sleep)
    }

    fn arm(&self) {
        let far = libc::itimerspec {
            it_interval: libc::timespec {
                tv_sec: 0,
                tv_nsec: 0,
            },
            it_value: libc::timespec {
                tv_sec: i64::MAX / 4_000_000_000, // never runs out
                tv_nsec: 0,
            },
        };
        let flags = libc::TFD_TIMER_ABSTIME | libc::TFD_TIMER_CANCEL_ON_SET;
        unsafe { libc::timerfd_settime(self.fd(), flags, &far, std::ptr::null_mut()) };
    }

    pub fn fd(&self) -> RawFd {
        self.fd.as_raw_fd()
    }

    /// the clock jumped; `true` if it was a wake from sleep.
    pub fn woke(&mut self) -> bool {
        let mut count = 0u64;
        unsafe { libc::read(self.fd(), (&raw mut count).cast(), 8) };
        self.arm();
        let now = slept_ns();
        let slept = now - self.slept_ns > 50_000_000;
        self.slept_ns = now;
        slept
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn flapping_cable_settles_once() {
        const MS: u64 = 1_000_000;
        let mut s = Settle::default();
        assert!(!s.is_due(0) && s.left(0).is_none());
        for at in [0, 100, 150, 250] {
            assert!(!s.is_due(at * MS));
            s.poke(at * MS);
        }
        assert_eq!(s.left(300 * MS), Some(150 * MS));
        assert!(!s.is_due(449 * MS));
        assert!(s.is_due(450 * MS));
        assert!(!s.is_due(451 * MS), "once");
    }

    #[test]
    fn failed_read_is_retried_a_few_times() {
        let mut r = Reads::default();
        assert_eq!(r.failed(), Unread::Fail, "at startup");
        r.worked();
        let rounds = |r: &mut Reads| (1..100).find(|_| r.failed() == Unread::GiveUp);
        assert_eq!(rounds(&mut r), Some(TRIES));
        assert_eq!(rounds(&mut r), Some(TRIES), "yeni neden, yeni haklar");
        assert_eq!(r.failed(), Unread::Again);
        r.worked();
        assert_eq!(rounds(&mut r), Some(TRIES), "a success resets the count");
    }
}
