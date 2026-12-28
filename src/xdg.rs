//! xdg-shell: surface roles and the configure handshake. popup rules are in `popup`.

use crate::abi::*;
use crate::asm::*;
use crate::popup::{self, Popup};
use crate::proto::*;
use crate::screens::OutputId;
use crate::server::{Server, add_object, event, server_of};
use crate::surface;
use std::ffi::{CStr, c_char};
use std::ptr;

mod wm_base_error {
    pub const ROLE: u32 = 0;
    pub const DEFUNCT_SURFACES: u32 = 1;
    pub const INVALID_POPUP_PARENT: u32 = 3;
    pub const INVALID_SURFACE_STATE: u32 = 4;
}

mod surface_error {
    pub const NOT_CONSTRUCTED: u32 = 1;
    pub const ALREADY_CONSTRUCTED: u32 = 2;
    pub const UNCONFIGURED_BUFFER: u32 = 3;
    pub const INVALID_SERIAL: u32 = 4;
    pub const DEFUNCT_ROLE_OBJECT: u32 = 6;
}

pub struct Toplevel {
    pub surface: *mut Surface,
    /// `xdg_toplevel` id.
    pub id: u32,
    pub title: String,
    pub app_id: String,
    /// the least and most size the client allows (width, height); 0 is unlimited.
    min: [f64; 2],
    max: [f64; 2],
    /// the window this dialog belongs to; null if none.
    parent: *mut Surface,
    requests: Vec<Request>,
    /// Son yollanan configure.
    sent: Option<Want>,
}

/// the client's request for placement.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Request {
    /// on that screen, if the client asked for it.
    Fullscreen(Option<OutputId>),
    Maximize,
    LeaveFullscreen,
    Unmaximize,
}

impl Toplevel {
    fn wants_fullscreen(&self) -> Option<Option<OutputId>> {
        let last = self.requests.iter().rev().find_map(|r| match r {
            Request::Fullscreen(output) => Some(Some(*output)),
            Request::LeaveFullscreen => Some(None),
            _ => None,
        });
        last.flatten()
    }
}

/// the state the window is asked to take.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Want {
    /// 0: the client picks the size.
    pub width: i32,
    pub height: i32,
    pub activated: bool,
    pub maximized: bool,
    pub fullscreen: bool,
}

/// `xdg_toplevel.state` values.
mod state {
    pub const MAXIMIZED: u32 = 1;
    pub const FULLSCREEN: u32 = 2;
    pub const ACTIVATED: u32 = 4;
    /// all four edges; since version 2.
    pub const TILED: [u32; 4] = [5, 6, 7, 8];
}

enum Role {
    None,
    Toplevel(Toplevel),
    Popup(Popup),
}

/// `Surface::role` and the data field of the xdg objects point here.
struct XdgSurface {
    id: u32,
    client: *mut Client,
    /// null if the surface went first when the client died.
    surface: *mut Surface,
    role: Role,
    /// the reply to the first commit was sent.
    configured: bool,
    acked: bool,
    /// configure serials sent but not yet acknowledged.
    serials: Vec<u32>,
    /// the last serial sent before hiding; its acknowledgement may be on its way.
    stale: Option<u32>,
    /// the geometry that takes effect with the next commit.
    geometry: Option<[i32; 4]>,
}

unsafe fn xdg_of<'a>(c: *mut Client, id: u32) -> &'a mut XdgSurface {
    unsafe { &mut *((*zp_object_get(c, id)).data as *mut XdgSurface) }
}

unsafe fn error(c: *mut Client, id: u32, code: u32, msg: &CStr) -> i32 {
    unsafe { zp_post_error(c, id, code, msg.as_ptr()) }
}

/// returns the surface's toplevel role, if it has one.
pub(crate) unsafe fn toplevel_of(s: &Surface) -> Option<&Toplevel> {
    let xdg = unsafe { s.role.cast::<XdgSurface>().as_ref() }?;
    match &xdg.role {
        Role::Toplevel(t) => Some(t),
        _ => None,
    }
}

/// returns the surface's popup role, if it has one.
pub(crate) unsafe fn popup_of<'a>(s: *mut Surface) -> Option<&'a mut Popup> {
    let xdg = unsafe { s.as_ref()?.role.cast::<XdgSurface>().as_mut() }?;
    match &mut xdg.role {
        Role::Popup(p) => Some(p),
        _ => None,
    }
}

/// called when the surface is released.
pub(crate) unsafe fn surface_gone(s: &Surface) {
    if let Some(xdg) = unsafe { s.role.cast::<XdgSurface>().as_mut() } {
        xdg.surface = ptr::null_mut();
    }
}

