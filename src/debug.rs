//! debug overlay: the FPS of each screen, our frame's time, and per window the frames
//! produced and shown. `Mod+F12` or `zeppelin debug` opens and closes it. `zeppelin debug --text` measures
//! without the panel, which would keep a fullscreen window from being shown directly.

use crate::abi::{Rect, Surface};
use crate::constraints::Constraint;
use crate::content::{self, Content, Pixels, View};
use crate::layer;
use crate::popup;
use crate::screens::OutputId;
use crate::server::Server;
use crate::shell::What;
use crate::stats::now_ns;
use crate::tree;
use crate::ui::{self, BODY, Canvas, Theme};
use crate::vk::texture::Texture;
use crate::vk::{Gpu, Upload};
use crate::xdg;
use std::sync::Arc;

/// numbers are refreshed at this interval.
const EVERY_NS: u64 = 500_000_000;
/// a frame that takes longer than this misses the screen's turn.
const LATE_NS: u64 = 16_666_667;
/// a measurement nobody came back for ends after this.
const WATCH_NS: u64 = 60_000_000_000;
const WIDTH: i32 = 560;
const LINE: i32 = 20;
/// windows that don't fit are not written.
const MOST: usize = 10;

/// what a surface counted since its last refresh.
struct Count {
    surface: *mut Surface,
    /// O andaki `Surface::frames`.
    made: u32,
    shown: u32,
    stamp: u64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct WindowRow {
    pub name: String,
    /// frames the program gives per second and shows on screen.
    pub made: f64,
    pub shown: f64,
    pub gpu_ms: f32,
    pub size: (u32, u32),
    pub kind: &'static str,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Report {
    /// screen name, size and fps.
    pub outputs: Vec<(String, (i32, i32), f64)>,
    /// our frame's median and longest time, and the late ones.
    pub ours: (f64, f64, usize),
    /// the mouse's place, the window or layer under it, and its constraint if any.
    pub pointer: String,
    pub windows: Vec<WindowRow>,
}

/// counts frames since `since_ns`.
struct Meter {
    since_ns: u64,
    outputs: Vec<(OutputId, u32)>,
    counts: Vec<Count>,
    frames: Vec<u64>,
}

struct Panel {
    meter: Meter,
    report: Report,
    painted: bool,
    content: Option<Content>,
    theme: Theme,
}

#[derive(Default)]
pub struct Debug {
    panel: Option<Panel>,
    /// `zeppelin debug --text` is measuring.
    watch: Option<Meter>,
}

impl Meter {
    fn new() -> Meter {
        Meter {
            since_ns: now_ns(),
            outputs: Vec::new(),
            counts: Vec::new(),
            frames: Vec::new(),
        }
    }

    fn shown(&mut self, output: OutputId, trees: &[Vec<*mut Surface>]) {
        match self.outputs.iter_mut().find(|o| o.0 == output) {
            Some(o) => o.1 += 1,
            None => self.outputs.push((output, 1)),
        }
        for &surface in trees.iter().flatten() {
            let s = unsafe { &*surface };
            match self.counts.iter_mut().find(|c| c.surface == surface) {
                Some(c) => {
                    c.shown += (c.stamp != s.changed_ns) as u32;
                    c.stamp = s.changed_ns;
                }
                None => self.counts.push(Count {
                    surface,
                    made: s.frames,
                    shown: 0,
                    stamp: s.changed_ns,
                }),
            }
        }
    }
}

impl Debug {
    pub fn is_open(&self) -> bool {
        self.panel.is_some()
    }

    pub fn report(&self) -> Option<&Report> {
        self.panel.as_ref().map(|p| &p.report)
    }

    /// our frame took this long.
    pub(crate) fn frame(&mut self, took_ns: u64) {
        for m in self.meters() {
            m.frames.push(took_ns);
        }
    }

    pub(crate) fn gpu_lost(&mut self) {
        if let Some(p) = &mut self.panel {
            p.content = None;
        }
    }

