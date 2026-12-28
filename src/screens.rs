//! screens: their places on the common plane, their neighbors, and each one's workspaces.

use crate::abi::{Area, Column, Rect, Workspace};
use crate::anim::Animated;
use crate::backend::{Mode, OutputInfo};
use crate::config::OutputConfig;
use crate::float::{FloatWindow, Floating};
use crate::stack::Stacks;

const SWITCH_STIFFNESS: f64 = 1000.0;

/// the screen's number while connected; it is not reused during the session.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct OutputId(pub u32);

/// what is remembered when an area's screen is removed.
pub(crate) struct Home {
    /// `Screen::key`
    pub key: String,
    /// it was the visible area on that screen.
    pub active: bool,
}

pub(crate) struct Space {
    pub id: u64,
    /// the number reported outside.
    pub number: u64,
    pub layout: Box<Workspace>,
    /// the contents of the columns.
    pub stacks: Stacks,
    pub floating: Floating,
    /// if it was here because its screen was removed, where it came from.
    pub home: Option<Home>,
}

impl Space {
    pub fn is_empty(&self) -> bool {
        self.layout.n == 0 && self.floating.windows.is_empty()
    }

    /// adds a column; if not `focus`, focus stays with whoever had it.
    pub fn insert(&mut self, area: &Area, column: Column, focus: bool) -> bool {
        let keep = self.active().filter(|_| !focus);
        let inserted = match keep {
            Some(_) => self.layout.insert_quietly(area, column),
            None => self.layout.insert(area, column),
        };
        if inserted {
            self.floating.active = keep.filter(|&w| self.floating.get(w).is_some());
        }
        inserted
    }

    /// a window's column; even if another is active above or below it.
    pub fn column_of(&self, window: u64) -> Option<usize> {
        let mates = self.stacks.of(window);
        self.layout.position(window).or_else(|| {
            let mut all = mates?.iter();
            all.find_map(|t| self.layout.position(t.window))
        })
    }

    /// the column's active window becomes this one; the column does not scroll.
    pub fn choose(&mut self, window: u64) {
        if let Some(i) = self.column_of(window) {
            self.layout.columns[i].window = window;
        }
    }

    /// puts the window into `mate`'s column at position `at` and activates it there.
    pub fn join(&mut self, mate: u64, window: u64, at: usize) {
        self.stacks.join(mate, window, at);
        self.choose(window);
    }

    /// removes the window from its column; if it was alone, the column goes too.
    pub fn take(&mut self, area: &Area, window: u64) {
        let Some(i) = self.column_of(window) else {
            return;
        };
        match self.stacks.leave(window) {
            Some(next) if self.layout.columns[i].window == window => {
                self.layout.columns[i].window = next;
            }
            Some(_) => {}
            None => self.layout.remove(area, i),
        }
    }

    /// the windows in columns, left to right and top to bottom: the column's order, the window, its place.
    pub fn tiles(&self, area: &Area) -> Vec<(usize, u64, [f64; 4])> {
        let rects = self.layout.rects(area);
        let columns = self.layout.columns().iter().zip(rects).enumerate();
        let split = |(i, (c, r)): (usize, (&Column, [f64; 4]))| {
            let all = self.stacks.split(c.window, r, area.gaps);
            all.into_iter().map(move |(w, r)| (i, w, r))
        };
        columns.flat_map(split).collect()
    }

    /// puts a floating window on top; if not `focus`, focus stays with whoever had it.
    pub fn float(&mut self, w: FloatWindow, focus: bool) {
        let keep = self.active().filter(|_| !focus);
        self.floating.push(w);
        if keep.is_some() {
            self.floating.active = keep.filter(|&w| self.floating.get(w).is_some());
        }
    }

    /// the window keyboard focus should be on.
    pub fn active(&self) -> Option<u64> {
        let float = self.floating.active;
        let column = || self.layout.active().map(|c| c.window);
        float
            .or_else(column)
            .or_else(|| self.floating.windows.last().map(|w| w.window))
    }
}

/// `niri msg output ... on|off`: temporarily writes over the setting.
#[derive(Default)]
pub struct Overrides {
    /// the backend can turn screens on and off.
    pub supported: bool,
    /// all connected screens, including the ones that are off.
    pub connected: Vec<String>,
    /// name and whether it is on.
    pub wanted: Vec<(String, bool)>,
    /// name and mode; `None`: the one in the config is ignored and the screen's preferred one is used.
    pub modes: Vec<(String, Option<Mode>)>,
}

impl Overrides {
    /// `true` if the screen is connected; if not, it is applied when it is connected.
    pub(crate) fn set(&mut self, name: &str, on: bool) -> bool {
        self.wanted.retain(|w| !w.0.eq_ignore_ascii_case(name));
        self.wanted.push((name.to_owned(), on));
        self.knows(name)
    }

