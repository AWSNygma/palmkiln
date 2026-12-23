//! Audio: a small real-time mixer on top of cpal (CoreAudio on Apple).
//!
//! - Sounds are mono f32 buffers at `BANK_RATE`, generated procedurally at
//!   startup by the game (no asset files).
//! - The game thread sends commands over a channel; the audio callback drains
//!   them, so the callback never blocks on a lock.
//! - Voice stealing with a per-sound instance cap keeps 20 rifles firing at
//!   once from turning into noise (and bounds CPU).
//! - Procedural music runs inside the callback and follows an `intensity`
//!   parameter the game sets from what's happening (calm, wave incoming, fight).

use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::Arc;

pub const BANK_RATE: u32 = 44_100;
const MAX_VOICES: usize = 40;
/// Frames mixed per voice pass (stack buffers in the callback).
const MIX_BLOCK: usize = 256;

pub type Bank = Arc<Vec<Sound>>;

pub struct Sound {
    pub data: Vec<f32>,
    /// Max simultaneous instances; the oldest is stolen beyond this.
    pub max_instances: u8,
    pub base_gain: f32,
}

enum Cmd {
    Play { id: u16, gain: f32, pan: f32, pitch: f32 },
    Volumes { master: f32, sfx: f32, music: f32 },
    Music { intensity: f32, mood: u8 },
    /// Tools only: jump to an intensity at once (no glide).
    MusicNow { intensity: f32, mood: u8 },
    /// Tools only: hold the tempo, so beats fall on a known grid.
    Tempo(Option<f32>),
    StopAll,
}

#[derive(Clone, Copy)]
struct Voice {
    id: u16,
    pos: f64,
    rate: f64,
    gl: f32,
    gr: f32,
    age: u32,
}

pub struct Audio {
    tx: Option<Sender<Cmd>>,
    #[cfg(any(target_os = "ios", target_os = "macos"))]
    stream: Option<cpal::Stream>,
    pub enabled: bool,
}

impl Audio {
    /// Start output. Falls back to a silent no-op if there's no device, or when
    /// `PK_MUTE` is set (automated captures and tests).
    pub fn new(bank: Bank) -> Audio {
        let started = if crate::platform::engine_env("MUTE").is_some() {
            Err(format!("{}_MUTE is set", crate::platform::config().env_prefix))
        } else {
            Self::start(bank)
        };
        match started {
            Ok(a) => a,
            Err(e) => {
                eprintln!("[audio] disabled: {e}");
                Audio {
                    tx: None,
                    #[cfg(any(target_os = "ios", target_os = "macos"))]
                    stream: None,
                    enabled: false,
                }
            }
        }
    }

    #[cfg(any(target_os = "ios", target_os = "macos"))]
    fn start(bank: Bank) -> Result<Audio, String> {
        use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
        let host = cpal::default_host();
        let device = host.default_output_device().ok_or("no output device")?;
        let supported = device.default_output_config().map_err(|e| e.to_string())?;
        let format = supported.sample_format();
        let config = supported.config();
        let sr = config.sample_rate;
        let channels = config.channels as usize;
        let (tx, rx) = channel();
        let mut mixer = Mixer::new(bank, rx, sr);
        let err = |e| eprintln!("[audio] stream error: {e}");
        let stream = match format {
            cpal::SampleFormat::F32 => device
                .build_output_stream(config, move |out: &mut [f32], _| mixer.render(out, channels), err, None)
                .map_err(|e| e.to_string())?,
            cpal::SampleFormat::I16 => {
                // Sized up front so the callback never allocates (CoreAudio asks for a few
                // hundred to a few thousand frames at a time).
                let mut scratch = Vec::with_capacity(16_384 * channels);
                device
                    .build_output_stream(
                        config,
                        move |out: &mut [i16], _| {
                            scratch.resize(out.len(), 0.0);
                            mixer.render(&mut scratch, channels);
                            for (o, s) in out.iter_mut().zip(&scratch) {
                                *o = (s.clamp(-1.0, 1.0) * 32767.0) as i16;
                            }
                        },
                        err,
                        None,
                    )
                    .map_err(|e| e.to_string())?
            }
            f => return Err(format!("unsupported sample format {f:?}")),
        };
        stream.play().map_err(|e| e.to_string())?;
        Ok(Audio { tx: Some(tx), stream: Some(stream), enabled: true })
    }

