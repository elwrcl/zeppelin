//! where are the windows? ties the layout rules (`layout`) to windows, workspaces and
//! animations.
//!
//! each window's x on screen is a single spring. the view's slide and the column's change of place are springs of
//! the same stiffness, so their sums are still a single spring.

use crate::abi::*;
use crate::anim::{Animated, Clock, Timed};
use crate::backend::OutputInfo;
use crate::config::{
    self, Action, Config, LayerRule, Opening, OutputConfig, Struts, Width, WindowRule,
};
use crate::content::{self, Content};
use crate::float::{self, FloatWindow, Floating};
use crate::grab::{Axis, Edges};
use crate::layer::{self, Keyboard, Layer, LayerSurface};
use crate::popup;
use crate::screens::{self, Home, OutputId, Screen, Side, Space};
use crate::server::Server;
use crate::stack::{self, Stacks};
use crate::tree;
use crate::view::{SpaceInfo, View, WindowAct, WindowInfo};
use crate::xdg::{self, Request, Want};

use std::time::Duration;

mod map;

use map::{Map, Trail};

const MOVE_STIFFNESS: f64 = 800.0;
/// open and close, in animation seconds.
const FADE_S: f64 = 0.15;

/// a window on screen, or the last image of one that is closing.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum What {
    Window(*mut Surface),
    /// its place in `Shell::closing`.
    Closing(usize),
    /// only the top-left corner of the rectangle is valid: the popup's place in the window geometry.
    Popup(*mut Surface),
    /// a surface attached to a screen edge: bar, wallpaper, notification...
    Layer(*mut Surface),
    /// where the dragged window goes when dropped.
    Hint,
    /// the black ground behind a fullscreen window; the order of the area. so a transparent window doesn't show the bar and
    /// the wallpaper.
    Black(usize),
    /// lock screen.
    Lock(*mut Surface),
    /// a flat-colored part of the map; the first one is its order.
    Fill(u32, crate::ui::Color),
    /// small text on the map.
    Label(crate::label::Label),
}

/// a window drawn in an area, with its place inside the area.
struct Stacked {
    id: u64,
    what: What,
    rect: [f64; 4],
    alpha: f64,
    scale: f64,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Placed {
    pub what: What,
    /// x, y, w, h; whole pixels. the content sits at the top left, overflow is cropped.
    pub rect: [f64; 4],
    pub alpha: f64,
    /// relative to the middle of the rectangle.
    pub scale: f64,
}

struct Window {
    surface: *mut Surface,
    x: Animated,
    w: Animated,
    y: Animated,
    h: f64,
    /// the top and size of the area it is placed in: when it changes, the window doesn't slide, it takes the new one at once.
    base: (f64, f64),
    /// the smallest and largest width the client allows.
    limits: (f64, f64),
    opening: Option<Timed>,
    /// where to return if it was fullscreen while floating.
    home: Option<FloatWindow>,
    /// will be enlarged when it leaves fullscreen.
    wide: bool,
    /// the number reported outside, see `view`.
    number: u64,
    focused_at: Option<Duration>,
}

/// a surface of a closing tree.
pub(crate) struct Part {
    pub id: u64,
    pub content: Content,
    /// relative to the rectangle's top-left.
    pub at: (f64, f64),
    /// the still-living sub-surface of a closing window: its content returns to it after the animation so that
    /// it isn't missing if the window appears again.
    home: Option<*mut Surface>,
}

struct Closing {
    space: u64,
    rect: [f64; 4],
    /// the part visible inside the rectangle; from the top left.
    clip: (f64, f64),
    parts: Vec<Part>,
    fade: Timed,
}

/// a window torn out of a column and carried by the mouse. it is in the floating layer at that time.
#[derive(Clone, Copy)]
struct Carried {
    id: u64,
    column: Column,
    /// the mouse on the common plane.
    at: (f64, f64),
    /// the accent color of the user's theme.
    accent: crate::ui::Color,
}

/// shows what is under the carried window.
const CARRIED_ALPHA: f64 = 0.75;
/// the width of the area that shows where it will drop; on a narrow screen, a third.
const HINT: f64 = 300.0;

/// the height of the area if it will drop into a column; on a short column, a third.
const HINT_HEIGHT: f64 = 150.0;

/// the place the carried window will enter, and the area shown on screen.
#[derive(Clone, Copy)]
enum Landing {
    /// left of this column in this order.
    Between(usize, [f64; 4]),
    /// into this window's column, at this order.
    Into(u64, usize, [f64; 4]),
}

/// the place of a workspace: the screen and its order within the screen.
type At = (usize, usize);

pub struct Shell {
    gaps: f64,
    struts: Struts,
    default_width: Width,
    outputs: Vec<OutputConfig>,
    /// never empty: with no screen there is an unconnected place holding the areas.
    screens: Vec<Screen>,
    /// the order of the active screen.
    here: usize,
    last_output: u32,
    windows: Vec<Window>,
    closing: Vec<Closing>,
    clock: Clock,
    now: f64,
    next_id: u64,
    last_number: u64,
    /// keyboard focus is ours: the active window stays live.
    pub focused: bool,
    /// open popups, in opening order.
    pub popups: Vec<*mut Surface>,
    /// all layer surfaces, in creation order.
    pub layers: Vec<*mut Surface>,
    layer_rules: Vec<LayerRule>,
    window_rules: Vec<WindowRule>,
    carried: Option<Carried>,
    /// the screen being moved over by the mouse.
    panning: Option<OutputId>,
    map: Option<Map>,
    trail: Option<Trail>,
    /// the clock of the animations that start between frames. if not set, time only advances
    /// with `step`.
    pub time: fn() -> u64,
}

/// in the visible content, where the main window starts.
fn window_origin(surface: *mut Surface) -> (f64, f64) {
    let content = content::of(unsafe { &*surface });
    content.map_or((0.0, 0.0), |c| (c.window().1[0], c.window().1[1]))
}

/// the window's tile (`rect`) and its content: the top-left of the surface and the visible part.
/// the main window sits at the tile's top left; its shadow and overflow are not visible.
pub(crate) fn tile(root: &Content, rect: [f64; 4]) -> ((f64, f64), [f64; 4]) {
    let (_, [gx, gy, gw, gh]) = root.window();
    let [x, y, w, h] = rect;
    // subsurfaces overflowing the root of a window without geometry are also part of the window.
    let clip = match root.view.geometry[2] {
        0 => rect,
        _ => [x, y, gw.min(w), gh.min(h)],
    };
    ((x - gx, y - gy), clip)
}

fn discard(server: &mut Server, c: Closing) {
    for p in c.parts {
        match p.home.map(|s| unsafe { &mut *s }) {
            Some(s) if s.texture.is_null() => {
                content::put(s, p.content);
                server.core.dirty = 1;
            }
            _ => content::discard(server, p.content),
        }
    }
}

/// areas remember where they came from, so they can go back if a screen returns.
fn leave_home(screen: &mut Screen) {
    let key = screens::key(&screen.info);
    if key == screens::key(&OutputInfo::default()) {
        return; // never saw a screen
    }
    for (i, s) in screen.spaces.iter_mut().enumerate() {
        s.home.get_or_insert_with(|| Home {
            key: key.clone(),
            active: i == screen.active,
        });
    }
}

/// after scrolling the view `rest` further, it settles on a column's edge.
/// if the active column became invisible, the settled column becomes active.
fn snap(layout: &mut Workspace, area: &Area, rest: f64) {
    let rects = layout.rects(area);
    let (Some(first), Some(last)) = (rects.first(), rects.last()) else {
        return;
    };
    let (left, right) = (area.x + area.gaps, area.x + area.w - area.gaps);
    let to_left = |r: &[f64; 4]| left - r[0];
    let to_right = |r: &[f64; 4]| right - (r[0] + r[2]);
    // no space is left over at the start or the end.
    let most = to_left(first);
    let least = to_right(last).min(most);
    let all = rects.iter().enumerate();
    let all = all.flat_map(|(i, r)| [(i, to_left(r)), (i, to_right(r))]);
    let inside = |c: &(usize, f64)| (least - 0.5..=most + 0.5).contains(&c.1);
    let near = |c: &(usize, f64)| (c.1 - rest).abs();
    let best = all
        .filter(inside)
        .min_by(|a, b| near(a).total_cmp(&near(b)));
    let Some((i, shift)) = best else { return };
    let shown = |r: &[f64; 4]| r[0] + shift >= left - 0.5 && r[0] + r[2] + shift <= right + 0.5;
    let active = layout.active as usize;
    let next = if shown(&rects[active]) { active } else { i };
    layout.offset += rects[active][0] - rects[next][0] - shift;
    (layout.active, layout.has_prev) = (next as u32, 0);
}

/// a fullscreen window covers the bar, not the overlay.
fn covers_top(screen: &Screen) -> bool {
    let active = screen.space().layout.active();
    active.is_some_and(|c| c.mode == MODE_FULLSCREEN)
}

fn id_of(s: *mut Surface) -> u64 {
    s as u64
}

/// if no rule says anything, the window's state is used.
fn floats(rule: &Opening, surface: *mut Surface) -> bool {
    let own = || xdg::floats(unsafe { &*surface });
    rule.floating.unwrap_or_else(own)
}

impl Shell {
    pub fn new(config: &Config, real_ns: u64) -> Shell {
        let mut waiting = Screen::new(OutputId(0), OutputInfo::default());
        waiting.connected = false;
        let mut shell = Shell {
            gaps: 0.0,
            struts: Struts::default(),
            default_width: config.layout.default_width,
            outputs: Vec::new(),
            screens: vec![waiting],
            here: 0,
            last_output: 0,
            windows: Vec::new(),
            closing: Vec::new(),
            clock: Clock::new(real_ns, config.slowdown),
            now: 0.0,
            last_number: 0,
            next_id: 1, // odd numbers: they never collide with surface addresses
            focused: true,
            popups: Vec::new(),
            layers: Vec::new(),
            layer_rules: Vec::new(),
            window_rules: Vec::new(),
            carried: None,
            panning: None,
            map: None,
            trail: None,
            time: || 0,
        };
        shell.add_space(0);
        shell.configure(config);
        shell
    }

    /// the config changed. open windows keep their widths; window rules apply only to
    /// the ones opened after.
    pub fn configure(&mut self, config: &Config) {
        self.gaps = config.layout.gaps;
        self.struts = config.layout.struts;
        self.default_width = config.layout.default_width;
        self.clock.set_slowdown(config.slowdown);
        self.layer_rules.clone_from(&config.layer_rules);
        self.match_layer_rules();
        self.window_rules.clone_from(&config.window_rules);
        self.outputs.clone_from(&config.outputs);
        for k in 0..self.screens.len() {
            self.fit(k);
        }
    }

    /// rules or layers changed.
    pub(crate) fn match_layer_rules(&mut self) {
        for &s in &self.layers {
            if let Some(l) = layer::of(s) {
                let mut rules = self.layer_rules.iter().filter(|r| r.within_backdrop);
                l.backdrop = rules.any(|r| r.matches(&l.namespace));
            }
        }
    }

    /// recomputes the area's room left for the windows.
    fn fit(&mut self, k: usize) {
        let (s, gaps) = (self.struts, self.gaps);
        let screen = &mut self.screens[k];
        let f = screen.free;
        let (w, h) = ((f.x2 - f.x1) as f64, (f.y2 - f.y1) as f64);
        screen.area = Area {
            x: f.x1 as f64 + s.left,
            y: f.y1 as f64 + s.top,
            w: (w - s.left - s.right).max(1.0),
            h: (h - s.top - s.bottom).max(1.0),
            gaps,
            ..screen.area
        };
        for space in &mut screen.spaces {
            space.layout.refit(&screen.area);
            for f in &mut space.floating.windows {
                let size = xdg::window_size(unsafe { &*(f.window as *const Surface) });
                (f.x, f.y) = float::keep(f.x, f.y, size, screen.free);
            }
        }
    }

