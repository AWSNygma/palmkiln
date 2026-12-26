//! Bus effects for the mixer: low-pass and high-pass filters and a small reverb, with
//! parameters that glide so changes don't click. Runs on the audio thread without
//! allocating: a reverb's delay lines are made on the game thread and handed over once.

/// Effects on one bus (`Audio::set_effects`). The default is no effect.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Effects {
    /// Cut frequencies above this many hertz (muffled: 800 under a pause menu, 300
    /// underwater). `None` for no low-pass.
    pub low_pass: Option<f32>,
    /// Cut frequencies below this many hertz (a radio or a phone: 400). `None` for none.
    pub high_pass: Option<f32>,
    /// Reverb mix, 0 (dry) to 1 (all reverb). 0.25 is a room, 0.5 a cave.
    pub reverb: f32,
    /// Reverb size, 0 (small room) to 1 (hall).
    pub room: f32,
    /// How fast high frequencies die in the reverb, 0 (bright) to 1 (dull).
    pub damping: f32,
    /// Seconds to glide to these settings.
    pub glide: f32,
}

impl Default for Effects {
    fn default() -> Effects {
        Effects { low_pass: None, high_pass: None, reverb: 0.0, room: 0.6, damping: 0.5, glide: 0.15 }
    }
}

impl Effects {
    pub fn none() -> Effects {
        Effects::default()
    }

    /// Muffled, as through a wall or under a pause menu.
    pub fn muffled(hz: f32) -> Effects {
        Effects { low_pass: Some(hz), ..Effects::default() }
    }

    /// A reverberant space.
    pub fn space(mix: f32, room: f32) -> Effects {
        Effects { reverb: mix, room, ..Effects::default() }
    }

    pub(crate) fn needs_reverb(&self) -> bool {
        self.reverb > 0.0
    }
}

/// Which mix the effects apply to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FxBus {
    /// Effects: bank sounds, clips and `Bus::Sfx` sources.
    Sfx,
    /// Music: tracks, the procedural score and `Bus::Music` sources.
    Music,
    /// Dialogue (`Audio::say`).
    Voice,
    /// Everything, after the buses are summed.
    Master,
}

impl FxBus {
    pub(crate) fn index(self) -> usize {
        self as usize
    }
}

/// RBJ biquad, two channels, transposed direct form II.
#[derive(Clone, Copy, Debug, Default)]
struct Biquad {
    b: [f32; 3],
    a: [f32; 2],
    z: [[f32; 2]; 2],
}

impl Biquad {
    fn set(&mut self, high: bool, hz: f32, sr: f32) {
        let w = std::f32::consts::TAU * (hz / sr).clamp(1e-4, 0.49);
        let (s, c) = w.sin_cos();
        let alpha = s / (2.0 * std::f32::consts::FRAC_1_SQRT_2);
        let a0 = 1.0 + alpha;
        let (b0, b1) = if high { ((1.0 + c) / 2.0, -(1.0 + c)) } else { ((1.0 - c) / 2.0, 1.0 - c) };
        self.b = [b0 / a0, b1 / a0, b0 / a0];
        self.a = [-2.0 * c / a0, (1.0 - alpha) / a0];
    }

    #[inline]
    fn run(&mut self, ch: usize, x: f32) -> f32 {
        let z = &mut self.z[ch];
        let y = self.b[0] * x + z[0];
        z[0] = self.b[1] * x - self.a[0] * y + z[1];
        z[1] = self.b[2] * x - self.a[1] * y;
        y
    }
}

/// A filter whose cutoff glides (in octaves) and which switches itself off when it has
/// glided out of the audible range.
#[derive(Clone, Copy, Debug)]
struct Filter {
    high: bool,
    q: Biquad,
    /// Current and target cutoff, as log2 of hertz.
    cur: f32,
    target: f32,
    active: bool,
}

impl Filter {
    fn new(high: bool) -> Filter {
        let off = if high { 20.0f32.log2() - 2.0 } else { 20_000.0f32.log2() + 1.0 };
        Filter { high, q: Biquad::default(), cur: off, target: off, active: false }
    }

    fn off_value(&self) -> f32 {
        if self.high {
            20.0f32.log2() - 2.0
        } else {
            20_000.0f32.log2() + 1.0
        }
    }

