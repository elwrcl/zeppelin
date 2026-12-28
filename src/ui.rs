//! parts of the small interface zeppelin draws itself: theme, text, shapes.
//!
//! the look is in the same language as `valw` and `nier`: square corners, thin lines, capitals.

use ab_glyph::{Font, FontRef, PxScale, ScaleFont};
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

static FONT: LazyLock<FontRef<'static>> = LazyLock::new(|| {
    let data = include_bytes!("../assets/ShareTechMono-Regular.ttf");
    FontRef::try_from_slice(data).expect("the built-in font is valid")
});

/// red, green, blue, alpha; not premultiplied.
pub type Color = [u8; 4];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Theme {
    pub bg: Color,
    pub bg2: Color,
    pub fg: Color,
    /// faint text.
    pub fgd: Color,
    /// thin divider and border.
    pub ln: Color,
    pub lnm: Color,
    /// warning.
    pub a1: Color,
    /// Vurgu.
    pub a4: Color,
}

impl Theme {
    pub const DARK: Theme = Theme {
        bg: [0x1e, 0x1d, 0x1b, 255],
        bg2: [0x28, 0x26, 0x24, 255],
        fg: [0xca, 0xba, 0xaa, 255],
        fgd: [0xca, 0xba, 0xaa, 0x80],
        ln: [0xca, 0xba, 0xaa, 0x1f],
        lnm: [0xca, 0xba, 0xaa, 0x38],
        a1: [0xcf, 0x76, 0x70, 255],
        a4: [0xbf, 0xa6, 0x7a, 255],
    };

    /// the user's currently selected theme.
    pub fn load() -> Theme {
        let dir = |var: &str, home: &str| {
            let at = std::env::var_os(var).map(PathBuf::from);
            at.or_else(|| Some(PathBuf::from(std::env::var_os("HOME")?).join(home)))
        };
        match (
            dir("XDG_CONFIG_HOME", ".config"),
            dir("XDG_STATE_HOME", ".local/state"),
        ) {
            (Some(config), Some(state)) => Theme::load_from(&config, &state),
            _ => Theme::DARK,
        }
    }

    /// whether it is light or dark is said by noctalia's setting; any color that can't be read is from the dark theme.
    pub fn load_from(config: &Path, state: &Path) -> Theme {
        let settings = std::fs::read_to_string(state.join("noctalia/settings.toml"));
        let light = is_light(&settings.unwrap_or_default());
        let mode = if light { "light" } else { "dark" };
        let file = config.join(format!("elars-theme/{mode}/quickshell-theme.json"));
        let text = std::fs::read_to_string(file).unwrap_or_default();
        let json: Value = serde_json::from_str(&text).unwrap_or_default();
        let get = |key: &str, or: Color| json[key].as_str().and_then(color).unwrap_or(or);
        let d = Theme::DARK;
        Theme {
            bg: get("bg", d.bg),
            bg2: get("bg2", d.bg2),
            fg: get("fg", d.fg),
            fgd: get("fgd", d.fgd),
            ln: get("ln", d.ln),
            lnm: get("lnm", d.lnm),
            a1: get("a1", d.a1),
            a4: get("a4", d.a4),
        }
    }
}

/// `mode = "light"` in the `[theme]` section
fn is_light(settings: &str) -> bool {
    let mut lines = settings.lines().map(str::trim);
    let inside = lines.by_ref().any(|l| l == "[theme]");
    let mut rest = lines.take_while(|l| !l.starts_with('['));
    inside && rest.any(|l| l.replace(' ', "") == "mode=\"light\"")
}

/// `#rrggbb` ya da `#aarrggbb`
fn color(text: &str) -> Option<Color> {
    let hex = text.strip_prefix('#')?;
    let v = u32::from_str_radix(hex, 16).ok()?;
    let [a, r, g, b] = v.to_be_bytes();
    match hex.len() {
        6 => Some([r, g, b, 255]),
        8 => Some([r, g, b, a]),
        _ => None,
    }
}

