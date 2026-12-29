//! Audio: a small real-time mixer on top of cpal (CoreAudio on Apple).
//!
//! - Sounds are mono f32 buffers at `BANK_RATE`, generated procedurally at
//!   startup by the game (no asset files).
//! - The game thread sends commands over a bounded, preallocated channel; the audio
//!   callback drains them, so the callback never blocks on a lock, allocates or frees.
//!   (An unbounded `mpsc` channel frees a block every 31 messages on the receiving side.)
//! - Voice stealing with a per-sound instance cap keeps 20 rifles firing at
//!   once from turning into noise (and bounds CPU).
//! - Procedural music runs inside the callback and follows an `intensity`
//!   parameter the game sets from what's happening (calm, wave incoming, fight).
//! - Sounds and music can also come from files ([`Clip`]: WAV, and FLAC with feature
//!   `flac`), mono or stereo, at any sample rate. Clips are added at run time
//!   (`Audio::add_clip`), and music tracks loop and crossfade (`Audio::play_music`).
//!   The procedural score is one of the music sources, and the one playing at start.
//! - One dialogue line plays at a time on its own bus (`Audio::say`); its loudness is
//!   published for lip-sync and the music ducks under it.
//! - Games can write their own sound in code ([`Source`]: engine drones, adaptive scores)
//!   and loop clips with gliding gain and pitch ([`Looper`]); both run in the callback.
//!
//! Music from files is decoded into memory (16-bit), not streamed. Measured on an M-series
//! Mac with Hivebreakers' tracks (53 s and 38 s, 44.1 kHz stereo): 9.4 + 6.8 MB decoded
//! (10.2 + 7.4 MB resampled to 48 kHz) against 1.6 + 1.8 MB as FLAC; decoding takes 33 and
//! 24 ms, resampling 87 and 62 ms, once, on a worker thread. A game that keeps only the
//! playing track loaded holds about 10 MB a minute of music. Streaming would save that but
//! needs a decoder thread and a lock-free ring feeding the callback; not worth it at this size.

use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::mpsc::{sync_channel, Receiver, SyncSender};
use std::sync::{Arc, Mutex};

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

/// Clips the mixer can hold at once (its table is allocated up front).
pub const MAX_CLIPS: usize = 1024;
/// Music sources sounding at once (the new track and those still fading out).
const MAX_TRACKS: usize = 4;

pub use crate::audio_stream::{MusicStream, StreamHandle};

/// Sources playing at once (`Audio::add_source`; the table is allocated up front).
pub const MAX_SOURCES: usize = 32;

/// Sound made in code, mixed on the audio thread: engine drones, a game's own adaptive
/// score, synthesized ambience. Add one with [`Audio::add_source`] and steer it with
/// [`Audio::set_param`].
///
/// `render` runs in the audio callback: it must not allocate, lock, do I/O or block.
/// Allocate everything in the constructor; the box is dropped on the game thread.
pub trait Source: Send + 'static {
    /// Add `l.len()` frames into `l` and `r` (they already hold other sound), at `rate` Hz.
    fn render(&mut self, l: &mut [f32], r: &mut [f32], rate: u32);
    /// A value sent with [`Audio::set_param`]. What `param` means is up to the source.
    fn set_param(&mut self, param: u16, value: f32) {
        let _ = (param, value);
    }
}

/// Where a [`Source`] plays: the effects bus (effects volume) or the music bus (music
/// volume, ducked under dialogue).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Bus {
    Sfx,
    Music,
}

/// A source added with [`Audio::add_source`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct SourceId(pub u32);

/// A clip looped forever whose gain, pitch and pan glide to the values set with
/// [`Audio::set_param`]: engines, wind, rain, crowds. Starts silent (gain 0).
pub struct Looper {
    clip: Arc<Clip>,
    pos: f64,
    gain: [f32; 2],
    pitch: [f32; 2],
    pan: [f32; 2],
    glide: f32,
}

impl Looper {
    /// Param: loudness 0.. (glides).
    pub const GAIN: u16 = 0;
    /// Param: speed multiplier, 1 = as recorded (glides).
    pub const PITCH: u16 = 1;
    /// Param: -1 (left) to 1 (right) (glides).
    pub const PAN: u16 = 2;

    pub fn new(clip: impl Into<Arc<Clip>>) -> Looper {
        Looper { clip: clip.into(), pos: 0.0, gain: [0.0; 2], pitch: [1.0; 2], pan: [0.0; 2], glide: 0.08 }
    }

    /// Seconds for gain, pitch and pan to get most of the way (63%) to a new value
    /// (default 0.08).
    pub fn glide(mut self, secs: f32) -> Looper {
        self.glide = secs.max(0.0);
        self
    }

    /// Start at this gain instead of silent.
    pub fn gain(mut self, gain: f32) -> Looper {
        self.gain = [gain.max(0.0); 2];
        self
    }
}

impl Source for Looper {
    fn render(&mut self, l: &mut [f32], r: &mut [f32], rate: u32) {
        let data = &self.clip.samples[..];
        let ch = self.clip.channels.max(1) as usize;
        let frames = data.len() / ch;
        if frames < 2 {
            return;
        }
        let k = if self.glide > 0.0 { 1.0 - (-1.0 / (self.glide * rate as f32)).exp() } else { 1.0 };
        let step = self.clip.rate as f64 / rate.max(1) as f64;
        let mut pos = self.pos;
        for (lo, ro) in l.iter_mut().zip(r.iter_mut()) {
            self.gain[0] += (self.gain[1] - self.gain[0]) * k;
            self.pitch[0] += (self.pitch[1] - self.pitch[0]) * k;
            self.pan[0] += (self.pan[1] - self.pan[0]) * k;
            if self.gain[0] < 1e-5 && self.gain[1] == 0.0 {
                continue;
            }
            let p = pos as usize % (frames - 1);
            let t = (pos - pos.floor()) as f32;
            let (a, b) = if ch == 2 {
                let m = |i: usize| (data[i * 2] as f32 + data[i * 2 + 1] as f32) * 0.5;
                (m(p), m(p + 1))
            } else {
                (data[p] as f32, data[p + 1] as f32)
            };
            let v = (a + (b - a) * t) / 32768.0 * self.gain[0];
            let ang = (self.pan[0].clamp(-1.0, 1.0) + 1.0) * std::f32::consts::FRAC_PI_4;
            *lo += v * ang.cos() * std::f32::consts::SQRT_2;
            *ro += v * ang.sin() * std::f32::consts::SQRT_2;
            pos += step * self.pitch[0].max(0.01) as f64;
            if pos >= (frames - 1) as f64 {
                pos -= (frames - 1) as f64;
            }
        }
        self.pos = pos;
    }

    fn set_param(&mut self, param: u16, value: f32) {
        if !value.is_finite() {
            return;
        }
        match param {
            Self::GAIN => self.gain[1] = value.max(0.0),
            Self::PITCH => self.pitch[1] = value.max(0.01),
            Self::PAN => self.pan[1] = value.clamp(-1.0, 1.0),
            _ => {}
        }
    }
}

/// Published by the audio thread: is a dialogue line playing, and how loud is it now.
#[derive(Default)]
struct Meter {
    playing: AtomicBool,
    /// f32 bits, 0..1.
    level: AtomicU32,
    /// f32 bits: seconds from a callback to its first sample being heard.
    latency: AtomicU32,
}

impl Meter {
    fn note_latency(&self, info: &cpal::OutputCallbackInfo) {
        let t = info.timestamp();
        let secs = t.playback.duration_since(t.callback).as_secs_f32();
        self.latency.store(secs.clamp(0.0, 1.0).to_bits(), Ordering::Relaxed);
    }
}

/// A clip added with [`Audio::add_clip`] (or [`OfflineMix::add_clip`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ClipId(pub u32);

/// What the music bus plays (`Audio::play_music`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MusicSource {
    /// The procedural score (`set_music` sets its intensity and mood). Plays at start.
    Synth,
    /// A clip, looped or once.
    Clip { id: ClipId, looped: bool },
    Silence,
}

/// Decoded audio: interleaved 16-bit samples, mono or stereo, at `rate`.
#[derive(Clone, Debug, PartialEq)]
pub struct Clip {
    /// 1 or 2.
    pub channels: u8,
    pub rate: u32,
    pub samples: Vec<i16>,
}

impl Clip {
    /// From interleaved float samples in -1..1 (clamped).
    pub fn from_f32(channels: u8, rate: u32, samples: &[f32]) -> Clip {
        assert!(channels == 1 || channels == 2, "mono or stereo");
        Clip { channels, rate, samples: samples.iter().map(|&v| f32_to_i16(v)).collect() }
    }

    /// Frames (samples per channel).
    pub fn frames(&self) -> usize {
        self.samples.len() / self.channels.max(1) as usize
    }

    pub fn duration(&self) -> f32 {
        self.frames() as f32 / self.rate.max(1) as f32
    }

    /// Bytes of sample data.
    pub fn bytes(&self) -> usize {
        self.samples.len() * 2
    }

    /// WAV or FLAC, by the file's first bytes.
    pub fn decode(bytes: &[u8]) -> Result<Clip, String> {
        if bytes.starts_with(b"RIFF") || bytes.starts_with(b"RIFX") {
            return Self::from_wav(bytes);
        }
        if bytes.starts_with(b"fLaC") {
            #[cfg(feature = "flac")]
            return Self::from_flac(bytes);
            #[cfg(not(feature = "flac"))]
            return Err("FLAC needs palmkiln's `flac` feature".into());
        }
        if bytes.starts_with(b"OggS") {
            #[cfg(feature = "ogg")]
            return Self::from_ogg(bytes);
            #[cfg(not(feature = "ogg"))]
            return Err("Ogg Vorbis needs palmkiln's `ogg` feature".into());
        }
        Err("not a WAV, FLAC or Ogg Vorbis file".into())
    }

    /// An Ogg Vorbis file (feature `ogg`), trimmed to its last granule position so a loop
    /// has no padding at the end. Channels past the second are dropped. About 10x smaller
    /// than FLAC for music; decode it on a worker thread (a 3-minute track takes a few
    /// hundred milliseconds).
    #[cfg(feature = "ogg")]
    pub fn from_ogg(bytes: &[u8]) -> Result<Clip, String> {
        let mut r = lewton::inside_ogg::OggStreamReader::new(std::io::Cursor::new(bytes)).map_err(|e| format!("Ogg: {e}"))?;
        let ch = r.ident_hdr.audio_channels as usize;
        let rate = r.ident_hdr.audio_sample_rate;
        if ch == 0 {
            return Err("Ogg: no channels".into());
        }
        let out_ch = ch.min(2);
        let mut samples = Vec::new();
        while let Some(packet) = r.read_dec_packet_itl().map_err(|e| format!("Ogg: {e}"))? {
            if out_ch == ch {
                samples.extend_from_slice(&packet);
            } else {
                for frame in packet.chunks_exact(ch) {
                    samples.extend_from_slice(&frame[..out_ch]);
                }
            }
        }
        if let Some(end) = r.get_last_absgp() {
            samples.truncate((end as usize).saturating_mul(out_ch).min(samples.len()));
        }
        Ok(Clip { channels: out_ch as u8, rate, samples })
    }