    #[cfg(not(any(target_os = "ios", target_os = "macos")))]
    fn start(_bank: Bank) -> Result<Audio, String> {
        Err("unsupported platform".into())
    }

    fn send(&self, c: Cmd) {
        if let Some(tx) = &self.tx {
            let _ = tx.send(c);
        }
    }

    /// `pan` in -1..1, `pitch` multiplier (1 = original).
    pub fn play(&self, id: u16, gain: f32, pan: f32, pitch: f32) {
        if gain > 0.002 {
            self.send(Cmd::Play { id, gain, pan, pitch });
        }
    }

    pub fn set_volumes(&self, master: f32, sfx: f32, music: f32) {
        self.send(Cmd::Volumes { master, sfx, music });
    }

    /// `mood`: 0 = title/calm, 1 = in game.
    pub fn set_music(&self, intensity: f32, mood: u8) {
        self.send(Cmd::Music { intensity, mood });
    }

    pub fn stop_all(&self) {
        self.send(Cmd::StopAll);
    }

    /// Pause/resume the hardware stream (backgrounding, interruptions).
    pub fn set_active(&self, active: bool) {
        #[cfg(any(target_os = "ios", target_os = "macos"))]
        if let Some(s) = &self.stream {
            use cpal::traits::StreamTrait;
            let _ = if active { s.play() } else { s.pause() };
        }
        let _ = active;
    }
}

/// The game's mixer and music without an output device, for tools (the trailer's
/// soundtrack): queue commands, then pull interleaved samples.
pub struct OfflineMix {
    m: Mixer,
    tx: Sender<Cmd>,
}

impl OfflineMix {
    pub fn new(bank: Bank, sample_rate: u32) -> OfflineMix {
        let (tx, rx) = channel();
        OfflineMix { m: Mixer::new(bank, rx, sample_rate), tx }
    }
    pub fn play(&self, id: u16, gain: f32, pan: f32, pitch: f32) {
        let _ = self.tx.send(Cmd::Play { id, gain, pan, pitch });
    }
    pub fn set_music(&self, intensity: f32, mood: u8) {
        let _ = self.tx.send(Cmd::Music { intensity, mood });
    }
    pub fn set_volumes(&self, master: f32, sfx: f32, music: f32) {
        let _ = self.tx.send(Cmd::Volumes { master, sfx, music });
    }
    /// Jump to an intensity at once, so drums can come in exactly on a bar.
    pub fn set_music_now(&self, intensity: f32, mood: u8) {
        let _ = self.tx.send(Cmd::MusicNow { intensity, mood });
    }
    /// Hold the tempo (beats per minute), or let it follow intensity again (`None`).
    /// Held, beat n starts exactly at n * 60 / bpm seconds.
    pub fn lock_tempo(&self, bpm: Option<f32>) {
        let _ = self.tx.send(Cmd::Tempo(bpm));
    }
    /// Fill `out` (interleaved, `channels` per frame).
    pub fn render(&mut self, out: &mut [f32], channels: usize) {
        self.m.render(out, channels);
    }
}

struct Mixer {
    bank: Bank,
    rx: Receiver<Cmd>,
    voices: Vec<Voice>,
    step: f64,
    master: f32,
    sfx: f32,
    music_vol: f32,
    music: Music,
    clock: u32,
}

impl Mixer {
    fn new(bank: Bank, rx: Receiver<Cmd>, sr: u32) -> Mixer {
        Mixer {
            bank,
            rx,
            voices: Vec::with_capacity(MAX_VOICES),
            step: BANK_RATE as f64 / sr as f64,
            master: 0.9,
            sfx: 0.9,
            music_vol: 0.6,
            music: Music::new(sr as f32),
            clock: 0,
        }
    }

