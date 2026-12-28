//! when should a heavy client be given permission for a new frame?
//!
//! on gen7 all work runs in one queue in order. the more unfinished frames a client has in the queue,
//! the later our frame finishes. while something moves on the desktop, a heavy client is not given
//! permission to start a new frame before its previous one finishes.

/// frames that take longer than this are heavy.
const HEAVY_MS: f32 = 8.0;

/// a window's gpu load.
#[derive(Clone, Copy, Debug)]
pub struct WindowLoad {
    /// the smoothed time from commit to finishing on the gpu.
    pub gpu_ms: f32,
    /// a frame it sent has not finished yet.
    pub has_unfinished: bool,
}

/// when is a heavy window's permission postponed?
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Pacing {
    /// only when not focused: the focused heavy app runs at full speed.
    #[default]
    Auto,
    /// without looking at focus.
    On,
    Off,
}

impl Pacing {
    /// should the window's frame callback fire now?
    pub fn allow(self, w: WindowLoad, focused: bool, desktop_busy: bool) -> bool {
        let applies = match self {
            Pacing::Auto => !focused,
            Pacing::On => true,
            Pacing::Off => false,
        };
        !(applies && desktop_busy && w.has_unfinished && w.gpu_ms > HEAVY_MS)
    }
}

/// while screen frames are late, a capture takes at most 30 frames per second.
const CAPTURE_REST_NS: u64 = 1_000_000_000 / 30;

/// if the capture is postponed, the time left. `since_ns`: the time since the last one given.
pub fn capture_rest(since_ns: u64, late: bool) -> Option<u64> {
    let left = CAPTURE_REST_NS.saturating_sub(since_ns);
    Some(left).filter(|&l| late && l > 0)
}

/// adds a new measurement to the average.
pub fn smooth(old_ms: f32, new_ms: f32) -> f32 {
    old_ms * 0.8 + new_ms * 0.2
}

#[cfg(test)]
mod tests {
    use super::*;

    const HEAVY: WindowLoad = WindowLoad {
        gpu_ms: 30.0,
        has_unfinished: true,
    };

    #[test]
    fn only_a_heavy_unfinished_window_waits_and_only_when_busy() {
        let light = WindowLoad {
            gpu_ms: 2.0,
            ..HEAVY
        };
        let finished = WindowLoad {
            has_unfinished: false,
            ..HEAVY
        };
        for p in [Pacing::Auto, Pacing::On] {
            assert!(p.allow(light, false, true));
            assert!(p.allow(finished, false, true));
            assert!(p.allow(HEAVY, false, false), "desktop is empty");
            assert!(!p.allow(HEAVY, false, true));
        }
        assert!(Pacing::Off.allow(HEAVY, false, true));
    }

    #[test]
    fn only_auto_looks_at_focus() {
        assert!(Pacing::Auto.allow(HEAVY, true, true));
        assert!(!Pacing::On.allow(HEAVY, true, true));
    }
}
