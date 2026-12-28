//! sharing picker: one of the screens or windows, with live small images.
//!
//! it opens because the user asked for it: it takes the keyboard and waits while the rest of the screen stays still.

use crate::abi::Rect;
use crate::capture::Source;
use crate::content::{Content, Pixels, View as Fit};
use crate::keyboard::keysym;
use crate::screens::{OutputId, Screen};
use crate::server::Server;
use crate::shell::Stage;
use crate::stats::now_ns;
use crate::ui::{self, Canvas, Theme};
use crate::view::View;
use crate::vk::texture::Texture;
use crate::vk::{Gpu, Upload};
use std::sync::Arc;

/// an Enter pressed while typing, or an old click, must not count as a choice.
const GUARD_NS: u64 = 400_000_000;
const WIDTH: i32 = 760;
const COLUMNS: i32 = 3;
const GAP: i32 = 12;
const MARGIN: i32 = 16;
/// the place of the title, the tabs and the hint below.
const TOP: i32 = 52;
const TABS: i32 = 34;
const BOTTOM: i32 = 40;
const THUMB: i32 = 124;
const LABEL: i32 = 44;

/// what can be picked?
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kinds {
    Windows,
    All,
}

/// options and their centers on screen.
pub type Spots = Vec<(Source, (f64, f64))>;

type Done = Box<dyn FnOnce(&mut Server, Option<Source>)>;

#[derive(Clone, PartialEq)]
struct Choice {
    source: Source,
    title: String,
    app: String,
}

/// if both screens and windows can be picked, which one is shown?
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Tab {
    Displays,
    Windows,
}

struct Open {
    serial: u64,
    kinds: Kinds,
    tab: Tab,
    done: Done,
    since_ns: u64,
    choices: Vec<Choice>,
    selected: usize,
    /// the selected window closed: until another is selected, Enter does nothing.
    lost: bool,
    /// the top visible row.
    row: usize,
    rows: usize,
    /// the screen it stands on; `rect` is on the common plane.
    output: Option<OutputId>,
    rect: [i32; 4],
    /// the mouse button pressed on it, and the option.
    down: Option<(u32, Option<Source>)>,
    /// the decision: an option or cancel. applied at the start of the next frame.
    decided: Option<Option<Source>>,
    theme: Theme,
    content: Option<Content>,
    painted: Option<(Tab, Vec<Choice>, Option<usize>, usize)>,
    /// the last drawn versions of the small images.
    pub(crate) versions: Vec<Vec<(u64, u64)>>,
}

#[derive(Default)]
pub struct Picker {
    last: u64,
    open: Option<Open>,
}

/// the small image's place and source.
pub(crate) struct Thumb {
    pub index: usize,
    pub source: Source,
    pub rect: [i32; 4],
}

impl Open {
    /// the row where the boxes start.
    fn top(&self) -> i32 {
        TOP + if self.kinds == Kinds::All { TABS } else { 0 }
    }

    /// the tabs' places in the panel.
    fn tabs(&self) -> Option<[(Tab, [i32; 4]); 2]> {
        let w = (self.rect[2] - 2 * MARGIN - GAP) / 2;
        let at = |i: i32| [MARGIN + i * (w + GAP), TOP - 6, w, TABS - 8];
        (self.kinds == Kinds::All).then(|| [(Tab::Displays, at(0)), (Tab::Windows, at(1))])
    }

    fn tab_at(&self, x: f64, y: f64) -> Option<Tab> {
        let (x, y) = (x as i32 - self.rect[0], y as i32 - self.rect[1]);
        let inside = |[l, t, w, h]: [i32; 4]| x >= l && y >= t && x < l + w && y < t + h;
        self.tabs()?.iter().find(|t| inside(t.1)).map(|t| t.0)
    }

    fn show(&mut self, tab: Tab) {
        if self.tab != tab {
            (self.tab, self.selected, self.row, self.lost) = (tab, 0, 0, false);
            self.choices.clear(); // filled at the next step
            self.rect = [0; 4]; // the size changes: it is centered again
        }
    }

    fn tile(&self, i: usize) -> Option<[i32; 4]> {
        let (row, column) = (i / COLUMNS as usize, i as i32 % COLUMNS);
        let row = row.checked_sub(self.row).filter(|&r| r < self.rows)? as i32;
        let w = (self.rect[2] - 2 * MARGIN - (COLUMNS - 1) * GAP) / COLUMNS;
        let y = self.top() + row * (THUMB + LABEL + GAP);
        Some([MARGIN + column * (w + GAP), y, w, THUMB + LABEL])
    }