    /// connected screens. empty when no screen exists.
    pub fn outputs(&self) -> &[Screen] {
        match self.screens[0].connected {
            true => &self.screens,
            false => &[],
        }
    }

    pub fn screen(&self, id: OutputId) -> Option<&Screen> {
        self.outputs().iter().find(|s| s.id == id)
    }

    pub(crate) fn active_screen(&self) -> &Screen {
        &self.screens[self.here]
    }

    pub fn active_output(&self) -> Option<OutputId> {
        Some(self.active_screen())
            .filter(|s| s.connected)
            .map(|s| s.id)
    }

    pub fn output_at(&self, x: f64, y: f64) -> Option<OutputId> {
        let screen = self.screens.iter().find(|s| s.contains(x, y));
        screen.map(|s| s.id)
    }

    /// the nearest point inside the screens. a cursor going out from `from` into empty space
    /// stops at the edge of its own screen.
    pub(crate) fn nearest(&self, from: Option<(f64, f64)>, x: f64, y: f64) -> (f64, f64) {
        if self.outputs().is_empty() || self.output_at(x, y).is_some() {
            return (x, y);
        }
        let own = from.and_then(|(x, y)| self.output_at(x, y));
        let near = self.outputs().iter().map(|s| {
            let [l, t, w, h] = s.rect().map(f64::from);
            let at = (x.clamp(l, l + w - 1.0), y.clamp(t, t + h - 1.0));
            let far = (at.0 - x).powi(2) + (at.1 - y).powi(2);
            (Some(s.id) != own, far, at)
        });
        let best = near.min_by(|a, b| a.0.cmp(&b.0).then(a.1.total_cmp(&b.1)));
        best.expect("an output exists").2
    }

    /// the mouse moved to this screen; `true` if it changed.
    pub(crate) fn focus_output(&mut self, id: OutputId) -> bool {
        let at = self.screens.iter().position(|s| s.id == id);
        let changed = at.is_some_and(|k| k != self.here);
        self.here = at.unwrap_or(self.here);
        if changed {
            self.send_sizes();
        }
        changed
    }

    /// connected screens changed. windows on the unchanged ones don't move; windows move to their
    /// new places without animation.
    pub fn set_outputs(&mut self, server: &mut Server, infos: &[OutputInfo]) {
        self.drop_map();
        let infos = infos.to_vec(); // the backend never gets the closed ones
        let places = screens::arrange(&infos, &self.outputs);
        for (info, at) in infos.iter().zip(&places) {
            let asked = screens::config_of(info, &self.outputs).and_then(|c| c.position);
            if asked.is_some_and(|p| p != *at) {
                eprintln!("zeppelin: {} overlaps another output, moved", info.name);
            }
        }
        let keys: Vec<String> = infos.iter().map(screens::key).collect();
        let key_at = |s: &Screen| {
            let key = screens::key(&s.info);
            keys.iter().position(|k| s.connected && *k == key)
        };
        let known: Vec<Option<usize>> = self.screens.iter().map(key_at).collect();
        let here = self.screens[self.here].id;
        let mut fresh = Vec::new();
        for (i, info) in infos.iter().enumerate() {
            if !known.contains(&Some(i)) {
                self.last_output += 1;
                fresh.push(Screen::new(OutputId(self.last_output), info.clone()));
            }
        }
        let gone: Vec<OutputId> = (self.screens.iter().zip(&known))
            .filter(|(s, k)| s.connected && k.is_none())
            .map(|(s, _)| s.id)
            .collect();
        let new_keys: Vec<String> = fresh.iter().map(|s| screens::key(&s.info)).collect();
        self.screens.append(&mut fresh);
        // connected screens in the given order, leaving ones at the end.
        self.screens.sort_by_key(|s| {
            let key = screens::key(&s.info);
            let gone = gone.contains(&s.id) || !s.connected;
            let at = keys.iter().position(|k| *k == key);
            (gone, at)
        });
        let mut here = here;
        // if there is a new screen, the leaving ones go to it; otherwise the first takes the others along and waits.
        while self.screens.len() > infos.len().max(1) {
            let old = self.screens.pop().expect("checked");
            if old.id == here {
                here = self.screens[0].id;
            }
            // layers opened with no screen move to the incoming screen.
            if !old.connected {
                for l in self.layers.iter().filter_map(|&s| layer::of(s)) {
                    if l.output == old.id && !l.closed {
                        l.output = self.screens[0].id;
                    }
                }
            }
            self.take_spaces(old);
        }
        if infos.is_empty() {
            let last = &mut self.screens[0];
            leave_home(last);
            last.connected = false;
        }
        for (k, (info, at)) in infos.iter().zip(places).enumerate() {
            let screen = &mut self.screens[k];
            (screen.info, screen.at) = (info.clone(), at);
            let (w, h) = (info.mode.width as i32, info.mode.height as i32);
            if screen.size() != (w, h) {
                (screen.area.out_w, screen.area.out_h) = (w as f64, h as f64);
                screen.free = Rect {
                    x1: 0,
                    y1: 0,
                    x2: w,
                    y2: h,
                };
            }
        }
        for (k, key) in keys.iter().enumerate() {
            if new_keys.contains(key) {
                self.bring_home(k, key);
            }
        }
        self.here = self.screens.iter().position(|s| s.id == here).unwrap_or(0);
        for k in 0..self.screens.len() {
            self.ensure_empty_last(k);
            let screen = &mut self.screens[k];
            screen.active = screen.active.min(screen.spaces.len() - 1);
            screen.switch.jump(screen.active as f64);
            self.fit(k);
        }
        for l in self.layers.iter().filter_map(|&s| layer::of(s)) {
            if gone.contains(&l.output) {
                l.close();
            }
        }
        layer::arrange(self);
        let surfaces = server.surfaces().to_vec();
        server.outputs.update(self.outputs(), &surfaces);
        self.retarget();
        for w in &mut self.windows {
            w.x.jump(w.x.target());
            w.w.jump(w.w.target());
        }
        self.send_sizes();
        server.core.dirty = 1;
    }

    /// the filled areas of the leaving screen are appended to the end of the first screen.
    fn take_spaces(&mut self, mut old: Screen) {
        leave_home(&mut old);
        // the new screen that takes in those left without a screen also shows the area being looked at.
        let shown = (!old.connected).then(|| old.space().id);
        let host = &mut self.screens[0];
        let at = host.spaces.iter().rposition(|s| !s.is_empty());
        let at = at.map_or(0, |i| i + 1);
        let bare = at == 0;
        let before = host.spaces.len();
        let moved = old.spaces.into_iter().filter(|s| !s.is_empty());
        host.spaces.splice(at..at, moved);
        if host.active >= at {
            host.active += host.spaces.len() - before; // it was looking at the empty area
        }
        let shown = host.spaces.iter().position(|s| Some(s.id) == shown);
        if let Some(i) = shown.or(bare.then_some(0)) {
            host.active = i;
        }
    }

    /// filled areas leaving this screen come back, keeping their order.
    fn bring_home(&mut self, k: usize, key: &str) {
        let mine = |s: &mut Space| s.home.as_ref().is_some_and(|h| h.key == key);
        let mut back = Vec::new();
        for (i, screen) in self.screens.iter_mut().enumerate() {
            if i == k {
                continue;
            }
            let shown = screen.spaces.get(screen.active).map(|s| s.id);
            back.extend(screen.spaces.extract_if(.., mine).filter(|s| !s.is_empty()));
            let still = screen.spaces.iter().position(|s| Some(s.id) == shown);
            // if the area looked at left, it's not empty: the nearest of the rest is looked at.
            let full = screen.spaces.iter().rposition(|s| !s.is_empty());
            screen.active = still.unwrap_or(screen.active.min(full.unwrap_or(0)));
        }
        let screen = &mut self.screens[k];
        let active = back
            .iter()
            .position(|s| s.home.as_ref().is_some_and(|h| h.active));
        if !back.is_empty() && screen.spaces.iter().all(Space::is_empty) {
            screen.active = active.unwrap_or(0);
        }
        screen.spaces.splice(0..0, back);
        for s in &mut screen.spaces {
            s.home = s.home.take().filter(|h| h.key != key);
        }
    }

    /// the room left by layers. if it changes, the windows move to their new sizes.
    pub(crate) fn set_reserved(&mut self, id: OutputId, free: Rect) {
        if let Some(k) = self
            .screens
            .iter()
            .position(|s| s.id == id && s.free != free)
        {
            self.screens[k].free = free;
            self.fit(k);
        }
    }

    /// the active screen's size.
    pub fn output(&self) -> (f64, f64) {
        let a = &self.active_screen().area;
        (a.out_w, a.out_h)
    }

    fn new_id(&mut self) -> u64 {
        self.next_id += 2;
        self.next_id
    }

    fn next_number(&mut self) -> u64 {
        self.last_number += 1;
        self.last_number
    }

    /// a window was focused.
    pub(crate) fn touch(&mut self, surface: *mut Surface, at: Duration) {
        if let Some(w) = self.windows.iter_mut().find(|w| w.surface == surface) {
            w.focused_at = Some(at);
        }
    }

    fn spaces(&self) -> impl Iterator<Item = (At, &Space)> {
        let screens = self.screens.iter().enumerate();
        screens.flat_map(|(k, s)| s.spaces.iter().enumerate().map(move |(i, s)| ((k, i), s)))
    }

    /// activates the area with the given number, together with its screen; `false` if none.
    pub(crate) fn show_space(&mut self, number: u64) -> bool {
        let at = self.spaces().find(|(_, s)| s.number == number);
        let Some((at, _)) = at else { return false };
        self.tick();
        self.switch_to(at);
        self.send_sizes();
        true
    }

    /// the summary told to the outside.
    pub fn view(&self) -> View {
        let named = |s: &Screen| s.connected.then(|| (s.id, s.info.name.clone()));
        let number = |id: u64| {
            let find = |w: &&Window| id_of(w.surface) == id;
            self.windows.iter().find(find).map(|w| w.number)
        };
        let spaces = self.spaces().map(|((k, i), s)| SpaceInfo {
            id: s.number,
            output: named(&self.screens[k]),
            focused: (k, i) == self.current(),
            index: (i + 1).min(255) as u8,
            active: i == self.screens[k].active,
            active_window: s.active().and_then(number),
        });
        let focused = self.active_screen().space().active().and_then(number);
        let windows = self.windows.iter().filter_map(|w| {
            let id = id_of(w.surface);
            let space = self.at(self.space_of(id)?);
            let column = space.column_of(id);
            let mode = column.map(|c| space.layout.columns[c].mode);
            let surface = unsafe { &*w.surface };
            let top = unsafe { xdg::toplevel_of(surface) }?;
            Some(WindowInfo {
                id: w.number,
                title: top.title.clone(),
                app_id: top.app_id.clone(),
                pid: unsafe { (*surface.client).pid },
                space: space.number,
                column: column.map(|c| (c, space.stacks.row(id))),
                fullscreen: mode == Some(MODE_FULLSCREEN),
                maximized: mode == Some(MODE_MAXIMIZED),
                focused: focused == Some(w.number),
                rect: [w.x.target(), w.y.target(), w.w.target(), w.h],
                parent: number(id_of(xdg::parent_of(surface))),
                focused_at: w.focused_at,
            })
        });
        View {
            windows: windows.collect(),
            spaces: spaces.collect(),
            focused,
            overview: self.is_map_open(),
            outputs: self.outputs().iter().filter_map(named).collect(),
        }
    }

