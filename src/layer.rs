//! `zwlr_layer_shell_v1`: bar, wallpaper, notifications, launcher. attaches to the screen edges,
//! and reserves room from the windows' area if asked.

use crate::abi::*;
use crate::asm::*;
use crate::permit::Cap;
use crate::popup;
use crate::proto::*;
use crate::screens::OutputId;
use crate::server::{Server, add_object, event, server_of};
use crate::shell::Shell;
use crate::{surface, tree};
use std::ffi::{CStr, c_char};
use std::ptr;

mod shell_error {
    pub const ROLE: u32 = 0;
    pub const INVALID_LAYER: u32 = 1;
    pub const ALREADY_CONSTRUCTED: u32 = 2;
}

mod surface_error {
    pub const INVALID_SURFACE_STATE: u32 = 0;
    pub const INVALID_SIZE: u32 = 1;
    pub const INVALID_ANCHOR: u32 = 2;
    pub const INVALID_KEYBOARD: u32 = 3;
}

/// bottom to top; the values from the protocol.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Layer {
    Background,
    Bottom,
    Top,
    Overlay,
}

impl Layer {
    fn from(v: u32) -> Option<Layer> {
        use Layer::*;
        [Background, Bottom, Top, Overlay].get(v as usize).copied()
    }
}

/// Klavyeyi ne zaman ister?
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Keyboard {
    None,
    Exclusive,
    OnDemand,
}

/// settings valid after a commit.
#[derive(Clone, Copy, Debug)]
struct State {
    rules: LayerRules,
    layer: Layer,
    keyboard: Keyboard,
}

/// `Surface::layer` shows this.
pub struct LayerSurface {
    pub client: *mut Client,
    pub id: u32,
    /// null if the surface went first.
    surface: *mut Surface,
    pub namespace: String,
    pending: State,
    current: State,
    /// the user allowed it; until then no size is reported and the surface is invisible.
    allowed: bool,
    /// the first commit arrived: its place is computed and its size reported.
    ready: bool,
    acked: bool,
    serials: Vec<u32>,
    /// Son bildirilen boy.
    sent: Option<[i32; 2]>,
    pub output: OutputId,
    /// closed: the client is expected to destroy it.
    pub(crate) closed: bool,
    /// its place inside the screen: x, y, w, h.
    pub rect: [i32; 4],
    /// put behind the wallpaper with `layer-rule`.
    pub backdrop: bool,
}

impl LayerSurface {
    pub fn layer(&self) -> Layer {
        self.current.layer
    }

    /// bottom layers can't take the keyboard by force; they take it on click.
    pub fn keyboard(&self) -> Keyboard {
        match self.current.keyboard {
            Keyboard::Exclusive if self.current.layer < Layer::Top => Keyboard::OnDemand,
            k => k,
        }
    }

    /// the screen is gone or permission was denied.
    pub(crate) fn close(&mut self) {
        if !std::mem::replace(&mut self.closed, true) {
            let ev = ev::zwlr_layer_surface_v1::CLOSED;
            unsafe { event(self.client, self.id, ev, &[]) };
        }
    }

    unsafe fn configure(&mut self) {
        let size = [self.rect[2], self.rect[3]];
        // on the axis where it picks its own size, sending the requested value is right; sending zero was also allowed.
        if self.sent == Some(size) {
            return;
        }
        self.sent = Some(size);
        unsafe {
            let serial = server_of(self.client).next_serial();
            let args = [serial.into(), size[0].into(), size[1].into()];
            event(
                self.client,
                self.id,
                ev::zwlr_layer_surface_v1::CONFIGURE,
                &args,
            );
            self.serials.push(serial);
        }
    }
}

/// returns the layer role of the surface, if it has one.
pub(crate) fn of<'a>(s: *mut Surface) -> Option<&'a mut LayerSurface> {
    unsafe { s.as_ref()?.layer.cast::<LayerSurface>().as_mut() }
}

/// places all layer surfaces on their screens, reports size changes to those affected, and gives
/// the windows the remaining area. the ones that reserve room go first, from top layer to bottom.
pub(crate) fn arrange(shell: &mut Shell) {
    let screens: Vec<_> = shell.outputs().iter().map(|s| (s.id, s.size())).collect();
    for (output, (w, h)) in screens {
        if w == 0 || h == 0 {
            continue;
        }
        let mut work = Rect {
            x1: 0,
            y1: 0,
            x2: w,
            y2: h,
        };
        let mut order: Vec<_> = shell.layers.clone();
        order.retain(|&s| {
            of(s).is_some_and(|l| l.ready && l.allowed && !l.closed && l.output == output)
        });
        order.sort_by_key(|&s| {
            let l = of(s).expect("just checked");
            (
                l.current.rules.zone <= 0,
                std::cmp::Reverse(l.current.layer),
            )
        });
        for s in order {
            let l = of(s).expect("just checked");
            let mut left = work;
            unsafe { zp_layer_place(&l.current.rules, w, h, &mut left, &mut l.rect) };
            if unsafe { (*s).mapped } != 0 {
                work = left; // an invisible area cannot take room
            }
            unsafe { l.configure() };
        }
        shell.set_reserved(output, work);
    }
}