    fn at(&self, x: f64, y: f64) -> Option<usize> {
        let (x, y) = (x as i32 - self.rect[0], y as i32 - self.rect[1]);
        let inside = |[l, t, w, h]: [i32; 4]| x >= l && y >= t && x < l + w && y < t + h;
        (0..self.choices.len()).find(|&i| self.tile(i).is_some_and(inside))
    }

    /// keep the selected one visible.
    fn follow(&mut self) {
        let row = self.selected / COLUMNS as usize;
        self.row = self.row.clamp((row + 1).saturating_sub(self.rows), row);
    }

    fn arrange(&mut self, stage: &Stage) {
        let ((left, top), (out_w, out_h)) = (stage.corner, stage.size);
        if self.output != Some(stage.id) {
            (self.output, self.rect) = (Some(stage.id), [0; 4]);
        }
        let w = WIDTH.min(out_w as i32 - 40).max(200);
        let all = self.choices.len().div_ceil(COLUMNS as usize).max(1) as i32;
        let each = THUMB + LABEL + GAP;
        let fit = ((out_h as i32 - 40 - self.top() - BOTTOM + GAP) / each).max(1);
        let rows = all.min(fit);
        let h = self.top() + rows * each - GAP + BOTTOM;
        self.rows = rows as usize;
        // while open, adding a row doesn't shift things up: the boxes stay under the mouse.
        let y = match self.rect {
            [_, y, _, old] if old > 0 => (y - top).min(out_h as i32 - h).max(0),
            _ => (out_h as i32 - h) / 2,
        };
        self.rect = [left + (out_w as i32 - w) / 2, top + y, w, h];
        self.selected = self.selected.min(self.choices.len().saturating_sub(1));
        self.row = self.row.min((all - rows) as usize);
    }

    fn paint(&self) -> Canvas {
        let ([_, _, w, h], t) = (self.rect, &self.theme);
        let mut c = Canvas::new(w, h);
        c.fill([0, 0, w, h], t.bg);
        c.frame([0, 0, w, h], t.lnm);
        c.corners([0, 0, w, h], 10, t.fg);
        let title = match self.kinds {
            Kinds::All => "02 // SHARE",
            Kinds::Windows => "02 // PICK A WINDOW",
        };
        ui::title(&mut c, t, title);
        for (tab, r @ [x, y, w, h]) in self.tabs().into_iter().flatten() {
            let (on, name) = (tab == self.tab, ["DISPLAYS", "WINDOWS"][tab as usize]);
            c.fill(r, if on { t.fg } else { t.bg2 });
            c.frame(r, if on { t.fg } else { t.lnm });
            let left = x as f32 + (w as f32 - ui::BODY.width(name)) / 2.0;
            let ink = if on { t.bg } else { t.fgd };
            c.text(
                left,
                y as f32 + (h as f32 - 14.0) / 2.0,
                ui::BODY,
                ink,
                name,
            );
        }
        if self.choices.is_empty() {
            c.text(
                16.0,
                self.top() as f32 + 10.0,
                ui::HEAD,
                t.fgd,
                "NO WINDOWS",
            );
        }
        for (i, choice) in self.choices.iter().enumerate() {
            let Some(r @ [x, y, w, _]) = self.tile(i) else {
                continue;
            };
            let on = i == self.selected && !self.lost;
            c.fill(r, t.bg2);
            c.frame(r, if on { t.fg } else { t.lnm });
            if on {
                c.frame([x + 1, y + 1, r[2] - 2, r[3] - 2], t.fg);
            }
            let room = (w - 20) as f32;
            let (name, app) = (choice.title.to_uppercase(), choice.app.to_uppercase());
            let ink = if on { t.fg } else { t.fgd };
            let (left, top) = (x as f32 + 10.0, (y + THUMB) as f32 + 6.0);
            c.text(left, top, ui::BODY, ink, &ui::BODY.fit(&name, room));
            c.text(left, top + 17.0, ui::BODY, t.fgd, &ui::BODY.fit(&app, room));
        }
        c.dots(16, h - 30, w - 32, t.lnm);
        let hint = match self.kinds {
            Kinds::All => "TAB SWITCHES LISTS   ARROWS SELECT   ENTER CONFIRM   ESC CANCEL",
            Kinds::Windows => "ARROWS SELECT   ENTER CONFIRM   ESC CANCEL",
        };
        c.text(16.0, h as f32 - 24.0, ui::BODY, t.fgd, hint);
        c
    }
}

impl Picker {
    pub fn is_open(&self) -> bool {
        self.open.is_some()
    }

