//! from surfaces to a frame: takes SHM content into textures and builds the draw list.

use crate::abi::{Buffer, Client, Rect, Surface};
use crate::asm::*;
use crate::capture::{Picture, Source};
use crate::content::{self, Content, Pixels, View};
use crate::dmabuf::{XBGR8888, XRGB8888 as DMA_XRGB};
use crate::pacing::WindowLoad;
use crate::popup;
use crate::screens::OutputId;
use crate::seat::Cursor;
use crate::server::Server;
use crate::shell::{self, Placed, Shell, What};
use crate::shm::{self, XRGB8888};
use crate::stats::now_ns;
use crate::tree;
use crate::vk::shot::Shot;
use crate::vk::texture::Texture;
use crate::vk::{
    Draw, Gpu, PIPE_SHRINK, PIPE_SMOOTH, PIPE_SOLID, PIPE_TEXTURE, PIPE_YUV, Push, Upload,
};
use ash::vk;
use std::ptr;
use std::sync::Arc;

/// `#1e1e2e`
pub const BACKGROUND: [f32; 4] = [30.0 / 255.0, 30.0 / 255.0, 46.0 / 255.0, 1.0];

pub struct Frame {
    pub uploads: Vec<Upload>,
    /// client images read in this frame.
    pub foreign: Vec<vk::Image>,
    pub draws: Vec<Draw>,
    /// things drawn separately for those taking screen captures.
    pub shots: Vec<Shot>,
    /// area that may differ from the previous frame, in target pixels.
    pub damage: Rect,
}

impl Frame {
    /// nothing on the screen changed and there is no work for the GPU.
    pub fn is_empty(&self) -> bool {
        is_empty(&self.damage) && self.uploads.is_empty() && self.shots.is_empty()
    }
}

/// a window shown in the previous frame: where, and how it was drawn.
#[derive(Clone, Copy, PartialEq)]
pub(crate) struct Shown {
    id: u64,
    bounds: Rect,
    /// while the map scrolls, the offset may be less than one pixel.
    dst: [f32; 4],
    src: [f32; 4],
    color: [f32; 4],
    cursor: bool,
    /// only `Item::shared`: the content version.
    stamp: u64,
}

/// the previous frame's content; damage is computed from it.
#[derive(Default)]
pub(crate) struct Scene {
    size: (u32, u32),
    shown: Vec<Shown>,
    /// the cursor was not in this frame, the card was drawing it; for the capture in `shown`.
    plane: bool,
}

fn is_empty(r: &Rect) -> bool {
    r.x1 >= r.x2 || r.y1 >= r.y2
}

fn grow(damage: &mut Rect, r: &Rect) {
    unsafe { zp_rect_union(damage, damage, r) };
}

/// a surface's place on screen. coordinates are whole pixels so that unscaled texture falls one to one.
#[derive(Clone, Copy)]
struct Spot {
    /// the surface's top-left.
    origin: (f64, f64),
    /// only this area is visible: x, y, w, h.
    clip: Option<[f64; 4]>,
    /// zoom is relative to this point.
    center: (f64, f64),
    zoom: f64,
    alpha: f64,
}

impl Spot {
    fn plain(x: f64, y: f64) -> Spot {
        Spot {
            origin: (x, y),
            clip: None,
            center: (0.0, 0.0),
            zoom: 1.0,
            alpha: 1.0,
        }
    }
}

/// content never loaded into the texture (new cursor, renewed device) is loaded from scratch.
fn upload_fresh(content: &mut Content) -> Option<Upload> {
    let Pixels::Copied(t) = &mut content.pixels else {
        return None;
    };
    let whole = Rect {
        x1: 0,
        y1: 0,
        x2: t.width as i32,
        y2: t.height as i32,
    };
    t.is_fresh().then(|| t.upload(whole))
}

struct Item {
    shown: Shown,
    draw: Draw,
    /// the area of content that changed, in the target.
    changed: Rect,
    opaque: bool,
    /// the client image to read in this frame.
    image: Option<vk::Image>,
    /// the content version.
    stamp: u64,
}

impl Item {
    /// `None` if none of it is visible.
    fn new(id: u64, content: &mut Content, spot: &Spot, size: (u32, u32)) -> Option<Item> {
        let draw = draw(content, spot, size)?;
        let changed = content_damage(content, spot, &draw);
        let shown = Shown {
            id,
            bounds: draw.bounds(),
            dst: draw.push.dst,
            src: draw.push.src,
            color: draw.push.color,
            cursor: false,
            stamp: 0,
        };
        Some(Item {
            shown,
            draw,
            changed,
            opaque: content.pixels.is_opaque() && spot.alpha >= 1.0,
            image: content.pixels.imported().map(|i| i.image),
            stamp: 0,
        })
    }

    /// those visible on two screens at once: the first one drawn spends the damage, the other is told the version.
    fn shared(mut self, stamp: u64, size: (u32, u32)) -> Option<Item> {
        (self.stamp, self.shown.stamp) = (stamp, stamp);
        let b = &self.shown.bounds;
        let seen = b.x2 > 0 && b.y2 > 0 && b.x1 < size.0 as i32 && b.y1 < size.1 as i32;
        seen.then_some(self)
    }
}

/// where a dropped window will go; the color of the selected items.
/// the fill of the drop place, then its four edges.
const HINT_ID: u64 = 0x810;
const HINT_FILL: f32 = 0.35;
const HINT_LINE: f64 = 2.0;
const NOTICE_ID: u64 = 0x801;
const DEBUG_ID: u64 = 0x802;
/// one per area.
const BLACK_ID: u64 = 0x820;
/// the map's lines and texts.
const FILL_ID: u64 = 0x10_0000;
const LABEL_ID: u64 = 0x20_0000;

/// a flat-colored rectangle.
fn solid(id: u64, rect: [f64; 4], color: [f32; 4], size: (u32, u32)) -> Item {
    let [r, g, b, a] = color;
    let draw = Draw {
        view: vk::ImageView::null(),
        pipe: PIPE_SOLID,
        push: Push {
            dst: rect.map(|v| v as f32),
            src: [0.0; 4],
            color: [r * a, g * a, b * a, a], // premultiplied
            target: [size.0 as f32, size.1 as f32],
            pad: [0.0; 2],
        },
    };
    Item {
        shown: Shown {
            id,
            bounds: draw.bounds(),
            dst: draw.push.dst,
            src: draw.push.src,
            color: draw.push.color,
            cursor: false,
            stamp: 0,
        },
        draw,
        changed: Rect::default(),
        opaque: false,
        image: None,
        stamp: 0,
    }
}