    /// applies a request from outside; `false` if there is no window.
    /// the window with the given number; `None` if it has closed.
    pub fn numbered(&self, number: u64) -> Option<*mut Surface> {
        let w = self.windows.iter().find(|w| w.number == number);
        w.map(|w| w.surface)
    }

    pub(crate) fn number_of(&self, surface: *mut Surface) -> Option<u64> {
        let w = self.windows.iter().find(|w| w.surface == surface);
        w.map(|w| w.number)
    }

    pub(crate) fn act_on(&mut self, number: u64, act: WindowAct) -> bool {
        let Some(w) = self.windows.iter().find(|w| w.number == number) else {
            return false;
        };
        let (surface, id) = (w.surface, id_of(w.surface));
        let Some(space) = self.space_of(id) else {
            return false;
        };
        self.tick();
        let column = self.at(space).column_of(id);
        let mode = column.map(|c| self.at(space).layout.columns[c].mode);
        match act {
            WindowAct::Activate => self.activate(surface),
            WindowAct::Close => unsafe { xdg::close(&*surface) },
            WindowAct::Fullscreen(true) if column.is_none() => self.fullscreen_float(id, true),
            WindowAct::Fullscreen(true) => self.set_mode(id, space, MODE_FULLSCREEN),
            WindowAct::Maximize(true) => self.set_mode(id, space, MODE_MAXIMIZED),
            WindowAct::Fullscreen(false) if mode == Some(MODE_FULLSCREEN) => {
                self.leave_fullscreen(id, space);
            }
            WindowAct::Maximize(false) if mode == Some(MODE_MAXIMIZED) => {
                self.set_mode(id, space, MODE_NORMAL);
            }
            WindowAct::Fullscreen(false) | WindowAct::Maximize(false) => {}
        }
        self.retarget();
        self.send_sizes();
        true
    }

    fn add_space(&mut self, screen: usize) {
        let (id, number) = (self.new_id(), self.next_number());
        self.screens[screen].spaces.push(Space {
            id,
            number,
            layout: Box::default(),
            stacks: Stacks::default(),
            floating: Floating::default(),
            home: None,
        });
    }

    fn at(&self, (screen, space): At) -> &Space {
        &self.screens[screen].spaces[space]
    }

    /// the size of the area and the screen it stands on.
    fn at_mut(&mut self, (screen, space): At) -> (&mut Space, Area) {
        let screen = &mut self.screens[screen];
        (&mut screen.spaces[space], screen.area)
    }

    /// the place of the active workspace.
    fn current(&self) -> At {
        (self.here, self.screens[self.here].active)
    }

    fn layout(&mut self) -> &mut Workspace {
        let at = self.current();
        &mut self.at_mut(at).0.layout
    }

    /// the window's workspace and column.
    fn find(&self, id: u64) -> Option<(At, usize)> {
        let find = |(at, s): (At, &Space)| s.column_of(id).map(|c| (at, c));
        self.spaces().find_map(find)
    }

    /// the window's workspace; in its column or floating.
    fn space_of(&self, id: u64) -> Option<At> {
        let has = |s: &Space| s.floating.get(id).is_some() || s.column_of(id).is_some();
        self.spaces().find(|(_, s)| has(s)).map(|(at, _)| at)
    }

    /// the screen of the window or layer; for a popup, its parent's.
    pub fn output_of(&self, surface: *mut Surface) -> Option<OutputId> {
        let root = popup::window_of(tree::root_of(surface))?;
        if let Some(l) = layer::of(root) {
            return self.screen(l.output).map(|s| s.id);
        }
        let screen = &self.screens[self.space_of(id_of(root))?.0];
        screen.connected.then_some(screen.id)
    }

    /// shares its column with other windows.
    pub(crate) fn is_stacked(&self, surface: *mut Surface) -> bool {
        let id = id_of(surface);
        self.spaces().any(|(_, s)| s.stacks.of(id).is_some())
    }

    pub fn is_floating(&self, surface: *mut Surface) -> bool {
        let id = id_of(surface);
        self.spaces().any(|(_, s)| s.floating.get(id).is_some())
    }

    /// the window keyboard focus should be on.
    pub fn active_window(&self) -> Option<*mut Surface> {
        self.active_screen()
            .space()
            .active()
            .map(|w| w as *mut Surface)
    }

    /// the order of the visible area on the active screen, from 0.
    pub fn workspace(&self) -> usize {
        self.active_screen().active
    }

    pub fn workspace_count(&self) -> usize {
        self.active_screen().spaces.len()
    }

    /// rules that match the window, with its current app id and title.
    fn opening(&self, surface: *mut Surface) -> Opening {
        let top = unsafe { xdg::toplevel_of(&*surface) };
        top.map_or_else(Opening::default, |t| {
            config::opening(&self.window_rules, &t.app_id, &t.title)
        })
    }

    /// the width of a new column.
    fn column_size(&self, width: Width) -> (f64, f64) {
        let area = &self.active_screen().area;
        let mut trial = Workspace::default();
        trial.insert(area, Column::new(0, width));
        let [_, _, w, h] = trial.rects(area)[0];
        (w, h)
    }

    /// the size a rule gives a floating window; the window picks the height.
    fn floating_size(&self, rule: &Opening) -> Option<(f64, f64)> {
        let width = rule.width.flatten()?;
        Some((self.column_size(width).0, 0.0))
    }

    /// the state to request from a window that isn't visible yet.
    pub(crate) fn opening_want(&self, surface: *mut Surface) -> Want {
        let rule = self.opening(surface);
        if let Some(output) = xdg::wants_fullscreen(unsafe { &*surface }) {
            let asked = output.and_then(|o| self.screen(o));
            let (w, h) = asked.unwrap_or(self.active_screen()).size();
            return Want {
                width: w,
                height: h,
                activated: self.focused && rule.focused != Some(false),
                fullscreen: true,
                ..Want::default()
            };
        }
        let (width, height) = if floats(&rule, surface) {
            self.floating_size(&rule).unwrap_or_default()
        } else {
            let width = rule.width.unwrap_or(Some(self.default_width));
            let (w, h) = self.column_size(width.unwrap_or(self.default_width));
            (width.map_or(0.0, |_| w), h)
        };
        Want {
            width: width as i32,
            height: height as i32,
            activated: self.focused && rule.focused != Some(false),
            ..Want::default()
        }
    }

    /// `turn` with a single screen; if the screen's size changed, that is applied first.
    pub fn step(&mut self, server: &mut Server, real_ns: u64, size: (u32, u32)) {
        let (w, h) = (size.0 as i32, size.1 as i32);
        if self.outputs().first().is_none_or(|s| s.size() != (w, h)) {
            self.set_outputs(server, &[OutputInfo::window(size)]);
        }
        self.turn(server, real_ns);
    }

    /// at the start of each frame: time, and the windows opened and closed.
    pub fn turn(&mut self, server: &mut Server, real_ns: u64) {
        self.advance(server, real_ns);
        layer::arrange(self);
        self.sync(server);
    }

    /// before any job that starts animations: time spent idle is not counted as animation time.
    fn tick(&mut self) {
        self.now = self.clock.advance((self.time)());
    }

    /// advances the time; clears the finished animations.
    fn advance(&mut self, server: &mut Server, real_ns: u64) {
        self.now = self.clock.advance(real_ns);
        let now = self.now;
        for w in &mut self.windows {
            w.opening = w.opening.filter(|t| !t.is_done(now));
        }
        for i in (0..self.closing.len()).rev() {
            if self.closing[i].fade.is_done(now) {
                discard(server, self.closing.swap_remove(i));
            }
        }
        self.advance_map(real_ns);
        for k in 0..self.screens.len() {
            // on the map, the order of the areas would slide the window underneath.
            let still = self.map.is_none() && self.panning != Some(self.screens[k].id);
            if still && self.screens[k].switch.is_done(now) {
                self.drop_empty_spaces(server, k);
            }
        }
    }

    /// something will still change on the next frame.
    pub fn is_animating(&self) -> bool {
        let moving = |w: &Window| {
            let still = [&w.x, &w.y, &w.w].iter().all(|a| a.is_done(self.now));
            w.opening.is_some() || !still
        };
        !self.closing.is_empty()
            || self.map_is_moving()
            || self.screens.iter().any(|s| !s.switch.is_done(self.now))
            || self.windows.iter().any(moving)
    }

    /// abandoned empty areas go; there is always one empty area at the end.
    fn drop_empty_spaces(&mut self, server: &mut Server, k: usize) {
        let screen = &mut self.screens[k];
        for i in (0..screen.spaces.len()).rev() {
            let last = i + 1 == screen.spaces.len();
            if last || i == screen.active || !screen.spaces[i].is_empty() {
                continue;
            }
            let id = screen.spaces.remove(i).id;
            if i < screen.active {
                screen.active -= 1;
                screen.switch.shift(-1.0);
            }
            for k in (0..self.closing.len()).rev() {
                if self.closing[k].space == id {
                    discard(server, self.closing.swap_remove(k));
                }
            }
        }
        // if the last two areas are both empty, one is extra.
        while screen.spaces.len() > 1 {
            let n = screen.spaces.len();
            if !screen.spaces[n - 2].is_empty() || screen.active + 1 == n {
                break;
            }
            screen.spaces.pop();
        }
    }

    fn ensure_empty_last(&mut self, screen: usize) {
        let last = self.screens[screen].spaces.last();
        if last.is_none_or(|s| !s.is_empty()) {
            self.add_space(screen);
        }
    }

    fn switch_to(&mut self, (screen, space): At) {
        self.here = screen;
        let screen = &mut self.screens[screen];
        screen.active = space.min(screen.spaces.len() - 1);
        screen.switch.retarget(screen.active as f64, self.now);
        self.bring_carried();
    }

    /// the given-order area of the active screen.
    fn show(&mut self, index: usize) {
        self.switch_to((self.here, index));
    }

    /// hands the layout's targets out to the windows.
    fn retarget(&mut self) {
        let now = self.now;
        let all = self.screens.iter();
        for (area, space) in all.flat_map(|s| s.spaces.iter().map(|space| (&s.area, space))) {
            for (_, id, [x, y, w, h]) in space.tiles(area) {
                let of = |win: &&mut Window| id_of(win.surface) == id;
                if let Some(win) = self.windows.iter_mut().find(of) {
                    win.x.retarget(x, now);
                    match win.base == (area.y, area.h) {
                        true => win.y.retarget(y, now),
                        false => win.y.jump(y),
                    }
                    win.base = (area.y, area.h);
                    win.w.retarget(w, now);
                    win.h = h;
                }
            }
            for f in &space.floating.windows {
                let of = |win: &&mut Window| id_of(win.surface) == f.window;
                if let Some(win) = self.windows.iter_mut().find(of) {
                    let own = xdg::window_size(unsafe { &*win.surface });
                    let lifted = self.carried.is_some_and(|c| c.id == f.window);
                    let (w, h) = f.size.filter(|_| lifted).unwrap_or(own);
                    win.x.jump(f.x);
                    win.y.jump(f.y);
                    win.w.jump(w);
                    win.h = h;
                }
            }
        }
        self.regroup();
    }

