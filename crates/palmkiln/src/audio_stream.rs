//! Music streamed from its file while it plays, instead of decoded whole into memory: a
//! 3-minute Ogg Vorbis track stays about 3 MB compressed instead of 35 MB of samples. A
//! worker thread decodes ahead into a ring buffer of about a second; the audio callback
//! reads from it without locking or allocating.
//!
//! ```ignore
//! let (track, handle) = MusicStream::open(&palmkiln::assets::asset_path("camp.ogg"), true, audio.sample_rate())?;
//! let id = audio.add_source(track.gain(0.0), Bus::Music).unwrap();   // follows the music volume
//! audio.set_param(id, MusicStream::GAIN, 1.0);                       // fades in over `glide`
//! if handle.finished() { audio.remove_source(id); }                   // a track played once
//! ```
//!
//! WAV, FLAC (feature `flac`) and Ogg Vorbis (feature `ogg`). Mono plays in both ears.
//! A file at another rate than the output is resampled linearly as it decodes (resample
//! music to the output rate ahead of time for the cleanest top octave). An Ogg loop is cut
//! at its last granule position, as `Clip::from_ogg` does, so it loops without a gap.

use crate::audio::Source;
use std::cell::UnsafeCell;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};
use std::sync::Arc;

/// One writer (the decoder thread), one reader (the audio callback); interleaved stereo.
struct Ring {
    buf: Box<[UnsafeCell<f32>]>,
    /// Samples written and read so far (wrapping indexes into `buf`).
    write: AtomicUsize,
    read: AtomicUsize,
}

// Safety: the writer only touches slots between `write` and `read + len`, the reader only
// slots between `read` and `write`; the atomics order the hand-over.
unsafe impl Sync for Ring {}

impl Ring {
    fn new(samples: usize) -> Ring {
        let n = samples.next_power_of_two();
        Ring { buf: (0..n).map(|_| UnsafeCell::new(0.0)).collect(), write: AtomicUsize::new(0), read: AtomicUsize::new(0) }
    }

    fn free(&self) -> usize {
        self.buf.len() - (self.write.load(Ordering::Acquire) - self.read.load(Ordering::Acquire))
    }

    fn push(&self, v: &[f32]) -> usize {
        let n = v.len().min(self.free());
        let w = self.write.load(Ordering::Relaxed);
        let mask = self.buf.len() - 1;
        for (i, &x) in v[..n].iter().enumerate() {
            unsafe { *self.buf[(w + i) & mask].get() = x };
        }
        self.write.store(w + n, Ordering::Release);
        n
    }

    /// Up to `out.len()` samples; returns how many.
    fn pop(&self, out: &mut [f32]) -> usize {
        let r = self.read.load(Ordering::Relaxed);
        let n = out.len().min(self.write.load(Ordering::Acquire) - r);
        let mask = self.buf.len() - 1;
        for (i, o) in out[..n].iter_mut().enumerate() {
            *o = unsafe { *self.buf[(r + i) & mask].get() };
        }
        self.read.store(r + n, Ordering::Release);
        n
    }
}

/// What the decoder thread and the game share.
struct Shared {
    ring: Ring,
    stop: AtomicBool,
    looped: bool,
    /// The decoder reached the end of a track that doesn't loop.
    done: AtomicBool,
    /// Callbacks that found the ring short (the decoder fell behind).
    underruns: AtomicU32,
    error: std::sync::Mutex<Option<String>>,
}

/// A streamed track, played as a [`Source`] (`Audio::add_source(stream, Bus::Music)`).
pub struct MusicStream {
    shared: Arc<Shared>,
    gain: [f32; 2],
    glide: f32,
    /// Stereo frames read from the ring this callback.
    scratch: [f32; 512],
    /// All of the stream has been played (the ring drained after the decoder finished).
    drained: Arc<AtomicBool>,
}

/// The game's side of a stream: whether it has finished and how it's keeping up.
#[derive(Clone)]
pub struct StreamHandle {
    shared: Arc<Shared>,
    drained: Arc<AtomicBool>,
}

impl StreamHandle {
    /// A track that doesn't loop has played to its end, or was dropped before it did
    /// (`Audio::remove_source`, or at once when there is no audio device or `PK_MUTE` is
    /// set, so a game that waits for a track doesn't wait forever in a muted run).
    pub fn finished(&self) -> bool {
        self.drained.load(Ordering::Acquire) || (!self.shared.looped && self.shared.stop.load(Ordering::Acquire))
    }

