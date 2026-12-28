//! with `Mod` held, the mouse: the middle button moves columns and workspaces around, the right
//! button resizes, the left button moves. while the motion runs, clients don't see the mouse; `Mod`
//! releasing it still keeps it going until the button is released.

use crate::abi::Surface;
use crate::layer::{self, Layer};
use crate::popup;
use crate::screens::OutputId;
use crate::seat::{Cursor, Seat};
use crate::server::Server;
use crate::stats::now_ns;
use crate::tree;

const LEFT: u32 = 0x110;
const RIGHT: u32 = 0x111;
const MIDDLE: u32 = 0x112;

/// the direction of a move is decided at this many pixels; only then is the window taken out.
const DECIDE: f64 = 8.0;
/// the speed at release is measured over this range.
const TRAIL_US: u64 = 150_000;
/// a released view keeps going for this many more seconds at its speed.
const GLIDE_S: f64 = 1.0 / 3.0;

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Axis {
    Columns,
    Workspaces,
}

/// the held edges of a window; `None`: the size doesn't change on that axis.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct Edges {
    pub right: Option<bool>,
    pub bottom: Option<bool>,
}

enum Kind {
    Pan {
        output: OutputId,
        axis: Option<Axis>,
        /// motion collected until the direction is known.
        moved: (f64, f64),
        /// the last motions: time (µs) and pixels along the direction.
        trail: Vec<(u64, f64)>,
    },
    Resize(*mut Surface, Edges),
    /// the second: the point pressed; `None` if the window was taken out of its place.
    Move(*mut Surface, Option<(f64, f64)>),
    /// an empty place on the map was held. released without a set path, it's a click.
    MapPan {
        click: bool,
        moved: (f64, f64),
        panning: bool,
    },
    /// the window on the map was pressed.
    MapPress(*mut Surface, (f64, f64)),
    MapCarry(*mut Surface),
    /// its window is gone; only waiting for the button to be released.
    Idle,
}

pub(crate) struct Grab {
    button: u32,
    kind: Kind,
}

/// the third the point fell in: the start edge, the middle, or the end edge.
fn third(at: f64, size: f64) -> Option<bool> {
    match at / size.max(1.0) * 3.0 {
        t if t < 1.0 => Some(false),
        t if t >= 2.0 => Some(true),
        _ => None,
    }
}

impl Seat {
    /// the view is being moved: the cursor must stay in place and the motion must be unlimited.
    pub(crate) fn is_panning(&self) -> bool {
        matches!(&self.grab, Some(g) if matches!(g.kind, Kind::Pan { .. } | Kind::MapPan { .. }))
    }

    pub(crate) fn is_resizing(&self) -> bool {
        matches!(&self.grab, Some(g) if matches!(g.kind, Kind::Resize(..)))
    }