    /// handles opened and closed windows and client requests; reports new sizes.
    fn sync(&mut self, server: &mut Server) {
        let tops: Vec<_> = server.toplevels().iter().map(|t| t.surface).collect();
        let gone: Vec<_> = self
            .windows
            .iter()
            .map(|w| w.surface)
            .filter(|s| !tops.contains(s))
            .collect();
        for s in gone {
            self.forget(server, s);
        }
        for s in tops {
            let mut focus = true;
            if !self.windows.iter().any(|w| w.surface == s) {
                let rule = self.opening(s);
                focus = rule.focused != Some(false);
                self.open(s, &rule);
            }
            let (requests, min_w, max_w) = unsafe { xdg::take_requests(&mut *s) };
            if let Some((space, i)) = self.find(id_of(s)) {
                self.limit(space, i, id_of(s), (min_w, max_w));
                for r in requests {
                    self.request(id_of(s), space, r);
                }
            } else {
                for r in requests {
                    if let Request::Fullscreen(output) = r {
                        self.fullscreen_float(id_of(s), focus);
                        if let Some(space) = self.space_of(id_of(s)) {
                            self.request(id_of(s), space, Request::Fullscreen(output));
                        }
                    }
                }
            }
        }
        self.retarget();
        self.send_sizes();
    }

    /// a column stops at the width all of its windows allow.
    fn limit(&mut self, at: At, column: usize, id: u64, limits: (f64, f64)) {
        let mut all = self.windows.iter_mut();
        if let Some(w) = all.find(|w| id_of(w.surface) == id) {
            w.limits = limits;
        }
        let (mut least, mut most) = (0.0f64, 0.0f64);
        for t in self.at(at).stacks.mates(id) {
            let of = |w: &&Window| id_of(w.surface) == t.window;
            let (min, max) = self
                .windows
                .iter()
                .find(of)
                .map_or((0.0, 0.0), |w| w.limits);
            least = least.max(min);
            most = match (most > 0.0, max > 0.0) {
                (true, true) => most.min(max),
                _ => most.max(max),
            };
        }
        let (space, area) = self.at_mut(at);
        let c = &mut space.layout.columns[column];
        if (c.min_w, c.max_w) != (least, most) {
            (c.min_w, c.max_w) = (least, most);
            space.layout.refit(&area);
        }
    }

    /// puts a window that was shown but not yet recognized into the layout.
    pub(crate) fn adopt(&mut self, server: &mut Server, surface: *mut Surface) {
        if !self.windows.iter().any(|w| w.surface == surface) {
            self.tick();
            self.sync(server);
        }
    }

    /// removes the popup from the list; was it in the list?
    pub(crate) fn drop_popup(&mut self, s: *mut Surface) -> bool {
        let n = self.popups.len();
        self.popups.retain(|&p| p != s);
        self.popups.len() < n
    }

    /// where the window will stop when the animation ends: inside its screen, and the screen's size.
    /// `None` if it's on an invisible workspace or will end up outside the screen.
    pub(crate) fn target_of(&self, surface: *mut Surface) -> Option<((f64, f64), (f64, f64))> {
        if let Some(l) = layer::of(surface) {
            let screen = self.screen(l.output)?;
            let shown = unsafe { (*surface).mapped } != 0;
            let at = (l.rect[0] as f64, l.rect[1] as f64);
            return shown.then_some((at, (screen.area.out_w, screen.area.out_h)));
        }
        let w = self.windows.iter().find(|w| w.surface == surface)?;
        let (k, space) = self.space_of(id_of(surface))?;
        let screen = &self.screens[k];
        let size = (screen.area.out_w, screen.area.out_h);
        let (x, right) = (w.x.target().round(), w.x.target() + w.w.target());
        let seen = space == screen.active && x < size.0 && right > 0.0;
        seen.then_some(((x, w.y.target().round()), size))
    }

    /// the place and size the window will stop at, inside the workspace.
    fn target_rect(&self, id: u64) -> Option<[f64; 4]> {
        let w = self.windows.iter().find(|w| id_of(w.surface) == id)?;
        Some([w.x.target(), w.y.target(), w.w.target(), w.h])
    }

    fn open_floating(&mut self, surface: *mut Surface, rule: &Opening) {
        let id = id_of(surface);
        let parent = id_of(xdg::parent_of(unsafe { &*surface }));
        // a dialog opens inside the area of the window it belongs to.
        let space = self.space_of(parent).unwrap_or(self.current());
        let f = self.screens[space.0].free;
        let free = [f.x1, f.y1, f.x2 - f.x1, f.y2 - f.y1].map(f64::from);
        let over = self.target_rect(parent).unwrap_or(free);
        let size = xdg::window_size(unsafe { &*surface });
        let (x, y) = match rule.position {
            Some(at) => float::anchored(at, size, f),
            None => float::centered(over, size, f),
        };
        let column = self.new_column(surface, rule);
        let window = FloatWindow {
            window: id,
            x,
            y,
            size: self.floating_size(rule),
            column,
            index: usize::MAX,
            parent,
        };
        let focus = rule.focused != Some(false);
        self.at_mut(space).0.float(window, focus);
        // its parent may be in another area; it only moves there if a rule asks.
        if rule.focused == Some(true) && space != self.current() {
            self.switch_to(space);
        }
        self.ensure_empty_last(space.0);
        let number = self.next_number();
        self.windows.push(Window {
            surface,
            x: Animated::new(0.0, MOVE_STIFFNESS, 0.01),
            w: Animated::new(0.0, MOVE_STIFFNESS, 0.01),
            y: Animated::new(0.0, MOVE_STIFFNESS, 0.01),
            h: 0.0,
            base: (0.0, 0.0),
            limits: (0.0, 0.0),
            opening: Some(Timed::ease_out_expo(self.now, FADE_S)),
            home: None,
            wide: false,
            number,
            focused_at: None,
        });
        self.retarget();
    }

    /// moves a floating window with the mouse; if the mouse (at `to` on the common plane) moves to another
    /// screen, the window goes too.
    pub(crate) fn drag(&mut self, surface: *mut Surface, dx: f64, dy: f64, to: (f64, f64)) {
        let id = id_of(surface);
        let size = xdg::window_size(unsafe { &*surface });
        let Some(from) = self.space_of(id).filter(|_| self.is_floating(surface)) else {
            return;
        };
        let under = self.screens.iter().position(|s| s.contains(to.0, to.1));
        let screen = under.unwrap_or(from.0);
        let mut at = from;
        let (mut dx, mut dy) = (dx, dy);
        if screen != from.0 {
            let (old, new) = (self.screens[from.0].at, self.screens[screen].at);
            (dx, dy) = (dx + (old.0 - new.0) as f64, dy + (old.1 - new.1) as f64);
            at = (screen, self.screens[screen].active);
            if let Some(f) = self.at_mut(from).0.floating.remove(id) {
                self.at_mut(at).0.floating.push(f);
            }
            self.ensure_empty_last(screen);
            self.here = screen;
        }
        let free = self.screens[screen].free;
        let carried = self.carried.as_mut().filter(|c| c.id == id);
        let loose = carried.map(|c| c.at = to).is_some();
        if let Some(f) = self.at_mut(at).0.floating.get_mut(id) {
            // the torn-out window stays at the tip of the mouse; it may go under the bar too.
            (f.x, f.y) = match loose {
                true => (f.x + dx, f.y + dy),
                false => float::keep(f.x + dx, f.y + dy, size, free),
            };
        }
        self.retarget();
        if at != from {
            self.send_sizes();
        }
    }

    /// a window's request in its column. while fullscreen, enlarge requests only change what it returns to.
    fn request(&mut self, id: u64, space: At, r: Request) {
        let here = self.at(space);
        let mode = here.column_of(id).map(|i| here.layout.columns[i].mode);
        let full = mode == Some(MODE_FULLSCREEN);
        match r {
            Request::Fullscreen(output) => {
                let to = output.and_then(|o| self.screens.iter().position(|s| s.id == o));
                let to = to.filter(|&k| self.screens[k].connected);
                let space = to.map_or(space, |k| self.bring_to(id, space, k));
                self.set_mode(id, space, MODE_FULLSCREEN);
            }
            Request::LeaveFullscreen if full => self.leave_fullscreen(id, space),
            Request::LeaveFullscreen => {}
            Request::Maximize | Request::Unmaximize if full => {
                let mut all = self.windows.iter_mut();
                if let Some(w) = all.find(|w| id_of(w.surface) == id) {
                    w.wide = r == Request::Maximize;
                }
            }
            Request::Maximize => self.set_mode(id, space, MODE_MAXIMIZED),
            Request::Unmaximize => self.set_mode(id, space, MODE_NORMAL),
        }
    }

    /// moves the window in its column to the visible area of the given screen; if it has focus, focus goes too.
    /// the one that returns is the area it finally stopped at.
    fn bring_to(&mut self, id: u64, from: At, screen: usize) -> At {
        let to = (screen, self.screens[screen].active);
        let focused = from == self.current() && self.at(from).active() == Some(id);
        let Some(i) = self.at(from).column_of(id).filter(|_| from.0 != screen) else {
            return from;
        };
        let (source, area) = self.at_mut(from);
        let column = Column {
            window: id,
            ..source.layout.columns[i]
        };
        let (target, new_area) = self.at_mut(to);
        if !target.insert(&new_area, column, focused) {
            return from;
        }
        if focused {
            target.floating.active = None;
        }
        self.at_mut(from).0.take(&area, id);
        self.ensure_empty_last(to.0);
        if focused {
            self.switch_to(to);
        }
        self.settle(to);
        to
    }

    fn leave_fullscreen(&mut self, id: u64, space: At) {
        let wide = self
            .windows
            .iter()
            .any(|w| id_of(w.surface) == id && w.wide);
        let mode = if wide { MODE_MAXIMIZED } else { MODE_NORMAL };
        self.set_mode(id, space, mode);
    }

    /// changes the mode of the window in its column. a window that became fullscreen while floating returns
    /// to the floating layer when it leaves fullscreen.
    fn set_mode(&mut self, id: u64, space: At, mode: u32) {
        let Some(mut at) = self.at(space).column_of(id) else {
            return;
        };
        let was = self.at(space).layout.columns[at].mode;
        if mode == MODE_FULLSCREEN && self.at(space).stacks.of(id).is_some() {
            // a fullscreen window stands alone in a column.
            if !self.part(space, id, true) {
                return;
            }
            at = self.at(space).column_of(id).expect("just moved");
        }
        let of = |w: &&mut Window| id_of(w.surface) == id;
        let home = self.windows.iter_mut().find(of).and_then(|w| {
            if mode == MODE_FULLSCREEN && was != mode {
                w.wide = was == MODE_MAXIMIZED;
            }
            let leaves = mode != MODE_FULLSCREEN;
            leaves.then(|| w.home.take()).flatten()
        });
        let (space, area) = self.at_mut(space);
        if let Some(home) = home {
            space.take(&area, id);
            space.floating.push(home);
        } else {
            space.layout.set_mode(&area, at, mode);
        }
    }

    /// takes a window stacked on another out into its own column beside it. `false` if there's no room.
    fn part(&mut self, at: At, id: u64, right: bool) -> bool {
        let (space, area) = self.at_mut(at);
        let Some(i) = space.column_of(id) else {
            return false;
        };
        let column = Column {
            window: id,
            ..space.layout.columns[i]
        };
        if space.stacks.of(id).is_none() || space.layout.n as usize >= MAX_COLUMNS {
            return false;
        }
        space.take(&area, id);
        space.layout.focus(&area, i);
        space.layout.insert(&area, column);
        if !right {
            space.layout.move_active(&area, i);
        }
        space.floating.active = None;
        true
    }

    /// adds the active window to the column beside it, or takes it out into its own column.
    fn consume_or_expel(&mut self, right: bool) {
        let at = self.current();
        let (space, area) = self.at_mut(at);
        let Some(&column) = space
            .layout
            .active()
            .filter(|_| space.floating.active.is_none())
        else {
            return;
        };
        if space.stacks.of(column.window).is_some() {
            self.part(at, column.window, right);
            return;
        }
        let i = space.layout.active as usize;
        let to = if right { Some(i + 1) } else { i.checked_sub(1) };
        let Some(mate) = to.and_then(|k| space.layout.columns().get(k)).copied() else {
            return;
        };
        if [column.mode, mate.mode].contains(&MODE_FULLSCREEN) {
            return;
        }
        space.take(&area, column.window);
        space.join(mate.window, column.window, usize::MAX);
        let k = space.column_of(column.window).expect("just joined");
        space.layout.focus(&area, k);
    }