/// drops the data of the `xdg_surface` object.
pub(crate) unsafe fn free(data: u64) {
    unsafe {
        let xdg = Box::from_raw(data as *mut XdgSurface);
        if let Some(s) = xdg.surface.as_mut() {
            s.role = ptr::null_mut();
            s.commit_hook = None;
        }
    }
}

impl XdgSurface {
    fn reset(&mut self) {
        self.configured = false;
        self.acked = false;
        self.stale = self.serials.pop().or(self.stale);
        self.serials.clear();
        if let Role::Popup(p) = &mut self.role {
            p.reset();
        }
    }

    unsafe fn configure(&mut self, want: Want) {
        let Role::Toplevel(top) = &mut self.role else {
            return;
        };
        top.sent = Some(want);
        unsafe {
            let version = zp_object_get(self.client, top.id)
                .as_ref()
                .map_or(1, |o| o.version);
            let mut states = Vec::new();
            for (on, state) in [
                (want.maximized, state::MAXIMIZED),
                (want.fullscreen, state::FULLSCREEN),
                (want.activated, state::ACTIVATED),
            ] {
                states.extend(on.then_some(state));
            }
            if version >= 2 && want.width > 0 {
                states.extend(state::TILED);
            }
            let bytes = Arg {
                v: states.as_ptr() as u64,
                len: states.len() as u64 * 4,
            };
            let args = [want.width.into(), want.height.into(), bytes];
            event(self.client, top.id, ev::xdg_toplevel::CONFIGURE, &args);
            self.finish_configure();
        }
        self.configured = true;
    }

    /// gathers the role's events into one configure; returns its serial.
    unsafe fn finish_configure(&mut self) -> u32 {
        unsafe {
            let serial = server_of(self.client).next_serial();
            let args = [serial.into()];
            event(self.client, self.id, ev::xdg_surface::CONFIGURE, &args);
            self.serials.push(serial);
            serial
        }
    }
}

/// the window should reach this state. the same request is not sent again; no reply is waited for.
pub(crate) unsafe fn request(s: &mut Surface, want: Want) {
    if let Some(xdg) = unsafe { s.role.cast::<XdgSurface>().as_mut() }
        && xdg.configured
        && let Role::Toplevel(top) = &xdg.role
        && top.sent != Some(want)
    {
        unsafe { xdg.configure(want) };
    }
}

/// takes the accumulated requests and the width limits.
pub(crate) unsafe fn take_requests(s: &mut Surface) -> (Vec<Request>, f64, f64) {
    match unsafe { s.role.cast::<XdgSurface>().as_mut() }.map(|x| &mut x.role) {
        Some(Role::Toplevel(t)) => (std::mem::take(&mut t.requests), t.min[0], t.max[0]),
        _ => (Vec::new(), 0.0, 0.0),
    }
}

/// should it open in the floating layer instead of a column? dialogs and those whose size doesn't change.
pub(crate) fn floats(s: &Surface) -> bool {
    unsafe { toplevel_of(s) }.is_some_and(|t| {
        let fixed = t.min[1] > 0.0 && t.min[1] == t.max[1];
        (fixed || !t.parent.is_null()) && t.wants_fullscreen().is_none()
    })
}

/// an unhandled fullscreen request and its screen.
pub(crate) fn wants_fullscreen(s: &Surface) -> Option<Option<OutputId>> {
    unsafe { toplevel_of(s) }?.wants_fullscreen()
}

/// the window this belongs to; null if none.
pub(crate) fn parent_of(s: &Surface) -> *mut Surface {
    unsafe { toplevel_of(s) }.map_or(ptr::null_mut(), |t| t.parent)
}

/// the window's (shadow-less) size from its committed content.
pub(crate) fn window_size(s: &Surface) -> (f64, f64) {
    let mut whole = [0; 2];
    unsafe { zp_view_size(&s.current, s.width, s.height, &mut whole) };
    let size = |i: usize| match s.geometry[2] {
        0 => whole[i],
        _ => s.geometry[i + 2].min(whole[i]),
    };
    (size(0) as f64, size(1) as f64)
}

/// the window is dying: its children move to its parent.
pub(crate) fn orphan(server: &mut Server, gone: *mut Surface) {
    let heir = parent_of(unsafe { &*gone });
    for &s in server.surfaces() {
        if let Some(XdgSurface {
            role: Role::Toplevel(t),
            ..
        }) = unsafe { (*s).role.cast::<XdgSurface>().as_mut() }
            && t.parent == gone
        {
            t.parent = heir;
        }
    }
}