    /// `true` if the press started a motion or matched a running one: clients
    /// don't see it.
    pub(crate) fn grab_button(&mut self, server: &mut Server, button: u32, down: bool) -> bool {
        if let Some(g) = &self.grab {
            if !down && g.button == button {
                self.end_grab(server, true);
            }
            return true;
        }
        if down && self.press_map(server, button) {
            return true;
        }
        let held = self.keyboard.held();
        let ready = match self.main {
            crate::binds::MainMod::Alt => held.alt,
            crate::binds::MainMod::Super => held.super_,
        };
        let free = self.is_free() && self.constraint(server).is_none() && !server.lock.is_locked();
        if !(down && ready && free && [LEFT, RIGHT, MIDDLE].contains(&button)) {
            return false;
        }
        self.dismiss_popups(server);
        let under = self.hovered().map(tree::root_of).and_then(popup::window_of);
        let layer = under.and_then(layer::of).map(|l| l.layer());
        if layer.is_some_and(|l| l >= Layer::Top) {
            return false;
        }
        let Some(at) = self.position() else {
            return false;
        };
        let shell = server.shell.as_ref();
        let Some(output) = shell.and_then(|s| s.output_at(at.0, at.1)) else {
            return false;
        };
        let window = under.filter(|_| layer.is_none());
        let kind = match (button, window) {
            (MIDDLE, _) => Kind::Pan {
                output,
                axis: None,
                moved: (0.0, 0.0),
                trail: Vec::new(),
            },
            (_, None) => return false,
            (_, Some(w)) => {
                let size = shell.and_then(|s| s.frame_of(w));
                let Some([x, y, width, height]) = size else {
                    return false; // fullscreen
                };
                if button == LEFT {
                    let floats = shell.is_some_and(|s| s.is_floating(w));
                    Kind::Move(w, (!floats).then_some(at))
                } else {
                    let floats = shell.is_some_and(|s| s.is_floating(w));
                    let stacked = shell.is_some_and(|s| s.is_stacked(w));
                    let edges = Edges {
                        right: third(at.0 - x, width),
                        bottom: third(at.1 - y, height).filter(|_| floats || stacked),
                    };
                    Kind::Resize(w, edges)
                }
            }
        };
        if let Kind::Resize(w, _) | Kind::Move(w, _) = kind {
            server.with_shell(|shell, _| shell.focus(w, f64::INFINITY));
        } else {
            server.with_shell(|shell, _| shell.focus_output(output));
        }
        self.grab = Some(Grab { button, kind });
        self.refresh(server);
        const GRABBING: u32 = 17;
        self.cursor = Cursor::Shape(GRABBING);
        server.core.dirty = 1;
        true
    }

    /// ends the motion. `glide`: the moved view keeps going a bit more at its speed.
    pub(crate) fn end_grab(&mut self, server: &mut Server, glide: bool) {
        let Some(g) = self.grab.take() else { return };
        match g.kind {
            Kind::Pan {
                output,
                axis: Some(axis),
                trail,
                ..
            } => {
                let now = now_ns() / 1000;
                let recent = |t: &&(u64, f64)| now.saturating_sub(t.0) < TRAIL_US;
                let moved: f64 = trail.iter().filter(recent).map(|t| t.1).sum();
                let speed = moved / (TRAIL_US as f64 / 1e6);
                let rest = if glide { speed * GLIDE_S } else { 0.0 };
                server.with_shell(|shell, _| shell.end_pan(output, axis, rest));
            }
            Kind::Resize(w, _) => {
                server.with_shell(|shell, _| shell.end_resize(w));
            }
            Kind::Move(..) => {
                server.with_shell(|shell, _| shell.land());
            }
            Kind::MapCarry(_) => {
                server.with_shell(|shell, _| shell.drop_carry());
            }
            Kind::MapPress(w, _) if glide => {
                self.fly(server, w);
                return;
            }
            Kind::MapPan {
                click: true,
                panning: false,
                ..
            } if glide => {
                if let Some((x, y)) = self.position() {
                    server.with_shell(|shell, _| shell.map_click(x, y));
                }
            }
            _ => {}
        }
        self.cursor = Cursor::Shape(1);
        server.core.dirty = 1;
        self.refresh(server);
    }

    // ---- harita ----

    /// `true` if the map took this press.
    fn press_map(&mut self, server: &mut Server, button: u32) -> bool {
        let shell = server.shell.as_ref().filter(|_| !server.lock.is_locked());
        let Some((x, y)) = self.position().filter(|_| self.is_free()) else {
            return false;
        };
        let Some(under) = shell.and_then(|s| s.map_under(x, y)) else {
            return false;
        };
        let trail = shell.is_some_and(|s| s.has_trail());
        let kind = match (button, under) {
            (LEFT, Some(w)) => Kind::MapPress(w, (x, y)),
            _ if trail => Kind::Idle,
            _ => Kind::MapPan {
                click: button == LEFT,
                moved: (0.0, 0.0),
                panning: false,
            },
        };
        self.dismiss_popups(server);
        self.grab = Some(Grab { button, kind });
        server.core.dirty = 1;
        true
    }