/// no surface can be at this address.
const CURSOR_ID: u64 = 2;
const PROMPT_ID: u64 = 1;
const PICKER_ID: u64 = 0x1000;

/// the topmost rectangle if the cursor is on screen. `corner`: the place of the target's top-left on screen.
fn cursor(
    server: &mut Server,
    gpu: &Arc<Gpu>,
    size: (u32, u32),
    corner: (f64, f64),
    uploads: &mut Vec<Upload>,
) -> Option<Item> {
    let seat = server.seat.as_ref()?;
    let ((x, y), cursor) = (seat.position()?, seat.cursor);
    let (x, y) = (x - corner.0, y - corner.1);
    let at = |hot: (f64, f64)| Spot::plain((x - hot.0).round(), (y - hot.1).round());
    match cursor {
        Cursor::Hidden => None,
        Cursor::Shape(shape) => {
            let image = server.cursors.get(gpu, shape)?;
            uploads.extend(upload_fresh(&mut image.content));
            let id = CURSOR_ID + shape as u64;
            Item::new(id, &mut image.content, &at(image.hot), size)?.shared(0, size)
        }
        Cursor::Surface(surface, hot_x, hot_y) => {
            let s = unsafe { &mut *surface };
            uploads.extend(take_content(server, s, gpu));
            let stamp = s.changed_ns;
            let content = content::of_mut(s)?;
            uploads.extend(upload_fresh(content));
            let spot = at((hot_x as f64, hot_y as f64));
            Item::new(surface as u64, content, &spot, size)?.shared(stamp, size)
        }
    }
}

/// the cursor the card will overlay, see `cursor_image`.
#[derive(Debug, PartialEq)]
pub enum CursorImage {
    Hidden,
    /// the card cannot show it: it must be drawn into the frames.
    Unfit,
    /// the known image.
    Same {
        hot: (f64, f64),
    },
    New {
        key: (u64, u64),
        size: (u32, u32),
        hot: (f64, f64),
        /// premultiplied BGRA.
        data: Vec<u8>,
    },
}

/// the current cursor; `known` is the key of the last image received. it gives no work to the GPU.
pub fn cursor_image(
    server: &mut Server,
    gpu: &Arc<Gpu>,
    most: u32,
    known: (u64, u64),
) -> CursorImage {
    let Some(cursor) = server.seat.as_ref().map(|s| s.cursor) else {
        return CursorImage::Hidden;
    };
    let (content, key, hot) = match cursor {
        Cursor::Hidden => return CursorImage::Hidden,
        Cursor::Shape(shape) => {
            let version = server.cursors.version;
            let Some(image) = server.cursors.get(gpu, shape) else {
                return CursorImage::Unfit;
            };
            let key = (CURSOR_ID + shape as u64, version);
            (&mut image.content, key, image.hot)
        }
        Cursor::Surface(surface, x, y) => {
            let s = unsafe { &mut *surface };
            let skipped = take_content(server, s, gpu).is_some();
            let (stamp, view) = (s.changed_ns, View::of(s));
            let settled = s.waiting.is_null() && s.current.buffer.is_null();
            let Some(content) = content::of_mut(s) else {
                return CursorImage::Hidden; // has not drawn anything yet
            };
            if settled {
                content.view = view;
            }
            if let (true, Pixels::Copied(t)) = (skipped, &mut content.pixels) {
                t.skip_upload();
            }
            (content, (surface as u64, stamp), (x as f64, y as f64))
        }
    };
    let size = content.pixels.size();
    let whole = [0.0, 0.0, size.0 as f64, size.1 as f64];
    let plain = content.source() == whole && content.size() == (whole[2], whole[3]);
    let fits = plain && size.0.max(size.1) <= most && !content.pixels.is_opaque();
    let Pixels::Copied(t) = &mut content.pixels else {
        return CursorImage::Unfit;
    };
    if !fits {
        return CursorImage::Unfit;
    }
    if key == known {
        return CursorImage::Same { hot };
    }
    CursorImage::New {
        key,
        size,
        hot,
        data: t.staging().to_vec(),
    }
}

/// zeppelin's own question; above windows and layers.
fn prompt(
    server: &mut Server,
    gpu: &Arc<Gpu>,
    output: &Output,
    uploads: &mut Vec<Upload>,
) -> Option<Item> {
    if server.prompt.output != Some(output.id) {
        return None;
    }
    let (content, [x, y, ..]) = server.prompt.content(gpu, uploads)?;
    let (x, y) = (x as f64 - output.corner.0, y as f64 - output.corner.1);
    Item::new(PROMPT_ID, content, &Spot::plain(x, y), output.size)
}

/// debug overlay; on the top right of the active screen, below the bar.
fn debug_panel(
    server: &mut Server,
    gpu: &Arc<Gpu>,
    output: &Output,
    uploads: &mut Vec<Upload>,
) -> Option<Item> {
    const EDGE: f64 = 12.0;
    let shell = server.shell.as_ref().filter(|_| server.debug.is_open())?;
    if shell.debug_output() != Some(output.id) {
        return None;
    }
    let top = shell.free_top(output.id) as f64;
    server.refresh_debug();
    let content = server.debug_content(gpu, uploads)?;
    let x = (output.size.0 as f64 - content.size().0 - EDGE).max(0.0);
    Item::new(DEBUG_ID, content, &Spot::plain(x, top + EDGE), output.size)
}

/// explanation in the middle of the screen when the lock program has died.
fn lock_notice(
    server: &mut Server,
    gpu: &Arc<Gpu>,
    size: (u32, u32),
    uploads: &mut Vec<Upload>,
) -> Option<Item> {
    let content = server.lock.notice(gpu, uploads)?;
    let (w, h) = content.size();
    let at = |all: u32, own: f64| ((all as f64 - own) / 2.0).floor();
    let spot = Spot::plain(at(size.0, w), at(size.1, h));
    Item::new(NOTICE_ID, content, &spot, size)
}

