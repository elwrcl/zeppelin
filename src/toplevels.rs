//! window lists: `ext_foreign_toplevel_list_v1` (names) and
//! `zwlr_foreign_toplevel_manager_v1` (state and requests).

use crate::abi::*;
use crate::asm::*;
use crate::output::Outputs;
use crate::proto::*;
use crate::screens::OutputId;
use crate::server::{Server, add_server_object, event, server_of};
use crate::view::{View, WindowAct, WindowInfo};
use std::ffi::CString;

struct Manager {
    client: *mut Client,
    id: u32,
    wlr: bool,
}

/// a window introduced to a client.
struct Handle {
    client: *mut Client,
    id: u32,
    /// which manager it belongs to.
    manager: u32,
    wlr: bool,
    /// the last state reported and its screen.
    sent: WindowInfo,
    output: Option<OutputId>,
}

#[derive(Default)]
pub struct Toplevels {
    managers: Vec<Manager>,
    handles: Vec<Handle>,
}

fn text(s: &str) -> CString {
    CString::new(s.replace('\0', "")).expect("no NUL left")
}

unsafe fn version(c: *mut Client, id: u32) -> u32 {
    unsafe { zp_object_get(c, id).as_ref().map_or(0, |o| o.version) }
}

impl Handle {
    fn send(&self, ev: (u16, &std::ffi::CStr), args: &[Arg]) {
        unsafe { event(self.client, self.id, ev, args) };
    }

    fn names(&self, w: &WindowInfo, all: bool) {
        use ev::ext_foreign_toplevel_handle_v1 as ext;
        use ev::zwlr_foreign_toplevel_handle_v1 as wlr;
        let (title_ev, app_ev) = match self.wlr {
            true => (wlr::TITLE, wlr::APP_ID),
            false => (ext::TITLE, ext::APP_ID),
        };
        if all || w.title != self.sent.title {
            self.send(title_ev, &[text(&w.title).as_c_str().into()]);
        }
        if all || w.app_id != self.sent.app_id {
            self.send(app_ev, &[text(&w.app_id).as_c_str().into()]);
        }
    }

    fn state(&self, w: &WindowInfo) {
        const MAXIMIZED: u32 = 0;
        const ACTIVATED: u32 = 2;
        const FULLSCREEN: u32 = 3;
        let fullscreen = w.fullscreen && unsafe { version(self.client, self.id) } >= 2;
        let states = [
            (w.maximized, MAXIMIZED),
            (w.focused, ACTIVATED),
            (fullscreen, FULLSCREEN),
        ];
        let states: Vec<u32> = states.iter().filter(|s| s.0).map(|s| s.1).collect();
        let bytes = Arg {
            v: states.as_ptr() as u64,
            len: states.len() as u64 * 4,
        };
        self.send(ev::zwlr_foreign_toplevel_handle_v1::STATE, &[bytes]);
    }

    /// the window entered or left a screen.
    fn on(&self, output: Option<OutputId>, outputs: &Outputs, enters: bool) {
        use ev::zwlr_foreign_toplevel_handle_v1::{OUTPUT_ENTER, OUTPUT_LEAVE};
        let ev = if enters { OUTPUT_ENTER } else { OUTPUT_LEAVE };
        for id in output.iter().flat_map(|&o| outputs.of(self.client, o)) {
            self.send(ev, &[id.into()]);
        }
    }

    fn done(&self) {
        let ev = match self.wlr {
            true => ev::zwlr_foreign_toplevel_handle_v1::DONE,
            false => ev::ext_foreign_toplevel_handle_v1::DONE,
        };
        self.send(ev, &[]);
    }
}

impl Toplevels {
    pub(crate) fn is_idle(&self) -> bool {
        self.managers.is_empty() && self.handles.is_empty()
    }

    pub(crate) fn forget_client(&mut self, c: *mut Client) {
        self.managers.retain(|m| m.client != c);
        self.handles.retain(|h| h.client != c);
    }

    fn introduce(
        &mut self,
        m: (*mut Client, u32, bool),
        w: &WindowInfo,
        view: &View,
        outputs: &Outputs,
    ) {
        let (client, manager, wlr) = m;
        let (iface, ev) = match wlr {
            true => (
                &ZWLR_FOREIGN_TOPLEVEL_HANDLE_V1,
                ev::zwlr_foreign_toplevel_manager_v1::TOPLEVEL,
            ),
            false => (
                &EXT_FOREIGN_TOPLEVEL_HANDLE_V1,
                ev::ext_foreign_toplevel_list_v1::TOPLEVEL,
            ),
        };
        unsafe {
            let v = version(client, manager);
            let Some(id) = add_server_object(client, iface, v, w.id) else {
                return;
            };
            event(client, manager, ev, &[id.into()]);
            let h = Handle {
                client,
                id,
                manager,
                wlr,
                sent: w.clone(),
                output: view.output_of(w),
            };
            if !wlr {
                let ev = ev::ext_foreign_toplevel_handle_v1::IDENTIFIER;
                h.send(ev, &[text(&w.id.to_string()).as_c_str().into()]);
            }
            h.names(w, true);
            if wlr {
                h.on(view.output_of(w), outputs, true);
                h.state(w);
                self.parent(&h, w);
            }
            h.done();
            self.handles.push(h);
        }
    }

