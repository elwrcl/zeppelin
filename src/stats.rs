//! frame times: collects them, and writes their percentiles at set intervals.

/// the moments of one frame (`CLOCK_MONOTONIC`, nanoseconds).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct FrameTimes {
    pub start_ns: u64,
    pub submitted_ns: u64,
    pub done_ns: u64,
}

/// `CLOCK_MONOTONIC`, nanosaniye.
pub fn now_ns() -> u64 {
    let mut t = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut t) };
    t.tv_sec as u64 * 1_000_000_000 + t.tv_nsec as u64
}

pub struct Stats {
    budget_ns: u64,
    frames: Vec<FrameTimes>,
}

impl Stats {
    /// a frame that takes longer than `budget_ns` counts as missed.
    pub fn new(budget_ns: u64) -> Stats {
        Stats {
            budget_ns,
            frames: Vec::new(),
        }
    }

    pub fn add(&mut self, t: FrameTimes) {
        self.frames.push(t);
    }

    /// summary of the frames since the last report; `None` if there were no frames.
    pub fn report(&mut self) -> Option<String> {
        let frames = std::mem::take(&mut self.frames);
        if frames.is_empty() {
            return None;
        }
        let sorted = |end: fn(&FrameTimes) -> u64| {
            let mut v: Vec<u64> = frames.iter().map(|f| end(f) - f.start_ns).collect();
            v.sort_unstable();
            v
        };
        let done = sorted(|f| f.done_ns);
        let submit = sorted(|f| f.submitted_ns);
        // percentile p: at least p% of the frames don't exceed this time.
        let ms = |v: &[u64], p: usize| v[(v.len() - 1) * p / 100] as f64 / 1e6;
        Some(format!(
            "frames {} | done ms p50 {:.1} p95 {:.1} max {:.1} | submit ms p50 {:.1} | missed {}",
            frames.len(),
            ms(&done, 50),
            ms(&done, 95),
            ms(&done, 100),
            ms(&submit, 50),
            done.iter().filter(|&&d| d > self.budget_ns).count(),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn report_has_percentiles_and_missed() {
        let mut s = Stats::new(16_666_667);
        for i in 1..=100u64 {
            s.add(FrameTimes {
                start_ns: 0,
                submitted_ns: 1_000_000,
                done_ns: i * 1_000_000,
            });
        }
        assert_eq!(
            s.report().unwrap(),
            "frames 100 | done ms p50 50.0 p95 95.0 max 100.0 | submit ms p50 1.0 | missed 84"
        );
        assert_eq!(s.report(), None);
    }
}