    /// the screen's frame went out; the trees visible on it.
    pub(crate) fn shown(&mut self, output: OutputId, trees: &[Vec<*mut Surface>]) {
        // whoever asked for it is gone.
        if self
            .watch
            .as_ref()
            .is_some_and(|m| now_ns() - m.since_ns > WATCH_NS)
        {
            self.watch = None;
        }
        for m in self.meters() {
            m.shown(output, trees);
        }
    }

    fn meters(&mut self) -> impl Iterator<Item = &mut Meter> {
        let panel = self.panel.as_mut().map(|p| &mut p.meter);
        panel.into_iter().chain(&mut self.watch)
    }
}

/// where does a click go?
fn pointer(server: &Server) -> String {
    let Some(seat) = &server.seat else {
        return String::new(); // in the middle of a click
    };
    let Some((x, y)) = seat.position() else {
        return "-".into();
    };
    let shell = server.shell.as_ref();
    let root = seat
        .hovered()
        .and_then(|s| popup::window_of(tree::root_of(s)));
    let name = root.map(|r| match layer::of(r) {
        Some(l) => l.namespace.clone(),
        None => {
            let top = unsafe { xdg::toplevel_of(&*r) };
            top.map_or_else(String::new, |t| t.app_id.clone())
        }
    });
    let inside = root.and_then(|r| shell?.position_of(r));
    let local = inside.map(|(l, t)| format!(" AT {:.0},{:.0}", x - l, y - t));
    let held = match seat.constraint(server) {
        Some(Constraint::Locked) => " LOCKED",
        Some(Constraint::Confined) => " CONFINED",
        None => "",
    };
    format!(
        "{x:.0},{y:.0}  {}{}{held}",
        name.unwrap_or_else(|| "NOTHING".into()),
        local.unwrap_or_default()
    )
}

fn describe(p: &Meter, server: &Server, seconds: f64) -> Report {
    let mut out = Report::default();
    let Some(shell) = &server.shell else {
        return out;
    };
    for s in shell.outputs() {
        let n = p.outputs.iter().find(|o| o.0 == s.id).map_or(0, |o| o.1);
        let fps = n as f64 / seconds;
        out.outputs.push((s.info.name.clone(), s.size(), fps));
    }
    let mut took = p.frames.clone();
    took.sort_unstable();
    if let Some(&most) = took.last() {
        let late = took.iter().filter(|&&t| t > LATE_NS).count();
        let ms = |ns: u64| ns as f64 / 1e6;
        out.ours = (ms(took[(took.len() - 1) / 2]), ms(most), late);
    }
    out.pointer = pointer(server);
    // is the cursor carried by the card, or do we draw it?
    let at = server.seat.as_ref().and_then(|s| s.position());
    let on = at.and_then(|(x, y)| shell.output_at(x, y));
    if let Some(id) = on {
        let plane = server.cursor_planes.contains(&id);
        let how = if plane { "PLANE" } else { "DRAWN" };
        out.pointer = format!("{how} {}", out.pointer);
    }
    let tops = server.toplevels();
    for placed in shell.scene() {
        let What::Window(w) = placed.what else {
            continue;
        };
        let Some(top) = tops.iter().find(|t| t.surface == w) else {
            continue;
        };
        // the game's image may be on a subsurface: it counts as the most active.
        let nodes = tree::nodes(w).into_iter().map(|n| n.0);
        let counted = nodes.filter_map(|s| {
            let c = p.counts.iter().find(|c| c.surface == s)?;
            Some((unsafe { (*s).frames }.wrapping_sub(c.made), c.shown, s))
        });
        let Some((made, shown, s)) = counted.max_by_key(|c| (c.0, c.1)) else {
            continue;
        };
        let content = content::of(unsafe { &*s });
        out.windows.push(WindowRow {
            name: match top.app_id.as_str() {
                "" => top.title.clone(),
                id => id.to_owned(),
            },
            made: made as f64 / seconds,
            shown: shown as f64 / seconds,
            gpu_ms: unsafe { (*s).gpu_ms },
            size: content.map_or((0, 0), |c| c.pixels.size()),
            kind: match content.map(|c| &c.pixels) {
                Some(Pixels::Copied(_)) => "SHM",
                Some(_)
                    if shell
                        .output_of(w)
                        .is_some_and(|o| server.direct.contains(&o)) =>
                {
                    "DIRECT"
                }
                Some(_) => "DMABUF",
                None => "-",
            },
        });
    }
    let speed = |w: &WindowRow| w.made;
    out.windows.sort_by(|a, b| speed(b).total_cmp(&speed(a)));
    out.windows.truncate(MOST);
    out
}

fn height(r: &Report) -> i32 {
    48 + (r.outputs.len() + 2) as i32 * LINE + 12 + (r.windows.len() + 1) as i32 * LINE + 10
}

fn paint(r: &Report, t: &Theme) -> Canvas {
    let (w, h) = (WIDTH, height(r));
    let mut c = Canvas::new(w, h);
    c.fill([0, 0, w, h], t.bg);
    c.frame([0, 0, w, h], t.lnm);
    c.corners([0, 0, w, h], 10, t.fg);
    ui::title(&mut c, t, "05 // DEBUG");
    let mut y = 48;
    let row = |c: &mut Canvas, y: i32, ink, cells: &[(i32, &str)]| {
        for (x, text) in cells {
            c.text(*x as f32, y as f32, BODY, ink, text);
        }
    };
    for (name, (w, h), fps) in &r.outputs {
        let size = format!("{w}X{h}");
        let fps = format!("{fps:.0} FPS");
        row(&mut c, y, t.fg, &[(16, name), (150, &size), (260, &fps)]);
        y += LINE;
    }
    let (middle, most, late) = r.ours;
    let ours = format!("{middle:.1} MS   MAX {most:.1}   LATE {late}");
    let ink = if late > 0 { t.a1 } else { t.fg };
    row(&mut c, y, ink, &[(16, "ZEPPELIN"), (150, &ours)]);
    y += LINE;
    let at = BODY.fit(&r.pointer.to_uppercase(), (w - 166) as f32);
    row(&mut c, y, t.fg, &[(16, "POINTER"), (150, &at)]);
    y += LINE + 4;
    c.dots(16, y, w - 32, t.lnm);
    y += 8;
    let columns = [16, 216, 276, 342, 402, 492];
    let heads = ["WINDOW", "MADE", "SHOWN", "GPU", "SIZE", "BUFFER"];
    let cells: Vec<_> = columns.into_iter().zip(heads).collect();
    row(&mut c, y, t.fgd, &cells);
    y += LINE;
    for w in &r.windows {
        let texts = [
            BODY.fit(&w.name.to_uppercase(), 190.0),
            format!("{:.0}", w.made),
            format!("{:.0}", w.shown),
            format!("{:.1}", w.gpu_ms),
            format!("{}X{}", w.size.0, w.size.1),
            w.kind.to_owned(),
        ];
        let cells: Vec<_> = columns
            .into_iter()
            .zip(texts.iter().map(String::as_str))
            .collect();
        row(&mut c, y, t.fg, &cells);
        y += LINE;
    }
    c
}

fn table(r: &Report) -> String {
    let mut out = String::new();
    for (name, (w, h), fps) in &r.outputs {
        out += &format!("{name:<24}{:<12}{fps:.1} fps\n", format!("{w}x{h}"));
    }
    let (middle, most, late) = r.ours;
    out += &format!(
        "{:<24}{middle:.1} ms   max {most:.1}   late {late}\n",
        "zeppelin"
    );
    out += &format!("{:<24}{}\n\n", "pointer", r.pointer);
    out += &format!(
        "{:<24}{:>7}{:>7}{:>7}  {:<11}buffer\n",
        "window", "made", "shown", "gpu ms", "size"
    );
    for w in &r.windows {
        let name: String = w.name.chars().take(23).collect();
        let size = format!("{}x{}", w.size.0, w.size.1);
        out += &format!(
            "{name:<24}{:>7.1}{:>7.1}{:>7.1}  {size:<11}{}\n",
            w.made, w.shown, w.gpu_ms, w.kind
        );
    }
    out
}

impl Server {
    pub fn toggle_debug(&mut self) {
        self.debug.panel = match self.debug.panel.take() {
            Some(mut p) => {
                if let Some(c) = p.content.take() {
                    content::discard(self, c);
                }
                None
            }
            None => Some(Panel {
                meter: Meter::new(),
                report: Report::default(),
                painted: false,
                content: None,
                theme: Theme::load(),
            }),
        };
        self.core.dirty = 1;
    }

