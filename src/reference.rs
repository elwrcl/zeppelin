//! plain rust counterparts of the assembly functions. only used in tests.

use crate::abi::{
    FlipEvent, KmsArrays, KmsProp, LayerRules, NO_DST, NO_SRC, Positioner, Rect, SurfaceState,
};

fn is_empty(r: Rect) -> bool {
    r.x1 >= r.x2 || r.y1 >= r.y2
}

pub fn union(a: Rect, b: Rect) -> Rect {
    match (is_empty(a), is_empty(b)) {
        (true, true) => Rect::default(),
        (true, false) => b,
        (false, true) => a,
        (false, false) => Rect {
            x1: a.x1.min(b.x1),
            y1: a.y1.min(b.y1),
            x2: a.x2.max(b.x2),
            y2: a.y2.max(b.y2),
        },
    }
}

pub fn intersect(a: Rect, b: Rect) -> (u32, Rect) {
    let r = Rect {
        x1: a.x1.max(b.x1),
        y1: a.y1.max(b.y1),
        x2: a.x2.min(b.x2),
        y2: a.y2.min(b.y2),
    };
    if is_empty(r) {
        (0, Rect::default())
    } else {
        (1, r)
    }
}

pub fn copy_rows(
    dst: &mut [u8],
    src: &[u8],
    dst_stride: usize,
    src_stride: usize,
    row_bytes: usize,
    rows: usize,
) {
    for y in 0..rows {
        dst[y * dst_stride..][..row_bytes].copy_from_slice(&src[y * src_stride..][..row_bytes]);
    }
}

pub fn kms_arrays(all: &[KmsProp], out: &mut KmsArrays) -> u32 {
    let mut n = 0;
    for (i, p) in all.iter().enumerate() {
        (out.props[i], out.values[i]) = (p.prop, p.value);
        if i == 0 || all[i - 1].object != p.object {
            (out.objs[n], out.counts[n]) = (p.object, 0);
            n += 1;
        }
        out.counts[n - 1] += 1;
    }
    n as u32
}

pub fn kms_events(mut buf: &[u8], max: usize) -> Vec<FlipEvent> {
    let mut out = Vec::new();
    while buf.len() >= 8 {
        let word = |i: usize| u32::from_ne_bytes(buf[i * 4..][..4].try_into().unwrap());
        let len = word(1) as usize;
        if len < 8 || len > buf.len() {
            break;
        }
        if word(0) == 2 && len >= 32 {
            if out.len() == max {
                break;
            }
            out.push(FlipEvent {
                user: word(2) as u64 | (word(3) as u64) << 32,
                time_ns: word(4) as u64 * 1_000_000_000 + word(5) as u64 * 1000,
                sequence: word(6),
                crtc: word(7),
            });
        }
        buf = &buf[len..];
    }
    out
}

/// the comparable form of a resolved argument.
#[derive(Clone, Debug, PartialEq)]
pub enum Val {
    Int(i32),
    Uint(u32),
    Bytes(Vec<u8>),
    Null,
    Object(u32),
    NewId(u32),
    Fd(i32),
}

/// counterpart of `zp_wire_decode`; the error values are the same.
pub fn decode(
    sig: &str,
    body: &[u32],
    exists: impl Fn(u32) -> bool,
    fds: &[i32],
) -> Result<Vec<Val>, i32> {
    let bytes: Vec<u8> = body.iter().flat_map(|w| w.to_ne_bytes()).collect();
    let (mut at, mut fd) = (0usize, 0);
    let mut out = Vec::new();
    for t in sig.chars() {
        if t == 'h' {
            out.push(Val::Fd(*fds.get(fd).ok_or(2)?));
            fd += 1;
            continue;
        }
        let word = bytes.get(at..at + 4).ok_or(2)?;
        let word = u32::from_ne_bytes(word.try_into().unwrap());
        at += 4;
        out.push(match t {
            'i' | 'f' => Val::Int(word as i32),
            'u' => Val::Uint(word),
            'n' => Val::NewId(word),
            'O' if word == 0 => Val::Null,
            'o' | 'O' if exists(word) => Val::Object(word),
            'o' | 'O' => return Err(1),
            'S' | 'a' if word == 0 => Val::Null,
            's' if word == 0 => return Err(2),
            _ => {
                let data = bytes.get(at..at + word as usize).ok_or(2)?;
                if t != 'a' && data.last() != Some(&0) {
                    return Err(2);
                }
                at += (word as usize).next_multiple_of(4);
                Val::Bytes(data.to_vec())
            }
        });
    }
    if at == bytes.len() { Ok(out) } else { Err(2) }
}

/// the plain form of the layout rules; must give exactly the same result as `layout.s`.
pub mod layout {
    use crate::abi::*;

    #[derive(Clone, Debug, Default)]
    pub struct Model {
        pub columns: Vec<Column>,
        pub active: usize,
        pub offset: f64,
        pub prev: Option<f64>,
        pub restore: Option<f64>,
    }