    fn set(&mut self, hz: Option<f32>) {
        self.target = hz.map_or(self.off_value(), |h| h.clamp(10.0, 22_000.0).log2());
        if hz.is_some() && !self.active {
            self.active = true;
            self.q.z = [[0.0; 2]; 2];
        }
    }

    /// Glide toward the target over a block; true while it should run.
    fn update(&mut self, k: f32, sr: f32) -> bool {
        if !self.active {
            return false;
        }
        self.cur += (self.target - self.cur) * k;
        if (self.cur - self.target).abs() < 0.001 {
            self.cur = self.target;
        }
        let off = self.off_value();
        if self.target == off && (self.cur - off).abs() < 0.05 {
            self.active = false;
            return false;
        }
        self.q.set(self.high, self.cur.exp2(), sr);
        true
    }
}

/// Freeverb (Jezar's public-domain design): eight damped combs into four all-passes per
/// channel, the right channel's delays slightly longer.
pub(crate) struct Reverb {
    combs: [[Comb; 8]; 2],
    allpasses: [[Allpass; 4]; 2],
}

struct Comb {
    buf: Vec<f32>,
    i: usize,
    store: f32,
}

struct Allpass {
    buf: Vec<f32>,
    i: usize,
}

const COMBS: [usize; 8] = [1116, 1188, 1277, 1356, 1422, 1491, 1557, 1617];
const ALLPASSES: [usize; 4] = [556, 441, 341, 225];
const SPREAD: usize = 23;

impl Reverb {
    /// Delay lines for `sr` (made on the game thread).
    pub(crate) fn new(sr: u32) -> Reverb {
        let scale = sr as f32 / 44_100.0;
        let len = |n: usize, ch: usize| (((n + ch * SPREAD) as f32 * scale) as usize).max(1);
        let combs = [0, 1].map(|ch| COMBS.map(|n| Comb { buf: vec![0.0; len(n, ch)], i: 0, store: 0.0 }));
        let allpasses = [0, 1].map(|ch| ALLPASSES.map(|n| Allpass { buf: vec![0.0; len(n, ch)], i: 0 }));
        Reverb { combs, allpasses }
    }

    /// Silence the delay lines.
    pub(crate) fn clear(&mut self) {
        for c in self.combs.iter_mut().flatten() {
            c.buf.fill(0.0);
            c.store = 0.0;
        }
        for a in self.allpasses.iter_mut().flatten() {
            a.buf.fill(0.0);
        }
    }

    #[inline]
    fn run(&mut self, ch: usize, x: f32, feedback: f32, damp: f32) -> f32 {
        let input = x * 0.015;
        let mut out = 0.0;
        for c in &mut self.combs[ch] {
            let y = c.buf[c.i];
            c.store = y * (1.0 - damp) + c.store * damp;
            c.buf[c.i] = input + c.store * feedback;
            c.i += 1;
            if c.i == c.buf.len() {
                c.i = 0;
            }
            out += y;
        }
        for a in &mut self.allpasses[ch] {
            let b = a.buf[a.i];
            a.buf[a.i] = out + b * 0.5;
            out = b - out;
            a.i += 1;
            if a.i == a.buf.len() {
                a.i = 0;
            }
        }
        out * 3.0
    }
}

/// One bus's effect chain: high-pass, low-pass, then reverb.
pub(crate) struct Chain {
    lp: Filter,
    hp: Filter,
    reverb: Option<Box<Reverb>>,
    wet: f32,
    wet_target: f32,
    room: f32,
    room_target: f32,
    damp: f32,
    damp_target: f32,
    glide: f32,
}

impl Default for Chain {
    fn default() -> Chain {
        Chain { lp: Filter::new(false), hp: Filter::new(true), reverb: None, wet: 0.0, wet_target: 0.0, room: 0.6, room_target: 0.6, damp: 0.5, damp_target: 0.5, glide: 0.15 }
    }
}