/// sharing picker and its live small images.
fn picker(
    server: &mut Server,
    gpu: &Arc<Gpu>,
    output: &Output,
    uploads: &mut Vec<Upload>,
    items: &mut Vec<Item>,
) {
    if server.picker.output() != Some(output.id) {
        return;
    }
    let (scene, size) = (items.len(), output.size);
    let (left, top) = (output.corner.0 as i32, output.corner.1 as i32);
    let panel = server.picker.content(gpu, uploads);
    let Some((content, [x, y, ..])) = panel else {
        return;
    };
    let spot = Spot::plain((x - left) as f64, (y - top) as f64);
    items.extend(Item::new(PICKER_ID, content, &spot, size));
    let piece = |i: &Item| Piece {
        draw: i.draw,
        image: i.image,
        version: (i.shown.id, i.stamp),
    };
    for mut t in server.picker.thumbs() {
        t.rect = [t.rect[0] - left, t.rect[1] - top, t.rect[2], t.rect[3]];
        let (from, pieces) = match t.source {
            // the desktop below the panel.
            Source::Output(id) if id == output.id => {
                (size, items[..scene].iter().map(piece).collect())
            }
            Source::Output(id) => {
                let Some(other) = Output::of(server, id) else {
                    continue;
                };
                let mut all = Vec::new();
                let mut out = Sink {
                    spend: false,
                    uploads: &mut *uploads,
                    items: &mut all,
                };
                desktop(server, gpu, &other, &mut out);
                (other.size, all.iter().map(piece).collect())
            }
            Source::Window(n) => {
                let window = server.shell.as_ref().and_then(|s| s.numbered(n));
                let Some((w, from)) = window.and_then(|w| Some((w, window_size(w)?))) else {
                    continue;
                };
                (from, window_pieces(server, gpu, w, from, false, uploads))
            }
        };
        let [tx, ty, tw, th] = t.rect.map(|v| v as f32);
        let (fw, fh) = (from.0.max(1) as f32, from.1.max(1) as f32);
        let zoom = (tw / fw).min(th / fh);
        let (left, top) = (tx + (tw - fw * zoom) / 2.0, ty + (th - fh * zoom) / 2.0);
        let whole = Rect {
            x1: t.rect[0],
            y1: t.rect[1],
            x2: t.rect[0] + t.rect[2],
            y2: t.rect[1] + t.rect[3],
        };
        let versions = pieces.iter().map(|p| p.version).collect();
        let changed = server.picker.changed(t.index, versions);
        for (i, mut p) in pieces.into_iter().enumerate() {
            let [x, y, w, h] = p.draw.push.dst;
            p.draw.push.dst = [left + x * zoom, top + y * zoom, w * zoom, h * zoom];
            p.draw.push.target = [size.0 as f32, size.1 as f32];
            if p.draw.pipe == PIPE_TEXTURE {
                p.draw.pipe = PIPE_SMOOTH;
            }
            items.push(Item {
                shown: Shown {
                    id: PICKER_ID + 0x100 * (t.index as u64 + 1) + i as u64,
                    bounds: p.draw.bounds(),
                    dst: p.draw.push.dst,
                    src: p.draw.push.src,
                    color: p.draw.push.color,
                    cursor: false,
                    stamp: 0,
                },
                draw: p.draw,
                changed: if changed { whole } else { Rect::default() },
                opaque: false,
                image: p.image,
                stamp: 0,
            });
        }
    }
}

/// the image of the dragged item that follows the cursor.
fn drag_icon(
    server: &mut Server,
    gpu: &Arc<Gpu>,
    output: &Output,
    uploads: &mut Vec<Upload>,
) -> Option<Item> {
    let icon = server.drag.as_ref()?.icon?;
    let (x, y) = server.seat.as_ref()?.position()?;
    let s = unsafe { &mut *icon };
    uploads.extend(take_content(server, s, gpu));
    let stamp = s.changed_ns;
    let content = content::of_mut(s)?;
    uploads.extend(upload_fresh(content));
    let (x, y) = (x - output.corner.0, y - output.corner.1);
    let spot = Spot::plain(x.round(), y.round());
    Item::new(icon as u64, content, &spot, output.size)?.shared(stamp, output.size)
}

/// takes the surfaces' new content; textures are loaded.
fn refresh(server: &mut Server, gpu: &Arc<Gpu>, root: *mut Surface, uploads: &mut Vec<Upload>) {
    let locks = server.lock.output_of(root);
    let output = locks.or_else(|| server.shell.as_ref()?.output_of(root));
    for (s, ..) in tree::nodes(root) {
        let s = unsafe { &mut *s };
        uploads.extend(take_content(server, s, gpu));
        let settled = s.waiting.is_null() && s.current.buffer.is_null();
        let view = View::of(s);
        if let Some(content) = content::of_mut(s) {
            if settled {
                content.view = view; // can change without a new buffer
            }
            uploads.extend(upload_fresh(content));
            if let Some(output) = output {
                server.outputs.enter(s, output);
            }
        }
    }
}

/// where the draws are written.
struct Sink<'a> {
    /// otherwise the changed areas are not spent: the screen's own frame still sees them.
    spend: bool,
    uploads: &'a mut Vec<Upload>,
    items: &'a mut Vec<Item>,
}

