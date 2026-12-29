//! Seeded random numbers and coherent noise, the same on every device and every run.
//!
//! [`Rng`] is a small fast generator (xoshiro128++ seeded through splitmix64). The noise
//! functions match what Godot's `FastNoiseLite` offers for most games: value, Perlin,
//! simplex and cellular (Worley) noise, with fractal sums (fBm, ridged, turbulence).

use crate::input::V2;

/// A seeded pseudo-random generator. Not for cryptography.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Rng {
    s: [u32; 4],
}

impl Rng {
    pub fn new(seed: u64) -> Rng {
        let mut z = seed;
        let mut next = || {
            z = z.wrapping_add(0x9E37_79B9_7F4A_7C15);
            let mut x = z;
            x = (x ^ (x >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
            x = (x ^ (x >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
            x ^ (x >> 31)
        };
        let (a, b) = (next(), next());
        let mut s = [a as u32, (a >> 32) as u32, b as u32, (b >> 32) as u32];
        if s == [0; 4] {
            s[0] = 1;
        }
        Rng { s }
    }

    /// Seeded from the clock (different every run). In a recording and its replay the seeds
    /// follow from when the recording started, one after another.
    pub fn from_time() -> Rng {
        if let Some(t) = crate::platform::repeatable().and_then(|s| s.time) {
            static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
            return Rng::new(t.wrapping_mul(1_000_000_007).wrapping_add(N.fetch_add(1, std::sync::atomic::Ordering::Relaxed)));
        }
        let t = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos() as u64).unwrap_or(1);
        Rng::new(t)
    }

    pub fn next_u32(&mut self) -> u32 {
        let s = &mut self.s;
        let r = s[0].wrapping_add(s[3]).rotate_left(7).wrapping_add(s[0]);
        let t = s[1] << 9;
        s[2] ^= s[0];
        s[3] ^= s[1];
        s[1] ^= s[2];
        s[0] ^= s[3];
        s[2] ^= t;
        s[3] = s[3].rotate_left(11);
        r
    }

    pub fn next_u64(&mut self) -> u64 {
        ((self.next_u32() as u64) << 32) | self.next_u32() as u64
    }

    /// Uniform in 0..1.
    pub fn f32(&mut self) -> f32 {
        (self.next_u32() >> 8) as f32 * (1.0 / 16_777_216.0)
    }

    /// Uniform in `lo..hi`.
    pub fn range(&mut self, lo: f32, hi: f32) -> f32 {
        lo + (hi - lo) * self.f32()
    }

    /// Uniform integer in `lo..hi` (`hi` excluded; `lo` when the range is empty).
    pub fn int(&mut self, lo: i32, hi: i32) -> i32 {
        if hi <= lo {
            return lo;
        }
        let span = (hi as i64 - lo as i64) as u64;
        (lo as i64 + ((self.next_u32() as u64 * span) >> 32) as i64) as i32
    }

    /// Uniform index in `0..n` (0 when `n` is 0).
    pub fn index(&mut self, n: usize) -> usize {
        if n == 0 { 0 } else { ((self.next_u64() as u128 * n as u128) >> 64) as usize }
    }

    /// True with probability `p`.
    pub fn chance(&mut self, p: f32) -> bool {
        self.f32() < p
    }

    pub fn pick<'a, T>(&mut self, items: &'a [T]) -> Option<&'a T> {
        (!items.is_empty()).then(|| &items[self.index(items.len())])
    }

    /// Index chosen in proportion to `weights` (negative weights count as 0).
    pub fn weighted(&mut self, weights: &[f32]) -> Option<usize> {
        let total: f32 = weights.iter().map(|w| w.max(0.0)).sum();
        if total <= 0.0 {
            return None;
        }
        let mut r = self.f32() * total;
        for (i, w) in weights.iter().enumerate() {
            r -= w.max(0.0);
            if r < 0.0 {
                return Some(i);
            }
        }
        weights.iter().rposition(|w| *w > 0.0)
    }

    pub fn shuffle<T>(&mut self, items: &mut [T]) {
        for i in (1..items.len()).rev() {
            items.swap(i, self.index(i + 1));
        }
    }

    /// A random direction (unit length).
    pub fn unit(&mut self) -> V2 {
        V2::from_angle(self.range(0.0, std::f32::consts::TAU))
    }

    /// Uniform in a disc of radius `r`.
    pub fn in_disc(&mut self, r: f32) -> V2 {
        self.unit() * (r * self.f32().sqrt())
    }

    /// Normal distribution (Box-Muller).
    pub fn gaussian(&mut self, mean: f32, std_dev: f32) -> f32 {
        let u = self.f32().max(1e-7);
        let v = self.f32();
        mean + std_dev * (-2.0 * u.ln()).sqrt() * (std::f32::consts::TAU * v).cos()
    }

    /// An independent generator (for a subsystem), advancing this one.
    pub fn fork(&mut self) -> Rng {
        Rng::new(self.next_u64())
    }
}

// ---------------------------------------------------------------- noise

fn hash2(seed: u32, x: i32, y: i32) -> u32 {
    let mut h = seed ^ (x as u32).wrapping_mul(0x27d4_eb2d) ^ (y as u32).wrapping_mul(0x1656_67b1);
    h = (h ^ (h >> 15)).wrapping_mul(0x85eb_ca6b);
    h = (h ^ (h >> 13)).wrapping_mul(0xc2b2_ae35);
    h ^ (h >> 16)
}

fn hash3(seed: u32, x: i32, y: i32, z: i32) -> u32 {
    hash2(seed ^ (z as u32).wrapping_mul(0x9e37_79b1), x, y)
}

fn fade(t: f32) -> f32 {
    t * t * t * (t * (t * 6.0 - 15.0) + 10.0)
}

fn unit_f(h: u32) -> f32 {
    (h >> 8) as f32 * (1.0 / 16_777_216.0)
}

/// Value noise in about -1..1.
pub fn value2(seed: u32, x: f32, y: f32) -> f32 {
    let (x0, y0) = (x.floor() as i32, y.floor() as i32);
    let (fx, fy) = (fade(x - x0 as f32), fade(y - y0 as f32));
    let v = |i, j| unit_f(hash2(seed, x0 + i, y0 + j)) * 2.0 - 1.0;
    let a = v(0, 0) + (v(1, 0) - v(0, 0)) * fx;
    let b = v(0, 1) + (v(1, 1) - v(0, 1)) * fx;
    a + (b - a) * fy
}

const GRAD2: [(f32, f32); 8] = [(1.0, 0.0), (-1.0, 0.0), (0.0, 1.0), (0.0, -1.0), (0.7071, 0.7071), (-0.7071, 0.7071), (0.7071, -0.7071), (-0.7071, -0.7071)];

/// Perlin (gradient) noise in about -1..1.
pub fn perlin2(seed: u32, x: f32, y: f32) -> f32 {
    let (x0, y0) = (x.floor() as i32, y.floor() as i32);
    let (dx, dy) = (x - x0 as f32, y - y0 as f32);
    let g = |i: i32, j: i32| {
        let (gx, gy) = GRAD2[(hash2(seed, x0 + i, y0 + j) & 7) as usize];
        gx * (dx - i as f32) + gy * (dy - j as f32)
    };
    let (u, v) = (fade(dx), fade(dy));
    let a = g(0, 0) + (g(1, 0) - g(0, 0)) * u;
    let b = g(0, 1) + (g(1, 1) - g(0, 1)) * u;
    (a + (b - a) * v) * 1.414
}

/// 3D Perlin noise in about -1..1 (animate 2D noise by using time as z).
pub fn perlin3(seed: u32, x: f32, y: f32, z: f32) -> f32 {
    let (x0, y0, z0) = (x.floor() as i32, y.floor() as i32, z.floor() as i32);
    let (dx, dy, dz) = (x - x0 as f32, y - y0 as f32, z - z0 as f32);
    let g = |i: i32, j: i32, k: i32| {
        let h = hash3(seed, x0 + i, y0 + j, z0 + k) % 12;
        let (px, py, pz) = (dx - i as f32, dy - j as f32, dz - k as f32);
        match h {
            0 => px + py,
            1 => -px + py,
            2 => px - py,
            3 => -px - py,
            4 => px + pz,
            5 => -px + pz,
            6 => px - pz,
            7 => -px - pz,
            8 => py + pz,
            9 => -py + pz,
            10 => py - pz,
            _ => -py - pz,
        }
    };
    let (u, v, w) = (fade(dx), fade(dy), fade(dz));
    let l = |a: f32, b: f32, t: f32| a + (b - a) * t;
    let x00 = l(g(0, 0, 0), g(1, 0, 0), u);
    let x10 = l(g(0, 1, 0), g(1, 1, 0), u);
    let x01 = l(g(0, 0, 1), g(1, 0, 1), u);
    let x11 = l(g(0, 1, 1), g(1, 1, 1), u);
    l(l(x00, x10, v), l(x01, x11, v), w)
}

/// 2D simplex noise in about -1..1 (fewer grid artefacts than Perlin, a little cheaper).
pub fn simplex2(seed: u32, x: f32, y: f32) -> f32 {
    const F2: f32 = 0.366_025_42;
    const G2: f32 = 0.211_324_87;
    let s = (x + y) * F2;
    let (i, j) = ((x + s).floor(), (y + s).floor());
    let t = (i + j) * G2;
    let (x0, y0) = (x - (i - t), y - (j - t));
    let (i1, j1) = if x0 > y0 { (1, 0) } else { (0, 1) };
    let (x1, y1) = (x0 - i1 as f32 + G2, y0 - j1 as f32 + G2);
    let (x2, y2) = (x0 - 1.0 + 2.0 * G2, y0 - 1.0 + 2.0 * G2);
    let (ii, jj) = (i as i32, j as i32);
    let corner = |dx: f32, dy: f32, ci: i32, cj: i32| {
        let t = 0.5 - dx * dx - dy * dy;
        if t <= 0.0 {
            return 0.0;
        }
        let (gx, gy) = GRAD2[(hash2(seed, ii + ci, jj + cj) & 7) as usize];
        let t2 = t * t;
        t2 * t2 * (gx * dx + gy * dy)
    };
    70.0 * (corner(x0, y0, 0, 0) + corner(x1, y1, i1, j1) + corner(x2, y2, 1, 1))
}

/// Cellular (Worley) noise: distance to the nearest of one random point per cell, and to
/// the second nearest (`(f1, f2)`, about 0..1.5). `f2 - f1` gives cell borders.
pub fn cellular2(seed: u32, x: f32, y: f32) -> (f32, f32) {
    let (cx, cy) = (x.floor() as i32, y.floor() as i32);
    let (mut f1, mut f2) = (f32::MAX, f32::MAX);
    for j in -1..=1 {
        for i in -1..=1 {
            let h = hash2(seed, cx + i, cy + j);
            let px = (cx + i) as f32 + unit_f(h);
            let py = (cy + j) as f32 + unit_f(h.wrapping_mul(0x9e37_79b1));
            let d = ((px - x).powi(2) + (py - y).powi(2)).sqrt();
            if d < f1 {
                f2 = f1;
                f1 = d;
            } else if d < f2 {
                f2 = d;
            }
        }
    }
    (f1, f2)
}

/// How octaves of a [`Noise`] are combined.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fractal {
    /// Plain sum (fractal Brownian motion): clouds, terrain heights.
    Fbm,
    /// Sharp ridges (`1 - |n|`, squared): mountain ranges, cracks.
    Ridged,
    /// Sum of `|n|`: billowy smoke, marble.
    Turbulence,
}

