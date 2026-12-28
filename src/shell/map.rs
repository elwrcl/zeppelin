//! map and trail: the camera pulls back, and all areas are visible on one plane.
//!
//! the plane starts at the first area of the screen the map opened on; areas run top to bottom, other
//! screens sit beside. the camera is a rectangle on the plane; at screen size the picture is the same
//! as the ordinary scene, so there is no jump when opening and closing.

use super::*;
use crate::config::Mods;
use crate::keyboard::{Keysym, keysym};
use crate::label::Label;
use crate::ui::{BODY, Color, Theme};

/// distance between the starts of two areas stacked vertically, relative to the screen's height.
const PITCH: f64 = 1.08;
/// gap between the windows of two screens, relative to the map screen's width.
const BETWEEN: f64 = 0.15;
/// margin left at the edge of the frame.
const MARGIN: f64 = 0.06;
const CAMERA_STIFFNESS: f64 = 500.0;
/// the wheel zooms out at most this far; it doesn't shrink below this to fit on open.
const FAR: f64 = 0.04;
const FAR_FIT: f64 = 0.12;
/// the trail stops at most this close, so that its surroundings are visible too.
const NEAR_TRAIL: f64 = 0.7;
const WHEEL: f64 = 1.25;
/// if `Alt+Tab` is shorter than this, the trail is never shown.
const WAIT_NS: u64 = 150_000_000;
/// a window on the trail, with its number and line.
const MOST: usize = 9;
/// number of windows entering the frame from the start.
const FEW: usize = 4;
/// only the windows visible on the map redraw at this interval.
const SELDOM_NS: u64 = 45_000_000;
const FADED: f64 = 0.25;
const VEIL: f64 = 0.45;
const BADGE: f64 = 24.0;
const PROMPT: (f64, f64) = (460.0, 36.0);

struct Camera {
    x: Animated,
    y: Animated,
    w: Animated,
}

impl Camera {
    fn new([x, y, w]: [f64; 3]) -> Camera {
        let at = |v| Animated::new(v, CAMERA_STIFFNESS, 0.05);
        Camera {
            x: at(x),
            y: at(y),
            w: at(w),
        }
    }

    fn aim(&mut self, [x, y, w]: [f64; 3], now: f64) {
        self.x.retarget(x, now);
        self.y.retarget(y, now);
        self.w.retarget(w, now);
    }

    fn target(&self) -> [f64; 3] {
        [self.x.target(), self.y.target(), self.w.target()]
    }

    fn is_done(&self, now: f64) -> bool {
        [&self.x, &self.y, &self.w].iter().all(|a| a.is_done(now))
    }
}

/// the camera's current view: from the plane to the screen.
#[derive(Clone, Copy)]
struct Lens {
    x: f64,
    y: f64,
    zoom: f64,
}

impl Lens {
    fn point(&self, (x, y): (f64, f64)) -> (f64, f64) {
        ((x - self.x) * self.zoom, (y - self.y) * self.zoom)
    }

    fn plane(&self, (x, y): (f64, f64)) -> (f64, f64) {
        (x / self.zoom + self.x, y / self.zoom + self.y)
    }

    fn rect(&self, [x, y, w, h]: [f64; 4]) -> [f64; 4] {
        let (x, y) = self.point((x, y));
        [x, y, w * self.zoom, h * self.zoom]
    }

    /// content keeps its own size; it is scaled down around its middle.
    fn place(&self, what: What, [x, y, w, h]: [f64; 4], alpha: f64, scale: f64) -> Placed {
        if let What::Black(_) = what {
            // flat color is not scaled; it's drawn small directly.
            return Placed {
                what,
                rect: self.rect([x, y, w, h]),
                alpha,
                scale: 1.0,
            };
        }
        let (mx, my) = self.point((x + w / 2.0, y + h / 2.0));
        Placed {
            what,
            rect: [mx - w / 2.0, my - h / 2.0, w, h],
            alpha,
            scale: scale * self.zoom,
        }
    }
}

/// a window carried on the map.
struct Carry {
    id: u64,
    /// where it was held, inside the window.
    grip: (f64, f64),
    /// the mouse, on the map's screen.
    at: (f64, f64),
    /// torn out of its column; dropping it puts it into a column.
    lifted: bool,
}

pub(super) struct Map {
    pub(super) host: OutputId,
    camera: Camera,
    /// flying in: the input still belongs to its windows.
    closing: bool,
    selected: Option<u64>,
    query: String,
    /// the horizontal start of the screens' windows on the plane.
    groups: Vec<(OutputId, Animated)>,
    carry: Option<Carry>,
    theme: Theme,
    served_ns: u64,
}

/// cycling through the recently used windows.
pub(super) struct Trail {
    order: Vec<u64>,
    at: usize,
    /// when one of them is released, the selected one is switched to.
    mods: Mods,
    since_ns: Option<u64>,
}

fn holds(needed: Mods, held: Mods) -> bool {
    (!needed.super_ || held.super_) && (!needed.ctrl || held.ctrl) && (!needed.alt || held.alt)
}

/// the letter case in search: lowercase and dotless. text typed with a turkish keyboard, `dıs`, finds Discord.
fn plain(text: &str) -> String {
    let one = |c: char| match c {
        'ı' | 'I' | 'İ' => 'i',
        'ş' | 'Ş' => 's',
        'ğ' | 'Ğ' => 'g',
        'ç' | 'Ç' => 'c',
        'ö' | 'Ö' => 'o',
        'ü' | 'Ü' => 'u',
        _ => c,
    };
    text.chars().map(one).collect::<String>().to_lowercase()
}

