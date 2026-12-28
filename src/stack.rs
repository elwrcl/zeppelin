//! windows stacked on top of each other in one column. the column itself is in the `Workspace`, and
//! `Column::window` is always the column's active window; here only the insides of columns with more than
//! one window are kept.

/// the least height a window can shrink to when resizing.
const LEAST: f64 = 50.0;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Tile {
    pub window: u64,
    /// its share of the height; a ratio of the total.
    pub weight: f64,
}

/// top to bottom; each has at least two windows.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Stacks(Vec<Vec<Tile>>);

impl Stacks {
    pub fn of(&self, window: u64) -> Option<&[Tile]> {
        let mine = |s: &&Vec<Tile>| s.iter().any(|t| t.window == window);
        self.0.iter().find(mine).map(Vec::as_slice)
    }

    fn of_mut(&mut self, window: u64) -> Option<&mut Vec<Tile>> {
        let mine = |s: &&mut Vec<Tile>| s.iter().any(|t| t.window == window);
        self.0.iter_mut().find(mine)
    }

    /// the column's windows, top to bottom; for a lone one, itself.
    pub fn mates(&self, window: u64) -> Vec<Tile> {
        let alone = Tile {
            window,
            weight: 1.0,
        };
        self.of(window).map_or(vec![alone], <[_]>::to_vec)
    }

    /// the window's order in the column, from the top.
    pub fn row(&self, window: u64) -> usize {
        let all = self.of(window).unwrap_or_default();
        all.iter()
            .position(|t| t.window == window)
            .unwrap_or_default()
    }

    /// puts `window` in `mate`'s column at order `at`; it takes an average share.
    pub fn join(&mut self, mate: u64, window: u64, at: usize) {
        if self.of(mate).is_none() {
            self.0.push(self.mates(mate));
        }
        let all = self.of_mut(mate).expect("just made");
        let weight = all.iter().map(|t| t.weight).sum::<f64>() / all.len() as f64;
        all.insert(at.min(all.len()), Tile { window, weight });
    }

    /// the window leaves the column; returns its neighbor that becomes active. `None` if it was alone.
    pub fn leave(&mut self, window: u64) -> Option<u64> {
        let all = self.of_mut(window)?;
        let at = all.iter().position(|t| t.window == window)?;
        all.remove(at);
        let next = all[at.min(all.len() - 1)].window;
        self.0.retain(|s| s.len() > 1);
        Some(next)
    }

    /// the neighbor above (below, if `down`).
    pub fn neighbour(&self, window: u64, down: bool) -> Option<u64> {
        let (all, at) = (self.of(window)?, self.row(window));
        let to = if down { at + 1 } else { at.checked_sub(1)? };
        all.get(to).map(|t| t.window)
    }

    /// swaps places with the neighbor; the share goes with it.
    pub fn shift(&mut self, window: u64, down: bool) {
        let at = self.row(window);
        let to = if down {
            Some(at + 1)
        } else {
            at.checked_sub(1)
        };
        if let (Some(all), Some(to)) = (self.of_mut(window), to)
            && to < all.len()
        {
            all.swap(at, to);
        }
    }

    /// grows the window's bottom (or top) edge by `by` pixels; the neighbor shrinks by as much.
    /// `total`: the height left for the windows.
    pub fn resize(&mut self, window: u64, bottom: bool, by: f64, total: f64) {
        let Some(mate) = self.neighbour(window, bottom) else {
            return;
        };
        let (at, other) = (self.row(window), self.row(mate));
        let all = self.of_mut(window).expect("it has a neighbour");
        let sum: f64 = all.iter().map(|t| t.weight).sum();
        for t in all.iter_mut() {
            t.weight *= total / sum; // the share is now in pixels
        }
        let least = (LEAST - all[at].weight).min(0.0);
        let most = (all[other].weight - LEAST).max(0.0);
        let by = by.clamp(least, most);
        all[at].weight += by;
        all[other].weight -= by;
    }