    /// Times the audio callback found nothing decoded (the decoder thread fell behind).
    pub fn underruns(&self) -> u32 {
        self.shared.underruns.load(Ordering::Relaxed)
    }

    /// A decoding error, if the stream stopped on one.
    pub fn error(&self) -> Option<String> {
        self.shared.error.lock().ok().and_then(|e| e.clone())
    }
}

impl MusicStream {
    /// Param: loudness 0.. (glides over `glide`).
    pub const GAIN: u16 = 0;

    /// Stream the file at `path`, at `rate` (`Audio::sample_rate()`), looping or once.
    pub fn open(path: &Path, looped: bool, rate: u32) -> Result<(MusicStream, StreamHandle), String> {
        let bytes = std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
        Self::from_bytes(bytes, looped, rate)
    }

    /// Stream a file already in memory (compressed; it is decoded as it plays).
    pub fn from_bytes(bytes: Vec<u8>, looped: bool, rate: u32) -> Result<(MusicStream, StreamHandle), String> {
        let mut dec = decoder(Arc::new(bytes))?;
        let rate = rate.max(1);
        let shared = Arc::new(Shared {
            // About a second ahead.
            ring: Ring::new(rate as usize * 2),
            stop: AtomicBool::new(false),
            looped,
            done: AtomicBool::new(false),
            underruns: AtomicU32::new(0),
            error: std::sync::Mutex::new(None),
        });
        let s = shared.clone();
        std::thread::Builder::new()
            .name("palmkiln-music".into())
            .spawn(move || decode_loop(&mut *dec, &s, rate))
            .map_err(|e| e.to_string())?;
        let drained = Arc::new(AtomicBool::new(false));
        let handle = StreamHandle { shared: shared.clone(), drained: drained.clone() };
        Ok((MusicStream { shared, gain: [1.0; 2], glide: 0.25, scratch: [0.0; 512], drained }, handle))
    }

    /// Start at this gain (default 1).
    pub fn gain(mut self, gain: f32) -> MusicStream {
        self.gain = [gain.max(0.0); 2];
        self
    }

    /// Seconds for the gain to get most of the way (63%) to a new value (default 0.25).
    pub fn glide(mut self, secs: f32) -> MusicStream {
        self.glide = secs.max(0.0);
        self
    }
}

impl Drop for MusicStream {
    fn drop(&mut self) {
        self.shared.stop.store(true, Ordering::Release);
    }
}

impl Source for MusicStream {
    fn render(&mut self, l: &mut [f32], r: &mut [f32], rate: u32) {
        let k = if self.glide > 0.0 { 1.0 - (-1.0 / (self.glide * rate.max(1) as f32)).exp() } else { 1.0 };
        let mut at = 0;
        let mut short = false;
        while at < l.len() {
            let want = ((l.len() - at) * 2).min(self.scratch.len());
            let got = self.shared.ring.pop(&mut self.scratch[..want]);
            for f in 0..got / 2 {
                self.gain[0] += (self.gain[1] - self.gain[0]) * k;
                l[at + f] += self.scratch[f * 2] * self.gain[0];
                r[at + f] += self.scratch[f * 2 + 1] * self.gain[0];
            }
            at += got / 2;
            if got < want {
                short = true;
                break;
            }
        }
        if short {
            if self.shared.done.load(Ordering::Acquire) {
                self.drained.store(true, Ordering::Release);
            } else {
                self.shared.underruns.fetch_add(1, Ordering::Relaxed);
            }
        }
    }

    fn set_param(&mut self, param: u16, value: f32) {
        if param == Self::GAIN && value.is_finite() {
            self.gain[1] = value.max(0.0);
        }
    }
}

/// Decodes a file a block at a time into interleaved 16-bit samples.
trait Decoder: Send {
    fn channels(&self) -> usize;
    fn rate(&self) -> u32;
    /// Append the next block; false at the end.
    fn next(&mut self, out: &mut Vec<i16>) -> Result<bool, String>;
    /// Back to the start (for a loop).
    fn rewind(&mut self) -> Result<(), String>;
}