    /// like `set`, for the screen's mode.
    pub(crate) fn set_mode(&mut self, name: &str, mode: Option<Mode>) -> bool {
        self.modes.retain(|w| !w.0.eq_ignore_ascii_case(name));
        self.modes.push((name.to_owned(), mode));
        self.knows(name)
    }

    fn knows(&self, name: &str) -> bool {
        let same = |c: &String| c.eq_ignore_ascii_case(name);
        self.connected.iter().any(same)
    }

    /// the setting written over.
    pub(crate) fn over(&self, config: &[OutputConfig]) -> Vec<OutputConfig> {
        let mut all = config.to_vec();
        let mut change = |name: &str, apply: &dyn Fn(&mut OutputConfig)| {
            let same = |c: &OutputConfig| c.name.eq_ignore_ascii_case(name);
            let at = all.iter().position(same).unwrap_or_else(|| {
                all.push(OutputConfig {
                    name: name.to_owned(),
                    ..OutputConfig::default()
                });
                all.len() - 1
            });
            apply(&mut all[at]);
        };
        for (name, on) in &self.wanted {
            change(name, &|c| c.off = !on);
        }
        for (name, mode) in &self.modes {
            change(name, &|c| c.mode = *mode);
        }
        all
    }
}

/// the neighbor in the given direction.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Side {
    Left,
    Right,
    Up,
    Down,
}

/// a screen. all coordinates inside it are relative to its top-left corner.
pub struct Screen {
    pub id: OutputId,
    pub info: OutputInfo,
    /// top-left corner on the common plane.
    pub at: (i32, i32),
    /// when no screen exists, the area holder is not connected to anything.
    pub(crate) connected: bool,
    pub(crate) area: Area,
    /// what is left after the layers take their room.
    pub(crate) free: Rect,
    /// the last one is always empty.
    pub(crate) spaces: Vec<Space>,
    pub(crate) active: usize,
    /// order of the visible workspace; fractional during a switch.
    pub(crate) switch: Animated,
}

impl Screen {
    pub(crate) fn new(id: OutputId, info: OutputInfo) -> Screen {
        Screen {
            id,
            info,
            at: (0, 0),
            connected: true,
            area: Area::default(),
            free: Rect::default(),
            spaces: Vec::new(),
            active: 0,
            switch: Animated::new(0.0, SWITCH_STIFFNESS, 0.0001),
        }
    }

    pub fn size(&self) -> (i32, i32) {
        (self.area.out_w as i32, self.area.out_h as i32)
    }

    pub(crate) fn rect(&self) -> [i32; 4] {
        let (w, h) = self.size();
        [self.at.0, self.at.1, w, h]
    }

    /// a point on the common plane, seen from inside the screen.
    pub(crate) fn local(&self, x: f64, y: f64) -> (f64, f64) {
        (x - self.at.0 as f64, y - self.at.1 as f64)
    }

    pub(crate) fn contains(&self, x: f64, y: f64) -> bool {
        let ((x, y), a) = (self.local(x, y), &self.area);
        self.connected && (0.0..a.out_w).contains(&x) && (0.0..a.out_h).contains(&y)
    }

    pub(crate) fn space(&self) -> &Space {
        &self.spaces[self.active]
    }
}

/// the name that identifies a screen that was unplugged and plugged back in.
pub(crate) fn key(info: &OutputInfo) -> String {
    let serial = info.serial.as_deref().unwrap_or("");
    [&info.name, &info.make, &info.model, serial].join("\n")
}

/// the screen's section in the config; its name is the connector or `"maker model serial"`.
pub(crate) fn config_of<'a>(
    info: &OutputInfo,
    config: &'a [OutputConfig],
) -> Option<&'a OutputConfig> {
    let serial = info.serial.as_deref().unwrap_or("Unknown");
    let long = format!("{} {} {serial}", info.make, info.model);
    let same = |c: &&OutputConfig| {
        c.name.eq_ignore_ascii_case(&info.name) || c.name.eq_ignore_ascii_case(&long)
    };
    config.iter().find(same)
}

fn overlap(a: [i32; 4], b: [i32; 4]) -> bool {
    let apart = |a: i32, aw: i32, b: i32, bw: i32| a + aw <= b || b + bw <= a;
    !apart(a[0], a[2], b[0], b[2]) && !apart(a[1], a[3], b[1], b[3])
}

/// the top-left corners of the screens. a screen with no place in the config, or whose place clashes with
/// another's, goes right of the placed ones, with its top edge at 0.
pub fn arrange(infos: &[OutputInfo], config: &[OutputConfig]) -> Vec<(i32, i32)> {
    let size = |i: usize| (infos[i].mode.width as i32, infos[i].mode.height as i32);
    let mut done: Vec<[i32; 4]> = Vec::new();
    let mut out = vec![None; infos.len()];
    for (i, info) in infos.iter().enumerate() {
        let Some((x, y)) = config_of(info, config).and_then(|c| c.position) else {
            continue;
        };
        let rect = [x, y, size(i).0, size(i).1];
        if !done.iter().any(|&d| overlap(d, rect)) {
            done.push(rect);
            out[i] = Some((x, y));
        }
    }
    let place = |(i, at): (usize, Option<(i32, i32)>)| {
        at.unwrap_or_else(|| {
            let right = done.iter().map(|d| d[0] + d[2]).max().unwrap_or(0);
            done.push([right, 0, size(i).0, size(i).1]);
            (right, 0)
        })
    };
    out.into_iter().enumerate().map(place).collect()
}