    /// A RIFF WAVE file: PCM 8, 16, 24 or 32-bit, or float 32 or 64-bit, including
    /// `WAVE_FORMAT_EXTENSIBLE`. Channels past the second are dropped; 24 and 32-bit samples are
    /// rounded to 16 bits.
    pub fn from_wav(bytes: &[u8]) -> Result<Clip, String> {
        if bytes.len() < 12 || &bytes[0..4] != b"RIFF" || &bytes[8..12] != b"WAVE" {
            return Err("not a RIFF WAVE file".into());
        }
        let u16le = |b: &[u8], o: usize| u16::from_le_bytes([b[o], b[o + 1]]);
        let u32le = |b: &[u8], o: usize| u32::from_le_bytes([b[o], b[o + 1], b[o + 2], b[o + 3]]);
        let mut fmt: Option<(u16, u16, u32, u16, u16)> = None;
        let mut data: Option<&[u8]> = None;
        let mut o = 12;
        while o + 8 <= bytes.len() {
            let id = &bytes[o..o + 4];
            // Streamed WAVs leave sizes at 0 or 0xFFFFFFFF; clamp to the file.
            let size = (u32le(bytes, o + 4) as usize).min(bytes.len() - o - 8);
            let body = &bytes[o + 8..o + 8 + size];
            match id {
                b"fmt " if size >= 16 => {
                    let mut tag = u16le(body, 0);
                    if tag == 0xFFFE && size >= 26 {
                        tag = u16le(body, 24); // first two bytes of the subformat GUID
                    }
                    fmt = Some((tag, u16le(body, 2), u32le(body, 4), u16le(body, 12), u16le(body, 14)));
                }
                b"data" => data = Some(body),
                _ => {}
            }
            o += 8 + size + (size & 1);
        }
        let (tag, channels, rate, align, bits) = fmt.ok_or("WAV without a fmt chunk")?;
        let data = data.ok_or("WAV without a data chunk")?;
        let ch = channels as usize;
        let bps = (bits as usize).div_ceil(8);
        if ch == 0 || rate == 0 || bps == 0 || (align as usize) < ch * bps {
            return Err(format!("bad WAV format: {channels} channels, {rate} Hz, {bits} bits"));
        }
        let sample: fn(&[u8]) -> i16 = match (tag, bits) {
            (1, 8) => |b| ((b[0] as i16) - 128) << 8,
            (1, 16) => |b| i16::from_le_bytes([b[0], b[1]]),
            (1, 24) => |b| round_to_i16(i32::from_le_bytes([0, b[0], b[1], b[2]]) >> 8, 24),
            (1, 32) => |b| round_to_i16(i32::from_le_bytes([b[0], b[1], b[2], b[3]]), 32),
            (3, 32) => |b| f32_to_i16(f32::from_le_bytes([b[0], b[1], b[2], b[3]])),
            (3, 64) => |b| f32_to_i16(f64::from_le_bytes([b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7]]) as f32),
            _ => return Err(format!("unsupported WAV encoding: format {tag}, {bits} bits")),
        };
        let out_ch = ch.min(2);
        let frames = data.len() / align as usize;
        let mut samples = Vec::with_capacity(frames * out_ch);
        for f in 0..frames {
            let fr = &data[f * align as usize..];
            for c in 0..out_ch {
                samples.push(sample(&fr[c * bps..]));
            }
        }
        Ok(Clip { channels: out_ch as u8, rate, samples })
    }

    /// A FLAC file (feature `flac`, decoded with claxon). Channels past the second are dropped.
    #[cfg(feature = "flac")]
    pub fn from_flac(bytes: &[u8]) -> Result<Clip, String> {
        let mut r = claxon::FlacReader::new(std::io::Cursor::new(bytes)).map_err(|e| format!("FLAC: {e}"))?;
        let info = r.streaminfo();
        let (ch, bits) = (info.channels, info.bits_per_sample);
        if ch == 0 || !(4..=32).contains(&bits) {
            return Err(format!("FLAC: {ch} channels, {bits} bits"));
        }
        let out_ch = ch.min(2);
        let mut samples = Vec::with_capacity((info.samples.unwrap_or(0) as usize).min(1 << 24) * out_ch as usize);
        let mut blocks = r.blocks();
        let mut buf = Vec::new();
        while let Some(block) = blocks.read_next_or_eof(buf).map_err(|e| format!("FLAC: {e}"))? {
            let n = block.duration();
            if out_ch == 2 {
                let (l, rr) = (block.channel(0), block.channel(1));
                for i in 0..n as usize {
                    samples.push(round_to_i16(l[i], bits));
                    samples.push(round_to_i16(rr[i], bits));
                }
            } else {
                samples.extend(block.channel(0)[..n as usize].iter().map(|&v| round_to_i16(v, bits)));
            }
            buf = block.into_buffer();
        }
        Ok(Clip { channels: out_ch as u8, rate: info.sample_rate, samples })
    }

    /// The clip at another sample rate, through a windowed-sinc filter (32 taps, Blackman
    /// window, 512 interpolated phases; cutoff just under the lower Nyquist rate). Use it
    /// once, off the main thread, for music at another rate than `Audio::sample_rate`: the
    /// mixer's own per-voice resampling is linear, which dulls the top octave (-3.4 dB at
    /// 15 kHz from 44.1 kHz) and is meant for effects and pitch changes.
    pub fn resampled(&self, rate: u32) -> Clip {
        if rate == self.rate || self.samples.is_empty() || rate == 0 {
            return Clip { rate: if rate == 0 { self.rate } else { rate }, ..self.clone() };
        }
        let ch = self.channels.max(1) as usize;
        let frames = self.frames();
        let ratio = rate as f64 / self.rate as f64;
        let out_frames = ((frames as f64) * ratio).round() as usize;
        let table = SincTable::new((ratio.min(1.0) * 0.95) as f32);
        let step = 1.0 / ratio;
        let mut out = Vec::with_capacity(out_frames * ch);
        let half = (TAPS / 2) as isize;
        for o in 0..out_frames {
            let src = o as f64 * step;
            let base = src.floor() as isize;
            let frac = (src - base as f64) as f32;
            let w = table.weights(frac);
            for c in 0..ch {
                let mut acc = 0.0f32;
                for (t, &wt) in w.iter().enumerate() {
                    let i = base + t as isize - half + 1;
                    if i >= 0 && (i as usize) < frames {
                        acc += self.samples[i as usize * ch + c] as f32 * wt;
                    }
                }
                out.push(acc.round().clamp(-32768.0, 32767.0) as i16);
            }
        }
        Clip { channels: self.channels, rate, samples: out }
    }
}

const TAPS: usize = 32;
const PHASES: usize = 512;

/// Windowed-sinc weights for fractional positions 0..1 (`PHASES + 1` rows of `TAPS`).
struct SincTable {
    rows: Vec<[f32; TAPS]>,
}

impl SincTable {
    /// `cutoff` as a fraction of the input's Nyquist rate.
    fn new(cutoff: f32) -> SincTable {
        let half = (TAPS / 2) as f32;
        let rows = (0..=PHASES)
            .map(|p| {
                let frac = p as f32 / PHASES as f32;
                let mut row = [0.0f32; TAPS];
                let mut sum = 0.0;
                for (t, w) in row.iter_mut().enumerate() {
                    // Tap t sits at input sample base + t - half + 1; x is its distance.
                    let x = t as f32 - half + 1.0 - frac;
                    let sinc = if x.abs() < 1e-6 { 1.0 } else { (std::f32::consts::PI * cutoff * x).sin() / (std::f32::consts::PI * cutoff * x) };
                    let n = (x + half) / (2.0 * half); // 0..1 across the window
                    let win = if (0.0..=1.0).contains(&n) {
                        0.42 - 0.5 * (std::f32::consts::TAU * n).cos() + 0.08 * (2.0 * std::f32::consts::TAU * n).cos()
                    } else {
                        0.0
                    };
                    *w = sinc * win;
                    sum += *w;
                }
                // Unity gain at DC.
                for w in &mut row {
                    *w /= sum;
                }
                row
            })
            .collect();
        SincTable { rows }
    }

    fn weights(&self, frac: f32) -> [f32; TAPS] {
        let f = frac * PHASES as f32;
        let i = (f as usize).min(PHASES - 1);
        let t = f - i as f32;
        let (a, b) = (&self.rows[i], &self.rows[i + 1]);
        let mut w = [0.0; TAPS];
        for k in 0..TAPS {
            w[k] = a[k] + (b[k] - a[k]) * t;
        }
        w
    }
}

#[inline]
fn f32_to_i16(v: f32) -> i16 {
    (v.clamp(-1.0, 1.0) * 32767.0).round() as i16
}

/// A `bits`-bit integer sample to 16 bits, rounded.
#[inline]
fn round_to_i16(v: i32, bits: u32) -> i16 {
    if bits <= 16 {
        return (v << (16 - bits)) as i16;
    }
    let shift = bits - 16;
    (((v as i64) + (1i64 << (shift - 1))) >> shift).clamp(-32768, 32767) as i16
}

struct ClipSlot {
    clip: Arc<Clip>,
    max_instances: u8,
    base_gain: f32,
}

enum Cmd {
    Play { id: u16, gain: f32, pan: f32, pitch: f32 },
    AddClip { id: u32, clip: Arc<Clip>, max_instances: u8, base_gain: f32 },
    RemoveClip(u32),
    PlayClip { id: u32, gain: f32, pan: f32, pitch: f32 },
    PlayMusic { src: MusicSource, fade: f32, gain: f32 },
    Volumes { master: f32, sfx: f32, music: f32 },
    Music { intensity: f32, mood: u8 },
    /// Tools only: jump to an intensity at once (no glide).
    MusicNow { intensity: f32, mood: u8 },
    /// Tools only: hold the tempo, so beats fall on a known grid.
    Tempo(Option<f32>),
    StopAll,
    Say { id: u32, gain: f32 },
    StopVoice,
    VoiceVolume(f32),
    Duck(f32),
    AddSource { id: u32, src: Box<dyn Source>, bus: Bus },
    RemoveSource(u32),
    Param { id: u32, param: u16, value: f32 },
    Effects { bus: usize, fx: crate::audio_fx::Effects, reverb: Option<Box<crate::audio_fx::Reverb>> },
}

/// What a voice plays: a bank sound or a clip.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Src {
    Bank(u16),
    Clip(u32),
}

#[derive(Clone, Copy)]
struct Voice {
    src: Src,
    pos: f64,
    /// Source frames per output frame (pitch times the rate ratio).
    inc: f64,
    gl: f32,
    gr: f32,
    age: u32,
}

/// A music source sounding on the music bus, fading towards `target`.
#[derive(Clone, Copy)]
struct Track {
    src: MusicSource,
    pos: f64,
    /// Fade position 0..1 (equal-power gain `sin(fade * pi / 2)`) and change per output frame.
    fade: f32,
    target: f32,
    speed: f32,
    gain: f32,
}

/// Clip ids handed out on the game side, so adding a clip needs no reply from the callback.
#[derive(Default)]
struct ClipIds {
    next: u32,
    free: Vec<u32>,
}

impl ClipIds {
    fn alloc(&mut self) -> Option<u32> {
        self.alloc_below(MAX_CLIPS as u32)
    }

    fn alloc_below(&mut self, max: u32) -> Option<u32> {
        self.free.pop().or_else(|| (self.next < max).then(|| {
            self.next += 1;
            self.next - 1
        }))
    }

    fn release(&mut self, id: u32) -> bool {
        if id < self.next && !self.free.contains(&id) {
            self.free.push(id);
            true
        } else {
            false
        }
    }
}

/// What the audio thread hands back to the game thread to free.
struct Freed {
    clips: Receiver<Arc<Clip>>,
    sources: Receiver<Box<dyn Source>>,
}

