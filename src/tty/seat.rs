//! session: the `libseat` that opens devices for the user and gives them back when the terminal changes.

use libseat::{Device, Seat, SeatEvent};
use std::cell::RefCell;
use std::collections::HashMap;
use std::os::fd::{AsFd, AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::path::Path;
use std::rc::Rc;
use std::time::{Duration, Instant};

struct Inner {
    seat: Seat,
    /// what we gave out.
    devices: HashMap<RawFd, Device>,
}

/// copies show the same session.
#[derive(Clone)]
pub struct Session {
    inner: Rc<RefCell<Inner>>,
    events: Rc<RefCell<Vec<SeatEvent>>>,
}

impl Session {
    /// takes the session and waits for it to become active.
    pub fn open() -> Result<Session, String> {
        libseat::set_log_level(libseat::LogLevel::Error);
        let events = Rc::new(RefCell::new(Vec::new()));
        let queue = events.clone();
        let seat = Seat::open(move |_, e| queue.borrow_mut().push(e));
        let seat = seat.map_err(|e| {
            format!("cannot take over this terminal ({e}); start Zeppelin from a login session")
        })?;
        let session = Session {
            inner: Rc::new(RefCell::new(Inner {
                seat,
                devices: HashMap::new(),
            })),
            events,
        };
        let end = Instant::now() + Duration::from_secs(5);
        while !matches!(session.take_events().last(), Some(SeatEvent::Enable)) {
            if Instant::now() > end {
                return Err("this terminal is not active".into());
            }
            session.wait(100)?;
        }
        Ok(session)
    }

    fn wait(&self, ms: i32) -> Result<(), String> {
        let done = self.inner.borrow_mut().seat.dispatch(ms);
        done.map(|_| ()).map_err(|e| format!("session: {e}"))
    }

    pub fn fd(&self) -> Result<RawFd, String> {
        let mut inner = self.inner.borrow_mut();
        let fd = inner.seat.get_fd().map_err(|e| format!("session: {e}"))?;
        Ok(fd.as_raw_fd())
    }

    /// when the `fd` is readable: the incoming switches.
    pub fn dispatch(&self) -> Result<Vec<SeatEvent>, String> {
        self.wait(0)?;
        Ok(self.take_events())
    }

    fn take_events(&self) -> Vec<SeatEvent> {
        std::mem::take(&mut *self.events.borrow_mut())
    }

    /// opens a device; the error is `errno`.
    pub fn open_device(&self, path: &Path) -> Result<OwnedFd, i32> {
        let mut inner = self.inner.borrow_mut();
        let device = inner.seat.open_device(&path).map_err(|e| e.0)?;
        // libseat gives the device back to the session but does not close the file: that one is ours.
        let fd = unsafe { OwnedFd::from_raw_fd(device.as_fd().as_raw_fd()) };
        inner.devices.insert(fd.as_raw_fd(), device);
        Ok(fd)
    }

    pub fn close_device(&self, fd: OwnedFd) {
        let mut inner = self.inner.borrow_mut();
        if let Some(device) = inner.devices.remove(&fd.as_raw_fd()) {
            let _ = inner.seat.close_device(device); // a removed device may error
        }
    }

    /// wants to switch to the given virtual terminal. if it succeeds, `Disable` arrives.
    pub fn switch_vt(&self, n: i32) {
        if let Err(e) = self.inner.borrow_mut().seat.switch_session(n) {
            eprintln!("zeppelin: cannot switch to terminal {n}: {e}");
        }
    }

    /// confirms we've let go of the terminal.
    pub fn release(&self) {
        let _ = self.inner.borrow_mut().seat.disable();
    }
}
