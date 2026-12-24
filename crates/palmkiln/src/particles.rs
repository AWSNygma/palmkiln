//! 2D particles, like Godot's `CPUParticles2D`: an emitter with a rate or bursts, life,
//! initial velocity and spread, gravity, drag, and colour, size and spin over life. All
//! particles share one atlas region and draw on the current layer, so thousands cost one
//! draw call. Particle memory is reserved up front (`max`).

use crate::input::V2;
use crate::rng::Rng;
use crate::sprite::{Frame, Rgba, Uv};

/// What an emitter makes.
#[derive(Clone, Debug, PartialEq)]
pub struct ParticleConfig {
    /// Particles per second while emitting (0 for bursts only).
    pub rate: f32,
    /// Seconds each particle lives, between these two.
    pub life: (f32, f32),
    /// Initial speed range and direction (radians) with a spread either side.
    pub speed: (f32, f32),
    pub direction: f32,
    pub spread: f32,
    /// Spawn within this radius of the emitter.
    pub radius: f32,
    /// Constant acceleration (world units per second squared).
    pub gravity: V2,
    /// Fraction of velocity lost per second (0 none, 1 about 63% per second).
    pub drag: f32,
    /// Size at birth and death.
    pub size: (f32, f32),
    /// Colour at birth, middle and death (premultiplied; alpha 0 is additive).
    pub colors: [Rgba; 3],
    /// Spin in radians per second, between these two; `align` points particles along their
    /// velocity instead.
    pub spin: (f32, f32),
    pub align: bool,
    /// Stretch along velocity by this many times the speed (sparks); 0 none.
    pub stretch: f32,
    pub uv: Uv,
    pub max: usize,
}

impl Default for ParticleConfig {
    fn default() -> Self {
        ParticleConfig {
            rate: 30.0,
            life: (0.6, 1.2),
            speed: (40.0, 90.0),
            direction: -std::f32::consts::FRAC_PI_2,
            spread: 0.4,
            radius: 0.0,
            gravity: V2::new(0.0, 0.0),
            drag: 0.0,
            size: (8.0, 2.0),
            colors: [Rgba::WHITE, Rgba::WHITE, Rgba::CLEAR],
            spin: (0.0, 0.0),
            align: false,
            stretch: 0.0,
            uv: Uv::FULL,
            max: 1024,
        }
    }
}

#[derive(Clone, Copy, Debug)]
struct P {
    pos: V2,
    vel: V2,
    age: f32,
    life: f32,
    rot: f32,
    spin: f32,
}

/// An emitter and its live particles.
#[derive(Clone, Debug)]
pub struct Particles {
    pub config: ParticleConfig,
    pub pos: V2,
    pub emitting: bool,
    live: Vec<P>,
    carry: f32,
    rng: Rng,
}

impl Particles {
    pub fn new(config: ParticleConfig, seed: u64) -> Particles {
        let max = config.max;
        Particles { config, pos: V2::default(), emitting: true, live: Vec::with_capacity(max), carry: 0.0, rng: Rng::new(seed) }
    }

    pub fn count(&self) -> usize {
        self.live.len()
    }

    /// Make `n` particles now (an explosion), up to `max`.
    pub fn burst(&mut self, n: usize) {
        for _ in 0..n {
            self.spawn();
        }
    }

    fn spawn(&mut self) {
        if self.live.len() >= self.config.max {
            return;
        }
        let c = &self.config;
        let r = &mut self.rng;
        let dir = c.direction + r.range(-c.spread, c.spread);
        let speed = r.range(c.speed.0, c.speed.1);
        let p = P {
            pos: self.pos + r.in_disc(c.radius),
            vel: V2::from_angle(dir) * speed,
            age: 0.0,
            life: r.range(c.life.0, c.life.1).max(1e-3),
            rot: r.range(0.0, std::f32::consts::TAU),
            spin: r.range(c.spin.0, c.spin.1),
        };
        self.live.push(p);
    }

    /// Age, move and emit for `dt` seconds.
    pub fn update(&mut self, dt: f32) {
        let c = &self.config;
        let damp = (-c.drag * dt).exp();
        let g = c.gravity * dt;
        let mut i = 0;
        while i < self.live.len() {
            let p = &mut self.live[i];
            p.age += dt;
            if p.age >= p.life {
                self.live.swap_remove(i);
                continue;
            }
            p.vel = (p.vel + g) * damp;
            p.pos += p.vel * dt;
            p.rot += p.spin * dt;
            i += 1;
        }
        if self.emitting && c.rate > 0.0 {
            self.carry += c.rate * dt;
            while self.carry >= 1.0 {
                self.carry -= 1.0;
                self.spawn();
            }
        }
    }

    /// Draw every particle on the frame's current layer (world or UI camera).
    pub fn draw(&self, frame: &mut Frame) {
        let c = &self.config;
        for p in &self.live {
            let t = p.age / p.life;
            let size = c.size.0 + (c.size.1 - c.size.0) * t;
            let color = if t < 0.5 { lerp_rgba(c.colors[0], c.colors[1], t * 2.0) } else { lerp_rgba(c.colors[1], c.colors[2], t * 2.0 - 1.0) };
            let speed = p.vel.len();
            let rot = if c.align || c.stretch > 0.0 { p.vel.angle() } else { p.rot };
            let w = size + c.stretch * speed;
            frame.quad_rot(p.pos.x, p.pos.y, w, size, rot, c.uv, color);
        }
    }

    pub fn clear(&mut self) {
        self.live.clear();
    }
}

fn lerp_rgba(a: Rgba, b: Rgba, t: f32) -> Rgba {
    <Rgba as crate::tween::Lerp>::lerp(a, b, t)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn emits_ages_and_caps() {
        let cfg = ParticleConfig { rate: 100.0, life: (0.5, 0.5), gravity: V2::new(0.0, 100.0), max: 30, ..Default::default() };
        let mut p = Particles::new(cfg, 1);
        p.update(0.1);
        assert_eq!(p.count(), 10);
        for _ in 0..10 {
            p.update(0.1);
        }
        assert!(p.count() <= 30 && p.count() >= 25, "{}", p.count());
        p.emitting = false;
        p.update(1.0);
        assert_eq!(p.count(), 0, "all expired");
        p.burst(100);
        assert_eq!(p.count(), 30, "capped at max");
        let mut f = Frame::default();
        p.draw(&mut f);
        assert_eq!(f.sprites.len(), 30);
        // Deterministic for a seed.
        let mut a = Particles::new(ParticleConfig::default(), 9);
        let mut b = Particles::new(ParticleConfig::default(), 9);
        a.burst(5);
        b.burst(5);
        a.update(0.3);
        b.update(0.3);
        let (mut fa, mut fb) = (Frame::default(), Frame::default());
        a.draw(&mut fa);
        b.draw(&mut fb);
        assert_eq!(fa.sprites.iter().map(|s| s.pos).collect::<Vec<_>>(), fb.sprites.iter().map(|s| s.pos).collect::<Vec<_>>());
    }
}