/// takes the new content of all the surfaces of a window and adds the things to draw to `items`.
fn window(
    server: &mut Server,
    gpu: &Arc<Gpu>,
    root: *mut Surface,
    placed: &Placed,
    size: (u32, u32),
    out: &mut Sink,
) {
    refresh(server, gpu, root, out.uploads);
    let nodes = tree::nodes(root);
    if unsafe { (*(*root).client).state } != 0 {
        return;
    }
    let Some(content) = content::of(unsafe { &*root }) else {
        return;
    };
    let rect = match placed.rect {
        [_, _, 0.0, 0.0] => {
            let (_, [.., gw, gh]) = content.window();
            let (tw, th) = (size.0 as f64, size.1 as f64);
            [((tw - gw) / 2.0).floor(), ((th - gh) / 2.0).floor(), gw, gh]
        }
        rect => rect,
    };
    let (origin, clip) = match placed.what {
        What::Layer(_) | What::Lock(_) => ((placed.rect[0], placed.rect[1]), None),
        What::Popup(_) => {
            let (_, [gx, gy, ..]) = content.window();
            ((placed.rect[0] - gx, placed.rect[1] - gy), None)
        }
        _ => {
            let (origin, clip) = shell::tile(content, rect);
            (origin, Some(clip))
        }
    };
    for (s, x, y) in nodes {
        let spot = Spot {
            origin: (origin.0 + x, origin.1 + y),
            clip,
            ..animated(placed, rect)
        };
        let stamp = unsafe { (*s).changed_ns };
        if let Some(content) = content::of_mut(unsafe { &mut *s }) {
            let kept = content.damage;
            let item = Item::new(s as u64, content, &spot, size);
            out.items.extend(item.map(|i| Item { stamp, ..i }));
            if !out.spend {
                content.damage = kept;
            }
        }
    }
}

/// scale and transparency of the opening and closing.
fn animated(placed: &Placed, [x, y, w, h]: [f64; 4]) -> Spot {
    Spot {
        center: (x + w / 2.0, y + h / 2.0),
        zoom: placed.scale,
        alpha: placed.alpha,
        ..Spot::plain(x, y)
    }
}

/// everything to draw, bottom to top. without `Shell`, windows are centered at their own sizes.
fn placements(server: &mut Server, output: OutputId) -> Vec<Placed> {
    if server.shell.is_some() {
        return server.visible_on(output);
    }
    let window = |t: &crate::xdg::Toplevel| Placed {
        what: What::Window(t.surface),
        rect: [0.0; 4],
        alpha: 1.0,
        scale: 1.0,
    };
    server.toplevels().into_iter().map(window).collect()
}

/// the drawn screen.
struct Output {
    id: OutputId,
    /// top-left corner on the common plane.
    corner: (f64, f64),
    size: (u32, u32),
}

impl Output {
    fn of(server: &Server, id: OutputId) -> Option<Output> {
        let s = server.shell.as_ref()?.screen(id)?;
        Some(Output {
            id,
            corner: (s.at.0 as f64, s.at.1 as f64),
            size: (s.size().0 as u32, s.size().1 as u32),
        })
    }
}

/// where the moved window will enter: a translucent area in the theme's accent color, and its border.
fn landing(
    [x, y, w, h]: [f64; 4],
    accent: Option<crate::ui::Color>,
    size: (u32, u32),
) -> [Item; 5] {
    let [r, g, b, _] = accent
        .unwrap_or(crate::ui::Theme::DARK.a4)
        .map(|v| v as f32 / 255.0);
    let l = HINT_LINE;
    let part = |i, rect, alpha| solid(HINT_ID + i, rect, [r, g, b, alpha], size);
    [
        part(0, [x, y, w, h], HINT_FILL),
        part(1, [x, y, w, l], 1.0),
        part(2, [x, y + h - l, w, l], 1.0),
        part(3, [x, y + l, l, h - 2.0 * l], 1.0),
        part(4, [x + w - l, y + l, l, h - 2.0 * l], 1.0),
    ]
}

/// the screen's windows and layers.
fn desktop(server: &mut Server, gpu: &Arc<Gpu>, output: &Output, out: &mut Sink) {
    let size = output.size;
    for placed in placements(server, output.id) {
        match placed.what {
            // windows live for the whole turn: dead clients are collected after the frame.
            What::Window(s) | What::Popup(s) | What::Layer(s) | What::Lock(s) => {
                window(server, gpu, s, &placed, size, out);
            }
            What::Black(i) => out.items.push(Item {
                opaque: true,
                ..solid(BLACK_ID + i as u64, placed.rect, [0.0, 0.0, 0.0, 1.0], size)
            }),
            What::Fill(i, color) => {
                let [r, g, b, a] = color.map(|v| v as f32 / 255.0);
                let color = [r, g, b, a * placed.alpha as f32];
                out.items
                    .push(solid(FILL_ID + i as u64, placed.rect, color, size));
            }
            What::Label(label) => {
                let [x, y, w, h] = placed.rect;
                let content = server.label_content(gpu, label, (w, h), out.uploads);
                let id = LABEL_ID + out.items.len() as u64;
                let item = content.and_then(|c| Item::new(id, c, &Spot::plain(x, y), size));
                out.items.extend(item);
            }
            What::Hint => {
                let accent = server.shell.as_ref().and_then(|s| s.accent());
                out.items.extend(landing(placed.rect, accent, size));
            }
            What::Closing(i) => {
                let shell = server
                    .shell
                    .as_mut()
                    .expect("closing windows belong to a shell");
                let (parts, (cw, ch)) = shell.closing_parts(i);
                let [x, y, ..] = placed.rect;
                for p in parts {
                    let spot = Spot {
                        origin: (x + p.at.0, y + p.at.1),
                        clip: Some([x, y, cw, ch]),
                        ..animated(&placed, placed.rect)
                    };
                    out.items
                        .extend(Item::new(p.id, &mut p.content, &spot, size));
                }
            }
        }
    }
}

/// content the card can show directly, taking up the whole screen alone.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Direct {
    pub surface: *mut Surface,
    pub buffer: *mut Buffer,
    /// the part visible in the buffer.
    pub src: [f64; 4],
    /// its place on screen.
    pub dst: [i32; 4],
    /// the content version.
    pub stamp: u64,
}