/// the layer role ended, or the surface is dying.
pub(crate) unsafe fn surface_gone(server: &mut Server, s: *mut Surface) {
    unsafe {
        let Some(l) = of(s) else { return };
        l.surface = ptr::null_mut();
        (*s).layer = ptr::null_mut();
        (*s).commit_hook = None;
        popup::forget(server, s);
        server.with_shell(|shell, _| {
            shell.layers.retain(|&x| x != s);
            arrange(shell);
        });
        server.core.dirty = 1;
    }
}

/// drops the object's data.
pub(crate) unsafe fn free(server: &mut Server, data: u64) {
    unsafe {
        let l = data as *mut LayerSurface;
        if !(*l).surface.is_null() {
            surface_gone(server, (*l).surface);
        }
        drop(Box::from_raw(l));
    }
}

unsafe fn error(c: *mut Client, id: u32, code: u32, msg: &CStr) -> i32 {
    unsafe { zp_post_error(c, id, code, msg.as_ptr()) }
}

unsafe extern "C" fn on_commit(s: *mut Surface) -> i32 {
    unsafe {
        let l = of(s).expect("hook belongs to a layer surface");
        let (c, id) = (l.client, l.id);
        let attached = (*s).pending.attached != 0;
        let has_buffer = attached && !(*s).pending.buffer.is_null();
        if has_buffer && !l.acked {
            let code = surface_error::INVALID_SURFACE_STATE;
            return error(c, id, code, c"buffer before ack_configure");
        }
        let r = &l.pending.rules;
        let spans = |bits: u32| r.anchor & bits == bits;
        if (r.size[0] == 0 && !spans(4 | 8)) || (r.size[1] == 0 && !spans(1 | 2)) {
            let msg = c"zero size needs opposite anchors";
            return error(c, id, surface_error::INVALID_SIZE, msg);
        }
        l.current = l.pending;
        if attached && !has_buffer && (*s).mapped != 0 {
            // hidden; to show again it asks for a configure from the start.
            (l.ready, l.acked, l.sent) = (false, false, None);
            l.serials.clear();
        } else {
            l.ready = true;
        }
        // the place is settled in the turn after the commit is applied; the first size must not wait.
        if l.ready && l.sent.is_none() {
            server_of(c).with_shell(|shell, _| arrange(shell));
        }
    }
    0
}

pub(crate) unsafe extern "C" fn get_surface(c: *mut Client, id: u32, args: *const Arg) -> i32 {
    unsafe {
        let args = &*args.cast::<[Arg; 5]>();
        let new_id = args[0].v as u32;
        let s = args[1].len as *mut Surface;
        if surface::has_role(&*s) {
            return error(c, id, shell_error::ROLE, c"surface already has a role");
        }
        if (*s).mapped != 0 || !(*s).pending.buffer.is_null() {
            let code = shell_error::ALREADY_CONSTRUCTED;
            return error(c, id, code, c"surface already has a buffer");
        }
        let Some(layer) = Layer::from(args[3].v as u32) else {
            return error(c, id, shell_error::INVALID_LAYER, c"unknown layer");
        };
        let state = State {
            rules: LayerRules::default(),
            layer,
            keyboard: Keyboard::None,
        };
        // if the client gave no screen, it's active; if the one it gave is gone, the surface closes at once.
        let shell = server_of(c).shell.as_ref();
        let output = match args[2].v {
            0 => Some(shell.map_or(OutputId(0), |s| s.active_screen().id)),
            _ => server_of(c).output_named_by(&args[2]),
        };
        let name = CStr::from_ptr(args[4].v as *const c_char);
        let l = Box::into_raw(Box::new(LayerSurface {
            client: c,
            id: new_id,
            surface: s,
            namespace: name.to_string_lossy().into_owned(),
            pending: state,
            current: state,
            allowed: false,
            ready: false,
            acked: false,
            serials: Vec::new(),
            sent: None,
            output: output.unwrap_or_default(),
            closed: false,
            rect: [0; 4],
            backdrop: false,
        }));
        let version = (*zp_object_get(c, id)).version;
        if let Err(e) = add_object(c, new_id, &ZWLR_LAYER_SURFACE_V1, version, l as u64) {
            drop(Box::from_raw(l));
            return e;
        }
        (*s).layer = l.cast();
        (*s).commit_hook = Some(on_commit);
        server_of(c).with_shell(|shell, _| {
            shell.layers.push(s);
            shell.match_layer_rules();
        });
        if output.is_none() {
            (*l).close();
            return 0;
        }
        server_of(c).ask(c, Cap::Layer, move |server, yes| {
            answered(server, c, new_id, yes)
        });
    }
    0
}