impl Freed {
    fn collect(&self) {
        while self.clips.try_recv().is_ok() {}
        while self.sources.try_recv().is_ok() {}
    }
}

/// Commands the channel holds before the game thread keeps the rest in `overflow`.
const CMD_QUEUE: usize = 4096;

pub struct Audio {
    tx: Option<SyncSender<Cmd>>,
    /// Commands that didn't fit in the channel, sent first by the next `send`, in order.
    overflow: Mutex<std::collections::VecDeque<Cmd>>,
    /// Clips and sources the callback let go of, dropped here rather than on the audio thread.
    freed: Option<Freed>,
    ids: Mutex<ClipIds>,
    source_ids: Mutex<ClipIds>,
    /// Buses that have been sent a reverb's delay lines (they're made once per bus).
    reverbs: Mutex<[bool; 4]>,
    meter: Arc<Meter>,
    rate: u32,
    #[cfg(any(target_os = "ios", target_os = "macos"))]
    stream: Option<cpal::Stream>,
    pub enabled: bool,
}

impl Audio {
    /// Start output. Falls back to a silent no-op if there's no device, or when
    /// `PK_MUTE` is set (automated captures and tests).
    pub fn new(bank: Bank) -> Audio {
        Self::with_music(bank, MusicSource::Synth)
    }

    /// Start output with `music` on the music bus from the first sample:
    /// `MusicSource::Silence` for a game with its own score (a `Source` on `Bus::Music`
    /// or clips), so the built-in score never sounds. A `Clip` source starts silent (no
    /// clip is loaded yet); call `play_music` once it is added.
    pub fn with_music(bank: Bank, music: MusicSource) -> Audio {
        let started = if crate::platform::engine_env("MUTE").is_some() {
            Err(format!("{}_MUTE is set", crate::platform::config().env_prefix))
        } else {
            Self::start(bank, music)
        };
        match started {
            Ok(a) => a,
            Err(e) => {
                eprintln!("[audio] disabled: {e}");
                Audio {
                    tx: None,
                    overflow: Mutex::new(std::collections::VecDeque::new()),
                    freed: None,
                    ids: Mutex::new(ClipIds::default()),
                    source_ids: Mutex::new(ClipIds::default()),
                    reverbs: Mutex::new([false; 4]),
                    meter: Arc::new(Meter::default()),
                    rate: 48_000,
                    #[cfg(any(target_os = "ios", target_os = "macos"))]
                    stream: None,
                    enabled: false,
                }
            }
        }
    }