/// if only one window's opaque dmabuf is visible on the screen, it; if anything is to be drawn on top,
/// `None`. takes the window's newest finished frame.
pub fn direct(server: &mut Server, gpu: &Arc<Gpu>, id: OutputId) -> Option<Direct> {
    let shell = server.shell.as_ref()?;
    let (w, h) = shell.screen(id)?.size();
    let whole = [0.0, 0.0, w as f64, h as f64];
    let seat = server.seat.as_ref();
    let at = seat.and_then(|s| s.position());
    let shown = seat.is_some_and(|s| s.cursor != Cursor::Hidden)
        && at.and_then(|(x, y)| shell.output_at(x, y)) == Some(id);
    let covered = server.lock.is_locked()
        || server.captures.is_active()
        || server.drag.as_ref().is_some_and(|d| d.icon.is_some())
        || server.prompt.output == Some(id)
        || server.picker.output() == Some(id)
        || server.debug.is_open() && shell.debug_output() == Some(id)
        || shell.map_output() == Some(id)
        || shown && !server.cursor_planes.contains(&id);
    if covered {
        return None;
    }
    let top = *shell.scene_of(id).last()?;
    let What::Window(root) = top.what else {
        return None; // notification, menu, animation
    };
    if (top.rect, top.alpha, top.scale) != (whole, 1.0, 1.0) {
        return None;
    }
    let mut uploads = Vec::new();
    refresh(server, gpu, root, &mut uploads);
    if !uploads.is_empty() {
        for (s, ..) in tree::nodes(root) {
            if let Some(Pixels::Copied(t)) =
                content::of_mut(unsafe { &mut *s }).map(|c| &mut c.pixels)
            {
                t.skip_upload();
            }
        }
    }
    if unsafe { (*(*root).client).state } != 0 {
        return None;
    }
    let (origin, _) = shell::tile(content::of(unsafe { &*root })?, whole);
    let nodes = tree::nodes(root);
    let drawn = nodes.iter().rev().find_map(|&(s, x, y)| {
        let s = unsafe { &*s };
        Some((s, content::of(s)?, (origin.0 + x, origin.1 + y)))
    });
    // the topmost piece must cover the whole screen.
    let (s, content, at) = drawn?;
    let (cw, ch) = content.size();
    let Pixels::Direct(buffer) = content.pixels else {
        return None;
    };
    let format = unsafe { (*buffer).format };
    let fits = [at.0, at.1, cw, ch] == whole
        && s.current.transform == 0
        && [DMA_XRGB, XBGR8888].contains(&format);
    fits.then_some(Direct {
        surface: ptr::from_ref(s).cast_mut(),
        buffer,
        src: content.source(),
        dst: [0, 0, w, h],
        stamp: s.changed_ns,
    })
}

/// the frame of a single-screen session, see `frame_on`.
pub fn frame(server: &mut Server, gpu: &Arc<Gpu>, size: (u32, u32)) -> Frame {
    let first = |s: &Shell| s.outputs().first().map(|s| s.id);
    let id = server.shell.as_deref().and_then(first).unwrap_or_default();
    let output = Output {
        id,
        corner: (0.0, 0.0),
        size,
    };
    frame_of(server, gpu, &output)
}

/// the next frame's uploads, draws and damage for the screen. `None` if the screen is gone.
///
/// the GPU must have finished the previous frame (whichever screen it was for): it is written to the
/// intermediate buffers, and dead textures are deleted.
pub fn frame_on(server: &mut Server, gpu: &Arc<Gpu>, id: OutputId) -> Option<Frame> {
    let output = Output::of(server, id)?;
    Some(frame_of(server, gpu, &output))
}

fn frame_of(server: &mut Server, gpu: &Arc<Gpu>, output: &Output) -> Frame {
    let size = output.size;
    if server.composed.is_empty() {
        server.empty_trash();
    }
    for surface in server.surfaces().to_vec() {
        let s = unsafe { &mut *surface };
        if s.mapped == 0 {
            server.with_shell(|shell, server| shell.forget(server, surface));
            content::clear(server, s); // a hidden window keeps no buffer
        }
    }
    let mut uploads = Vec::new();
    let mut items = Vec::new();
    let mut out = Sink {
        spend: true,
        uploads: &mut uploads,
        items: &mut items,
    };
    desktop(server, gpu, output, &mut out);
    if server.lock.is_locked() {
        items.extend(lock_notice(server, gpu, size, &mut uploads));
        server.lock.drawn(output.id);
    } else {
        items.extend(prompt(server, gpu, output, &mut uploads));
        picker(server, gpu, output, &mut uploads, &mut items);
        items.extend(drag_icon(server, gpu, output, &mut uploads));
        items.extend(debug_panel(server, gpu, output, &mut uploads));
    }
    let plane = server.cursor_planes.contains(&output.id);
    let mut pointer = match plane && !server.captures.is_active() {
        true => None,
        false => cursor(server, gpu, size, output.corner, &mut uploads),
    };
    if let Some(item) = &mut pointer {
        item.shown.cursor = true;
    }
    items.extend(pointer);
    // an opaque window on top that fully covers it is not drawn.
    let visible: Vec<_> = (0..items.len())
        .filter(|&i| {
            let below = &items[i].shown.bounds;
            !items[i + 1..]
                .iter()
                .any(|top| top.opaque && covers(&top.shown.bounds, below))
        })
        .collect();

    let known = server.scenes.iter().position(|s| s.0 == output.id);
    let old = known.map_or_else(Scene::default, |i| server.scenes.swap_remove(i).1);
    let items: Vec<_> = visible.into_iter().map(|i| &items[i]).collect();
    let damage = scene_damage(&old, size, &items, (!old.plane, !plane));
    let mine = items.iter().filter(|i| !(plane && i.shown.cursor));
    let draws: Vec<_> = mine.map(|i| i.draw).collect();
    let mut foreign = Vec::new();
    for image in items.iter().filter_map(|i| i.image) {
        if !foreign.contains(&image) {
            foreign.push(image);
        }
    }
    let shots = if server.captures.is_active() {
        let all: Vec<_> = items.iter().map(|i| (i.draw, i.image)).collect();
        let picture = Picture {
            draws: &all,
            damage: scene_damage(&old, size, &items, (true, true)),
            cursors: items.iter().filter(|i| i.shown.cursor).count(),
            damage_without_cursor: scene_damage(&old, size, &items, (false, false)),
        };
        server.plan_captures(output.id, gpu, &picture, &mut uploads)
    } else {
        Vec::new()
    };
    let scene = Scene {
        size,
        shown: items.iter().map(|i| i.shown).collect(),
        plane,
    };
    server.scenes.push((output.id, scene));
    Frame {
        uploads,
        foreign,
        draws,
        shots,
        damage,
    }
}

/// one window's draw: `draw`, the client image if any, and the content version.
pub(crate) struct Piece {
    pub draw: Draw,
    pub image: Option<vk::Image>,
    pub version: (u64, u64),
}

