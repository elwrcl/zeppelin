//! `wl_seat`: delivers input events to the focused window.
//!
//! keyboard focus is the layout's active window. mouse focus is the window under the cursor;
//! it does not change while a button is held. it does not know where the events come from (outer window, libinput).

use crate::abi::*;
use crate::asm::*;
use crate::barrier::Barrier;
use crate::binds::MainMod;
use crate::config::{InputConfig, Mods};
use crate::constraints::{Constraint, Pin};
use crate::content;
use crate::drag;
use crate::grab::Grab;
use crate::keyboard::{Keyboard, Keysym, Modifiers, keysym};
use crate::popup;
use crate::proto::*;
use crate::screens::OutputId;
use crate::server::{POINTER, Server, add_object, event, server_of};
use crate::tree;
use std::cell::Cell;
use std::os::fd::IntoRawFd;

/// these keys don't go to the client; they trigger an action.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BoundKey {
    /// works even while the screen is locked.
    pub when_locked: bool,
    pub mods: Mods,
    pub sym: Keysym,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum KeyResult {
    /// its place in the shortcut list.
    Bound(usize),
    Sent,
    /// no window has focus, or it is part of a shortcut.
    Dropped,
}

/// the cursor's look.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Cursor {
    /// `wp_cursor_shape` number; 1 is the default arrow.
    Shape(u32),
    /// the client's surface and hotspot.
    Surface(*mut Surface, i32, i32),
    Hidden,
}

#[derive(Clone, Copy, PartialEq)]
struct Device {
    client: *mut Client,
    id: u32,
}

/// horizontal or vertical scroll. `wl_pointer.axis` values.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Scroll {
    pub horizontal: f64,
    pub vertical: f64,
    /// wheel step; 0 means touchpad.
    pub steps_x: i32,
    pub steps_y: i32,
    /// the finger lifted.
    pub stop_x: bool,
    pub stop_y: bool,
}

/// the mouse's relative motion: accelerated and raw.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Relative {
    pub dx: f64,
    pub dy: f64,
    pub raw_dx: f64,
    pub raw_dy: f64,
    pub time_us: u64,
}

/// the number of presses remembered: new presses may come before the client's request is sent.
const PRESSES: usize = 16;

pub struct Seat {
    pub keyboard: Keyboard,
    pub binds: Vec<BoundKey>,
    /// on mouse entry the focus follows; the value is the allowed slide.
    pub follow_mouse: Option<f64>,
    barrier: Barrier,
    /// the mouse moved to another window, but focus has not followed it yet.
    crossed: bool,
    /// relative motion was sent, `wl_pointer.frame` not yet sent.
    unframed: Cell<bool>,
    keyboards: Vec<Device>,
    pointers: Vec<Device>,
    focus: Option<*mut Surface>,
    /// the surface receiving keyboard events: a grabbing popup or `focus`.
    keys_to: Option<*mut Surface>,
    /// an `on_demand` layer surface that took the keyboard by being clicked.
    pub(crate) layer_focus: Option<*mut Surface>,
    /// serials of the last presses and who they went to.
    presses: [(usize, u32); PRESSES],
    n_presses: usize,
    /// the last releases sent.
    releases: [(usize, u32); PRESSES],
    n_releases: usize,
    /// presses, releases and keyboard input: counted as user input for `xdg_activation`.
    inputs: [(usize, u32); PRESSES],
    n_inputs: usize,
    /// keys pressed and known to the focused window.
    pressed: Vec<u32>,
    /// keys pressed but swallowed by a shortcut.
    swallowed: Vec<u32>,
    sent_mods: Modifiers,
    /// the cursor; `None` if it is not on screen.
    position: Option<(f64, f64)>,
    pointer: Option<(*mut Surface, f64, f64)>,
    /// the place the client knows from `pointer`; the window may slide under a cursor that doesn't move.
    told: (f64, f64),
    enter_serial: u32,
    /// floating window carried by the mouse; during this, clients don't see the mouse.
    moving: Option<*mut Surface>,
    /// mouse motion in progress with `Mod`, see `grab`.
    pub(crate) grab: Option<Grab>,
    pub(crate) main: MainMod,
    /// `zwp_relative_pointer_v1` nesneleri.
    relatives: Vec<Device>,
    /// the input source can keep the mouse in place.
    pub can_constrain: bool,
    buttons: Vec<u32>,
    pub cursor: Cursor,
}

/// the client isn't reading for a long time (e.g. a loaded game). mouse motion is not written to it, or the
/// output buffer fills and the client gets killed; keys and buttons still have room.
fn backed_up(s: *mut Surface) -> bool {
    unsafe { (*(*s).client).out_len as usize > BUF_SIZE / 2 }
}

fn fixed(v: f64) -> Arg {
    ((v * 256.0).round() as i32).into()
}

impl Seat {
    pub fn new(config: &InputConfig) -> Result<Seat, String> {
        Ok(Seat {
            keyboard: Keyboard::new(config)?,
            binds: Vec::new(),
            follow_mouse: config.focus_follows_mouse,
            barrier: Barrier::new(config.edge_resistance),
            crossed: false,
            unframed: Cell::new(false),
            keyboards: Vec::new(),
            pointers: Vec::new(),
            focus: None,
            keys_to: None,
            layer_focus: None,
            presses: [(0, 0); PRESSES],
            n_presses: 0,
            releases: [(0, 0); PRESSES],
            n_releases: 0,
            inputs: [(0, 0); PRESSES],
            n_inputs: 0,
            pressed: Vec::new(),
            swallowed: Vec::new(),
            sent_mods: Modifiers::default(),
            position: None,
            pointer: None,
            told: (0.0, 0.0),
            enter_serial: 0,
            moving: None,
            grab: None,
            main: MainMod::Alt,
            relatives: Vec::new(),
            can_constrain: true,
            buttons: Vec::new(),
            cursor: Cursor::Shape(1),
        })
    }