    impl Model {
        pub fn width(&self, a: &Area, i: usize) -> f64 {
            let c = &self.columns[i];
            if c.mode == MODE_FULLSCREEN {
                return a.out_w;
            }
            let share = |p: f64| (a.w - a.gaps) * p - a.gaps;
            let mut w = match (c.mode, c.kind) {
                (MODE_MAXIMIZED, _) => share(1.0),
                (_, WIDTH_FIXED) => c.value,
                _ => share(c.value),
            };
            if c.max_w > 0.0 {
                w = w.min(c.max_w);
            }
            w.max(c.min_w).floor().max(1.0)
        }

        pub fn x(&self, a: &Area, i: usize) -> f64 {
            (0..i).map(|j| self.width(a, j) + a.gaps).sum()
        }

        fn view(&self, a: &Area) -> f64 {
            self.x(a, self.active) + self.offset
        }

        /// the least offset needed to show column `i` when the view is `view`.
        fn fit(&self, a: &Area, view: f64, i: usize) -> f64 {
            if self.columns[i].mode == MODE_FULLSCREEN {
                return 0.0;
            }
            let (x, w, v) = (self.x(a, i), self.width(a, i), view + a.x);
            let offset = if a.w <= w {
                0.0
            } else {
                let pad = ((a.w - w) / 2.0).min(a.gaps);
                let (left, right) = (x - pad, x + w + pad);
                if v <= left && right <= v + a.w {
                    v - x
                } else if (v - left).abs() <= (v + a.w - right).abs() {
                    -pad
                } else {
                    -(a.w - pad - w)
                }
            };
            offset - a.x
        }

        pub fn focus(&mut self, a: &Area, i: usize) {
            if i >= self.columns.len() || i == self.active {
                return;
            }
            self.offset = self.fit(a, self.view(a), i);
            self.active = i;
            self.prev = None;
            self.restore = None;
        }

        pub fn insert(&mut self, a: &Area, c: Column) -> i32 {
            if self.columns.len() == MAX_COLUMNS {
                return -1;
            }
            if self.columns.is_empty() {
                *self = Model {
                    columns: vec![c],
                    ..Default::default()
                };
                self.offset = self.fit(a, 0.0, 0);
                return 0;
            }
            let (i, old) = (self.active + 1, self.offset);
            self.columns.insert(i, c);
            self.focus(a, i);
            self.prev = Some(old);
            i as i32
        }

        pub fn remove(&mut self, a: &Area, i: usize) {
            if i >= self.columns.len() {
                return;
            }
            if i + 1 == self.active {
                self.prev = None;
            }
            if i == self.active {
                self.restore = None;
            }
            self.columns.remove(i);
            if self.columns.is_empty() {
                *self = Model::default();
            } else if i < self.active {
                self.active -= 1;
                self.prev = None;
            } else if i == self.active {
                if let (Some(prev), true) = (self.prev, i > 0) {
                    self.active = i - 1;
                    self.offset = prev;
                    self.offset = self.fit(a, self.view(a), i - 1);
                    self.prev = None;
                } else if i == self.columns.len() {
                    // no one is left on the right; the view stays in place, go to the one at the end.
                    self.focus(a, i - 1);
                }
            }
        }

        pub fn step(&mut self, a: &Area, to: usize) {
            let from = self.active;
            if to >= self.columns.len() || to == from {
                return;
            }
            let view = self.view(a);
            let c = self.columns.remove(from);
            self.columns.insert(to, c);
            self.offset = self.fit(a, view, to);
            self.active = to;
            self.prev = None;
            self.restore = None;
        }

        pub fn set_mode(&mut self, a: &Area, i: usize, mode: u32) {
            if i >= self.columns.len() || self.columns[i].mode == mode {
                return;
            }
            let was = self.columns[i].mode;
            self.columns[i].mode = mode;
            if i != self.active {
                return;
            }
            if mode == MODE_FULLSCREEN {
                self.restore = Some(self.offset);
            } else if was == MODE_FULLSCREEN
                && let Some(old) = self.restore.take()
            {
                self.offset = old;
            }
            self.refit(a);
        }

        pub fn refit(&mut self, a: &Area) {
            if !self.columns.is_empty() {
                self.offset = self.fit(a, self.view(a), self.active);
            }
        }

        pub fn scroll_needed(&self, a: &Area, i: usize) -> f64 {
            let view = self.view(a);
            (self.x(a, i) + self.fit(a, view, i) - view).abs()
        }

        pub fn rects(&self, a: &Area) -> Vec<[f64; 4]> {
            let view = if self.columns.is_empty() {
                0.0
            } else {
                self.view(a)
            };
            let rect = |i: usize| {
                let (x, w) = (self.x(a, i) - view, self.width(a, i));
                match self.columns[i].mode {
                    MODE_FULLSCREEN => [x, 0.0, w, a.out_h],
                    _ => [x, a.y + a.gaps, w, (a.h - 2.0 * a.gaps).floor().max(1.0)],
                }
            };
            (0..self.columns.len()).map(rect).collect()
        }
    }
}