/// a premultiplied BGRA image drawn on the cpu.
pub struct Canvas {
    pub width: i32,
    pub height: i32,
    pub data: Vec<u8>,
}

impl Canvas {
    pub fn new(width: i32, height: i32) -> Canvas {
        let (width, height) = (width.max(1), height.max(1));
        Canvas {
            width,
            height,
            data: vec![0; (width * height * 4) as usize],
        }
    }

    fn blend(&mut self, x: i32, y: i32, [r, g, b, a]: Color, coverage: f32) {
        if x < 0 || y < 0 || x >= self.width || y >= self.height {
            return;
        }
        let at = ((y * self.width + x) * 4) as usize;
        let a = a as f32 / 255.0 * coverage.clamp(0.0, 1.0);
        for (p, c) in self.data[at..at + 4].iter_mut().zip([b, g, r, 255]) {
            *p = (c as f32 * a + *p as f32 * (1.0 - a)).round() as u8;
        }
    }

    pub fn fill(&mut self, [x, y, w, h]: [i32; 4], color: Color) {
        for row in y.max(0)..(y + h).min(self.height) {
            for col in x.max(0)..(x + w).min(self.width) {
                self.blend(col, row, color, 1.0);
            }
        }
    }

    /// a 1 pixel border, inside.
    pub fn frame(&mut self, [x, y, w, h]: [i32; 4], color: Color) {
        self.fill([x, y, w, 1], color);
        self.fill([x, y + h - 1, w, 1], color);
        self.fill([x, y + 1, 1, h - 2], color);
        self.fill([x + w - 1, y + 1, 1, h - 2], color);
    }

    /// short lines at the corners of a rectangle.
    pub fn corners(&mut self, [x, y, w, h]: [i32; 4], len: i32, color: Color) {
        for (cx, dx) in [(x, 0), (x + w - 1, 1 - len)] {
            for (cy, dy) in [(y, 0), (y + h - 1, 1 - len)] {
                self.fill([cx + dx, cy, len, 1], color);
                self.fill([cx, cy + dy, 1, len], color);
            }
        }
    }

    /// dotted strip.
    pub fn dots(&mut self, x: i32, y: i32, w: i32, color: Color) {
        for i in (0..w).step_by(6) {
            self.fill([x + i, y, 2, 1], color);
        }
    }

    /// writes; returns the x where it ends. `y`: the top of the line.
    pub fn text(&mut self, x: f32, y: f32, style: Style, color: Color, text: &str) -> f32 {
        let font = FONT.as_scaled(PxScale::from(style.size));
        let base = y + font.ascent();
        let mut at = x;
        for c in text.chars() {
            let id = glyph(c);
            let g = id.with_scale_and_position(style.size, ab_glyph::point(at, base));
            if let Some(shape) = FONT.outline_glyph(g) {
                let b = shape.px_bounds();
                shape.draw(|px, py, v| {
                    let (px, py) = (b.min.x as i32 + px as i32, b.min.y as i32 + py as i32);
                    self.blend(px, py, color, v);
                });
            }
            at += font.h_advance(id) + style.spacing;
        }
        at
    }
}