    /// config changed: the new keymap goes to all keyboards.
    pub fn configure(&mut self, server: &mut Server, config: &InputConfig) -> Result<(), String> {
        let mut keyboard = Keyboard::new(config)?;
        keyboard.inherit(&self.keyboard);
        self.leave(server);
        self.pressed.clear();
        self.keyboard = keyboard;
        self.follow_mouse = config.focus_follows_mouse;
        self.barrier = Barrier::new(config.edge_resistance);
        for d in self.keyboards.clone() {
            self.introduce(d);
        }
        self.refresh(server);
        Ok(())
    }

    /// Klavyenin ilk bilmesi gerekenler.
    fn introduce(&self, d: Device) {
        let Ok((fd, size)) = self.keyboard.keymap_fd() else {
            return;
        };
        const XKB_V1: u32 = 1;
        let fd = fd.into_raw_fd();
        unsafe {
            let args = [XKB_V1.into(), fd.into(), size.into()];
            if !event(d.client, d.id, ev::wl_keyboard::KEYMAP, &args) {
                libc::close(fd);
                return;
            }
            let version = zp_object_get(d.client, d.id)
                .as_ref()
                .map_or(0, |o| o.version);
            if version >= 4 {
                let args = [
                    self.keyboard.repeat_rate.into(),
                    self.keyboard.repeat_delay.into(),
                ];
                event(d.client, d.id, ev::wl_keyboard::REPEAT_INFO, &args);
            }
        }
    }

    fn devices(list: &[Device], s: *mut Surface) -> Vec<Device> {
        let client = unsafe { (*s).client };
        list.iter()
            .copied()
            .filter(|d| d.client == client)
            .collect()
    }

    /// was a press sent to the client with this serial?
    pub(crate) fn pressed_with(&self, c: *mut Client, serial: u32) -> bool {
        self.presses.contains(&(c as usize, serial))
    }

    /// is the serial of a press or a release? most menus open when the click ends.
    pub(crate) fn acted_with(&self, c: *mut Client, serial: u32) -> bool {
        self.pressed_with(c, serial) || self.releases.contains(&(c as usize, serial))
    }

    /// was any input sent to the client with this serial?
    pub(crate) fn touched_with(&self, c: *mut Client, serial: u32) -> bool {
        self.inputs.contains(&(c as usize, serial))
    }

    fn remember_press(&mut self, s: *mut Surface, serial: u32) {
        let c = unsafe { (*s).client };
        self.presses[self.n_presses % PRESSES] = (c as usize, serial);
        self.n_presses += 1;
    }

    fn remember_release(&mut self, s: *mut Surface, serial: u32) {
        let c = unsafe { (*s).client };
        self.releases[self.n_releases % PRESSES] = (c as usize, serial);
        self.n_releases += 1;
    }

    fn remember_input(&mut self, c: *mut Client, serial: u32) {
        self.inputs[self.n_inputs % PRESSES] = (c as usize, serial);
        self.n_inputs += 1;
    }

    fn to_focus(&self, ev: (u16, &std::ffi::CStr), args: &[Arg]) {
        if let Some(s) = self.keys_to {
            for d in Self::devices(&self.keyboards, s) {
                unsafe { event(d.client, d.id, ev, args) };
            }
        }
    }

    fn send_modifiers(&mut self, server: &mut Server) {
        let m = self.keyboard.modifiers();
        self.sent_mods = m;
        let args = [
            server.next_serial(),
            m.depressed,
            m.latched,
            m.locked,
            m.group,
        ];
        self.to_focus(ev::wl_keyboard::MODIFIERS, &args.map(Arg::from));
    }

    fn enter_device(&mut self, server: &mut Server, d: Device, s: *mut Surface) {
        let serial = server.next_serial();
        self.remember_input(d.client, serial);
        let keys = &self.pressed;
        let keys = Arg {
            v: keys.as_ptr() as u64,
            len: keys.len() as u64 * 4,
        };
        let args = [serial.into(), unsafe { (*s).id }.into(), keys];
        unsafe { event(d.client, d.id, ev::wl_keyboard::ENTER, &args) };
    }

    /// removes keyboard focus. the client treats this as all keys released.
    fn leave(&mut self, server: &mut Server) {
        if let Some(s) = self.keys_to {
            let args = [server.next_serial().into(), unsafe { (*s).id }.into()];
            self.to_focus(ev::wl_keyboard::LEAVE, &args);
        }
        (self.focus, self.keys_to) = (None, None);
    }

    /// layout or focus may have changed: refreshes both. if the mouse didn't move, keyboard focus is not
    /// affected by windows sliding.
    pub fn refresh(&mut self, server: &mut Server) {
        self.refresh_keyboard(server);
        self.refresh_pointer(server, None);
        self.refresh_constraint(server);
    }

    // ---- mouse constraints ----

    pub(crate) fn add_relative(&mut self, client: *mut Client, id: u32) {
        self.relatives.push(Device { client, id });
    }

    pub(crate) fn drop_relative(&mut self, client: *mut Client, id: u32) {
        self.relatives.retain(|d| (d.client, d.id) != (client, id));
    }

    /// the current constraint; the input source holds the mouse by it.
    pub fn constraint(&self, server: &Server) -> Option<Constraint> {
        server.pins.iter().find(|p| p.active).map(|p| p.kind)
    }

    /// a constraint is valid if the surface has both mouse and keyboard focus.
    fn deserves(&self, pin: &Pin) -> bool {
        let Some((s, x, y)) = self.pointer.filter(|p| p.0 == pin.surface) else {
            return false;
        };
        let window = popup::window_of(tree::root_of(s));
        let inside = || pin.region.as_ref().is_none_or(|r| r.contains(x, y));
        self.can_constrain
            && !pin.spent
            && self.focus.is_some()
            && self.focus == window
            && self.keys_to == self.focus
            && (pin.active || inside())
    }

