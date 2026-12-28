//! the state of scrolling columns. the rules are in `layout.s`; this is the safe side.

use crate::abi::*;
use crate::asm::*;
use crate::config::Width;

impl Default for Workspace {
    fn default() -> Workspace {
        Workspace {
            columns: [Column::default(); MAX_COLUMNS],
            offset: 0.0,
            prev_offset: 0.0,
            restore_offset: 0.0,
            n: 0,
            active: 0,
            has_prev: 0,
            has_restore: 0,
        }
    }
}

impl Column {
    pub fn new(window: u64, width: Width) -> Column {
        let (kind, value) = match width {
            Width::Proportion(p) => (WIDTH_PROPORTION, p),
            Width::Fixed(w) => (WIDTH_FIXED, w),
        };
        Column {
            window,
            value,
            kind,
            ..Default::default()
        }
    }
}

impl Workspace {
    pub fn columns(&self) -> &[Column] {
        &self.columns[..self.n as usize]
    }

    pub fn active(&self) -> Option<&Column> {
        self.columns().get(self.active as usize)
    }

    pub fn position(&self, window: u64) -> Option<usize> {
        self.columns().iter().position(|c| c.window == window)
    }

    /// puts it right of the active column and activates it. if there is no room, or the window is already
    /// here, `false`: a window in two columns would stay in one of them when it closes.
    pub fn insert(&mut self, area: &Area, column: Column) -> bool {
        self.position(column.window).is_none() && unsafe { zp_ws_insert(self, area, &column) >= 0 }
    }

    /// like `insert`, but focus and view stay in place. the first window in an empty area is still active.
    pub fn insert_quietly(&mut self, area: &Area, column: Column) -> bool {
        let old = *self;
        let inserted = self.insert(area, column);
        if inserted && old.n > 0 {
            // the new column is to the right of the active one: the ones on the left didn't move.
            *self = Workspace {
                columns: self.columns,
                n: self.n,
                ..old
            };
        }
        inserted
    }

    pub fn remove(&mut self, area: &Area, index: usize) {
        unsafe { zp_ws_remove(self, area, index as u32) }
    }

    pub fn focus(&mut self, area: &Area, index: usize) {
        unsafe { zp_ws_focus(self, area, index as u32) }
    }

    /// moves the active column to position `to`.
    pub fn move_active(&mut self, area: &Area, to: usize) {
        unsafe { zp_ws_move(self, area, to as u32) }
    }

    pub fn set_mode(&mut self, area: &Area, index: usize, mode: u32) {
        unsafe { zp_ws_set_mode(self, area, index as u32, mode) }
    }

    /// sizes or widths changed: keep the active column visible.
    pub fn refit(&mut self, area: &Area) {
        unsafe { zp_ws_refit(self, area) }
    }

    /// how far does focusing `index` scroll the view?
    pub fn scroll_needed(&self, area: &Area, index: usize) -> f64 {
        if index < self.n as usize {
            unsafe { zp_ws_scroll_needed(self, area, index as u32) }
        } else {
            0.0
        }
    }