    fn fullscreen_float(&mut self, id: u64, focus: bool) {
        let Some(at) = self.space_of(id) else { return };
        self.carried = self.carried.filter(|c| c.id != id);
        let (space, area) = self.at_mut(at);
        let Some(f) = space.floating.get(id).copied() else {
            return;
        };
        if !space.insert(&area, f.column, focus) {
            return;
        }
        space.floating.remove(id);
        let of = |w: &&mut Window| id_of(w.surface) == id;
        if let Some(w) = self.windows.iter_mut().find(of) {
            w.home = Some(f);
        }
        self.set_mode(id, at, MODE_FULLSCREEN);
    }

    /// moves the active window between columns and the floating layer.
    fn toggle_floating(&mut self) {
        let at = self.current();
        let free = self.screens[at.0].free;
        let Some(id) = self.at(at).active() else {
            return;
        };
        self.carried = self.carried.filter(|c| c.id != id);
        let rect = self.target_rect(id).unwrap_or_default();
        let (space, area) = self.at_mut(at);
        if let Some(f) = space.floating.get(id).copied() {
            if space.layout.insert(&area, f.column) {
                space.floating.remove(id);
                space.floating.active = None;
                if f.index < space.layout.n as usize {
                    space.layout.move_active(&area, f.index);
                }
            }
        } else if let Some(index) = space.column_of(id) {
            let column = Column {
                window: id,
                ..space.layout.columns[index]
            };
            space.take(&area, id);
            let surface = unsafe { &*(id as *const Surface) };
            let size = xdg::window_size(surface);
            let (x, y) = float::centered(rect, size, free);
            space.floating.push(FloatWindow {
                window: id,
                x,
                y,
                size: None,
                column,
                index,
                parent: id_of(xdg::parent_of(surface)),
            });
        }
    }

    fn new_column(&self, surface: *mut Surface, rule: &Opening) -> Column {
        let own = || Width::Fixed(xdg::window_size(unsafe { &*surface }).0);
        let width = rule.width.unwrap_or(Some(self.default_width));
        Column::new(id_of(surface), width.unwrap_or_else(own))
    }

    fn open(&mut self, surface: *mut Surface, rule: &Opening) {
        if floats(rule, surface) {
            return self.open_floating(surface, rule);
        }
        let focus = rule.focused != Some(false);
        let column = self.new_column(surface, rule);
        let mut space = self.current();
        let neighbour = self.at(space).layout.active().map(|c| c.window);
        // a window that doesn't fit in a full area goes to the next one.
        loop {
            let (at, area) = self.at_mut(space);
            if at.insert(&area, column, focus) {
                break;
            }
            space.1 += 1;
            if space.1 == self.screens[space.0].spaces.len() {
                self.add_space(space.0);
            }
        }
        if focus && space != self.current() {
            self.switch_to(space);
        }
        self.ensure_empty_last(space.0);
        let number = self.next_number();
        self.windows.push(Window {
            surface,
            x: Animated::new(0.0, MOVE_STIFFNESS, 0.01),
            w: Animated::new(0.0, MOVE_STIFFNESS, 0.01),
            y: Animated::new(0.0, MOVE_STIFFNESS, 0.01),
            h: 0.0,
            base: (0.0, 0.0),
            limits: (0.0, 0.0),
            opening: Some(Timed::ease_out_expo(self.now, FADE_S)),
            home: None,
            wide: false,
            number,
            focused_at: None,
        });
        self.retarget();
        // a new column slides with the window it opened beside.
        let beside = self
            .windows
            .iter()
            .find(|w| Some(id_of(w.surface)) == neighbour)
            .map(|w| w.x);
        let new = self.windows.last_mut().expect("just added");
        let (x, w) = (new.x.target(), new.w.target());
        new.w.jump(w);
        new.x.jump(x);
        new.y.jump(new.y.target());
        if let Some(mut beside) = beside {
            beside.shift(x - beside.target());
            new.x = beside;
        }
    }

    /// the window closed or its surface is being destroyed: its last image fades out.
    pub(crate) fn forget(&mut self, server: &mut Server, surface: *mut Surface) {
        for p in self.closing.iter_mut().flat_map(|c| &mut c.parts) {
            p.home = p.home.filter(|&s| s != surface);
        }
        let Some(at) = self.windows.iter().position(|w| w.surface == surface) else {
            return;
        };
        self.tick();
        let shown = self
            .scene()
            .into_iter()
            .find(|p| p.what == What::Window(surface));
        let window = self.windows.remove(at);
        let Some(space) = self.space_of(id_of(surface)) else {
            return;
        };
        let rect = [
            window.x.value(self.now),
            window.y.value(self.now),
            window.w.value(self.now),
            window.h,
        ];
        let whole = content::of(unsafe { &*surface }).map(|c| tile(c, rect));
        let mut parts = Vec::new();
        if let (Some((origin, clip)), true) = (whole, shown.is_some()) {
            for (s, x, y) in tree::nodes(surface) {
                let id = self.new_id();
                let at = (origin.0 - rect[0] + x, origin.1 - rect[1] + y);
                let content = content::take_for_closing(server, unsafe { &mut *s });
                let home = (s != surface).then_some(s);
                parts.extend(content.map(|content| Part {
                    id,
                    content,
                    at,
                    home,
                }));
            }
            let id = self.at(space).id;
            self.closing.push(Closing {
                space: id,
                rect,
                clip: (clip[2], clip[3]),
                parts,
                fade: Timed::ease_out_quad(self.now, FADE_S),
            });
        }
        self.carried = self.carried.filter(|c| c.id != id_of(surface));
        self.map_forget(id_of(surface));
        self.remove_from(space, id_of(surface));
        self.retarget();
        server.core.dirty = 1;
    }

    /// removes the window from its area. a floating window's focus goes back to its parent.
    fn remove_from(&mut self, space: At, id: u64) {
        let (space, area) = self.at_mut(space);
        if space.column_of(id).is_some() {
            return space.take(&area, id);
        }
        let had_focus = space.floating.active == Some(id);
        let Some(f) = space.floating.remove(id) else {
            return;
        };
        if had_focus {
            if space.floating.get(f.parent).is_some() {
                space.floating.active = Some(f.parent);
            } else if let Some(at) = space.column_of(f.parent) {
                space.choose(f.parent);
                space.layout.focus(&area, at);
            }
        }
    }

    fn send_sizes(&self) {
        for (at, space) in self.spaces() {
            for (i, id, r) in space.tiles(&self.screens[at.0].area) {
                let c = &space.layout.columns[i];
                let active = at == self.current() && space.active() == Some(id);
                let want = Want {
                    width: r[2] as i32,
                    height: r[3] as i32,
                    activated: active && self.focused,
                    maximized: c.mode == MODE_MAXIMIZED,
                    fullscreen: c.mode == MODE_FULLSCREEN,
                };
                unsafe { xdg::request(&mut *(id as *mut Surface), want) };
            }
            for f in &space.floating.windows {
                let active = at == self.current() && space.active() == Some(f.window);
                let (width, height) = f.size.unwrap_or_default();
                let want = Want {
                    width: width as i32,
                    height: height as i32,
                    activated: active && self.focused,
                    ..Want::default()
                };
                unsafe { xdg::request(&mut *(f.window as *mut Surface), want) };
            }
        }
    }

    /// applies the action. actions with no counterpart return `false`.
    pub fn act(&mut self, server: &mut Server, action: &Action) -> bool {
        self.tick();
        let area = self.active_screen().area;
        let (current, workspace) = (self.current(), self.workspace());
        let before = self.active_window();
        let at = self.layout().active as usize;
        let columns = matches!(
            action,
            Action::FocusColumnLeft
                | Action::FocusColumnRight
                | Action::MoveColumnLeft
                | Action::MoveColumnRight
        );
        if columns && self.layout().n > 0 {
            self.at_mut(current).0.floating.active = None;
        }
        match action {
            Action::FocusColumnLeft => self.layout().focus(&area, at.wrapping_sub(1)),
            Action::FocusColumnRight => self.layout().focus(&area, at + 1),
            Action::MoveColumnLeft => self.layout().move_active(&area, at.wrapping_sub(1)),
            Action::MoveColumnRight => self.layout().move_active(&area, at + 1),
            Action::FocusWindow { down } => {
                let (space, _) = self.at_mut(current);
                let column = space.active().filter(|_| space.floating.active.is_none());
                if let Some(to) = column.and_then(|w| space.stacks.neighbour(w, *down)) {
                    space.choose(to);
                }
            }
            Action::MoveWindow { down } => {
                let (space, _) = self.at_mut(current);
                if let Some(w) = space.active().filter(|_| space.floating.active.is_none()) {
                    space.stacks.shift(w, *down);
                }
            }
            Action::ConsumeOrExpel { right } => self.consume_or_expel(*right),
            Action::FocusWorkspace(n) => self.show(n - 1),
            Action::FocusWorkspaceUp => self.show(workspace.saturating_sub(1)),
            Action::FocusWorkspaceDown => self.show(workspace + 1),
            Action::MoveToWorkspace(n) => self.send_to((self.here, n - 1)),
            Action::MoveToWorkspaceUp => self.send_to((self.here, workspace.saturating_sub(1))),
            Action::MoveToWorkspaceDown => self.send_to((self.here, workspace + 1)),
            Action::FocusMonitor(side) => {
                if let Some(k) = self.beside(*side) {
                    self.here = k;
                }
            }
            Action::MoveToMonitor(side) => {
                if let Some(k) = self.beside(*side) {
                    self.send_to((k, self.screens[k].active));
                }
            }
            Action::MaximizeColumn => self.toggle(MODE_MAXIMIZED),
            Action::FullscreenWindow => self.toggle(MODE_FULLSCREEN),
            Action::ToggleFloating => self.toggle_floating(),
            Action::SwitchFocusFloating => {
                let floating = &mut self.at_mut(current).0.floating;
                floating.active = match floating.active {
                    Some(_) => None,
                    None => floating.windows.last().map(|w| w.window),
                };
            }
            Action::ToggleDebugPanel => server.toggle_debug(),
            Action::ToggleOverview => self.toggle_map(),
            Action::OpenOverview if !self.map_has_keys() => self.show_map(),
            Action::CloseOverview if self.is_map_open() => self.close_map(),
            Action::OpenOverview | Action::CloseOverview => {}
            Action::SwitchWindow { back } => {
                let held = server.seat.as_ref().map(|s| s.held()).unwrap_or_default();
                self.step_trail(*back, held);
            }
            Action::CloseWindow => {
                if let Some(s) = self.active_window() {
                    unsafe { xdg::close(&*s) };
                }
            }
            Action::PowerOffMonitors | Action::PowerOnMonitors => {} // `Server::act`
            Action::Quit => server.core.quit = 1,
            Action::Spawn(_) | Action::SpawnSh(_) | Action::Unsupported(_) => return false,
        }
        self.retarget();
        self.send_sizes();
        if !matches!(action, Action::SwitchWindow { .. }) && self.active_window() != before {
            self.map_follow();
        }
        server.core.dirty = 1;
        true
    }

    fn toggle(&mut self, mode: u32) {
        let space = self.active_screen().space();
        if let Some(id) = space.floating.active {
            // a floating window is not enlarged.
            if mode == MODE_FULLSCREEN {
                self.fullscreen_float(id, true);
            }
        } else if let Some(c) = space.layout.active().copied() {
            let at = self.current();
            match c.mode == mode {
                true if mode == MODE_FULLSCREEN => self.leave_fullscreen(c.window, at),
                true => self.set_mode(c.window, at, MODE_NORMAL),
                false => self.set_mode(c.window, at, mode),
            }
        }
    }