/// a letter not in the font becomes `?`.
fn glyph(c: char) -> ab_glyph::GlyphId {
    let id = FONT.glyph_id(c);
    if id.0 == 0 { FONT.glyph_id('?') } else { id }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Style {
    pub size: f32,
    /// space added between letters.
    pub spacing: f32,
}

impl Style {
    pub fn width(self, text: &str) -> f32 {
        let font = FONT.as_scaled(PxScale::from(self.size));
        let advance = |c| font.h_advance(glyph(c)) + self.spacing;
        text.chars().map(advance).sum()
    }

    /// cuts text that doesn't fit short in the middle, with `…`.
    pub fn fit(self, text: &str, width: f32) -> String {
        if self.width(text) <= width {
            return text.into();
        }
        let all: Vec<char> = text.chars().collect();
        let cut = |keep: usize| -> String {
            let head = keep.div_ceil(2);
            let tail = &all[all.len() - (keep - head)..];
            all[..head].iter().chain(&['…']).chain(tail).collect()
        };
        let mut keep = all.len().saturating_sub(1).min(4096);
        while keep > 0 && self.width(&cut(keep)) > width {
            keep -= 1;
        }
        cut(keep)
    }
}

pub const TITLE: Style = Style {
    size: 14.0,
    spacing: 2.0,
};
pub const HEAD: Style = Style {
    size: 18.0,
    spacing: 1.0,
};
pub const BODY: Style = Style {
    size: 14.0,
    spacing: 0.5,
};

/// how long a button takes to fill from left to right.
pub const FILL_NS: u64 = 220_000_000;

/// title: a small square on the left, a thin line below.
pub fn title(c: &mut Canvas, t: &Theme, text: &str) {
    c.fill([16, 18, 8, 8], t.a1);
    c.text(32.0, 14.0, TITLE, t.fgd, text);
    c.fill([16, 38, c.width - 32, 1], t.ln);
}

/// button; `filled` is the fill from 0 to 1.
pub fn button(c: &mut Canvas, t: &Theme, r: [i32; 4], label: &str, filled: f32) {
    let [x, y, w, h] = r;
    c.fill(r, t.bg2);
    let wide = (w as f32 * filled.clamp(0.0, 1.0)).round() as i32;
    c.fill([x, y, wide, h], t.fg);
    c.frame(r, t.lnm);
    let at = x as f32 + (w as f32 - TITLE.width(label) + TITLE.spacing) / 2.0;
    let top = y as f32 + (h as f32 - TITLE.size) / 2.0 - 1.0;
    let ink = if filled > 0.5 { t.bg } else { t.fg };
    c.text(at, top, TITLE, ink, label);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn theme_falls_back_to_dark() {
        let dir = std::env::temp_dir().join(format!("zp-theme-{}", std::process::id()));
        let (config, state) = (dir.join("c"), dir.join("s"));
        assert_eq!(Theme::load_from(&config, &state), Theme::DARK);
        let light = config.join("elars-theme/light");
        std::fs::create_dir_all(&light).unwrap();
        std::fs::create_dir_all(state.join("noctalia")).unwrap();
        let settings = "[shell]\nmode = \"x\"\n[theme]\na = 1\nmode = \"light\"\n";
        std::fs::write(state.join("noctalia/settings.toml"), settings).unwrap();
        let json = r##"{"bg":"#d4c1a8","fgd":"#803a3734","fg":"bozuk"}"##;
        std::fs::write(light.join("quickshell-theme.json"), json).unwrap();
        let t = Theme::load_from(&config, &state);
        assert_eq!(t.bg, [0xd4, 0xc1, 0xa8, 255]);
        assert_eq!(t.fgd, [0x3a, 0x37, 0x34, 0x80]);
        assert_eq!(t.fg, Theme::DARK.fg);
        assert!(!is_light(
            "[a]\nmode = \"light\"\n[theme]\n[b]\nmode = \"light\""
        ));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn long_names_are_shortened() {
        let long = "/nix/store/".to_owned() + &"ığüş".repeat(100) + "/bin/grim";
        let short = BODY.fit(&long, 300.0);
        assert!(BODY.width(&short) <= 300.0);
        assert!(short.starts_with("/nix") && short.ends_with("grim") && short.contains('…'));
        assert_eq!(BODY.fit("kisa", 300.0), "kisa");
        BODY.fit("abc", 0.0); // a narrow place that doesn't fit does not loop
    }

    #[test]
    fn drawing_outside_is_safe() {
        let mut c = Canvas::new(20, 10);
        c.fill([-5, -5, 100, 100], [255, 255, 255, 255]);
        c.text(-8.0, 4.0, HEAD, [0, 0, 0, 255], "漢字ğ");
        c.corners([0, 0, 20, 10], 40, [9, 9, 9, 255]);
        assert_eq!(c.data[3], 255);
    }
}