/// the user answered; the object may have been destroyed in the meantime.
fn answered(server: &mut Server, c: *mut Client, id: u32, yes: bool) {
    unsafe {
        let object = zp_object_get(c, id).as_ref();
        let Some(o) = object.filter(|o| ptr::eq(o.iface, &ZWLR_LAYER_SURFACE_V1)) else {
            return;
        };
        let l = &mut *(o.data as *mut LayerSurface);
        if !yes {
            return l.close();
        }
        l.allowed = true;
        server.with_shell(|shell, _| arrange(shell));
        server.core.dirty = 1;
    }
}

unsafe fn object<'a>(c: *mut Client, id: u32) -> &'a mut LayerSurface {
    unsafe { &mut *((*zp_object_get(c, id)).data as *mut LayerSurface) }
}

pub(crate) unsafe extern "C" fn destroy(c: *mut Client, id: u32, _: *const Arg) -> i32 {
    unsafe {
        free(server_of(c), (*zp_object_get(c, id)).data);
        server_of(c).with_seat(|seat, server| seat.refresh_keyboard(server));
    }
    0
}

pub(crate) unsafe extern "C" fn set_size(c: *mut Client, id: u32, args: *const Arg) -> i32 {
    unsafe {
        let size = [0, 1].map(|i| ((*args.add(i)).v as u32).min(i32::MAX as u32) as i32);
        object(c, id).pending.rules.size = size;
    }
    0
}

pub(crate) unsafe extern "C" fn set_anchor(c: *mut Client, id: u32, args: *const Arg) -> i32 {
    unsafe {
        let anchor = (*args).v as u32;
        if anchor > 15 {
            return error(c, id, surface_error::INVALID_ANCHOR, c"unknown anchor");
        }
        object(c, id).pending.rules.anchor = anchor;
    }
    0
}

pub(crate) unsafe extern "C" fn set_zone(c: *mut Client, id: u32, args: *const Arg) -> i32 {
    unsafe { object(c, id).pending.rules.zone = (*args).v as i32 };
    0
}

pub(crate) unsafe extern "C" fn set_margin(c: *mut Client, id: u32, args: *const Arg) -> i32 {
    unsafe {
        object(c, id).pending.rules.margin = [0, 1, 2, 3].map(|i| (*args.add(i)).v as i32);
    }
    0
}

pub(crate) unsafe extern "C" fn set_keyboard(c: *mut Client, id: u32, args: *const Arg) -> i32 {
    unsafe {
        let version = (*zp_object_get(c, id)).version;
        object(c, id).pending.keyboard = match (*args).v as u32 {
            0 => Keyboard::None,
            1 => Keyboard::Exclusive,
            2 if version >= 4 => Keyboard::OnDemand,
            _ => {
                let msg = c"unknown keyboard interactivity";
                return error(c, id, surface_error::INVALID_KEYBOARD, msg);
            }
        };
    }
    0
}

pub(crate) unsafe extern "C" fn set_layer(c: *mut Client, id: u32, args: *const Arg) -> i32 {
    unsafe {
        match Layer::from((*args).v as u32) {
            Some(layer) => object(c, id).pending.layer = layer,
            None => return error(c, id, shell_error::INVALID_LAYER, c"unknown layer"),
        }
    }
    0
}

pub(crate) unsafe extern "C" fn ack(c: *mut Client, id: u32, args: *const Arg) -> i32 {
    unsafe {
        let l = object(c, id);
        let serial = (*args).v as u32;
        // unknown serial: it may be a late ack of a configure from before hiding.
        if let Some(at) = l.serials.iter().position(|&s| s == serial) {
            l.serials.drain(..=at);
            l.acked = true;
        }
    }
    0
}

/// attaches an `xdg_popup` to a layer surface.
pub(crate) unsafe extern "C" fn get_popup(c: *mut Client, id: u32, args: *const Arg) -> i32 {
    unsafe {
        let popup = (*args).v as u32;
        let l = object(c, id);
        if !l.surface.is_null() {
            popup::adopt(c, popup, tree::root_of(l.surface));
        }
    }
    0
}