    /// the screen it stands on.
    pub(crate) fn output(&self) -> Option<OutputId> {
        self.open.as_ref().and_then(|o| o.output)
    }

    /// the panel's place on screen.
    pub fn rect(&self) -> Option<[i32; 4]> {
        self.open.as_ref().map(|o| o.rect)
    }

    /// the tabs' centers on screen: screens, windows. `None` if only one kind is selected.
    pub fn tabs(&self) -> Option<[(f64, f64); 2]> {
        let o = self.open.as_ref()?;
        let middle = |(_, [x, y, w, h]): (Tab, [i32; 4])| {
            let (x, y) = (o.rect[0] + x, o.rect[1] + y);
            (x as f64 + w as f64 / 2.0, y as f64 + h as f64 / 2.0)
        };
        o.tabs().map(|t| t.map(middle))
    }

    /// the sources of the visible options and their centers on screen; the order of the selected one.
    pub fn shown(&self) -> (Spots, usize) {
        let Some(o) = &self.open else {
            return (Vec::new(), 0);
        };
        let place = |i: usize| {
            let [x, y, w, h] = o.tile(i)?;
            let middle = |a: i32, b: i32, size: i32| (a + b) as f64 + size as f64 / 2.0;
            let at = (middle(o.rect[0], x, w), middle(o.rect[1], y, h));
            Some((o.choices[i].source, at))
        };
        ((0..o.choices.len()).filter_map(place).collect(), o.selected)
    }

    /// small images shown on screen.
    pub(crate) fn thumbs(&self) -> Vec<Thumb> {
        let Some(o) = &self.open else {
            return Vec::new();
        };
        let one = |i: usize| {
            let [x, y, w, _] = o.tile(i)?;
            Some(Thumb {
                index: i,
                source: o.choices[i].source,
                rect: [o.rect[0] + x + 3, o.rect[1] + y + 3, w - 6, THUMB - 6],
            })
        };
        (0..o.choices.len()).filter_map(one).collect()
    }

    /// `true` if the image changed; the new version is kept.
    pub(crate) fn changed(&mut self, index: usize, version: Vec<(u64, u64)>) -> bool {
        let Some(o) = &mut self.open else {
            return false;
        };
        o.versions
            .resize(o.choices.len().max(index + 1), Vec::new());
        let old = std::mem::replace(&mut o.versions[index], version);
        old != o.versions[index]
    }

    pub(crate) fn gpu_lost(&mut self) {
        if let Some(o) = &mut self.open {
            (o.content, o.painted) = (None, None);
        }
    }

    /// the panel itself; the small images are drawn on top separately.
    pub(crate) fn content(
        &mut self,
        gpu: &Arc<Gpu>,
        uploads: &mut Vec<Upload>,
    ) -> Option<(&mut Content, [i32; 4])> {
        let o = self.open.as_mut()?;
        let rect @ [_, _, w, h] = o.rect;
        let fits = |c: &Content| c.size() == (w as f64, h as f64);
        if !o.content.as_ref().is_some_and(fits) {
            let texture = Texture::new(gpu, w as u32, h as u32, true).ok()?;
            o.painted = None;
            o.content = Some(Content {
                pixels: Pixels::Copied(texture),
                view: Fit::PLAIN,
                damage: Rect::default(),
            });
        }
        let selected = (!o.lost).then_some(o.selected);
        let key = (o.tab, o.choices.clone(), selected, o.row);
        if o.painted.as_ref() != Some(&key) {
            let canvas = o.paint();
            let content = o.content.as_mut()?;
            let Pixels::Copied(texture) = &mut content.pixels else {
                return None;
            };
            texture.staging().copy_from_slice(&canvas.data);
            let whole = Rect {
                x1: 0,
                y1: 0,
                x2: w,
                y2: h,
            };
            uploads.push(texture.upload(whole));
            content.damage = whole;
            o.painted = Some(key);
            o.versions.clear(); // the images on top are drawn again too
        }
        Some((o.content.as_mut()?, rect))
    }
}

/// the tab's options; for windows, the most recently used first.
fn choices(server: &Server, tab: Tab) -> Vec<Choice> {
    let screen = |s: &Screen| Choice {
        source: Source::Output(s.id),
        title: "Entire screen".into(),
        app: s.info.name.clone(),
    };
    let mut windows = View::of(server).windows;
    windows.sort_by_key(|w| std::cmp::Reverse(w.focused_at));
    let window = |w: crate::view::WindowInfo| Choice {
        source: Source::Window(w.id),
        title: [&w.title, &w.app_id]
            .into_iter()
            .find(|t| !t.is_empty())
            .map_or("Untitled window".into(), String::clone),
        app: w.app_id.clone(),
    };
    match tab {
        Tab::Displays => {
            let screens = server.shell.iter().flat_map(|s| s.outputs());
            screens.map(screen).collect()
        }
        Tab::Windows => windows.into_iter().map(window).collect(),
    }
}