/// the window's size: the visible part, without the shadow. `None` if it has no content.
pub(crate) fn window_size(root: *mut Surface) -> Option<(u32, u32)> {
    let (_, [.., w, h]) = content::of(unsafe { &*root })?.window();
    Some((w.round() as u32, h.round() as u32))
}

/// the window, the menus over it and, if asked, the cursor; nothing else. drawn even if not on the screen.
pub(crate) fn window_pieces(
    server: &mut Server,
    gpu: &Arc<Gpu>,
    root: *mut Surface,
    size: (u32, u32),
    with_cursor: bool,
    uploads: &mut Vec<Upload>,
) -> Vec<Piece> {
    let popups = server.shell.as_ref().map_or(&[][..], |s| &s.popups);
    let mine = |p: &&*mut Surface| {
        let shown = unsafe { (***p).mapped } != 0;
        shown && popup::window_of(**p) == Some(root)
    };
    let mut roots = vec![(root, (0.0, 0.0))];
    roots.extend(
        popups
            .iter()
            .filter(mine)
            .map(|&p| (p, popup::offset_of(p))),
    );
    let clip = Some([0.0, 0.0, size.0 as f64, size.1 as f64]);
    let mut out = Vec::new();
    for (top, (left, up)) in roots {
        refresh(server, gpu, top, uploads);
        let Some(content) = content::of(unsafe { &*top }) else {
            continue;
        };
        let (_, [gx, gy, ..]) = content.window();
        for (s, x, y) in tree::nodes(top) {
            let s = unsafe { &*s };
            let spot = Spot {
                clip,
                ..Spot::plain((left - gx + x).round(), (up - gy + y).round())
            };
            if let Some(content) = content::of(s)
                && let Some(draw) = draw(content, &spot, size)
            {
                out.push(Piece {
                    draw,
                    image: content.pixels.imported().map(|i| i.image),
                    version: (ptr::from_ref(s) as u64, s.changed_ns),
                });
            }
        }
    }
    let hovered = server.seat.as_ref().and_then(|s| s.hovered());
    let over = hovered.and_then(|s| popup::window_of(tree::root_of(s))) == Some(root);
    let corner = server.shell.as_ref().and_then(|s| s.position_of(root));
    if let (true, true, Some((x, y)), Some(content)) =
        (with_cursor, over, corner, content::of(unsafe { &*root }))
    {
        let (_, [gx, gy, ..]) = content.window();
        if let Some(item) = cursor(server, gpu, size, (x + gx, y + gy), uploads) {
            out.push(Piece {
                draw: item.draw,
                image: item.image,
                version: (item.shown.id, 0),
            });
        }
    }
    out
}

/// area that may differ from the previous frame. `cursors`: should the cursor count in this frame and the last?
fn scene_damage(old: &Scene, size: (u32, u32), items: &[&Item], cursors: (bool, bool)) -> Rect {
    if old.size != size {
        return Rect {
            x1: 0,
            y1: 0,
            x2: size.0 as i32,
            y2: size.1 as i32,
        };
    }
    let counts = |s: &&Shown| cursors.1 || !s.cursor;
    let before = old.shown.iter().filter(|s| cursors.0 || !s.cursor);
    let before: Vec<_> = before.collect();
    let after: Vec<_> = items.iter().map(|i| &i.shown).filter(counts).collect();
    // every window added, removed, or changed in place or order, with its two places.
    let same = before.iter().zip(&after).take_while(|(a, b)| a == b);
    let common = same.count();
    let mut damage = Rect::default();
    for s in before[common..].iter().chain(&after[common..]) {
        grow(&mut damage, &s.bounds);
    }
    for item in items.iter().filter(|i| counts(&&i.shown)) {
        grow(&mut damage, &item.changed);
    }
    damage
}

fn covers(top: &Rect, below: &Rect) -> bool {
    top.x1 <= below.x1 && top.y1 <= below.y1 && top.x2 >= below.x2 && top.y2 >= below.y2
}

/// the counterpart in the target of a changed area of the content.
fn content_damage(content: &mut Content, spot: &Spot, draw: &Draw) -> Rect {
    let d = std::mem::take(&mut content.damage);
    if is_empty(&d) {
        return Rect::default();
    }
    let ([sx, sy, sw, sh], (cw, ch)) = (content.source(), content.size());
    // the size of one texture pixel on the surface.
    let (kx, ky) = ((cw / sw) as f32, (ch / sh) as f32);
    // scaling and the half resolution of the color plane also affect neighboring pixels.
    let zoom = spot.zoom as f32;
    let margin = if zoom != 1.0 {
        2 // the two target pixels beside it may also have read it
    } else if (kx, ky) != (1.0, 1.0) || draw.pipe == PIPE_YUV {
        1 + kx.max(ky).max(1.0).ceil() as i32
    } else {
        0
    };
    let (x, y) = (spot.origin.0 as f32, spot.origin.1 as f32);
    let (sx, sy) = (sx as f32, sy as f32);
    let (mx, my) = (spot.center.0 as f32, spot.center.1 as f32);
    let across = |v: i32| mx + (x + (v as f32 - sx) * kx - mx) * zoom;
    let down = |v: i32| my + (y + (v as f32 - sy) * ky - my) * zoom;
    let r = Rect {
        x1: across(d.x1).floor() as i32 - margin,
        y1: down(d.y1).floor() as i32 - margin,
        x2: across(d.x2).ceil() as i32 + margin,
        y2: down(d.y2).ceil() as i32 + margin,
    };
    let mut out = Rect::default();
    unsafe { zp_rect_intersect(&mut out, &r, &draw.bounds()) };
    out
}

/// a window unchanged for this long is idle for the desktop.
const BUSY_NS: u64 = 100_000_000;

/// may the surface start a new frame? focus belongs to its window.
fn may_draw(server: &Server, s: &Surface, desktop_busy: bool) -> bool {
    let load = WindowLoad {
        gpu_ms: s.gpu_ms,
        has_unfinished: content::has_unfinished(s),
    };
    let focus = server.seat.as_ref().and_then(|seat| seat.focus());
    let window = popup::window_of(tree::root_of(ptr::from_ref(s).cast_mut()));
    let focused = focus.is_some() && focus == window;
    server.pacing.allow(load, focused, desktop_busy)
}