    fn parent(&self, h: &Handle, w: &WindowInfo) {
        if unsafe { version(h.client, h.id) } < 3 {
            return;
        }
        let mine = |p: &&Handle| (p.client, p.manager) == (h.client, h.manager);
        let parent = self.handles.iter().filter(mine);
        let parent = parent.into_iter().find(|p| Some(p.sent.id) == w.parent);
        let id = parent.map_or(0, |p| p.id);
        h.send(ev::zwlr_foreign_toplevel_handle_v1::PARENT, &[id.into()]);
    }

    /// compares with the reported states, sends only the changed ones.
    pub(crate) fn update(&mut self, view: &View, outputs: &Outputs) {
        self.handles.retain(|h| {
            let alive = view.window(h.sent.id).is_some();
            if !alive {
                let ev = match h.wlr {
                    true => ev::zwlr_foreign_toplevel_handle_v1::CLOSED,
                    false => ev::ext_foreign_toplevel_handle_v1::CLOSED,
                };
                h.send(ev, &[]);
            }
            alive
        });
        for i in 0..self.handles.len() {
            let h = &self.handles[i];
            let w = view.window(h.sent.id).expect("closed ones are gone");
            let state = |w: &WindowInfo| (w.maximized, w.focused, w.fullscreen);
            let named = (&w.title, &w.app_id) != (&h.sent.title, &h.sent.app_id);
            let changed = h.wlr && state(w) != state(&h.sent);
            let family = h.wlr && w.parent != h.sent.parent;
            h.names(w, false);
            if changed {
                h.state(w);
            }
            if family {
                self.parent(h, w);
            }
            let output = view.output_of(w);
            let moved = h.wlr && output != h.output;
            if moved {
                h.on(h.output, outputs, false);
                h.on(output, outputs, true);
            }
            if named || changed || family || moved {
                h.done();
            }
            (self.handles[i].sent, self.handles[i].output) = (w.clone(), output);
        }
        let managers = self.managers.iter().map(|m| (m.client, m.id, m.wlr));
        for m in managers.collect::<Vec<_>>() {
            for w in &view.windows {
                let known = |h: &Handle| (h.client, h.manager, h.sent.id) == (m.0, m.1, w.id);
                if !self.handles.iter().any(known) {
                    self.introduce(m, w, view, outputs);
                }
            }
        }
    }

    /// the client bound the screen after the windows.
    pub(crate) fn output_bound(&self, c: *mut Client, output: u32, on: OutputId) {
        let mine = |h: &&Handle| h.client == c && h.wlr && h.output == Some(on);
        for h in self.handles.iter().filter(mine) {
            let ev = ev::zwlr_foreign_toplevel_handle_v1::OUTPUT_ENTER;
            h.send(ev, &[output.into()]);
            h.done();
        }
    }
}

unsafe fn bind(c: *mut Client, id: u32, wlr: bool) {
    let server = unsafe { server_of(c) };
    let view = server.published();
    let m = Manager { client: c, id, wlr };
    server.toplevels_out.managers.push(m);
    for w in &view.windows {
        let out = &mut server.toplevels_out;
        out.introduce((c, id, wlr), w, &view, &server.outputs);
    }
}

pub(crate) unsafe fn bind_ext(c: *mut Client, id: u32) {
    unsafe { bind(c, id, false) }
}

pub(crate) unsafe fn bind_wlr(c: *mut Client, id: u32) {
    unsafe { bind(c, id, true) }
}

fn drop_manager(server: &mut Server, c: *mut Client, id: u32) {
    let all = &mut server.toplevels_out.managers;
    all.retain(|m| (m.client, m.id) != (c, id));
}

pub(crate) unsafe extern "C" fn stop_ext(c: *mut Client, id: u32, _: *const Arg) -> i32 {
    unsafe {
        drop_manager(server_of(c), c, id);
        event(c, id, ev::ext_foreign_toplevel_list_v1::FINISHED, &[]);
    }
    0
}

/// the wlr manager's object ends with `finished`.
pub(crate) unsafe extern "C" fn stop_wlr(c: *mut Client, id: u32, _: *const Arg) -> i32 {
    unsafe {
        drop_manager(server_of(c), c, id);
        event(c, id, ev::zwlr_foreign_toplevel_manager_v1::FINISHED, &[]);
        zp_object_remove(c, id);
    }
    0
}

pub(crate) unsafe extern "C" fn list_destroy(c: *mut Client, id: u32, _: *const Arg) -> i32 {
    drop_manager(unsafe { server_of(c) }, c, id);
    0
}

pub(crate) unsafe extern "C" fn handle_destroy(c: *mut Client, id: u32, _: *const Arg) -> i32 {
    let out = unsafe { &mut server_of(c).toplevels_out };
    out.handles.retain(|h| (h.client, h.id) != (c, id));
    0
}

/// if the window has closed, the request does nothing.
unsafe fn act(c: *mut Client, id: u32, act: WindowAct) -> i32 {
    unsafe {
        let window = (*zp_object_get(c, id)).data;
        server_of(c).act_on(window, act);
    }
    0
}

macro_rules! requests {
    ($($name:ident => $act:expr),*) => {$(
        pub(crate) unsafe extern "C" fn $name(c: *mut Client, id: u32, _: *const Arg) -> i32 {
            unsafe { act(c, id, $act) }
        }
    )*};
}

requests! {
    activate => WindowAct::Activate,
    close => WindowAct::Close,
    set_fullscreen => WindowAct::Fullscreen(true),
    unset_fullscreen => WindowAct::Fullscreen(false),
    set_maximized => WindowAct::Maximize(true),
    unset_maximized => WindowAct::Maximize(false)
}