    /// the screen beside the given one on the active screen.
    fn beside(&self, side: Side) -> Option<usize> {
        let rects: Vec<_> = self.screens.iter().map(Screen::rect).collect();
        screens::neighbour(&rects, self.here, side)
    }

    /// moves the active window to another area; focus follows it.
    fn send_to(&mut self, (screen, index): At) {
        let from = self.current();
        let to = (screen, index.min(self.screens[screen].spaces.len() - 1));
        if to == from {
            return;
        }
        if let Some(id) = self.at(from).floating.active {
            if let Some(mut f) = self.at_mut(from).0.floating.remove(id) {
                if to.0 != from.0 {
                    // its old place on the screen has no counterpart: it stays in the middle.
                    let size = xdg::window_size(unsafe { &*(id as *const Surface) });
                    let r = self.screens[to.0].free;
                    let over = [r.x1, r.y1, r.x2 - r.x1, r.y2 - r.y1].map(f64::from);
                    (f.x, f.y) = float::centered(over, size, r);
                }
                self.at_mut(to).0.floating.push(f);
            }
            self.ensure_empty_last(to.0);
            self.switch_to(to);
            return;
        }
        let (source, area) = self.at_mut(from);
        let Some(&column) = source.layout.active() else {
            return;
        };
        let (target, new_area) = self.at_mut(to);
        if !target.layout.insert(&new_area, column) {
            return;
        }
        target.floating.active = None;
        self.at_mut(from).0.take(&area, column.window);
        self.ensure_empty_last(to.0);
        self.switch_to(to);
        self.retarget();
        let of = |w: &&mut Window| id_of(w.surface) == column.window;
        if let Some(w) = self.windows.iter_mut().find(of) {
            // it comes with its area; it doesn't slide sideways too.
            w.x.jump(w.x.target());
            w.y.jump(w.y.target());
            if to.0 != from.0 {
                w.w.jump(w.w.target());
            }
        }
    }

    /// focuses the given window. `max_scroll`: the view may scroll at most this far
    /// (screen ratio); if it would go further, focus does not change.
    pub fn focus(&mut self, surface: *mut Surface, max_scroll: f64) -> bool {
        let id = id_of(surface);
        let shown = |s: &Shell, at: At| s.screens[at.0].active == at.1;
        if let Some(at) = self.space_of(id).filter(|_| self.is_floating(surface)) {
            if !shown(self, at) {
                return false;
            }
            // passing over it doesn't change the order; clicking brings it to the front.
            if max_scroll.is_infinite() {
                // dialogs must not stay behind the window they belong to.
                let all = self.at(at).floating.windows.iter().map(|w| w.window);
                let family: Vec<u64> = all.filter(|&w| self.belongs_to(w, id)).collect();
                self.at_mut(at).0.floating.raise(&family);
            }
            self.at_mut(at).0.floating.active = Some(id);
            self.here = at.0;
            self.send_sizes();
            return true;
        }
        let Some((at, column)) = self.find(id) else {
            return false;
        };
        let visible = shown(self, at);
        let (space, area) = self.at_mut(at);
        let scroll = space.layout.scroll_needed(&area, column);
        if !visible || scroll > max_scroll * area.out_w + 0.5 {
            return false;
        }
        space.choose(id);
        space.layout.focus(&area, column);
        space.floating.active = None;
        self.here = at.0;
        self.tick();
        self.retarget();
        self.send_sizes();
        true
    }

    /// the screen of the fullscreen window (or its subsurface).
    pub(crate) fn fullscreen_on(&self, surface: *mut Surface) -> Option<OutputId> {
        let id = id_of(tree::root_of(surface));
        let ((k, i), column) = self.find(id)?;
        let screen = &self.screens[k];
        let mode = screen.spaces[i].layout.columns[column].mode;
        (screen.connected && mode == MODE_FULLSCREEN).then_some(screen.id)
    }

    /// the debug overlay's screen: the active one. if a fullscreen window is there and
    /// there is another screen, it's the other: drawing over it would stop the window being shown directly.
    pub(crate) fn debug_output(&self) -> Option<OutputId> {
        let here = self.active_output()?;
        let other = self.outputs().iter().find(|s| s.id != here);
        match covers_top(self.active_screen()) {
            true => other.map(|s| s.id).or(Some(here)),
            false => Some(here),
        }
    }

    /// the place the window takes on the common plane: x, y, w, h. `None` if fullscreen.
    pub(crate) fn frame_of(&self, surface: *mut Surface) -> Option<[f64; 4]> {
        let id = id_of(surface);
        let at = self.space_of(id)?;
        let space = self.at(at);
        let column = space.column_of(id).map(|c| space.layout.columns[c]);
        if column.is_some_and(|c| c.mode == MODE_FULLSCREEN) {
            return None;
        }
        let [x, y, w, h] = self.target_rect(id)?;
        let (left, top) = self.screens[at.0].at;
        Some([x + left as f64, y + top as f64, w, h])
    }

    /// the area's windows go to their targets without animation.
    fn settle(&mut self, at: At) {
        self.retarget();
        let space = &self.screens[at.0].spaces[at.1];
        for w in &mut self.windows {
            if space.column_of(id_of(w.surface)).is_some() {
                w.x.jump(w.x.target());
                w.y.jump(w.y.target());
                w.w.jump(w.w.target());
            }
        }
    }

    /// slides the view along with the mouse.
    pub(crate) fn pan(&mut self, output: OutputId, axis: Axis, by: f64) {
        let Some(k) = self.screens.iter().position(|s| s.id == output) else {
            return; // screen went away
        };
        self.tick();
        self.panning = Some(output);
        let screen = &mut self.screens[k];
        match axis {
            Axis::Columns => {
                let active = screen.active;
                screen.spaces[active].layout.offset -= by;
                self.settle((k, active));
            }
            Axis::Workspaces => {
                let last = (screen.spaces.len() - 1) as f64;
                let to = screen.switch.value(self.now) - by / screen.area.out_h.max(1.0);
                screen.switch.jump(to.clamp(0.0, last));
            }
        }
    }

    /// the released view settles at the nearest place; `rest`: the pixels it goes on at its speed.
    pub(crate) fn end_pan(&mut self, output: OutputId, axis: Axis, rest: f64) {
        self.panning = None;
        let Some(k) = self.screens.iter().position(|s| s.id == output) else {
            return;
        };
        self.tick();
        let now = self.now;
        let screen = &mut self.screens[k];
        let area = screen.area;
        match axis {
            Axis::Columns => {
                snap(&mut screen.spaces[screen.active].layout, &area, rest);
                screen.spaces[screen.active].floating.active = None;
            }
            Axis::Workspaces => {
                let to = screen.switch.value(now) - rest / area.out_h.max(1.0);
                // a quick push passes at most one area too.
                let (low, high) = (screen.active.saturating_sub(1), screen.active + 1);
                let to = (to.round().max(0.0) as usize).clamp(low, high);
                self.switch_to((k, to));
            }
        }
        self.retarget();
        self.send_sizes();
    }

    /// moves the held edge with the mouse. in a column only the width changes.
    pub(crate) fn resize(&mut self, surface: *mut Surface, edges: Edges, by: (f64, f64)) {
        const LEAST: f64 = 50.0;
        let id = id_of(surface);
        let (Some(at), Some(rect)) = (self.space_of(id), self.target_rect(id)) else {
            return;
        };
        let grow = |edge: Option<bool>, by: f64| match edge {
            Some(true) => by,
            Some(false) => -by,
            None => 0.0,
        };
        let (dw, dh) = (grow(edges.right, by.0), grow(edges.bottom, by.1));
        self.tick();
        let (space, area) = self.at_mut(at);
        if let Some(i) = space.column_of(id) {
            if let Some(bottom) = edges.bottom {
                let n = space.stacks.mates(id).len();
                let total = stack::room(n, area.h - 2.0 * area.gaps, area.gaps);
                space.stacks.resize(id, bottom, dh, total);
            }
            let column = &mut space.layout.columns[i];
            if edges.right.is_none() || column.mode == MODE_FULLSCREEN {
                self.settle(at);
                self.send_sizes();
                return;
            }
            let exact = column.kind == WIDTH_FIXED && column.mode == MODE_NORMAL;
            let old = if exact { column.value } else { rect[2] };
            let new = (old + dw).max(LEAST);
            (column.kind, column.value, column.mode) = (WIDTH_FIXED, new, MODE_NORMAL);
            if edges.right == Some(false) {
                space.layout.offset += new - old; // the right edge stays in place
            }
            self.settle(at);
        } else if let Some(f) = space.floating.get_mut(id) {
            let old = f.size.unwrap_or_default();
            let given = |size: f64, now: f64| if size > 0.0 { size } else { now };
            let old = (given(old.0, rect[2]), given(old.1, rect[3]));
            let new = ((old.0 + dw).max(LEAST), (old.1 + dh).max(LEAST));
            f.size = Some(new);
            if edges.right == Some(false) {
                f.x -= new.0 - old.0;
            }
            if edges.bottom == Some(false) {
                f.y -= new.1 - old.1;
            }
            self.retarget();
        }
        self.send_sizes();
    }

    /// resizing done: the active column settles into view.
    pub(crate) fn end_resize(&mut self, surface: *mut Surface) {
        if let Some((at, _)) = self.find(id_of(surface)) {
            self.tick();
            let (space, area) = self.at_mut(at);
            space.layout.refit(&area);
            self.retarget();
            self.send_sizes();
        }
    }

    /// tears the window out of its column; from now on it is moved with `drag`. `grip`: the point pressed,
    /// on the common plane.
    pub(crate) fn lift(&mut self, surface: *mut Surface, grip: (f64, f64)) -> bool {
        let id = id_of(surface);
        let (Some((at, i)), Some([x, y, w, h])) = (self.find(id), self.target_rect(id)) else {
            return false;
        };
        self.tick();
        let (space, area) = self.at_mut(at);
        let column = Column {
            window: id,
            ..space.layout.columns[i]
        };
        space.take(&area, id);
        space.floating.push(FloatWindow {
            window: id,
            x,
            y,
            size: Some((w, h)),
            column,
            index: i,
            parent: 0,
        });
        self.carried = Some(Carried {
            id,
            column,
            at: grip,
            accent: crate::ui::Theme::load().a4,
        });
        self.retarget();
        self.send_sizes();
        true
    }

    /// the dragged window moves to the visible workspace.
    fn bring_carried(&mut self) {
        let Some(from) = self.carried.and_then(|c| self.space_of(c.id)) else {
            return;
        };
        let to = (from.0, self.screens[from.0].active);
        let id = self.carried.map_or(0, |c| c.id);
        if to != from
            && let Some(f) = self.at_mut(from).0.floating.remove(id)
        {
            self.at_mut(to).0.floating.push(f);
            self.ensure_empty_last(to.0);
        }
    }

    /// the screen and place where the dropped window goes: inside the middle half of a column; the edges
    /// put it beside.
    fn landing(&self, c: &Carried) -> (usize, Landing) {
        let under = self.screens.iter().position(|s| s.contains(c.at.0, c.at.1));
        let k = under.unwrap_or(self.here);
        let screen = &self.screens[k];
        let at = screen.local(c.at.0, c.at.1);
        let full = c.column.mode == MODE_FULLSCREEN;
        (k, self.landing_in((k, screen.active), full, at))
    }

