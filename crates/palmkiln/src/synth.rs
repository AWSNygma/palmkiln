//! Offline synthesis helpers for building the sound bank at startup.
//! All output is mono f32 at `BANK_RATE`.

use crate::audio::BANK_RATE;
use std::f32::consts::TAU;

pub const SR: f32 = BANK_RATE as f32;

pub struct Noise(u32);

impl Noise {
    pub fn new(seed: u32) -> Noise {
        Noise(seed | 1)
    }
    #[inline]
    pub fn next(&mut self) -> f32 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 17;
        self.0 ^= self.0 << 5;
        (self.0 as f32 / u32::MAX as f32) * 2.0 - 1.0
    }
}

pub fn buffer(secs: f32) -> Vec<f32> {
    vec![0.0; (secs * SR) as usize]
}

/// Attack/decay envelope: linear attack, exponential decay (rate per second).
#[inline]
pub fn env(t: f32, attack: f32, decay: f32) -> f32 {
    if t < attack {
        t / attack.max(1e-5)
    } else {
        (-(t - attack) * decay).exp()
    }
}

/// One-pole lowpass in place.
pub fn lowpass(buf: &mut [f32], cutoff: impl Fn(f32) -> f32) {
    let mut y = 0.0;
    for (i, s) in buf.iter_mut().enumerate() {
        let t = i as f32 / SR;
        let a = 1.0 - (-TAU * cutoff(t) / SR).exp();
        y += (*s - y) * a;
        *s = y;
    }
}

/// One-pole highpass in place.
pub fn highpass(buf: &mut [f32], cutoff: f32) {
    let a = (-TAU * cutoff / SR).exp();
    let (mut px, mut py) = (0.0, 0.0);
    for s in buf.iter_mut() {
        let y = a * (py + *s - px);
        px = *s;
        py = y;
        *s = y;
    }
}

/// State-variable bandpass (resonant) in place; `q` ~ 1..20.
pub fn bandpass(buf: &mut [f32], freq: impl Fn(f32) -> f32, q: f32) {
    let (mut low, mut band) = (0.0f32, 0.0f32);
    for (i, s) in buf.iter_mut().enumerate() {
        let t = i as f32 / SR;
        let f = 2.0 * (std::f32::consts::PI * freq(t).min(SR * 0.2) / SR).sin();
        let high = *s - low - band / q;
        band += f * high;
        low += f * band;
        *s = band;
    }
}

/// Add a sine sweep.
pub fn add_tone(buf: &mut [f32], freq: impl Fn(f32) -> f32, amp: impl Fn(f32) -> f32) {
    // Wrapped, in f64: an f32 sum that keeps growing rounds each step, and a tone of ten
    // seconds ends up audibly flat.
    let mut ph = 0.0f64;
    for (i, s) in buf.iter_mut().enumerate() {
        let t = i as f32 / SR;
        ph = (ph + (freq(t) / SR) as f64).fract();
        *s += (ph as f32 * TAU).sin() * amp(t);
    }
}

/// Add a band-limited-ish saw (naive saw softened by a lowpass later).
pub fn add_saw(buf: &mut [f32], freq: impl Fn(f32) -> f32, amp: impl Fn(f32) -> f32) {
    let mut ph = 0.0f32;
    for (i, s) in buf.iter_mut().enumerate() {
        let t = i as f32 / SR;
        ph = (ph + freq(t) / SR).fract();
        *s += (ph * 2.0 - 1.0) * amp(t);
    }
}

pub fn add_noise(buf: &mut [f32], seed: u32, amp: impl Fn(f32) -> f32) {
    let mut n = Noise::new(seed);
    for (i, s) in buf.iter_mut().enumerate() {
        let t = i as f32 / SR;
        *s += n.next() * amp(t);
    }
}

/// Karplus-Strong plucked string.
pub fn pluck(freq: f32, secs: f32, damping: f32, seed: u32) -> Vec<f32> {
    let mut out = buffer(secs);
    let n = (SR / freq) as usize;
    let mut ring: Vec<f32> = {
        let mut ns = Noise::new(seed);
        (0..n.max(2)).map(|_| ns.next()).collect()
    };
    let mut idx = 0;
    for s in out.iter_mut() {
        let a = ring[idx];
        let b = ring[(idx + 1) % ring.len()];
        let v = (a + b) * 0.5 * damping;
        *s = a;
        ring[idx] = v;
        idx = (idx + 1) % ring.len();
    }
    out
}