/// did anything get drawn from its tree in the last frame?
fn was_drawn(server: &Server, root: *mut Surface) -> bool {
    let all = || server.scenes.iter().flat_map(|s| &s.1.shown);
    let drawn = |s: *mut Surface| all().any(|x| x.id == s as u64);
    tree::nodes(root).iter().any(|n| drawn(n.0))
}

/// on a single-screen session, the frame went out, see `frame_shown_on`.
pub fn frame_shown(server: &mut Server, time_ms: u32) {
    let first = |s: &Shell| s.outputs().first().map(|s| s.id);
    let id = server.shell.as_deref().and_then(first).unwrap_or_default();
    frame_shown_on(server, id, time_ms);
}

/// the screen's frame went out: the windows visible on it may draw their next content.
///
/// a heavy surface's permission can be postponed; `release_deferred` gives it.
pub fn frame_shown_on(server: &mut Server, output: OutputId, time_ms: u32) {
    let mut windows: Vec<_> = server.toplevels().iter().map(|t| t.surface).collect();
    let mut elsewhere = Vec::new();
    let map = server.shell.as_ref().and_then(|s| s.map_output());
    let map = map.filter(|_| !server.lock.is_locked());
    let served = server.with_shell(|shell, _| shell.map_serves(output, now_ns()));
    if let Some(shell) = &server.shell {
        // a hidden window must not draw for nothing; it continues when it becomes visible.
        let locked = server.lock.is_locked();
        let scene = if locked { Vec::new() } else { shell.scene() };
        let first = shell.outputs().first().is_some_and(|s| s.id == output);
        // a captured window stays live in another area too; its permission comes from the first screen.
        let watched = |w| {
            let mut all = server.captures.windows();
            first && !locked && all.any(|n| shell.numbered(n) == Some(w))
        };
        let seen = |w| scene.iter().any(|p| p.what == What::Window(w));
        windows.retain(|&w| seen(w) || watched(w));
        windows.extend(scene.iter().filter_map(|p| match p.what {
            What::Popup(s) => Some(s),
            // wallpaper behind an opaque window that fully covers it must not draw for nothing.
            What::Layer(s) if was_drawn(server, s) => Some(s),
            _ => None,
        }));
        let visible = |w: *mut Surface| {
            let is = |p: &Placed| match p.what {
                What::Window(s) | What::Popup(s) | What::Layer(s) => s == w,
                _ => false,
            };
            scene.iter().any(is)
        };
        // one not standing on its own screen takes the map's screen's and gets sparse permission.
        let plain: Vec<_> = match map {
            Some(_) => {
                let all = shell.outputs().iter();
                all.flat_map(|s| shell.plain_scene(s.id)).collect()
            }
            None => Vec::new(),
        };
        let only_mapped = |w| {
            let is = |p: &Placed| p.what == What::Window(w);
            map.is_some() && scene.iter().any(is) && !plain.iter().any(is)
        };
        let here = |w: &*mut Surface| match shell.output_of(*w).filter(|_| visible(*w)) {
            Some(_) if only_mapped(*w) => map == Some(output) && served == Some(true),
            Some(id) => id == output,
            None => first,
        };
        (windows, elsewhere) = windows.into_iter().partition(here);
        windows.extend(server.lock.surface_on(output).filter(|_| locked));
    }
    server.lock_shown(output);
    let seat = server.seat.as_ref();
    let pointer = seat.and_then(|s| s.position());
    let under = pointer.and_then(|(x, y)| server.shell.as_ref()?.output_at(x, y));
    if under.is_none_or(|id| id == output) {
        if let Some(Cursor::Surface(s, ..)) = seat.map(|s| s.cursor) {
            windows.push(s); // moving cursors
        }
        windows.extend(server.drag.as_ref().and_then(|d| d.icon));
    }
    let now = now_ns();
    let trees: Vec<Vec<_>> = (windows.iter())
        .chain(&elsewhere) // only to know if the desktop itself moves
        .map(|&w| tree::nodes(w).into_iter().map(|n| n.0).collect())
        .collect();
    server.debug.shown(output, &trees[..windows.len()]);
    let active: Vec<bool> = trees
        .iter()
        .map(|t| {
            t.iter()
                .any(|&s: &*mut Surface| now - unsafe { (*s).changed_ns } < BUSY_NS)
        })
        .collect();
    let moving = server.shell.as_ref().is_some_and(|s| s.is_animating());
    for (i, tree) in trees[..windows.len()].iter().enumerate() {
        let desktop_busy = moving || (0..trees.len()).any(|k| k != i && active[k]);
        for &surface in tree {
            let s = unsafe { &mut *surface };
            s.deferred = !may_draw(server, s, desktop_busy);
            if !s.deferred {
                unsafe { zp_surface_frame_done(surface, time_ms) };
            }
        }
    }
}

/// is a surface visible on screen waiting for the permission of the next frame?
pub fn is_awaited(server: &Server, output: OutputId) -> bool {
    let seat = server.seat.as_ref();
    let at = seat.and_then(|s| s.position());
    let under = at.and_then(|(x, y)| server.shell.as_ref()?.output_at(x, y));
    if let Some(Cursor::Surface(s, ..)) = seat.map(|s| s.cursor)
        && under.is_none_or(|id| id == output)
        && unsafe { (*s).current.n_frames } > 0
    {
        return true; // moving cursor
    }
    server.visible_on(output).iter().any(|p| match p.what {
        What::Window(s) | What::Popup(s) | What::Layer(s) | What::Lock(s) => {
            let nodes = tree::nodes(s);
            let waits = |s: &Surface| s.current.n_frames > 0 && !s.deferred;
            nodes.iter().any(|n| waits(unsafe { &*n.0 }))
        }
        _ => false,
    })
}

/// our frame came out of the GPU: windows whose work is done or that came into focus, deferred, may continue.
/// the outer screen's next signal is not awaited, otherwise the client would lose a frame for nothing.
pub fn release_deferred(server: &mut Server) {
    let time_ms = (now_ns() / 1_000_000) as u32;
    for surface in server.surfaces().to_vec() {
        let s = unsafe { &mut *surface };
        if s.deferred && may_draw(server, s, true) {
            s.deferred = false;
            unsafe { zp_surface_frame_done(surface, time_ms) };
        }
    }
}