    fn command(&mut self, c: Cmd) {
        match c {
            Cmd::Play { id, gain, pan, pitch } => {
                let Some(snd) = self.bank.get(id as usize) else { return };
                // Count this sound's voices and find its oldest in one pass (no allocation:
                // this runs in the audio callback).
                let (mut same, mut oldest) = (0usize, None::<(u32, usize)>);
                for (i, v) in self.voices.iter().enumerate() {
                    if v.id == id {
                        same += 1;
                        // Last of equal ages wins, as `max_by_key` did.
                        if oldest.is_none_or(|(age, _)| v.age >= age) {
                            oldest = Some((v.age, i));
                        }
                    }
                }
                if same >= snd.max_instances.max(1) as usize {
                    // Steal the oldest instance of this sound.
                    if let Some((_, i)) = oldest {
                        self.voices.swap_remove(i);
                    }
                }
                if self.voices.len() >= MAX_VOICES {
                    if let Some(i) = (0..self.voices.len()).max_by_key(|&i| self.voices[i].age) {
                        self.voices.swap_remove(i);
                    }
                }
                let g = gain * snd.base_gain;
                let p = pan.clamp(-1.0, 1.0);
                // Equal-power pan.
                let a = (p + 1.0) * std::f32::consts::FRAC_PI_4;
                self.voices.push(Voice { id, pos: 0.0, rate: pitch.max(0.1) as f64, gl: g * a.cos(), gr: g * a.sin(), age: 0 });
            }
            Cmd::Volumes { master, sfx, music } => {
                self.master = master;
                self.sfx = sfx;
                self.music_vol = music;
            }
            Cmd::Music { intensity, mood } => {
                self.music.target = intensity.clamp(0.0, 1.0);
                self.music.mood = mood;
            }
            Cmd::MusicNow { intensity, mood } => {
                self.music.target = intensity.clamp(0.0, 1.0);
                self.music.intensity = self.music.target;
                self.music.mood = mood;
            }
            Cmd::Tempo(bpm) => self.music.tempo = bpm,
            Cmd::StopAll => self.voices.clear(),
        }
    }

    fn render(&mut self, out: &mut [f32], channels: usize) {
        while let Ok(c) = self.rx.try_recv() {
            self.command(c);
        }
        let channels = channels.max(1);
        let frames = out.len() / channels;
        let sfx = self.sfx * self.master;
        let mus = self.music_vol * self.master;
        // Mix voice by voice over short blocks on the stack: each voice's sample data,
        // gains and position stay in registers for the whole block instead of being
        // reloaded for every output sample.
        let mut done = 0;
        while done < frames {
            let n = (frames - done).min(MIX_BLOCK);
            let mut bl = [0.0f32; MIX_BLOCK];
            let mut br = [0.0f32; MIX_BLOCK];
            let mut i = 0;
            while i < self.voices.len() {
                let v = &mut self.voices[i];
                let data = &self.bank[v.id as usize].data[..];
                let (gl, gr, inc) = (v.gl, v.gr, v.rate * self.step);
                let mut pos = v.pos;
                let mut ended = false;
                for (l, r) in bl[..n].iter_mut().zip(&mut br[..n]) {
                    let p = pos as usize;
                    if p + 1 >= data.len() {
                        ended = true;
                        break;
                    }
                    let t = (pos - p as f64) as f32;
                    let s = data[p] + (data[p + 1] - data[p]) * t;
                    *l += s * gl;
                    *r += s * gr;
                    pos += inc;
                }
                v.pos = pos;
                if ended {
                    self.voices.swap_remove(i);
                } else {
                    i += 1;
                }
            }
            for f in 0..n {
                let (mut l, mut r) = (bl[f] * sfx, br[f] * sfx);
                if mus > 0.001 {
                    let (ml, mr) = self.music.sample();
                    l += ml * mus;
                    r += mr * mus;
                }
                let (l, r) = (soft_clip(l), soft_clip(r));
                let o = (done + f) * channels;
                match channels {
                    1 => out[o] = (l + r) * 0.5,
                    _ => {
                        out[o] = l;
                        out[o + 1] = r;
                        for c in 2..channels {
                            out[o + c] = 0.0;
                        }
                    }
                }
            }
            done += n;
        }
        for v in &mut self.voices {
            v.age += 1;
        }
        self.clock = self.clock.wrapping_add(1);
    }
}