/// counterpart of `zp_view_size`.
pub fn view_size(st: &SurfaceState, w: i32, h: i32) -> Result<[i32; 2], i32> {
    let (w, h) = if st.transform % 2 == 1 {
        (h, w)
    } else {
        (w, h)
    };
    let scale = st.scale as i128;
    if st.view_src != NO_SRC {
        let [x, y, sw, sh] = st.view_src.map(i128::from);
        if (x + sw) * scale > w as i128 * 256 || (y + sh) * scale > h as i128 * 256 {
            return Err(2);
        }
        if st.view_dst == NO_DST {
            return match (sw % 256, sh % 256) {
                (0, 0) => Ok([(sw / 256) as i32, (sh / 256) as i32]),
                _ => Err(1),
            };
        }
    }
    if st.view_dst != NO_DST {
        return Ok(st.view_dst);
    }
    Ok([w / st.scale, h / st.scale])
}

/// counterpart of `zp_popup_place`.
pub fn popup_place(p: &Positioner, bounds: Rect) -> [i32; 4] {
    // (x direction, y direction)
    const DIRS: [[i64; 2]; 9] = [
        [0, 0],
        [0, -1],
        [0, 1],
        [-1, 0],
        [1, 0],
        [-1, -1],
        [-1, 1],
        [1, -1],
        [1, 1],
    ];
    let edges = [(bounds.x1, bounds.x2), (bounds.y1, bounds.y2)];
    let mut out = [0; 4];
    for axis in 0..2 {
        let (lo, hi) = (edges[axis].0 as i64, edges[axis].1 as i64);
        let mut size = p.size[axis] as i64;
        let (start, len) = (p.anchor_rect[axis] as i64, p.anchor_rect[axis + 2] as i64);
        let at = |anchor: i64, gravity: i64| {
            let edge = [0, len / 2, len][(anchor + 1) as usize];
            let back = [size, size / 2, 0][(gravity + 1) as usize];
            start + p.offset[axis] as i64 + edge - back
        };
        let has = |bit: u32| p.adjust >> axis & bit != 0;
        let fits = |x: i64| x >= lo && x + size <= hi;
        let (a, g) = (
            DIRS[p.anchor as usize][axis],
            DIRS[p.gravity as usize][axis],
        );
        let mut x = at(a, g);
        if !fits(x) && has(4) && fits(at(-a, -g)) {
            x = at(-a, -g);
        }
        if !fits(x) && has(1) {
            x = x.min(hi - size).max(lo);
        }
        if !fits(x) && has(16) {
            let end = (x + size).min(hi);
            x = x.max(lo).min(hi - 1);
            size = (end - x).max(1);
        }
        out[axis] = x.clamp(-(1 << 30), 1 << 30) as i32;
        out[axis + 2] = size as i32;
    }
    out
}

/// counterpart of `zp_layer_place`: (place, remaining area).
pub fn layer_place(r: &LayerRules, (out_w, out_h): (i32, i32), work: Rect) -> ([i32; 4], Rect) {
    let [top, right, bottom, left] = r.margin.map(i64::from);
    let area = if r.zone < 0 {
        [0, 0, out_w as i64, out_h as i64]
    } else {
        [work.x1, work.y1, work.x2, work.y2].map(i64::from)
    };
    let on = |bit: u32| r.anchor & bit != 0;
    // (near edge, far edge, margins, area, requested size)
    let axes = [
        (on(4), on(8), left, right, area[0], area[2], r.size[0]),
        (on(1), on(2), top, bottom, area[1], area[3], r.size[1]),
    ];
    let mut rect = [0; 4];
    for (i, (near, far, m_near, m_far, lo, hi, size)) in axes.into_iter().enumerate() {
        let size = size as i64;
        let centered = |size: i64| lo + (hi - lo - size).div_euclid(2);
        let (at, size) = match (near, far, size) {
            (true, true, 0) => (lo + m_near, (hi - lo - m_near - m_far).max(1)),
            (true, true, s) => (centered(s), s),
            (true, false, s) => (lo + m_near, s.max(1)),
            (false, true, s) => (hi - m_far - s.max(1), s.max(1)),
            (false, false, s) => (centered(s.max(1)), s.max(1)),
        };
        rect[i] = at.clamp(-(1 << 30), 1 << 30) as i32;
        rect[i + 2] = size.min(1 << 30) as i32;
    }
    let mut work = work;
    if r.zone > 0 {
        let zone = r.zone as i64;
        let shrink = |from: i32, by: i64, limit: i32| {
            (from as i64 + by).clamp(
                (from as i64).min(limit as i64),
                (from as i64).max(limit as i64),
            ) as i32
        };
        match r.anchor {
            1 | 13 => work.y1 = shrink(work.y1, (zone + top).max(0), work.y2 - 1),
            2 | 14 => work.y2 = shrink(work.y2, -(zone + bottom).max(0), work.y1 + 1),
            4 | 7 => work.x1 = shrink(work.x1, (zone + left).max(0), work.x2 - 1),
            8 | 11 => work.x2 = shrink(work.x2, -(zone + right).max(0), work.x1 + 1),
            _ => {}
        }
    }
    (rect, work)
}
