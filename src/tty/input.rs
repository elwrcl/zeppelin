//! keyboard, mouse and touchscreen: `libinput`.

use super::seat::Session;
use crate::config::{Accel, Click, InputConfig, PointerConfig};
use crate::input::{HostInput, Wheel, finger};
use crate::keyboard::Leds;
use crate::seat::{Relative, Scroll};
use input::event::keyboard::{KeyState, KeyboardEventTrait};
use input::event::pointer::{Axis, ButtonState, PointerEventTrait, PointerScrollEvent};
use input::event::switch::{Switch, SwitchState};
use input::event::{DeviceEvent, EventTrait, KeyboardEvent, PointerEvent, SwitchEvent};
use input::{
    AccelProfile, ClickMethod, Device, DeviceCapability, Event, Led, Libinput, LibinputInterface,
    SendEventsMode,
};
use std::os::fd::{AsRawFd, OwnedFd, RawFd};
use std::path::Path;

struct Opener(Session);

impl LibinputInterface for Opener {
    fn open_restricted(&mut self, path: &Path, _flags: i32) -> Result<OwnedFd, i32> {
        self.0.open_device(path).inspect_err(|&e| {
            let e = std::io::Error::from_raw_os_error(e);
            eprintln!("zeppelin: {}: {e}", path.display());
        })
    }

    fn close_restricted(&mut self, fd: OwnedFd) {
        self.0.close_device(fd);
    }
}

/// what one event produces: an input or the lid's new state.
#[derive(Debug, PartialEq)]
pub enum Seen {
    Input(HostInput),
    LidClosed(bool),
}

pub struct Input {
    context: Libinput,
    devices: Vec<Device>,
    config: InputConfig,
    wheel: Wheel,
    leds: Leds,
}

fn is_touchpad(d: &Device) -> bool {
    d.config_tap_finger_count() > 0
}

impl Input {
    pub fn open(session: &Session, config: &InputConfig) -> Result<Input, String> {
        let mut context = Libinput::new_with_udev(Opener(session.clone()));
        let seat = std::env::var("XDG_SEAT").unwrap_or_else(|_| "seat0".into());
        context
            .udev_assign_seat(&seat)
            .map_err(|()| format!("cannot watch input devices of {seat}"))?;
        Ok(Input {
            context,
            devices: Vec::new(),
            config: config.clone(),
            wheel: Wheel::default(),
            leds: Leds::default(),
        })
    }

    pub fn fd(&self) -> RawFd {
        self.context.as_raw_fd()
    }

    /// the terminal is going away: the devices close.
    pub fn suspend(&mut self) {
        self.context.suspend();
    }

    pub fn resume(&mut self) {
        if self.context.resume().is_err() {
            eprintln!("zeppelin: cannot reopen input devices");
        }
    }

    pub fn configure(&mut self, config: &InputConfig) {
        self.config = config.clone();
        for d in &mut self.devices {
            apply(d, config);
        }
    }

    /// keyboard lights; if changed, written to the devices.
    pub fn show_leds(&mut self, leds: Leds) {
        if self.leds != leds {
            self.leds = leds;
            for d in &mut self.devices {
                d.led_update(bits(leds));
            }
        }
    }

    /// Bekleyen olaylar.
    pub fn read(&mut self) -> Result<Vec<Seen>, String> {
        self.context
            .dispatch()
            .map_err(|e| format!("input devices: {e}"))?;
        let mut out = Vec::new();
        for event in self.context.by_ref() {
            match event {
                Event::Device(DeviceEvent::Added(e)) => {
                    let mut d = e.device();
                    apply(&mut d, &self.config);
                    if d.has_capability(DeviceCapability::Keyboard) {
                        d.led_update(bits(self.leds));
                    }
                    if d.switch_has_switch(Switch::Lid) == Ok(true) {
                        // only the closed lid is reported; the event comes right after it.
                        out.push(Seen::LidClosed(false));
                    }
                    self.devices.push(d);
                }
                Event::Device(DeviceEvent::Removed(e)) => {
                    let gone = e.device();
                    self.devices.retain(|d| *d != gone);
                }
                e => out.extend(translate(&e, &self.config, &mut self.wheel)),
            }
        }
        Ok(out)
    }
}