fn union(a: [f64; 4], b: [f64; 4]) -> [f64; 4] {
    let (x, y) = (a[0].min(b[0]), a[1].min(b[1]));
    let right = (a[0] + a[2]).max(b[0] + b[2]);
    let bottom = (a[1] + a[3]).max(b[1] + b[3]);
    [x, y, right - x, bottom - y]
}

fn inside([x, y, w, h]: [f64; 4], (px, py): (f64, f64)) -> bool {
    (x..x + w).contains(&px) && (y..y + h).contains(&py)
}

fn middle([x, y, w, h]: [f64; 4]) -> (f64, f64) {
    (x + w / 2.0, y + h / 2.0)
}

impl Shell {
    // ---- plane ----

    fn index_of(&self, id: OutputId) -> Option<usize> {
        self.screens.iter().position(|s| s.id == id)
    }

    fn pitch(&self, k: usize) -> f64 {
        (self.screens[k].area.out_h * PITCH).round()
    }

    /// the left and right ends of the screen's widest area; at least the screen itself.
    fn extent(&self, k: usize) -> (f64, f64) {
        let screen = &self.screens[k];
        let mut out = (0.0f64, screen.area.out_w);
        for space in &screen.spaces {
            for (_, _, r) in space.tiles(&screen.area) {
                out = (out.0.min(r[0]), out.1.max(r[0] + r[2]));
            }
        }
        out
    }

    /// the screens' horizontal places on the plane; the map's is 0.
    fn grouped(&self, host: usize) -> Vec<(OutputId, f64)> {
        let gap = (self.screens[host].area.out_w * BETWEEN).round();
        let mut order: Vec<usize> = (0..self.screens.len()).collect();
        order.sort_by_key(|&k| self.screens[k].at);
        let mine = order.iter().position(|&k| k == host).unwrap_or(0);
        let mut out = vec![(self.screens[host].id, 0.0)];
        let (mut left, mut right) = self.extent(host);
        for &k in &order[mine + 1..] {
            let (from, to) = self.extent(k);
            let x = right + gap - from;
            out.push((self.screens[k].id, x));
            right = x + to;
        }
        for &k in order[..mine].iter().rev() {
            let (from, to) = self.extent(k);
            let x = left - gap - to;
            out.push((self.screens[k].id, x));
            left = x + from;
        }
        out
    }

    /// layout changed: screens keep the gap between them; a closing map comes down to the new place.
    pub(super) fn regroup(&mut self) {
        let Some(host) = self.map.as_ref().and_then(|m| self.index_of(m.host)) else {
            return;
        };
        let (places, home, now) = (self.grouped(host), self.home(host), self.now);
        let m = self.map.as_mut().expect("checked");
        for (id, x) in places {
            match m.groups.iter_mut().find(|g| g.0 == id) {
                Some(g) => g.1.retarget(x, now),
                None => m.groups.push((id, Animated::new(x, MOVE_STIFFNESS, 0.01))),
            }
        }
        if m.closing {
            m.camera.aim(home, now);
        }
    }

    /// the area's top-left on the plane. `still`: where it stops when the animation ends.
    fn origin(&self, m: &Map, (k, i): At, still: bool) -> (f64, f64) {
        let id = self.screens[k].id;
        let x = m.groups.iter().find(|g| g.0 == id).map_or(0.0, |g| {
            if still {
                g.1.target()
            } else {
                g.1.value(self.now)
            }
        });
        (x, i as f64 * self.pitch(k))
    }

    /// where the map comes down when closed: the screen's visible area.
    fn home(&self, k: usize) -> [f64; 3] {
        let s = &self.screens[k];
        [0.0, s.active as f64 * self.pitch(k), s.area.out_w]
    }

    fn lens(&self, m: &Map) -> Lens {
        let width = self.screen(m.host).map_or(1.0, |s| s.area.out_w);
        let now = self.now;
        Lens {
            x: m.camera.x.value(now),
            y: m.camera.y.value(now),
            zoom: width / m.camera.w.value(now).max(1.0),
        }
    }

    /// the place the window stops on the plane.
    fn plane_rect(&self, m: &Map, id: u64) -> Option<[f64; 4]> {
        let (x, y) = self.origin(m, self.space_of(id)?, true);
        let [l, t, w, h] = self.target_rect(id)?;
        Some([x + l, y + t, w, h])
    }

    /// the frame of the area: the screen and overflowing columns.
    fn frame(&self, m: &Map, at: At) -> [f64; 4] {
        let screen = &self.screens[at.0];
        let (x, y) = self.origin(m, at, false);
        let own = [0.0, 0.0, screen.area.out_w, screen.area.out_h];
        let tiles = screen.spaces[at.1].tiles(&screen.area);
        let [l, t, w, h] = tiles.iter().fold(own, |all, (_, _, r)| {
            union(all, [r[0], 0.0, r[2], screen.area.out_h])
        });
        [x + l, y + t, w, h]
    }

    fn all_spaces(&self) -> Vec<At> {
        self.spaces()
            .filter(|((k, _), _)| self.screens[*k].connected)
            .map(|(at, _)| at)
            .collect()
    }

    // ---- kamera ----