    /// the place for something dropped at a point in the area. `full`: a fullscreen window doesn't enter
    /// another's column.
    fn landing_in(&self, at: At, full: bool, (x, y): (f64, f64)) -> Landing {
        let (space, area) = (self.at(at), &self.screens[at.0].area);
        let rects = space.layout.rects(area);
        let middle = |r: &[f64; 4]| (r[0] + r[2] / 4.0..r[0] + r[2] * 0.75).contains(&x);
        let columns = space.layout.columns().iter().zip(&rects);
        let into = columns
            .filter(|(c, _)| !full && c.mode != MODE_FULLSCREEN)
            .find(|(_, r)| middle(r));
        if let Some((column, &rect)) = into {
            let tiles = space.stacks.split(column.window, rect, area.gaps);
            let above = |t: &&(u64, [f64; 4])| y >= t.1[1] + t.1[3] / 2.0;
            let row = tiles.iter().take_while(above).count();
            let edge = tiles.get(row).map_or(rect[1] + rect[3], |t| t.1[1]);
            let h = HINT_HEIGHT.min(rect[3] / 3.0).round();
            let top = (edge - h / 2.0)
                .clamp(rect[1], rect[1] + rect[3] - h)
                .round();
            let hint = [rect[0], top, rect[2], h];
            return Landing::Into(column.window, row, hint);
        }
        let i = rects.iter().take_while(|r| x >= r[0] + r[2] / 2.0).count();
        let edge = match (rects.get(i), rects.last()) {
            (Some(r), _) => r[0],
            (None, Some(r)) => r[0] + r[2],
            (None, None) => 0.0,
        };
        let w = HINT.min(area.out_w / 3.0).round();
        let left = (edge - w / 2.0).round();
        let hint = [left, area.y + area.gaps, w, area.h - 2.0 * area.gaps];
        Landing::Between(i, hint)
    }

    /// puts the dragged window under the mouse.
    pub(crate) fn land(&mut self) {
        let Some(c) = self.carried.take() else { return };
        self.tick();
        let under = self.screens.iter().position(|s| s.contains(c.at.0, c.at.1));
        let k = under.unwrap_or(self.here);
        let screen = &self.screens[k];
        let (to, at) = ((k, screen.active), screen.local(c.at.0, c.at.1));
        if self.land_in(c, to, at) {
            self.here = k;
            self.retarget();
            self.send_sizes();
        }
    }

    /// puts the dragged window at a point in the area.
    fn land_in(&mut self, c: Carried, to: At, at: (f64, f64)) -> bool {
        let from = self.space_of(c.id);
        let floats = |at: &At| self.at(*at).floating.get(c.id).is_some();
        let Some(from) = from.filter(floats) else {
            return false; // closed while moving, or returned to a column by shortcut
        };
        let landing = self.landing_in(to, c.column.mode == MODE_FULLSCREEN, at);
        let (target, area) = self.at_mut(to);
        let landed = match landing {
            Landing::Into(mate, row, _) => {
                target.join(mate, c.id, row);
                let i = target.column_of(c.id).expect("just joined");
                target.layout.focus(&area, i);
                true
            }
            Landing::Between(i, _) => {
                let inserted = target.layout.insert(&area, c.column);
                if inserted {
                    target.layout.move_active(&area, i);
                }
                inserted
            }
        };
        if landed {
            self.at_mut(from).0.floating.remove(c.id);
            self.at_mut(to).0.floating.active = None;
        }
        self.ensure_empty_last(to.0);
        true
    }

    /// focuses the window, moving to its area if needed.
    pub(crate) fn activate(&mut self, surface: *mut Surface) {
        self.tick();
        if let Some(space) = self.space_of(id_of(surface)) {
            self.switch_to(space);
            self.focus(surface, f64::INFINITY);
        }
    }

    /// things shown on all screens, on the common plane; each screen's, bottom to top.
    pub fn scene(&self) -> Vec<Placed> {
        let mut out = Vec::new();
        for s in self.outputs() {
            let (dx, dy) = (s.at.0 as f64, s.at.1 as f64);
            out.extend(self.scene_of(s.id).into_iter().map(|p| Placed {
                rect: [p.rect[0] + dx, p.rect[1] + dy, p.rect[2], p.rect[3]],
                ..p
            }));
        }
        out
    }

    /// everything visible on a screen, bottom to top; relative to the screen's top-left.
    pub fn scene_of(&self, output: OutputId) -> Vec<Placed> {
        match &self.map {
            Some(m) if m.host == output => self.map_scene(m),
            _ => self.plain_scene(output),
        }
    }

    /// things standing on the screen independent of the map.
    pub(crate) fn plain_scene(&self, output: OutputId) -> Vec<Placed> {
        let now = self.now;
        let mut out = Vec::new();
        let Some(screen) = self.screen(output) else {
            return out;
        };
        let (area, switch) = (screen.area, screen.switch.value(now));
        self.place_layers(&mut out, output, Layer::Background, true);
        self.place_layers(&mut out, output, Layer::Background, false);
        self.place_layers(&mut out, output, Layer::Bottom, false);
        let covers_top = covers_top(screen);
        if covers_top {
            self.place_layers(&mut out, output, Layer::Top, false);
        }
        let mut add = |space: usize, what, [x, y, w, h]: [f64; 4], alpha, scale| {
            let dy = ((space as f64 - switch) * area.out_h).round();
            let (left, top) = (x.round(), y.round() + dy);
            let rect = [left, top, (x + w).round() - left, h];
            let seen =
                left < area.out_w && left + rect[2] > 0.0 && top < area.out_h && top + h > 0.0;
            if seen {
                out.push(Placed {
                    what,
                    rect,
                    alpha,
                    scale,
                });
            }
        };
        for (i, c) in self.closing.iter().enumerate() {
            if let Some(space) = screen.spaces.iter().position(|s| s.id == c.space) {
                let left = 1.0 - c.fade.eased(now);
                add(space, What::Closing(i), c.rect, left, 0.8 + left / 5.0);
            }
        }
        for (i, space) in screen.spaces.iter().enumerate() {
            for s in self.stacked(space, i) {
                add(i, s.what, s.rect, s.alpha, s.scale);
            }
        }
        if !covers_top {
            self.place_layers(&mut out, output, Layer::Top, false);
        }
        self.place_layers(&mut out, output, Layer::Overlay, false);
        if let Some(c) = &self.carried {
            self.place_carried(screen, c, &mut out);
        }
        self.place_popups(&mut out, true);
        out
    }

    /// the area's windows, bottom to top. `number`: the order of the black ground.
    fn stacked(&self, space: &Space, number: usize) -> Vec<Stacked> {
        let now = self.now;
        let mut out = Vec::new();
        {
            let n = space.layout.n as usize;
            let active = space.layout.active as usize;
            // the active column on top: while scrolling and fullscreen it covers its neighbors.
            let mut order: Vec<u64> = (0..n)
                .filter(|&k| k != active)
                .chain((n > 0).then_some(active))
                .flat_map(|k| space.stacks.mates(space.layout.columns[k].window))
                .map(|t| t.window)
                .collect();
            // a fullscreen window also covers floaters that aren't its own; it doesn't cover the ones it is focused on.
            let full = space.layout.active().filter(|c| c.mode == MODE_FULLSCREEN);
            let covering = full
                .filter(|_| space.floating.active.is_none())
                .map(|c| c.window);
            for f in &space.floating.windows {
                let hidden = covering.is_some_and(|c| !self.belongs_to(f.window, c));
                let at = if hidden { order.len() - 1 } else { order.len() };
                order.insert(at, f.window);
            }
            for id in order {
                let Some(w) = self.windows.iter().find(|w| id_of(w.surface) == id) else {
                    continue;
                };
                let p = w.opening.map_or(1.0, |t| t.eased(now));
                if self.carried.is_some_and(|c| c.id == id) {
                    continue; // to the top, below
                }
                let rect = [w.x.value(now), w.y.value(now), w.w.value(now), w.h];
                let mut push = |what, alpha, scale| {
                    out.push(Stacked {
                        id,
                        what,
                        rect,
                        alpha,
                        scale,
                    });
                };
                if full.is_some_and(|c| c.window == id) {
                    push(What::Black(number), 1.0, 1.0);
                }
                push(What::Window(w.surface), p, 0.5 + p / 2.0);
            }
        }
        out
    }

    /// visible menus. on the map windows are small, so their menus are not drawn.
    fn place_popups(&self, out: &mut Vec<Placed>, of_windows: bool) {
        for &s in &self.popups {
            let root = popup::window_of(s);
            let under = |p: &&Placed| match p.what {
                What::Window(w) => of_windows && Some(w) == root,
                What::Layer(w) => Some(w) == root,
                _ => false,
            };
            let over = root.and_then(|_| out.iter().find(under));
            if let (Some(over), 1) = (over, unsafe { (*s).mapped }) {
                let (x, y) = popup::offset_of(s);
                out.push(Placed {
                    what: What::Popup(s),
                    rect: [over.rect[0] + x, over.rect[1] + y, 0.0, 0.0],
                    alpha: 1.0,
                    scale: 1.0,
                });
            }
        }
    }

    /// the color of the place where the drop lands.
    pub(crate) fn accent(&self) -> Option<crate::ui::Color> {
        self.carried.map(|c| c.accent)
    }

    /// the carried window and where it will drop.
    fn place_carried(&self, screen: &Screen, c: &Carried, out: &mut Vec<Placed>) {
        let (k, landing) = self.landing(c);
        if self.screens[k].id == screen.id {
            let (Landing::Between(_, mut rect) | Landing::Into(_, _, mut rect)) = landing;
            rect[0] = rect[0].clamp(0.0, (screen.area.out_w - rect[2]).max(0.0));
            out.push(Placed {
                what: What::Hint,
                rect,
                alpha: 1.0,
                scale: 1.0,
            });
        }
        let here = self.space_of(c.id) == Some((k, self.screens[k].active));
        let window = self.windows.iter().find(|w| id_of(w.surface) == c.id);
        if let Some(w) = window.filter(|_| here && self.screens[k].id == screen.id) {
            out.push(Placed {
                what: What::Window(w.surface),
                rect: [
                    w.x.value(self.now).round(),
                    w.y.value(self.now).round(),
                    w.w.value(self.now),
                    w.h,
                ],
                alpha: CARRIED_ALPHA,
                scale: 1.0,
            });
        }
    }

    /// the first row under the bar on screen.
    pub(crate) fn free_top(&self, id: OutputId) -> i32 {
        let screen = self.screen(id).unwrap_or(self.active_screen());
        if covers_top(screen) {
            0
        } else {
            screen.free.y1
        }
    }

    /// a layer is not on screen and under a fullscreen window.
    fn layer_in_sight(&self, s: *mut Surface) -> bool {
        let shown = unsafe { (*s).mapped } != 0;
        let above = |l: &LayerSurface| {
            let screen = self.screen(l.output);
            screen.is_some_and(|s| l.layer() == Layer::Overlay || !covers_top(s))
        };
        shown && layer::of(s).is_some_and(|l| above(l))
    }

    /// the visible surfaces of a layer, in opening order. `behind`: only those put behind
    /// the wallpaper.
    fn place_layers(&self, out: &mut Vec<Placed>, output: OutputId, which: Layer, behind: bool) {
        for &s in &self.layers {
            let shown = unsafe { (*s).mapped } != 0;
            if let Some(l) = layer::of(s).filter(|l| {
                let back = l.backdrop && l.layer() == Layer::Background;
                shown && l.output == output && l.layer() == which && back == behind
            }) {
                out.push(Placed {
                    what: What::Layer(s),
                    rect: l.rect.map(f64::from),
                    alpha: 1.0,
                    scale: 1.0,
                });
            }
        }
    }

    /// the name the client gave the layer surface; empty if there is no such layer.
    pub fn layer_name(&self, surface: *mut Surface) -> &str {
        let known = self.layers.contains(&surface);
        let l = layer::of(surface).filter(|_| known);
        l.map_or("", |l| &l.namespace)
    }