#[inline]
fn soft_clip(x: f32) -> f32 {
    // Cheap tanh-ish limiter.
    let x = x.clamp(-3.0, 3.0);
    x * (27.0 + x * x) / (27.0 + 9.0 * x * x)
}

// ---------------------------------------------------------------- music

/// Procedural dark-ambient score in A minor: detuned saw pad through a
/// lowpass that opens with intensity, a pulsing bass, and drums that join as
/// threat rises. All state is a handful of floats; costs a few % of one core.
struct Music {
    sr: f32,
    /// Seconds since start. f64: an f32 sum of 1/48000 s steps drifts within seconds and stops
    /// advancing at about 512 s (the step is below half its precision there).
    t: f64,
    target: f32,
    intensity: f32,
    mood: u8,
    phases: [f32; 8],
    freqs: [f32; 8],
    lp_l: f32,
    lp_r: f32,
    bass_phase: f32,
    kick_t: f32,
    kick_phase: f32,
    hat_t: f32,
    tom_t: f32,
    tom_phase: f32,
    tom_f: f32,
    noise: u32,
    wind: f32,
    beat: u32,
    chord: usize,
    /// Fixed tempo for tools (the game leaves it `None`: tempo follows intensity).
    tempo: Option<f32>,
    /// Pad oscillator targets and bass frequency for `tones_for` (chord, mood); they only
    /// change with the chord, so the `powf`s run once per chord, not every sample.
    tones_for: Option<(usize, u8)>,
    targets: [f32; 8],
    bass_f: f32,
}

/// i - VI - III - V in A minor (semitones from A).
const CHORDS: [[i32; 3]; 4] = [[0, 3, 7], [-4, 0, 3], [3, 7, 10], [-5, -1, 2]];

impl Music {
    fn new(sr: f32) -> Music {
        Music {
            sr,
            t: 0.0,
            target: 0.1,
            intensity: 0.1,
            mood: 0,
            phases: [0.0; 8],
            freqs: [110.0; 8],
            lp_l: 0.0,
            lp_r: 0.0,
            bass_phase: 0.0,
            kick_t: 10.0,
            kick_phase: 0.0,
            hat_t: 10.0,
            tom_t: 10.0,
            tom_phase: 0.0,
            tom_f: 100.0,
            noise: 0x1234_5678,
            wind: 0.0,
            beat: 0,
            chord: 0,
            tempo: None,
            tones_for: None,
            targets: [0.0; 8],
            bass_f: 0.0,
        }
    }

    #[inline]
    fn rnd(&mut self) -> f32 {
        self.noise ^= self.noise << 13;
        self.noise ^= self.noise >> 17;
        self.noise ^= self.noise << 5;
        (self.noise as f32 / u32::MAX as f32) * 2.0 - 1.0
    }