fn decoder(bytes: Arc<Vec<u8>>) -> Result<Box<dyn Decoder>, String> {
    if bytes.starts_with(b"RIFF") {
        return Ok(Box::new(Wav::new(bytes)?));
    }
    if bytes.starts_with(b"fLaC") {
        #[cfg(feature = "flac")]
        return Ok(Box::new(Flac::new(bytes)?));
        #[cfg(not(feature = "flac"))]
        return Err("FLAC needs palmkiln's `flac` feature".into());
    }
    if bytes.starts_with(b"OggS") {
        #[cfg(feature = "ogg")]
        return Ok(Box::new(Ogg::new(bytes)?));
        #[cfg(not(feature = "ogg"))]
        return Err("Ogg Vorbis needs palmkiln's `ogg` feature".into());
    }
    Err("not a WAV, FLAC or Ogg Vorbis file".into())
}

/// The decoder thread: keep the ring about full, stereo at `rate`, until told to stop.
fn decode_loop(dec: &mut dyn Decoder, s: &Shared, rate: u32) {
    let ch = dec.channels().clamp(1, 2);
    let step = dec.rate() as f64 / rate as f64;
    let mut block: Vec<i16> = Vec::new();
    // Decoded stereo samples not yet in the ring, from `sent` on.
    let mut out: Vec<f32> = Vec::new();
    let mut sent = 0;
    // Resampler: position in the source frames, where index 0 is `prev`, the last frame of
    // the block before (so interpolation runs across the join), and frame i is index i + 1.
    let mut pos = 0.0f64;
    let mut prev = [0.0f32; 2];
    let mut finished = false;
    // Frames decoded since the start of the file, this time round.
    let mut played = 0usize;
    while !s.stop.load(Ordering::Acquire) {
        if sent < out.len() {
            sent += s.ring.push(&out[sent..]);
            if sent < out.len() {
                // The ring holds over a second; a few looks before it's half empty are plenty.
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
            continue;
        }
        if finished {
            s.done.store(true, Ordering::Release);
            return;
        }
        out.clear();
        sent = 0;
        block.clear();
        let more = match dec.next(&mut block) {
            Ok(m) => m,
            Err(e) => {
                if let Ok(mut err) = s.error.lock() {
                    *err = Some(e);
                }
                false
            }
        };
        let frames = block.len() / ch;
        played += frames;
        let frame = |i: usize| -> [f32; 2] {
            let a = block[i * ch] as f32 / 32768.0;
            let b = if ch == 2 { block[i * ch + 1] as f32 / 32768.0 } else { a };
            [a, b]
        };
        if (step - 1.0).abs() < 1e-9 {
            for i in 0..frames {
                out.extend_from_slice(&frame(i));
            }
        } else {
            let at = |j: usize| if j == 0 { prev } else { frame(j - 1) };
            while pos < frames as f64 {
                let j = pos.floor() as usize;
                let t = (pos - pos.floor()) as f32;
                let (a, b) = (at(j), at(j + 1));
                out.push(a[0] + (b[0] - a[0]) * t);
                out.push(a[1] + (b[1] - a[1]) * t);
                pos += step;
            }
            pos -= frames as f64;
            if frames > 0 {
                prev = frame(frames - 1);
            }
        }
        if !more {
            // A file with nothing to play (no samples, or broken from its first block) would
            // loop without ever filling the ring or resting.
            finished = !s.looped || played == 0 || dec.rewind().is_err();
            if s.looped && played == 0 {
                if let Ok(mut err) = s.error.lock() {
                    err.get_or_insert_with(|| "nothing to play".into());
                }
            }
            played = 0;
        }
    }
}

/// PCM WAV: the data chunk read a block at a time.
struct Wav {
    bytes: Arc<Vec<u8>>,
    data: (usize, usize),
    at: usize,
    ch: usize,
    rate: u32,
    bits: u16,
    float: bool,
    align: usize,
}

impl Wav {
    fn new(bytes: Arc<Vec<u8>>) -> Result<Wav, String> {
        let b = &bytes[..];
        if b.len() < 12 || &b[8..12] != b"WAVE" {
            return Err("not a RIFF WAVE file".into());
        }
        let u16le = |o: usize| u16::from_le_bytes([b[o], b[o + 1]]);
        let u32le = |o: usize| u32::from_le_bytes([b[o], b[o + 1], b[o + 2], b[o + 3]]);
        let (mut fmt, mut data) = (None, None);
        let mut o = 12;
        while o + 8 <= b.len() {
            let size = (u32le(o + 4) as usize).min(b.len() - o - 8);
            match &b[o..o + 4] {
                b"fmt " if size >= 16 => {
                    let mut tag = u16le(o + 8);
                    if tag == 0xFFFE && size >= 26 {
                        tag = u16le(o + 8 + 24);
                    }
                    fmt = Some((tag, u16le(o + 10), u32le(o + 12), u16le(o + 20), u16le(o + 22)));
                }
                b"data" => data = Some((o + 8, o + 8 + size)),
                _ => {}
            }
            o += 8 + size + (size & 1);
        }
        let (tag, ch, rate, align, bits) = fmt.ok_or("WAV without a fmt chunk")?;
        let data = data.ok_or("WAV without a data chunk")?;
        let ok = matches!((tag, bits), (1, 8) | (1, 16) | (1, 24) | (1, 32) | (3, 32));
        if !ok || ch == 0 || rate == 0 || (align as usize) < ch as usize * (bits as usize).div_ceil(8) {
            return Err(format!("unsupported WAV for streaming: format {tag}, {bits} bits, {ch} channels"));
        }
        Ok(Wav { at: data.0, bytes, data, ch: ch as usize, rate, bits, float: tag == 3, align: align as usize })
    }
}

impl Decoder for Wav {
    fn channels(&self) -> usize {
        self.ch.min(2)
    }
    fn rate(&self) -> u32 {
        self.rate
    }
    fn next(&mut self, out: &mut Vec<i16>) -> Result<bool, String> {
        let b = &self.bytes[..];
        let bps = (self.bits as usize).div_ceil(8);
        let end = (self.at + 4096 * self.align).min(self.data.1);
        while self.at + self.align <= end {
            for c in 0..self.ch.min(2) {
                let s = &b[self.at + c * bps..];
                out.push(match (self.float, self.bits) {
                    (true, _) => (f32::from_le_bytes([s[0], s[1], s[2], s[3]]).clamp(-1.0, 1.0) * 32767.0) as i16,
                    (_, 8) => ((s[0] as i16) - 128) << 8,
                    (_, 16) => i16::from_le_bytes([s[0], s[1]]),
                    (_, 24) => i16::from_le_bytes([s[1], s[2]]),
                    _ => i16::from_le_bytes([s[2], s[3]]),
                });
            }
            self.at += self.align;
        }
        Ok(self.at + self.align <= self.data.1)
    }
    fn rewind(&mut self) -> Result<(), String> {
        self.at = self.data.0;
        Ok(())
    }
}

#[cfg(feature = "flac")]
struct Flac {
    bytes: Arc<Vec<u8>>,
    reader: claxon::FlacReader<std::io::Cursor<ArcBytes>>,
    buf: Vec<i32>,
    ch: usize,
    bits: u32,
    rate: u32,
}

/// `Arc<Vec<u8>>` as a byte slice for `Cursor`.
#[cfg(any(feature = "flac", feature = "ogg"))]
#[derive(Clone)]
struct ArcBytes(Arc<Vec<u8>>);

#[cfg(any(feature = "flac", feature = "ogg"))]
impl AsRef<[u8]> for ArcBytes {
    fn as_ref(&self) -> &[u8] {
        &self.0
    }
}

#[cfg(feature = "flac")]
impl Flac {
    fn new(bytes: Arc<Vec<u8>>) -> Result<Flac, String> {
        let reader = claxon::FlacReader::new(std::io::Cursor::new(ArcBytes(bytes.clone()))).map_err(|e| format!("FLAC: {e}"))?;
        let info = reader.streaminfo();
        if info.channels == 0 || !(4..=32).contains(&info.bits_per_sample) {
            return Err(format!("FLAC: {} channels, {} bits", info.channels, info.bits_per_sample));
        }
        Ok(Flac { ch: info.channels as usize, bits: info.bits_per_sample, rate: info.sample_rate, reader, bytes, buf: Vec::new() })
    }
}

#[cfg(feature = "flac")]
impl Decoder for Flac {
    fn channels(&self) -> usize {
        self.ch.min(2)
    }
    fn rate(&self) -> u32 {
        self.rate
    }
    fn next(&mut self, out: &mut Vec<i16>) -> Result<bool, String> {
        let buf = std::mem::take(&mut self.buf);
        let mut blocks = self.reader.blocks();
        match blocks.read_next_or_eof(buf).map_err(|e| format!("FLAC: {e}"))? {
            Some(block) => {
                let n = block.duration() as usize;
                let shift = |v: i32| -> i16 {
                    if self.bits > 16 {
                        (v >> (self.bits - 16)) as i16
                    } else {
                        (v << (16 - self.bits)) as i16
                    }
                };
                if self.ch >= 2 {
                    let (l, r) = (block.channel(0), block.channel(1));
                    for i in 0..n {
                        out.push(shift(l[i]));
                        out.push(shift(r[i]));
                    }
                } else {
                    out.extend(block.channel(0)[..n].iter().map(|&v| shift(v)));
                }
                self.buf = block.into_buffer();
                Ok(true)
            }
            None => Ok(false),
        }
    }
    fn rewind(&mut self) -> Result<(), String> {
        *self = Flac::new(self.bytes.clone())?;
        Ok(())
    }
}

#[cfg(feature = "ogg")]
struct Ogg {
    bytes: Arc<Vec<u8>>,
    reader: lewton::inside_ogg::OggStreamReader<std::io::Cursor<ArcBytes>>,
    ch: usize,
    rate: u32,
    /// Frames in the track (the last page's granule position), and frames given out.
    total: Option<u64>,
    given: u64,
}

#[cfg(feature = "ogg")]
impl Ogg {
    fn new(bytes: Arc<Vec<u8>>) -> Result<Ogg, String> {
        let reader = lewton::inside_ogg::OggStreamReader::new(std::io::Cursor::new(ArcBytes(bytes.clone()))).map_err(|e| format!("Ogg: {e}"))?;
        let ch = reader.ident_hdr.audio_channels as usize;
        if ch == 0 {
            return Err("Ogg: no channels".into());
        }
        let rate = reader.ident_hdr.audio_sample_rate;
        Ok(Ogg { total: last_granule(&bytes), bytes, reader, ch, rate, given: 0 })
    }
}

/// The granule position of the file's last Ogg page (its length in frames).
#[cfg(feature = "ogg")]
fn last_granule(b: &[u8]) -> Option<u64> {
    let mut i = b.len().checked_sub(27)?;
    loop {
        if &b[i..i + 4] == b"OggS" {
            let g = i64::from_le_bytes(b[i + 6..i + 14].try_into().ok()?);
            return (g >= 0).then_some(g as u64);
        }
        i = i.checked_sub(1)?;
    }
}

#[cfg(feature = "ogg")]
impl Decoder for Ogg {
    fn channels(&self) -> usize {
        self.ch.min(2)
    }
    fn rate(&self) -> u32 {
        self.rate
    }
    fn next(&mut self, out: &mut Vec<i16>) -> Result<bool, String> {
        let out_ch = self.ch.min(2);
        loop {
            let Some(packet) = self.reader.read_dec_packet_itl().map_err(|e| format!("Ogg: {e}"))? else { return Ok(false) };
            let mut frames = (packet.len() / self.ch) as u64;
            if let Some(t) = self.total {
                frames = frames.min(t.saturating_sub(self.given));
            }
            if frames == 0 && packet.is_empty() {
                continue;
            }
            for f in packet.chunks_exact(self.ch).take(frames as usize) {
                out.extend_from_slice(&f[..out_ch]);
            }
            self.given += frames;
            return Ok(self.total.is_none_or(|t| self.given < t));
        }
    }
    fn rewind(&mut self) -> Result<(), String> {
        *self = Ogg::new(self.bytes.clone())?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A WAV of `secs` of a 440 Hz tone, mono 16-bit at `rate`.
    fn wav(secs: f32, rate: u32) -> Vec<u8> {
        let n = (secs * rate as f32) as usize;
        let mut d = Vec::new();
        for i in 0..n {
            let v = ((i as f32 / rate as f32 * 440.0 * std::f32::consts::TAU).sin() * 16000.0) as i16;
            d.extend_from_slice(&v.to_le_bytes());
        }
        let mut b = Vec::new();
        b.extend_from_slice(b"RIFF");
        b.extend_from_slice(&(36 + d.len() as u32).to_le_bytes());
        b.extend_from_slice(b"WAVEfmt ");
        b.extend_from_slice(&16u32.to_le_bytes());
        b.extend_from_slice(&1u16.to_le_bytes());
        b.extend_from_slice(&1u16.to_le_bytes());
        b.extend_from_slice(&rate.to_le_bytes());
        b.extend_from_slice(&(rate * 2).to_le_bytes());
        b.extend_from_slice(&2u16.to_le_bytes());
        b.extend_from_slice(&16u16.to_le_bytes());
        b.extend_from_slice(b"data");
        b.extend_from_slice(&(d.len() as u32).to_le_bytes());
        b.extend_from_slice(&d);
        b
    }

    /// Pull `frames` from the source in 256-frame callbacks, waiting for the decoder.
    fn play(s: &mut MusicStream, frames: usize, rate: u32) -> (Vec<f32>, Vec<f32>) {
        let (mut l, mut r) = (vec![0.0; frames], vec![0.0; frames]);
        let mut at = 0;
        while at < frames {
            let n = 256.min(frames - at);
            // Give the decoder thread a moment to stay ahead (a real callback is 5 ms apart).
            std::thread::sleep(std::time::Duration::from_micros(300));
            s.render(&mut l[at..at + n], &mut r[at..at + n], rate);
            at += n;
        }
        (l, r)
    }

    #[test]
    fn streams_a_wav_once_and_finishes() {
        let (mut s, h) = MusicStream::from_bytes(wav(0.25, 48_000), false, 48_000).unwrap();
        std::thread::sleep(std::time::Duration::from_millis(50));
        let (l, r) = play(&mut s, 18_000, 48_000);
        assert_eq!(l, r, "mono in both ears");
        let peak = l.iter().fold(0.0f32, |m, v| m.max(v.abs()));
        assert!((peak - 16000.0 / 32768.0).abs() < 0.01, "{peak}");
        assert!(l[12_100..].iter().all(|v| *v == 0.0), "silent after its 12,000 frames");
        assert!(h.finished() && h.error().is_none());
    }

    #[test]
    fn loops_and_resamples() {
        // 44.1 kHz into 48 kHz, looped: never finishes, never runs dry, keeps its level.
        let (mut s, h) = MusicStream::from_bytes(wav(0.1, 44_100), true, 48_000).unwrap();
        std::thread::sleep(std::time::Duration::from_millis(50));
        let (l, _) = play(&mut s, 24_000, 48_000);
        assert!(!h.finished());
        let quiet = l[1000..].chunks(480).filter(|c| c.iter().fold(0.0f32, |m, v| m.max(v.abs())) < 0.3).count();
        assert_eq!(quiet, 0, "the tone continues across loops");
        // Dropping the source stops its thread.
        drop(s);
    }

    #[test]
    fn gain_glides_and_formats_are_checked() {
        let (s, _) = MusicStream::from_bytes(wav(0.5, 48_000), true, 48_000).unwrap();
        let mut s = s.gain(0.0).glide(0.01);
        std::thread::sleep(std::time::Duration::from_millis(50));
        let (l, _) = play(&mut s, 2400, 48_000);
        assert!(l.iter().all(|v| v.abs() < 1e-6), "starts silent");
        s.set_param(MusicStream::GAIN, 1.0);
        let (l, _) = play(&mut s, 4800, 48_000);
        assert!(l[4000..].iter().fold(0.0f32, |m, v| m.max(v.abs())) > 0.45, "faded in");
        assert!(MusicStream::from_bytes(b"nope".to_vec(), false, 48_000).is_err());
    }

    #[test]
    fn an_empty_loop_stops_and_a_dropped_track_is_finished() {
        let (s, h) = MusicStream::from_bytes(wav(0.0, 48_000), true, 48_000).unwrap();
        for _ in 0..100 {
            if s.shared.done.load(Ordering::Acquire) {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert!(s.shared.done.load(Ordering::Acquire), "its thread ended instead of spinning");
        assert_eq!(h.error().as_deref(), Some("nothing to play"));
        // What a muted `Audio` does with a source: drop it unplayed.
        let (s, h) = MusicStream::from_bytes(wav(0.5, 48_000), false, 48_000).unwrap();
        assert!(!h.finished());
        drop(s);
        assert!(h.finished());
        let (s, h) = MusicStream::from_bytes(wav(0.5, 48_000), true, 48_000).unwrap();
        drop(s);
        assert!(!h.finished(), "a loop never finishes");
    }

    #[cfg(feature = "ogg")]
    #[test]
    fn streams_ogg_like_the_decoded_clip() {
        let bytes = std::fs::read(concat!(env!("CARGO_MANIFEST_DIR"), "/testdata/tone.ogg")).unwrap();
        let clip = crate::audio::Clip::from_ogg(&bytes).unwrap();
        let (mut s, h) = MusicStream::from_bytes(bytes, false, clip.rate).unwrap();
        std::thread::sleep(std::time::Duration::from_millis(100));
        let frames = clip.frames();
        let (l, _) = play(&mut s, frames + 2000, clip.rate);
        let ch = clip.channels as usize;
        for i in (0..frames).step_by(997) {
            let want = clip.samples[i * ch] as f32 / 32768.0;
            assert!((l[i] - want).abs() < 2e-4, "frame {i}: {} vs {want}", l[i]);
        }
        assert!(h.finished());
    }
}