/// asks the window to close.
pub(crate) unsafe fn close(s: &Surface) {
    if let Some(top) = unsafe { toplevel_of(s) } {
        unsafe { event(s.client, top.id, ev::xdg_toplevel::CLOSE, &[]) };
    }
}

unsafe extern "C" fn on_commit(surface: *mut Surface) -> i32 {
    unsafe {
        let s = &*surface;
        let xdg = &mut *s.role.cast::<XdgSurface>();
        let c = xdg.client;
        let attached = s.pending.attached != 0;
        let has_buffer = attached && !s.pending.buffer.is_null();
        if let Some(g) = xdg.geometry.take() {
            (*surface).geometry = g;
        }
        if let Role::Popup(p) = &mut xdg.role {
            p.commit();
        }
        if matches!(xdg.role, Role::None) {
            return error(c, xdg.id, surface_error::NOT_CONSTRUCTED, c"no role object");
        }
        if has_buffer && !xdg.acked {
            let code = surface_error::UNCONFIGURED_BUFFER;
            return error(c, xdg.id, code, c"buffer before ack_configure");
        }
        if attached && !has_buffer && s.mapped != 0 {
            xdg.reset(); // to appear again it asks for a configure from the start
        } else if !xdg.configured {
            if let Role::Popup(_) = xdg.role {
                if popup::is_orphan(surface) {
                    let (base, msg) = (wm_base(c), c"popup has no parent");
                    return error(c, base, wm_base_error::INVALID_POPUP_PARENT, msg);
                }
                popup::configure(server_of(c), surface, None, true);
            } else {
                let shell = server_of(c).shell.as_ref();
                let want = shell.map(|shell| shell.opening_want(surface));
                xdg.configure(want.unwrap_or_default());
            }
        }
    }
    0
}

pub(crate) unsafe extern "C" fn wm_base_destroy(c: *mut Client, id: u32, _: *const Arg) -> i32 {
    unsafe {
        let mut surfaces = server_of(c).surfaces.iter().map(|&s| &*s);
        if surfaces.any(|s| s.client == c && !s.role.is_null()) {
            return error(
                c,
                id,
                wm_base_error::DEFUNCT_SURFACES,
                c"xdg surfaces still exist",
            );
        }
    }
    0
}

pub(crate) unsafe extern "C" fn get_xdg_surface(c: *mut Client, id: u32, args: *const Arg) -> i32 {
    unsafe {
        let args = &*args.cast::<[Arg; 2]>();
        let new_id = args[0].v as u32;
        let surface = args[1].len as *mut Surface;
        let s = &mut *surface;
        if surface::has_role(s) {
            return error(c, id, wm_base_error::ROLE, c"surface already has a role");
        }
        if s.mapped != 0 || !s.pending.buffer.is_null() {
            let code = wm_base_error::INVALID_SURFACE_STATE;
            return error(c, id, code, c"surface already has a buffer");
        }
        let xdg = Box::into_raw(Box::new(XdgSurface {
            id: new_id,
            client: c,
            surface,
            role: Role::None,
            configured: false,
            acked: false,
            serials: Vec::new(),
            stale: None,
            geometry: None,
        }));
        s.role = xdg.cast();
        s.commit_hook = Some(on_commit);
        if let Err(e) = add_object(
            c,
            new_id,
            &XDG_SURFACE,
            (*zp_object_get(c, id)).version,
            xdg as u64,
        ) {
            free(xdg as u64);
            return e;
        }
    }
    0
}

pub(crate) unsafe extern "C" fn surface_destroy(c: *mut Client, id: u32, _: *const Arg) -> i32 {
    unsafe {
        let xdg = xdg_of(c, id);
        if !matches!(xdg.role, Role::None) {
            let code = surface_error::DEFUNCT_ROLE_OBJECT;
            return error(c, id, code, c"role object still exists");
        }
        free(ptr::from_mut(xdg) as u64);
    }
    0
}

/// puts the role object in the table; an error if the `xdg_surface` already has a role.
unsafe fn add_role(c: *mut Client, id: u32, new_id: u32, iface: &'static IfaceDesc) -> i32 {
    unsafe {
        let xdg = xdg_of(c, id);
        if !matches!(xdg.role, Role::None) {
            let code = surface_error::ALREADY_CONSTRUCTED;
            return error(c, id, code, c"xdg_surface already has a role");
        }
        match add_object(
            c,
            new_id,
            iface,
            (*zp_object_get(c, id)).version,
            ptr::from_mut(xdg) as u64,
        ) {
            Ok(()) => 0,
            Err(e) => e,
        }
    }
}