fn bits(leds: Leds) -> Led {
    let mut out = Led::empty();
    out.set(Led::CAPSLOCK, leds.caps);
    out.set(Led::NUMLOCK, leds.num);
    out.set(Led::SCROLLLOCK, leds.scroll);
    out
}

/// gives a setting to the device. settings it doesn't support are silently skipped.
fn apply(d: &mut Device, config: &InputConfig) {
    let pad = is_touchpad(d);
    if !pad && !d.has_capability(DeviceCapability::Pointer) {
        return;
    }
    let c: &PointerConfig = if pad { &config.touchpad } else { &config.mouse };
    let mode = match c.off {
        true => SendEventsMode::DISABLED,
        false => SendEventsMode::ENABLED,
    };
    let _ = d.config_send_events_set_mode(mode);
    if pad {
        let _ = d.config_tap_set_enabled(c.tap);
        let _ = d.config_dwt_set_enabled(c.dwt);
    }
    let _ = d.config_scroll_set_natural_scroll_enabled(c.natural_scroll);
    let _ = d.config_left_handed_set(c.left_handed);
    let _ = d.config_accel_set_speed(c.accel_speed);
    let click = match c.click {
        Some(Click::Finger) => Some(ClickMethod::Clickfinger),
        Some(Click::Areas) => Some(ClickMethod::ButtonAreas),
        None => d.config_click_default_method(),
    };
    if let Some(m) = click {
        let _ = d.config_click_set_method(m);
    }
    let profile = match c.accel_profile {
        Some(Accel::Flat) => Some(AccelProfile::Flat),
        Some(Accel::Adaptive) => Some(AccelProfile::Adaptive),
        None => d.config_accel_default_profile(),
    };
    if let Some(p) = profile {
        let _ = d.config_accel_set_profile(p);
    }
}

/// what a libinput event becomes for the server.
fn translate(event: &Event, config: &InputConfig, wheel: &mut Wheel) -> Option<Seen> {
    let input = match event {
        Event::Keyboard(KeyboardEvent::Key(e)) => {
            HostInput::Key(e.key(), e.key_state() == KeyState::Pressed, e.time())
        }
        Event::Pointer(e) => pointer(e, config, wheel)?,
        Event::Switch(SwitchEvent::Toggle(e)) if e.switch() == Some(Switch::Lid) => {
            return Some(Seen::LidClosed(e.switch_state() == SwitchState::On));
        }
        _ => return None,
    };
    Some(Seen::Input(input))
}

fn pointer(event: &PointerEvent, config: &InputConfig, wheel: &mut Wheel) -> Option<HostInput> {
    let time = event.time();
    let scroll = |s: Scroll| (s != Scroll::default()).then_some(HostInput::Scroll(s, time));
    Some(match event {
        PointerEvent::Motion(e) => HostInput::Travel(Relative {
            dx: e.dx(),
            dy: e.dy(),
            raw_dx: e.dx_unaccelerated(),
            raw_dy: e.dy_unaccelerated(),
            time_us: e.time_usec(),
        }),
        PointerEvent::MotionAbsolute(e) => HostInput::Place(
            e.absolute_x_transformed(1),
            e.absolute_y_transformed(1),
            time,
        ),
        PointerEvent::Button(e) => {
            HostInput::Button(e.button(), e.button_state() == ButtonState::Pressed, time)
        }
        PointerEvent::ScrollWheel(e) => {
            let of = |a| {
                if e.has_axis(a) {
                    e.scroll_value_v120(a)
                } else {
                    0.0
                }
            };
            let v120 = (of(Axis::Horizontal), of(Axis::Vertical));
            return scroll(wheel.turn(v120, config.mouse.scroll_factor));
        }
        PointerEvent::ScrollFinger(e) => {
            let of = |a| e.has_axis(a).then(|| e.scroll_value(a));
            let moved = (of(Axis::Horizontal), of(Axis::Vertical));
            return scroll(finger(moved, config.touchpad.scroll_factor));
        }
        PointerEvent::ScrollContinuous(e) => {
            let of = |a| e.has_axis(a).then(|| e.scroll_value(a));
            let moved = (of(Axis::Horizontal), of(Axis::Vertical));
            return scroll(finger(moved, config.mouse.scroll_factor));
        }
        _ => return None,
    })
}
