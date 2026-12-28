//! floating layer: dialogs and fixed-size windows, above the columns.

use crate::abi::{Column, Rect};
use crate::config::Anchored;

/// the least part that must stay on screen.
const KEEP: f64 = 32.0;

#[derive(Clone, Copy, Debug)]
pub struct FloatWindow {
    /// the same identifier as `Column::window`.
    pub window: u64,
    /// the top-left corner in the workspace.
    pub x: f64,
    pub y: f64,
    /// the size given by the user or a rule; if missing, or 0, the window chooses.
    pub size: Option<(f64, f64)>,
    /// the state and order it gets when it returns to the columns.
    pub column: Column,
    pub index: usize,
    /// the window focus returns to on close; 0 if none.
    pub parent: u64,
}

/// a workspace's floating windows, bottom to top.
#[derive(Default)]
pub struct Floating {
    pub windows: Vec<FloatWindow>,
    /// the focused floating window; `None` if focus is in the columns.
    pub active: Option<u64>,
}

impl Floating {
    pub fn get(&self, window: u64) -> Option<&FloatWindow> {
        self.windows.iter().find(|w| w.window == window)
    }

    pub fn get_mut(&mut self, window: u64) -> Option<&mut FloatWindow> {
        self.windows.iter_mut().find(|w| w.window == window)
    }

    /// puts it on top and focuses it.
    pub fn push(&mut self, w: FloatWindow) {
        self.active = Some(w.window);
        self.windows.push(w);
    }

    pub fn remove(&mut self, window: u64) -> Option<FloatWindow> {
        let at = self.windows.iter().position(|w| w.window == window)?;
        if self.active == Some(window) {
            self.active = None;
        }
        Some(self.windows.remove(at))
    }

    /// raises the given ones to the top without changing the order between them.
    pub fn raise(&mut self, windows: &[u64]) {
        self.windows.sort_by_key(|w| windows.contains(&w.window)); // stable sort
    }
}

/// the corner of a window centered in `over` (x, y, w, h). if it fits, all of it; if not, its top-left
/// stays in the free space (`free`).
pub fn centered(over: [f64; 4], (w, h): (f64, f64), free: Rect) -> (f64, f64) {
    let [ox, oy, ow, oh] = over;
    let place =
        |at: f64, size: f64, lo: i32, hi: i32| at.min(hi as f64 - size).max(lo as f64).round();
    (
        place(ox + (ow - w) / 2.0, w, free.x1, free.x2),
        place(oy + (oh - h) / 2.0, h, free.y1, free.y2),
    )
}

/// a place given relative to the edge or the middle of the free space (`free`).
pub fn anchored(at: Anchored, (w, h): (f64, f64), free: Rect) -> (f64, f64) {
    let place = |to: i8, by: f64, size: f64, lo: i32, hi: i32| {
        let (lo, hi) = (lo as f64, hi as f64 - size);
        match to {
            -1 => lo + by,
            1 => hi - by,
            _ => ((lo + hi) / 2.0 + by).round(),
        }
    };
    let x = place(at.to.0, at.x, w, free.x1, free.x2);
    let y = place(at.to.1, at.y, h, free.y1, free.y2);
    keep(x, y, (w, h), free)
}

/// a window that is moved or shrunk stays catchable.
pub fn keep(x: f64, y: f64, (w, _): (f64, f64), free: Rect) -> (f64, f64) {
    let (lo, hi) = (free.x1 as f64, free.x2 as f64);
    let left = lo + (KEEP - w).min(0.0);
    let (top, bottom) = (free.y1 as f64, free.y2 as f64);
    (x.min(hi - KEEP).max(left), y.min(bottom - KEEP).max(top))
}