    /// a frame that centers the rectangle in the room left below the bar and fits it; the distance given
    /// stays within the limits. `below`: pixels to leave empty at the bottom.
    fn framing(&self, host: usize, r: [f64; 4], (far, near): (f64, f64), below: f64) -> [f64; 3] {
        let screen = &self.screens[host];
        let (out_w, out_h) = (screen.area.out_w, screen.area.out_h);
        let top = match covers_top(screen) {
            true => 0.0,
            false => screen.free.y1 as f64,
        };
        let room = (out_h - top - below).max(out_h / 4.0);
        let w = r[2].max(r[3] * out_w / room) * (1.0 + 2.0 * MARGIN);
        let w = w.clamp(out_w / near, out_w / far);
        let (x, y) = middle(r);
        [x - w / 2.0, y - (top + room / 2.0) * w / out_w, w]
    }

    /// a frame showing everything; if there's too much for that, the area around the active one.
    fn overview(&self, m: &Map, host: usize) -> [f64; 3] {
        let below = PROMPT.1 + 24.0;
        let limits = (FAR_FIT, 1.0);
        let frames = self.all_spaces().into_iter().map(|at| self.frame(m, at));
        let all = frames.reduce(union).unwrap_or([0.0, 0.0, 1.0, 1.0]);
        let whole = self.framing(host, all, limits, below);
        let area = &self.screens[host].area;
        if whole[2] >= all[2] && whole[2] * area.out_h / area.out_w >= all[3] {
            return whole;
        }
        let here = self.frame(m, (host, self.screens[host].active));
        let [x, y, w] = self.framing(host, here, limits, below);
        let (cx, cy) = (x + w / 2.0, y + w * area.out_h / area.out_w / 2.0);
        let half = whole[2] / 2.0;
        [cx - half, cy - half * area.out_h / area.out_w, whole[2]]
    }

    /// if the selected window is outside the frame, it comes to the middle.
    fn reveal(&mut self, id: u64) {
        let Some(m) = &self.map else { return };
        let (Some(r), Some(host)) = (self.plane_rect(m, id), self.index_of(m.host)) else {
            return;
        };
        let [x, y, w] = m.camera.target();
        let h = w * self.screens[host].area.out_h / self.screens[host].area.out_w;
        let seen = r[0] >= x && r[1] >= y && r[0] + r[2] <= x + w && r[1] + r[3] <= y + h;
        let now = self.now;
        if let (false, Some(m)) = (seen, &mut self.map) {
            let (mx, my) = middle(r);
            m.camera.aim([mx - w / 2.0, my - h / 2.0, w], now);
        }
    }

    // ---- open, close ----

    /// the map is open and receiving input.
    pub fn is_map_open(&self) -> bool {
        self.map.as_ref().is_some_and(|m| !m.closing)
    }

    fn open_map(&mut self) -> bool {
        if !self.active_screen().connected {
            return false;
        }
        let (host, id) = (self.here, self.active_screen().id);
        let now = self.now;
        if self.map.as_ref().is_none_or(|m| m.host != id) {
            let screen = &self.screens[host];
            let from = [
                0.0,
                screen.switch.value(now) * self.pitch(host),
                screen.area.out_w,
            ];
            self.map = Some(Map {
                host: id,
                camera: Camera::new(from),
                closing: false,
                selected: None,
                query: String::new(),
                groups: Vec::new(),
                carry: None,
                theme: Theme::load(),
                served_ns: 0,
            });
            self.regroup();
        }
        let selected = self.active_window().map(id_of);
        if let Some(m) = &mut self.map {
            (m.closing, m.selected) = (false, selected);
            m.query.clear();
        }
        true
    }

    pub(super) fn show_map(&mut self) {
        if self.open_map()
            && let Some(m) = &self.map
        {
            let (to, now) = (self.overview(m, self.here), self.now);
            self.map.as_mut().expect("open").camera.aim(to, now);
        }
    }

    /// comes down to the area visible on the map's screen.
    pub(crate) fn close_map(&mut self) {
        self.drop_carry();
        let host = self.map.as_ref().and_then(|m| self.index_of(m.host));
        let Some(k) = host else {
            self.map = None;
            return;
        };
        self.tick();
        let (home, now) = (self.home(k), self.now);
        let screen = &mut self.screens[k];
        screen.switch.jump(screen.active as f64);
        let m = self.map.as_mut().expect("checked");
        m.closing = true;
        m.query.clear();
        m.camera.aim(home, now);
    }

    pub(super) fn toggle_map(&mut self) {
        let here = self.active_screen().id;
        match &self.map {
            Some(m) if !m.closing && m.host == here => self.close_map(),
            _ => self.show_map(),
        }
    }

    /// closes without animation: the screen was locked or the screens changed.
    pub(crate) fn drop_map(&mut self) {
        self.drop_carry();
        self.trail = None;
        if let Some(k) = self.map.take().and_then(|m| self.index_of(m.host)) {
            let screen = &mut self.screens[k];
            screen.switch.jump(screen.active as f64);
        }
    }

    /// at the start of each frame.
    pub(super) fn advance_map(&mut self, real_ns: u64) {
        let now = self.now;
        if self
            .map
            .as_ref()
            .is_some_and(|m| m.closing && m.camera.is_done(now))
        {
            self.drop_map_only();
        }
        if let Some(t) = &mut self.trail {
            let waited = real_ns.saturating_sub(*t.since_ns.get_or_insert(real_ns));
            if waited >= WAIT_NS && !self.is_map_open() && self.open_map() {
                self.follow_trail();
            }
        }
    }