    /// the column's place is split among its windows: window, place. `gaps` stay between them.
    pub fn split(&self, window: u64, rect: [f64; 4], gaps: f64) -> Vec<(u64, [f64; 4])> {
        let (all, [x, y, w, h]) = (self.mates(window), rect);
        let room = room(all.len(), h, gaps);
        let sum: f64 = all.iter().map(|t| t.weight).sum();
        let (mut out, mut used) = (Vec::new(), 0.0);
        for (i, t) in all.iter().enumerate() {
            // the edges are rounded, not the heights: the last one sits exactly at the bottom.
            let top = (room * used / sum).round();
            used += t.weight;
            let bottom = (room * used / sum).round();
            let at = y + top + gaps * i as f64;
            out.push((t.window, [x, at, w, (bottom - top).max(1.0)]));
        }
        out
    }
}

/// height left for `n` windows.
pub fn room(n: usize, h: f64, gaps: f64) -> f64 {
    (h - gaps * (n - 1) as f64).max(n as f64)
}

#[cfg(test)]
mod tests {
    use super::*;

    const RECT: [f64; 4] = [10.0, 34.0, 600.0, 734.0];

    fn windows(s: &Stacks, of: u64) -> Vec<u64> {
        s.mates(of).iter().map(|t| t.window).collect()
    }

    #[test]
    fn single_window_keeps_the_whole_column() {
        let s = Stacks::default();
        assert_eq!(s.split(7, RECT, 5.0), [(7, RECT)]);
        assert_eq!((s.row(7), s.neighbour(7, true)), (0, None));
    }

    #[test]
    fn tiles_share_the_height() {
        let mut s = Stacks::default();
        s.join(1, 2, 1);
        s.join(2, 3, 1);
        assert_eq!(windows(&s, 1), [1, 3, 2]);
        let all = s.split(1, RECT, 5.0);
        let last = all[2].1;
        assert_eq!(last[1] + last[3], 768.0, "dibe oturur");
        assert!(
            all.windows(2)
                .all(|p| p[1].1[1] - (p[0].1[1] + p[0].1[3]) == 5.0)
        );
        assert!(all.iter().all(|t| (t.1[3] - 724.0 / 3.0).abs() < 1.0));
    }

    #[test]
    fn leaving_picks_a_neighbour_and_dissolves_pairs() {
        let mut s = Stacks::default();
        s.join(1, 2, 1);
        s.join(1, 3, 2);
        assert_eq!(s.leave(2), Some(3), "the one below takes its place");
        assert_eq!(s.leave(3), Some(1), "if it's the last, the one above");
        assert_eq!((s.leave(1), s), (None, Stacks::default()));
    }

    #[test]
    fn moving_swaps_and_stops_at_the_ends() {
        let mut s = Stacks::default();
        s.join(1, 2, 1);
        s.shift(1, true);
        assert_eq!(windows(&s, 1), [2, 1]);
        s.shift(1, true);
        s.shift(2, false);
        assert_eq!(windows(&s, 1), [2, 1]);
        s.shift(9, true); // not in the stack
    }

    #[test]
    fn resizing_takes_from_the_neighbour() {
        let mut s = Stacks::default();
        s.join(1, 2, 1);
        let total = room(2, RECT[3], 4.0);
        let heights = |s: &Stacks| {
            s.split(1, RECT, 4.0)
                .iter()
                .map(|t| t.1[3])
                .collect::<Vec<_>>()
        };
        assert_eq!(heights(&s), [365.0, 365.0]);
        s.resize(1, true, 100.0, total);
        assert_eq!(heights(&s), [465.0, 265.0]);
        s.resize(2, false, 1000.0, total);
        assert_eq!(heights(&s), [50.0, 680.0]);
        s.resize(1, true, -30.0, total);
        assert_eq!(heights(&s), [50.0, 680.0], "does not shrink further");
        s.resize(1, false, 50.0, total); // nobody above it
        assert_eq!(heights(&s), [50.0, 680.0]);
        // when the screen shrinks, the ratios stay.
        let half = s.split(1, [0.0, 0.0, 100.0, 369.0], 4.0);
        assert_eq!(half[0].1[3], 25.0);
    }
}
