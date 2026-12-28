//! cursor themes (xcursor) and `wp_cursor_shape` names.

use crate::content::{Content, Pixels, View};
use crate::vk::Gpu;
use crate::vk::texture::Texture;
use std::collections::HashMap;
use std::sync::Arc;

/// in the order of `wp_cursor_shape_device_v1.shape`; the first name is the CSS name, the rest are old x11 names.
const NAMES: [&[&str]; 34] = [
    &["default", "left_ptr"],
    &["context-menu"],
    &["help", "question_arrow"],
    &["pointer", "hand2", "hand1"],
    &["progress", "left_ptr_watch"],
    &["wait", "watch"],
    &["cell", "plus"],
    &["crosshair", "cross"],
    &["text", "xterm"],
    &["vertical-text"],
    &["alias", "link"],
    &["copy"],
    &["move", "fleur"],
    &["no-drop", "dnd-no-drop"],
    &["not-allowed", "crossed_circle"],
    &["grab", "openhand", "hand1"],
    &["grabbing", "closedhand", "fleur"],
    &["e-resize", "right_side"],
    &["n-resize", "top_side"],
    &["ne-resize", "top_right_corner"],
    &["nw-resize", "top_left_corner"],
    &["s-resize", "bottom_side"],
    &["se-resize", "bottom_right_corner"],
    &["sw-resize", "bottom_left_corner"],
    &["w-resize", "left_side"],
    &["ew-resize", "sb_h_double_arrow"],
    &["ns-resize", "sb_v_double_arrow"],
    &["nesw-resize"],
    &["nwse-resize"],
    &["col-resize", "sb_h_double_arrow"],
    &["row-resize", "sb_v_double_arrow"],
    &["all-scroll", "fleur"],
    &["zoom-in"],
    &["zoom-out"],
];

/// one cursor image.
pub struct Image {
    pub content: Content,
    /// the point the image is shown at on screen.
    pub hot: (f64, f64),
}

#[derive(Default)]
pub struct Cursors {
    theme: String,
    size: u32,
    /// increases on every theme or device change.
    pub version: u64,
    /// by format number; `None` if not found.
    cache: HashMap<u32, Option<Image>>,
}

impl Cursors {
    /// returns the old images: a frame in progress may still use them.
    #[must_use]
    pub fn configure(&mut self, theme: &str, size: u32) -> Vec<Content> {
        if (self.theme.as_str(), self.size) == (theme, size) {
            return Vec::new();
        }
        (self.theme, self.size) = (theme.into(), size);
        self.version += 1;
        let old = self.cache.drain().filter_map(|(_, image)| image);
        old.map(|i| i.content).collect()
    }

    /// device changed: the textures belong to the old one.
    pub fn clear(&mut self) {
        self.cache.clear();
        self.version += 1;
    }

    /// the image for the shape; if the theme has none, the arrow, and if not even that, the built-in arrow.
    pub fn get(&mut self, gpu: &Arc<Gpu>, shape: u32) -> Option<&mut Image> {
        let (theme, size) = (&self.theme, self.size.max(1));
        let load = |shape: u32| load(theme, size, NAMES[shape as usize - 1]);
        let slot = self.cache.entry(shape).or_insert_with(|| {
            let pixels = load(shape)
                .or_else(|| load(1))
                .unwrap_or_else(|| arrow(size));
            upload(gpu, pixels)
        });
        slot.as_mut()
    }
}

/// premultiplied BGRA.
struct Pixels32 {
    width: u32,
    height: u32,
    hot: (u32, u32),
    data: Vec<u8>,
}

fn load(theme: &str, size: u32, names: &[&str]) -> Option<Pixels32> {
    let theme = xcursor::CursorTheme::load(theme);
    let path = names.iter().find_map(|n| theme.load_icon(n))?;
    let images = xcursor::parser::parse_xcursor(&std::fs::read(path).ok()?)?;
    // the first frame closest to the requested size; animated cursors stop at their first frame.
    let best = images.iter().map(|i| i.size.abs_diff(size)).min()?;
    let i = images.into_iter().find(|i| i.size.abs_diff(size) == best)?;
    let mut data = i.pixels_rgba;
    let whole = i.width as usize * i.height as usize * 4;
    if i.width == 0 || i.height == 0 || i.width > 512 || i.height > 512 || data.len() != whole {
        return None;
    }
    data.as_chunks_mut::<4>()
        .0
        .iter_mut()
        .for_each(|p| p.swap(0, 2));
    Some(Pixels32 {
        width: i.width,
        height: i.height,
        hot: (i.xhot, i.yhot),
        data,
    })
}

/// without a theme: a flat arrow with a dark edge.
fn arrow(size: u32) -> Pixels32 {
    let (w, h) = (size * 2 / 3, size);
    let mut data = vec![0u8; (w * h * 4) as usize];
    for y in 0..h {
        for x in 0..w {
            if x * 3 <= y * 2 && x + y * 2 / 5 < w {
                let edge = x == 0 || (x + 1) * 3 > y * 2 || x + 1 + y * 2 / 5 >= w;
                let c = if edge {
                    [0x1b, 0x1d, 0x1e, 255]
                } else {
                    [0xaa, 0xba, 0xca, 255]
                };
                data[((y * w + x) * 4) as usize..][..4].copy_from_slice(&c);
            }
        }
    }
    Pixels32 {
        width: w,
        height: h,
        hot: (0, 0),
        data,
    }
}

fn upload(gpu: &Arc<Gpu>, p: Pixels32) -> Option<Image> {
    let mut texture = Texture::new(gpu, p.width, p.height, false).ok()?;
    texture.staging().copy_from_slice(&p.data);
    let content = Content {
        pixels: Pixels::Copied(texture),
        view: View::PLAIN,
        damage: Default::default(),
    };
    Some(Image {
        content,
        hot: (p.hot.0 as f64, p.hot.1 as f64),
    })
}
