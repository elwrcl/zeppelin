//! the summary of windows and workspaces told to the outside. the lists (`toplevels`,
//! `workspaces`) and the niri socket (`ipc`) are fed from the same summary.

use crate::screens::OutputId;
use crate::server::Server;
use std::time::Duration;

#[derive(Clone, Debug, PartialEq)]
pub struct WindowInfo {
    /// counts up from 1; not reused during the session.
    pub id: u64,
    pub title: String,
    pub app_id: String,
    pub pid: i32,
    /// `SpaceInfo::id`
    pub space: u64,
    /// column order, from 0; `None` if floating.
    pub column: Option<(usize, usize)>,
    pub fullscreen: bool,
    pub maximized: bool,
    pub focused: bool,
    /// where it will stop: x, y, w, h.
    pub rect: [f64; 4],
    pub parent: Option<u64>,
    /// the moment of the last focus, on the monotonic clock.
    pub focused_at: Option<Duration>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct SpaceInfo {
    pub id: u64,
    /// the screen and its name; `None` if there is no screen.
    pub output: Option<(OutputId, String)>,
    /// order on the screen, from 1.
    pub index: u8,
    /// the area visible on its screen.
    pub active: bool,
    /// the area visible on the active screen.
    pub focused: bool,
    pub active_window: Option<u64>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct View {
    /// in opening order.
    pub windows: Vec<WindowInfo>,
    /// top to bottom.
    pub spaces: Vec<SpaceInfo>,
    pub focused: Option<u64>,
    /// connected screens.
    pub outputs: Vec<(OutputId, String)>,
    /// the map is open.
    pub overview: bool,
}

/// a step that moves from one summary to another. applied in order.
#[derive(Clone, Debug, PartialEq)]
pub enum Change {
    /// an area was added, removed or moved (a screen can be too): the whole list.
    Spaces(Vec<SpaceInfo>),
    /// the map was opened or closed.
    Overview(bool),
    /// a new window, or a window whose something other than its place changed.
    Window(WindowInfo),
    Closed(u64),
    /// only those whose place and size changed.
    Layouts(Vec<WindowInfo>),
    /// became visible on its screen; the second: the active screen is its too.
    SpaceActivated(u64, bool),
    SpaceWindow(u64, Option<u64>),
    Focus(Option<u64>),
    /// the moment of the last focus.
    FocusTime(u64, Option<Duration>),
}

impl WindowInfo {
    /// is everything the same except its place?
    fn same_identity(&self, o: &WindowInfo) -> bool {
        let strip = |w: &WindowInfo| WindowInfo {
            column: None,
            rect: [0.0; 4],
            focused: false,
            focused_at: None,
            ..w.clone()
        };
        // starting to float is not a change of place.
        strip(self) == strip(o) && self.column.is_some() == o.column.is_some()
    }
}

impl View {
    pub fn window(&self, id: u64) -> Option<&WindowInfo> {
        self.windows.iter().find(|w| w.id == id)
    }

    /// the screen of the window's area.
    pub(crate) fn output_of(&self, w: &WindowInfo) -> Option<OutputId> {
        let space = self.spaces.iter().find(|s| s.id == w.space)?;
        space.output.as_ref().map(|o| o.0)
    }

    pub fn of(server: &Server) -> View {
        server
            .shell
            .as_ref()
            .map_or_else(View::default, |s| s.view())
    }

    /// applies the step `diff`.
    pub fn apply(&mut self, change: &Change) {
        match change {
            Change::Spaces(all) => self.spaces.clone_from(all),
            Change::Window(new) => match self.windows.iter_mut().find(|w| w.id == new.id) {
                Some(w) => w.clone_from(new),
                None => self.windows.push(new.clone()),
            },
            Change::Closed(id) => self.windows.retain(|w| w.id != *id),
            Change::Layouts(all) => {
                for new in all {
                    if let Some(w) = self.windows.iter_mut().find(|w| w.id == new.id) {
                        (w.column, w.rect) = (new.column, new.rect);
                    }
                }
            }
            Change::SpaceActivated(id, focused) => {
                let of = |s: &&SpaceInfo| s.id == *id;
                let Some(output) = self.spaces.iter().find(of).map(|s| s.output.clone()) else {
                    return;
                };
                for s in &mut self.spaces {
                    if s.output == output {
                        s.active = s.id == *id;
                    }
                    s.focused = if *focused { s.id == *id } else { s.focused };
                }
            }
            Change::SpaceWindow(id, window) => {
                if let Some(s) = self.spaces.iter_mut().find(|s| s.id == *id) {
                    s.active_window = *window;
                }
            }
            Change::Overview(open) => self.overview = *open,
            Change::Focus(id) => {
                self.focused = *id;
                for w in &mut self.windows {
                    w.focused = Some(w.id) == *id;
                }
            }
            Change::FocusTime(id, at) => {
                if let Some(w) = self.windows.iter_mut().find(|w| w.id == *id) {
                    w.focused_at = *at;
                }
            }
        }
    }
}

/// the steps turning `old` into `new`; empty if they're the same.
pub fn diff(old: &View, new: &View) -> Vec<Change> {
    let mut out = Vec::new();
    let place = |s: &SpaceInfo| (s.id, s.index, s.output.clone());
    let order = |v: &View| v.spaces.iter().map(place).collect::<Vec<_>>();
    let renumbered = order(old) != order(new);
    if renumbered {
        out.push(Change::Spaces(new.spaces.clone()));
    }
    for w in &old.windows {
        if new.window(w.id).is_none() {
            out.push(Change::Closed(w.id));
        }
    }
    let mut moved = Vec::new();
    for w in &new.windows {
        match old.window(w.id) {
            Some(o) if o.same_identity(w) => {
                if (o.column, o.rect) != (w.column, w.rect) {
                    moved.push(w.clone());
                }
                if o.focused_at != w.focused_at {
                    out.push(Change::FocusTime(w.id, w.focused_at));
                }
            }
            _ => out.push(Change::Window(w.clone())),
        }
    }
    if !moved.is_empty() {
        out.push(Change::Layouts(moved));
    }
    if !renumbered {
        for (o, n) in old.spaces.iter().zip(&new.spaces) {
            if n.active && !o.active || n.focused && !o.focused {
                out.push(Change::SpaceActivated(n.id, n.focused));
            }
            if o.active_window != n.active_window {
                out.push(Change::SpaceWindow(n.id, n.active_window));
            }
        }
    }
    // a newly opened window's own record carries focus too; the old one's only leaves this way.
    if old.focused != new.focused {
        out.push(Change::Focus(new.focused));
    }
    if old.overview != new.overview {
        out.push(Change::Overview(new.overview));
    }
    out
}

/// things that can be applied to a window from outside.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum WindowAct {
    Activate,
    Close,
    Fullscreen(bool),
    Maximize(bool),
}

impl Server {
    /// if there is a listener and something changed, reports it. with no listener it costs nothing.
    pub(crate) fn publish(&mut self) {
        let streams = self.ipc.as_ref().is_some_and(|i| !i.is_idle());
        let listened = streams || !self.toplevels_out.is_idle() || !self.workspaces_out.is_idle();
        if !listened {
            self.view = None;
            return;
        }
        let new = View::of(self);
        let old = self.view.take();
        if old.as_ref() != Some(&new) {
            self.toplevels_out.update(&new, &self.outputs);
            self.workspaces_out.update(&new, &self.outputs);
        }
        if streams {
            self.publish_ipc(old.as_ref().unwrap_or(&new), &new);
        }
        self.view = Some(new);
    }