    pub(crate) fn refresh_constraint(&mut self, server: &mut Server) {
        if let Some(at) = server.pins.iter().position(|p| p.active) {
            if self.deserves(&server.pins[at]) {
                return;
            }
            self.release_constraint(server, None);
        }
        if let Some(pin) = server.pins.iter_mut().find(|p| self.deserves(p)) {
            pin.active = true;
            pin.announce(true);
            server.core.dirty = 1; // the input source should learn it too
        }
    }

    /// removes the current constraint; if `only` is given, only if it is that one.
    pub(crate) fn release_constraint(
        &mut self,
        server: &mut Server,
        only: Option<(*mut Client, u32)>,
    ) {
        let mine = |p: &&mut Pin| p.active && only.is_none_or(|o| o == (p.client, p.id));
        let Some(pin) = server.pins.iter_mut().find(mine) else {
            return;
        };
        pin.active = false;
        pin.spent = pin.oneshot;
        pin.announce(false);
        let hint = pin.hint.filter(|_| pin.kind == Constraint::Locked);
        // the cursor appears at the place of the cursor the game draws itself.
        if let (Some((x, y)), Some((s, ..))) = (hint, self.pointer)
            && s == pin.surface
            && let Some((left, top)) = server.shell.as_ref().and_then(|sh| sh.position_of(s))
            && let Some(c) = content::of(unsafe { &*s })
        {
            let (w, h) = c.size();
            let inside = |v: f64, size: f64| v.clamp(0.0, (size - 1.0).max(0.0));
            self.position = Some((left + inside(x, w), top + inside(y, h)));
        }
        server.core.dirty = 1;
    }

    /// the mouse's raw motion. while constrained, the cursor is moved by this too.
    pub fn relative(&mut self, server: &mut Server, d: Relative) {
        self.moved(server, d);
        self.end_frame();
    }

    fn end_frame(&self) {
        if self.unframed.get() {
            self.frame();
        }
    }

    /// like `relative`, but keeps the packet open: the same motion's place goes inside too. Xwayland counts separate
    /// packets from two separate mice.
    fn moved(&mut self, server: &mut Server, d: Relative) {
        if let Some((s, ..)) = self.pointer.filter(|p| !backed_up(p.0)) {
            let time = [(d.time_us >> 32) as u32, d.time_us as u32].map(Arg::from);
            let moved = [d.dx, d.dy, d.raw_dx, d.raw_dy].map(fixed);
            let args: Vec<Arg> = time.into_iter().chain(moved).collect();
            for r in Self::devices(&self.relatives, s) {
                let ev = ev::zwp_relative_pointer_v1::RELATIVE_MOTION;
                unsafe { event(r.client, r.id, ev, &args) };
            }
            self.unframed.set(true);
        }
        if self.is_panning() {
            return self.pan(server, d.dx, d.dy, d.time_us);
        }
        if self.constraint(server) == Some(Constraint::Confined)
            && let Some((x, y)) = self.position
        {
            self.motion(server, x + d.dx, y + d.dy, (d.time_us / 1000) as u32);
        }
    }

    /// the place the constraint allows; `None` if the cursor can't move.
    fn constrained(&self, server: &Server, x: f64, y: f64) -> Option<(f64, f64)> {
        let Some(pin) = server.pins.iter().find(|p| p.active) else {
            return Some((x, y));
        };
        if pin.kind == Constraint::Locked {
            return None;
        }
        let (left, top) = server.shell.as_ref()?.position_of(pin.surface)?;
        let (w, h) = content::of(unsafe { &*pin.surface })?.size();
        let (x, y) = (
            (x - left).clamp(0.0, (w - 1.0).max(0.0)),
            (y - top).clamp(0.0, (h - 1.0).max(0.0)),
        );
        let (x, y) = match &pin.region {
            Some(r) => r.nearest(x, y)?,
            None => (x, y),
        };
        Some((left + x, top + y))
    }

    pub(crate) fn refresh_keyboard(&mut self, server: &mut Server) {
        let wanted = server
            .shell
            .as_ref()
            .filter(|s| s.focused)
            .and_then(|s| s.active_window());
        let host = server.shell.as_ref().filter(|s| s.focused);
        self.layer_focus = self
            .layer_focus
            .filter(|&s| host.is_some_and(|sh| sh.can_focus_layer(s)));
        let layer = host
            .and_then(|sh| sh.exclusive_layer())
            .or(self.layer_focus);
        let focused = host.is_some();
        // a menu stays open as long as the window or layer it stands on owns the keyboard. a bar's menu may also open
        // if it doesn't want the keyboard.
        let stays = |root: Option<*mut Surface>| match root.filter(|_| focused) {
            Some(r) if crate::layer::of(r).is_some() => layer.is_none_or(|l| l == r),
            Some(r) => layer.is_none() && Some(r) == wanted,
            None => false,
        };
        if popup::grab_owner(server).is_some_and(|(_, root)| !stays(root)) {
            popup::dismiss_grabs(server);
        }
        let grab = popup::top_grab(server).filter(|_| focused);
        let keys_to = match server.lock.is_locked() {
            true => server.lock_focus().filter(|_| focused),
            false => grab.or(layer).or(wanted),
        };
        if (wanted, keys_to) == (self.focus, self.keys_to) {
            return;
        }
        if let Some(s) = wanted.filter(|_| wanted != self.focus) {
            let at = std::time::Duration::from_nanos(crate::stats::now_ns());
            server.with_shell(|shell, _| shell.touch(s, at));
        }
        if keys_to == self.keys_to {
            self.focus = wanted; // the window behind changed; the keyboard stays on the panel
            return;
        }
        let client = |s: Option<*mut Surface>| s.map(|s| unsafe { (*s).client });
        let same = self.keys_to.is_some()
            && self.focus == wanted
            && client(keys_to) == client(self.keys_to);
        self.leave(server);
        (self.focus, self.keys_to) = (wanted, keys_to);
        if let Some(s) = keys_to {
            if !same {
                // the clipboard must be known before keyboard input; focus is not yet visible on the server.
                server.offer_selections(unsafe { (*s).client });
            }
            for d in Self::devices(&self.keyboards, s) {
                self.enter_device(server, d, s);
            }
            self.send_modifiers(server);
        }
    }

