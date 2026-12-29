//! Time helpers: easing curves, tweens, timers and a fixed-step loop.
//!
//! ```ignore
//! // A fixed 30 Hz simulation drawn at the display rate, interpolated.
//! for _ in self.step.ticks(ctx.dt) { self.world.tick(1.0 / 30.0); }
//! let a = self.step.alpha();          // 0..1 between the last two ticks
//!
//! // A panel sliding in over 0.4 s.
//! self.slide = Tween::new(-300.0, 0.0, 0.4, Ease::OutBack);
//! let x = self.slide.update(ctx.dt);
//!
//! // Something every 2 seconds.
//! if self.spawn.tick(ctx.dt) { self.spawn_enemy(); }
//! ```

/// Easing curves: Godot's transition types in, out and in-out (Robert Penner's set).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Ease {
    #[default]
    Linear,
    InSine,
    OutSine,
    InOutSine,
    InQuad,
    OutQuad,
    InOutQuad,
    InCubic,
    OutCubic,
    InOutCubic,
    InQuart,
    OutQuart,
    InOutQuart,
    InQuint,
    OutQuint,
    InOutQuint,
    InExpo,
    OutExpo,
    InOutExpo,
    InCirc,
    OutCirc,
    InOutCirc,
    InBack,
    OutBack,
    InOutBack,
    InElastic,
    OutElastic,
    InOutElastic,
    InBounce,
    OutBounce,
    InOutBounce,
    /// 0 then 1 at the end (a switch).
    Step,
    /// Hermite smoothstep.
    Smooth,
}

fn out_bounce(t: f32) -> f32 {
    const N: f32 = 7.5625;
    const D: f32 = 2.75;
    if t < 1.0 / D {
        N * t * t
    } else if t < 2.0 / D {
        let t = t - 1.5 / D;
        N * t * t + 0.75
    } else if t < 2.5 / D {
        let t = t - 2.25 / D;
        N * t * t + 0.9375
    } else {
        let t = t - 2.625 / D;
        N * t * t + 0.984375
    }
}

impl Ease {
    /// The curve at `t` (clamped to 0..1). 0 maps to 0 and 1 to 1; back and elastic overshoot.
    pub fn at(self, t: f32) -> f32 {
        use std::f32::consts::PI;
        let t = t.clamp(0.0, 1.0);
        let io = |f: fn(f32) -> f32| if t < 0.5 { f(t * 2.0) * 0.5 } else { 1.0 - f((1.0 - t) * 2.0) * 0.5 };
        let pow_in = |p: i32| t.powi(p);
        let pow_out = |p: i32| 1.0 - (1.0 - t).powi(p);
        const C1: f32 = 1.70158;
        const C3: f32 = C1 + 1.0;
        match self {
            Ease::Linear => t,
            Ease::InSine => 1.0 - (t * PI / 2.0).cos(),
            Ease::OutSine => (t * PI / 2.0).sin(),
            Ease::InOutSine => -((PI * t).cos() - 1.0) / 2.0,
            Ease::InQuad => pow_in(2),
            Ease::OutQuad => pow_out(2),
            Ease::InOutQuad => io(|x| x * x),
            Ease::InCubic => pow_in(3),
            Ease::OutCubic => pow_out(3),
            Ease::InOutCubic => io(|x| x * x * x),
            Ease::InQuart => pow_in(4),
            Ease::OutQuart => pow_out(4),
            Ease::InOutQuart => io(|x| x.powi(4)),
            Ease::InQuint => pow_in(5),
            Ease::OutQuint => pow_out(5),
            Ease::InOutQuint => io(|x| x.powi(5)),
            Ease::InExpo => if t == 0.0 { 0.0 } else { 2f32.powf(10.0 * t - 10.0) },
            Ease::OutExpo => if t == 1.0 { 1.0 } else { 1.0 - 2f32.powf(-10.0 * t) },
            Ease::InOutExpo => io(|x| if x == 0.0 { 0.0 } else { 2f32.powf(10.0 * x - 10.0) }),
            Ease::InCirc => 1.0 - (1.0 - t * t).max(0.0).sqrt(),
            Ease::OutCirc => (1.0 - (t - 1.0).powi(2)).max(0.0).sqrt(),
            Ease::InOutCirc => io(|x| 1.0 - (1.0 - x * x).max(0.0).sqrt()),
            Ease::InBack => C3 * t * t * t - C1 * t * t,
            Ease::OutBack => 1.0 + C3 * (t - 1.0).powi(3) + C1 * (t - 1.0).powi(2),
            Ease::InOutBack => io(|x| C3 * x * x * x - C1 * x * x),
            Ease::InElastic => elastic_in(t),
            Ease::OutElastic => 1.0 - elastic_in(1.0 - t),
            Ease::InOutElastic => io(elastic_in),
            Ease::InBounce => 1.0 - out_bounce(1.0 - t),
            Ease::OutBounce => out_bounce(t),
            Ease::InOutBounce => io(|x| 1.0 - out_bounce(1.0 - x)),
            Ease::Step => if t >= 1.0 { 1.0 } else { 0.0 },
            Ease::Smooth => t * t * (3.0 - 2.0 * t),
        }
    }
}

