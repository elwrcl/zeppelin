//! drag and drop. while dragging, clients don't see the mouse; the surface underneath gets `wl_data_device`
//! events.

use crate::abi::*;
use crate::asm::*;
use crate::data_device::{Source, source_of};
use crate::proto::*;
use crate::server::{Server, event, server_of};
use crate::surface;

const COPY: u32 = 1;
const MOVE: u32 = 2;
const ASK: u32 = 4;
const ALL: u32 = COPY | MOVE | ASK;

pub struct Drag {
    /// a drag without a source belongs to the client itself.
    source: Option<*mut Source>,
    /// the source's number; offers are recognized by it.
    serial: u64,
    owner: *mut Client,
    pub(crate) icon: Option<*mut Surface>,
    /// the surface under the cursor.
    over: Option<*mut Surface>,
    /// the target client and the offers given to it.
    target: *mut Client,
    offers: Vec<u32>,
    accepted: bool,
    /// the actions the target supports and its preference; `None` if it didn't say.
    wanted: Option<(u32, u32)>,
    /// the chosen action; 0 is none.
    action: u32,
}

unsafe fn version(c: *mut Client, id: u32) -> u32 {
    unsafe { zp_object_get(c, id).as_ref().map_or(0, |o| o.version) }
}

impl Drag {
    fn source(&self) -> Option<&Source> {
        self.source.map(|s| unsafe { &*s })
    }

    /// sends the event from version 3 on to the source.
    fn tell_source(&self, ev: (u16, &std::ffi::CStr), args: &[Arg]) {
        if let Some(s) = self.source().filter(|s| s.version >= 3) {
            unsafe { event(s.client, s.id, ev, args) };
        }
    }

    fn devices(&self, server: &Server) -> Vec<u32> {
        let all = server.clipboard.devices.iter();
        all.filter(|d| d.0 == self.target).map(|d| d.1).collect()
    }

    /// an old version of the target doesn't know actions: it counts as a copy.
    fn choose(&mut self) {
        let from = match self.source() {
            Some(s) if s.version >= 3 => s.actions.unwrap_or(0),
            _ => COPY,
        };
        let old_target = self
            .offers
            .first()
            .is_some_and(|&o| unsafe { version(self.target, o) } < 3);
        let (to, preferred) = match self.wanted {
            Some(w) => w,
            None if old_target => (COPY, COPY),
            None => (0, 0),
        };
        let both = from & to;
        let order = [preferred, COPY, MOVE, ASK];
        let action = order.into_iter().find(|a| both & a != 0).unwrap_or(0);
        if action != self.action {
            self.action = action;
            for &o in &self.offers {
                if unsafe { version(self.target, o) } >= 3 {
                    let ev = ev::wl_data_offer::ACTION;
                    unsafe { event(self.target, o, ev, &[action.into()]) };
                }
            }
            self.tell_source(ev::wl_data_source::ACTION, &[action.into()]);
        }
    }

    /// leaves the surface underneath.
    fn leave(&mut self, server: &Server) {
        if self.over.take().is_some() {
            for d in self.devices(server) {
                unsafe { event(self.target, d, ev::wl_data_device::LEAVE, &[]) };
            }
        }
        self.target = std::ptr::null_mut();
        self.offers.clear();
        (self.accepted, self.wanted, self.action) = (false, None, 0);
    }

    fn enter(&mut self, server: &mut Server, s: *mut Surface, x: f64, y: f64) {
        self.over = Some(s);
        self.target = unsafe { (*s).client };
        for d in self.devices(server) {
            unsafe {
                let mut offer = 0;
                if let Some(source) = self.source() {
                    let Some(id) = source.introduce_drag(self.target, d) else {
                        return;
                    };
                    if version(self.target, id) >= 3 {
                        let actions = source.actions.unwrap_or(COPY);
                        let ev = ev::wl_data_offer::SOURCE_ACTIONS;
                        event(self.target, id, ev, &[actions.into()]);
                    }
                    self.offers.push(id);
                    offer = id;
                }
                let args = [
                    server.next_serial().into(),
                    (*s).id.into(),
                    fixed(x),
                    fixed(y),
                    offer.into(),
                ];
                event(self.target, d, ev::wl_data_device::ENTER, &args);
            }
        }
        self.choose();
    }
}

fn fixed(v: f64) -> Arg {
    ((v * 256.0).round() as i32).into()
}