    /// closes the open menu chain.
    pub fn dismiss_popups(&mut self, server: &mut Server) {
        popup::dismiss_grabs(server);
        self.refresh(server);
    }

    /// the surface receiving keyboard events: menu, layer or window.
    pub fn keyboard_focus(&self) -> Option<*mut Surface> {
        self.keys_to
    }

    /// the surface under the mouse.
    pub fn hovered(&self) -> Option<*mut Surface> {
        self.pointer.map(|p| p.0)
    }

    /// the focused window; a menu or panel may be taking the keyboard right now.
    pub fn focus(&self) -> Option<*mut Surface> {
        self.focus
    }

    /// changes the keyboard layout: `Ok` a relative step, `Err` the layout's index.
    pub(crate) fn switch_layout(&mut self, server: &mut Server, to: Result<i64, u64>) {
        let count = self.keyboard.layout_names().len().max(1) as i64;
        let index = match to {
            Ok(step) => (self.keyboard.layout() as i64 + step).rem_euclid(count),
            Err(index) => index.min(u32::MAX as u64) as i64,
        };
        self.keyboard.set_layout(index as u32);
        self.send_modifiers(server);
        server.core.dirty = 1;
    }

    /// a key was pressed or released; `code` is the evdev code.
    pub fn key(&mut self, server: &mut Server, code: u32, pressed: bool, time: u32) -> KeyResult {
        let sym = self.keyboard.plain_sym(code);
        let held = self.keyboard.held();
        let changed = self.keyboard.update(code, pressed);
        let result = if pressed {
            if server.drag.is_some() && Some(sym) == keysym("Escape") {
                drag::cancel(server);
                self.refresh_pointer(server, None);
                self.swallowed.push(code);
                KeyResult::Dropped
            } else if !server.lock.is_locked() && server.key_picker(sym) {
                self.swallowed.push(code);
                KeyResult::Dropped
            } else if server.with_shell(|s, _| s.trail_key(sym, held)) == Some(true) {
                server.core.dirty = 1;
                self.swallowed.push(code);
                KeyResult::Dropped
            } else if let Some(i) = self.binds.iter().position(|b| {
                b.sym == sym && b.mods == held && (b.when_locked || !server.lock.is_locked())
            }) {
                self.swallowed.push(code);
                KeyResult::Bound(i)
            } else if server.shell.as_ref().is_some_and(|s| s.has_trail()) {
                self.swallowed.push(code);
                KeyResult::Dropped
            } else if self.map_wants_keys(server) {
                self.swallowed.push(code);
                self.map_key(server, code, sym, held);
                KeyResult::Dropped
            } else if self.pressed.contains(&code) {
                KeyResult::Dropped // the source's own repeat; the client repeats it
            } else {
                self.pressed.push(code);
                self.send_key(server, code, true, time)
            }
        } else if let Some(at) = self.swallowed.iter().position(|&c| c == code) {
            self.swallowed.swap_remove(at);
            self.end_trail(server);
            KeyResult::Dropped
        } else if let Some(at) = self.pressed.iter().position(|&c| c == code) {
            self.pressed.swap_remove(at);
            // the old window sees focus leave, not Alt being released: otherwise its menu would open.
            let old = self.keys_to;
            if self.end_trail(server) && self.keys_to != old {
                KeyResult::Dropped
            } else {
                self.send_key(server, code, false, time)
            }
        } else {
            self.end_trail(server);
            KeyResult::Dropped // we did not see it pressed
        };
        if changed && self.keyboard.modifiers() != self.sent_mods {
            server.core.dirty = 1; // if the layout changed, listeners learn it
            self.send_modifiers(server);
        }
        result
    }

    fn send_key(&mut self, server: &mut Server, code: u32, down: bool, time: u32) -> KeyResult {
        // even without an active window, a layer may have taken the keyboard.
        let Some(s) = self.keys_to else {
            return KeyResult::Dropped;
        };
        let args = [server.next_serial(), time, code, down as u32];
        self.remember_input(unsafe { (*s).client }, args[0]);
        if down {
            self.remember_press(s, args[0]);
        } else {
            self.remember_release(s, args[0]);
        }
        self.to_focus(ev::wl_keyboard::KEY, &args.map(Arg::from));
        KeyResult::Sent
    }

    /// the input source left us (the outer window lost focus).
    pub fn focus_lost(&mut self, server: &mut Server) {
        self.end_grab(server, false);
        server.with_shell(|shell, _| shell.focused = false);
        self.keyboard.release_all();
        self.pressed.clear();
        self.swallowed.clear();
        server.core.dirty = 1;
        self.refresh(server);
    }

    /// focus came back; `held` is the keys pressed right now.
    pub fn focus_gained(&mut self, server: &mut Server, held: &[u32]) {
        server.with_shell(|shell, _| shell.focused = true);
        self.keyboard.release_all();
        for &code in held {
            self.keyboard.update(code, true);
        }
        // clients must not see these keys pressed, nor released.
        self.swallowed = held.to_vec();
        server.core.dirty = 1;
        self.refresh(server);
    }

    // ---- fare ----

