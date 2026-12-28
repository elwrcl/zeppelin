//! config file: niri syntax (KDL v1).

use crate::backend::Mode;
use crate::screens::Side;
use kdl::{KdlDocument, KdlNode, KdlValue};
use regex_lite::Regex;
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::path::{Path, PathBuf};

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Width {
    /// the workspace's ratio.
    Proportion(f64),
    /// logical pixels.
    Fixed(f64),
}

/// the margin left at the screen edges; a negative value sticks out.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Struts {
    pub left: f64,
    pub right: f64,
    pub top: f64,
    pub bottom: f64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct LayoutConfig {
    pub gaps: f64,
    pub struts: Struts,
    pub default_width: Width,
    pub presets: Vec<Width>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct InputConfig {
    pub layout: String,
    pub variant: String,
    pub options: String,
    pub repeat_delay: i32,
    pub repeat_rate: i32,
    /// if on, how far the view may scroll at most for focus (0..1, screen ratio).
    pub focus_follows_mouse: Option<f64>,
    /// the push needed at the edge to go to the other screen, in pixels; 0 turns it off. niri does not know it.
    pub edge_resistance: f64,
    pub touchpad: PointerConfig,
    pub mouse: PointerConfig,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Click {
    /// button, by the area pressed.
    Areas,
    /// button, by the number of fingers.
    Finger,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Accel {
    Flat,
    Adaptive,
}

/// the setting of the touchpad or mouse. what is not given is the device's own default.
#[derive(Clone, Debug, PartialEq)]
pub struct PointerConfig {
    pub off: bool,
    pub tap: bool,
    /// stop the touchpad while typing.
    pub dwt: bool,
    pub natural_scroll: bool,
    pub left_handed: bool,
    pub click: Option<Click>,
    pub scroll_factor: f64,
    pub accel_speed: f64,
    pub accel_profile: Option<Accel>,
}

impl Default for PointerConfig {
    fn default() -> PointerConfig {
        PointerConfig {
            off: false,
            tap: false,
            dwt: false,
            natural_scroll: false,
            left_handed: false,
            click: None,
            scroll_factor: 1.0,
            accel_speed: 0.0,
            accel_profile: None,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Mods {
    /// Super when opened from Ly, Alt when inside another compositor.
    pub main: bool,
    pub super_: bool,
    pub ctrl: bool,
    pub shift: bool,
    pub alt: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Trigger {
    /// xkb key name.
    Key(String),
    WheelUp,
    WheelDown,
    WheelLeft,
    WheelRight,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Action {
    Spawn(Vec<String>),
    SpawnSh(String),
    CloseWindow,
    /// debug overlay, see `debug`.
    ToggleDebugPanel,
    /// Harita, bkz. `shell::map`.
    ToggleOverview,
    OpenOverview,
    CloseOverview,
    /// one step between the recently used windows; advances when the key is released.
    SwitchWindow {
        back: bool,
    },
    /// the neighboring window in the same column.
    FocusWindow {
        down: bool,
    },
    MoveWindow {
        down: bool,
    },
    /// a lone window goes into the column beside, a stacked one comes out into its own column.
    ConsumeOrExpel {
        right: bool,
    },
    FocusColumnLeft,
    FocusColumnRight,
    MoveColumnLeft,
    MoveColumnRight,
    /// starts at 1.
    FocusWorkspace(usize),
    FocusWorkspaceUp,
    FocusWorkspaceDown,
    MoveToWorkspace(usize),
    MoveToWorkspaceUp,
    MoveToWorkspaceDown,
    /// goes to the screen beside.
    FocusMonitor(Side),
    /// takes the window to the screen beside.
    MoveToMonitor(Side),
    MaximizeColumn,
    FullscreenWindow,
    /// moves the window between the columns and the floating layer.
    ToggleFloating,
    SwitchFocusFloating,
    PowerOffMonitors,
    PowerOnMonitors,
    Quit,
    /// recognized action that has no counterpart yet.
    Unsupported(String),
}

#[derive(Clone, Debug, PartialEq)]
pub struct Bind {
    pub mods: Mods,
    pub trigger: Trigger,
    pub repeat: bool,
    pub cooldown_ms: u32,
    /// `allow-when-locked`
    pub when_locked: bool,
    pub action: Action,
}

/// regular expression; the same if the text is the same.
#[derive(Clone, Debug)]
pub struct Pattern(Regex);

impl Pattern {
    /// `key="expr"`; warns if broken.
    fn read(section: &str, text: &str, w: &mut Warnings) -> Option<Pattern> {
        let read = Regex::new(text).map(Pattern);
        read.map_err(|e| w.push(format!("{section}: bad pattern {text:?}: {e}")))
            .ok()
    }
}

impl PartialEq for Pattern {
    fn eq(&self, o: &Pattern) -> bool {
        self.0.as_str() == o.0.as_str()
    }
}

/// setting applied to layer surfaces by name.
#[derive(Clone, Debug, PartialEq)]
pub struct LayerRule {
    namespaces: Vec<Pattern>,
    /// stays even behind the wallpaper.
    pub within_backdrop: bool,
}

impl LayerRule {
    pub fn matches(&self, namespace: &str) -> bool {
        let all = &self.namespaces;
        all.is_empty() || all.iter().any(|p| p.0.is_match(namespace))
    }
}

/// where the floating window will open.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Anchored {
    /// inward from the `to` edge; toward the right and bottom if centered.
    pub x: f64,
    pub y: f64,
    /// horizontal and vertical: -1 left/top, 0 middle, 1 right/bottom.
    pub to: (i8, i8),
}

/// how the window opens; `None` stays where no rule says anything.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Opening {
    pub floating: Option<bool>,
    pub focused: Option<bool>,
    /// inner `None`: the window picks the width.
    pub width: Option<Option<Width>>,
    pub position: Option<Anchored>,
}

/// an unwritten expression matches everything.
#[derive(Clone, Debug, PartialEq)]
struct WindowMatch {
    app_id: Option<Pattern>,
    title: Option<Pattern>,
}

impl WindowMatch {
    fn fits(&self, app_id: &str, title: &str) -> bool {
        let fits = |p: &Option<Pattern>, text| p.as_ref().is_none_or(|p| p.0.is_match(text));
        fits(&self.app_id, app_id) && fits(&self.title, title)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct WindowRule {
    matches: Vec<WindowMatch>,
    excludes: Vec<WindowMatch>,
    opening: Opening,
}

/// the sum of the rules matching a window; a later one overrides an earlier one.
pub fn opening(rules: &[WindowRule], app_id: &str, title: &str) -> Opening {
    let mut all = Opening::default();
    for r in rules {
        let any = |m: &[WindowMatch]| m.iter().any(|m| m.fits(app_id, title));
        if (r.matches.is_empty() || any(&r.matches)) && !any(&r.excludes) {
            let o = r.opening;
            all = Opening {
                floating: o.floating.or(all.floating),
                focused: o.focused.or(all.focused),
                width: o.width.or(all.width),
                position: o.position.or(all.position),
            };
        }
    }
    all
}

#[derive(Clone, Debug, PartialEq)]
pub struct CursorConfig {
    pub theme: String,
    pub size: u32,
}

/// setting for one screen.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct OutputConfig {
    /// connector name or `"maker model serial"`.
    pub name: String,
    pub position: Option<(i32, i32)>,
    /// `mhz` is zero if no refresh rate was written.
    pub mode: Option<Mode>,
    pub off: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Config {
    pub outputs: Vec<OutputConfig>,
    pub layout: LayoutConfig,
    pub input: InputConfig,
    pub cursor: CursorConfig,
    /// multiplier for animation times.
    pub slowdown: f64,
    pub prefer_no_csd: bool,
    /// path of `xwayland-satellite`; `None` if off.
    pub x11: Option<String>,
    pub startup: Vec<Vec<String>>,
    pub layer_rules: Vec<LayerRule>,
    pub window_rules: Vec<WindowRule>,
    /// `Alt+Tab` is bound by default.
    pub recent_windows: bool,
    /// the card draws the cursor; `debug { disable-cursor-plane; }` turns it off.
    pub hardware_cursor: bool,
    /// full-screen windows are given directly to the screen; `debug { disable-direct-scanout; }` turns it off.
    pub direct_scanout: bool,
    /// a variable with no value is removed.
    pub environment: Vec<(String, Option<String>)>,
    pub binds: Vec<Bind>,
}

/// values from the user's niri config; these apply when the file is missing.
const DEFAULT: &str = include_str!("default-config.kdl");

impl Default for Config {
    fn default() -> Config {
        let empty = Config {
            outputs: Vec::new(),
            layout: LayoutConfig {
                gaps: 0.0,
                struts: Struts::default(),
                default_width: Width::Proportion(1.0),
                presets: Vec::new(),
            },
            input: InputConfig {
                layout: String::new(),
                variant: String::new(),
                options: String::new(),
                repeat_delay: 600,
                repeat_rate: 25,
                focus_follows_mouse: None,
                edge_resistance: 50.0,
                touchpad: PointerConfig::default(),
                mouse: PointerConfig::default(),
            },
            cursor: CursorConfig {
                theme: "default".into(),
                size: 24,
            },
            slowdown: 1.0,
            prefer_no_csd: false,
            x11: Some("xwayland-satellite".into()),
            startup: Vec::new(),
            layer_rules: Vec::new(),
            window_rules: Vec::new(),
            recent_windows: true,
            hardware_cursor: true,
            direct_scanout: true,
            environment: Vec::new(),
            binds: Vec::new(),
        };
        let (config, warnings) = read(empty, DEFAULT).expect("built-in config is valid");
        debug_assert_eq!(warnings, [""; 0]);
        config
    }
}

impl Config {
    /// unset settings keep their defaults. lists (shortcuts, startup programs) replace the default when set.
    /// the second value holds the warnings.
    pub fn parse(text: &str) -> Result<(Config, Vec<String>), String> {
        let base = Config {
            outputs: Vec::new(),
            startup: Vec::new(),
            layer_rules: Vec::new(),
            window_rules: Vec::new(),
            recent_windows: true,
            hardware_cursor: true,
            direct_scanout: true,
            ..Config::default()
        };
        read(base, text)
    }
}

fn read(mut c: Config, text: &str) -> Result<(Config, Vec<String>), String> {
    let doc = KdlDocument::parse_v1(text).map_err(|e| {
        let first = e.diagnostics.first();
        let line = first.map_or(1, |d| text[..d.span.offset()].matches('\n').count() + 1);
        let what = first
            .and_then(|d| d.message.clone())
            .unwrap_or_else(|| e.to_string());
        format!("line {line}: {what}")
    })?;
    let mut w = Warnings(Vec::new());
    for node in doc.nodes() {
        match node.name().value() {
            "output" => c.outputs.extend(output(node, &mut w)),
            "layout" => layout(&mut c.layout, node, &mut w),
            "input" => input(&mut c.input, node, &mut w),
            "cursor" => cursor(&mut c.cursor, node, &mut w),
            "animations" => {
                for n in children(node) {
                    match n.name().value() {
                        "slowdown" => w.set(&mut c.slowdown, n, number(n, 0.0, 100.0)),
                        _ => w.unsupported("animations", n),
                    }
                }
            }
            "prefer-no-csd" => c.prefer_no_csd = flag(node),
            "spawn-at-startup" => c.startup.push(strings(node)),
            "spawn-sh-at-startup" => c.startup.push(
                ["sh".into(), "-c".into()]
                    .into_iter()
                    .chain(strings(node))
                    .collect(),
            ),
            "layer-rule" => c.layer_rules.extend(layer_rule(node, &mut w)),
            "window-rule" => c.window_rules.extend(window_rule(node, &mut w)),
            "xwayland-satellite" => {
                for n in children(node) {
                    match n.name().value() {
                        "off" => c.x11 = None,
                        "path" => w.set(&mut c.x11, n, strings(n).into_iter().next().map(Some)),
                        _ => w.unsupported("xwayland-satellite", n),
                    }
                }
            }
            "environment" => {
                c.environment = children(node)
                    .iter()
                    .map(|n| (n.name().value().into(), strings(n).into_iter().next()))
                    .collect();
            }
            "binds" => {
                c.binds = children(node)
                    .iter()
                    .filter_map(|n| bind(n, &mut w))
                    .collect()
            }
            "debug" => {
                for n in children(node) {
                    match n.name().value() {
                        "disable-cursor-plane" => c.hardware_cursor = false,
                        "disable-direct-scanout" => c.direct_scanout = false,
                        _ => w.unsupported("debug", n),
                    }
                }
            }
            "recent-windows" => {
                for n in children(node) {
                    match n.name().value() {
                        "off" => c.recent_windows = false,
                        _ => w.unsupported("recent-windows", n),
                    }
                }
            }
            // sections that niri has a meaning for but we don't have yet.
            "screenshot-path"
            | "hotkey-overlay"
            | "workspace"
            | "overview"
            | "gestures"
            | "clipboard"
            | "switch-events"
            | "config-notification" => {
                w.push(format!("{} is not supported yet", node.name().value()));
            }
            name => w.push(format!("unknown setting: {name}")),
        }
    }
    Ok((c, w.0))
}

struct Warnings(Vec<String>);

impl Warnings {
    fn push(&mut self, text: String) {
        if !self.0.contains(&text) {
            self.0.push(text);
        }
    }

    fn unsupported(&mut self, section: &str, n: &KdlNode) {
        self.push(format!(
            "{section}: {} is not supported yet",
            n.name().value()
        ));
    }

    /// sets the value if valid, otherwise warns.
    fn set<T>(&mut self, slot: &mut T, n: &KdlNode, value: Option<T>) {
        match value {
            Some(v) => *slot = v,
            None => self.push(format!("bad value: {}", n.to_string().trim())),
        }
    }
}

fn children(n: &KdlNode) -> &[KdlNode] {
    n.children().map_or(&[], KdlDocument::nodes)
}

fn strings(n: &KdlNode) -> Vec<String> {
    let args = n.entries().iter().filter(|e| e.name().is_none());
    args.filter_map(|e| e.value().as_string().map(str::to_owned))
        .collect()
}

fn as_number(v: &KdlValue) -> Option<f64> {
    v.as_float().or_else(|| v.as_integer().map(|i| i as f64))
}

/// the first argument, if it is within `min..=max`.
fn number(n: &KdlNode, min: f64, max: f64) -> Option<f64> {
    n.get(0)
        .and_then(as_number)
        .filter(|v| (min..=max).contains(v))
}

/// a setting written alone is on; `false` turns it off.
fn flag(n: &KdlNode) -> bool {
    boolean(n).unwrap_or(true)
}

/// like `flag`, but a value of the wrong type is `None`.
fn boolean(n: &KdlNode) -> Option<bool> {
    n.get(0).map_or(Some(true), KdlValue::as_bool)
}

const MAX_SIZE: f64 = 65535.0;

fn width(n: &KdlNode) -> Option<Width> {
    match n.name().value() {
        "proportion" => number(n, 0.01, 100.0).map(Width::Proportion),
        "fixed" => number(n, 1.0, MAX_SIZE).map(Width::Fixed),
        _ => None,
    }
}

fn layout(c: &mut LayoutConfig, node: &KdlNode, w: &mut Warnings) {
    for n in children(node) {
        match n.name().value() {
            "gaps" => w.set(&mut c.gaps, n, number(n, 0.0, MAX_SIZE)),
            "struts" => {
                for s in children(n) {
                    let value = number(s, -MAX_SIZE, MAX_SIZE);
                    match s.name().value() {
                        "left" => w.set(&mut c.struts.left, s, value),
                        "right" => w.set(&mut c.struts.right, s, value),
                        "top" => w.set(&mut c.struts.top, s, value),
                        "bottom" => w.set(&mut c.struts.bottom, s, value),
                        _ => w.unsupported("struts", s),
                    }
                }
            }
            "default-column-width" => {
                w.set(&mut c.default_width, n, children(n).first().and_then(width));
            }
            "preset-column-widths" => {
                w.set(&mut c.presets, n, children(n).iter().map(width).collect());
            }
            // nothing to say while it is off.
            "focus-ring" | "border" | "shadow"
                if children(n).iter().any(|n| n.name().value() == "off") => {}
            "center-focused-column" if strings(n) == ["never"] => {}
            _ => w.unsupported("layout", n),
        }
    }
}

/// `1920x1080` ya da `1920x1080@59.94`.
fn mode(text: &str) -> Option<Mode> {
    let (size, rate) = match text.split_once('@') {
        Some((size, rate)) => (size, rate.parse::<f64>().ok()?),
        None => (text, 0.0),
    };
    let (w, h) = size.split_once('x')?;
    let pixels = |s: &str| s.parse().ok().filter(|v| (1..=65535).contains(v));
    let known = (0.0..=1000.0).contains(&rate);
    known.then_some(Mode {
        width: pixels(w)?,
        height: pixels(h)?,
        mhz: (rate * 1000.0).round() as u32,
    })
}

fn output(node: &KdlNode, w: &mut Warnings) -> Option<OutputConfig> {
    let mut c = OutputConfig {
        name: strings(node).into_iter().next()?,
        ..OutputConfig::default()
    };
    for n in children(node) {
        let axis = |k: &str| {
            let v = n.get(k).and_then(KdlValue::as_integer)?;
            i32::try_from(v).ok().filter(|v| v.abs() <= 65535)
        };
        match n.name().value() {
            "position" => w.set(&mut c.position, n, axis("x").zip(axis("y")).map(Some)),
            "mode" => {
                let text = strings(n).into_iter().next();
                w.set(&mut c.mode, n, text.and_then(|t| mode(&t)).map(Some));
            }
            "off" => c.off = flag(n),
            "transform" if strings(n) == ["normal"] => {}
            "scale" if number(n, 1.0, 1.0).is_some() => {}
            _ => w.unsupported("output", n),
        }
    }
    Some(c)
}

fn input(c: &mut InputConfig, node: &KdlNode, w: &mut Warnings) {
    let text = |n: &KdlNode| strings(n).into_iter().next().or(Some(String::new()));
    for n in children(node) {
        match n.name().value() {
            "keyboard" => {
                for k in children(n) {
                    match k.name().value() {
                        "xkb" => {
                            for x in children(k) {
                                match x.name().value() {
                                    "layout" => w.set(&mut c.layout, x, text(x)),
                                    "variant" => w.set(&mut c.variant, x, text(x)),
                                    "options" => w.set(&mut c.options, x, text(x)),
                                    "model" | "rules" if strings(x) == [""] => {}
                                    _ => w.unsupported("xkb", x),
                                }
                            }
                        }
                        "repeat-delay" => {
                            let v = number(k, 1.0, 10_000.0).map(|v| v as i32);
                            w.set(&mut c.repeat_delay, k, v);
                        }
                        "repeat-rate" => {
                            let v = number(k, 0.0, 1000.0).map(|v| v as i32);
                            w.set(&mut c.repeat_rate, k, v);
                        }
                        "track-layout" if strings(k) == ["global"] => {}
                        _ => w.unsupported("keyboard", k),
                    }
                }
            }
            // a section that is written is counted from the start: a deleted line must not keep its old value.
            "touchpad" => c.touchpad = pointer(n, "touchpad", w),
            "mouse" => c.mouse = pointer(n, "mouse", w),
            "focus-follows-mouse" => {
                let scroll = match n.get("max-scroll-amount") {
                    None => Some(Some(f64::INFINITY)),
                    Some(v) => v
                        .as_string()
                        .and_then(|s| s.strip_suffix('%')?.parse::<f64>().ok())
                        .filter(|p| *p >= 0.0)
                        .map(|p| Some(p / 100.0)),
                };
                w.set(&mut c.focus_follows_mouse, n, scroll);
            }
            "edge-resistance" => {
                w.set(&mut c.edge_resistance, n, number(n, 0.0, MAX_SIZE));
            }
            _ => w.unsupported("input", n),
        }
    }
}

fn pointer(node: &KdlNode, section: &str, w: &mut Warnings) -> PointerConfig {
    let mut c = PointerConfig::default();
    for n in children(node) {
        let first = strings(n).into_iter().next();
        match n.name().value() {
            "off" => c.off = flag(n),
            "tap" => c.tap = flag(n),
            "dwt" => c.dwt = flag(n),
            "natural-scroll" => c.natural_scroll = flag(n),
            "left-handed" => c.left_handed = flag(n),
            "scroll-factor" => w.set(&mut c.scroll_factor, n, number(n, 0.0, 100.0)),
            "accel-speed" => w.set(&mut c.accel_speed, n, number(n, -1.0, 1.0)),
            "click-method" => {
                let method = match first.as_deref() {
                    Some("clickfinger") => Some(Some(Click::Finger)),
                    Some("button-areas") => Some(Some(Click::Areas)),
                    _ => None,
                };
                w.set(&mut c.click, n, method);
            }
            "accel-profile" => {
                let profile = match first.as_deref() {
                    Some("flat") => Some(Some(Accel::Flat)),
                    Some("adaptive") => Some(Some(Accel::Adaptive)),
                    _ => None,
                };
                w.set(&mut c.accel_profile, n, profile);
            }
            _ => w.unsupported(section, n),
        }
    }
    c
}

fn cursor(c: &mut CursorConfig, node: &KdlNode, w: &mut Warnings) {
    for n in children(node) {
        match n.name().value() {
            "xcursor-theme" => w.set(&mut c.theme, n, strings(n).into_iter().next()),
            "xcursor-size" => {
                w.set(&mut c.size, n, number(n, 1.0, 512.0).map(|v| v as u32));
            }
            _ => w.unsupported("cursor", n),
        }
    }
}

fn bind(node: &KdlNode, w: &mut Warnings) -> Option<Bind> {
    let name = node.name().value();
    let mut parts: Vec<&str> = name.split('+').collect();
    let key = parts.pop()?;
    let mut mods = Mods::default();
    for part in parts {
        match part.to_ascii_lowercase().as_str() {
            "mod" => mods.main = true,
            "super" | "win" => mods.super_ = true,
            "ctrl" | "control" => mods.ctrl = true,
            "shift" => mods.shift = true,
            "alt" => mods.alt = true,
            _ => {
                w.push(format!("unknown modifier {part} in {name}"));
                return None;
            }
        }
    }
    let trigger = match key {
        "WheelScrollUp" => Trigger::WheelUp,
        "WheelScrollDown" => Trigger::WheelDown,
        "WheelScrollLeft" => Trigger::WheelLeft,
        "WheelScrollRight" => Trigger::WheelRight,
        key => Trigger::Key(key.into()),
    };
    let Some(action) = children(node).first().and_then(action) else {
        w.push(format!("bad action for {name}"));
        return None;
    };
    if let Action::Unsupported(a) = &action {
        w.push(format!("{a} is not supported yet"));
    }
    let cooldown = node
        .get("cooldown-ms")
        .and_then(KdlValue::as_integer)
        .unwrap_or(0);
    Some(Bind {
        mods,
        trigger,
        repeat: node
            .get("repeat")
            .and_then(KdlValue::as_bool)
            .unwrap_or(true),
        cooldown_ms: cooldown.clamp(0, 60_000) as u32,
        when_locked: node
            .get("allow-when-locked")
            .and_then(KdlValue::as_bool)
            .unwrap_or(false),
        action,
    })
}

/// rule for layers matching any of the `match namespace=...` lines. a rule with no match
/// applies to all; a broken expression drops the rule.
fn layer_rule(node: &KdlNode, w: &mut Warnings) -> Option<LayerRule> {
    let mut rule = LayerRule {
        namespaces: Vec::new(),
        within_backdrop: false,
    };
    for n in children(node) {
        match n.name().value() {
            "match" => {
                let text = n.get("namespace").and_then(|v| v.as_string())?;
                rule.namespaces.push(Pattern::read("layer-rule", text, w)?);
            }
            "place-within-backdrop" => rule.within_backdrop = flag(n),
            _ => w.unsupported("layer-rule", n),
        }
    }
    Some(rule)
}

/// an unknown `match` or `exclude` rule is dropped: ignoring it would apply the rule to too many windows.
fn window_rule(node: &KdlNode, w: &mut Warnings) -> Option<WindowRule> {
    let mut rule = WindowRule {
        matches: Vec::new(),
        excludes: Vec::new(),
        opening: Opening::default(),
    };
    let o = &mut rule.opening;
    for n in children(node) {
        match n.name().value() {
            "match" => rule.matches.push(window_match(n, w)?),
            "exclude" => rule.excludes.push(window_match(n, w)?),
            "open-floating" => w.set(&mut o.floating, n, boolean(n).map(Some)),
            "open-focused" => w.set(&mut o.focused, n, boolean(n).map(Some)),
            "default-column-width" => {
                let value = match children(n).first() {
                    Some(first) => width(first).map(Some),
                    None => Some(None),
                };
                w.set(&mut o.width, n, value.map(Some));
            }
            "default-floating-position" => w.set(&mut o.position, n, anchored(n).map(Some)),
            _ => w.unsupported("window-rule", n),
        }
    }
    Some(rule)
}

fn window_match(n: &KdlNode, w: &mut Warnings) -> Option<WindowMatch> {
    let mut m = WindowMatch {
        app_id: None,
        title: None,
    };
    for e in n.entries() {
        let slot = match e.name().map(|n| n.value()) {
            Some("app-id") => &mut m.app_id,
            Some("title") => &mut m.title,
            Some(name) => {
                w.push(format!("window-rule: {name} is not supported yet"));
                return None;
            }
            None => {
                w.push(format!("bad value: {}", n.to_string().trim()));
                return None;
            }
        };
        let Some(text) = e.value().as_string() else {
            w.push(format!("bad value: {}", n.to_string().trim()));
            return None;
        };
        *slot = Some(Pattern::read("window-rule", text, w)?);
    }
    Some(m)
}

fn anchored(n: &KdlNode) -> Option<Anchored> {
    let offset = |key: &str| {
        let value = n.get(key).and_then(as_number);
        value.filter(|v| v.abs() <= MAX_SIZE)
    };
    let to = match n.get("relative-to") {
        None => "top-left",
        Some(v) => v.as_string()?,
    };
    let to = match to {
        "top-left" => (-1, -1),
        "top" => (0, -1),
        "top-right" => (1, -1),
        "left" => (-1, 0),
        "right" => (1, 0),
        "bottom-left" => (-1, 1),
        "bottom" => (0, 1),
        "bottom-right" => (1, 1),
        _ => return None,
    };
    Some(Anchored {
        x: offset("x")?,
        y: offset("y")?,
        to,
    })
}

/// action without arguments, by its name on the niri socket: `FocusColumnLeft`.
pub(crate) fn named_action(name: &str) -> Option<Action> {
    let mut kebab = String::new();
    for c in name.chars() {
        if c.is_ascii_uppercase() && !kebab.is_empty() {
            kebab.push('-');
        }
        kebab.push(c.to_ascii_lowercase());
    }
    action(&KdlNode::new(kebab))
}

fn action(n: &KdlNode) -> Option<Action> {
    let workspace = || number(n, 1.0, 1000.0).map(|v| v as usize);
    Some(match n.name().value() {
        "spawn" => Action::Spawn(Some(strings(n)).filter(|s| !s.is_empty())?),
        "spawn-sh" => Action::SpawnSh(strings(n).into_iter().next()?),
        "close-window" => Action::CloseWindow,
        "toggle-debug-panel" => Action::ToggleDebugPanel,
        "toggle-overview" => Action::ToggleOverview,
        "open-overview" => Action::OpenOverview,
        "close-overview" => Action::CloseOverview,
        "next-window" => Action::SwitchWindow { back: false },
        "previous-window" => Action::SwitchWindow { back: true },
        "focus-window-up" => Action::FocusWindow { down: false },
        "focus-window-down" => Action::FocusWindow { down: true },
        "move-window-up" => Action::MoveWindow { down: false },
        "move-window-down" => Action::MoveWindow { down: true },
        "consume-or-expel-window-left" => Action::ConsumeOrExpel { right: false },
        "consume-or-expel-window-right" => Action::ConsumeOrExpel { right: true },
        "focus-column-left" => Action::FocusColumnLeft,
        "focus-column-right" => Action::FocusColumnRight,
        "move-column-left" => Action::MoveColumnLeft,
        "move-column-right" => Action::MoveColumnRight,
        "focus-monitor-left" => Action::FocusMonitor(Side::Left),
        "focus-monitor-right" => Action::FocusMonitor(Side::Right),
        "focus-monitor-up" => Action::FocusMonitor(Side::Up),
        "focus-monitor-down" => Action::FocusMonitor(Side::Down),
        "move-window-to-monitor-left" | "move-column-to-monitor-left" => {
            Action::MoveToMonitor(Side::Left)
        }
        "move-window-to-monitor-right" | "move-column-to-monitor-right" => {
            Action::MoveToMonitor(Side::Right)
        }
        "move-window-to-monitor-up" | "move-column-to-monitor-up" => {
            Action::MoveToMonitor(Side::Up)
        }
        "move-window-to-monitor-down" | "move-column-to-monitor-down" => {
            Action::MoveToMonitor(Side::Down)
        }
        "focus-workspace" => Action::FocusWorkspace(workspace()?),
        "focus-workspace-up" => Action::FocusWorkspaceUp,
        "focus-workspace-down" => Action::FocusWorkspaceDown,
        "move-window-to-workspace" | "move-column-to-workspace" => {
            Action::MoveToWorkspace(workspace()?)
        }
        "move-window-to-workspace-up" | "move-column-to-workspace-up" => Action::MoveToWorkspaceUp,
        "move-window-to-workspace-down" | "move-column-to-workspace-down" => {
            Action::MoveToWorkspaceDown
        }
        "maximize-column" => Action::MaximizeColumn,
        "fullscreen-window" => Action::FullscreenWindow,
        "toggle-window-floating" => Action::ToggleFloating,
        "switch-focus-between-floating-and-tiling" => Action::SwitchFocusFloating,
        "power-off-monitors" => Action::PowerOffMonitors,
        "power-on-monitors" => Action::PowerOnMonitors,
        "quit" => Action::Quit,
        name @ ("screenshot"
        | "screenshot-screen"
        | "screenshot-window"
        | "switch-preset-column-width"
        | "center-column"
        | "set-column-width") => Action::Unsupported(name.into()),
        _ => return None,
    })
}

/// a config file and `inotify` for its changes.
pub struct ConfigFile {
    path: PathBuf,
    inotify: OwnedFd,
    /// last text read: the same content is not reloaded.
    text: Option<String>,
}

pub type Loaded = Result<(Config, Vec<String>), String>;

impl ConfigFile {
    /// watches the directory: editors and home-manager replace the file instead of changing it,
    /// so a new one is put in its place. if there is no directory, only watching is skipped.
    pub fn watch(path: &Path) -> io::Result<ConfigFile> {
        let fd = unsafe { libc::inotify_init1(libc::IN_NONBLOCK | libc::IN_CLOEXEC) };
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        let inotify = unsafe { OwnedFd::from_raw_fd(fd) };
        if let Some(dir) = path.parent().and_then(Path::to_str)
            && let Ok(dir) = std::ffi::CString::new(dir)
        {
            let mask = libc::IN_CLOSE_WRITE | libc::IN_MOVED_TO | libc::IN_CREATE;
            unsafe { libc::inotify_add_watch(fd, dir.as_ptr(), mask) };
        }
        Ok(ConfigFile {
            path: path.into(),
            inotify,
            text: None,
        })
    }

    pub fn fd(&self) -> RawFd {
        self.inotify.as_raw_fd()
    }

    /// reads the file; `None` if it is missing.
    pub fn current(&mut self) -> Option<Loaded> {
        let text = std::fs::read_to_string(&self.path).ok()?;
        let loaded = Config::parse(&text);
        self.text = Some(text);
        Some(loaded)
    }

    /// reads pending events. has the file finished writing, or was a new one put in its place?
    fn is_written(&self) -> bool {
        const HEAD: usize = size_of::<libc::inotify_event>();
        let name = self.path.file_name().map(|n| n.as_encoded_bytes());
        let mut buf = [0u8; 4096];
        let mut any = false;
        loop {
            let n = unsafe { libc::read(self.fd(), buf.as_mut_ptr().cast(), buf.len()) };
            if n <= 0 {
                return any;
            }
            let mut rest = &buf[..n as usize];
            while rest.len() >= HEAD {
                let e = unsafe { rest.as_ptr().cast::<libc::inotify_event>().read_unaligned() };
                let end = (HEAD + e.len as usize).min(rest.len());
                let mine = rest[HEAD..end].split(|&b| b == 0).next();
                rest = &rest[end..];
                if e.mask & libc::IN_Q_OVERFLOW != 0 {
                    any = true; // what it is is unknown
                } else if mine == name {
                    // a newly created file is emptier; a link is complete at once.
                    let link = || self.path.is_symlink();
                    any |= e.mask & libc::IN_CREATE == 0 || link();
                }
            }
        }
    }

    /// called when `fd` is readable. `None` if the content did not change.
    pub fn reload(&mut self) -> Option<Loaded> {
        if !self.is_written() {
            return None;
        }
        let text = std::fs::read_to_string(&self.path).ok()?;
        if text.trim().is_empty() || self.text.as_ref() == Some(&text) {
            return None;
        }
        let loaded = Config::parse(&text);
        self.text = Some(text);
        Some(loaded)
    }
}