pub(crate) unsafe extern "C" fn get_toplevel(c: *mut Client, id: u32, args: *const Arg) -> i32 {
    unsafe {
        let new_id = (*args).v as u32;
        let result = add_role(c, id, new_id, &XDG_TOPLEVEL);
        if result == 0 {
            let xdg = xdg_of(c, id);
            xdg.role = Role::Toplevel(Toplevel {
                surface: xdg.surface,
                id: new_id,
                title: String::new(),
                app_id: String::new(),
                min: [0.0; 2],
                max: [0.0; 2],
                parent: ptr::null_mut(),
                requests: Vec::new(),
                sent: None,
            });
        }
        result
    }
}

/// gives the `xdg_surface` a popup role; returns its surface.
pub(crate) unsafe fn add_popup(
    c: *mut Client,
    id: u32,
    new_id: u32,
    popup: Popup,
) -> Result<*mut Surface, i32> {
    unsafe {
        match add_role(c, id, new_id, &XDG_POPUP) {
            0 => {
                let xdg = xdg_of(c, id);
                xdg.role = Role::Popup(popup);
                Ok(xdg.surface)
            }
            e => Err(e),
        }
    }
}

/// the object that receives `xdg_wm_base` errors.
pub(crate) unsafe fn wm_base(c: *mut Client) -> u32 {
    let is = |id: &u32| unsafe {
        zp_object_get(c, *id)
            .as_ref()
            .is_some_and(|o| ptr::eq(o.iface, &XDG_WM_BASE))
    };
    (1..=unsafe { (*c).max_id }).find(is).unwrap_or(1)
}

/// the surface of an `xdg_surface` argument; `None` for a null argument or a dead surface.
pub(crate) unsafe fn surface_of_object(arg: &Arg) -> Option<*mut Surface> {
    let xdg = unsafe { (arg.len as *const XdgSurface).as_ref() }?;
    (!xdg.surface.is_null() && !matches!(xdg.role, Role::None)).then_some(xdg.surface)
}

/// the surface of an `xdg_toplevel` or `xdg_popup` object; null if dead.
pub(crate) unsafe fn surface_of_role(c: *mut Client, id: u32) -> *mut Surface {
    unsafe { xdg_of(c, id).surface }
}

/// sends `xdg_surface.configure` and returns its serial.
pub(crate) unsafe fn send_serial(s: *mut Surface) -> u32 {
    unsafe {
        let xdg = &mut *(*s).role.cast::<XdgSurface>();
        xdg.configured = true;
        xdg.finish_configure()
    }
}

/// `xdg_toplevel.destroy` and `xdg_popup.destroy`.
pub(crate) unsafe extern "C" fn role_destroy(c: *mut Client, id: u32, _: *const Arg) -> i32 {
    unsafe {
        let xdg = xdg_of(c, id);
        if !xdg.surface.is_null() {
            popup::forget(server_of(c), xdg.surface);
            orphan(server_of(c), xdg.surface);
            // keyboard goes back to the menu or window right below at once.
            server_of(c).with_seat(|seat, server| seat.refresh_keyboard(server));
        }
        xdg.role = Role::None;
        xdg.reset();
        server_of(c).core.dirty = 1;
    }
    0
}

pub(crate) unsafe extern "C" fn ack_configure(c: *mut Client, id: u32, args: *const Arg) -> i32 {
    unsafe {
        let xdg = xdg_of(c, id);
        let serial = (*args).v as u32;
        let Some(at) = xdg.serials.iter().position(|&s| s == serial) else {
            // a late acknowledgement of a configure from before hiding means nothing.
            if xdg
                .stale
                .is_some_and(|last| last.wrapping_sub(serial) < 1 << 31)
            {
                return 0;
            }
            return error(
                c,
                id,
                surface_error::INVALID_SERIAL,
                c"unknown configure serial",
            );
        };
        xdg.serials.drain(..=at);
        if let Role::Popup(p) = &mut xdg.role {
            p.ack(serial);
        }
        xdg.acked = true;
    }
    0
}

unsafe fn set_text(
    c: *mut Client,
    id: u32,
    args: *const Arg,
    field: fn(&mut Toplevel) -> &mut String,
) {
    unsafe {
        if let Role::Toplevel(top) = &mut xdg_of(c, id).role {
            let text = CStr::from_ptr((*args).v as *const c_char);
            *field(top) = text.to_string_lossy().into_owned();
        }
    }
}