    /// the camera came down. the trail may still be waiting; it is not touched.
    fn drop_map_only(&mut self) {
        let trail = self.trail.take();
        self.drop_map();
        self.trail = trail;
    }

    pub(super) fn map_is_moving(&self) -> bool {
        let waits = self.trail.is_some() && !self.is_map_open();
        waits
            || self.map.as_ref().is_some_and(|m| {
                let groups = m.groups.iter().all(|g| g.1.is_done(self.now));
                m.closing || !groups || !m.camera.is_done(self.now)
            })
    }

    /// window closed.
    pub(super) fn map_forget(&mut self, id: u64) {
        if let Some(m) = &mut self.map {
            m.selected = m.selected.filter(|&s| s != id);
            m.carry.take_if(|c| c.id == id);
        }
        if let Some(t) = &mut self.trail {
            t.order.retain(|&w| w != id);
            t.at = t.at.min(t.order.len().saturating_sub(1));
            if t.order.is_empty() {
                self.trail = None;
                if self.is_map_open() {
                    self.close_map();
                }
            }
        }
    }

    // ---- drawing ----

    fn is_match(&self, m: &Map, id: u64) -> bool {
        if m.query.trim().is_empty() {
            return true;
        }
        let top = unsafe { xdg::toplevel_of(&*(id as *const Surface)) };
        let name = top.map_or(String::new(), |t| format!("{} {}", t.title, t.app_id));
        let name = plain(&name);
        let mut words = m.query.split_whitespace();
        words.all(|w| name.contains(&plain(w)))
    }

    /// everything visible on the map's screen, bottom to top.
    pub(super) fn map_scene(&self, m: &Map) -> Vec<Placed> {
        let mut out = Vec::new();
        let Some(screen) = self.screen(m.host) else {
            return out;
        };
        let (area, theme) = (screen.area, &m.theme);
        let on_screen = |r: &[f64; 4]| {
            r[0] < area.out_w && r[1] < area.out_h && r[0] + r[2] > 0.0 && r[1] + r[3] > 0.0
        };
        self.place_layers(&mut out, m.host, Layer::Background, true);
        self.place_layers(&mut out, m.host, Layer::Background, false);
        self.place_layers(&mut out, m.host, Layer::Bottom, false);
        let covers_top = covers_top(screen);
        if covers_top {
            self.place_layers(&mut out, m.host, Layer::Top, false);
        }
        let lens = self.lens(m);
        // appears as the camera zooms out; when it comes down no trail is left.
        let shown = ((1.0 / lens.zoom - 1.0) * 2.0).clamp(0.0, 1.0);
        let mut fills = 0;
        let mut fill = |out: &mut Vec<Placed>, rect: [f64; 4], color: Color, alpha: f64| {
            fills += 1;
            if on_screen(&rect) && alpha > 0.0 {
                out.push(Placed {
                    what: What::Fill(fills, color),
                    rect,
                    alpha,
                    scale: 1.0,
                });
            }
        };
        let black = [0, 0, 0, 255];
        let whole = [0.0, 0.0, area.out_w, area.out_h];
        fill(&mut out, whole, black, VEIL * shown);
        let spaces = self.all_spaces();
        for &at in &spaces {
            let r = lens.rect(self.frame(m, at));
            fill(&mut out, r, theme.bg, 0.45 * shown);
            let active = self.screens[at.0].active == at.1;
            let ink = if active { theme.fgd } else { theme.lnm };
            for side in border(r, 1.0) {
                fill(&mut out, side, ink, shown);
            }
        }
        let trail = self.trail.as_ref().filter(|_| !m.closing);
        let faded = |id: u64| match trail {
            Some(t) => !t.order[..t.shown()].contains(&id),
            None => !self.is_match(m, id),
        };
        for (i, c) in self.closing.iter().enumerate() {
            let mut all = spaces.iter();
            if let Some(&at) = all.find(|&&(k, i)| self.screens[k].spaces[i].id == c.space) {
                let (x, y) = self.origin(m, at, false);
                let left = 1.0 - c.fade.eased(self.now);
                let rect = [c.rect[0] + x, c.rect[1] + y, c.rect[2], c.rect[3]];
                out.push(lens.place(What::Closing(i), rect, left, 0.8 + left / 5.0));
            }
        }
        for (n, &(k, i)) in spaces.iter().enumerate() {
            let (x, y) = self.origin(m, (k, i), false);
            for s in self.stacked(&self.screens[k].spaces[i], n) {
                let rect = [s.rect[0] + x, s.rect[1] + y, s.rect[2], s.rect[3]];
                if m.carry.as_ref().is_some_and(|c| c.id == s.id) || !on_screen(&lens.rect(rect)) {
                    continue;
                }
                let alpha = if faded(s.id) { FADED } else { 1.0 };
                out.push(lens.place(s.what, rect, s.alpha * alpha, s.scale));
            }
        }
        if let Some(t) = trail {
            self.draw_trail(m, t, &lens, &mut out, &mut fill);
        } else if let Some(r) = m.selected.and_then(|id| self.plane_now(m, id)) {
            for side in border(lens.rect(r), 3.0) {
                fill(&mut out, side, theme.a4, shown);
            }
        }
        self.draw_labels(m, &lens, shown, &mut out);
        self.draw_carry(m, &lens, &mut out);
        if !covers_top {
            self.place_layers(&mut out, m.host, Layer::Top, false);
        }
        self.place_layers(&mut out, m.host, Layer::Overlay, false);
        self.place_popups(&mut out, false);
        out
    }