    fn to_pointer(&self, ev: (u16, &std::ffi::CStr), args: &[Arg]) {
        if let Some((s, ..)) = self.pointer {
            for d in Self::devices(&self.pointers, s) {
                unsafe { event(d.client, d.id, ev, args) };
            }
        }
    }

    /// closes the event group.
    fn frame(&self) {
        self.unframed.set(false);
        if let Some((s, ..)) = self.pointer {
            for d in Self::devices(&self.pointers, s) {
                unsafe {
                    if zp_object_get(d.client, d.id)
                        .as_ref()
                        .is_some_and(|o| o.version >= 5)
                    {
                        event(d.client, d.id, ev::wl_pointer::FRAME, &[]);
                    }
                }
            }
        }
    }

    /// finds the window under the cursor; sends `leave`/`enter`/`motion` if needed.
    fn refresh_pointer(&mut self, server: &mut Server, time: Option<u32>) {
        let free = self.position.filter(|&(x, y)| !server.prompt_covers(x, y));
        let under = free.and_then(|(x, y)| server.surface_under(x, y));
        // while a drag lasts, events go to the window it started in.
        let target = match (self.pointer, self.position) {
            (Some((s, ..)), Some((x, y))) if !self.buttons.is_empty() => {
                server.corner_of(s).map(|(l, t)| (s, x - l, y - t))
            }
            _ => under,
        };
        let captured = self.moving.is_some() || server.drag.is_some() || self.grab.is_some();
        let target = target.filter(|_| !captured);
        if target.is_none() && !captured && !self.buttons.is_empty() {
            self.buttons.clear(); // the drag's surface is gone; the release goes to nobody
        }
        if target.map(|t| t.0) == self.pointer.map(|p| p.0) {
            self.pointer = target;
            let Some((_, x, y)) = target else {
                return;
            };
            // if the window moved under the cursor, the next mouse event announces it.
            if let Some(time) = time
                && let Some((s, ..)) = target
                && !backed_up(s)
                && self.told != (x, y)
            {
                self.told = (x, y);
                self.to_pointer(ev::wl_pointer::MOTION, &[time.into(), fixed(x), fixed(y)]);
                self.frame();
            }
            return;
        }
        if let Some((s, ..)) = self.pointer {
            let args = [server.next_serial().into(), unsafe { (*s).id }.into()];
            self.to_pointer(ev::wl_pointer::LEAVE, &args);
            self.frame();
        }
        self.pointer = target;
        self.cursor = Cursor::Shape(1);
        if let Some((s, x, y)) = target {
            self.told = (x, y);
            self.enter_serial = server.next_serial();
            let id = unsafe { (*s).id };
            let args = [self.enter_serial.into(), id.into(), fixed(x), fixed(y)];
            self.to_pointer(ev::wl_pointer::ENTER, &args);
            self.frame();
        }
    }

    /// starts moving a floating window with the pressed button. ignored if the serial isn't from that press.
    pub(crate) fn start_move(&mut self, server: &mut Server, s: *mut Surface, serial: u32) {
        let valid = !s.is_null()
            && !self.buttons.is_empty()
            && self.pressed_with(unsafe { (*s).client }, serial)
            && server.shell.as_ref().is_some_and(|sh| sh.is_floating(s));
        if valid {
            self.moving = Some(s);
            self.refresh_pointer(server, None);
        }
    }

    /// the mouse holds nothing.
    pub(crate) fn is_free(&self) -> bool {
        self.buttons.is_empty() && self.moving.is_none()
    }

    /// may the client start a drag with this press?
    pub(crate) fn can_drag(&self, c: *mut Client, serial: u32) -> bool {
        !self.buttons.is_empty() && self.moving.is_none() && self.pressed_with(c, serial)
    }

    /// drag started: the client leaves the mouse, and the surface underneath enters the drag.
    pub(crate) fn drag_started(&mut self, server: &mut Server) {
        self.refresh_pointer(server, None);
        self.refresh_constraint(server);
        if let Some(at) = self.position {
            drag::motion(server, at, 0);
        }
    }

    pub fn motion(&mut self, server: &mut Server, x: f64, y: f64, time: u32) {
        let Some((x, y)) = self.constrained(server, x, y) else {
            return;
        };
        if self.is_panning() {
            // the `relative` gives the motion; without it, the cursor is taken out of its place.
            if let Some((old_x, old_y)) = self.position.filter(|_| !self.can_constrain) {
                self.pan(server, x - old_x, y - old_y, time as u64 * 1000);
                self.position = Some((x, y));
            }
            return;
        }
        let old = self.position.replace((x, y));
        if old.is_some_and(|old| self.grab_motion(server, old, (x, y))) {
            return;
        }
        if let (Some(s), Some((old_x, old_y))) = (self.moving, old) {
            server.with_shell(|shell, _| shell.drag(s, x - old_x, y - old_y, (x, y)));
            server.core.dirty = 1;
            return;
        }
        if server.drag.is_some() {
            return drag::motion(server, (x, y), time);
        }
        server.hover_prompt(self.position);
        server.with_shell(|shell, _| shell.map_hover(x, y));
        server.hover_picker(self.position); // only when it moves: the arrows' selection stays
        // if focus moved to another window by keyboard, moving within the same window does not take focus back.
        let before = self.window_under();
        self.refresh_pointer(server, Some(time));
        self.crossed |= self.window_under() != before;
        self.follow_output(server, old);
        if server.lock.is_locked() {
            self.refresh_constraint(server);
            server.core.dirty = 1;
            return;
        }
        if let (Some(scroll), true, true) =
            (self.follow_mouse, self.crossed, self.buttons.is_empty())
            && popup::grab_owner(server).is_none()
            && !self.layer_has_keys(server)
        {
            self.crossed = false;
            if let Some(window) = self.window_under().filter(|&w| Some(w) != self.focus) {
                self.focus_window(server, window, scroll);
            }
        }
        self.refresh_constraint(server);
        // nothing whose look changes when passed over: only the cursor moved.
        let shell = server.shell.as_ref();
        let live = server.prompt.is_open()
            || server.picker.is_open()
            || shell.is_some_and(|s| s.is_map_open());
        server.core.dirty |= if live { 1 } else { POINTER };
    }