impl Chain {
    /// New settings (and the reverb's delay lines, the first time a reverb is asked for).
    /// Returns a reverb that wasn't needed, to be dropped off the audio thread.
    pub(crate) fn set(&mut self, fx: Effects, reverb: Option<Box<Reverb>>) -> Option<Box<Reverb>> {
        self.lp.set(fx.low_pass);
        self.hp.set(fx.high_pass);
        self.wet_target = fx.reverb.clamp(0.0, 1.0);
        self.room_target = fx.room.clamp(0.0, 1.0);
        self.damp_target = fx.damping.clamp(0.0, 1.0);
        self.glide = fx.glide.max(0.0);
        if self.reverb.is_none() {
            self.reverb = reverb;
            None
        } else {
            reverb
        }
    }

    /// Nothing to do: the bus passes through untouched.
    pub(crate) fn idle(&self) -> bool {
        !self.lp.active && !self.hp.active && self.wet == 0.0 && self.wet_target == 0.0
    }

    /// Run the chain over a block in place.
    pub(crate) fn process(&mut self, l: &mut [f32], r: &mut [f32], sr: u32) {
        let n = l.len();
        let sr = sr as f32;
        let k = if self.glide <= 0.0 { 1.0 } else { 1.0 - (-(n as f32) / (self.glide * sr)).exp() };
        if self.hp.update(k, sr) {
            for (a, b) in l.iter_mut().zip(r.iter_mut()) {
                *a = self.hp.q.run(0, *a);
                *b = self.hp.q.run(1, *b);
            }
        }
        if self.lp.update(k, sr) {
            for (a, b) in l.iter_mut().zip(r.iter_mut()) {
                *a = self.lp.q.run(0, *a);
                *b = self.lp.q.run(1, *b);
            }
        }
        let w0 = self.wet;
        self.wet += (self.wet_target - self.wet) * k;
        if (self.wet - self.wet_target).abs() < 1e-4 {
            self.wet = self.wet_target;
        }
        self.room += (self.room_target - self.room) * k;
        self.damp += (self.damp_target - self.damp) * k;
        let (w1, feedback, damp) = (self.wet, 0.7 + 0.28 * self.room, self.damp * 0.4);
        if let Some(rv) = self.reverb.as_mut() {
            if w0 > 0.0 && w1 == 0.0 {
                // Faded out: forget the tail, so it doesn't play when reverb comes back
                // (about 100 KB cleared, no allocation).
                rv.clear();
            } else if w0 > 0.0 || w1 > 0.0 {
                for f in 0..n {
                    let w = w0 + (w1 - w0) * (f as f32 / n as f32);
                    let x = (l[f] + r[f]) * 0.5;
                    let (wl, wr) = (rv.run(0, x, feedback, damp), rv.run(1, x, feedback, damp));
                    // Equal-ish power: the dry part drops less than the wet part rises.
                    let dry = 1.0 - w * 0.5;
                    l[f] = l[f] * dry + wl * w;
                    r[f] = r[f] * dry + wr * w;
                }
            }
        }
    }
}

/// Gain and pan for a sound at `pos` heard at `listener` (any 2D units): full gain within
/// `near`, falling with distance (inverse, like real sound) to silence at `far`, panned by
/// the horizontal offset over `pan_width` (0 for no panning).
pub fn spatial(pos: crate::input::V2, listener: crate::input::V2, near: f32, far: f32, pan_width: f32) -> (f32, f32) {
    let d = pos - listener;
    let dist = d.len();
    let gain = if dist <= near {
        1.0
    } else if dist >= far || far <= near {
        0.0
    } else {
        // Inverse distance, faded to reach exactly 0 at `far`.
        let inv = near.max(1e-3) / dist;
        let edge = 1.0 - (dist - near) / (far - near);
        inv * edge.sqrt()
    };
    let pan = if pan_width > 0.0 { (d.x / pan_width).clamp(-1.0, 1.0) } else { 0.0 };
    (gain, pan)
}