    /// the place the window currently stands at on the plane.
    fn plane_now(&self, m: &Map, id: u64) -> Option<[f64; 4]> {
        let w = self.windows.iter().find(|w| id_of(w.surface) == id)?;
        let (x, y) = self.origin(m, self.space_of(id)?, false);
        let now = self.now;
        Some([x + w.x.value(now), y + w.y.value(now), w.w.value(now), w.h])
    }

    /// the line linking the recently used in order, the numbers, and the frame of the selected one.
    fn draw_trail(
        &self,
        m: &Map,
        t: &Trail,
        lens: &Lens,
        out: &mut Vec<Placed>,
        fill: &mut impl FnMut(&mut Vec<Placed>, [f64; 4], Color, f64),
    ) {
        const LINE: f64 = 2.0;
        let rects = t.order[..t.shown()]
            .iter()
            .map(|&id| self.plane_now(m, id).map(|r| lens.rect(r)));
        let rects: Vec<_> = rects.collect();
        let nodes: Vec<_> = rects.iter().flatten().map(|r| middle(*r)).collect();
        for pair in nodes.windows(2) {
            let ((x1, y1), (x2, y2)) = (pair[0], pair[1]);
            let half = LINE / 2.0;
            let across = [x1.min(x2) - half, y1 - half, (x1 - x2).abs() + LINE, LINE];
            let down = [x2 - half, y1.min(y2) - half, LINE, (y1 - y2).abs() + LINE];
            fill(out, across, m.theme.a4, 1.0);
            fill(out, down, m.theme.a4, 1.0);
        }
        if let Some(r) = rects.get(t.at).copied().flatten() {
            for side in border(r, 3.0) {
                fill(out, side, m.theme.a4, 1.0);
            }
        }
        for (i, r) in rects.iter().enumerate() {
            let Some((x, y)) = r.map(middle).filter(|_| i < MOST) else {
                continue;
            };
            let what = What::Label(Label::Number(i as u32 + 1, i == t.at));
            out.push(label(
                what,
                (x - BADGE / 2.0, y - BADGE / 2.0),
                (BADGE, BADGE),
            ));
        }
    }

    /// screen names, area numbers and the search line.
    fn draw_labels(&self, m: &Map, lens: &Lens, shown: f64, out: &mut Vec<Placed>) {
        let Some(screen) = self.screen(m.host).filter(|_| shown >= 1.0 && !m.closing) else {
            return;
        };
        for at @ (k, i) in self.all_spaces() {
            let [x, y, _, h] = lens.rect(self.frame(m, at));
            if h < BADGE + 4.0 {
                continue; // would stack on top of each other
            }
            let what = What::Label(Label::Space(self.screens[k].id, i as u32 + 1));
            out.push(label(what, (x - BADGE - 6.0, y), (BADGE, BADGE)));
            if i == 0 {
                let size = (BODY.width(&self.screens[k].info.name).ceil() + 4.0) as f64;
                let what = What::Label(Label::Output(self.screens[k].id));
                out.push(label(what, (x, y - BADGE - 4.0), (size, BADGE)));
            }
        }
        if self.trail.is_none() {
            let w = PROMPT.0.min(screen.area.out_w);
            let at = (
                (screen.area.out_w - w) / 2.0,
                screen.area.out_h - PROMPT.1 - 16.0,
            );
            out.push(label(What::Label(Label::Prompt), at, (w, PROMPT.1)));
        }
    }

    /// the carried window and where it will go.
    fn draw_carry(&self, m: &Map, lens: &Lens, out: &mut Vec<Placed>) {
        let Some(c) = &m.carry else { return };
        let Some(w) = self.windows.iter().find(|w| id_of(w.surface) == c.id) else {
            return;
        };
        let p = lens.plane(c.at);
        if let (true, Some(at)) = (c.lifted, self.space_near(m, p)) {
            let (x, y) = self.origin(m, at, false);
            let landing = self.landing_in(at, self.is_full_column(), (p.0 - x, p.1 - y));
            let (Landing::Between(_, r) | Landing::Into(_, _, r)) = landing;
            out.push(Placed {
                what: What::Hint,
                rect: lens.rect([r[0] + x, r[1] + y, r[2], r[3]]),
                alpha: 1.0,
                scale: 1.0,
            });
        }
        let rect = [p.0 - c.grip.0, p.1 - c.grip.1, w.w.value(self.now), w.h];
        out.push(lens.place(What::Window(w.surface), rect, CARRIED_ALPHA, 1.0));
    }

    fn is_full_column(&self) -> bool {
        self.carried
            .is_some_and(|c| c.column.mode == MODE_FULLSCREEN)
    }

    /// the small text's content; in capitals.
    pub(crate) fn label_text(&self, label: Label) -> String {
        match label {
            Label::Number(n, _) | Label::Space(_, n) => n.to_string(),
            Label::Output(id) => self.screen(id).map_or("", |s| &s.info.name).to_uppercase(),
            Label::Prompt => self.map.as_ref().map_or("", |m| &m.query).to_uppercase(),
        }
    }

    pub(crate) fn map_theme(&self) -> Theme {
        self.map.as_ref().map_or(Theme::DARK, |m| m.theme)
    }