    /// starts counting for `debug_text`, without a panel.
    pub fn watch_debug(&mut self) {
        self.debug.watch = Some(Meter::new());
    }

    /// what was counted since `watch_debug`, as a table; the counting ends.
    pub fn debug_text(&mut self) -> Result<String, String> {
        let m = self.debug.watch.take();
        let mut m = m.ok_or("no measurement is running")?;
        m.counts.retain(|c| self.surfaces().contains(&c.surface));
        let passed = (now_ns() - m.since_ns).max(1);
        Ok(table(&describe(&m, self, passed as f64 / 1e9)))
    }

    /// if the time has come, refreshes the numbers and requests the next one.
    pub fn refresh_debug(&mut self) {
        let Some(mut p) = self.debug.panel.take() else {
            return;
        };
        let now = now_ns();
        // the address of a dead surface may be given to another.
        p.meter
            .counts
            .retain(|c| self.surfaces().contains(&c.surface));
        let passed = now - p.meter.since_ns;
        if passed >= EVERY_NS {
            let report = describe(&p.meter, self, passed as f64 / 1e9);
            p.painted &= report == p.report;
            p.report = report;
            p.meter.since_ns = now;
            p.meter.outputs.clear();
            p.meter.frames.clear();
            for c in &mut p.meter.counts {
                c.made = unsafe { (*c.surface).frames };
                c.shown = 0;
            }
        }
        self.wake_in(p.meter.since_ns + EVERY_NS - now);
        self.debug.panel = Some(p);
    }