/// The basic noise a [`Noise`] sums.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Basis {
    Value,
    Perlin,
    Simplex,
    /// Distance to the nearest cell point, remapped to about -1..1.
    Cellular,
}

/// Configured noise, like Godot's `FastNoiseLite`: basis, frequency, octaves, lacunarity,
/// gain and fractal type. `get` returns about -1..1 (Ridged: 0..1).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Noise {
    pub seed: u32,
    pub basis: Basis,
    pub frequency: f32,
    pub octaves: u32,
    pub lacunarity: f32,
    pub gain: f32,
    pub fractal: Fractal,
}

impl Noise {
    pub fn new(seed: u32) -> Noise {
        Noise { seed, basis: Basis::Simplex, frequency: 0.01, octaves: 4, lacunarity: 2.0, gain: 0.5, fractal: Fractal::Fbm }
    }

    fn base(&self, seed: u32, x: f32, y: f32) -> f32 {
        match self.basis {
            Basis::Value => value2(seed, x, y),
            Basis::Perlin => perlin2(seed, x, y),
            Basis::Simplex => simplex2(seed, x, y),
            Basis::Cellular => cellular2(seed, x, y).0 * 2.0 - 1.0,
        }
    }

    pub fn get(&self, x: f32, y: f32) -> f32 {
        let (mut sum, mut amp, mut f, mut norm) = (0.0, 1.0, self.frequency, 0.0);
        for o in 0..self.octaves.max(1) {
            let n = self.base(self.seed.wrapping_add(o.wrapping_mul(0x632b_e5ab)), x * f, y * f);
            sum += amp
                * match self.fractal {
                    Fractal::Fbm => n,
                    Fractal::Ridged => {
                        let r = 1.0 - n.abs();
                        r * r
                    }
                    Fractal::Turbulence => n.abs() * 2.0 - 1.0,
                };
            norm += amp;
            amp *= self.gain;
            f *= self.lacunarity;
        }
        sum / norm
    }