impl Server {
    /// opens the picker; `done` receives the pick, or `None` if cancelled. if already open, `None` at once.
    /// the returned number is for `cancel_pick`.
    pub fn pick(
        &mut self,
        kinds: Kinds,
        done: impl FnOnce(&mut Server, Option<Source>) + 'static,
    ) -> u64 {
        if self.picker.is_open() {
            done(self, None);
            return 0;
        }
        self.picker.last += 1;
        let tab = match kinds {
            Kinds::All => Tab::Displays,
            Kinds::Windows => Tab::Windows,
        };
        self.picker.open = Some(Open {
            serial: self.picker.last,
            kinds,
            tab,
            done: Box::new(done),
            since_ns: now_ns(),
            choices: choices(self, tab),
            selected: 0,
            lost: false,
            row: 0,
            rows: 1,
            output: None,
            rect: [0; 4],
            down: None,
            decided: None,
            theme: Theme::load(),
            content: None,
            painted: None,
            versions: Vec::new(),
        });
        self.core.dirty = 1;
        self.picker.last
    }

    /// the screen was locked: closes without a choice.
    pub(crate) fn cancel_picks(&mut self) {
        if let Some(o) = &mut self.picker.open {
            o.decided = Some(None);
        }
    }

    /// the requester left: the picker closes without an answer.
    pub(crate) fn cancel_pick(&mut self, serial: u64) {
        if self.picker.open.take_if(|o| o.serial == serial).is_some() {
            self.core.dirty = 1;
        }
    }

    /// per frame: the decision is applied, the list and places are refreshed.
    pub(crate) fn step_picker(&mut self, size: (u32, u32)) {
        if let Some(o) = self.picker.open.take_if(|o| o.decided.is_some()) {
            (o.done)(self, o.decided.flatten());
            self.core.dirty = 1;
        }
        let Some(tab) = self.picker.open.as_ref().map(|o| o.tab) else {
            return;
        };
        let stage = self.stage(self.picker.output(), size);
        let mut fresh = choices(self, tab);
        if let Some(o) = &mut self.picker.open {
            // while open the place doesn't change: the boxes must not slide from under the pressed spot. updates come at the end.
            let place = |c: &Choice| o.choices.iter().position(|old| old.source == c.source);
            fresh.sort_by_key(|c| place(c).unwrap_or(usize::MAX));
            let old = o.choices.get(o.selected).map(|c| c.source);
            match fresh.iter().position(|c| Some(c.source) == old) {
                Some(i) => o.selected = i,
                None => o.lost = old.is_some(),
            }
            o.choices = fresh;
            o.arrange(&stage);
        }
    }

    /// `true` if the key pressed belongs to the picker.
    pub(crate) fn key_picker(&mut self, sym: xkbcommon::xkb::Keysym) -> bool {
        let Some(o) = &mut self.picker.open else {
            return false;
        };
        let n = o.choices.len();
        let is = |names: &[&str]| names.iter().any(|k| keysym(k) == Some(sym));
        let step = COLUMNS as usize;
        if is(&["Escape"]) {
            o.decided = Some(None);
        } else if is(&["Return", "KP_Enter"]) {
            if n > 0 && !o.lost && now_ns() - o.since_ns >= GUARD_NS {
                o.decided = Some(o.choices.get(o.selected).map(|c| c.source));
            }
        } else if o.lost {
            o.lost = false; // the first arrow shows the one in the closed one's place
        } else if is(&["Tab"]) && o.kinds == Kinds::All {
            o.show(match o.tab {
                Tab::Displays => Tab::Windows,
                Tab::Windows => Tab::Displays,
            });
        } else if is(&["Right", "Tab"]) {
            o.selected = (o.selected + 1).min(n.saturating_sub(1));
        } else if is(&["Left"]) {
            o.selected = o.selected.saturating_sub(1);
        } else if is(&["Down"]) && o.selected + step < n {
            o.selected += step;
        } else if is(&["Down"]) && o.selected / step < n.saturating_sub(1) / step {
            o.selected = n - 1; // the missing last row
        } else if is(&["Up"]) {
            o.selected = o.selected.checked_sub(step).unwrap_or(o.selected);
        }
        o.follow();
        self.core.dirty = 1;
        true
    }

