//! `ext_idle_notifier_v1`: how long has the user been untouched? `zwp_idle_inhibit_manager_v1`:
//! a visible video or game stops the idle count.

use crate::abi::*;
use crate::proto::*;
use crate::server::{Server, add_object, event, server_of};
use crate::stats::now_ns;
use crate::{popup, timer, tree};
use std::os::fd::{AsRawFd, OwnedFd};

struct Watcher {
    client: *mut Client,
    id: u32,
    after_ns: u64,
    /// the time counts from here at the earliest.
    from_ns: u64,
    /// the program holding the inhibit does not stop it.
    input_only: bool,
    idle: bool,
}

struct Inhibitor {
    client: *mut Client,
    id: u32,
    surface: *mut Surface,
}

/// `source` is the first field: the loop carries its address.
#[repr(C)]
struct Alarm {
    source: Source,
    server: *mut Server,
    fd: OwnedFd,
}

#[derive(Default)]
pub struct Idle {
    watchers: Vec<Watcher>,
    inhibitors: Vec<Inhibitor>,
    /// Son girdi.
    touched_ns: u64,
    /// the last time the inhibit was seen: it restarts when the inhibit lifts, not when the time runs out.
    held_ns: u64,
    alarm: Option<Box<Alarm>>,
}

impl Idle {
    pub(crate) fn forget_client(&mut self, c: *mut Client) {
        self.watchers.retain(|w| w.client != c);
        self.release(|i| i.client == c);
    }

    pub(crate) fn surface_gone(&mut self, s: *mut Surface) {
        self.release(|i| i.surface == s);
    }

    /// the inhibit lifted: the idle time now starts.
    fn release(&mut self, gone: impl Fn(&Inhibitor) -> bool) {
        let before = self.inhibitors.len();
        self.inhibitors.retain(|i| !gone(i));
        if self.inhibitors.len() < before {
            self.held_ns = now_ns();
        }
    }
}

unsafe extern "C" fn on_alarm(source: *mut Source, _: u32) {
    let alarm = unsafe { &*source.cast::<Alarm>() };
    let mut count = 0u64;
    unsafe {
        libc::read(alarm.fd.as_raw_fd(), (&raw mut count).cast(), 8);
        (*alarm.server).check_idle();
    }
}

impl Server {
    /// the user touched something.
    pub(crate) fn touched(&mut self) {
        self.idle.touched_ns = now_ns();
        for w in self.idle.watchers.iter_mut().filter(|w| w.idle) {
            w.idle = false;
            unsafe { event(w.client, w.id, ev::ext_idle_notification_v1::RESUMED, &[]) };
        }
        // the timer is not advanced: when it expires it is set again for the remaining time. only when everyone
        // may have stopped while idle.
        if self.idle.alarm.is_none() && !self.idle.watchers.is_empty() {
            self.check_idle();
        }
    }

    /// does a visible surface block idling?
    fn is_inhibited(&self) -> bool {
        let shell = self.shell.as_ref();
        let visible = |s: *mut Surface| {
            let root = popup::window_of(tree::root_of(s));
            let shown = unsafe { (*s).mapped } != 0;
            shown && root.is_some_and(|r| shell.is_none_or(|sh| sh.shows(r)))
        };
        !self.lock.is_locked() && self.idle.inhibitors.iter().any(|i| visible(i.surface))
    }

    /// tells those that expired, and sets the timer for the next one.
    fn check_idle(&mut self) {
        let now = now_ns();
        if self.is_inhibited() {
            self.idle.held_ns = now;
        }
        let (touched, held) = (self.idle.touched_ns, self.idle.held_ns);
        let mut next: Option<u64> = None;
        for w in self.idle.watchers.iter_mut().filter(|w| !w.idle) {
            let since = if w.input_only {
                touched
            } else {
                touched.max(held)
            };
            let since = since.max(w.from_ns);
            let due = since + w.after_ns;
            if due <= now {
                w.idle = true;
                unsafe { event(w.client, w.id, ev::ext_idle_notification_v1::IDLED, &[]) };
            } else {
                next = Some(next.map_or(due - now, |n| n.min(due - now)));
            }
        }
        let Some(ns) = next else {
            if let Some(a) = self.idle.alarm.take() {
                self.unwatch(a.fd.as_raw_fd());
                self.trash.push(crate::server::Trash::Held(a)); // the event may still be in the queue
            }
            return;
        };
        if self.idle.alarm.is_none() {
            let Ok(fd) = timer::timerfd() else { return };
            let mut alarm = Box::new(Alarm {
                source: Source { handler: on_alarm },
                server: self,
                fd,
            });
            if self.watch(alarm.fd.as_raw_fd(), &mut alarm.source).is_err() {
                return;
            }
            self.idle.alarm = Some(alarm);
        }
        if let Some(a) = &self.idle.alarm {
            timer::arm(&a.fd, ns, 0);
        }
    }
}

unsafe fn watch(c: *mut Client, args: *const Arg, input_only: bool) -> i32 {
    unsafe {
        let (id, ms) = ((*args).v as u32, (*args.add(1)).v as u32);
        if let Err(e) = add_object(c, id, &EXT_IDLE_NOTIFICATION_V1, 2, 0) {
            return e;
        }
        let server = server_of(c);
        server.idle.watchers.push(Watcher {
            client: c,
            id,
            after_ns: (ms as u64).max(1) * 1_000_000,
            from_ns: now_ns(),
            input_only,
            idle: false,
        });
        server.check_idle();
    }
    0
}

pub(crate) unsafe extern "C" fn get(c: *mut Client, _: u32, args: *const Arg) -> i32 {
    unsafe { watch(c, args, false) }
}

pub(crate) unsafe extern "C" fn get_input(c: *mut Client, _: u32, args: *const Arg) -> i32 {
    unsafe { watch(c, args, true) }
}

pub(crate) unsafe extern "C" fn destroy(c: *mut Client, id: u32, _: *const Arg) -> i32 {
    let idle = unsafe { &mut server_of(c).idle };
    idle.watchers.retain(|w| (w.client, w.id) != (c, id));
    0
}

pub(crate) unsafe extern "C" fn inhibit(c: *mut Client, _: u32, args: *const Arg) -> i32 {
    unsafe {
        let id = (*args).v as u32;
        if let Err(e) = add_object(c, id, &ZWP_IDLE_INHIBITOR_V1, 1, 0) {
            return e;
        }
        server_of(c).idle.inhibitors.push(Inhibitor {
            client: c,
            id,
            surface: (*args.add(1)).len as *mut Surface,
        });
    }
    0
}

pub(crate) unsafe extern "C" fn inhibitor_destroy(c: *mut Client, id: u32, _: *const Arg) -> i32 {
    let idle = unsafe { &mut server_of(c).idle };
    idle.release(|i| (i.client, i.id) == (c, id));
    0
}