    /// `get` remapped to 0..1 and clamped.
    pub fn get01(&self, x: f32, y: f32) -> f32 {
        match self.fractal {
            Fractal::Ridged => self.get(x, y).clamp(0.0, 1.0),
            _ => (self.get(x, y) * 0.5 + 0.5).clamp(0.0, 1.0),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rng_is_seeded_and_uniform() {
        let mut a = Rng::new(42);
        let mut b = Rng::new(42);
        let xs: Vec<u32> = (0..8).map(|_| a.next_u32()).collect();
        assert_eq!(xs, (0..8).map(|_| b.next_u32()).collect::<Vec<_>>());
        assert_ne!(xs, (0..8).map(|_| Rng::new(43).next_u32()).collect::<Vec<_>>());
        let mut r = Rng::new(7);
        let mut buckets = [0u32; 10];
        for _ in 0..100_000 {
            let v = r.f32();
            assert!((0.0..1.0).contains(&v));
            buckets[(v * 10.0) as usize] += 1;
            let i = r.int(-3, 4);
            assert!((-3..4).contains(&i));
        }
        assert!(buckets.iter().all(|&c| (9_000..11_000).contains(&c)), "{buckets:?}");
        assert_eq!(r.int(5, 5), 5);
        assert_eq!(r.weighted(&[0.0, 0.0, 3.0]), Some(2));
        assert_eq!(r.weighted(&[0.0]), None);
        let mut v: Vec<u32> = (0..20).collect();
        r.shuffle(&mut v);
        v.sort();
        assert_eq!(v, (0..20).collect::<Vec<_>>());
        let g: f32 = (0..20_000).map(|_| r.gaussian(5.0, 2.0)).sum::<f32>() / 20_000.0;
        assert!((g - 5.0).abs() < 0.1);
    }

    #[test]
    fn noise_is_smooth_bounded_and_deterministic() {
        for f in [value2, perlin2, simplex2] {
            let mut lo = f32::MAX;
            let mut hi = f32::MIN;
            for i in 0..4000 {
                let (x, y) = (i as f32 * 0.137, i as f32 * 0.071 + 3.0);
                let v = f(9, x, y);
                lo = lo.min(v);
                hi = hi.max(v);
                assert!((f(9, x + 0.001, y) - v).abs() < 0.02, "smooth");
                assert_eq!(v, f(9, x, y));
            }
            assert!(lo > -1.2 && hi < 1.2 && hi - lo > 0.8, "range {lo}..{hi}");
        }
        let (f1, f2) = cellular2(1, 3.3, 4.4);
        assert!(f1 <= f2 && f1 >= 0.0);
        assert!(perlin3(2, 0.5, 0.5, 0.5).abs() <= 1.0);
        let mut n = Noise::new(5);
        for fr in [Fractal::Fbm, Fractal::Ridged, Fractal::Turbulence] {
            n.fractal = fr;
            for b in [Basis::Value, Basis::Perlin, Basis::Simplex, Basis::Cellular] {
                n.basis = b;
                let v = n.get01(123.0, 456.0);
                assert!((0.0..=1.0).contains(&v));
            }
        }
    }
}
