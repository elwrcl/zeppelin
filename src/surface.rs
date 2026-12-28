//! `wl_compositor` and the surfaces' lifetime. state transitions are in assembly.

use crate::abi::*;
use crate::asm::*;
use crate::content;
use crate::proto::*;
use crate::server::{add_object, server_of};
use crate::{constraints, drag, layer, lock, popup, region, tree, viewport, xdg};
use std::ptr;

/// `wl_surface` hata kodu.
const DEFUNCT_ROLE_OBJECT: u32 = 4;

pub(crate) fn empty_state() -> SurfaceState {
    SurfaceState {
        buffer: ptr::null_mut(),
        damage: Rect::default(),
        surface_damage: Rect::default(),
        scale: 1,
        transform: 0,
        attached: 0,
        n_frames: 0,
        frames: [0; MAX_FRAMES],
        view_src: NO_SRC,
        view_dst: NO_DST,
        input: ptr::null(),
    }
}

pub(crate) unsafe extern "C" fn create(c: *mut Client, id: u32, args: *const Arg) -> i32 {
    unsafe {
        let new_id = (*args).v as u32;
        let surface = Box::into_raw(Box::new(Surface {
            pending: empty_state(),
            current: empty_state(),
            cached: empty_state(),
            links: ptr::null_mut(),
            sync: 0,
            has_cached: 0,
            client: c,
            role: ptr::null_mut(),
            layer: ptr::null_mut(),
            commit_hook: None,
            geometry: [0; 4],
            texture: ptr::null_mut(),
            waiting: ptr::null_mut(),
            gpu_ms: 0.0,
            changed_ns: 0,
            deferred: false,
            id: new_id,
            viewport: 0,
            output: 0,
            mapped: 0,
            width: 0,
            height: 0,
            format: 0,
            last_time: 0,
            frames: 0,
        }));
        let version = (*zp_object_get(c, id)).version;
        if let Err(e) = add_object(c, new_id, &WL_SURFACE, version, surface as u64) {
            drop(Box::from_raw(surface));
            return e;
        }
        server_of(c).surfaces.push(surface);
    }
    0
}

/// has the surface been given a permanent role?
pub(crate) fn has_role(s: &Surface) -> bool {
    let locks = || lock::has_role(unsafe { server_of(s.client) }, ptr::from_ref(s).cast_mut());
    !s.role.is_null() || !s.layer.is_null() || tree::is_subsurface(s) || locks()
}

pub(crate) unsafe extern "C" fn destroy(c: *mut Client, id: u32, _: *const Arg) -> i32 {
    unsafe {
        let surface = (*zp_object_get(c, id)).data as *mut Surface;
        if !(*surface).role.is_null() {
            let msg = c"role object still exists".as_ptr();
            return zp_post_error(c, id, DEFUNCT_ROLE_OBJECT, msg);
        }
        free(surface);
    }
    0
}

/// removes the surface from the list, and drops its buffers and callbacks.
pub(crate) unsafe fn free(surface: *mut Surface) {
    unsafe {
        let server = server_of((*surface).client);
        layer::surface_gone(server, surface);
        lock::surface_gone(server, surface);
        server.idle.surface_gone(surface);
        popup::forget(server, surface);
        constraints::forget_surface(server, surface);
        drag::forget_surface(server, surface);
        crate::dmabuf::forget_surface(server, surface);
        xdg::orphan(server, surface);
        server.with_shell(|shell, server| shell.forget(server, surface));
        server.with_seat(|seat, server| seat.forget_surface(server, surface));
        tree::surface_gone(surface);
        let mut s = Box::from_raw(surface);
        xdg::surface_gone(&s);
        viewport::surface_gone(&s);
        server.surfaces.retain(|&p| p != surface);
        server.core.dirty = 1;
        content::clear(server, &mut s);
        if !s.current.buffer.is_null() {
            zp_buffer_release(s.current.buffer);
        }
        if !s.cached.buffer.is_null() {
            zp_buffer_release(s.cached.buffer);
        }
        if !s.pending.buffer.is_null() {
            zp_buffer_unref(s.pending.buffer);
        }
        for state in [&s.current, &s.cached, &s.pending] {
            for &id in &state.frames[..state.n_frames as usize] {
                zp_object_remove(s.client, id);
            }
            region::release(state.input);
        }
    }
}
