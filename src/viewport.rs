//! `wp_viewporter`: scales a part of the content to the requested size.

use crate::abi::*;
use crate::asm::*;
use crate::proto::*;
use crate::server::add_object;
use std::ffi::CStr;

const VIEWPORT_EXISTS: u32 = 0;
const BAD_VALUE: u32 = 0;
const BAD_SIZE: i32 = 1;
const NO_SURFACE: u32 = 3;

unsafe fn error(c: *mut Client, id: u32, code: u32, msg: &CStr) -> i32 {
    unsafe { zp_post_error(c, id, code, msg.as_ptr()) }
}

pub(crate) unsafe extern "C" fn create(c: *mut Client, id: u32, args: *const Arg) -> i32 {
    unsafe {
        let args = &*args.cast::<[Arg; 2]>();
        let new_id = args[0].v as u32;
        let s = args[1].len as *mut Surface;
        if (*s).viewport != 0 {
            return error(c, id, VIEWPORT_EXISTS, c"surface already has a viewport");
        }
        if let Err(e) = add_object(c, new_id, &WP_VIEWPORT, 1, s as u64) {
            return e;
        }
        (*s).viewport = new_id;
    }
    0
}

/// the surface is dying: the viewport object may live on after it.
pub(crate) unsafe fn surface_gone(s: &Surface) {
    if s.viewport != 0
        && let Some(object) = unsafe { zp_object_get(s.client, s.viewport).as_mut() }
    {
        object.data = 0;
    }
}

unsafe fn surface_of<'a>(c: *mut Client, id: u32) -> Option<&'a mut Surface> {
    unsafe { ((*zp_object_get(c, id)).data as *mut Surface).as_mut() }
}

pub(crate) unsafe extern "C" fn destroy(c: *mut Client, id: u32, _: *const Arg) -> i32 {
    if let Some(s) = unsafe { surface_of(c, id) } {
        s.viewport = 0;
        (s.pending.view_src, s.pending.view_dst) = (NO_SRC, NO_DST);
    }
    0
}

pub(crate) unsafe extern "C" fn set_source(c: *mut Client, id: u32, args: *const Arg) -> i32 {
    unsafe {
        const NONE: [i32; 4] = [-256; 4]; // -1.0
        let v = [0, 1, 2, 3].map(|i| (*args.add(i)).v as i32);
        let Some(s) = surface_of(c, id) else {
            return error(c, id, NO_SURFACE, c"surface is gone");
        };
        s.pending.view_src = match v {
            NONE => NO_SRC,
            [x, y, w, h] if x >= 0 && y >= 0 && w > 0 && h > 0 => v,
            _ => return error(c, id, BAD_VALUE, c"bad source rectangle"),
        };
    }
    0
}

pub(crate) unsafe extern "C" fn set_destination(c: *mut Client, id: u32, args: *const Arg) -> i32 {
    unsafe {
        let v = [0, 1].map(|i| (*args.add(i)).v as i32);
        let Some(s) = surface_of(c, id) else {
            return error(c, id, NO_SURFACE, c"surface is gone");
        };
        s.pending.view_dst = match v {
            NO_DST => NO_DST,
            [w, h] if w > 0 && h > 0 => v,
            _ => return error(c, id, BAD_VALUE, c"bad destination size"),
        };
    }
    0
}

/// does the viewport setting to be committed fit the buffer? if not, the client is dropped.
pub(crate) unsafe extern "C" fn check(s: *mut Surface) -> i32 {
    unsafe {
        let s = &*s;
        let (w, h) = match (s.pending.attached != 0, s.pending.buffer.as_ref()) {
            (true, None) => return 0, // a surface without a buffer has no size
            (true, Some(b)) => (b.width, b.height),
            (false, _) => match newest(s) {
                Some(size) => size,
                None => return 0,
            },
        };
        match zp_view_size(&s.pending, w, h, &mut [0; 2]) {
            0 => 0,
            BAD_SIZE => error(c_of(s), s.viewport, 1, c"source size is not an integer"),
            code => {
                let msg = c"source rectangle is outside the buffer";
                error(c_of(s), s.viewport, code as u32, msg)
            }
        }
    }
}

fn c_of(s: &Surface) -> *mut Client {
    s.client
}

/// the size of the last committed buffer.
fn newest(s: &Surface) -> Option<(i32, i32)> {
    if s.has_cached != 0 && s.cached.attached != 0 {
        return unsafe { s.cached.buffer.as_ref() }.map(|b| (b.width, b.height));
    }
    (s.mapped != 0).then_some((s.width, s.height))
}