    fn sample(&mut self) -> (f32, f32) {
        let dt = 1.0 / self.sr;
        self.t += dt as f64;
        self.intensity += (self.target - self.intensity) * (dt / 3.0);
        let k = self.intensity;
        let bpm = self.tempo.unwrap_or(80.0 + 30.0 * k);
        let beat_len = 60.0 / bpm;
        let beat = (self.t / (beat_len as f64 * 0.5)) as u32; // eighth notes
        if beat != self.beat {
            self.beat = beat;
            let eighth = beat % 8;
            // Chord every 2 bars (16 eighths).
            if beat.is_multiple_of(16) {
                self.chord = (self.chord + 1) % CHORDS.len();
            }
            if k > 0.35 && (eighth == 0 || eighth == 4 || (k > 0.75 && eighth == 6)) {
                self.kick_t = 0.0;
                self.kick_phase = 0.0;
            }
            if k > 0.55 && eighth % 2 == 1 {
                self.hat_t = 0.0;
            }
            if k > 0.8 && beat % 16 >= 13 {
                self.tom_t = 0.0;
                self.tom_f = 140.0 - (beat % 16 - 13) as f32 * 25.0;
            }
        }
        // Pad: 3 chord tones x 2 detuned oscillators, plus root an octave down.
        if self.tones_for != Some((self.chord, self.mood)) {
            self.tones_for = Some((self.chord, self.mood));
            let ch = CHORDS[self.chord];
            let base = if self.mood == 0 { 110.0 } else { 98.0 };
            for (i, &semi) in ch.iter().enumerate() {
                let f = base * 2f32.powf(semi as f32 / 12.0);
                self.targets[i * 2] = f * 1.003;
                self.targets[i * 2 + 1] = f * 0.997;
            }
            self.targets[6] = base * 2f32.powf(ch[0] as f32 / 12.0) * 0.5;
            self.targets[7] = self.targets[6] * 1.5;
            self.bass_f = base * 2f32.powf(ch[0] as f32 / 12.0) * 0.5;
        }
        let targets = self.targets;
        let (mut l, mut r) = (0.0, 0.0);
        for i in 0..8 {
            // Glide between chords.
            self.freqs[i] += (targets[i] - self.freqs[i]) * (dt * 2.0);
            self.phases[i] = (self.phases[i] + self.freqs[i] * dt).fract();
            let saw = self.phases[i] * 2.0 - 1.0;
            if i % 2 == 0 {
                l += saw;
            } else {
                r += saw;
            }
        }
        // Lowpass opens with intensity; slow breathing LFO.
        let lfo = 0.5 + 0.5 * ((self.t * 0.15).fract() as f32 * std::f32::consts::TAU).sin();
        let cutoff = 250.0 + 900.0 * k + 250.0 * lfo;
        let a = 1.0 - (-std::f32::consts::TAU * cutoff * dt).exp();
        self.lp_l += (l - self.lp_l) * a;
        self.lp_r += (r - self.lp_r) * a;
        let pad = 0.06 + 0.03 * k;
        let (mut ol, mut or) = (self.lp_l * pad, self.lp_r * pad);

        // Bass pulse.
        if k > 0.25 {
            let bf = self.bass_f;
            self.bass_phase = (self.bass_phase + bf * dt).fract();
            let env = 1.0 - (self.t / (beat_len as f64 * 0.5)).fract() as f32;
            let b = (self.bass_phase * std::f32::consts::TAU).sin() * env * env * 0.12 * ((k - 0.25) / 0.75);
            ol += b;
            or += b;
        }
        // Kick: pitch-swept sine.
        if self.kick_t < 0.35 {
            let f = 45.0 + 90.0 * (-self.kick_t * 30.0).exp();
            self.kick_phase += f * dt;
            let s = (self.kick_phase * std::f32::consts::TAU).sin() * (-self.kick_t * 9.0).exp() * 0.35;
            ol += s;
            or += s;
            self.kick_t += dt;
        }
        // Hat: noise burst.
        if self.hat_t < 0.06 {
            let n = self.rnd() * (-self.hat_t * 80.0).exp() * 0.05;
            ol += n * 0.7;
            or += n;
            self.hat_t += dt;
        }
        // Toms.
        if self.tom_t < 0.4 {
            self.tom_phase += self.tom_f * (1.0 - self.tom_t) * dt;
            let s = (self.tom_phase * std::f32::consts::TAU).sin() * (-self.tom_t * 8.0).exp() * 0.22;
            ol += s * 0.8;
            or += s;
            self.tom_t += dt;
        }
        // Wind bed.
        let n = self.rnd();
        self.wind += (n - self.wind) * 0.02;
        let gust = 0.5 + 0.5 * ((self.t * 0.07).fract() as f32 * std::f32::consts::TAU).sin();
        ol += self.wind * 0.08 * gust;
        or += self.wind * 0.08 * (1.0 - gust * 0.5);
        (ol, or)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bank() -> Bank {
        let mut tone = vec![0.0f32; 4410];
        for (i, s) in tone.iter_mut().enumerate() {
            *s = (i as f32 * 0.05).sin() * 0.5;
        }
        Arc::new(vec![Sound { data: tone, max_instances: 2, base_gain: 1.0 }])
    }

    #[test]
    fn mixer_renders_sound_and_music_without_nan() {
        let (tx, rx) = channel();
        let mut m = Mixer::new(bank(), rx, 48_000);
        tx.send(Cmd::Music { intensity: 1.0, mood: 1 }).unwrap();
        for _ in 0..10 {
            tx.send(Cmd::Play { id: 0, gain: 1.0, pan: 0.3, pitch: 1.0 }).unwrap();
        }
        let mut buf = vec![0.0f32; 48_000 * 2];
        m.render(&mut buf, 2);
        assert!(buf.iter().all(|s| s.is_finite() && s.abs() <= 1.0));
        let rms = (buf.iter().map(|s| s * s).sum::<f32>() / buf.len() as f32).sqrt();
        assert!(rms > 0.01, "audible output, rms {rms}");
        // Instance cap: only 2 voices of sound 0 survive.
        assert!(m.voices.iter().filter(|v| v.id == 0).count() <= 2);
    }

    #[test]
    fn music_keeps_time_after_an_hour() {
        // The clock once was f32: it ran fast after ~4 minutes and stopped at ~8.5, so the drums went quiet.
        let (tx, rx) = channel();
        let mut m = Mixer::new(bank(), rx, 48_000);
        tx.send(Cmd::Tempo(Some(100.0))).unwrap();
        tx.send(Cmd::MusicNow { intensity: 1.0, mood: 0 }).unwrap();
        m.music.t = 3600.0;
        let mut buf = vec![0.0f32; 4_800 * 2 * 31];
        m.render(&mut buf, 2);
        // 3.1 s at 100 bpm (an eighth is 0.3 s): eighth 12000 at 3600 s, 12010 from 3603 s.
        assert_eq!(m.music.beat, 12010);
    }

    #[test]
    fn mixer_full_load_is_cheap() {
        // 40 voices of 1 s sounds, 4 new plays per block, music at full intensity.
        let tone: Vec<f32> = (0..44_100).map(|i| (i as f32 * 0.05).sin() * 0.5).collect();
        let bank: Bank = Arc::new((0..8).map(|_| Sound { data: tone.clone(), max_instances: 8, base_gain: 1.0 }).collect());
        let (tx, rx) = channel();
        let mut m = Mixer::new(bank, rx, 48_000);
        tx.send(Cmd::MusicNow { intensity: 1.0, mood: 1 }).unwrap();
        let mut buf = vec![0.0f32; 512 * 2];
        let t = std::time::Instant::now();
        for b in 0..48_000 * 10 / 512 {
            for k in 0..4 {
                tx.send(Cmd::Play { id: ((b + k) % 8) as u16, gain: 0.5, pan: 0.2, pitch: 1.0 + k as f32 * 0.1 }).unwrap();
            }
            m.render(&mut buf, 2);
            assert!(buf.iter().all(|s| s.is_finite()));
        }
        let secs = t.elapsed().as_secs_f64();
        assert_eq!(m.voices.len(), MAX_VOICES);
        assert!(secs < 1.0, "10s of audio took {secs:.3}s");
        eprintln!("mixer, 40 voices + music: 10s audio in {:.1} ms ({:.2}% of one core)", secs * 1000.0, secs * 10.0);
    }

    #[test]
    fn mixer_is_cheap() {
        let (tx, rx) = channel();
        let mut m = Mixer::new(bank(), rx, 48_000);
        tx.send(Cmd::Music { intensity: 1.0, mood: 1 }).unwrap();
        let mut buf = vec![0.0f32; 512 * 2];
        let t = std::time::Instant::now();
        let blocks = 48_000 * 10 / 512;
        for b in 0..blocks {
            if b % 4 == 0 {
                let _ = tx.send(Cmd::Play { id: 0, gain: 0.5, pan: 0.0, pitch: 1.0 });
            }
            m.render(&mut buf, 2);
        }
        let secs = t.elapsed().as_secs_f64();
        // 10 s of audio must render in well under 10% of real time.
        assert!(secs < 1.0, "10s of audio took {secs:.3}s");
        eprintln!("mixer: 10s audio in {:.1} ms ({:.2}% of one core)", secs * 1000.0, secs * 10.0);
    }
}