    /// the window or layer under the mouse; the one the menu stands on.
    fn window_under(&self) -> Option<*mut Surface> {
        let (s, ..) = self.pointer?;
        popup::window_of(tree::root_of(s))
    }

    /// pushing the mouse: the input source only knows relative motion, we move the cursor.
    pub fn travel(&mut self, server: &mut Server, d: Relative) {
        self.moved(server, d);
        self.carry_on(server, d);
        self.end_frame();
    }

    fn carry_on(&mut self, server: &mut Server, d: Relative) {
        if self.constraint(server).is_some() || self.is_panning() {
            return; // if locked it stops; if limited, `moved` carried it
        }
        if self.position.is_none() {
            self.enter_active_output(server);
        }
        let from = self.position.unwrap_or_default();
        let (mut x, mut y) = (from.0 + d.dx, from.1 + d.dy);
        if let Some(shell) = &server.shell {
            if !self.is_resizing() {
                let screens = shell.outputs().iter().map(|s| s.rect());
                (x, y) = self.barrier.step(screens, from, (d.dx, d.dy), d.time_us);
            }
            (x, y) = shell.nearest(self.position, x, y);
        }
        self.motion(server, x, y, (d.time_us / 1000) as u32);
    }

    /// puts the cursor in the middle of the active screen.
    pub(crate) fn enter_active_output(&mut self, server: &mut Server) {
        let shell = server.shell.as_ref();
        if let Some(s) = shell.and_then(|sh| sh.screen(sh.active_output()?)) {
            let [x, y, w, h] = s.rect().map(f64::from);
            self.position = Some(((x + w / 2.0).floor(), (y + h / 2.0).floor()));
            server.core.dirty = 1;
        }
    }

    /// switching to a window on another screen by keyboard or list: the cursor also goes to the middle of the window.
    /// if it stayed, its first movement would take focus back. nothing is touched on the same screen.
    pub(crate) fn follow_focus(&mut self, server: &mut Server) {
        let Some(shell) = &server.shell else { return };
        let on = self.position.and_then(|(x, y)| shell.output_at(x, y));
        if self.position.is_none() || on == shell.active_output() {
            return;
        }
        if self.constraint(server).is_some() {
            return;
        }
        let frame = shell.active_window().and_then(|w| shell.frame_of(w));
        match frame {
            Some([x, y, w, h]) => {
                let at = ((x + w / 2.0).floor(), (y + h / 2.0).floor());
                self.position = Some(shell.nearest(None, at.0, at.1));
                server.core.dirty = 1;
            }
            None => self.enter_active_output(server), // fullscreen or empty
        }
    }

    /// flies into the window clicked on the map: the cursor stays at its same spot. if it stayed over another
    /// window, its first movement would give that window focus.
    pub(crate) fn stay_over(&mut self, server: &mut Server, s: *mut Surface, part: (f64, f64)) {
        let Some(shell) = &server.shell else { return };
        if let Some([x, y, w, h]) = shell.frame_of(s) {
            let at = ((x + w * part.0).floor(), (y + h * part.1).floor());
            self.position = Some(shell.nearest(None, at.0, at.1));
            server.core.dirty = 1;
        } else {
            self.follow_focus(server); // fullscreen: it owns every place
        }
    }

    /// a screen that loses the cursor passes it to the nearest of the others.
    pub(crate) fn keep_inside(&mut self, server: &mut Server) {
        if let (Some((x, y)), Some(shell)) = (self.position, &server.shell) {
            self.position = Some(shell.nearest(None, x, y));
        }
    }

    /// if the cursor moved to another screen, focus moves too.
    fn follow_output(&mut self, server: &mut Server, old: Option<(f64, f64)>) {
        let Some(shell) = &server.shell else { return };
        let at = |p: Option<(f64, f64)>| p.and_then(|(x, y)| shell.output_at(x, y));
        let to = at(self.position).filter(|&id| Some(id) != at(old));
        let free = self.follow_mouse.is_some()
            && self.buttons.is_empty()
            && popup::grab_owner(server).is_none()
            && !self.layer_has_keys(server);
        if let Some(id) = to.filter(|_| free) {
            self.focus_screen(server, id);
        }
    }

    fn focus_screen(&mut self, server: &mut Server, id: OutputId) {
        if server.with_shell(|shell, _| shell.focus_output(id)) == Some(true) {
            server.core.dirty |= 1;
            self.refresh(server);
        }
    }

    /// while the keyboard is in a layer, the mouse does not change window focus.
    pub(crate) fn layer_has_keys(&self, server: &Server) -> bool {
        let shell = server.shell.as_ref();
        self.layer_focus.is_some() || shell.is_some_and(|sh| sh.exclusive_layer().is_some())
    }

    /// a clicked surface that is a layer wanting the keyboard takes it; clicking a window or empty space
    /// gives the keyboard back to the windows.
    fn click_layer(&mut self, server: &mut Server) {
        let root = self
            .pointer
            .and_then(|(s, ..)| popup::window_of(tree::root_of(s)));
        let shell = server.shell.as_ref();
        let is_layer = root.is_some_and(|r| crate::layer::of(r).is_some());
        if !is_layer {
            self.layer_focus = None;
        } else if let Some(r) = root.filter(|&r| shell.is_some_and(|sh| sh.can_focus_layer(r))) {
            self.layer_focus = Some(r);
        }
        self.refresh_keyboard(server);
    }

    fn focus_window(&mut self, server: &mut Server, s: *mut Surface, max_scroll: f64) {
        if server.with_shell(|shell, _| shell.focus(s, max_scroll)) == Some(true) {
            server.core.dirty |= 1; // columns may slide
            self.refresh(server);
        }
    }