    /// each column's target x, y, w, h on screen.
    pub fn rects(&self, area: &Area) -> Vec<[f64; 4]> {
        let mut out = vec![[0.0; 4]; self.n as usize];
        unsafe { zp_ws_rects(self, area, out.as_mut_ptr()) };
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::reference::layout::Model;
    use proptest::prelude::*;

    /// 1366x768, `gaps 5`, struts -5.
    const AREA: Area = Area {
        x: -5.0,
        y: -5.0,
        w: 1376.0,
        h: 778.0,
        gaps: 5.0,
        out_w: 1366.0,
        out_h: 768.0,
    };

    fn col(id: u64, p: f64) -> Column {
        Column::new(id, Width::Proportion(p))
    }

    fn with(widths: &[f64]) -> Workspace {
        let mut w = Workspace::default();
        for (i, p) in widths.iter().enumerate() {
            assert!(w.insert(&AREA, col(i as u64 + 1, *p)));
        }
        w
    }

    #[test]
    fn full_width_fills_the_screen() {
        assert_eq!(with(&[1.0]).rects(&AREA), [[0.0, 0.0, 1366.0, 768.0]]);
    }

    #[test]
    fn opening_scrolls_only_as_far_as_needed() {
        let w = with(&[1.0, 1.0]);
        assert_eq!(w.rects(&AREA)[1], [0.0, 0.0, 1366.0, 768.0]);
        assert_eq!(w.rects(&AREA)[0][0], -1371.0);
        // two halves fit: 680.5 rounds down, the view doesn't move.
        let w = with(&[0.5, 0.5]);
        let r = w.rects(&AREA);
        assert_eq!((r[0], r[1][0]), ([0.0, 0.0, 680.0, 768.0], 685.0));
    }

    #[test]
    fn closing_returns_to_the_opener() {
        let mut w = with(&[0.5, 0.5, 0.5]);
        w.focus(&AREA, 0);
        let before = w.rects(&AREA);
        w.insert(&AREA, col(9, 1.0));
        assert_eq!(w.active().unwrap().window, 9);
        w.remove(&AREA, 1);
        assert_eq!((w.active, w.rects(&AREA)), (0, before));
        // if focus changed in between, the one on the right takes its place.
        w.insert(&AREA, col(9, 1.0));
        w.focus(&AREA, 0);
        w.focus(&AREA, 1);
        w.remove(&AREA, 1);
        assert_eq!(w.active().unwrap().window, 2);
    }

    #[test]
    fn closing_on_the_left_keeps_the_active_window_still() {
        let mut w = with(&[0.5, 0.5, 0.5]);
        let x = w.rects(&AREA)[2][0];
        w.remove(&AREA, 0);
        assert_eq!((w.active, w.rects(&AREA)[1][0]), (1, x));
    }

    #[test]
    fn fullscreen_covers_and_returns() {
        let mut w = with(&[0.5, 0.5, 0.5]);
        let before = w.rects(&AREA);
        w.set_mode(&AREA, 2, MODE_FULLSCREEN);
        assert_eq!(w.rects(&AREA)[2], [0.0, 0.0, 1366.0, 768.0]);
        w.set_mode(&AREA, 2, MODE_NORMAL);
        assert_eq!(w.rects(&AREA), before);
        w.set_mode(&AREA, 2, MODE_MAXIMIZED);
        assert_eq!(w.rects(&AREA)[2][2], 1366.0);
        w.set_mode(&AREA, 2, MODE_NORMAL);
        assert_eq!(w.rects(&AREA)[2][2], 680.0);
    }

    #[test]
    fn sixty_fifth_window_is_refused() {
        let mut w = with(&[0.1; 64]);
        assert!(!w.insert(&AREA, col(99, 0.1)));
        assert_eq!((w.n, w.active), (64, 63));
    }

    #[test]
    fn out_of_range_indices_change_nothing() {
        let mut w = with(&[0.5, 0.5]);
        let before = w.rects(&AREA);
        w.focus(&AREA, 2);
        w.remove(&AREA, 2);
        w.move_active(&AREA, usize::MAX >> 32);
        w.set_mode(&AREA, 7, MODE_FULLSCREEN);
        assert_eq!((w.rects(&AREA), w.active, w.n), (before, 1, 2));
        let mut empty = Workspace::default();
        empty.remove(&AREA, 0);
        empty.refit(&AREA);
        assert_eq!(empty.rects(&AREA).len(), 0);
    }

    #[derive(Clone, Debug)]
    enum Op {
        Insert(Column),
        Remove(usize),
        Focus(usize),
        Move(usize),
        Mode(usize, u32),
        Resize(Area),
    }

    fn any_op() -> impl Strategy<Value = Op> {
        let column = (0.05..1.6f64, 1.0..3000.0f64, 0..2u32, 0..900i32, 0..900i32).prop_map(
            |(p, px, kind, min, max)| Column {
                window: 1,
                value: if kind == WIDTH_FIXED { px } else { p },
                min_w: min as f64 * (min % 3 == 0) as i32 as f64,
                max_w: max as f64 * (max % 3 == 0) as i32 as f64,
                kind,
                mode: MODE_NORMAL,
            },
        );
        let area = (0..40i32, -9..40i32, -9..40i32, 300..2000i32, 200..1200i32).prop_map(
            |(gaps, sx, sy, w, h)| Area {
                x: sx as f64,
                y: sy as f64,
                w: (w - 2 * sx) as f64,
                h: (h - 2 * sy) as f64,
                gaps: gaps as f64 / 2.0,
                out_w: w as f64,
                out_h: h as f64,
            },
        );
        prop_oneof![
            4 => column.prop_map(Op::Insert),
            2 => (0..8usize).prop_map(Op::Remove),
            3 => (0..8usize).prop_map(Op::Focus),
            2 => (0..8usize).prop_map(Op::Move),
            2 => (0..8usize, 0..3u32).prop_map(|(i, m)| Op::Mode(i, m)),
            1 => area.prop_map(Op::Resize),
        ]
    }

    proptest! {
        #[test]
        fn random_actions_match_reference(ops in proptest::collection::vec(any_op(), 0..120)) {
            let (mut w, mut m, mut a) = (Workspace::default(), Model::default(), AREA);
            for (id, op) in ops.into_iter().enumerate() {
                match op.clone() {
                    Op::Insert(c) => {
                        let c = Column { window: id as u64, ..c };
                        prop_assert_eq!(w.insert(&a, c), m.insert(&a, c) >= 0);
                    }
                    Op::Remove(i) => { w.remove(&a, i); m.remove(&a, i); }
                    Op::Focus(i) => { w.focus(&a, i); m.focus(&a, i); }
                    Op::Move(i) => { w.move_active(&a, i); m.step(&a, i); }
                    Op::Mode(i, k) => { w.set_mode(&a, i, k); m.set_mode(&a, i, k); }
                    Op::Resize(new) => { a = new; w.refit(&a); m.refit(&a); }
                }
                prop_assert_eq!(w.columns(), &m.columns[..], "{:?}", op);
                prop_assert_eq!(w.active as usize, m.active, "{:?}", op);
                prop_assert_eq!(w.has_prev != 0, m.prev.is_some(), "{:?}", op);
                prop_assert_eq!(w.has_restore != 0, m.restore.is_some(), "{:?}", op);
                for (got, want) in w.rects(&a).iter().zip(m.rects(&a)) {
                    for k in 0..4 {
                        prop_assert!((got[k] - want[k]).abs() < 1e-9, "{:?}: {:?} {:?}", op, got, want);
                    }
                }
                for i in 0..m.columns.len() {
                    prop_assert!((w.scroll_needed(&a, i) - m.scroll_needed(&a, i)).abs() < 1e-9);
                }
                // an opened or resized active column is fully visible if it fits.
                // (a column that takes the place of a closed window is not scrolled; niri does the same.)
                if matches!(op, Op::Insert(_) | Op::Resize(_))
                    && let Some(r) = w.rects(&a).get(w.active as usize)
                    && w.active().unwrap().mode != MODE_FULLSCREEN
                    && r[2] <= a.w
                {
                    prop_assert!(r[0] >= a.x - 1e-9 && r[0] + r[2] <= a.x + a.w + 1e-9, "{:?}", r);
                }
            }
        }
    }
}