    /// the top-most visible layer that forces the keyboard.
    pub(crate) fn exclusive_layer(&self) -> Option<*mut Surface> {
        let wants = |&&s: &&*mut Surface| {
            let exclusive = |l: &mut LayerSurface| l.keyboard() == Keyboard::Exclusive;
            self.layer_in_sight(s) && layer::of(s).is_some_and(exclusive)
        };
        let all = self.layers.iter().filter(wants).copied();
        let here = self.active_screen().id;
        // first the one on the active screen; on a tie, the last one.
        all.max_by_key(|&s| layer::of(s).map(|l| (l.output == here, l.layer())))
    }

    /// is it a visible layer that can take the keyboard?
    pub(crate) fn can_focus_layer(&self, s: *mut Surface) -> bool {
        self.layers.contains(&s)
            && self.layer_in_sight(s)
            && layer::of(s).is_some_and(|l| l.keyboard() != Keyboard::None)
    }

    /// is the window connected to `owner` through its parent chain?
    fn belongs_to(&self, id: u64, owner: u64) -> bool {
        let up = |&id: &u64| {
            let known = self.windows.iter().any(|w| id_of(w.surface) == id);
            known.then(|| id_of(xdg::parent_of(unsafe { &*(id as *const Surface) })))
        };
        std::iter::successors(Some(id), up).any(|id| id == owner)
    }

    /// is the window, its popup or layer on screen right now?
    pub(crate) fn shows(&self, surface: *mut Surface) -> bool {
        self.scene().iter().any(|p| match p.what {
            What::Window(s) | What::Popup(s) | What::Layer(s) => s == surface,
            _ => false,
        })
    }

    /// is part of the window on screen right now?
    pub fn is_visible(&self, surface: *mut Surface) -> bool {
        self.scene().iter().any(|p| p.what == What::Window(surface))
    }

    /// the parts of the closing window, bottom to top, and the length of its visible part.
    pub(crate) fn closing_parts(&mut self, index: usize) -> (&mut [Part], (f64, f64)) {
        let c = &mut self.closing[index];
        (&mut c.parts, c.clip)
    }

    /// the surface at the (x, y) point on screen and its position inside it. closing ones don't count.
    pub fn surface_at(&self, x: f64, y: f64) -> Option<(*mut Surface, f64, f64)> {
        let screen = self.screens.iter().find(|s| s.contains(x, y))?;
        let (x, y) = screen.local(x, y);
        // on an open map the mouse can see the bar, notifications and their menus.
        let map = self.is_map_open() && self.map_output() == Some(screen.id);
        let above = |s: *mut Surface| {
            let root = popup::window_of(s);
            root.and_then(layer::of)
                .is_some_and(|l| l.layer() >= Layer::Top)
        };
        self.plain_scene(screen.id).iter().rev().find_map(|p| {
            let [l, t, w, h] = p.rect;
            if let (true, What::Window(s) | What::Layer(s) | What::Popup(s)) = (map, p.what)
                && !above(s)
            {
                return None;
            }
            let inside = (l..l + w).contains(&x) && (t..t + h).contains(&y);
            match p.what {
                What::Window(s) if inside => {
                    let (gx, gy) = window_origin(s);
                    tree::hit(s, x - l + gx, y - t + gy, true)
                }
                What::Layer(s) => tree::hit(s, x - l, y - t, false),
                What::Popup(s) => {
                    let (gx, gy) = window_origin(s);
                    tree::hit(s, x - l + gx, y - t + gy, false)
                }
                _ => None,
            }
        })
    }

    /// the surface's top-left corner on the common plane (shadow included); known even off screen.
    pub fn position_of(&self, surface: *mut Surface) -> Option<(f64, f64)> {
        let (dx, dy_in) = tree::offset_of(surface)?;
        let surface = tree::root_of(surface);
        if popup::of(surface).is_some() {
            let find = |p: &&Placed| p.what == What::Popup(surface);
            let [x, y, ..] = self.scene().iter().find(find)?.rect;
            let (gx, gy) = window_origin(surface);
            return Some((x - gx + dx, y - gy + dy_in));
        }
        if let Some(l) = layer::of(surface) {
            let known = self.layers.contains(&surface);
            let (left, top) = self.screen(l.output).filter(|_| known)?.at;
            let (x, y) = (l.rect[0] + left, l.rect[1] + top);
            return Some((x as f64 + dx, y as f64 + dy_in));
        }
        let w = self.windows.iter().find(|w| w.surface == surface)?;
        let (k, space) = self.space_of(id_of(surface))?;
        let screen = &self.screens[k];
        let dy = ((space as f64 - screen.switch.value(self.now)) * screen.area.out_h).round();
        let (gx, gy) = window_origin(surface);
        let (x, y) = (
            w.x.value(self.now).round() - gx,
            w.y.value(self.now).round() + dy - gy,
        );
        let (left, top) = (screen.at.0 as f64, screen.at.1 as f64);
        Some((left + x + dx, top + y + dy_in))
    }

    /// the device is being renewed: fading images are on the old device.
    pub(crate) fn drop_closing(&mut self, server: &mut Server) {
        for c in std::mem::take(&mut self.closing) {
            discard(server, c);
        }
    }
}

/// Bkz. `Server::stage`.
pub(crate) struct Stage {
    pub id: OutputId,
    pub corner: (i32, i32),
    pub size: (u32, u32),
}

impl Server {
    /// what is shown on a screen, bottom to top. while locked, only the lock surface.
    pub(crate) fn visible_on(&self, output: OutputId) -> Vec<Placed> {
        let Some(shell) = &self.shell else {
            return Vec::new();
        };
        if !self.lock.is_locked() {
            return shell.scene_of(output);
        }
        let size = shell.screen(output).map(|s| s.size());
        let cover = self.lock.surface_on(output).zip(size);
        let place = |(s, (w, h)): (*mut Surface, (i32, i32))| Placed {
            what: What::Lock(s),
            rect: [0.0, 0.0, w as f64, h as f64],
            alpha: 1.0,
            scale: 1.0,
        };
        cover.map(place).into_iter().collect()
    }

    /// the surface under a point on the common plane and its position inside it.
    pub(crate) fn surface_under(&self, x: f64, y: f64) -> Option<(*mut Surface, f64, f64)> {
        let shell = self.shell.as_ref()?;
        if !self.lock.is_locked() {
            return shell.surface_at(x, y);
        }
        let screen = shell.screen(shell.output_at(x, y)?)?;
        let (x, y) = screen.local(x, y);
        tree::hit(self.lock.surface_on(screen.id)?, x, y, false)
    }

    /// the surface's top-left corner on the common plane.
    pub(crate) fn corner_of(&self, s: *mut Surface) -> Option<(f64, f64)> {
        let shell = self.shell.as_ref()?;
        let Some(output) = self.lock.output_of(tree::root_of(s)) else {
            return shell.position_of(s).filter(|_| !self.lock.is_locked());
        };
        let (left, top) = shell.screen(output)?.at;
        let (dx, dy) = tree::offset_of(s)?;
        Some((left as f64 + dx, top as f64 + dy))
    }

    /// at the start of each frame: windows, animation and focus.
    pub fn step(&mut self, real_ns: u64, size: (u32, u32)) {
        self.with_shell(|shell, server| shell.step(server, real_ns, size));
        self.settle_frame(size);
    }

    /// like `step`, but the screens are set by `set_outputs`.
    pub fn advance(&mut self, real_ns: u64) {
        self.with_shell(|shell, server| shell.turn(server, real_ns));
        let size = self.shell.as_ref().map_or((0.0, 0.0), |s| s.output());
        self.settle_frame((size.0 as u32, size.1 as u32));
    }

    fn settle_frame(&mut self, size: (u32, u32)) {
        self.step_popups();
        self.step_picker(size);
        self.step_prompt(size);
        self.step_captures();
        self.with_seat(|seat, server| seat.refresh(server));
        crate::dmabuf::refresh_hints(self);
        self.publish();
    }

    /// connected screens changed.
    pub fn set_outputs(&mut self, infos: &[OutputInfo]) {
        self.with_shell(|shell, server| shell.set_outputs(server, infos));
        self.power_outputs();
        self.lock_outputs();
        self.with_seat(|seat, server| {
            seat.keep_inside(server);
            seat.refresh(server);
        });
    }

    /// switches to the given-number workspace; `false` if there is none.
    pub(crate) fn show_space(&mut self, number: u64) -> bool {
        let done = self.with_shell(|shell, _| shell.show_space(number)) == Some(true);
        if done {
            popup::dismiss_grabs(self);
            self.with_seat(|seat, server| {
                seat.layer_focus = None;
                seat.follow_focus(server);
                seat.refresh(server);
            });
            self.core.dirty = 1;
        }
        done
    }

    /// the screen a prompt or picker stays on: where it opened, or the active one if that's gone. its corner
    /// on the common plane and its size. with no `Shell`, there is a single screen.
    pub(crate) fn stage(&self, opened: Option<OutputId>, size: (u32, u32)) -> Stage {
        let Some(shell) = &self.shell else {
            return Stage {
                id: OutputId(0),
                corner: (0, 0),
                size,
            };
        };
        let screen = opened.and_then(|id| shell.screen(id));
        let screen = screen.unwrap_or(shell.active_screen());
        let (w, h) = screen.size();
        Stage {
            id: screen.id,
            corner: screen.at,
            size: (w as u32, h as u32),
        }
    }

    /// popups of windows leaving the screen are closed; those that want it are placed again.
    fn step_popups(&mut self) {
        let Some(shell) = &self.shell else { return };
        for s in shell.popups.clone() {
            let shell = self.shell.as_ref().expect("still there");
            if !shell.popups.contains(&s) {
                continue; // closed together with the popup it stood on
            }
            // a popup whose window isn't visible yet is judged at its first commit.
            let waits = unsafe { (*s).mapped } == 0;
            let window = popup::window_of(s);
            if popup::changed_output(shell, s) {
                popup::dismiss(self, s);
                continue;
            }
            match window.and_then(|w| shell.target_of(w)) {
                Some(_) => popup::reconstrain(self, s),
                // the bar's menu: `zwlr_layer_surface_v1.get_popup` comes later.
                None if waits && (window.is_some() || popup::is_orphan(s)) => {}
                None => popup::dismiss(self, s),
            }
        }
    }

    /// applies the action; focus follows at once. `false` if it's not ours.
    pub fn act(&mut self, action: &Action) -> bool {
        if matches!(
            action,
            Action::ToggleOverview | Action::SwitchWindow { .. } | Action::CloseOverview
        ) {
            // a grip in progress on the map ends; the carried window goes to the place under it.
            self.with_seat(|seat, server| seat.end_map_grab(server));
        }
        let done = self
            .with_shell(|shell, server| shell.act(server, action))
            .unwrap_or(false);
        if done {
            popup::dismiss_grabs(self);
            self.with_seat(|seat, _| seat.layer_focus = None);
        }
        match action {
            Action::PowerOffMonitors => self.set_power(false),
            Action::PowerOnMonitors => self.set_power(true),
            _ => {}
        }
        let to_monitor = matches!(action, Action::FocusMonitor(_) | Action::MoveToMonitor(_));
        self.with_seat(|seat, server| {
            if to_monitor {
                seat.enter_active_output(server);
            }
            seat.refresh(server);
        });
        done
    }

    /// uses `shell` together with the server.
    pub fn with_shell<T>(&mut self, f: impl FnOnce(&mut Shell, &mut Server) -> T) -> Option<T> {
        let mut shell = self.shell.take()?;
        let out = f(&mut shell, self);
        self.shell = Some(shell);
        Some(out)
    }
}