/// makes the ready new content visible. SHM's damaged area is copied into the texture and
/// the buffer is released at once; a dmabuf is used in place.
fn take_content(server: &mut Server, s: &mut Surface, gpu: &Arc<Gpu>) -> Option<Upload> {
    // it stands in an unsent frame: if its content changes, that frame would read the memory already given back.
    let id = ptr::from_ref(s) as u64;
    let held = |(o, scene): &(OutputId, Scene)| {
        server.composed.contains(o) && scene.shown.iter().any(|x| x.id == id)
    };
    if server.scenes.iter().any(held) {
        return None;
    }
    if !content::advance(server, s) {
        return None;
    }
    let buffer = unsafe { s.current.buffer.as_ref() }?;
    let damage = std::mem::take(&mut s.current.damage);
    let view = View::of(s);
    let (w, h) = (buffer.width as u32, buffer.height as u32);
    let bounds = Rect {
        x1: 0,
        y1: 0,
        x2: w as i32,
        y2: h as i32,
    };
    // the commit also clips; the copy below is unchecked for bounds, so it is guaranteed here too.
    let mut area = Rect::default();
    unsafe { zp_rect_intersect(&mut area, &damage, &bounds) };
    let opaque = buffer.format == XRGB8888;
    let mut changed = Rect::default();
    let reusable = match content::take(s) {
        Some(Content {
            pixels: Pixels::Copied(t),
            damage,
            ..
        }) if (t.width, t.height, t.opaque) == (w, h, opaque) => {
            changed = damage;
            Some(t)
        }
        Some(old) => {
            content::discard(server, old);
            None
        }
        None => None,
    };
    let texture = match reusable {
        Some(t) => t,
        None => {
            area = bounds;
            match Texture::new(gpu, w, h, opaque) {
                Ok(t) => t,
                Err(e) => {
                    eprintln!("zeppelin: cannot allocate {w}x{h} texture: {e}");
                    return out_of_memory(s.client);
                }
            }
        }
    };
    content::put(
        s,
        Content {
            pixels: Pixels::Copied(texture),
            view,
            damage: Rect::default(),
        },
    );
    let content = unsafe { &mut *s.texture.cast::<Content>() };
    let Pixels::Copied(texture) = &mut content.pixels else {
        unreachable!("just stored a copied texture");
    };

    let empty = area.x1 >= area.x2 || area.y1 >= area.y2;
    if !empty {
        let (x, y) = (area.x1 as usize, area.y1 as usize);
        let (cols, rows) = (area.x2 as usize - x, area.y2 as usize - y);
        let (src_stride, dst_stride) = (buffer.stride as usize, w as usize * 4);
        let dst = &mut texture.staging()[y * dst_stride + x * 4..];
        // the buffer's bounds were checked in create_buffer.
        let copied = shm::read_guarded(buffer, || unsafe {
            let src = buffer.data.add(y * src_stride + x * 4);
            zp_copy_rows(
                dst.as_mut_ptr(),
                src,
                dst_stride,
                src_stride,
                cols * 4,
                rows,
            );
        });
        if copied.is_err() {
            shm::report_fault(buffer);
            return None;
        }
    }
    unsafe { zp_buffer_release(s.current.buffer) };
    s.current.buffer = ptr::null_mut();
    grow(&mut changed, &area);
    content.damage = changed;
    s.changed_ns = now_ns();
    (!empty).then(|| texture.upload(area))
}

fn out_of_memory(c: *mut Client) -> Option<Upload> {
    unsafe { zp_post_error(c, 1, NO_MEMORY, c"cannot allocate window texture".as_ptr()) };
    None
}

/// puts the content in place; `None` if none of it is visible.
fn draw(content: &Content, spot: &Spot, (width, height): (u32, u32)) -> Option<Draw> {
    let (view, mut pipe) = match (&content.pixels, content.pixels.imported()) {
        (Pixels::Copied(t), _) => (t.view, PIPE_TEXTURE),
        (_, Some(i)) => (i.view, if i.yuv { PIPE_YUV } else { PIPE_TEXTURE }),
        (_, None) => unreachable!("direct content always has an image"),
    };
    let ((cw, ch), (x, y)) = (content.size(), spot.origin);
    let [cx, cy, cl_w, cl_h] = spot.clip.unwrap_or([x, y, cw, ch]);
    let (left, top) = (x.max(cx), y.max(cy));
    let (vw, vh) = (
        (x + cw).min(cx + cl_w) - left,
        (y + ch).min(cy + cl_h) - top,
    );
    if vw <= 0.0 || vh <= 0.0 {
        return None;
    }
    let [sx, sy, sw, sh] = content.source();
    // the texture pixel falling on one logical pixel of the surface.
    let (kx, ky) = (sw / cw, sh / ch);
    let zoom = spot.zoom;
    let exact = zoom == 1.0 && (kx, ky, sx.fract(), sy.fract()) == (1.0, 1.0, 0.0, 0.0);
    if !exact && pipe == PIPE_TEXTURE {
        // one sample, reads less than two pixels.
        let shrinks = zoom < 0.8 && kx.max(ky) / zoom > 1.25;
        pipe = if shrinks { PIPE_SHRINK } else { PIPE_SMOOTH };
    }
    let (pw, ph) = content.pixels.size();
    let (pw, ph) = (pw as f64, ph as f64);
    let src = [
        (sx + (left - x) * kx) / pw,
        (sy + (top - y) * ky) / ph,
        vw * kx / pw,
        vh * ky / ph,
    ];
    let (mx, my) = spot.center;
    let dst = [
        mx + (left - mx) * zoom,
        my + (top - my) * zoom,
        vw * zoom,
        vh * zoom,
    ];
    Some(Draw {
        view,
        pipe,
        push: Push {
            dst: dst.map(|v| v as f32),
            src: src.map(|v| v as f32),
            color: [spot.alpha as f32; 4],
            target: [width as f32, height as f32],
            pad: [0.0; 2],
        },
    })
}