fn elastic_in(t: f32) -> f32 {
    if t == 0.0 || t == 1.0 {
        return t;
    }
    let c4 = std::f32::consts::TAU / 3.0;
    -(2f32.powf(10.0 * t - 10.0)) * ((t * 10.0 - 10.75) * c4).sin()
}

/// Something a tween can move: numbers, vectors, colours.
pub trait Lerp: Copy {
    fn lerp(a: Self, b: Self, t: f32) -> Self;
}

impl Lerp for f32 {
    fn lerp(a: f32, b: f32, t: f32) -> f32 {
        a + (b - a) * t
    }
}

impl Lerp for crate::input::V2 {
    fn lerp(a: Self, b: Self, t: f32) -> Self {
        a + (b - a) * t
    }
}

impl Lerp for [f32; 4] {
    fn lerp(a: Self, b: Self, t: f32) -> Self {
        std::array::from_fn(|i| a[i] + (b[i] - a[i]) * t)
    }
}

impl Lerp for crate::sprite::Rgba {
    fn lerp(a: Self, b: Self, t: f32) -> Self {
        crate::sprite::Rgba(std::array::from_fn(|i| (a.0[i] as f32 + (b.0[i] as f32 - a.0[i] as f32) * t).round().clamp(0.0, 255.0) as u8))
    }
}

/// How a tween repeats once it reaches the end.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Repeat {
    #[default]
    Once,
    Loop,
    /// Back and forth.
    PingPong,
}

/// A value moving from `from` to `to` over `secs` along an easing curve, after an
/// optional delay.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Tween<T: Lerp> {
    pub from: T,
    pub to: T,
    pub secs: f32,
    pub ease: Ease,
    pub delay: f32,
    pub repeat: Repeat,
    t: f32,
}

impl<T: Lerp> Tween<T> {
    pub fn new(from: T, to: T, secs: f32, ease: Ease) -> Tween<T> {
        Tween { from, to, secs: secs.max(1e-6), ease, delay: 0.0, repeat: Repeat::Once, t: 0.0 }
    }

    pub fn delay(mut self, secs: f32) -> Self {
        self.delay = secs.max(0.0);
        self
    }

    pub fn repeat(mut self, r: Repeat) -> Self {
        self.repeat = r;
        self
    }

    /// Advance by `dt` and return the value.
    pub fn update(&mut self, dt: f32) -> T {
        self.t += dt.max(0.0);
        self.value()
    }

    /// Progress 0..1 along the curve's input (after the delay).
    pub fn progress(&self) -> f32 {
        let t = ((self.t - self.delay) / self.secs).max(0.0);
        match self.repeat {
            Repeat::Once => t.min(1.0),
            Repeat::Loop => t.fract(),
            Repeat::PingPong => {
                let p = t % 2.0;
                if p > 1.0 { 2.0 - p } else { p }
            }
        }
    }

    pub fn value(&self) -> T {
        T::lerp(self.from, self.to, self.ease.at(self.progress()))
    }

    /// Reached the end (never, when repeating).
    pub fn done(&self) -> bool {
        self.repeat == Repeat::Once && self.t >= self.delay + self.secs
    }