    /// flies into the window on the map.
    fn fly(&mut self, server: &mut Server, w: *mut Surface) {
        let part = self.position().and_then(|(x, y)| {
            let [l, t, wide, high] = server.shell.as_ref()?.spot_on_map(w)?;
            Some((
                ((x - l) / wide).clamp(0.0, 1.0),
                ((y - t) / high).clamp(0.0, 1.0),
            ))
        });
        server.with_shell(|shell, _| shell.fly_to(w));
        self.layer_focus = None;
        self.stay_over(server, w, part.unwrap_or((0.5, 0.5)));
        self.cursor = Cursor::Shape(1);
        server.core.dirty = 1;
        self.refresh(server);
    }

    /// ends the grip on the map early.
    pub(crate) fn end_map_grab(&mut self, server: &mut Server) {
        let of_map = |g: &Grab| {
            matches!(
                g.kind,
                Kind::MapPan { .. } | Kind::MapPress(..) | Kind::MapCarry(_)
            )
        };
        if let Some(g) = self.grab.as_ref().filter(|g| of_map(g)) {
            let button = g.button;
            self.end_grab(server, false);
            // the button is still held: its release must not go to anyone.
            self.grab = Some(Grab {
                button,
                kind: Kind::Idle,
            });
        }
    }

    pub(crate) fn map_wants_keys(&self, server: &Server) -> bool {
        let map = server.shell.as_ref().is_some_and(|s| s.map_has_keys());
        map && !server.lock.is_locked()
            && !self.layer_has_keys(server)
            && popup::grab_owner(server).is_none()
    }

    pub(crate) fn map_key(
        &mut self,
        server: &mut Server,
        code: u32,
        sym: crate::keyboard::Keysym,
        held: crate::config::Mods,
    ) {
        let plain = !held.alt && !held.ctrl && !held.super_;
        let text = self.keyboard.text(code).filter(|_| plain);
        if server
            .shell
            .as_ref()
            .is_some_and(|s| !plain || s.has_trail())
        {
            return;
        }
        let gone = server.with_shell(|shell, _| shell.map_key(sym, text));
        if gone == Some(true) {
            self.follow_focus(server);
        }
        server.core.dirty = 1;
        self.refresh(server);
    }

    /// if the permit key is released, goes to the chosen window.
    pub(crate) fn end_trail(&mut self, server: &mut Server) -> bool {
        let held = self.keyboard.held();
        let gone = server.with_shell(|shell, _| shell.trail_released(held));
        if gone != Some(true) {
            return false;
        }
        self.end_map_grab(server);
        self.layer_focus = None;
        self.follow_focus(server);
        server.core.dirty = 1;
        self.refresh(server);
        true
    }

    fn pan_map(&mut self, server: &mut Server, dx: f64, dy: f64) -> bool {
        let Some(Kind::MapPan { moved, panning, .. }) = self.grab.as_mut().map(|g| &mut g.kind)
        else {
            return false;
        };
        let (mut dx, mut dy) = (dx, dy);
        if !*panning {
            *moved = (moved.0 + dx, moved.1 + dy);
            if moved.0.hypot(moved.1) < DECIDE {
                return true;
            }
            (dx, dy) = *moved;
            *panning = true;
            const GRABBING: u32 = 17;
            self.cursor = Cursor::Shape(GRABBING);
        }
        server.with_shell(|shell, _| shell.map_pan(dx, dy));
        server.core.dirty = 1;
        true
    }

