//! `wl_output` and `zxdg_output_manager_v1`: introduces the screens to clients. each screen has
//! its own global; it is announced when a screen is plugged in and removed when it is unplugged.

use crate::abi::*;
use crate::asm::*;
use crate::backend::OutputInfo;
use crate::proto::*;
use crate::screens::{OutputId, Screen};
use crate::server::{Server, add_object, event, server_of};
use std::ffi::{CStr, CString};

/// the name of `wl_output` in `GLOBALS`; the first screen's.
const FIRST_NAME: u32 = 8;
/// the next screens' names start here.
const NAMES: u32 = 1000;

/// the screen's name in the registry.
fn global_name(id: OutputId) -> u32 {
    match id.0 {
        1 => FIRST_NAME,
        n => NAMES + n,
    }
}

/// the screen with this registry name.
pub(crate) fn named(name: u32) -> Option<OutputId> {
    match name {
        FIRST_NAME => Some(OutputId(1)),
        n if n > NAMES + 1 => Some(OutputId(n - NAMES)),
        _ => None,
    }
}

/// a client's object bound to a screen.
#[derive(Clone, Copy, PartialEq)]
struct Bound {
    client: *mut Client,
    id: u32,
    output: OutputId,
}

/// a screen as described to the clients.
#[derive(Clone, PartialEq)]
struct Told {
    id: OutputId,
    info: OutputInfo,
    at: (i32, i32),
}

#[derive(Default)]
pub struct Outputs {
    registries: Vec<(*mut Client, u32)>,
    /// `wl_output` objects. those whose screen left are not kept in the list: they get no events.
    outputs: Vec<Bound>,
    /// `zxdg_output_v1` nesneleri.
    logical: Vec<Bound>,
    told: Vec<Told>,
    /// the largest number so far; smaller ones existed once.
    last: u32,
}

impl Outputs {
    pub(crate) fn forget_client(&mut self, c: *mut Client) {
        self.registries.retain(|r| r.0 != c);
        self.outputs.retain(|o| o.client != c);
        self.logical.retain(|o| o.client != c);
    }

    /// the `wl_output` objects the client bound to this screen.
    pub(crate) fn of(&self, c: *mut Client, output: OutputId) -> Vec<u32> {
        let mine = |o: &&Bound| o.client == c && o.output == output;
        self.outputs.iter().filter(mine).map(|o| o.id).collect()
    }

    /// announces the screens bound to a new registry; later ones are reported to it too.
    pub(crate) unsafe fn announce(&mut self, c: *mut Client, registry: u32) {
        self.registries.push((c, registry));
        for t in &self.told {
            unsafe { advertise(c, registry, t.id) };
        }
    }

    /// is this name, even if gone, a screen's name?
    pub(crate) fn existed(&self, id: OutputId) -> bool {
        (1..=self.last).contains(&id.0)
    }

    /// the surface entered this screen.
    pub(crate) fn enter(&self, s: &mut Surface, output: OutputId) {
        if s.output == output.0 {
            return;
        }
        self.notify(s, ev::wl_surface::LEAVE);
        s.output = output.0;
        self.notify(s, ev::wl_surface::ENTER);
    }

    fn notify(&self, s: &Surface, ev: (u16, &CStr)) {
        for output in self.of(s.client, OutputId(s.output)) {
            unsafe { event(s.client, s.id, ev, &[output.into()]) };
        }
    }