    /// terminal gone: held buttons count as released; the cursor stays in place.
    pub(crate) fn release_buttons(&mut self, server: &mut Server) {
        let at = self.position;
        self.pointer_left(server);
        self.position = at;
    }

    /// the cursor left the screen.
    pub fn pointer_left(&mut self, server: &mut Server) {
        drag::cancel(server);
        self.position = None;
        self.moving = None;
        self.buttons.clear();
        self.refresh_pointer(server, None);
        self.refresh_constraint(server);
        server.core.dirty = 1;
    }

    pub fn button(&mut self, server: &mut Server, button: u32, pressed: bool, time: u32) {
        // buttons from a motion that started before a question or picker opened go to it.
        let free = self.buttons.is_empty() && self.grab.is_none();
        if free && server.click_prompt(self.position, button, pressed) {
            return;
        }
        if self.grab_button(server, button, pressed) {
            return;
        }
        self.refresh_pointer(server, Some(time)); // so the client knows the right place clicked
        let owner = popup::grab_owner(server).map(|g| g.0);
        let under = self.pointer.map(|p| unsafe { (*p.0).client });
        if pressed && owner.is_some() && owner != under {
            // clicked outside: the menu closes, and the click also goes to the window underneath.
            self.dismiss_popups(server);
        }
        let known = self.buttons.iter().position(|&b| b == button);
        match (pressed, known) {
            (true, None) => {
                if self.buttons.is_empty() {
                    let shell = server.shell.as_ref();
                    let at = self.position.and_then(|(x, y)| shell?.output_at(x, y));
                    if let Some(id) = at {
                        self.focus_screen(server, id);
                    }
                    self.click_layer(server);
                }
                if let (true, Some((s, ..))) = (self.buttons.is_empty(), self.pointer)
                    && !server.lock.is_locked()
                    && let Some(window) = popup::window_of(tree::root_of(s))
                {
                    self.focus_window(server, window, f64::INFINITY);
                }
                self.buttons.push(button);
            }
            (false, Some(at)) => {
                self.buttons.swap_remove(at);
                if server.drag.is_some() {
                    if self.buttons.is_empty() {
                        drag::finish_drag(server);
                        self.refresh_pointer(server, Some(time));
                    }
                    return; // the client left the mouse at the start of the drag
                }
                if self.moving.is_some() {
                    if self.buttons.is_empty() {
                        self.moving = None;
                        self.refresh_pointer(server, Some(time));
                    }
                    return; // the client left the mouse at the start of the drag
                }
            }
            _ => return, // a button we did not see pressed, or a repeat
        }
        let args = [server.next_serial(), time, button, pressed as u32];
        if let Some((s, ..)) = self.pointer {
            self.remember_input(unsafe { (*s).client }, args[0]);
            if pressed {
                self.remember_press(s, args[0]);
            } else {
                self.remember_release(s, args[0]);
            }
        }
        self.to_pointer(ev::wl_pointer::BUTTON, &args.map(Arg::from));
        self.frame();
        self.refresh_pointer(server, Some(time)); // the drag may be over
    }

    pub fn axis(&mut self, server: &mut Server, scroll: Scroll, time: u32) {
        self.refresh_pointer(server, Some(time));
        let Some((s, ..)) = self.pointer else {
            return;
        };
        if backed_up(s) {
            return;
        }
        const VERTICAL: u32 = 0;
        const HORIZONTAL: u32 = 1;
        let wheel = scroll.steps_x != 0 || scroll.steps_y != 0;
        for d in Self::devices(&self.pointers, s) {
            let version = unsafe {
                zp_object_get(d.client, d.id)
                    .as_ref()
                    .map_or(0, |o| o.version)
            };
            let send = |ev, args: &[Arg]| unsafe { event(d.client, d.id, ev, args) };
            if version >= 5 {
                const WHEEL: u32 = 0;
                const FINGER: u32 = 1;
                let source = if wheel { WHEEL } else { FINGER };
                send(ev::wl_pointer::AXIS_SOURCE, &[source.into()]);
            }
            for (axis, value, steps, stop) in [
                (HORIZONTAL, scroll.horizontal, scroll.steps_x, scroll.stop_x),
                (VERTICAL, scroll.vertical, scroll.steps_y, scroll.stop_y),
            ] {
                if version >= 5 && steps != 0 {
                    send(ev::wl_pointer::AXIS_DISCRETE, &[axis.into(), steps.into()]);
                }
                if value != 0.0 {
                    send(
                        ev::wl_pointer::AXIS,
                        &[time.into(), axis.into(), fixed(value)],
                    );
                }
                if version >= 5 && stop {
                    send(ev::wl_pointer::AXIS_STOP, &[time.into(), axis.into()]);
                }
            }
        }
        self.frame();
    }

    pub fn position(&self) -> Option<(f64, f64)> {
        self.position
    }

    /// modifiers the shortcuts look at.
    pub fn held(&self) -> Mods {
        self.keyboard.held()
    }

    // ---- lifetimes ----

    /// surface being destroyed; its name is no longer referred to.
    pub(crate) fn forget_surface(&mut self, server: &mut Server, s: *mut Surface) {
        self.grab_forget(s);
        if self.layer_focus == Some(s) {
            self.layer_focus = None;
        }
        let window = self.focus.filter(|&f| f != s);
        if self.keys_to == Some(s) {
            self.leave(server);
            self.focus = window;
            if window.is_some() {
                self.refresh_keyboard(server); // the panel is gone: keys go to the window at once
            }
        }
        if self.focus == Some(s) {
            self.focus = None; // if the keyboard is on a panel it stays there
        }
        if self.moving == Some(s) {
            self.moving = None;
            self.buttons.clear();
        }
        if self.pointer.is_some_and(|p| p.0 == s) {
            let args = [server.next_serial().into(), unsafe { (*s).id }.into()];
            self.to_pointer(ev::wl_pointer::LEAVE, &args);
            self.frame();
            self.pointer = None;
            self.buttons.clear();
            self.cursor = Cursor::Shape(1);
        }
        if matches!(self.cursor, Cursor::Surface(c, ..) if c == s) {
            self.cursor = Cursor::Hidden;
        }
        server.core.dirty = 1; // focus goes to the next window
    }