    /// Farenin itilmesi gezdirmeye gider.
    pub(crate) fn pan(&mut self, server: &mut Server, dx: f64, dy: f64, time_us: u64) {
        if self.pan_map(server, dx, dy) {
            return;
        }
        let Some(Kind::Pan {
            output,
            axis,
            moved,
            trail,
        }) = self.grab.as_mut().map(|g| &mut g.kind)
        else {
            return;
        };
        let (mut dx, mut dy) = (dx, dy);
        if axis.is_none() {
            *moved = (moved.0 + dx, moved.1 + dy);
            if moved.0.hypot(moved.1) < DECIDE {
                return;
            }
            (dx, dy) = *moved;
            *axis = Some(match dx.abs() >= dy.abs() {
                true => Axis::Columns,
                false => Axis::Workspaces,
            });
        }
        let axis = axis.expect("just decided");
        let by = if axis == Axis::Columns { dx } else { dy };
        trail.retain(|t| time_us.saturating_sub(t.0) < TRAIL_US);
        trail.push((time_us, by));
        let output = *output;
        server.with_shell(|shell, _| shell.pan(output, axis, by));
        server.core.dirty = 1;
    }

    /// the cursor moved; `true` if a resize or move is in progress.
    pub(crate) fn grab_motion(
        &mut self,
        server: &mut Server,
        from: (f64, f64),
        to: (f64, f64),
    ) -> bool {
        let (dx, dy) = (to.0 - from.0, to.1 - from.1);
        match self.grab.as_ref().map(|g| &g.kind) {
            None => return false,
            Some(&Kind::Resize(w, edges)) => {
                server.with_shell(|shell, _| shell.resize(w, edges, (dx, dy)));
            }
            Some(&Kind::Move(w, None)) => {
                server.with_shell(|shell, _| shell.drag(w, dx, dy, to));
            }
            Some(&Kind::Move(w, Some(grip))) => {
                let (dx, dy) = (to.0 - grip.0, to.1 - grip.1);
                if dx.hypot(dy) >= DECIDE {
                    server.with_shell(|shell, _| {
                        if shell.lift(w, grip) {
                            shell.drag(w, dx, dy, to);
                        }
                    });
                    if let Some(g) = &mut self.grab {
                        g.kind = Kind::Move(w, None);
                    }
                }
            }
            Some(&Kind::MapPress(w, grip)) => {
                if (to.0 - grip.0).hypot(to.1 - grip.1) >= DECIDE {
                    let lifted = server.with_shell(|shell, _| {
                        let lifted = shell.map_lift(w, grip);
                        shell.map_carry(to.0, to.1);
                        lifted
                    });
                    if let Some(g) = &mut self.grab {
                        g.kind = match lifted {
                            Some(true) => Kind::MapCarry(w),
                            _ => Kind::Idle,
                        };
                    }
                }
            }
            Some(Kind::MapCarry(_)) => {
                server.with_shell(|shell, _| shell.map_carry(to.0, to.1));
            }
            Some(Kind::Pan { .. } | Kind::MapPan { .. } | Kind::Idle) => {}
        }
        server.core.dirty = 1;
        true
    }

    /// the surface is being destroyed.
    pub(crate) fn grab_forget(&mut self, s: *mut Surface) {
        if let Some(g) = &mut self.grab
            && matches!(g.kind, Kind::Resize(w, _)
                | Kind::Move(w, _)
                | Kind::MapPress(w, _)
                | Kind::MapCarry(w) if w == s)
        {
            g.kind = Kind::Idle;
        }
    }
}

impl Server {
    /// the wheel zooms the map; the touchpad drags. `false` if the mouse is not on the map.
    pub(crate) fn scroll_map(&mut self, scroll: crate::seat::Scroll) -> bool {
        let at = self.seat.as_ref().and_then(|s| s.position());
        let Some((x, y)) = at.filter(|_| !self.lock.is_locked()) else {
            return false;
        };
        if !self.shell.as_ref().is_some_and(|s| s.map_takes(x, y)) {
            return false;
        }
        self.with_shell(|shell, _| match (scroll.steps_x, scroll.steps_y) {
            (0, 0) => shell.map_pan(-scroll.horizontal, -scroll.vertical),
            (_, steps) => shell.map_zoom(x, y, steps),
        });
        self.core.dirty = 1;
        true
    }
}