    pub fn restart(&mut self) {
        self.t = 0.0;
    }

    /// Start again toward `to` from the current value (retarget a moving tween smoothly).
    pub fn retarget(&mut self, to: T) {
        self.from = self.value();
        self.to = to;
        self.t = self.delay;
    }
}

/// Fires every `secs` (a repeating timer) or once.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Timer {
    pub secs: f32,
    pub repeating: bool,
    left: f32,
    fired: bool,
}

impl Timer {
    pub fn every(secs: f32) -> Timer {
        Timer { secs: secs.max(1e-6), repeating: true, left: secs.max(1e-6), fired: false }
    }

    pub fn once(secs: f32) -> Timer {
        Timer { repeating: false, ..Timer::every(secs) }
    }

    /// Advance; true on each frame the timer fires. A repeating timer fires at most once a
    /// frame and keeps the remainder, so it doesn't drift; see `ticks` to count misses.
    pub fn tick(&mut self, dt: f32) -> bool {
        self.ticks(dt) > 0
    }

    /// Advance; how many times it fired during `dt`.
    pub fn ticks(&mut self, dt: f32) -> u32 {
        if !self.repeating && self.fired {
            return 0;
        }
        self.left -= dt.max(0.0);
        let mut n = 0;
        if self.repeating && self.left < -64.0 * self.secs {
            // A long time at once (progress made while the game was closed): one by one would
            // take forever, or never end where `left` is too big to change by `secs`.
            let (secs, over) = (self.secs.max(1e-6) as f64, -self.left as f64);
            n = (over / secs).floor().min(u32::MAX as f64 - 1.0) as u32;
            self.left = -(over % secs) as f32;
        }
        while self.left <= 0.0 {
            n += 1;
            if !self.repeating {
                self.fired = true;
                self.left = 0.0;
                break;
            }
            self.left += self.secs.max(1e-6);
        }
        n
    }

    /// Seconds until it next fires.
    pub fn remaining(&self) -> f32 {
        self.left.max(0.0)
    }

    /// 0 just after firing, 1 when about to fire.
    pub fn fraction(&self) -> f32 {
        1.0 - self.left.max(0.0) / self.secs
    }

    pub fn reset(&mut self) {
        self.left = self.secs;
        self.fired = false;
    }

    pub fn done(&self) -> bool {
        !self.repeating && self.fired
    }
}

/// A cooldown: `ready` after `secs` since the last `trigger`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Cooldown {
    pub secs: f32,
    left: f32,
}

impl Cooldown {
    pub fn new(secs: f32) -> Cooldown {
        Cooldown { secs, left: 0.0 }
    }
    pub fn update(&mut self, dt: f32) {
        self.left = (self.left - dt).max(0.0);
    }
    pub fn ready(&self) -> bool {
        self.left <= 0.0
    }
    /// Use it if ready; true when it was.
    pub fn trigger(&mut self) -> bool {
        if self.ready() {
            self.left = self.secs;
            true
        } else {
            false
        }
    }
    /// 0 when ready, 1 right after triggering.
    pub fn fraction(&self) -> f32 {
        if self.secs <= 0.0 { 0.0 } else { self.left / self.secs }
    }
}

/// A fixed-step simulation clock: run `ticks(dt)` simulation steps per frame, then draw
/// interpolated by `alpha()`. Deterministic and independent of the display rate.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FixedStep {
    pub step: f32,
    /// At most this many steps a frame (after a long pause the simulation slows down
    /// instead of freezing the game to catch up).
    pub max_steps: u32,
    acc: f32,
    /// Steps run so far.
    pub count: u64,
}

impl FixedStep {
    /// `hz` steps per second.
    pub fn new(hz: f32) -> FixedStep {
        FixedStep { step: 1.0 / hz.max(1e-3), max_steps: 8, acc: 0.0, count: 0 }
    }

    /// How many steps to run for a frame of `dt` seconds.
    pub fn ticks(&mut self, dt: f32) -> std::ops::Range<u32> {
        self.acc += dt.max(0.0);
        let mut n = (self.acc / self.step) as u32;
        if n > self.max_steps {
            n = self.max_steps;
            self.acc = 0.0;
        } else {
            self.acc -= n as f32 * self.step;
        }
        self.count += n as u64;
        0..n
    }