    #[cfg(any(target_os = "ios", target_os = "macos"))]
    fn start(bank: Bank, music: MusicSource) -> Result<Audio, String> {
        use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
        let host = cpal::default_host();
        let device = host.default_output_device().ok_or("no output device")?;
        let supported = device.default_output_config().map_err(|e| e.to_string())?;
        let format = supported.sample_format();
        let config = supported.config();
        let sr = config.sample_rate;
        let channels = config.channels as usize;
        let (tx, rx) = sync_channel(CMD_QUEUE);
        let (mut mixer, freed) = Mixer::new(bank, rx, sr);
        mixer.start_music(music);
        let meter = mixer.meter.clone();
        let clock = meter.clone();
        let err = |e| eprintln!("[audio] stream error: {e}");
        let stream = match format {
            cpal::SampleFormat::F32 => device
                .build_output_stream(config, move |out: &mut [f32], info| {
                    clock.note_latency(info);
                    mixer.render(out, channels)
                }, err, None)
                .map_err(|e| e.to_string())?,
            cpal::SampleFormat::I16 => {
                // Sized up front so the callback never allocates (CoreAudio asks for a few
                // hundred to a few thousand frames at a time).
                let mut scratch = vec![0.0f32; 16_384 * channels];
                device
                    .build_output_stream(
                        config,
                        move |out: &mut [i16], info| {
                            clock.note_latency(info);
                            // In pieces the size of `scratch`, so a larger request than
                            // expected never makes the callback allocate.
                            for chunk in out.chunks_mut(scratch.len()) {
                                let s = &mut scratch[..chunk.len()];
                                mixer.render(s, channels);
                                for (o, v) in chunk.iter_mut().zip(s.iter()) {
                                    *o = (v.clamp(-1.0, 1.0) * 32767.0) as i16;
                                }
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
        Ok(Audio {
            tx: Some(tx),
            overflow: Mutex::new(std::collections::VecDeque::new()),
            freed: Some(freed),
            ids: Mutex::new(ClipIds::default()),
            source_ids: Mutex::new(ClipIds::default()),
            reverbs: Mutex::new([false; 4]),
            meter,
            rate: sr,
            stream: Some(stream),
            enabled: true,
        })
    }

    #[cfg(not(any(target_os = "ios", target_os = "macos")))]
    fn start(_bank: Bank, _music: MusicSource) -> Result<Audio, String> {
        Err("unsupported platform".into())
    }

    /// Queue a command without blocking. If the channel is full (the audio thread has
    /// stalled), keep it here and send it, in order, with the next one.
    fn send(&self, c: Cmd) {
        use std::sync::mpsc::TrySendError;
        let Some(tx) = &self.tx else { return };
        let Ok(mut over) = self.overflow.lock() else { return };
        over.push_back(c);
        while let Some(c) = over.pop_front() {
            match tx.try_send(c) {
                Ok(()) => {}
                Err(TrySendError::Full(c)) => {
                    over.push_front(c);
                    break;
                }
                Err(TrySendError::Disconnected(_)) => {
                    over.clear();
                    break;
                }
            }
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
        self.meter.playing.store(false, Ordering::Release);
        self.send(Cmd::StopAll);
    }

    /// Output sample rate (48,000 when muted). Resample music to it with `Clip::resampled`.
    pub fn sample_rate(&self) -> u32 {
        self.rate
    }

    /// Seconds between the mixer making a sample and the player hearing it, as the system
    /// reports it now: the output buffer plus the hardware, so about 0.01-0.03 on a phone's
    /// speaker and 0.1-0.3 on Bluetooth. It changes with the route. A rhythm game shows the
    /// beat this much later than its source plays it. 0 when muted or before the first callback,
    /// and in a recording and its replay.
    pub fn output_latency(&self) -> f32 {
        if crate::platform::repeatable().is_some() {
            return 0.0;
        }
        f32::from_bits(self.meter.latency.load(Ordering::Relaxed))
    }

    /// Hand a clip to the mixer. `max_instances` caps how many play at once (the oldest is
    /// stopped beyond it), `base_gain` scales every play. Returns `None` when `MAX_CLIPS`
    /// are loaded. Decode (and resample) on a worker thread; this only sends a pointer.
    pub fn add_clip(&self, clip: impl Into<Arc<Clip>>, max_instances: u8, base_gain: f32) -> Option<ClipId> {
        self.collect_freed();
        let id = self.ids.lock().ok()?.alloc()?;
        self.send(Cmd::AddClip { id, clip: clip.into(), max_instances, base_gain });
        Some(ClipId(id))
    }

    /// Filters and reverb on a bus (`Effects::muffled(800.0)` under a pause menu,
    /// `Effects::space(0.4, 0.8)` in a cave, `Effects::none()` to clear), gliding over
    /// `fx.glide` seconds. A bus's reverb is made the first time it is asked for, here.
    pub fn set_effects(&self, bus: crate::audio_fx::FxBus, fx: crate::audio_fx::Effects) {
        let i = bus.index();
        let reverb = (fx.needs_reverb() && self.reverbs.lock().is_ok_and(|mut r| !std::mem::replace(&mut r[i], true))).then(|| Box::new(crate::audio_fx::Reverb::new(self.rate)));
        self.send(Cmd::Effects { bus: i, fx, reverb });
    }

    /// Stop a clip's voices (and its music track) and release it. Its memory is freed on the
    /// game thread at a later `Audio` call, never on the audio thread.
    pub fn remove_clip(&self, id: ClipId) {
        self.collect_freed();
        if let Ok(mut ids) = self.ids.lock() {
            if ids.release(id.0) {
                self.send(Cmd::RemoveClip(id.0));
            }
        }
    }

    /// Play a clip as a line of dialogue on the voice bus, replacing any line playing.
    /// The music ducks under it (`set_duck`) and `voice_level` follows its loudness.
    pub fn say(&self, id: ClipId, gain: f32) {
        // Playing from now, so the game sees no gap before the audio thread starts the line.
        self.meter.playing.store(self.tx.is_some(), Ordering::Release);
        self.send(Cmd::Say { id: id.0, gain });
    }

    pub fn stop_voice(&self) {
        self.meter.playing.store(false, Ordering::Release);
        self.send(Cmd::StopVoice);
    }

    /// A dialogue line is playing.
    pub fn voice_playing(&self) -> bool {
        self.meter.playing.load(Ordering::Acquire)
    }

    /// The dialogue's loudness now, 0..1 (about 30 ms attack, 120 ms release), for mouths.
    pub fn voice_level(&self) -> f32 {
        f32::from_bits(self.meter.level.load(Ordering::Relaxed))
    }

    /// Dialogue volume (default 1), on top of the master volume.
    pub fn set_voice_volume(&self, v: f32) {
        self.send(Cmd::VoiceVolume(v.max(0.0)));
    }

    /// How far music drops while dialogue plays: 1 = not at all, default 0.45.
    pub fn set_duck(&self, level: f32) {
        self.send(Cmd::Duck(level.clamp(0.0, 1.0)));
    }

    /// Start a sound source made in code on `bus`. `None` when `MAX_SOURCES` are playing.
    pub fn add_source(&self, src: impl Source, bus: Bus) -> Option<SourceId> {
        self.collect_freed();
        let id = self.source_ids.lock().ok()?.alloc_below(MAX_SOURCES as u32)?;
        self.send(Cmd::AddSource { id, src: Box::new(src), bus });
        Some(SourceId(id))
    }

    /// Send a value to a source (`Source::set_param`); for a [`Looper`], `Looper::GAIN`,
    /// `PITCH` or `PAN`.
    pub fn set_param(&self, id: SourceId, param: u16, value: f32) {
        self.send(Cmd::Param { id: id.0, param, value });
    }

    /// Stop a source. It is dropped on the game thread at a later `Audio` call.
    pub fn remove_source(&self, id: SourceId) {
        self.collect_freed();
        if let Ok(mut ids) = self.source_ids.lock() {
            if ids.release(id.0) {
                self.send(Cmd::RemoveSource(id.0));
            }
        }
    }

    /// Play a clip on the effects bus. `pan` -1..1 (a stereo clip is balanced), `pitch`
    /// multiplies the speed (1 = original; the clip's own rate is accounted for).
    pub fn play_clip(&self, id: ClipId, gain: f32, pan: f32, pitch: f32) {
        if gain > 0.002 {
            self.send(Cmd::PlayClip { id: id.0, gain, pan, pitch });
        }
    }

    /// Switch the music bus to `src`, crossfading over `fade` seconds (equal power; 0 cuts).
    /// The current source fades out; asking for the source already playing keeps its place.
    /// `gain` is the track's own level (1 = as recorded) on top of the music volume.
    pub fn play_music(&self, src: MusicSource, fade: f32, gain: f32) {
        self.collect_freed();
        self.send(Cmd::PlayMusic { src, fade, gain });
    }

    fn collect_freed(&self) {
        if let Some(f) = &self.freed {
            f.collect();
        }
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
    /// Commands waiting for the next `render`, applied in order at its start. A queue the
    /// caller fills rather than a channel, so `render` never frees (an `mpsc` channel's
    /// receiver frees a block every 31 messages), as with the live callback.
    queue: std::cell::RefCell<std::collections::VecDeque<Cmd>>,
    /// Keeps the mixer's (always empty) command channel connected.
    _tx: SyncSender<Cmd>,
    ids: ClipIds,
    source_ids: ClipIds,
    freed: Freed,
    reverbs: [bool; 4],
}

impl OfflineMix {
    pub fn new(bank: Bank, sample_rate: u32) -> OfflineMix {
        Self::with_music(bank, sample_rate, MusicSource::Synth)
    }
    /// As `Audio::with_music`.
    pub fn with_music(bank: Bank, sample_rate: u32, music: MusicSource) -> OfflineMix {
        let (tx, rx) = sync_channel(1);
        let (mut m, freed) = Mixer::new(bank, rx, sample_rate);
        m.start_music(music);
        let queue = std::cell::RefCell::new(std::collections::VecDeque::with_capacity(256));
        OfflineMix { m, queue, _tx: tx, ids: ClipIds::default(), source_ids: ClipIds::default(), freed, reverbs: [false; 4] }
    }
    fn send(&self, c: Cmd) {
        self.queue.borrow_mut().push_back(c);
    }
    /// As `Audio::say`.
    pub fn say(&self, id: ClipId, gain: f32) {
        self.send(Cmd::Say { id: id.0, gain });
    }
    /// As `Audio::set_effects`.
    pub fn set_effects(&mut self, bus: crate::audio_fx::FxBus, fx: crate::audio_fx::Effects) {
        let i = bus.index();
        let reverb = (fx.needs_reverb() && !std::mem::replace(&mut self.reverbs[i], true)).then(|| Box::new(crate::audio_fx::Reverb::new(self.m.sr)));
        self.send(Cmd::Effects { bus: i, fx, reverb });
    }
    /// As `Audio::add_source`.
    pub fn add_source(&mut self, src: impl Source, bus: Bus) -> Option<SourceId> {
        self.freed.collect();
        let id = self.source_ids.alloc_below(MAX_SOURCES as u32)?;
        self.send(Cmd::AddSource { id, src: Box::new(src), bus });
        Some(SourceId(id))
    }
    /// As `Audio::set_param`.
    pub fn set_param(&self, id: SourceId, param: u16, value: f32) {
        self.send(Cmd::Param { id: id.0, param, value });
    }
    /// As `Audio::remove_source`.
    pub fn remove_source(&mut self, id: SourceId) {
        if self.source_ids.release(id.0) {
            self.send(Cmd::RemoveSource(id.0));
        }
        self.freed.collect();
    }
    /// As `Audio::add_clip`.
    pub fn add_clip(&mut self, clip: impl Into<Arc<Clip>>, max_instances: u8, base_gain: f32) -> Option<ClipId> {
        let id = self.ids.alloc()?;
        self.send(Cmd::AddClip { id, clip: clip.into(), max_instances, base_gain });
        Some(ClipId(id))
    }
    pub fn play_clip(&self, id: ClipId, gain: f32, pan: f32, pitch: f32) {
        self.send(Cmd::PlayClip { id: id.0, gain, pan, pitch });
    }
    pub fn play_music(&self, src: MusicSource, fade: f32, gain: f32) {
        self.send(Cmd::PlayMusic { src, fade, gain });
    }
    pub fn play(&self, id: u16, gain: f32, pan: f32, pitch: f32) {
        self.send(Cmd::Play { id, gain, pan, pitch });
    }
    pub fn set_music(&self, intensity: f32, mood: u8) {
        self.send(Cmd::Music { intensity, mood });
    }
    pub fn set_volumes(&self, master: f32, sfx: f32, music: f32) {
        self.send(Cmd::Volumes { master, sfx, music });
    }
    /// Jump to an intensity at once, so drums can come in exactly on a bar.
    pub fn set_music_now(&self, intensity: f32, mood: u8) {
        self.send(Cmd::MusicNow { intensity, mood });
    }
    /// Hold the tempo (beats per minute), or let it follow intensity again (`None`).
    /// Held, beat n starts exactly at n * 60 / bpm seconds.
    pub fn lock_tempo(&self, bpm: Option<f32>) {
        self.send(Cmd::Tempo(bpm));
    }
    /// Fill `out` (interleaved, `channels` per frame).
    pub fn render(&mut self, out: &mut [f32], channels: usize) {
        while let Some(c) = self.queue.get_mut().pop_front() {
            self.m.command(c);
        }
        self.m.render(out, channels);
    }
}

struct Mixer {
    bank: Bank,
    rx: Receiver<Cmd>,
    voices: Vec<Voice>,
    step: f64,
    sr: u32,
    master: f32,
    sfx: f32,
    music_vol: f32,
    music: Music,
    clock: u32,
    /// Clip table, `MAX_CLIPS` long from the start so adding never allocates here.
    clips: Vec<Option<ClipSlot>>,
    /// Released clips go back to the game thread to be freed (bounded: `try_send` never
    /// allocates); `held` keeps any that didn't fit until the next callback.
    freed: SyncSender<Arc<Clip>>,
    held: Vec<Arc<Clip>>,
    tracks: [Option<Track>; MAX_TRACKS],
    /// The dialogue line: clip, position in its frames, gain.
    dialogue: Option<(u32, f64, f32)>,
    voice_vol: f32,
    /// Music gain under dialogue, gliding to `duck_level` (or back to 1).
    duck: f32,
    duck_level: f32,
    /// Smoothed dialogue peak for the meter.
    level: f32,
    meter: Arc<Meter>,
    /// Sources by id, `MAX_SOURCES` long from the start.
    sources: Vec<Option<(Box<dyn Source>, Bus)>>,
    freed_sources: SyncSender<Box<dyn Source>>,
    held_sources: Vec<Box<dyn Source>>,
    /// Effect chains: effects, music, voice, master (`FxBus`).
    fx: [crate::audio_fx::Chain; 4],
    /// Reverbs sent twice (never, normally); kept rather than freed on the audio thread.
    /// Boxed so keeping one moves a pointer instead of freeing the box here.
    #[allow(clippy::vec_box)]
    spare_reverbs: Vec<Box<crate::audio_fx::Reverb>>,
}

impl Mixer {
    fn new(bank: Bank, rx: Receiver<Cmd>, sr: u32) -> (Mixer, Freed) {
        let (freed, freed_rx) = sync_channel(64);
        let (freed_sources, sources_rx) = sync_channel(MAX_SOURCES);
        let synth = Track { src: MusicSource::Synth, pos: 0.0, fade: 1.0, target: 1.0, speed: 0.0, gain: 1.0 };
        let m = Mixer {
            bank,
            rx,
            voices: Vec::with_capacity(MAX_VOICES),
            step: BANK_RATE as f64 / sr as f64,
            sr,
            master: 0.9,
            sfx: 0.9,
            music_vol: 0.6,
            music: Music::new(sr as f32),
            clock: 0,
            clips: (0..MAX_CLIPS).map(|_| None).collect(),
            freed,
            held: Vec::with_capacity(MAX_CLIPS),
            tracks: [Some(synth), None, None, None],
            dialogue: None,
            voice_vol: 1.0,
            duck: 1.0,
            duck_level: 0.45,
            level: 0.0,
            meter: Arc::new(Meter::default()),
            sources: (0..MAX_SOURCES).map(|_| None).collect(),
            freed_sources,
            held_sources: Vec::with_capacity(MAX_SOURCES),
            fx: Default::default(),
            spare_reverbs: Vec::with_capacity(8),
        };
        (m, Freed { clips: freed_rx, sources: sources_rx })
    }

    /// What the music bus plays from the first sample (before any command).
    fn start_music(&mut self, music: MusicSource) {
        if music != MusicSource::Synth {
            // The score keeps its state, so `set_music` still applies if it comes back.
            self.tracks[0] = None;
        }
    }

    /// Give a source back to the game thread without dropping it here.
    fn release_source(&mut self, src: Box<dyn Source>) {
        if let Err(std::sync::mpsc::TrySendError::Full(b) | std::sync::mpsc::TrySendError::Disconnected(b)) = self.freed_sources.try_send(src) {
            if self.held_sources.len() < self.held_sources.capacity() {
                self.held_sources.push(b);
            } else {
                std::mem::forget(b);
            }
        }
    }

    /// Give a clip back to the game thread without freeing it here.
    fn release(&mut self, clip: Arc<Clip>) {
        if let Err(std::sync::mpsc::TrySendError::Full(c) | std::sync::mpsc::TrySendError::Disconnected(c)) = self.freed.try_send(clip) {
            if self.held.len() < self.held.capacity() {
                self.held.push(c);
            } else {
                // Unreachable in practice (more than MAX_CLIPS released between two callbacks).
                std::mem::forget(c);
            }
        }
    }

    fn start_voice(&mut self, src: Src, gain: f32, pan: f32, inc: f64, max_instances: u8, stereo: bool) {
        // Count this sound's voices and find its oldest in one pass (no allocation:
        // this runs in the audio callback).
        let (mut same, mut oldest) = (0usize, None::<(u32, usize)>);
        for (i, v) in self.voices.iter().enumerate() {
            if v.src == src {
                same += 1;
                // Last of equal ages wins, as `max_by_key` did.
                if oldest.is_none_or(|(age, _)| v.age >= age) {
                    oldest = Some((v.age, i));
                }
            }
        }
        if same >= max_instances.max(1) as usize {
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
        let p = pan.clamp(-1.0, 1.0);
        // Equal-power pan; a stereo clip is balanced instead (both sides full at centre).
        let a = (p + 1.0) * std::f32::consts::FRAC_PI_4;
        let (gl, gr) = if stereo {
            ((a.cos() * std::f32::consts::SQRT_2).min(1.0), (a.sin() * std::f32::consts::SQRT_2).min(1.0))
        } else {
            (a.cos(), a.sin())
        };
        self.voices.push(Voice { src, pos: 0.0, inc, gl: gain * gl, gr: gain * gr, age: 0 });
    }

    fn command(&mut self, c: Cmd) {
        match c {
            Cmd::Play { id, gain, pan, pitch } => {
                let Some(snd) = self.bank.get(id as usize) else { return };
                let (g, max) = (gain * snd.base_gain, snd.max_instances);
                self.start_voice(Src::Bank(id), g, pan, pitch.max(0.1) as f64 * self.step, max, false);
            }
            Cmd::PlayClip { id, gain, pan, pitch } => {
                let Some(Some(slot)) = self.clips.get(id as usize) else { return };
                let inc = pitch.max(0.1) as f64 * slot.clip.rate as f64 / self.sr as f64;
                let (g, max, stereo) = (gain * slot.base_gain, slot.max_instances, slot.clip.channels == 2);
                self.start_voice(Src::Clip(id), g, pan, inc, max, stereo);
            }
            Cmd::AddClip { id, clip, max_instances, base_gain } => {
                let Some(slot) = self.clips.get_mut(id as usize) else { return self.release(clip) };
                if let Some(old) = slot.replace(ClipSlot { clip, max_instances, base_gain }) {
                    self.release(old.clip);
                }
            }
            Cmd::RemoveClip(id) => {
                self.voices.retain(|v| v.src != Src::Clip(id));
                if self.dialogue.is_some_and(|d| d.0 == id) {
                    self.dialogue = None;
                    self.meter.playing.store(false, Ordering::Release);
                }
                for t in &mut self.tracks {
                    if matches!(t, Some(Track { src: MusicSource::Clip { id: c, .. }, .. }) if c.0 == id) {
                        *t = None;
                    }
                }
                if let Some(old) = self.clips.get_mut(id as usize).and_then(|s| s.take()) {
                    self.release(old.clip);
                }
            }
            Cmd::PlayMusic { src, fade, gain } => self.play_music(src, fade, gain),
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
            Cmd::StopAll => {
                self.voices.clear();
                self.dialogue = None;
                self.meter.playing.store(false, Ordering::Release);
            }
            Cmd::Say { id, gain } => {
                let ok = matches!(self.clips.get(id as usize), Some(Some(_)));
                self.dialogue = ok.then_some((id, 0.0, gain));
                self.meter.playing.store(ok, Ordering::Release);
            }
            Cmd::StopVoice => {
                self.dialogue = None;
                self.meter.playing.store(false, Ordering::Release);
            }
            Cmd::VoiceVolume(v) => self.voice_vol = v,
            Cmd::Duck(d) => self.duck_level = d,
            Cmd::AddSource { id, src, bus } => match self.sources.get_mut(id as usize) {
                Some(slot) => {
                    if let Some((old, _)) = slot.replace((src, bus)) {
                        self.release_source(old);
                    }
                }
                None => self.release_source(src),
            },
            Cmd::RemoveSource(id) => {
                if let Some((old, _)) = self.sources.get_mut(id as usize).and_then(|s| s.take()) {
                    self.release_source(old);
                }
            }
            Cmd::Param { id, param, value } => {
                if let Some(Some((src, _))) = self.sources.get_mut(id as usize) {
                    src.set_param(param, value);
                }
            }
            Cmd::Effects { bus, fx, reverb } => {
                if let Some(chain) = self.fx.get_mut(bus) {
                    if let Some(spare) = chain.set(fx, reverb) {
                        if self.spare_reverbs.len() < self.spare_reverbs.capacity() {
                            self.spare_reverbs.push(spare);
                        } else {
                            std::mem::forget(spare);
                        }
                    }
                }
            }
        }
    }

    /// Mix the dialogue line into `vl`/`vr` for `n` frames; updates the meter level.
    fn mix_dialogue(&mut self, vl: &mut [f32], vr: &mut [f32]) {
        let dt = 1.0 / self.sr as f32;
        // ~30 ms attack, ~120 ms release.
        let (att, rel) = (1.0 - (-dt / 0.03).exp(), 1.0 - (-dt / 0.12).exp());
        let mut end = false;
        if let Some((id, pos, gain)) = &mut self.dialogue {
            match self.clips.get(*id as usize) {
                Some(Some(slot)) => {
                    let c = &slot.clip;
                    let ch = c.channels.max(1) as usize;
                    let frames = c.samples.len() / ch;
                    let inc = c.rate as f64 / self.sr as f64;
                    let k = *gain / 32768.0;
                    for (l, r) in vl.iter_mut().zip(vr.iter_mut()) {
                        let p = *pos as usize;
                        let mut a = 0.0;
                        if p + 1 < frames {
                            let t = (*pos - p as f64) as f32;
                            let (x, y) = if ch == 2 {
                                ((c.samples[p * 2] as f32 + c.samples[p * 2 + 1] as f32) * 0.5, (c.samples[p * 2 + 2] as f32 + c.samples[p * 2 + 3] as f32) * 0.5)
                            } else {
                                (c.samples[p] as f32, c.samples[p + 1] as f32)
                            };
                            let v = (x + (y - x) * t) * k;
                            *l += v;
                            *r += v;
                            a = v.abs();
                            *pos += inc;
                        } else {
                            end = true;
                        }
                        self.level += (a - self.level) * if a > self.level { att } else { rel };
                    }
                }
                _ => end = true,
            }
        } else if self.level > 0.0 {
            // Let the meter fall after the line ends.
            self.level *= (1.0 - rel).powi(vl.len() as i32);
            if self.level < 1e-5 {
                self.level = 0.0;
            }
        }
        if end {
            self.dialogue = None;
            self.meter.playing.store(false, Ordering::Release);
        }
        self.meter.level.store((self.level * 3.0).min(1.0).to_bits(), Ordering::Relaxed);
    }

    fn play_music(&mut self, src: MusicSource, fade: f32, gain: f32) {
        let speed = if fade > 0.0 { 1.0 / (fade * self.sr as f32) } else { f32::INFINITY };
        let same = |a: MusicSource, b: MusicSource| match (a, b) {
            (MusicSource::Clip { id: x, .. }, MusicSource::Clip { id: y, .. }) => x == y,
            _ => a == b,
        };
        let mut found = false;
        for t in self.tracks.iter_mut().flatten() {
            if same(t.src, src) {
                t.src = src;
                t.target = 1.0;
                t.gain = gain;
                found = true;
            } else {
                t.target = 0.0;
            }
            t.speed = speed;
        }
        if found || src == MusicSource::Silence {
            return;
        }
        if let MusicSource::Clip { id, .. } = src {
            if !matches!(self.clips.get(id.0 as usize), Some(Some(_))) {
                return;
            }
        }
        let track = Track { src, pos: 0.0, fade: 0.0, target: 1.0, speed, gain };
        // A free slot, or the quietest of those fading out.
        let slot = self.tracks.iter().position(|t| t.is_none()).unwrap_or_else(|| {
            (0..MAX_TRACKS).filter(|&i| self.tracks[i].is_some_and(|t| t.target == 0.0)).min_by(|&a, &b| {
                let (fa, fb) = (self.tracks[a].map_or(0.0, |t| t.fade), self.tracks[b].map_or(0.0, |t| t.fade));
                fa.total_cmp(&fb)
            }).unwrap_or(0)
        });
        // The procedural score keeps its state while silent, so `set_music` still applies.
        self.tracks[slot] = Some(track);
    }

    /// Add clip music tracks into `bl`/`br` for `n` frames at the music volume; returns the
    /// procedural score's gain for this block (0 when it isn't playing).
    fn mix_tracks(&mut self, bl: &mut [f32; MIX_BLOCK], br: &mut [f32; MIX_BLOCK], n: usize, mus: f32) -> (f32, f32) {
        let mut synth = (0.0, 0.0);
        for ti in 0..MAX_TRACKS {
            let Some(mut t) = self.tracks[ti] else { continue };
            // Fade over the block: equal-power gains at its start and end, ramped linearly.
            let f0 = t.fade;
            let f1 = if t.speed.is_infinite() {
                t.target
            } else if t.target > f0 {
                (f0 + t.speed * n as f32).min(t.target)
            } else {
                (f0 - t.speed * n as f32).max(t.target)
            };
            t.fade = f1;
            let g = |f: f32| (f * std::f32::consts::FRAC_PI_2).sin() * t.gain;
            let (g0, g1) = (g(f0), g(f1));
            match t.src {
                MusicSource::Synth => synth = (g0, g1),
                MusicSource::Clip { id, looped } => {
                    let Some(Some(slot)) = self.clips.get(id.0 as usize) else {
                        self.tracks[ti] = None;
                        continue;
                    };
                    let clip = &slot.clip;
                    let data = &clip.samples[..];
                    let ch = clip.channels.max(1) as usize;
                    let frames = data.len() / ch;
                    let inc = clip.rate as f64 / self.sr as f64;
                    let mut ended = frames < 2;
                    let mut pos = t.pos;
                    let k = 1.0 / 32768.0 * mus;
                    for f in 0..n {
                        if ended {
                            break;
                        }
                        let mut p = pos as usize;
                        if p + 1 >= frames {
                            if looped {
                                pos -= (frames - 1) as f64;
                                p = pos as usize;
                            } else {
                                ended = true;
                                break;
                            }
                        }
                        let fr = (pos - p as f64) as f32;
                        let gain = (g0 + (g1 - g0) * (f as f32 / n as f32)) * k;
                        let (l, r) = if ch == 2 {
                            let (a, b) = (data[p * 2] as f32, data[p * 2 + 2] as f32);
                            let (c, d) = (data[p * 2 + 1] as f32, data[p * 2 + 3] as f32);
                            (a + (b - a) * fr, c + (d - c) * fr)
                        } else {
                            let (a, b) = (data[p] as f32, data[p + 1] as f32);
                            let v = a + (b - a) * fr;
                            (v, v)
                        };
                        bl[f] += l * gain;
                        br[f] += r * gain;
                        pos += inc;
                    }
                    t.pos = pos;
                    if ended {
                        self.tracks[ti] = None;
                        continue;
                    }
                }
                MusicSource::Silence => {}
            }
            self.tracks[ti] = if t.target == 0.0 && t.fade <= 0.0 { None } else { Some(t) };
        }
        synth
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
                let (gl, gr, inc) = (v.gl, v.gr, v.inc);
                let mut pos = v.pos;
                let mut ended = false;
                match v.src {
                    Src::Bank(id) => {
                        let data = &self.bank[id as usize].data[..];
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
                    }
                    Src::Clip(id) => match &self.clips[id as usize] {
                        Some(slot) => ended = mix_clip(&slot.clip, &mut pos, inc, gl, gr, &mut bl[..n], &mut br[..n]),
                        None => ended = true,
                    },
                }
                v.pos = pos;
                if ended {
                    self.voices.swap_remove(i);
                } else {
                    i += 1;
                }
            }
            // Dialogue on its own bus; the music glides down under it (about 250 ms).
            let mut vl = [0.0f32; MIX_BLOCK];
            let mut vr = [0.0f32; MIX_BLOCK];
            self.mix_dialogue(&mut vl[..n], &mut vr[..n]);
            let duck_to = if self.dialogue.is_some() { self.duck_level } else { 1.0 };
            if self.duck != duck_to {
                self.duck += (duck_to - self.duck) * (1.0 - (-(n as f32) / (0.25 * self.sr as f32)).exp());
                if (self.duck - duck_to).abs() < 1e-4 {
                    self.duck = duck_to;
                }
            }
            let mus = mus * self.duck;
            // Sources made in code: effects into the effects block, music at the music volume.
            let mut ml_src = [0.0f32; MIX_BLOCK];
            let mut mr_src = [0.0f32; MIX_BLOCK];
            let mut any_music_src = false;
            for slot in self.sources.iter_mut().flatten() {
                match slot.1 {
                    Bus::Sfx => slot.0.render(&mut bl[..n], &mut br[..n], self.sr),
                    Bus::Music => {
                        slot.0.render(&mut ml_src[..n], &mut mr_src[..n], self.sr);
                        any_music_src = true;
                    }
                }
            }
            let sr = self.sr;
            if !self.fx[0].idle() {
                self.fx[0].process(&mut bl[..n], &mut br[..n], sr);
            }
            // Clip music goes straight into the block at the music volume; the procedural
            // score (when it is the source) is added per sample below, as before.
            let mut ms = [0.0f32; MIX_BLOCK];
            let mut mr_ = [0.0f32; MIX_BLOCK];
            let (s0, s1) = if mus > 0.001 { self.mix_tracks(&mut ms, &mut mr_, n, mus) } else { (0.0, 0.0) };
            if any_music_src {
                for f in 0..n {
                    ms[f] += ml_src[f] * mus;
                    mr_[f] += mr_src[f] * mus;
                }
            }
            let synth_on = mus > 0.001 && (s0 > 0.0 || s1 > 0.0);
            let synth_flat = s0 == 1.0 && s1 == 1.0;
            // With music effects, the score goes into the block first so they apply to it.
            let mut synth_done = false;
            if !self.fx[1].idle() {
                if synth_on {
                    for f in 0..n {
                        let (ml, mr) = self.music.sample();
                        let m = if synth_flat { mus } else { mus * (s0 + (s1 - s0) * (f as f32 / n as f32)) };
                        ms[f] += ml * m;
                        mr_[f] += mr * m;
                    }
                    synth_done = true;
                }
                self.fx[1].process(&mut ms[..n], &mut mr_[..n], sr);
            }
            if !self.fx[2].idle() {
                self.fx[2].process(&mut vl[..n], &mut vr[..n], sr);
            }
            let vox = self.voice_vol * self.master;
            if self.dialogue.is_some() || vl[..n].iter().any(|&v| v != 0.0) {
                for f in 0..n {
                    ms[f] += vl[f] * vox;
                    mr_[f] += vr[f] * vox;
                }
            }
            let master_fx = !self.fx[3].idle();
            let mut ol = [0.0f32; MIX_BLOCK];
            let mut or = [0.0f32; MIX_BLOCK];
            for f in 0..n {
                let (mut l, mut r) = (bl[f] * sfx + ms[f], br[f] * sfx + mr_[f]);
                if synth_on && !synth_done {
                    let (ml, mr) = self.music.sample();
                    // At full level the score mixes exactly as before.
                    let m = if synth_flat { mus } else { mus * (s0 + (s1 - s0) * (f as f32 / n as f32)) };
                    l += ml * m;
                    r += mr * m;
                }
                if master_fx {
                    ol[f] = l;
                    or[f] = r;
                    continue;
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
            if master_fx {
                self.fx[3].process(&mut ol[..n], &mut or[..n], sr);
                for f in 0..n {
                    let (l, r) = (soft_clip(ol[f]), soft_clip(or[f]));
                    write_frame(out, (done + f) * channels, channels, l, r);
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

/// One output frame: stereo (silence past the second channel) or the mono average.
#[inline]
fn write_frame(out: &mut [f32], o: usize, channels: usize, l: f32, r: f32) {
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

/// Mix a clip voice into a block; returns true when the clip ended.
#[inline]
fn mix_clip(clip: &Clip, pos: &mut f64, inc: f64, gl: f32, gr: f32, bl: &mut [f32], br: &mut [f32]) -> bool {
    let data = &clip.samples[..];
    let (gl, gr) = (gl / 32768.0, gr / 32768.0);
    let mut p0 = *pos;
    let mut ended = false;
    if clip.channels == 2 {
        let frames = data.len() / 2;
        for (l, r) in bl.iter_mut().zip(br.iter_mut()) {
            let p = p0 as usize;
            if p + 1 >= frames {
                ended = true;
                break;
            }
            let t = (p0 - p as f64) as f32;
            let (a, b) = (data[p * 2] as f32, data[p * 2 + 2] as f32);
            let (c, d) = (data[p * 2 + 1] as f32, data[p * 2 + 3] as f32);
            *l += (a + (b - a) * t) * gl;
            *r += (c + (d - c) * t) * gr;
            p0 += inc;
        }
    } else {
        for (l, r) in bl.iter_mut().zip(br.iter_mut()) {
            let p = p0 as usize;
            if p + 1 >= data.len() {
                ended = true;
                break;
            }
            let t = (p0 - p as f64) as f32;
            let s = data[p] as f32 + (data[p + 1] as f32 - data[p] as f32) * t;
            *l += s * gl;
            *r += s * gr;
            p0 += inc;
        }
    }
    *pos = p0;
    ended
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
    use std::sync::mpsc::{channel, Sender};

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
        let (mut m, _freed) = Mixer::new(bank(), rx, 48_000);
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
        assert!(m.voices.iter().filter(|v| v.src == Src::Bank(0)).count() <= 2);
    }

    #[test]
    fn music_keeps_time_after_an_hour() {
        // The clock once was f32: it ran fast after ~4 minutes and stopped at ~8.5, so the drums went quiet.
        let (tx, rx) = channel();
        let (mut m, _freed) = Mixer::new(bank(), rx, 48_000);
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
        let (mut m, _freed) = Mixer::new(bank, rx, 48_000);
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

    /// Counts allocations made on threads that opted in, to prove the callback allocates nothing.
    struct Counting;
    static ALLOCS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    thread_local!(static WATCH: std::cell::Cell<bool> = const { std::cell::Cell::new(false) });
    unsafe impl std::alloc::GlobalAlloc for Counting {
        unsafe fn alloc(&self, l: std::alloc::Layout) -> *mut u8 {
            if WATCH.with(|w| w.get()) {
                ALLOCS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            }
            unsafe { std::alloc::System.alloc(l) }
        }
        unsafe fn dealloc(&self, p: *mut u8, l: std::alloc::Layout) {
            if WATCH.with(|w| w.get()) {
                ALLOCS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            }
            unsafe { std::alloc::System.dealloc(p, l) }
        }
    }
    #[global_allocator]
    static GLOBAL: Counting = Counting;

    fn watched<R>(f: impl FnOnce() -> R) -> (R, usize) {
        let before = ALLOCS.load(std::sync::atomic::Ordering::Relaxed);
        WATCH.with(|w| w.set(true));
        let r = f();
        WATCH.with(|w| w.set(false));
        (r, ALLOCS.load(std::sync::atomic::Ordering::Relaxed) - before)
    }

    #[test]
    fn a_streamed_track_plays_without_allocating() {
        let tone: Vec<u8> = (0..48_000).flat_map(|i| (((i as f32 * 0.05).sin() * 9000.0) as i16).to_le_bytes()).collect();
        let (mut s, h) = MusicStream::from_bytes(wav(1, 1, 48_000, 16, &tone), true, 48_000).unwrap();
        std::thread::sleep(std::time::Duration::from_millis(50));
        let (mut l, mut r) = (vec![0.0f32; 256], vec![0.0f32; 256]);
        let (_, n) = watched(|| {
            for _ in 0..100 {
                s.render(&mut l, &mut r, 48_000);
                s.set_param(MusicStream::GAIN, 0.5);
            }
        });
        assert_eq!(n, 0, "the callback side allocates and frees nothing");
        assert_eq!(h.underruns(), 0);
        assert!(l.iter().any(|v| v.abs() > 0.01));
    }

    fn wav(tag: u16, channels: u16, rate: u32, bits: u16, data: &[u8]) -> Vec<u8> {
        let align = channels * bits / 8;
        let mut v = b"RIFF".to_vec();
        v.extend((36 + data.len() as u32).to_le_bytes());
        v.extend(b"WAVEfmt ");
        v.extend(16u32.to_le_bytes());
        for x in [tag, channels] {
            v.extend(x.to_le_bytes());
        }
        v.extend(rate.to_le_bytes());
        v.extend((rate * align as u32).to_le_bytes());
        for x in [align, bits] {
            v.extend(x.to_le_bytes());
        }
        // An odd-sized chunk before the data, which must be skipped with its pad byte.
        v.extend(b"LIST");
        v.extend(3u32.to_le_bytes());
        v.extend([1, 2, 3, 0]);
        v.extend(b"data");
        v.extend((data.len() as u32).to_le_bytes());
        v.extend(data);
        v
    }

    #[test]
    fn wav_formats_decode() {
        let pcm16: Vec<u8> = [1000i16, -1000, 32767, -32768].iter().flat_map(|v| v.to_le_bytes()).collect();
        let c = Clip::from_wav(&wav(1, 2, 44_100, 16, &pcm16)).unwrap();
        assert_eq!((c.channels, c.rate, c.frames()), (2, 44_100, 2));
        assert_eq!(c.samples, vec![1000, -1000, 32767, -32768]);
        let pcm24: Vec<u8> = [0x123456i32, -0x123456].iter().flat_map(|v| v.to_le_bytes()[..3].to_vec()).collect();
        let c = Clip::from_wav(&wav(1, 1, 48_000, 24, &pcm24)).unwrap();
        assert_eq!(c.samples, vec![0x1234, -0x1234]);
        let f32s: Vec<u8> = [0.5f32, -1.5].iter().flat_map(|v| v.to_le_bytes()).collect();
        let c = Clip::from_wav(&wav(3, 1, 22_050, 32, &f32s)).unwrap();
        assert_eq!(c.samples, vec![16384, -32767]);
        let u8s = [128u8, 255, 0];
        assert_eq!(Clip::from_wav(&wav(1, 1, 8000, 8, &u8s)).unwrap().samples, vec![0, 127 << 8, -128 << 8]);
        // Four channels keep the first two.
        let quad: Vec<u8> = [1i16, 2, 3, 4].iter().flat_map(|v| v.to_le_bytes()).collect();
        assert_eq!(Clip::from_wav(&wav(1, 4, 8000, 16, &quad)).unwrap().samples, vec![1, 2]);
        assert!(Clip::from_wav(b"RIFF....WAVE").is_err());
        #[cfg(not(feature = "ogg"))]
        assert!(Clip::decode(b"OggS....").is_err());
    }

    #[cfg(feature = "flac")]
    #[test]
    fn flac_decodes_like_the_wav() {
        // testdata/tone*.flac: 0.1 s of 441 Hz left, 882 Hz right, 44.1 kHz (made for this test).
        let tone = |i: usize| ((12000.0 * (std::f64::consts::TAU * 441.0 * i as f64 / 44_100.0).sin()) as i16, (-8000.0 * (std::f64::consts::TAU * 882.0 * i as f64 / 44_100.0).sin()) as i16);
        for bytes in [&include_bytes!("../testdata/tone16.flac")[..], &include_bytes!("../testdata/tone24.flac")[..]] {
            let c = Clip::decode(bytes).unwrap();
            assert_eq!((c.channels, c.rate, c.frames()), (2, 44_100, 4410));
            for i in [0, 1, 100, 4409] {
                let (l, r) = tone(i);
                assert!((c.samples[i * 2] - l).abs() <= 1 && (c.samples[i * 2 + 1] - r).abs() <= 1, "frame {i}");
            }
        }
        let m = Clip::decode(include_bytes!("../testdata/tone_mono.flac")).unwrap();
        assert_eq!((m.channels, m.frames()), (1, 4410));
    }

    #[cfg(feature = "ogg")]
    #[test]
    fn ogg_decodes_close_to_the_flac() {
        // testdata/tone.ogg: tone16.flac through ffmpeg's Vorbis encoder.
        let flac_free = |i: usize| ((12000.0 * (std::f64::consts::TAU * 441.0 * i as f64 / 44_100.0).sin()) as f32, (-8000.0 * (std::f64::consts::TAU * 882.0 * i as f64 / 44_100.0).sin()) as f32);
        let c = Clip::decode(include_bytes!("../testdata/tone.ogg")).unwrap();
        assert_eq!((c.channels, c.rate), (2, 44_100));
        assert!((c.frames() as i64 - 4410).abs() <= 8, "{} frames", c.frames());
        // Lossy: compare energy and correlation in the middle, away from the edges.
        let (mut dot, mut a2, mut b2) = (0.0f64, 0.0f64, 0.0f64);
        for i in 1000..3000 {
            let (l, _) = flac_free(i);
            let x = c.samples[i * 2] as f64;
            dot += x * l as f64;
            a2 += x * x;
            b2 += (l * l) as f64;
        }
        let corr = dot / (a2.sqrt() * b2.sqrt());
        assert!(corr > 0.98, "correlation {corr}");
        assert!((a2 / b2 - 1.0).abs() < 0.1, "level {}", a2 / b2);
        assert!(Clip::decode(b"OggS not really").is_err());
    }

    #[test]
    fn effects_glide_and_never_allocate_on_the_audio_thread() {
        use crate::audio_fx::{Effects, FxBus, Reverb};
        let (tx, rx) = sync_channel(64);
        let (mut m, _freed) = Mixer::new(Arc::new(Vec::new()), rx, 48_000);
        let src: Vec<f32> = (0..4800).map(|i| (std::f32::consts::TAU * 6000.0 * i as f32 / 48_000.0).sin() * 0.5).collect();
        tx.send(Cmd::AddClip { id: 0, clip: Arc::new(Clip::from_f32(1, 48_000, &src)), max_instances: 4, base_gain: 1.0 }).unwrap();
        let mut out = vec![0.0f32; 512];
        m.render(&mut out, 2);
        let level = |m: &mut Mixer, out: &mut Vec<f32>| {
            tx.send(Cmd::PlayClip { id: 0, gain: 1.0, pan: 0.0, pitch: 1.0 }).unwrap();
            let mut e = 0.0;
            for _ in 0..20 {
                m.render(out, 2);
                e += out.iter().map(|x| x * x).sum::<f32>();
            }
            m.command(Cmd::StopAll);
            e
        };
        let dry = level(&mut m, &mut out);
        let fx = Effects { glide: 0.0, ..Effects::muffled(600.0) };
        tx.send(Cmd::Effects { bus: FxBus::Sfx.index(), fx, reverb: None }).unwrap();
        let muffled = level(&mut m, &mut out);
        assert!(muffled < dry * 0.05, "6 kHz under a 600 Hz low-pass: {muffled} vs {dry}");
        tx.send(Cmd::Effects { bus: FxBus::Master.index(), fx: Effects { glide: 0.0, ..Effects::space(0.5, 0.8) }, reverb: Some(Box::new(Reverb::new(48_000))) }).unwrap();
        tx.send(Cmd::Effects { bus: FxBus::Sfx.index(), fx: Effects::none(), reverb: None }).unwrap();
        m.render(&mut out, 2);
        tx.send(Cmd::PlayClip { id: 0, gain: 1.0, pan: 0.0, pitch: 1.0 }).unwrap();
        let ((), allocs) = watched(|| {
            for _ in 0..200 {
                m.render(&mut out, 2);
            }
        });
        assert_eq!(allocs, 0, "the effect chains must not allocate in the callback");
        assert!(out.iter().any(|&x| x != 0.0), "the reverb tail still sounds after the clip");
    }

    #[test]
    fn resampling_keeps_pitch_and_level() {
        let src: Vec<f32> = (0..44_100).map(|i| (std::f32::consts::TAU * 1000.0 * i as f32 / 44_100.0).sin() * 0.5).collect();
        let c = Clip::from_f32(1, 44_100, &src);
        let t = std::time::Instant::now();
        let r = c.resampled(48_000);
        eprintln!("resample 1 s mono 44.1 -> 48 kHz: {:.1} ms", t.elapsed().as_secs_f64() * 1000.0);
        assert_eq!((r.rate, r.frames()), (48_000, 48_000));
        // Against the ideal 1 kHz sine at 48 kHz, away from the edges: error under -60 dB.
        let mut err = 0.0f64;
        for i in 1000..47_000 {
            let ideal = (std::f64::consts::TAU * 1000.0 * i as f64 / 48_000.0).sin() * 0.5 * 32767.0;
            err = err.max((r.samples[i] as f64 - ideal).abs());
        }
        assert!(err < 16.4, "max error {err} of 16384");
        // Downsampling halves the length.
        assert_eq!(c.resampled(22_050).frames(), 22_050);
    }

    fn clip_bank() -> (Mixer, Sender<Cmd>, Freed) {
        let (tx, rx) = channel();
        let (m, freed) = Mixer::new(bank(), rx, 48_000);
        (m, tx, freed)
    }

    #[test]
    fn stereo_clips_play_balanced_at_their_own_rate() {
        let (mut m, tx, _freed) = clip_bank();
        // Left +0.5, right -0.25, at 24 kHz: plays for twice its length in frames at 48 kHz.
        let data: Vec<f32> = (0..2400).flat_map(|_| [0.5, -0.25]).collect();
        tx.send(Cmd::AddClip { id: 3, clip: Arc::new(Clip::from_f32(2, 24_000, &data)), max_instances: 4, base_gain: 1.0 }).unwrap();
        tx.send(Cmd::Volumes { master: 1.0, sfx: 1.0, music: 0.0 }).unwrap();
        tx.send(Cmd::PlayClip { id: 3, gain: 1.0, pan: 0.0, pitch: 1.0 }).unwrap();
        let mut buf = vec![0.0f32; 2 * 4000];
        m.render(&mut buf, 2);
        assert!((buf[200] - soft_clip(0.5)).abs() < 1e-3 && (buf[201] - soft_clip(-0.25)).abs() < 1e-3, "{} {}", buf[200], buf[201]);
        assert_eq!(m.voices.len(), 1, "still playing after 4000 frames (4798 long)");
        // Hard right: left side silent, right side full.
        tx.send(Cmd::StopAll).unwrap();
        tx.send(Cmd::PlayClip { id: 3, gain: 1.0, pan: 1.0, pitch: 1.0 }).unwrap();
        m.render(&mut buf, 2);
        assert!(buf[200].abs() < 1e-3 && (buf[201] - soft_clip(-0.25)).abs() < 1e-3);
    }

    #[test]
    fn music_crossfades_loops_and_frees_off_the_audio_thread() {
        let (mut m, tx, freed) = clip_bank();
        let a: Vec<f32> = vec![0.4; 2 * 4800];
        let b: Vec<f32> = vec![-0.4; 2 * 4800];
        tx.send(Cmd::AddClip { id: 0, clip: Arc::new(Clip::from_f32(2, 48_000, &a)), max_instances: 1, base_gain: 1.0 }).unwrap();
        tx.send(Cmd::AddClip { id: 1, clip: Arc::new(Clip::from_f32(2, 48_000, &b)), max_instances: 1, base_gain: 1.0 }).unwrap();
        tx.send(Cmd::Volumes { master: 1.0, sfx: 1.0, music: 1.0 }).unwrap();
        tx.send(Cmd::PlayMusic { src: MusicSource::Clip { id: ClipId(0), looped: true }, fade: 0.0, gain: 1.0 }).unwrap();
        let mut buf = vec![0.0f32; 2 * 48_000];
        // One second of a 0.1 s loop: still playing, at full level, no synth underneath once
        // the first block's declick ramp (a cut still fades over one 256-frame block) is over.
        let ((), allocs) = watched(|| m.render(&mut buf, 2));
        assert_eq!(allocs, 0, "the callback allocated");
        assert!(buf.iter().skip(2 * MIX_BLOCK).all(|&v| (v - soft_clip(0.4)).abs() < 2e-3), "{:?}", &buf[2 * MIX_BLOCK..2 * MIX_BLOCK + 8]);
        // Crossfade to B over 0.5 s: halfway, both at sin(45deg); after, only B.
        tx.send(Cmd::PlayMusic { src: MusicSource::Clip { id: ClipId(1), looped: true }, fade: 0.5, gain: 1.0 }).unwrap();
        let mut half = vec![0.0f32; 2 * 12_000];
        m.render(&mut half, 2);
        let mid = half[half.len() - 2];
        assert!(mid.abs() < 0.02, "equal-power midpoint of +0.4 and -0.4 is ~0: {mid}");
        let ((), allocs) = watched(|| m.render(&mut buf, 2));
        assert_eq!(allocs, 0);
        assert!((buf[buf.len() - 2] - soft_clip(-0.4)).abs() < 2e-3);
        assert_eq!(m.tracks.iter().flatten().count(), 1, "faded-out tracks are dropped");
        // Removing a clip hands it back instead of freeing it in the callback.
        tx.send(Cmd::RemoveClip(1)).unwrap();
        let ((), allocs) = watched(|| m.render(&mut buf, 2));
        assert_eq!(allocs, 0);
        assert!(freed.clips.try_recv().is_ok());
        assert!(buf.iter().all(|&v| v == 0.0), "silence once the track's clip is gone");
        // Back to the procedural score.
        tx.send(Cmd::PlayMusic { src: MusicSource::Synth, fade: 0.0, gain: 1.0 }).unwrap();
        tx.send(Cmd::MusicNow { intensity: 1.0, mood: 1 }).unwrap();
        m.render(&mut buf, 2);
        assert!(buf.iter().any(|&v| v.abs() > 0.01));
    }

    /// A source that adds a constant, counts its params and records where it was dropped.
    struct Dc {
        level: f32,
        params: Arc<AtomicU32>,
        dropped_on: Arc<Mutex<Option<std::thread::ThreadId>>>,
    }
    impl Source for Dc {
        fn render(&mut self, l: &mut [f32], r: &mut [f32], _rate: u32) {
            for (a, b) in l.iter_mut().zip(r.iter_mut()) {
                *a += self.level;
                *b -= self.level;
            }
        }
        fn set_param(&mut self, param: u16, value: f32) {
            if param == 7 {
                self.level = value;
            }
            self.params.fetch_add(1, Ordering::Relaxed);
        }
    }
    impl Drop for Dc {
        fn drop(&mut self) {
            *self.dropped_on.lock().unwrap() = Some(std::thread::current().id());
        }
    }

    #[test]
    fn sources_mix_on_their_bus_take_params_and_drop_off_the_audio_thread() {
        let (mut m, tx, freed) = clip_bank();
        tx.send(Cmd::Volumes { master: 1.0, sfx: 0.5, music: 0.25 }).unwrap();
        tx.send(Cmd::PlayMusic { src: MusicSource::Silence, fade: 0.0, gain: 1.0 }).unwrap();
        let params = Arc::new(AtomicU32::new(0));
        let dropped = Arc::new(Mutex::new(None));
        let dc = |level| Box::new(Dc { level, params: params.clone(), dropped_on: dropped.clone() });
        tx.send(Cmd::AddSource { id: 0, src: dc(0.2), bus: Bus::Sfx }).unwrap();
        tx.send(Cmd::AddSource { id: 1, src: dc(0.2), bus: Bus::Music }).unwrap();
        let mut buf = vec![0.0f32; 2 * 4800];
        // Let the old score track fade (one block), then: 0.2 * 0.5 + 0.2 * 0.25 = 0.15.
        m.render(&mut buf, 2);
        let ((), allocs) = watched(|| m.render(&mut buf, 2));
        assert_eq!(allocs, 0, "the callback allocated");
        assert!((buf[100] - soft_clip(0.15)).abs() < 1e-4 && (buf[101] - soft_clip(-0.15)).abs() < 1e-4, "{} {}", buf[100], buf[101]);
        tx.send(Cmd::Param { id: 0, param: 7, value: 0.0 }).unwrap();
        tx.send(Cmd::Param { id: 9, param: 7, value: 1.0 }).unwrap();
        m.render(&mut buf, 2);
        assert_eq!(params.load(Ordering::Relaxed), 1, "unknown ids are ignored");
        assert!((buf[100] - soft_clip(0.05)).abs() < 1e-4);
        tx.send(Cmd::RemoveSource(1)).unwrap();
        let ((), allocs) = watched(|| m.render(&mut buf, 2));
        assert_eq!(allocs, 0, "removing a source must not free it in the callback");
        assert!(buf[100].abs() < 1e-6);
        assert!(dropped.lock().unwrap().is_none());
        freed.collect();
        assert_eq!(*dropped.lock().unwrap(), Some(std::thread::current().id()));
    }

    #[test]
    fn a_full_command_queue_never_frees_in_the_callback() {
        // The game thread can send dozens of commands a frame; the bounded channel the
        // audio thread drains must not free anything as it does (an unbounded `mpsc`
        // channel freed a block every 31 messages here: 2,000 frees in 1,000 callbacks).
        let (tx, rx) = sync_channel(CMD_QUEUE);
        let (mut m, _freed) = Mixer::new(bank(), rx, 48_000);
        let mut buf = vec![0.0f32; 512 * 2];
        let mut total = 0;
        for b in 0..1000 {
            for k in 0..62 {
                let c = if k % 2 == 0 { Cmd::Play { id: 0, gain: 0.3, pan: 0.0, pitch: 1.0 } } else { Cmd::Param { id: 0, param: 0, value: b as f32 } };
                assert!(tx.try_send(c).is_ok(), "queue has room");
            }
            let ((), n) = watched(|| m.render(&mut buf, 2));
            total += n;
        }
        assert_eq!(total, 0, "allocations or frees in the callback");
    }

    #[test]
    fn audio_keeps_commands_in_order_when_the_queue_is_full() {
        // A stalled audio thread: everything past the channel's room waits on the game
        // side and goes through in order once there is room.
        let (tx, rx) = sync_channel(4);
        let a = Audio {
            tx: Some(tx),
            overflow: Mutex::new(std::collections::VecDeque::new()),
            freed: None,
            ids: Mutex::new(ClipIds::default()),
            source_ids: Mutex::new(ClipIds::default()),
            reverbs: Mutex::new([false; 4]),
            meter: Arc::new(Meter::default()),
            rate: 48_000,
            #[cfg(any(target_os = "ios", target_os = "macos"))]
            stream: None,
            enabled: true,
        };
        for v in 0..10 {
            a.set_voice_volume(v as f32);
        }
        let got: Vec<f32> = rx.try_iter().map(|c| if let Cmd::VoiceVolume(v) = c { v } else { -1.0 }).collect();
        assert_eq!(got, [0.0, 1.0, 2.0, 3.0]);
        a.set_voice_volume(10.0);
        let got: Vec<f32> = rx.try_iter().map(|c| if let Cmd::VoiceVolume(v) = c { v } else { -1.0 }).collect();
        assert_eq!(got, [4.0, 5.0, 6.0, 7.0]);
        a.set_voice_volume(11.0);
        a.set_voice_volume(12.0);
        let got: Vec<f32> = rx.try_iter().map(|c| if let Cmd::VoiceVolume(v) = c { v } else { -1.0 }).collect();
        assert_eq!(got, [8.0, 9.0, 10.0, 11.0]);
    }

    #[test]
    fn offline_render_never_frees_either() {
        let mut m = OfflineMix::new(bank(), 48_000);
        let mut buf = vec![0.0f32; 512 * 2];
        let mut total = 0;
        for b in 0..300 {
            for k in 0..62 {
                if k % 2 == 0 {
                    m.play(0, 0.3, 0.0, 1.0);
                } else {
                    m.set_music(b as f32 / 300.0, 1);
                }
            }
            let ((), n) = watched(|| m.render(&mut buf, 2));
            total += n;
        }
        assert_eq!(total, 0, "allocations or frees in OfflineMix::render");
    }

    #[test]
    fn starting_silent_never_plays_the_score() {
        let mut m = OfflineMix::with_music(bank(), 48_000, MusicSource::Silence);
        m.set_volumes(1.0, 1.0, 1.0);
        let mut buf = vec![0.0f32; 2 * 4800];
        m.render(&mut buf, 2);
        assert!(buf.iter().all(|&v| v == 0.0), "the first samples are silent");
        // The score can still be brought in later.
        m.play_music(MusicSource::Synth, 0.0, 1.0);
        m.set_music_now(1.0, 1);
        m.render(&mut buf, 2);
        assert!(buf.iter().any(|&v| v.abs() > 0.01));
        // The default still starts with the score.
        let mut m = OfflineMix::new(bank(), 48_000);
        m.render(&mut buf, 2);
        assert!(buf.iter().any(|&v| v != 0.0));
    }

    #[test]
    fn dialogue_meters_ducks_music_and_ends() {
        // Two mixers playing the score: one says a silent line, so only the duck differs.
        let run = |say: bool| {
            let (mut m, tx, _freed) = clip_bank();
            tx.send(Cmd::Volumes { master: 1.0, sfx: 1.0, music: 1.0 }).unwrap();
            tx.send(Cmd::MusicNow { intensity: 0.6, mood: 0 }).unwrap();
            tx.send(Cmd::AddClip { id: 0, clip: Arc::new(Clip::from_f32(1, 48_000, &vec![0.0; 96_000])), max_instances: 1, base_gain: 1.0 }).unwrap();
            if say {
                tx.send(Cmd::Say { id: 0, gain: 1.0 }).unwrap();
            }
            // Measure from 1 s in, once the duck (250 ms glide) has settled.
            let mut buf = vec![0.0f32; 2 * 60_000];
            m.render(&mut buf, 2);
            let playing = m.meter.playing.load(Ordering::Acquire);
            let rms = (buf[96_000..].iter().map(|v| v * v).sum::<f32>() / 24_000.0).sqrt();
            (rms, playing, m)
        };
        let (plain, playing, _) = run(false);
        let (ducked, still, mut m) = run(true);
        assert!(!playing && still);
        let ratio = ducked / plain;
        assert!((ratio - 0.45).abs() < 0.05, "music under dialogue at {ratio:.3} of full");
        // The 2 s line ends during the next second and the music comes back up.
        let mut buf = vec![0.0f32; 2 * 96_000];
        m.render(&mut buf, 2);
        assert!(!m.meter.playing.load(Ordering::Acquire));
        assert!(m.duck > 0.99);

        // A loud line moves the meter; it falls back after the line.
        let (mut m, tx, _freed) = clip_bank();
        let tone: Vec<f32> = (0..9600).map(|i| (i as f32 * 0.1).sin() * 0.5).collect();
        tx.send(Cmd::AddClip { id: 2, clip: Arc::new(Clip::from_f32(1, 48_000, &tone)), max_instances: 1, base_gain: 1.0 }).unwrap();
        tx.send(Cmd::Say { id: 2, gain: 1.0 }).unwrap();
        let mut buf = vec![0.0f32; 2 * 4800];
        let ((), allocs) = watched(|| m.render(&mut buf, 2));
        assert_eq!(allocs, 0);
        let level = f32::from_bits(m.meter.level.load(Ordering::Relaxed));
        assert!(level > 0.5, "meter {level}");
        // 120 ms release: under 1% within a second of the line ending.
        for _ in 0..12 {
            m.render(&mut buf, 2);
        }
        assert!(!m.meter.playing.load(Ordering::Acquire));
        assert!(f32::from_bits(m.meter.level.load(Ordering::Relaxed)) < 0.01);
    }

    #[test]
    fn looper_glides_and_loops() {
        let tone: Vec<f32> = (0..480).map(|i| (i as f32 / 480.0 * std::f32::consts::TAU).sin() * 0.5).collect();
        let mut lp = Looper::new(Clip::from_f32(1, 48_000, &tone)).glide(0.0);
        let (mut l, mut r) = (vec![0.0f32; 4800], vec![0.0f32; 4800]);
        lp.render(&mut l, &mut r, 48_000);
        assert!(l.iter().all(|&v| v == 0.0), "starts silent");
        lp.set_param(Looper::GAIN, 1.0);
        lp.set_param(Looper::PITCH, f32::NAN);
        lp.render(&mut l, &mut r, 48_000);
        // Ten times through a 10 ms loop, still sounding at the end, centred.
        assert!(l[4700..].iter().any(|&v| v.abs() > 0.3));
        assert!((l[4790] - r[4790]).abs() < 1e-6);
        lp.set_param(Looper::PAN, 1.0);
        let (mut l, mut r) = (vec![0.0f32; 4800], vec![0.0f32; 4800]);
        lp.render(&mut l, &mut r, 48_000);
        assert!(l.iter().all(|v| v.abs() < 1e-6) && r.iter().any(|&v| v.abs() > 0.5));
        // With a glide, gain ramps instead of jumping.
        let mut lp = Looper::new(Clip::from_f32(1, 48_000, &tone)).glide(0.1);
        lp.set_param(Looper::GAIN, 1.0);
        let (mut l, mut r) = (vec![0.0f32; 480], vec![0.0f32; 480]);
        lp.render(&mut l, &mut r, 48_000);
        assert!(l.iter().map(|v| v.abs()).fold(0.0, f32::max) < 0.1);
    }

    #[test]
    fn music_once_ends_and_clips_cap_instances() {
        let (mut m, tx, _freed) = clip_bank();
        let a: Vec<f32> = vec![0.3; 1000];
        tx.send(Cmd::AddClip { id: 5, clip: Arc::new(Clip::from_f32(1, 48_000, &a)), max_instances: 2, base_gain: 1.0 }).unwrap();
        tx.send(Cmd::PlayMusic { src: MusicSource::Clip { id: ClipId(5), looped: false }, fade: 0.0, gain: 1.0 }).unwrap();
        for _ in 0..5 {
            tx.send(Cmd::PlayClip { id: 5, gain: 1.0, pan: 0.0, pitch: 1.0 }).unwrap();
        }
        let mut buf = vec![0.0f32; 2 * 512];
        m.render(&mut buf, 2);
        assert_eq!(m.voices.len(), 2);
        m.render(&mut buf, 2);
        m.render(&mut buf, 2);
        assert!(m.tracks.iter().flatten().all(|t| t.src == MusicSource::Synth) || m.tracks.iter().flatten().count() == 0);
        assert!(m.voices.is_empty());
    }

    #[test]
    fn hivebreakers_music_memory_and_decode_time() {
        // Local only: Hivebreakers' music (WAV, and FLAC from its iOS asset build).
        let home = std::env::var("HOME").unwrap_or_default();
        let dir = std::path::Path::new(&home).join("Desktop/Hivebreakers");
        for rel in ["assets/audio/music_camp.wav", "ios/build/assets/audio/music_camp.flac", "assets/audio/music_battle.wav", "ios/build/assets/audio/music_battle.flac"] {
            let Ok(bytes) = std::fs::read(dir.join(rel)) else { continue };
            if rel.ends_with(".flac") && cfg!(not(feature = "flac")) {
                continue;
            }
            let t = std::time::Instant::now();
            let c = Clip::decode(&bytes).unwrap();
            let dec = t.elapsed().as_secs_f64() * 1000.0;
            let t = std::time::Instant::now();
            let r = c.resampled(48_000);
            let res = t.elapsed().as_secs_f64() * 1000.0;
            eprintln!("{rel}: file {:.1} MB, {:.1} s, decoded {:.1} MB in {dec:.0} ms, resampled to 48 kHz ({:.1} MB) in {res:.0} ms", bytes.len() as f64 / 1e6, c.duration(), c.bytes() as f64 / 1e6, r.bytes() as f64 / 1e6);
        }
    }

    #[test]
    fn mixer_is_cheap() {
        let (tx, rx) = channel();
        let (mut m, _freed) = Mixer::new(bank(), rx, 48_000);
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