    /// the panel's image.
    pub(crate) fn debug_content(
        &mut self,
        gpu: &Arc<Gpu>,
        uploads: &mut Vec<Upload>,
    ) -> Option<&mut Content> {
        let p = self.debug.panel.as_mut()?;
        let (w, h) = (WIDTH, height(&p.report));
        let whole = Rect {
            x1: 0,
            y1: 0,
            x2: w,
            y2: h,
        };
        let fits = |c: &Content| c.size() == (w as f64, h as f64);
        let fresh = !p.content.as_ref().is_some_and(fits);
        if fresh {
            let texture = Texture::new(gpu, w as u32, h as u32, true).ok()?;
            let old = p.content.replace(Content {
                pixels: Pixels::Copied(texture),
                view: View::PLAIN,
                damage: whole,
            });
            if let Some(old) = old {
                content::discard(self, old);
            }
        }
        let p = self.debug.panel.as_mut()?;
        let content = p.content.as_mut()?;
        if fresh || !p.painted {
            if let Pixels::Copied(texture) = &mut content.pixels {
                let canvas = paint(&p.report, &p.theme);
                texture.staging().copy_from_slice(&canvas.data);
                uploads.push(texture.upload(whole));
            }
            content.damage = whole;
            p.painted = true;
        }
        Some(content)
    }
}

/// `zeppelin debug [--text [SECONDS]]`
pub fn command(args: &[String]) -> Result<String, String> {
    const USAGE: &str = "usage: zeppelin debug [--text [SECONDS]]";
    let seconds = match args {
        [] => return crate::picker::tell("DebugPanel"),
        [flag] if flag == "--text" => 1.0,
        [flag, n] if flag == "--text" => n.parse().map_err(|_| USAGE)?,
        _ => return Err(USAGE.into()),
    };
    if !(0.1..=50.0).contains(&seconds) {
        return Err("SECONDS must be between 0.1 and 50".into());
    }
    crate::picker::tell("DebugWatch")?;
    std::thread::sleep(std::time::Duration::from_secs_f64(seconds));
    let text = crate::picker::ask(&"DebugText".into())?;
    Ok(text.as_str().unwrap_or_default().to_owned())
}