    /// How far between the last step and the next one the frame is (0..1), for drawing
    /// `lerp(previous, current, alpha)`.
    pub fn alpha(&self) -> f32 {
        (self.acc / self.step).clamp(0.0, 1.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn eases_start_and_end_in_place() {
        use Ease::*;
        for e in [Linear, InSine, OutSine, InOutSine, InQuad, OutQuad, InOutQuad, InCubic, OutCubic, InOutCubic, InQuart, OutQuart, InOutQuart, InQuint, OutQuint, InOutQuint, InExpo, OutExpo, InOutExpo, InCirc, OutCirc, InOutCirc, InBack, OutBack, InOutBack, InElastic, OutElastic, InOutElastic, InBounce, OutBounce, InOutBounce, Smooth] {
            assert!(e.at(0.0).abs() < 1e-3, "{e:?} at 0 = {}", e.at(0.0));
            assert!((e.at(1.0) - 1.0).abs() < 1e-3, "{e:?} at 1 = {}", e.at(1.0));
            assert!(e.at(0.5).is_finite());
        }
        assert!(OutBack.at(0.8) > 1.0, "overshoot");
        assert_eq!(InOutQuad.at(0.5), 0.5);
        assert_eq!(Step.at(0.99), 0.0);
    }

    #[test]
    fn tweens_delay_repeat_and_retarget() {
        let mut t = Tween::new(0.0f32, 10.0, 1.0, Ease::Linear).delay(0.5);
        assert_eq!(t.update(0.5), 0.0);
        assert_eq!(t.update(0.5), 5.0);
        assert!(!t.done());
        assert_eq!(t.update(5.0), 10.0);
        assert!(t.done());
        let mut p = Tween::new(0.0f32, 1.0, 1.0, Ease::Linear).repeat(Repeat::PingPong);
        assert!((p.update(1.5) - 0.5).abs() < 1e-6);
        assert!((p.update(0.25) - 0.25).abs() < 1e-6);
        let mut r = Tween::new(0.0f32, 10.0, 1.0, Ease::Linear);
        r.update(0.5);
        r.retarget(0.0);
        assert_eq!(r.value(), 5.0);
        let c = Tween::new(crate::sprite::Rgba::rgb(0, 0, 0), crate::sprite::Rgba::rgb(255, 100, 0), 1.0, Ease::Linear);
        assert_eq!(c.clone().update(0.5), crate::sprite::Rgba::rgb(128, 50, 0));
    }

    #[test]
    fn timers_cooldowns_and_fixed_steps() {
        let mut t = Timer::every(1.0);
        assert!(!t.tick(0.6));
        assert!(t.tick(0.6));
        assert!((t.remaining() - 0.8).abs() < 1e-5, "keeps the remainder");
        assert_eq!(t.ticks(3.0), 3);
        let mut o = Timer::once(0.5);
        assert!(o.tick(1.0) && !o.tick(1.0) && o.done());
        let mut c = Cooldown::new(1.0);
        assert!(c.trigger() && !c.trigger());
        c.update(1.0);
        assert!(c.ready());
        let mut f = FixedStep::new(30.0);
        let n: u32 = (0..60).map(|_| f.ticks(1.0 / 60.0).len() as u32).sum();
        assert_eq!(n, 30);
        assert_eq!(f.ticks(10.0).len(), 8, "capped");
        assert_eq!(f.alpha(), 0.0);
        f.ticks(1.0 / 60.0);
        assert!((f.alpha() - 0.5).abs() < 1e-4);
    }

    #[test]
    fn a_timer_counts_a_long_absence() {
        let mut t = Timer::every(0.5);
        assert_eq!(t.ticks(100.25), 200);
        assert!((t.remaining() - 0.25).abs() < 1e-3);
        let mut t = Timer::every(0.1);
        let n = t.ticks(3.0e6);
        assert!(n.abs_diff(30_000_000) < 10, "{n}");
        assert!(t.remaining() <= 0.1);
        t.secs = 0.0;
        assert!(t.ticks(1.0) > 0);
    }
}