/// the nearest screen on `side` of `from`: when extended in that direction, the one whose middle is closest
/// to the ones it touches.
pub(crate) fn neighbour(rects: &[[i32; 4]], from: usize, side: Side) -> Option<usize> {
    let me = rects[from];
    let (along, across) = match side {
        Side::Left | Side::Right => (0, 1),
        Side::Up | Side::Down => (1, 0),
    };
    let forward = matches!(side, Side::Right | Side::Down);
    let middle = |r: &[i32; 4]| 2 * r[along] as i64 + r[along + 2] as i64;
    let distance = |r: &[i32; 4]| match forward {
        true => middle(r) - middle(&me),
        false => middle(&me) - middle(r),
    };
    let beside = |r: &[i32; 4]| {
        r[across] < me[across] + me[across + 2] && me[across] < r[across] + r[across + 2]
    };
    let near = rects.iter().enumerate();
    let near = near.filter(|(i, r)| *i != from && beside(r) && distance(r) > 0);
    near.min_by_key(|(_, r)| distance(r)).map(|(i, _)| i)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::Mode;
    use proptest::prelude::*;

    fn output(name: &str, width: u32, height: u32) -> OutputInfo {
        OutputInfo {
            name: name.into(),
            mode: Mode {
                width,
                height,
                mhz: 60_000,
            },
            ..OutputInfo::default()
        }
    }

    fn place(name: &str, position: Option<(i32, i32)>) -> OutputConfig {
        OutputConfig {
            name: name.into(),
            position,
            ..OutputConfig::default()
        }
    }

    #[test]
    fn users_layout_is_kept() {
        let infos = [output("HDMI-A-1", 1920, 1080), output("LVDS-1", 1366, 768)];
        let config = [
            place("HDMI-A-1", Some((-277, -1080))),
            place("lvds-1", Some((0, 0))),
        ];
        assert_eq!(arrange(&infos, &config), [(-277, -1080), (0, 0)]);
        let rects = [[-277, -1080, 1920, 1080], [0, 0, 1366, 768]];
        assert_eq!(neighbour(&rects, 1, Side::Up), Some(0));
        assert_eq!(neighbour(&rects, 0, Side::Down), Some(1));
        for side in [Side::Left, Side::Right, Side::Down] {
            assert_eq!(neighbour(&rects, 1, side), None);
        }
    }

    #[test]
    fn unplaced_outputs_line_up_to_the_right() {
        let infos = [
            output("A", 800, 600),
            output("B", 640, 480),
            output("C", 100, 100),
        ];
        assert_eq!(arrange(&infos, &[]), [(0, 0), (800, 0), (1440, 0)]);
        // ones with a given place are placed first.
        let config = [place("B", Some((0, 0)))];
        assert_eq!(arrange(&infos, &config), [(640, 0), (0, 0), (1440, 0)]);
    }

    #[test]
    fn long_name_matches_too() {
        let info = OutputInfo {
            make: "Dell Inc.".into(),
            model: "U2412M".into(),
            ..output("DP-1", 1, 1)
        };
        let all = [place("Dell Inc. U2412M Unknown", Some((5, 6)))];
        assert!(config_of(&info, &all).is_some());
        assert!(config_of(&output("DP-2", 1, 1), &all).is_none());
    }

    proptest! {
        #[test]
        fn arrange_never_overlaps(
            all in proptest::collection::vec(
                (1..4000u32, 1..4000u32, prop::option::of((-5000..5000i32, -5000..5000i32))),
                0..6,
            ),
        ) {
            let named = |i: usize| format!("X-{i}");
            let infos: Vec<_> =
                all.iter().enumerate().map(|(i, a)| output(&named(i), a.0, a.1)).collect();
            let config: Vec<_> =
                all.iter().enumerate().map(|(i, a)| place(&named(i), a.2)).collect();
            let at = arrange(&infos, &config);
            prop_assert_eq!(at.len(), all.len());
            let rect = |i: usize| [at[i].0, at[i].1, all[i].0 as i32, all[i].1 as i32];
            for i in 0..all.len() {
                for j in 0..i {
                    prop_assert!(!overlap(rect(i), rect(j)), "{:?} {:?}", rect(i), rect(j));
                }
            }
            // the first one given a place gets the place it wants.
            if let Some(i) = all.iter().position(|a| a.2.is_some()) {
                prop_assert_eq!(Some(at[i]), all[i].2);
            }
        }
    }
}