    pub(crate) fn scroll_picker(&mut self, steps: i32) -> bool {
        let Some(o) = &mut self.picker.open else {
            return false;
        };
        let all = o.choices.len().div_ceil(COLUMNS as usize);
        let last = all.saturating_sub(o.rows) as i32;
        o.row = (o.row as i32 + steps.signum()).clamp(0, last) as usize;
        self.core.dirty = 1;
        true
    }

    pub(crate) fn hover_picker(&mut self, at: Option<(f64, f64)>) {
        if let Some(o) = &mut self.picker.open
            && let Some(i) = at.and_then(|(x, y)| o.at(x, y))
            && (o.selected != i || o.lost)
        {
            (o.selected, o.lost) = (i, false);
            self.core.dirty = 1;
        }
    }

    pub(crate) fn click_picker(&mut self, at: Option<(f64, f64)>, button: u32, down: bool) {
        let Some(o) = &mut self.picker.open else {
            return;
        };
        let under = at.and_then(|(x, y)| Some(o.choices[o.at(x, y)?].source));
        let outside = at.is_some_and(|(x, y)| {
            let [l, t, w, h] = o.rect.map(f64::from);
            x < l || y < t || x >= l + w || y >= t + h
        });
        if let Some(tab) = at.and_then(|(x, y)| o.tab_at(x, y)).filter(|_| down) {
            o.show(tab);
            o.down = None;
            self.core.dirty = 1;
        } else if down {
            let ready = now_ns() - o.since_ns >= GUARD_NS;
            o.down = ready.then_some((button, under));
        } else if let Some((_, start)) = o.down.take().filter(|d| d.0 == button) {
            if start.is_some() && start == under {
                o.decided = Some(under);
            } else if start.is_none() && outside {
                o.decided = Some(None);
            }
            self.core.dirty = 1;
        }
    }
}

/// `zeppelin unlock`: if the lock program died, unlocks from another terminal.
pub fn unlock_command() -> Result<String, String> {
    tell("Unlock").map(|_| "unlocked\n".to_owned())
}

/// an argument-less request to the user's running zeppelin; `WAYLAND_DISPLAY` is not needed.
pub(crate) fn tell(name: &str) -> Result<String, String> {
    ask(&name.into()).map(|_| String::new())
}

pub(crate) fn ask(what: &serde_json::Value) -> Result<serde_json::Value, String> {
    let dir = std::env::var("XDG_RUNTIME_DIR").map_err(|_| "XDG_RUNTIME_DIR is not set")?;
    let all = std::fs::read_dir(&dir).map_err(|e| format!("{dir}: {e}"))?;
    let ours = |p: &std::path::PathBuf| {
        let name = p.file_name().and_then(|n| n.to_str()).unwrap_or("");
        name.starts_with("zeppelin-") && name.ends_with(".ipc.sock")
    };
    let mut last = Err("Zeppelin is not running here".to_owned());
    for path in all.flatten().map(|e| e.path()).filter(ours) {
        last = request(&path.to_string_lossy(), what);
        if last.is_ok() {
            break;
        }
    }
    last
}

/// sends the request to the socket; the content of the reply comes back.
fn request(path: &str, what: &serde_json::Value) -> Result<serde_json::Value, String> {
    use std::io::{BufRead, Write};
    let fail = |e: std::io::Error| format!("{path}: {e}");
    let mut stream = std::os::unix::net::UnixStream::connect(path).map_err(fail)?;
    writeln!(stream, "{what}").map_err(fail)?;
    let mut line = String::new();
    std::io::BufReader::new(stream)
        .read_line(&mut line)
        .map_err(fail)?;
    let mut reply: serde_json::Value = serde_json::from_str(&line).map_err(|e| e.to_string())?;
    match reply["Err"].as_str() {
        Some(e) => Err(e.into()),
        None => Ok(reply["Ok"].take()),
    }
}

/// `zeppelin pick`: writes the choice in the form `xdg-desktop-portal-wlr` expects.
pub fn command() -> Result<String, String> {
    let var = |name: &str| std::env::var(name).ok();
    // the portal is tied to our screen; the socket is next to it.
    let beside = || {
        Some(format!(
            "{}/{}.ipc.sock",
            var("XDG_RUNTIME_DIR")?,
            var("WAYLAND_DISPLAY")?
        ))
    };
    let path = beside()
        .filter(|p| std::path::Path::new(p).exists())
        .or_else(|| var("NIRI_SOCKET"))
        .ok_or("Zeppelin is not running here")?;
    let reply = request(&path, &"PickCapture".into())?;
    let picked = reply["PickedCapture"].as_str();
    Ok(picked.map_or(String::new(), |p| format!("{p}\n")))
}
