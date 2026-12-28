//! resistance at the edge between screens: a slowly moving cursor doesn't leave for the other screen; pushing hard enough crosses it.

/// if not pushed for this long, the accumulated push is forgotten.
const FORGET_US: u64 = 300_000;
/// once crossed, the edge does not resist again until the cursor moves this far away.
const LEAVE: f64 = 8.0;

#[derive(Clone, Copy, PartialEq)]
struct Edge {
    /// 0: crosses horizontally, 1: vertically.
    axis: usize,
    /// the last pixel the cursor stood on inside the screen.
    stop: f64,
}

pub struct Barrier {
    /// push needed to cross the edge, in pixels; 0: no resistance.
    threshold: f64,
    /// the edge the cursor is against.
    held: Option<Edge>,
    pushed: f64,
    pushed_us: u64,
    /// the edge that was just crossed.
    open: Option<Edge>,
}

impl Barrier {
    pub fn new(threshold: f64) -> Barrier {
        Barrier {
            threshold,
            held: None,
            pushed: 0.0,
            pushed_us: 0,
            open: None,
        }
    }

    /// where the cursor from `from` goes when pushed by `by`. without resistance it can
    /// also fall outside the screens.
    pub fn step(
        &mut self,
        screens: impl Iterator<Item = [i32; 4]> + Clone,
        from: (f64, f64),
        by: (f64, f64),
        time_us: u64,
    ) -> (f64, f64) {
        let target = (from.0 + by.0, from.1 + by.1);
        let (from, by, to) = ([from.0, from.1], [by.0, by.1], [target.0, target.1]);
        // the cursor may have been moved another way too: its place is checked on every step.
        self.open = self.open.filter(|e| (from[e.axis] - e.stop).abs() <= LEAVE);
        self.held = self.held.filter(|e| from[e.axis] == e.stop);
        if self.threshold <= 0.0 {
            return target;
        }
        let find = |p: [f64; 2]| {
            let inside = |r: &[f64; 4]| (0..2).all(|a| p[a] >= r[a] && p[a] < r[a] + r[a + 2]);
            screens.clone().map(|r| r.map(f64::from)).find(inside)
        };
        let Some(own) = find(from) else {
            return target;
        };
        let last = |r: &[f64; 4], a: usize| r[a] + r[a + 2] - 1.0;
        let stop = [0, 1].map(|a| to[a].clamp(own[a], last(&own, a)));
        let over = [0, 1].map(|a| to[a] - stop[a]);
        if over == [0.0; 2] {
            return target;
        }
        // the fraction of the last pixel is also push, otherwise many small steps would not count.
        let past = [0, 1].map(|a| match over[a] > 0.0 {
            true => to[a].max(own[a] + own[a + 2]),
            false => to[a],
        });
        let next = find(to).filter(|r| *r != own).or_else(|| find(past));
        let Some(next) = next else {
            return target;
        };
        let apart = |a: usize| next[a] > last(&own, a) || last(&next, a) < own[a];
        let axis = match (apart(0), apart(1)) {
            (true, true) if over[1].abs() > over[0].abs() => 1,
            (true, _) => 0,
            _ => 1,
        };
        let edge = Edge {
            axis,
            stop: stop[axis],
        };
        let open = self.open.is_some_and(|e| e.axis == axis);
        if open || by[axis].abs() > self.threshold {
            if find(to) == Some(next) {
                self.open = Some(edge);
            }
            return target;
        }
        if self.held != Some(edge) || time_us.saturating_sub(self.pushed_us) > FORGET_US {
            self.pushed = 0.0;
        }
        self.held = Some(edge);
        self.pushed_us = time_us;
        self.pushed += over[axis].abs();
        let excess = self.pushed - self.threshold;
        if excess <= 0.0 {
            return (stop[0], stop[1]);
        }
        (self.held, self.open) = (None, Some(edge));
        let mut at = to;
        at[axis] = edge.stop + excess.copysign(over[axis]);
        let at = [0, 1].map(|a| at[a].clamp(next[a], last(&next, a)));
        (at[0], at[1])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// two screens side by side; the second is shorter.
    const SCREENS: [[i32; 4]; 2] = [[0, 0, 1000, 600], [1000, 0, 800, 400]];

    struct Mouse {
        barrier: Barrier,
        at: (f64, f64),
        now: u64,
    }

    fn mouse(x: f64, y: f64) -> Mouse {
        Mouse {
            barrier: Barrier::new(50.0),
            at: (x, y),
            now: 1_000_000,
        }
    }

    impl Mouse {
        fn push(&mut self, dx: f64, dy: f64) -> (f64, f64) {
            self.now += 8_000;
            let screens = SCREENS.iter().copied();
            self.at = self.barrier.step(screens, self.at, (dx, dy), self.now);
            self.at
        }
    }

    #[test]
    fn slow_push_is_held_then_passes_with_the_excess() {
        let mut m = mouse(990.0, 100.0);
        assert_eq!(m.push(19.0, 0.0), (999.0, 100.0), "10 piksel itti");
        assert_eq!(m.push(20.0, 0.0), (999.0, 100.0));
        assert_eq!(m.push(20.0, 0.0), (999.0, 100.0), "stops exactly at the threshold");
        assert_eq!(m.push(5.0, 0.0), (1004.0, 100.0));
        // going back is free when at the edge.
        assert_eq!(m.push(-7.0, 0.0), (997.0, 100.0));
        assert_eq!(m.push(7.0, 0.0), (1004.0, 100.0));
        // once away from the edge it resists again, from the other direction too.
        m.push(30.0, 0.0);
        assert_eq!(m.push(-40.0, 0.0), (1000.0, 100.0));
        assert_eq!(m.push(-45.0, 0.0), (999.0, 100.0));
    }

    #[test]
    fn tiny_steps_all_count() {
        let mut m = mouse(999.0, 100.0);
        for _ in 0..200 {
            assert_eq!(m.push(0.25, 0.0), (999.0, 100.0));
        }
        assert!(m.push(0.25, 0.0).0 >= 1000.0);
    }

    #[test]
    fn moving_away_or_waiting_starts_over() {
        let mut m = mouse(999.0, 100.0);
        m.push(40.0, 0.0);
        m.push(-1.0, 0.0);
        assert_eq!(m.push(41.0, 0.0), (999.0, 100.0), "moved away");
        m.now += 400_000;
        assert_eq!(m.push(40.0, 0.0), (999.0, 100.0), "bekledi");
        m.now += 200_000;
        assert_eq!(m.push(20.0, 0.0), (1009.0, 100.0));
    }

    #[test]
    fn fast_move_passes_whole() {
        assert_eq!(mouse(990.0, 100.0).push(51.0, 3.0), (1041.0, 103.0));
        assert_eq!(mouse(1010.0, 100.0).push(-60.0, 0.0), (950.0, 100.0));
    }

    #[test]
    fn sliding_along_the_edge_is_free() {
        let mut m = mouse(999.0, 100.0);
        m.push(30.0, 0.0);
        assert_eq!(m.push(1.0, 80.0), (999.0, 180.0));
        assert_eq!(m.push(0.0, -30.0), (999.0, 150.0));
        assert_eq!(m.push(20.0, 0.0), (1000.0, 150.0), "the push was not forgotten");
    }

    #[test]
    fn edge_without_a_neighbour_is_left_alone() {
        assert_eq!(mouse(5.0, 100.0).push(-20.0, 0.0), (-15.0, 100.0));
        assert_eq!(mouse(999.0, 500.0).push(20.0, 0.0), (1019.0, 500.0));
        assert_eq!(mouse(500.0, 300.0).push(20.0, 10.0), (520.0, 310.0));
    }

    #[test]
    fn zero_turns_it_off() {
        let mut m = mouse(999.0, 100.0);
        m.barrier = Barrier::new(0.0);
        assert_eq!(m.push(2.0, 0.0), (1001.0, 100.0));
    }

    /// upper screen is wider: pushing right at the corner doesn't count as pushing up.
    #[test]
    fn only_the_crossing_direction_counts() {
        let screens = [[-277, -1080, 1920, 1080], [0, 0, 1366, 768]];
        let (mut b, mut at) = (Barrier::new(50.0), (1365.0, 0.0));
        for i in 0..10 {
            at = b.step(screens.iter().copied(), at, (30.0, -1.0), i * 8_000);
            assert_eq!(at, (1365.0, 0.0));
        }
        at = b.step(screens.iter().copied(), at, (0.0, -45.0), 80_000);
        assert_eq!(at, (1365.0, -5.0));
    }
}