pub(crate) unsafe extern "C" fn set_title(c: *mut Client, id: u32, args: *const Arg) -> i32 {
    unsafe { set_text(c, id, args, |t| &mut t.title) };
    0
}

pub(crate) unsafe extern "C" fn set_app_id(c: *mut Client, id: u32, args: *const Arg) -> i32 {
    unsafe { set_text(c, id, args, |t| &mut t.app_id) };
    0
}

pub(crate) unsafe extern "C" fn set_parent(c: *mut Client, id: u32, args: *const Arg) -> i32 {
    unsafe {
        let parent = ((*args).len as *const XdgSurface).as_ref();
        let parent = parent.map_or(ptr::null_mut(), |x| x.surface);
        let xdg = xdg_of(c, id);
        let mut above = parent;
        while let Some(s) = above.as_ref() {
            if above == xdg.surface {
                const INVALID_PARENT: u32 = 1;
                return error(c, id, INVALID_PARENT, c"window would be its own ancestor");
            }
            above = parent_of(s);
        }
        if let Role::Toplevel(top) = &mut xdg.role {
            top.parent = parent;
        }
    }
    0
}

/// `xdg_toplevel.move`: dragging from the title bar.
pub(crate) unsafe extern "C" fn start_move(c: *mut Client, id: u32, args: *const Arg) -> i32 {
    unsafe {
        let (surface, serial) = (surface_of_role(c, id), (*args.add(1)).v as u32);
        server_of(c).with_seat(|seat, server| seat.start_move(server, surface, serial));
    }
    0
}

/// enlarge and fullscreen requests. even if the state doesn't change, the protocol expects a configure.
unsafe fn state_request(c: *mut Client, id: u32, request: Request) -> i32 {
    unsafe {
        let xdg = xdg_of(c, id);
        let Role::Toplevel(top) = &mut xdg.role else {
            return 0;
        };
        top.requests.push(request);
        if xdg.configured {
            let want = top.sent.unwrap_or_default();
            xdg.configure(want);
        }
        server_of(c).core.dirty = 1;
    }
    0
}

pub(crate) unsafe extern "C" fn set_fullscreen(c: *mut Client, id: u32, args: *const Arg) -> i32 {
    unsafe {
        let asked = (*args).len as u32;
        let output = (asked != 0).then_some(OutputId(asked));
        state_request(c, id, Request::Fullscreen(output))
    }
}

pub(crate) unsafe extern "C" fn set_maximized(c: *mut Client, id: u32, _: *const Arg) -> i32 {
    unsafe { state_request(c, id, Request::Maximize) }
}

pub(crate) unsafe extern "C" fn unset_fullscreen(c: *mut Client, id: u32, _: *const Arg) -> i32 {
    unsafe { state_request(c, id, Request::LeaveFullscreen) }
}

pub(crate) unsafe extern "C" fn unset_maximized(c: *mut Client, id: u32, _: *const Arg) -> i32 {
    unsafe { state_request(c, id, Request::Unmaximize) }
}

unsafe fn set_limit(
    c: *mut Client,
    id: u32,
    args: *const Arg,
    field: fn(&mut Toplevel) -> &mut [f64; 2],
) -> i32 {
    unsafe {
        // the protocol treats a negative value as an error; but the tooltips of X11 programs arrive unchecked,
        // and the error would close all X11 apps. negative means no limit.
        let [w, h] = [0, 1].map(|i| ((*args.add(i)).v as i32).max(0));
        if let Role::Toplevel(top) = &mut xdg_of(c, id).role {
            *field(top) = [w as f64, h as f64];
        }
    }
    0
}

pub(crate) unsafe extern "C" fn set_min_size(c: *mut Client, id: u32, args: *const Arg) -> i32 {
    unsafe { set_limit(c, id, args, |t| &mut t.min) }
}

pub(crate) unsafe extern "C" fn set_max_size(c: *mut Client, id: u32, args: *const Arg) -> i32 {
    unsafe { set_limit(c, id, args, |t| &mut t.max) }
}

pub(crate) unsafe extern "C" fn set_window_geometry(
    c: *mut Client,
    id: u32,
    args: *const Arg,
) -> i32 {
    unsafe {
        let g = [0, 1, 2, 3].map(|i| (*args.add(i)).v as i32);
        if g[2] <= 0 || g[3] <= 0 {
            const INVALID_SIZE: u32 = 5;
            return error(c, id, INVALID_SIZE, c"empty window geometry");
        }
        xdg_of(c, id).geometry = Some(g);
    }
    0
}