    pub(crate) fn forget_client(&mut self, c: *mut Client) {
        self.keyboards.retain(|d| d.client != c);
        self.pointers.retain(|d| d.client != c);
        self.relatives.retain(|d| d.client != c);
    }
}

impl Server {
    /// uses `seat` together with the server.
    pub fn with_seat<T>(&mut self, f: impl FnOnce(&mut Seat, &mut Server) -> T) -> Option<T> {
        let mut seat = self.seat.take()?;
        let out = f(&mut seat, self);
        self.seat = Some(seat);
        Some(out)
    }
}

pub(crate) unsafe fn bind(c: *mut Client, id: u32) {
    const POINTER: u32 = 1;
    const KEYBOARD: u32 = 2;
    unsafe {
        event(
            c,
            id,
            ev::wl_seat::CAPABILITIES,
            &[(POINTER | KEYBOARD).into()],
        );
        if (*zp_object_get(c, id)).version >= 2 {
            event(c, id, ev::wl_seat::NAME, &[c"seat0".into()]);
        }
    }
}

pub(crate) unsafe extern "C" fn get_pointer(c: *mut Client, id: u32, args: *const Arg) -> i32 {
    unsafe {
        let new_id = (*args).v as u32;
        let version = (*zp_object_get(c, id)).version;
        if let Err(e) = add_object(c, new_id, &WL_POINTER, version, 0) {
            return e;
        }
        server_of(c).with_seat(|seat, _| {
            let d = Device {
                client: c,
                id: new_id,
            };
            seat.pointers.push(d);
            // if the mouse is already over this client, it must not miss input.
            if let Some((s, x, y)) = seat.pointer.filter(|p| (*p.0).client == c) {
                let args = [seat.enter_serial.into(), (*s).id.into(), fixed(x), fixed(y)];
                event(c, new_id, ev::wl_pointer::ENTER, &args);
                if version >= 5 {
                    event(c, new_id, ev::wl_pointer::FRAME, &[]);
                }
            }
        });
    }
    0
}

pub(crate) unsafe extern "C" fn get_keyboard(c: *mut Client, id: u32, args: *const Arg) -> i32 {
    unsafe {
        let new_id = (*args).v as u32;
        let version = (*zp_object_get(c, id)).version;
        if let Err(e) = add_object(c, new_id, &WL_KEYBOARD, version, 0) {
            return e;
        }
        server_of(c).with_seat(|seat, server| {
            let d = Device {
                client: c,
                id: new_id,
            };
            seat.introduce(d);
            seat.keyboards.push(d);
            if let Some(s) = seat.keys_to.filter(|s| (**s).client == c) {
                seat.enter_device(server, d, s);
                seat.send_modifiers(server);
            }
        });
    }
    0
}

/// no touchscreen, and that was reported.
pub(crate) unsafe extern "C" fn get_touch(c: *mut Client, id: u32, _: *const Arg) -> i32 {
    const MISSING_CAPABILITY: u32 = 0;
    unsafe { zp_post_error(c, id, MISSING_CAPABILITY, c"seat has no touch".as_ptr()) }
}

pub(crate) unsafe extern "C" fn release_device(c: *mut Client, id: u32, _: *const Arg) -> i32 {
    unsafe {
        server_of(c).with_seat(|seat, _| {
            let gone = Device { client: c, id };
            seat.keyboards.retain(|d| *d != gone);
            seat.pointers.retain(|d| *d != gone);
        });
    }
    0
}

/// only the client with mouse focus can change the cursor, with the serial of the last input.
unsafe fn change_cursor(c: *mut Client, serial: u32, cursor: Cursor) {
    unsafe {
        server_of(c).with_seat(|seat, server| {
            let inside = seat.pointer.is_some_and(|p| (*p.0).client == c);
            if inside && serial == seat.enter_serial {
                seat.cursor = cursor;
                server.core.dirty = 1;
            }
        });
    }
}

pub(crate) unsafe extern "C" fn set_cursor(c: *mut Client, _: u32, args: *const Arg) -> i32 {
    unsafe {
        let args = &*args.cast::<[Arg; 4]>();
        let surface = args[1].len as *mut Surface;
        let cursor = if surface.is_null() {
            Cursor::Hidden
        } else {
            Cursor::Surface(surface, args[2].v as i32, args[3].v as i32)
        };
        change_cursor(c, args[0].v as u32, cursor);
    }
    0
}

pub(crate) unsafe extern "C" fn get_shape_device(c: *mut Client, _: u32, args: *const Arg) -> i32 {
    match unsafe { add_object(c, (*args).v as u32, &WP_CURSOR_SHAPE_DEVICE_V1, 1, 0) } {
        Ok(()) => 0,
        Err(e) => e,
    }
}

pub(crate) unsafe extern "C" fn set_shape(c: *mut Client, id: u32, args: *const Arg) -> i32 {
    unsafe {
        let args = &*args.cast::<[Arg; 2]>();
        let shape = args[1].v as u32;
        const INVALID_SHAPE: u32 = 1;
        if !(1..=34).contains(&shape) {
            return zp_post_error(c, id, INVALID_SHAPE, c"unknown cursor shape".as_ptr());
        }
        change_cursor(c, args[0].v as u32, Cursor::Shape(shape));
    }
    0
}