    /// has the frame time come for the windows visible on the map only? if so, the counter restarts.
    pub(crate) fn map_serves(&mut self, output: OutputId, now_ns: u64) -> bool {
        let Some(m) = self.map.as_mut().filter(|m| m.host == output) else {
            return false;
        };
        let due = now_ns.saturating_sub(m.served_ns) >= SELDOM_NS;
        if due {
            m.served_ns = now_ns;
        }
        due
    }

    /// the screen the map is open on, or is closing on.
    pub(crate) fn map_output(&self) -> Option<OutputId> {
        self.map.as_ref().map(|m| m.host)
    }

    // ---- fare ----

    /// the place of a point on the common plane on the map's screen; if there is a layer like a bar there,
    /// or the map is closed, `None`.
    fn on_map(&self, x: f64, y: f64) -> Option<(f64, f64)> {
        let m = self.map.as_ref().filter(|m| !m.closing)?;
        let screen = self.screen(m.host).filter(|s| s.contains(x, y))?;
        self.surface_at(x, y).is_none().then(|| screen.local(x, y))
    }

    /// the mouse is on the map at this point.
    pub(crate) fn map_takes(&self, x: f64, y: f64) -> bool {
        self.on_map(x, y).is_some()
    }

    fn window_on_map(&self, m: &Map, p: (f64, f64)) -> Option<u64> {
        let spaces = self.all_spaces();
        spaces.iter().rev().find_map(|&(k, i)| {
            let (x, y) = self.origin(m, (k, i), false);
            let all = self.stacked(&self.screens[k].spaces[i], 0);
            let hit = |s: &&Stacked| {
                matches!(s.what, What::Window(_)) && inside(s.rect, (p.0 - x, p.1 - y))
            };
            all.iter().rev().find(hit).map(|s| s.id)
        })
    }

    /// the area nearest the point: something dropped on an empty place of the plane goes somewhere too.
    fn space_near(&self, m: &Map, p: (f64, f64)) -> Option<At> {
        let far = |at: &At| {
            let [x, y, w, h] = self.frame(m, *at);
            let (dx, dy) = (p.0 - p.0.clamp(x, x + w), p.1 - p.1.clamp(y, y + h));
            dx.hypot(dy)
        };
        let all = self.all_spaces().into_iter();
        all.min_by(|a, b| far(a).total_cmp(&far(b)))
    }

    /// the mouse moved: the window under it is selected.
    pub(crate) fn map_hover(&mut self, x: f64, y: f64) {
        if self.trail.is_some() {
            return;
        }
        let Some(at) = self.on_map(x, y) else { return };
        let m = self.map.as_ref().expect("on the map");
        let under = self.window_on_map(m, self.lens(m).plane(at));
        let under = under.filter(|&id| self.is_match(m, id));
        if let (Some(id), Some(m)) = (under, &mut self.map) {
            m.selected = Some(id);
        }
    }

    /// the window at the pressed point; `None` outside the map there.
    pub(crate) fn map_under(&self, x: f64, y: f64) -> Option<Option<*mut Surface>> {
        let at = self.on_map(x, y)?;
        let m = self.map.as_ref()?;
        let id = self.window_on_map(m, self.lens(m).plane(at));
        Some(id.map(|id| id as *mut Surface))
    }

    /// the plane slides with the mouse.
    pub(crate) fn map_pan(&mut self, dx: f64, dy: f64) {
        self.tick();
        let Some(zoom) = self.map.as_ref().map(|m| self.lens(m).zoom) else {
            return;
        };
        let m = self.map.as_mut().expect("checked");
        if !m.closing {
            m.camera.x.shift(-dx / zoom);
            m.camera.y.shift(-dy / zoom);
        }
    }

    /// zooms in (`steps` negative) or out, keeping the point under the cursor in place.
    pub(crate) fn map_zoom(&mut self, x: f64, y: f64, steps: i32) {
        self.tick();
        let Some(m) = self.map.as_ref().filter(|m| !m.closing) else {
            return;
        };
        let Some(screen) = self.screen(m.host) else {
            return;
        };
        let (px, py) = screen.local(x, y);
        let area = screen.area;
        let [left, top, w] = m.camera.target();
        let to = (w * WHEEL.powi(steps)).clamp(area.out_w, area.out_w / FAR);
        let ratio = area.out_h / area.out_w;
        let left = left + (w - to) * px / area.out_w;
        let top = top + (w - to) * ratio * py / area.out_h;
        let now = self.now;
        let m = self.map.as_mut().expect("checked");
        m.camera.aim([left, top, to], now);
    }

    /// clicked empty space: goes to the area under it.
    pub(crate) fn map_click(&mut self, x: f64, y: f64) {
        let (Some(at), Some(m)) = (self.on_map(x, y), &self.map) else {
            return;
        };
        let p = self.lens(m).plane(at);
        let mut all = self.all_spaces().into_iter();
        let Some(space) = all.find(|&s| inside(self.frame(m, s), p)) else {
            return;
        };
        self.tick();
        self.switch_to(space);
        self.close_map();
        self.retarget();
        self.send_sizes();
    }

    /// goes to the window; if the map or trail is open, flies into it.
    pub(crate) fn fly_to(&mut self, surface: *mut Surface) {
        self.trail = None;
        self.drop_carry();
        self.activate(surface);
        if self.map.is_some() {
            self.close_map();
        }
        self.retarget();
    }

    // ---- moving ----

