//! pointer lock (`zwp_pointer_constraints_v1`) and relative motion: camera turning in games.

use crate::abi::*;
use crate::asm::*;
use crate::proto::*;
use crate::region::{self, Region};
use crate::server::{Server, add_object, event, server_of};
use std::ptr;
use std::rc::Rc;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Constraint {
    /// the cursor stops and only relative motion is sent.
    Locked,
    /// the cursor cannot leave the region.
    Confined,
}

/// a client's constraint request.
pub(crate) struct Pin {
    pub client: *mut Client,
    pub id: u32,
    /// null if it has died.
    pub surface: *mut Surface,
    pub kind: Constraint,
    pub region: Option<Rc<Region>>,
    pub oneshot: bool,
    pub active: bool,
    /// one-shot, and it's over.
    pub spent: bool,
    /// where the cursor is asked to appear when the lock is released.
    pub hint: Option<(f64, f64)>,
}

impl Pin {
    pub fn announce(&self, on: bool) {
        let ev = match (self.kind, on) {
            (Constraint::Locked, true) => ev::zwp_locked_pointer_v1::LOCKED,
            (Constraint::Locked, false) => ev::zwp_locked_pointer_v1::UNLOCKED,
            (Constraint::Confined, true) => ev::zwp_confined_pointer_v1::CONFINED,
            (Constraint::Confined, false) => ev::zwp_confined_pointer_v1::UNCONFINED,
        };
        unsafe { event(self.client, self.id, ev, &[]) };
    }
}

/// the surface is dying: the constraint object lives on but never activates again.
pub(crate) fn forget_surface(server: &mut Server, s: *mut Surface) {
    for pin in server.pins.iter_mut().filter(|p| p.surface == s) {
        (pin.surface, pin.active) = (ptr::null_mut(), false);
    }
}

unsafe fn constrain(c: *mut Client, id: u32, args: *const Arg, kind: Constraint) -> i32 {
    const ALREADY_CONSTRAINED: u32 = 1;
    const ONESHOT: u32 = 1;
    unsafe {
        let args = &*args.cast::<[Arg; 5]>();
        let (new_id, surface) = (args[0].v as u32, args[1].len as *mut Surface);
        let server = server_of(c);
        if server.pins.iter().any(|p| p.surface == surface && !p.spent) {
            let msg = c"surface already has a pointer constraint".as_ptr();
            return zp_post_error(c, id, ALREADY_CONSTRAINED, msg);
        }
        let iface = match kind {
            Constraint::Locked => &ZWP_LOCKED_POINTER_V1,
            Constraint::Confined => &ZWP_CONFINED_POINTER_V1,
        };
        if let Err(e) = add_object(c, new_id, iface, 1, 0) {
            return e;
        }
        server.pins.push(Pin {
            client: c,
            id: new_id,
            surface,
            kind,
            region: region::snapshot(&args[3]),
            oneshot: args[4].v as u32 == ONESHOT,
            active: false,
            spent: false,
            hint: None,
        });
        server.with_seat(|seat, server| seat.refresh_constraint(server));
    }
    0
}

pub(crate) unsafe extern "C" fn lock(c: *mut Client, id: u32, args: *const Arg) -> i32 {
    unsafe { constrain(c, id, args, Constraint::Locked) }
}

pub(crate) unsafe extern "C" fn confine(c: *mut Client, id: u32, args: *const Arg) -> i32 {
    unsafe { constrain(c, id, args, Constraint::Confined) }
}

unsafe fn pin<'a>(c: *mut Client, id: u32) -> Option<&'a mut Pin> {
    let pins = &mut unsafe { server_of(c) }.pins;
    pins.iter_mut().find(|p| (p.client, p.id) == (c, id))
}

pub(crate) unsafe extern "C" fn destroy(c: *mut Client, id: u32, _: *const Arg) -> i32 {
    unsafe {
        let server = server_of(c);
        server.with_seat(|seat, server| seat.release_constraint(server, Some((c, id))));
        server.pins.retain(|p| (p.client, p.id) != (c, id));
    }
    0
}

pub(crate) unsafe extern "C" fn set_region(c: *mut Client, id: u32, args: *const Arg) -> i32 {
    unsafe {
        if let Some(p) = pin(c, id) {
            p.region = region::snapshot(&*args);
        }
        server_of(c).with_seat(|seat, server| seat.refresh_constraint(server));
    }
    0
}

pub(crate) unsafe extern "C" fn set_hint(c: *mut Client, id: u32, args: *const Arg) -> i32 {
    unsafe {
        let [x, y] = [0, 1].map(|i| (*args.add(i)).v as i32 as f64 / 256.0);
        if let Some(p) = pin(c, id) {
            p.hint = Some((x, y));
        }
    }
    0
}

pub(crate) unsafe extern "C" fn get_relative(c: *mut Client, _: u32, args: *const Arg) -> i32 {
    unsafe {
        let new_id = (*args).v as u32;
        if let Err(e) = add_object(c, new_id, &ZWP_RELATIVE_POINTER_V1, 1, 0) {
            return e;
        }
        server_of(c).with_seat(|seat, _| seat.add_relative(c, new_id));
    }
    0
}

pub(crate) unsafe extern "C" fn drop_relative(c: *mut Client, id: u32, _: *const Arg) -> i32 {
    unsafe { server_of(c).with_seat(|seat, _| seat.drop_relative(c, id)) };
    0
}