/// Simple feedback-delay echo/reverb tail in place.
pub fn echo(buf: &mut Vec<f32>, delay_s: f32, feedback: f32, extra_s: f32) {
    let extra = (extra_s * SR) as usize;
    buf.extend(std::iter::repeat_n(0.0, extra));
    let d = (delay_s * SR) as usize;
    for i in d..buf.len() {
        buf[i] += buf[i - d] * feedback;
    }
}

/// Normalize peak to `peak`, then fade the last few ms to avoid clicks.
pub fn finish(mut buf: Vec<f32>, peak: f32) -> Vec<f32> {
    let m = buf.iter().fold(0.0f32, |m, &s| m.max(s.abs()));
    if m > 1e-6 {
        let g = peak / m;
        for s in buf.iter_mut() {
            *s *= g;
        }
    }
    let fade = ((0.005 * SR) as usize).min(buf.len());
    let n = buf.len();
    for i in 0..fade {
        buf[n - 1 - i] *= i as f32 / fade as f32;
    }
    buf
}

pub fn mix(a: &mut Vec<f32>, b: &[f32], gain: f32, offset_s: f32) {
    let off = (offset_s * SR) as usize;
    if a.len() < off + b.len() {
        a.resize(off + b.len(), 0.0);
    }
    for (i, s) in b.iter().enumerate() {
        a[off + i] += s * gain;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rms(b: &[f32]) -> f32 {
        (b.iter().map(|s| s * s).sum::<f32>() / b.len().max(1) as f32).sqrt()
    }

    #[test]
    fn tones_filters_and_finishing() {
        // A second of 440 Hz at half amplitude.
        let mut a = buffer(1.0);
        assert_eq!(a.len(), SR as usize);
        add_tone(&mut a, |_| 440.0, |_| 0.5);
        assert!((rms(&a) - 0.5 / 2f32.sqrt()).abs() < 0.01, "{}", rms(&a));
        // A low-pass well below the tone takes most of it away; a high-pass above keeps little.
        let mut lp = a.clone();
        lowpass(&mut lp, |_| 50.0);
        assert!(rms(&lp) < rms(&a) * 0.3, "{}", rms(&lp));
        let mut hp = a.clone();
        highpass(&mut hp, 5000.0);
        assert!(rms(&hp) < rms(&a) * 0.3, "{}", rms(&hp));
        // finish: peak normalised, last samples faded to silence.
        let f = finish(a, 0.8);
        let peak = f.iter().fold(0.0f32, |m, s| m.max(s.abs()));
        assert!((peak - 0.8).abs() < 1e-3);
        assert_eq!(*f.last().unwrap(), 0.0);
        // Envelopes rise and fall.
        assert!(env(0.0, 0.01, 0.2) < env(0.01, 0.01, 0.2));
        assert!(env(0.5, 0.01, 0.2) < env(0.05, 0.01, 0.2));
    }

    #[test]
    fn noise_pluck_echo_and_mix_are_repeatable() {
        assert_eq!(pluck(220.0, 0.3, 0.996, 7), pluck(220.0, 0.3, 0.996, 7), "same seed, same sound");
        let mut n1 = Noise::new(3);
        let mut n2 = Noise::new(3);
        for _ in 0..100 {
            let v = n1.next();
            assert_eq!(v, n2.next());
            assert!((-1.0..=1.0).contains(&v));
        }
        let mut e = pluck(220.0, 0.1, 0.99, 1);
        let before = e.len();
        echo(&mut e, 0.05, 0.4, 0.2);
        assert_eq!(e.len(), before + (0.2 * SR) as usize, "the tail is added");
        let mut m = vec![0.0; 10];
        mix(&mut m, &[1.0; 20], 0.5, 0.0);
        assert_eq!(m.len(), 20);
        assert_eq!(m[15], 0.5);
    }

    #[test]
    fn a_long_tone_stays_in_tune() {
        let mut b = vec![0.0f32; SR as usize * 10];
        add_tone(&mut b, |_| 440.0, |_| 1.0);
        let last = &b[SR as usize * 9..];
        let ups = last.windows(2).filter(|w| w[0] < 0.0 && w[1] >= 0.0).count();
        assert!((439..=441).contains(&ups), "{ups} Hz in the tenth second");
    }
}