/// `spatial` in 3D: `right` is the listener's right direction (unit), so the pan follows
/// where the camera faces.
pub fn spatial3(pos: [f32; 3], listener: [f32; 3], right: [f32; 3], near: f32, far: f32) -> (f32, f32) {
    let d = [pos[0] - listener[0], pos[1] - listener[1], pos[2] - listener[2]];
    let dist = (d[0] * d[0] + d[1] * d[1] + d[2] * d[2]).sqrt();
    let (gain, _) = spatial(crate::input::V2::new(dist, 0.0), crate::input::V2::default(), near, far, 0.0);
    let side = if dist > 1e-4 { (d[0] * right[0] + d[1] * right[1] + d[2] * right[2]) / dist } else { 0.0 };
    // Sounds right beside the listener pan fully; in front, centred.
    (gain, side.clamp(-1.0, 1.0))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::input::V2;

    fn tone(hz: f32, sr: u32, n: usize) -> Vec<f32> {
        (0..n).map(|i| (i as f32 / sr as f32 * hz * std::f32::consts::TAU).sin()).collect()
    }

    fn rms(v: &[f32]) -> f32 {
        (v.iter().map(|x| x * x).sum::<f32>() / v.len() as f32).sqrt()
    }

    /// Gain (output RMS over input RMS) of a tone through a chain after it settles.
    fn through(fx: Effects, hz: f32) -> f32 {
        let sr = 48_000;
        let mut c = Chain::default();
        c.set(Effects { glide: 0.0, ..fx }, None);
        // One continuous tone, in blocks (restarting it each block would click).
        let src = tone(hz, sr, 256 * 40);
        let mut last = 0.0;
        for block in src.chunks(256) {
            let (mut l, mut r) = (block.to_vec(), block.to_vec());
            c.process(&mut l, &mut r, sr);
            last = rms(&l) / rms(block);
        }
        last
    }

    #[test]
    fn filters_cut_what_they_should() {
        let dry = 1.0;
        assert!((through(Effects::none(), 1000.0) - dry).abs() < 1e-6, "no effect leaves the signal alone");
        assert!(through(Effects::muffled(500.0), 5000.0) < dry * 0.05, "low-pass at 500 Hz cuts 5 kHz");
        assert!(through(Effects::muffled(5000.0), 200.0) > dry * 0.95, "and keeps 200 Hz");
        let hp = Effects { high_pass: Some(2000.0), ..Effects::default() };
        assert!(through(hp, 100.0) < dry * 0.01 && through(hp, 8000.0) > dry * 0.9);
        let mut c = Chain::default();
        assert!(c.idle());
        c.set(Effects::muffled(800.0), None);
        assert!(!c.idle());
        c.set(Effects { glide: 0.0, ..Effects::none() }, None);
        let (mut l, mut r) = (vec![0.1; 256], vec![0.1; 256]);
        c.process(&mut l, &mut r, 48_000);
        assert!(c.idle(), "switches itself off once it has glided out of range");
    }

    #[test]
    fn reverb_tails_after_an_impulse() {
        let sr = 44_100;
        let mut c = Chain::default();
        assert!(c.set(Effects { glide: 0.0, ..Effects::space(0.5, 0.8) }, Some(Box::new(Reverb::new(sr)))).is_none());
        // A second reverb isn't needed and comes back to be freed off the audio thread.
        assert!(c.set(Effects { glide: 0.0, ..Effects::space(0.5, 0.8) }, Some(Box::new(Reverb::new(sr)))).is_some());
        let mut tail = 0.0;
        for block in 0..80 {
            let (mut l, mut r) = (vec![0.0; 256], vec![0.0; 256]);
            if block == 0 {
                l[0] = 1.0;
                r[0] = 1.0;
            }
            c.process(&mut l, &mut r, sr);
            if block > 20 {
                tail += rms(&l);
            }
        }
        assert!(tail > 0.01, "reverb rings on: {tail}");
    }

    #[test]
    fn spatial_gain_and_pan() {
        let l = V2::new(0.0, 0.0);
        assert_eq!(spatial(V2::new(5.0, 0.0), l, 10.0, 100.0, 50.0), (1.0, 0.1));
        let (g, p) = spatial(V2::new(-50.0, 0.0), l, 10.0, 100.0, 50.0);
        assert!(g > 0.1 && g < 0.2 && p == -1.0, "{g} {p}");
        assert_eq!(spatial(V2::new(0.0, 100.0), l, 10.0, 100.0, 50.0).0, 0.0);
        let (g, p) = spatial3([0.0, 0.0, -5.0], [0.0; 3], [1.0, 0.0, 0.0], 10.0, 100.0);
        assert_eq!((g, p), (1.0, 0.0), "straight ahead");
        let (_, p) = spatial3([20.0, 0.0, 0.0], [0.0; 3], [1.0, 0.0, 0.0], 10.0, 100.0);
        assert_eq!(p, 1.0);
    }
}