    /// the new state of the bound screens; sends the change to everyone.
    pub(crate) fn update(&mut self, screens: &[Screen], surfaces: &[*mut Surface]) {
        let new: Vec<Told> = screens
            .iter()
            .map(|s| Told {
                id: s.id,
                info: s.info.clone(),
                at: s.at,
            })
            .collect();
        for old in std::mem::take(&mut self.told) {
            let Some(now) = new.iter().find(|t| t.id == old.id) else {
                for &s in surfaces {
                    let s = unsafe { &mut *s };
                    if s.output == old.id.0 {
                        self.notify(s, ev::wl_surface::LEAVE);
                        s.output = 0;
                    }
                }
                for &(c, id) in &self.registries {
                    let args = [global_name(old.id).into()];
                    unsafe { event(c, id, ev::wl_registry::GLOBAL_REMOVE, &args) };
                }
                self.outputs.retain(|o| o.output != old.id);
                self.logical.retain(|o| o.output != old.id);
                continue;
            };
            if *now == old {
                continue;
            }
            let moved = now.at != old.at;
            // the mode goes before the logical size: xwayland-satellite passes on the size from the last mode
            // it saw instead of the logical one, and Xwayland would stay one change behind.
            for o in self.outputs.iter().filter(|o| o.output == old.id) {
                unsafe {
                    if moved {
                        describe_geometry(o.client, o.id, now);
                    }
                    describe_mode(o.client, o.id, now);
                }
            }
            for o in self.logical.iter().filter(|o| o.output == old.id) {
                unsafe {
                    if moved {
                        describe_position(o.client, o.id, now);
                    }
                    describe_logical(o.client, o.id, now);
                }
            }
            for o in self.outputs.iter().filter(|o| o.output == old.id) {
                unsafe { described(o.client, o.id) };
            }
        }
        for t in new.iter().filter(|t| t.id.0 > self.last) {
            for &(c, id) in &self.registries {
                unsafe { advertise(c, id, t.id) };
            }
        }
        self.last = new.iter().map(|t| t.id.0).fold(self.last, u32::max);
        self.told = new;
    }
}

unsafe fn advertise(c: *mut Client, registry: u32, output: OutputId) {
    unsafe {
        let iface = CStr::from_ptr(WL_OUTPUT.name);
        let args = [global_name(output).into(), iface.into(), 4u32.into()];
        event(c, registry, ev::wl_registry::GLOBAL, &args);
    }
}

/// the screen's definition in niri's format, see `ipc`.
pub(crate) fn describe(s: &Screen) -> serde_json::Value {
    let (info, (w, h)) = (&s.info, s.size());
    let mm = Some(info.mm).filter(|&mm| mm != (0, 0));
    let modes: Vec<_> = (info.modes.iter().enumerate())
        .map(|(i, m)| {
            serde_json::json!({
                "width": m.width,
                "height": m.height,
                "refresh_rate": m.mhz,
                "is_preferred": i == 0,
            })
        })
        .collect();
    serde_json::json!({
        "name": info.name,
        "make": info.make,
        "model": info.model,
        "serial": info.serial,
        "physical_size": mm.map(|(w, h)| [w, h]),
        "modes": modes,
        "current_mode": info.modes.iter().position(|m| *m == info.mode),
        "is_custom_mode": false,
        "vrr_supported": false,
        "vrr_enabled": false,
        "logical": {
            "x": s.at.0,
            "y": s.at.1,
            "width": w,
            "height": h,
            "scale": 1.0,
            "transform": "Normal",
        },
    })
}

unsafe fn version(c: *mut Client, id: u32) -> u32 {
    unsafe { zp_object_get(c, id).as_ref().map_or(0, |o| o.version) }
}

fn text(s: &str) -> CString {
    CString::new(s.replace('\0', "")).expect("no NUL left")
}

fn description(t: &Told) -> CString {
    text(&format!(
        "{} {} ({})",
        t.info.make, t.info.model, t.info.name
    ))
}

unsafe fn describe_geometry(c: *mut Client, id: u32, t: &Told) {
    let (make, model) = (text(&t.info.make), text(&t.info.model));
    let args = [
        t.at.0.into(),
        t.at.1.into(),
        t.info.mm.0.into(),
        t.info.mm.1.into(),
        0i32.into(),
        make.as_c_str().into(),
        model.as_c_str().into(),
        0i32.into(),
    ];
    unsafe { event(c, id, ev::wl_output::GEOMETRY, &args) };
}

unsafe fn describe_mode(c: *mut Client, id: u32, t: &Told) {
    const CURRENT: u32 = 1;
    const PREFERRED: u32 = 2;
    let mode = t.info.mode;
    let preferred = t.info.modes.first() == Some(&mode);
    let flags = CURRENT | if preferred { PREFERRED } else { 0 };
    let args = [flags, mode.width, mode.height, mode.mhz].map(Arg::from);
    unsafe { event(c, id, ev::wl_output::MODE, &args) };
}

/// everything about the screen was said; the client applies it now.
unsafe fn described(c: *mut Client, id: u32) {
    unsafe {
        if version(c, id) >= 2 {
            event(c, id, ev::wl_output::DONE, &[]);
        }
    }
}

