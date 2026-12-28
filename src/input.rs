//! common input for the backends: wherever it comes from, the server gets it the same way.

use crate::seat::{Relative, Scroll};
use crate::server::Server;

/// an input event. keys and buttons are evdev codes, time is in milliseconds.
#[derive(Clone, Debug, PartialEq)]
pub enum HostInput {
    /// keyboard came to us; with the keys pressed at that moment.
    KeysEnter(Vec<u32>),
    KeysLeave,
    Key(u32, bool, u32),
    /// place on the common plane.
    Motion(f64, f64, u32),
    /// only news: the outer compositor moves the cursor.
    Relative(Relative),
    /// we move the cursor.
    Travel(Relative),
    /// a device that reports absolute position: the ratio of the active screen (0..1).
    Place(f64, f64, u32),
    PointerLeave,
    Button(u32, bool, u32),
    Scroll(Scroll, u32),
}

/// what the keys that come first want.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Urgent {
    /// switch to the given virtual terminal.
    Switch(i32),
    Quit,
}

/// `Ctrl+Alt+F1..F12` and `Ctrl+Alt+Backspace`. they look at evdev codes: keyboard layout,
/// shortcuts, prompts and a locked mouse cannot change them.
#[derive(Default)]
pub struct Emergency {
    held: Vec<u32>,
    /// the presses we swallowed; their releases don't go to the client either.
    swallowed: Vec<u32>,
}

impl Emergency {
    /// `Some` if the key is ours; what's inside is the work to do.
    fn key(&mut self, code: u32, pressed: bool) -> Option<Option<Urgent>> {
        const CTRL: [u32; 2] = [29, 97];
        const ALT: u32 = 56;
        const BACKSPACE: u32 = 14;
        if !pressed {
            self.held.retain(|&k| k != code);
            let at = self.swallowed.iter().position(|&k| k == code)?;
            self.swallowed.swap_remove(at);
            return Some(None);
        }
        let on = |k: u32| self.held.contains(&k);
        let urgent = match code {
            _ if !(CTRL.into_iter().any(on) && on(ALT)) => None,
            BACKSPACE => Some(Urgent::Quit),
            59..=68 => Some(Urgent::Switch(code as i32 - 58)), // F1..F10
            87 | 88 => Some(Urgent::Switch(code as i32 - 76)), // F11, F12
            _ => None,
        };
        if urgent.is_some() {
            self.swallowed.push(code);
            return Some(urgent);
        }
        if !on(code) {
            self.held.push(code);
        }
        None
    }

    /// session gone: we won't see the keys being released.
    pub fn clear(&mut self) {
        self.held.clear();
        self.swallowed.clear();
    }
}

/// gives the event to the server. emergency keys never go to the server; they return what they want.
pub fn route(server: &mut Server, keys: &mut Emergency, input: HostInput) -> Option<Urgent> {
    if let HostInput::Key(code, pressed, _) = input
        && let Some(urgent) = keys.key(code, pressed)
    {
        return urgent;
    }
    if server.wakes(&input) {
        server.touched();
        if let HostInput::Key(code, ..) = input {
            keys.swallowed.push(code);
        }
        return None;
    }
    deliver(server, input);
    None
}

pub fn deliver(server: &mut Server, input: HostInput) {
    if !matches!(
        input,
        HostInput::KeysEnter(_) | HostInput::KeysLeave | HostInput::PointerLeave
    ) {
        server.touched();
    }
    match input {
        HostInput::KeysEnter(held) => {
            server.with_seat(|seat, server| seat.focus_gained(server, &held));
        }
        HostInput::KeysLeave => server.input_lost(),
        HostInput::Key(code, pressed, time) => server.input_key(code, pressed, time),
        HostInput::Motion(x, y, time) => {
            server.with_seat(|seat, server| seat.motion(server, x, y, time));
        }
        HostInput::Relative(d) => {
            server.with_seat(|seat, server| seat.relative(server, d));
        }
        HostInput::Travel(d) => {
            server.with_seat(|seat, server| seat.travel(server, d));
        }
        HostInput::Place(x, y, time) => {
            let at = server.shell.as_ref().map(|s| s.active_screen().rect());
            if let Some([l, t, w, h]) = at.map(|r| r.map(f64::from)) {
                let (x, y) = (l + x * (w - 1.0), t + y * (h - 1.0));
                server.with_seat(|seat, server| seat.motion(server, x, y, time));
            }
        }
        HostInput::PointerLeave => {
            server.with_seat(|seat, server| seat.pointer_left(server));
        }
        HostInput::Button(button, pressed, time) => {
            server.with_seat(|seat, server| seat.button(server, button, pressed, time));
        }
        HostInput::Scroll(scroll, time) => server.input_scroll(scroll, time),
    }
}

/// pixels one wheel notch scrolls; the same as libinput's degree.
const NOTCH: f64 = 15.0;