/// the cursor moved.
pub(crate) fn motion(server: &mut Server, (x, y): (f64, f64), time: u32) {
    let Some(mut drag) = server.drag.take() else {
        return;
    };
    let under = server.shell.as_ref().and_then(|sh| sh.surface_at(x, y));
    // only the one who started a drag without a source sees it.
    let allowed = |s: *mut Surface| drag.source.is_some() || unsafe { (*s).client } == drag.owner;
    let under = under.filter(|u| allowed(u.0));
    if under.map(|u| u.0) != drag.over {
        drag.leave(server);
        if let Some((s, x, y)) = under {
            drag.enter(server, s, x, y);
        }
    } else if let Some((_, x, y)) = under {
        for d in drag.devices(server) {
            let args = [time.into(), fixed(x), fixed(y)];
            unsafe { event(drag.target, d, ev::wl_data_device::MOTION, &args) };
        }
    }
    server.drag = Some(drag);
    server.core.dirty = 1; // the icon also moved
}

/// button released.
pub(crate) fn finish_drag(server: &mut Server) {
    let Some(mut drag) = server.drag.take() else {
        return;
    };
    server.core.dirty = 1;
    let taken = drag.source.is_none() || (drag.accepted && drag.action != 0);
    if drag.over.is_none() || !taken {
        return abort(server, drag);
    }
    for d in drag.devices(server) {
        unsafe { event(drag.target, d, ev::wl_data_device::DROP, &[]) };
    }
    if drag.source.is_some() {
        drag.tell_source(ev::wl_data_source::DND_DROP_PERFORMED, &[]);
        drag.over = None; // the surface may go, the transfer continues
        server.dropped.push(drag);
    } else {
        drag.over = None;
    }
}

fn abort(server: &mut Server, mut drag: Drag) {
    drag.leave(server);
    if let Some(s) = drag.source().filter(|s| s.version >= 3) {
        s.cancel();
    }
    server.core.dirty = 1;
}

/// cancels the drag: Esc, the cursor leaving the screen, or the owner dying.
pub(crate) fn cancel(server: &mut Server) {
    if let Some(drag) = server.drag.take() {
        abort(server, drag);
    }
}

/// gives the source if the offer was given to this client in this drag.
pub(crate) fn source_for(server: &Server, c: *mut Client, serial: u64) -> Option<&Source> {
    let all = server.drag.iter().chain(&server.dropped);
    let mut mine = all.filter(|d| d.target == c && d.serial == serial);
    mine.next()?.source()
}

// ---- lifetimes ----

pub(crate) fn forget_source(server: &mut Server, s: *mut Source) {
    server.dropped.retain(|d| d.source != Some(s));
    if server.drag.as_ref().is_some_and(|d| d.source == Some(s)) {
        let mut drag = server.drag.take().expect("just seen");
        drag.source = None; // nothing is written to the dead source
        drag.leave(server);
        server.core.dirty = 1;
    }
}

pub(crate) fn forget_surface(server: &mut Server, s: *mut Surface) {
    let Some(drag) = &mut server.drag else {
        return;
    };
    if drag.icon == Some(s) {
        drag.icon = None;
    }
    if drag.over == Some(s) {
        let mut drag = server.drag.take().expect("just seen");
        drag.leave(server);
        server.drag = Some(drag);
    }
}

pub(crate) fn forget_client(server: &mut Server, c: *mut Client) {
    if server.drag.as_ref().is_some_and(|d| d.owner == c) {
        cancel(server);
    }
    for i in (0..server.dropped.len()).rev() {
        if server.dropped[i].target == c {
            server
                .dropped
                .remove(i)
                .tell_source(ev::wl_data_source::CANCELLED, &[]);
        }
    }
}

// ---- istekler ----

pub(crate) unsafe extern "C" fn start(c: *mut Client, id: u32, args: *const Arg) -> i32 {
    const ROLE: u32 = 0;
    const USED_SOURCE: u32 = 1;
    unsafe {
        let args = &*args.cast::<[Arg; 4]>();
        let source = (args[0].len as *mut Source).as_mut();
        let icon = (args[2].len as *mut Surface).as_mut();
        if source.as_ref().is_some_and(|s| s.serial != 0) {
            return zp_post_error(c, id, USED_SOURCE, c"source already used".as_ptr());
        }
        if icon.as_ref().is_some_and(|i| surface::has_role(i)) {
            return zp_post_error(c, id, ROLE, c"icon already has a role".as_ptr());
        }
        let server = server_of(c);
        let seat = server.seat.as_ref();
        let held = seat.is_some_and(|s| s.can_drag(c, args[3].v as u32));
        if !held || server.drag.is_some() {
            if let Some(s) = source {
                s.cancel();
            }
            return 0;
        }
        let serial = server.next_source();
        server.drag = Some(Drag {
            source: source.map(|s| {
                s.serial = serial;
                &raw mut *s
            }),
            serial,
            owner: c,
            icon: icon.map(|i| &raw mut *i),
            over: None,
            target: std::ptr::null_mut(),
            offers: Vec::new(),
            accepted: false,
            wanted: None,
            action: 0,
        });
        server.with_seat(|seat, server| seat.drag_started(server));
    }
    0
}

