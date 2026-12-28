//! animated values. time is the animation seconds given by `Clock`.

use crate::abi::Spring;
use crate::asm::*;

/// clock that applies the user's slowdown factor.
#[derive(Clone, Copy, Debug)]
pub struct Clock {
    real_ns: u64,
    now: f64,
    speed: f64,
}

impl Clock {
    pub fn new(real_ns: u64, slowdown: f64) -> Clock {
        let mut c = Clock {
            real_ns,
            now: 0.0,
            speed: 1.0,
        };
        c.set_slowdown(slowdown);
        c
    }

    /// 0 turns animations off: they all finish on the first frame.
    pub fn set_slowdown(&mut self, slowdown: f64) {
        self.speed = 1.0 / slowdown.max(1e-6);
    }

    /// advances the clock and returns the animation seconds. never goes back.
    pub fn advance(&mut self, real_ns: u64) -> f64 {
        self.now += real_ns.saturating_sub(self.real_ns) as f64 / 1e9 * self.speed;
        self.real_ns = self.real_ns.max(real_ns);
        self.now
    }
}

/// a value moving toward a spring target.
#[derive(Clone, Copy, Debug)]
pub struct Animated {
    spring: Spring,
    epsilon: f64,
}

impl Animated {
    pub fn new(value: f64, stiffness: f64, epsilon: f64) -> Animated {
        let omega = stiffness.sqrt();
        let spring = Spring {
            from: value,
            to: value,
            velocity: 0.0,
            omega,
            start: 0.0,
        };
        Animated { spring, epsilon }
    }

    fn sample(&self, now: f64) -> (f64, f64) {
        let (mut x, mut v) = (0.0, 0.0);
        unsafe { zp_springs_eval(&self.spring, 1, now, &mut x, &mut v) };
        (x, v)
    }

    pub fn is_done(&self, now: f64) -> bool {
        let (x, v) = self.sample(now);
        // the path left in critical damping is speed / ω.
        (x - self.spring.to).abs() + v.abs() / self.spring.omega < self.epsilon
    }

    pub fn value(&self, now: f64) -> f64 {
        if self.is_done(now) {
            self.spring.to
        } else {
            self.sample(now).0
        }
    }

    pub fn target(&self) -> f64 {
        self.spring.to
    }

    /// changes the target; position and speed stay continuous.
    pub fn retarget(&mut self, to: f64, now: f64) {
        if to != self.spring.to {
            let (from, velocity) = self.sample(now);
            self.spring = Spring {
                from,
                to,
                velocity,
                start: now,
                ..self.spring
            };
        }
    }

    /// passes without animation.
    pub fn jump(&mut self, to: f64) {
        self.spring = Spring {
            from: to,
            to,
            velocity: 0.0,
            ..self.spring
        };
    }

    /// moves the value and its target together: the coordinate origin changed.
    pub fn shift(&mut self, by: f64) {
        self.spring.from += by;
        self.spring.to += by;
    }
}

/// timed transition; `eased` goes from 0 to 1.
#[derive(Clone, Copy, Debug)]
pub struct Timed {
    start: f64,
    seconds: f64,
    curve: unsafe extern "C" fn(f64) -> f64,
}

impl Timed {
    pub fn ease_out_expo(now: f64, seconds: f64) -> Timed {
        Timed {
            start: now,
            seconds,
            curve: zp_ease_out_expo,
        }
    }

    pub fn ease_out_quad(now: f64, seconds: f64) -> Timed {
        Timed {
            start: now,
            seconds,
            curve: zp_ease_out_quad,
        }
    }

    fn progress(&self, now: f64) -> f64 {
        (now - self.start) / self.seconds
    }

    pub fn is_done(&self, now: f64) -> bool {
        self.progress(now) >= 1.0
    }