/// a wheel that counts its notches as multiples of 120. a high-resolution wheel notch
/// reports in pieces; a step counts only when complete.
#[derive(Default)]
pub struct Wheel {
    /// horizontal, vertical: the piece that isn't a step yet.
    rest: (f64, f64),
}

impl Wheel {
    /// `(horizontal, vertical)`, one notch per 120.
    pub fn turn(&mut self, v120: (f64, f64), factor: f64) -> Scroll {
        let steps = |rest: &mut f64, v: f64| {
            if *rest * v < 0.0 {
                *rest = 0.0; // direction changed
            }
            let all = *rest + v;
            let steps = (all / 120.0).trunc();
            *rest = all - steps * 120.0;
            steps as i32
        };
        Scroll {
            horizontal: v120.0 / 120.0 * NOTCH * factor,
            vertical: v120.1 / 120.0 * NOTCH * factor,
            steps_x: steps(&mut self.rest.0, v120.0),
            steps_y: steps(&mut self.rest.1, v120.1),
            ..Scroll::default()
        }
    }
}

/// touch scrolling, in pixels. an axis not in the event is `None`; zero means the finger lifted.
pub fn finger((x, y): (Option<f64>, Option<f64>), factor: f64) -> Scroll {
    Scroll {
        horizontal: x.unwrap_or(0.0) * factor,
        vertical: y.unwrap_or(0.0) * factor,
        stop_x: x == Some(0.0),
        stop_y: y == Some(0.0),
        ..Scroll::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wheel_and_finger_scroll() {
        let mut w = Wheel::default();
        let s = w.turn((0.0, 120.0), 1.0);
        assert_eq!(
            (s.vertical, s.steps_y, s.horizontal, s.steps_x),
            (15.0, 1, 0.0, 0)
        );
        // quarter notches: pixels right away, the step when complete.
        let steps = |w: &mut Wheel| w.turn((0.0, -30.0), 1.0).steps_y;
        assert_eq!(
            [steps(&mut w), steps(&mut w), steps(&mut w), steps(&mut w)],
            [0, 0, 0, -1]
        );
        // when the direction changes, the old piece doesn't count.
        w.turn((0.0, 90.0), 1.0);
        assert_eq!(w.turn((0.0, -120.0), 1.0).steps_y, -1);
        assert_eq!(w.turn((240.0, 0.0), 1.0).steps_x, 2);

        let s = finger((Some(3.0), None), 1.0);
        assert_eq!(
            (s.horizontal, s.stop_x, s.vertical, s.stop_y),
            (3.0, false, 0.0, false)
        );
        assert_eq!((s.steps_x, s.steps_y), (0, 0));
        let s = finger((Some(0.0), Some(0.0)), 1.0);
        assert!(s.stop_x && s.stop_y, "finger lifted");
    }

    #[test]
    fn natural_scroll_and_factor() {
        let text = r#"input {
            touchpad { tap; natural-scroll; click-method "clickfinger"; scroll-factor 0.5; }
            mouse { accel-speed 0.0; accel-profile "flat"; }
        }"#;
        let (c, warnings) = crate::config::Config::parse(text).unwrap();
        assert_eq!(warnings, [""; 0]);
        use crate::config::{Accel, Click};
        let (pad, mouse) = (&c.input.touchpad, &c.input.mouse);
        assert!(pad.tap && pad.natural_scroll && !mouse.natural_scroll);
        assert_eq!(
            (pad.click, mouse.accel_profile),
            (Some(Click::Finger), Some(Accel::Flat))
        );
        assert_eq!(finger((None, Some(8.0)), pad.scroll_factor).vertical, 4.0);
        let s = Wheel::default().turn((0.0, 120.0), 2.0);
        assert_eq!(
            (s.vertical, s.steps_y),
            (30.0, 1),
            "a multiplier does not change the number of steps"
        );
    }

    const CTRL: u32 = 29;
    const ALT: u32 = 56;
    const BACKSPACE: u32 = 14;

    #[test]
    fn emergency_keys_need_both_modifiers() {
        let mut e = Emergency::default();
        assert_eq!(e.key(60, true), None, "only F2");
        assert_eq!(e.key(60, false), None);
        assert_eq!(e.key(CTRL, true), None);
        assert_eq!(e.key(60, true), None);
        e.key(60, false);
        assert_eq!(e.key(ALT, true), None);
        assert_eq!(e.key(60, true), Some(Some(Urgent::Switch(2))));
        assert_eq!(e.key(60, false), Some(None), "its release is not visible either");
        assert_eq!(e.key(88, true), Some(Some(Urgent::Switch(12))));
        assert_eq!(e.key(BACKSPACE, true), Some(Some(Urgent::Quit)));
        e.clear();
        assert_eq!(e.key(59, true), None);
    }
}
