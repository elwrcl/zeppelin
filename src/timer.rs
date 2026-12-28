//! single-shot waker: when its time is up, asks for a new frame.

use crate::abi::Source;
use crate::server::Server;
use crate::stats::now_ns;
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};

/// `source` is the first field: the loop carries its address.
#[repr(C)]
pub struct Wake {
    source: Source,
    server: *mut Server,
    fd: OwnedFd,
    /// the moment it was set; 0 if not set.
    due_ns: u64,
}

/// a new, stopped `timerfd`.
pub(crate) fn timerfd() -> io::Result<OwnedFd> {
    let flags = libc::TFD_CLOEXEC | libc::TFD_NONBLOCK;
    match unsafe { libc::timerfd_create(libc::CLOCK_MONOTONIC, flags) } {
        fd if fd < 0 => Err(io::Error::last_os_error()),
        fd => Ok(unsafe { OwnedFd::from_raw_fd(fd) }),
    }
}

/// after `first_ns`, then once every `every_ns`; zeros stop it.
pub(crate) fn arm(fd: &OwnedFd, first_ns: u64, every_ns: u64) {
    let ts = |ns: u64| libc::timespec {
        tv_sec: (ns / 1_000_000_000) as i64,
        tv_nsec: (ns % 1_000_000_000) as i64,
    };
    let spec = libc::itimerspec {
        it_interval: ts(every_ns),
        it_value: ts(first_ns),
    };
    unsafe { libc::timerfd_settime(fd.as_raw_fd(), 0, &spec, std::ptr::null_mut()) };
}

unsafe extern "C" fn on_wake(source: *mut Source, _: u32) {
    let wake = unsafe { &mut *source.cast::<Wake>() };
    let mut count = 0u64;
    unsafe {
        wake.due_ns = 0;
        libc::read(wake.fd.as_raw_fd(), (&raw mut count).cast(), 8);
        (*wake.server).core.dirty = 1;
    }
}

impl Server {
    /// a new frame is prepared at the latest after this long.
    pub(crate) fn wake_in(&mut self, ns: u64) {
        if self.wake.is_none() {
            let Ok(fd) = timerfd() else { return };
            let mut wake = Box::new(Wake {
                source: Source { handler: on_wake },
                server: self,
                fd,
                due_ns: 0,
            });
            if self.watch(wake.fd.as_raw_fd(), &mut wake.source).is_err() {
                return;
            }
            self.wake = Some(wake);
        }
        let now = now_ns();
        if let Some(wake) = &mut self.wake {
            // one that was set earlier is waited for; in that frame it is set again as needed.
            if wake.due_ns <= now || now + ns < wake.due_ns {
                wake.due_ns = now + ns;
                arm(&wake.fd, ns.max(1), 0);
            }
        }
    }
}