    /// takes the window out of where it was held.
    pub(crate) fn map_lift(&mut self, surface: *mut Surface, grip: (f64, f64)) -> bool {
        let id = id_of(surface);
        self.tick();
        let Some(m) = self.map.as_ref().filter(|m| !m.closing) else {
            return false;
        };
        let (Some(screen), Some(r)) = (self.screen(m.host), self.plane_now(m, id)) else {
            return false;
        };
        let at = screen.local(grip.0, grip.1);
        let p = self.lens(m).plane(at);
        let floats = self.is_floating(surface);
        if !floats && !self.lift(surface, grip) {
            return false;
        }
        self.map.as_mut().expect("checked").carry = Some(Carry {
            id,
            grip: (p.0 - r[0], p.1 - r[1]),
            at,
            lifted: !floats,
        });
        true
    }

    pub(crate) fn map_carry(&mut self, x: f64, y: f64) {
        let host = self.map.as_ref().map(|m| m.host);
        let Some(at) = host.and_then(|id| self.screen(id)).map(|s| s.local(x, y)) else {
            return;
        };
        if let Some(c) = self.map.as_mut().and_then(|m| m.carry.as_mut()) {
            c.at = at;
        }
    }

    /// the carried window drops into the area under it. the map stays open.
    pub(crate) fn drop_carry(&mut self) {
        let Some(c) = self.map.as_mut().and_then(|m| m.carry.take()) else {
            return;
        };
        self.tick();
        let m = self.map.as_ref().expect("checked");
        let p = self.lens(m).plane(c.at);
        let Some(to) = self.space_near(m, p) else {
            return;
        };
        let (x, y) = self.origin(m, to, false);
        let local = (p.0 - x, p.1 - y);
        if c.lifted {
            if let Some(carried) = self.carried.take() {
                self.land_in(carried, to, local);
            }
        } else if let Some(from) = self.space_of(c.id)
            && let Some(mut f) = self.at_mut(from).0.floating.remove(c.id)
        {
            let size = xdg::window_size(unsafe { &*(c.id as *const Surface) });
            let (x, y) = (local.0 - c.grip.0, local.1 - c.grip.1);
            (f.x, f.y) = float::keep(x, y, size, self.screens[to.0].free);
            self.at_mut(to).0.floating.push(f);
            self.ensure_empty_last(to.0);
        }
        if let Some(m) = &mut self.map {
            m.selected = Some(c.id);
        }
        self.retarget();
        self.send_sizes();
    }

    // ---- klavye ----

    /// the keyboard belongs to the map: its screen is the active one.
    pub(crate) fn map_has_keys(&self) -> bool {
        let open = self.map.as_ref().filter(|m| !m.closing);
        open.is_some_and(|m| m.host == self.active_screen().id)
    }

    /// `text`: the letter the key typed. `true` if Enter took it to a window.
    pub(crate) fn map_key(&mut self, sym: Keysym, text: Option<char>) -> bool {
        self.tick();
        let is = |name: &str| keysym(name) == Some(sym);
        if is("Escape") {
            self.close_map();
        } else if is("Return") || is("KP_Enter") {
            let chosen = self.map.as_ref().and_then(|m| m.selected);
            if let Some(id) = chosen {
                self.fly_to(id as *mut Surface);
            }
            return chosen.is_some();
        } else if let Some(side) = [
            ("Left", Side::Left),
            ("Right", Side::Right),
            ("Up", Side::Up),
            ("Down", Side::Down),
        ]
        .iter()
        .find_map(|(name, side)| is(name).then_some(*side))
        {
            self.step_selection(side);
        } else {
            let Some(m) = &mut self.map else {
                return false;
            };
            if is("BackSpace") {
                m.query.pop();
            } else if let Some(c) = text.filter(|c| !c.is_control()) {
                if m.query.chars().count() < 40 {
                    m.query.push(c);
                }
            } else {
                return false;
            }
            self.search();
        }
        false
    }

    /// the query changed: if the selection no longer matches, the most recently used match is selected.
    fn search(&mut self) {
        let Some(m) = &self.map else { return };
        let kept = m.selected.filter(|&id| self.is_match(m, id));
        let mut recent = self.recent().into_iter();
        let chosen = kept.or_else(|| recent.find(|&id| self.is_match(m, id)));
        self.map.as_mut().expect("checked").selected = chosen;
        if let Some(id) = chosen {
            self.reveal(id);
        }
    }

    fn step_selection(&mut self, side: Side) {
        let Some(m) = &self.map else { return };
        let Some(from) = m.selected.and_then(|id| self.plane_rect(m, id)) else {
            return self.search();
        };
        let (fx, fy) = middle(from);
        let away = |id: u64| {
            let (x, y) = middle(self.plane_rect(m, id)?);
            let (dx, dy) = (x - fx, y - fy);
            let (ahead, aside) = match side {
                Side::Left => (-dx, dy),
                Side::Right => (dx, dy),
                Side::Up => (-dy, dx),
                Side::Down => (dy, dx),
            };
            // a window that slid by isn't counted as the one in the direction we went.
            (ahead > 1.0 && ahead * 2.0 > aside.abs()).then(|| ahead + 2.0 * aside.abs())
        };
        let ids = self.windows.iter().map(|w| id_of(w.surface));
        let near = ids
            .filter(|&id| self.is_match(m, id))
            .filter_map(|id| Some((id, away(id)?)))
            .min_by(|a, b| a.1.total_cmp(&b.1));
        if let Some((id, _)) = near {
            self.map.as_mut().expect("checked").selected = Some(id);
            self.reveal(id);
        }
    }