unsafe fn describe_position(c: *mut Client, id: u32, t: &Told) {
    let args = [t.at.0.into(), t.at.1.into()];
    unsafe { event(c, id, ev::zxdg_output_v1::LOGICAL_POSITION, &args) };
}

unsafe fn describe_logical(c: *mut Client, id: u32, t: &Told) {
    unsafe {
        let size = [t.info.mode.width, t.info.mode.height].map(Arg::from);
        event(c, id, ev::zxdg_output_v1::LOGICAL_SIZE, &size);
        if version(c, id) < 3 {
            event(c, id, ev::zxdg_output_v1::DONE, &[]);
        }
    }
}

/// the bound `wl_output`. if the screen left in the meantime, the object stays silent.
pub(crate) unsafe fn bind(c: *mut Client, id: u32, output: OutputId) {
    unsafe {
        (*zp_object_get(c, id)).data = output.0 as u64;
        let server = server_of(c);
        let Some(t) = server.outputs.told.iter().find(|t| t.id == output) else {
            return;
        };
        describe_geometry(c, id, t);
        let v = version(c, id);
        if v >= 2 {
            event(c, id, ev::wl_output::SCALE, &[1i32.into()]);
        }
        if v >= 4 {
            let (name, about) = (text(&t.info.name), description(t));
            event(c, id, ev::wl_output::NAME, &[name.as_c_str().into()]);
            event(
                c,
                id,
                ev::wl_output::DESCRIPTION,
                &[about.as_c_str().into()],
            );
        }
        describe_mode(c, id, t);
        described(c, id);
        server.outputs.outputs.push(Bound {
            client: c,
            id,
            output,
        });
        // windows may have been opened on the screen before its object existed.
        for &s in server.surfaces() {
            if (*s).client != c || (*s).mapped == 0 {
                continue;
            }
            if (*s).output == 0 {
                // not drawn yet; the place is known anyway.
                let shell = server.shell.as_ref();
                (*s).output = shell.and_then(|sh| sh.output_of(s)).unwrap_or_default().0;
            }
            if (*s).output == output.0 {
                event(c, (*s).id, ev::wl_surface::ENTER, &[id.into()]);
            }
        }
        server.toplevels_out.output_bound(c, id, output);
        server.workspaces_out.output_bound(c, id, output);
    }
}

pub(crate) unsafe extern "C" fn release(c: *mut Client, id: u32, _: *const Arg) -> i32 {
    unsafe {
        let o = &mut server_of(c).outputs;
        o.outputs.retain(|o| (o.client, o.id) != (c, id));
        o.logical.retain(|o| (o.client, o.id) != (c, id));
    }
    0
}

pub(crate) unsafe extern "C" fn get_xdg_output(c: *mut Client, id: u32, args: *const Arg) -> i32 {
    unsafe {
        let new_id = (*args).v as u32;
        let v = (*zp_object_get(c, id)).version;
        if let Err(e) = add_object(c, new_id, &ZXDG_OUTPUT_V1, v, 0) {
            return e;
        }
        let object = (*args.add(1)).v as u32;
        let output = OutputId((*zp_object_get(c, object)).data as u32);
        let outputs = &mut server_of(c).outputs;
        let Some(t) = outputs.told.iter().find(|t| t.id == output) else {
            return 0;
        };
        describe_position(c, new_id, t);
        if v >= 2 {
            let (name, about) = (text(&t.info.name), description(t));
            event(
                c,
                new_id,
                ev::zxdg_output_v1::NAME,
                &[name.as_c_str().into()],
            );
            let about = [about.as_c_str().into()];
            event(c, new_id, ev::zxdg_output_v1::DESCRIPTION, &about);
        }
        describe_logical(c, new_id, t);
        if v >= 3 && version(c, object) >= 2 {
            event(c, object, ev::wl_output::DONE, &[]);
        }
        outputs.logical.push(Bound {
            client: c,
            id: new_id,
            output,
        });
    }
    0
}

impl Server {
    /// the screen of the `wl_output` the client gave; `None` if the screen is gone.
    pub(crate) fn output_named_by(&self, arg: &Arg) -> Option<OutputId> {
        let id = OutputId(arg.len as u32);
        let shell = self.shell.as_ref()?;
        shell.screen(id).map(|s| s.id)
    }
}