    /// the last summary reported; a newly connected one starts with it, then sees the differences.
    pub(crate) fn published(&mut self) -> View {
        if self.view.is_none() {
            self.view = Some(View::of(self));
        }
        self.view.clone().expect("just set")
    }

    /// goes to the window. `false` if the surface is not a window.
    pub fn focus_window(&mut self, surface: *mut crate::abi::Surface) -> bool {
        let number = self.shell.as_ref().and_then(|s| s.number_of(surface));
        number.is_some_and(|n| self.act_on(n, WindowAct::Activate))
    }

    /// applies a request from outside to a window; `false` if there is no such window.
    pub(crate) fn act_on(&mut self, window: u64, act: WindowAct) -> bool {
        let done = self
            .with_shell(|shell, _| shell.act_on(window, act))
            .unwrap_or(false);
        if done {
            if act == WindowAct::Activate {
                self.with_seat(|seat, server| {
                    seat.layer_focus = None;
                    seat.follow_focus(server);
                });
            }
            self.with_seat(|seat, server| seat.refresh(server));
            self.core.dirty = 1;
        }
        done
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    fn window() -> impl Strategy<Value = WindowInfo> {
        let place = (prop::option::of((0..3usize, 0..3usize)), 0..3u8);
        let flags = (any::<bool>(), any::<bool>());
        (
            1..9u64,
            0..3u8,
            1..5u64,
            place,
            flags,
            prop::option::of(0..4u64),
        )
            .prop_map(
                |(id, title, space, (column, x), (fullscreen, maximized), at)| WindowInfo {
                    id,
                    title: format!("pencere {title}"),
                    app_id: "a".into(),
                    pid: 7,
                    space,
                    column,
                    fullscreen,
                    maximized,
                    focused: false,
                    rect: [x as f64, 0.0, 10.0, 10.0],
                    parent: None,
                    focused_at: at.map(Duration::from_secs),
                },
            )
    }

    fn view() -> impl Strategy<Value = View> {
        let windows = proptest::collection::vec(window(), 0..7);
        let spaces = proptest::sample::subsequence(vec![1u64, 2, 3, 4], 1..=4);
        (windows, spaces, any::<prop::sample::Index>(), 0..9u64).prop_map(
            |(mut windows, spaces, active, focus)| {
                windows.sort_by_key(|w| w.id);
                windows.dedup_by_key(|w| w.id);
                let focused = windows.iter().map(|w| w.id).find(|&id| id == focus);
                for w in &mut windows {
                    w.focused = Some(w.id) == focused;
                }
                // odd numbers are on one screen, even on the other; each has an effect of its own.
                let seed = active.index(100);
                let on = |k: u64| -> Vec<u64> {
                    spaces.iter().copied().filter(|id| id % 2 == k).collect()
                };
                let shown = [on(0), on(1)];
                let shown: Vec<u64> = (shown.iter().filter(|s| !s.is_empty()))
                    .map(|s| s[seed % s.len()])
                    .collect();
                let main = shown[seed / 7 % shown.len()];
                let spaces = spaces.iter().enumerate().map(|(i, &id)| SpaceInfo {
                    id,
                    output: Some((OutputId(id as u32 % 2), String::new())),
                    index: i as u8 + 1,
                    active: shown.contains(&id),
                    focused: id == main,
                    active_window: windows.iter().find(|w| w.space == id).map(|w| w.id),
                });
                View {
                    spaces: spaces.collect(),
                    windows,
                    focused,
                    outputs: Vec::new(),
                    overview: false,
                }
            },
        )
    }

    proptest! {
        #[test]
        fn diff_then_apply_gives_the_new_view(old in view(), new in view()) {
            let mut v = old.clone();
            for c in diff(&old, &new) {
                v.apply(&c);
            }
            v.windows.sort_by_key(|w| w.id);
            prop_assert_eq!(&v, &new);
            prop_assert_eq!(diff(&new, &new), []);
        }
    }
}