    /// a shortcut changed focus: the selection follows it.
    pub(super) fn map_follow(&mut self) {
        let active = self.active_window().map(id_of);
        if let (true, Some(id)) = (self.is_map_open(), active) {
            self.map.as_mut().expect("open").selected = Some(id);
            self.reveal(id);
        }
    }

    // ---- iz ----

    /// windows, most recently focused first.
    fn recent(&self) -> Vec<u64> {
        let active = self.active_window();
        let mut all: Vec<_> = (self.windows.iter())
            .map(|w| (Some(w.surface) == active, w.focused_at, id_of(w.surface)))
            .collect();
        all.sort_by_key(|w| std::cmp::Reverse((w.0, w.1)));
        all.into_iter().map(|w| w.2).collect()
    }

    /// one step on the trail; starts it if not started. if `held` is empty there's no key to release: it goes on at once.
    pub(super) fn step_trail(&mut self, back: bool, held: Mods) {
        if let Some(t) = &mut self.trail {
            let n = t.order.len();
            t.at = (t.at + if back { n - 1 } else { 1 }) % n;
        } else {
            let order = self.recent();
            let n = order.len();
            if n == 0 {
                return;
            }
            let here = self.active_window().map(id_of) == Some(order[0]);
            let at = match (back, here) {
                (true, _) => n - 1,
                (false, true) => 1 % n,
                (false, false) => 0,
            };
            let mods = Mods {
                shift: false,
                ..held
            };
            if mods == Mods::default() {
                self.fly_to(order[at] as *mut Surface);
                return;
            }
            self.drop_carry();
            self.trail = Some(Trail {
                order,
                at,
                mods,
                since_ns: None,
            });
        }
        if self.is_map_open() {
            self.follow_trail();
        }
    }

    /// the camera brings the visible part of the trail into the frame.
    fn follow_trail(&mut self) {
        let (Some(m), Some(t)) = (&self.map, &self.trail) else {
            return;
        };
        let Some(host) = self.index_of(m.host) else {
            return;
        };
        let n = t.order.len().min(FEW.max(t.at + 1));
        let rects = t.order[..n].iter().filter_map(|&id| self.plane_rect(m, id));
        if let Some(all) = rects.reduce(union) {
            let to = self.framing(host, all, (FAR, NEAR_TRAIL), 0.0);
            let now = self.now;
            self.map.as_mut().expect("checked").camera.aim(to, now);
        }
    }

    pub(crate) fn has_trail(&self) -> bool {
        self.trail.is_some()
    }

    /// `true` if it's one of the trail keys.
    pub(crate) fn trail_key(&mut self, sym: Keysym, held: Mods) -> bool {
        let is = |name: &str| keysym(name) == Some(sym);
        let digit = (1..=MOST).find(|n| is(&n.to_string()));
        let Some(t) = &mut self.trail else {
            return false;
        };
        if is("Escape") {
            self.cancel_trail();
        } else if let Some(n) = digit {
            t.at = (n - 1).min(t.order.len() - 1);
        } else if is("Tab") || is("ISO_Left_Tab") || is("Left") || is("Right") {
            self.step_trail(is("Left") || held.shift && !is("Right"), held);
        } else {
            return false;
        }
        true
    }

    /// if the held key is released, goes to the selected window.
    pub(crate) fn trail_released(&mut self, held: Mods) -> bool {
        let Some(t) = self.trail.as_ref().filter(|t| !holds(t.mods, held)) else {
            return false;
        };
        let chosen = t.order[t.at];
        self.fly_to(chosen as *mut Surface);
        true
    }

    pub(crate) fn cancel_trail(&mut self) {
        if self.trail.take().is_some() && self.is_map_open() {
            self.close_map();
        }
    }

    // ---- for tests and indicators ----

    /// the place the window will stand on the common plane while the map is open.
    pub fn spot_on_map(&self, surface: *mut Surface) -> Option<[f64; 4]> {
        let m = self.map.as_ref()?;
        let at = self.screen(m.host)?.at;
        let [x, y, w, h] = self.lens(m).rect(self.plane_rect(m, id_of(surface))?);
        Some([x + at.0 as f64, y + at.1 as f64, w, h])
    }

    pub fn map_selection(&self) -> Option<*mut Surface> {
        let id = self.map.as_ref()?.selected?;
        Some(id as *mut Surface)
    }

    pub fn map_query(&self) -> &str {
        self.map.as_ref().map_or("", |m| &m.query)
    }

    /// the windows on the trail and the order of the selection.
    pub fn trail(&self) -> Option<(Vec<*mut Surface>, usize)> {
        let t = self.trail.as_ref()?;
        let all = t.order.iter().map(|&id| id as *mut Surface);
        Some((all.collect(), t.at))
    }
}

impl Trail {
    /// how many windows, from the start, are linked by a line?
    fn shown(&self) -> usize {
        self.order.len().min(MOST.max(self.at + 1))
    }
}

/// the frame inside the rectangle.
fn border([x, y, w, h]: [f64; 4], l: f64) -> [[f64; 4]; 4] {
    [
        [x, y, w, l],
        [x, y + h - l, w, l],
        [x, y + l, l, h - 2.0 * l],
        [x + w - l, y + l, l, h - 2.0 * l],
    ]
}

fn label(what: What, (x, y): (f64, f64), (w, h): (f64, f64)) -> Placed {
    Placed {
        what,
        rect: [x.round(), y.round(), w, h],
        alpha: 1.0,
        scale: 1.0,
    }
}