    pub fn eased(&self, now: f64) -> f64 {
        unsafe { (self.curve)(self.progress(now)) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    fn reference(s: &Spring, now: f64) -> (f64, f64) {
        let (t, d) = ((now - s.start).max(0.0), s.from - s.to);
        let (c, e) = (s.velocity + s.omega * d, (-s.omega * t).exp());
        (s.to + (d + c * t) * e, (s.velocity - s.omega * c * t) * e)
    }

    #[test]
    fn easing_curves() {
        for i in 0..=1000 {
            let p = i as f64 / 1000.0;
            let expo = if p == 1.0 {
                1.0
            } else {
                1.0 - 2f64.powf(-10.0 * p)
            };
            unsafe {
                assert!((zp_ease_out_expo(p) - expo).abs() < 1e-14, "{p}");
                assert!((zp_ease_out_quad(p) - p * (2.0 - p)).abs() < 1e-14, "{p}");
            }
        }
        for f in [zp_ease_out_expo, zp_ease_out_quad] {
            assert_eq!(
                unsafe { (f(-3.0), f(0.0), f(1.0), f(9.0)) },
                (0.0, 0.0, 1.0, 1.0)
            );
        }
    }

    #[test]
    fn very_old_springs_rest_at_the_target() {
        let s = Spring {
            from: 1000.0,
            to: 3.0,
            velocity: 9e3,
            omega: 28.0,
            start: 0.0,
        };
        let (mut x, mut v) = (0.0, 0.0);
        for now in [30.0, 1e4, 1e9] {
            unsafe { zp_springs_eval(&s, 1, now, &mut x, &mut v) };
            assert!((x - 3.0).abs() < 1e-12 && v.abs() < 1e-12, "{now}: {x} {v}");
        }
    }

    #[test]
    fn retarget_keeps_position_and_velocity() {
        let mut a = Animated::new(0.0, 800.0, 0.01);
        a.retarget(500.0, 1.0);
        let before = a.sample(1.05);
        assert!(before.0 > 50.0 && before.1 > 100.0);
        a.retarget(-200.0, 1.05);
        let after = a.sample(1.05);
        assert!((before.0 - after.0).abs() < 1e-9 && (before.1 - after.1).abs() < 1e-9);
        assert!(a.value(1.06) > before.0, "moves quickly, does not turn back at once");
    }

    #[test]
    fn done_snaps_to_target() {
        let mut a = Animated::new(0.0, 800.0, 0.01);
        assert!(a.is_done(0.0));
        a.retarget(1366.0, 0.0);
        assert!(!a.is_done(0.1));
        assert!(a.is_done(1.0));
        assert_eq!(a.value(1.0), 1366.0);
        a.shift(-66.0);
        assert_eq!((a.value(2.0), a.target()), (1300.0, 1300.0));
    }

    #[test]
    fn slowdown_scales_time() {
        let mut c = Clock::new(1_000, 0.8);
        assert!((c.advance(1_000 + 800_000_000) - 1.0).abs() < 1e-9);
        assert_eq!(c.advance(5), c.advance(6), "saat geri gitmez");
        let mut off = Clock::new(0, 0.0);
        let mut a = Animated::new(0.0, 800.0, 0.01);
        a.retarget(1.0, off.advance(0));
        assert!(a.is_done(off.advance(1_000_000)));
    }

    #[test]
    fn timed_runs_once() {
        let t = Timed::ease_out_quad(2.0, 0.15);
        assert_eq!(
            (t.eased(2.0), t.is_done(2.1), t.is_done(2.15 + 1e-9)),
            (0.0, false, true)
        );
        assert_eq!(t.eased(3.0), 1.0);
    }

    proptest! {
        #[test]
        fn springs_match_reference(
            raw in proptest::collection::vec(
                (-4e3..4e3f64, -4e3..4e3f64, -1e5..1e5f64, 1.0..60.0f64, 0.0..3.0f64), 0..9),
            now in 0.0..4.0f64,
        ) {
            let springs: Vec<Spring> = raw.iter()
                .map(|&(from, to, velocity, omega, start)| Spring { from, to, velocity, omega, start })
                .collect();
            let n = springs.len();
            let (mut x, mut v) = (vec![7.0; n + 1], vec![7.0; n + 1]);
            unsafe { zp_springs_eval(springs.as_ptr(), n, now, x.as_mut_ptr(), v.as_mut_ptr()) };
            for (i, s) in springs.iter().enumerate() {
                let (rx, rv) = reference(s, now);
                let size = s.from.abs() + s.to.abs() + s.velocity.abs() + 1.0;
                prop_assert!((x[i] - rx).abs() < 1e-12 * size, "x {} {}", x[i], rx);
                prop_assert!((v[i] - rv).abs() < 1e-11 * size * s.omega, "v {} {}", v[i], rv);
            }
            prop_assert_eq!((x[n], v[n]), (7.0, 7.0), "must not write outside the array");
        }
    }
}
