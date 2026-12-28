//! `zxdg_decoration_manager_v1` and KDE's equivalent: who draws the window border?
//!
//! zeppelin draws no borders. if `prefer-no-csd` is on, the client is told "the server draws" so that it
//! does not put its own title bar in.

use crate::abi::*;
use crate::proto::*;
use crate::server::{add_object, event, server_of};

const CLIENT_SIDE: u32 = 1;
const SERVER_SIDE: u32 = 2;

unsafe fn answer(c: *mut Client, id: u32) {
    unsafe {
        let mode = if server_of(c).prefer_no_csd {
            SERVER_SIDE
        } else {
            CLIENT_SIDE
        };
        event(
            c,
            id,
            ev::zxdg_toplevel_decoration_v1::CONFIGURE,
            &[mode.into()],
        );
    }
}

pub(crate) unsafe extern "C" fn get(c: *mut Client, _: u32, args: *const Arg) -> i32 {
    unsafe {
        let new_id = (*args).v as u32;
        if let Err(e) = add_object(c, new_id, &ZXDG_TOPLEVEL_DECORATION_V1, 1, 0) {
            return e;
        }
        answer(c, new_id);
    }
    0
}

/// the client's preference doesn't change the result; the protocol still expects a reply.
pub(crate) unsafe extern "C" fn set_mode(c: *mut Client, id: u32, _: *const Arg) -> i32 {
    unsafe { answer(c, id) };
    0
}

/// in the KDE protocol the `Client` and `Server` numbers are the same.
unsafe fn kde_answer(c: *mut Client, id: u32, ev: (u16, &std::ffi::CStr)) {
    unsafe {
        let mode = if server_of(c).prefer_no_csd {
            SERVER_SIDE
        } else {
            CLIENT_SIDE
        };
        event(c, id, ev, &[mode.into()]);
    }
}

pub(crate) unsafe fn kde_bind(c: *mut Client, id: u32) {
    let default_mode = ev::org_kde_kwin_server_decoration_manager::DEFAULT_MODE;
    unsafe { kde_answer(c, id, default_mode) };
}

pub(crate) unsafe extern "C" fn kde_create(c: *mut Client, _: u32, args: *const Arg) -> i32 {
    unsafe {
        let new_id = (*args).v as u32;
        if let Err(e) = add_object(c, new_id, &ORG_KDE_KWIN_SERVER_DECORATION, 1, 0) {
            return e;
        }
        kde_answer(c, new_id, ev::org_kde_kwin_server_decoration::MODE);
    }
    0
}

pub(crate) unsafe extern "C" fn kde_request(c: *mut Client, id: u32, _: *const Arg) -> i32 {
    unsafe { kde_answer(c, id, ev::org_kde_kwin_server_decoration::MODE) };
    0
}