pub(crate) unsafe extern "C" fn source_actions(c: *mut Client, id: u32, args: *const Arg) -> i32 {
    const INVALID_ACTION_MASK: u32 = 0;
    const INVALID_SOURCE: u32 = 1;
    unsafe {
        let actions = (*args).v as u32;
        let source = source_of(c, id);
        if actions & !ALL != 0 {
            let msg = c"unknown drag action".as_ptr();
            return zp_post_error(c, id, INVALID_ACTION_MASK, msg);
        }
        if source.serial != 0 || source.actions.is_some() {
            let msg = c"actions can no longer change".as_ptr();
            return zp_post_error(c, id, INVALID_SOURCE, msg);
        }
        source.actions = Some(actions);
    }
    0
}

/// the drag the offer belongs to, and whether it has been dropped.
fn of_offer(server: &mut Server, c: *mut Client, offer: u32) -> Option<(&mut Drag, bool)> {
    let mine = |d: &Drag| d.target == c && d.offers.contains(&offer);
    if let Some(d) = server.drag.as_mut().filter(|d| mine(d)) {
        return Some((d, false));
    }
    let dropped = server.dropped.iter_mut();
    dropped.into_iter().find(|d| mine(d)).map(|d| (d, true))
}

pub(crate) unsafe extern "C" fn accept(c: *mut Client, id: u32, args: *const Arg) -> i32 {
    unsafe {
        let mime = *args.add(1);
        if let Some((drag, _)) = of_offer(server_of(c), c, id) {
            drag.accepted = mime.v != 0;
            if let Some(s) = drag.source() {
                event(s.client, s.id, ev::wl_data_source::TARGET, &[mime]);
            }
        }
    }
    0
}

pub(crate) unsafe extern "C" fn offer_actions(c: *mut Client, id: u32, args: *const Arg) -> i32 {
    const INVALID_ACTION_MASK: u32 = 1;
    const INVALID_ACTION: u32 = 2;
    unsafe {
        let (actions, preferred) = ((*args).v as u32, (*args.add(1)).v as u32);
        if actions & !ALL != 0 {
            let msg = c"unknown drag action".as_ptr();
            return zp_post_error(c, id, INVALID_ACTION_MASK, msg);
        }
        if preferred & !actions != 0 || preferred.count_ones() > 1 {
            let msg = c"bad preferred action".as_ptr();
            return zp_post_error(c, id, INVALID_ACTION, msg);
        }
        if let Some((drag, dropped)) = of_offer(server_of(c), c, id)
            && (!dropped || drag.action == ASK)
        {
            drag.wanted = Some((actions, preferred));
            if dropped {
                // the user chose; the source learns this just before the end.
                if preferred != 0 {
                    drag.action = preferred;
                }
            } else {
                drag.choose();
            }
        }
    }
    0
}

pub(crate) unsafe extern "C" fn offer_finish(c: *mut Client, id: u32, _: *const Arg) -> i32 {
    const INVALID_FINISH: u32 = 0;
    unsafe {
        let server = server_of(c);
        let mine = |d: &Drag| d.target == c && d.offers.contains(&id);
        let Some(at) = server.dropped.iter().position(mine) else {
            // the source may have died at this point; only a drag still in progress is an error.
            if of_offer(server, c, id).is_some() {
                let msg = c"nothing was dropped".as_ptr();
                return zp_post_error(c, id, INVALID_FINISH, msg);
            }
            return 0;
        };
        let drag = server.dropped.remove(at);
        if drag.wanted.is_some_and(|w| w.1 == drag.action) {
            drag.tell_source(ev::wl_data_source::ACTION, &[drag.action.into()]);
        }
        drag.tell_source(ev::wl_data_source::DND_FINISHED, &[]);
    }
    0
}

pub(crate) unsafe extern "C" fn offer_destroy(c: *mut Client, id: u32, _: *const Arg) -> i32 {
    unsafe {
        let old = version(c, id) < 3;
        let server = server_of(c);
        let Some((drag, dropped)) = of_offer(server, c, id) else {
            return 0;
        };
        drag.offers.retain(|&o| o != id);
        if dropped && drag.offers.is_empty() {
            // an old client says it's done only this way; for a new one it means giving up.
            let ev = match old {
                true => ev::wl_data_source::DND_FINISHED,
                false => ev::wl_data_source::CANCELLED,
            };
            drag.tell_source(ev, &[]);
            server.dropped.retain(|d| !d.offers.is_empty());
        }
    }
    0
}
