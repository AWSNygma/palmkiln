//! Video playback for intros and cutscenes (feature `video`, iOS and the Mac): frames are
//! decoded in order with AVFoundation's `AVAssetReader` (H.264, HEVC, ProRes; hardware
//! decoding) and uploaded into a texture the game draws like any sprite. The game's own
//! clock drives it, so playback follows `ctx.dt` and a capture on the fixed clock shows
//! the same frame every run. The sound track decodes into a `Clip` (`Video::audio`) for the
//! mixer, so it follows the game's volumes and stays in step with the same clock.
//!
//! ```ignore
//! let mut intro = Video::open(&palmkiln::assets::asset_path("intro.mp4"))?;
//! audio.play_music(MusicSource::Clip { id: audio.add_clip(intro.audio()?, 1, 1.0)?, looped: false }, 0.0, 1.0);
//! // every frame
//! let playing = intro.update(ctx.gfx, ctx.dt);
//! if let Some(tex) = intro.texture() { frame.layer(tex, Cam::Ui); frame.rect(0.0, 0.0, w, h, Uv::FULL, Rgba::WHITE); }
//! ```

use crate::audio::Clip;
use crate::gfx::{Filter, Renderer};
use crate::sprite::TexId;
use objc2::rc::Retained;
use objc2::runtime::{AnyClass, AnyObject};
use objc2::{msg_send, Encode, Encoding, RefEncode};
use std::ffi::c_void;
use std::path::Path;

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
struct CMTime {
    value: i64,
    timescale: i32,
    flags: u32,
    epoch: i64,
}

unsafe impl Encode for CMTime {
    const ENCODING: Encoding = Encoding::Struct("?", &[i64::ENCODING, i32::ENCODING, u32::ENCODING, i64::ENCODING]);
}

impl CMTime {
    fn seconds(self) -> f64 {
        if self.timescale == 0 || self.flags & 1 == 0 {
            0.0
        } else {
            self.value as f64 / self.timescale as f64
        }
    }
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
struct CGSize {
    w: f64,
    h: f64,
}

unsafe impl Encode for CGSize {
    const ENCODING: Encoding = Encoding::Struct("CGSize", &[f64::ENCODING, f64::ENCODING]);
}

/// `CGAffineTransform`.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
struct Affine {
    a: f64,
    b: f64,
    c: f64,
    d: f64,
    tx: f64,
    ty: f64,
}

unsafe impl Encode for Affine {
    const ENCODING: Encoding = Encoding::Struct("CGAffineTransform", &[f64::ENCODING; 6]);
}

impl Affine {
    /// Quarter turns clockwise the picture needs to stand upright. Phones record sideways and
    /// say so here; other transforms (scales, slants) aren't used by video files.
    fn quarter_turns(self) -> u8 {
        if self.a.abs() >= self.b.abs() {
            if self.a < 0.0 { 2 } else { 0 }
        } else if self.b > 0.0 {
            1
        } else {
            3
        }
    }
}

/// `CMSampleBufferRef`'s target, for messages that return one (debug builds check the type).
#[repr(C)]
struct OpaqueSampleBuffer([u8; 0]);

unsafe impl RefEncode for OpaqueSampleBuffer {
    const ENCODING_REF: Encoding = Encoding::Pointer(&Encoding::Struct("opaqueCMSampleBuffer", &[]));
}

/// The output's next sample, null at the end; the caller releases it.
unsafe fn copy_next(output: &AnyObject) -> *mut c_void {
    let s: *mut OpaqueSampleBuffer = unsafe { msg_send![output, copyNextSampleBuffer] };
    s as *mut c_void
}

#[link(name = "AVFoundation", kind = "framework")]
unsafe extern "C" {}
#[link(name = "CoreVideo", kind = "framework")]
unsafe extern "C" {}
#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {}

#[link(name = "CoreMedia", kind = "framework")]
unsafe extern "C" {
    fn CMSampleBufferGetPresentationTimeStamp(sbuf: *mut c_void) -> CMTime;
    fn CMSampleBufferGetImageBuffer(sbuf: *mut c_void) -> *mut c_void;
    fn CMSampleBufferGetDataBuffer(sbuf: *mut c_void) -> *mut c_void;
    fn CMBlockBufferGetDataLength(bb: *mut c_void) -> usize;
    fn CMBlockBufferCopyDataBytes(bb: *mut c_void, offset: usize, len: usize, dest: *mut c_void) -> i32;
    fn CVPixelBufferLockBaseAddress(pb: *mut c_void, flags: u64) -> i32;
    fn CVPixelBufferUnlockBaseAddress(pb: *mut c_void, flags: u64) -> i32;
    fn CVPixelBufferGetBaseAddress(pb: *mut c_void) -> *mut c_void;
    fn CVPixelBufferGetBytesPerRow(pb: *mut c_void) -> usize;
    fn CVPixelBufferGetWidth(pb: *mut c_void) -> usize;
    fn CVPixelBufferGetHeight(pb: *mut c_void) -> usize;
    fn CFRelease(cf: *mut c_void);
}

/// A decoded sample buffer, released when dropped.
struct Sample(*mut c_void);

impl Drop for Sample {
    fn drop(&mut self) {
        unsafe { CFRelease(self.0) }
    }
}

/// What the reader gave.
enum Read {
    /// A frame at this presentation time.
    Frame(f64, Sample),
    /// A sample with no usable picture (skipped).
    Skip,
    /// No more samples: the end, or the reader stopped (`failed` when it broke, as after
    /// iOS reclaims the decoder in the background).
    End { failed: bool },
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
struct CMTimeRange {
    start: CMTime,
    duration: CMTime,
}

unsafe impl Encode for CMTimeRange {
    const ENCODING: Encoding = Encoding::Struct("?", &[CMTime::ENCODING, CMTime::ENCODING]);
}

fn nsstring(s: &str) -> Retained<AnyObject> {
    let cls = AnyClass::get(c"NSString").expect("Foundation");
    let bytes = std::ffi::CString::new(s).unwrap_or_default();
    unsafe { msg_send![cls, stringWithUTF8String: bytes.as_ptr()] }
}

fn number_u32(v: u32) -> Retained<AnyObject> {
    unsafe { msg_send![AnyClass::get(c"NSNumber").expect("Foundation"), numberWithUnsignedInt: v] }
}

fn number_bool(v: bool) -> Retained<AnyObject> {
    unsafe { msg_send![AnyClass::get(c"NSNumber").expect("Foundation"), numberWithBool: v] }
}

fn dictionary(pairs: &[(&str, Retained<AnyObject>)]) -> Retained<AnyObject> {
    let keys: Vec<Retained<AnyObject>> = pairs.iter().map(|p| nsstring(p.0)).collect();
    let kp: Vec<*const AnyObject> = keys.iter().map(Retained::as_ptr).collect();
    let vp: Vec<*const AnyObject> = pairs.iter().map(|p| Retained::as_ptr(&p.1)).collect();
    let cls = AnyClass::get(c"NSDictionary").expect("Foundation");
    unsafe { msg_send![cls, dictionaryWithObjects: vp.as_ptr(), forKeys: kp.as_ptr(), count: pairs.len()] }
}

/// The asset's first track of a media type ("vide" or "soun").
fn first_track(asset: &AnyObject, kind: &str) -> Option<Retained<AnyObject>> {
    let tracks: Option<Retained<AnyObject>> = unsafe { msg_send![asset, tracksWithMediaType: &*nsstring(kind)] };
    let tracks = tracks?;
    let n: usize = unsafe { msg_send![&*tracks, count] };
    if n == 0 {
        return None;
    }
    unsafe { msg_send![&*tracks, objectAtIndex: 0usize] }
}

fn open_asset(path: &Path) -> Result<Retained<AnyObject>, String> {
    if !path.exists() {
        return Err(format!("video: {} not found", path.display()));
    }
    let url_cls = AnyClass::get(c"NSURL").ok_or("video: no Foundation")?;
    let url: Option<Retained<AnyObject>> = unsafe { msg_send![url_cls, fileURLWithPath: &*nsstring(&path.to_string_lossy())] };
    let url = url.ok_or("video: bad path")?;
    let cls = AnyClass::get(c"AVURLAsset").ok_or("video: AVFoundation isn't linked")?;
    let none: *const AnyObject = std::ptr::null();
    let asset: Option<Retained<AnyObject>> = unsafe { msg_send![cls, URLAssetWithURL: &*url, options: none] };
    asset.ok_or_else(|| format!("video: can't open {}", path.display()))
}

/// A reader on one track of `asset` with `settings`, started.
fn reader(asset: &AnyObject, track: &AnyObject, settings: &AnyObject) -> Result<(Retained<AnyObject>, Retained<AnyObject>), String> {
    reader_from(asset, track, settings, 0.0)
}

/// A reader on one track from `start` seconds.
fn reader_from(asset: &AnyObject, track: &AnyObject, settings: &AnyObject, start: f64) -> Result<(Retained<AnyObject>, Retained<AnyObject>), String> {
    let cls = AnyClass::get(c"AVAssetReader").ok_or("video: AVFoundation isn't linked")?;
    let mut err: *mut AnyObject = std::ptr::null_mut();
    let reader: Option<Retained<AnyObject>> = unsafe { msg_send![cls, assetReaderWithAsset: asset, error: &mut err] };
    let reader = reader.ok_or("video: can't read the file")?;
    let ocls = AnyClass::get(c"AVAssetReaderTrackOutput").ok_or("video: AVFoundation isn't linked")?;
    let output: Retained<AnyObject> = unsafe { msg_send![ocls, assetReaderTrackOutputWithTrack: track, outputSettings: settings] };
    unsafe {
        let _: () = msg_send![&*output, setAlwaysCopiesSampleData: false];
        let ok: bool = msg_send![&*reader, canAddOutput: &*output];
        if !ok {
            return Err("video: can't decode this track".into());
        }
        let _: () = msg_send![&*reader, addOutput: &*output];
        if start > 0.0 {
            // From `start` to the end (kCMTimePositiveInfinity: flags valid | +infinity).
            let range = CMTimeRange { start: CMTime { value: (start * 600.0) as i64, timescale: 600, flags: 1, epoch: 0 }, duration: CMTime { value: 0, timescale: 0, flags: 1 | 4, epoch: 0 } };
            let _: () = msg_send![&*reader, setTimeRange: range];
        }
        let started: bool = msg_send![&*reader, startReading];
        if !started {
            return Err("video: can't start decoding".into());
        }
    }
    Ok((reader, output))
}

/// A video being played into a texture.
pub struct Video {
    asset: Retained<AnyObject>,
    track: Retained<AnyObject>,
    reader: Retained<AnyObject>,
    output: Retained<AnyObject>,
    w: u32,
    h: u32,
    /// Quarter turns clockwise from the stored picture to the upright one.
    turns: u8,
    /// Size of `pixels` and the texture, upright. Usually `w` x `h`; the stored picture
    /// differs when its pixels aren't square.
    stored: (u32, u32),
    duration: f64,
    /// Seconds into the video (the game's clock).
    clock: f64,
    /// The next decoded frame, not due yet: its presentation time and sample buffer.
    pending: Option<(f64, Sample)>,
    /// RGBA pixels of the frame being uploaded, reused.
    pixels: Vec<u8>,
    /// Frames uploaded so far (tests).
    shown: u64,
    tex: Option<TexId>,
    ended: bool,
    /// Start again at the end.
    pub looping: bool,
}

impl Video {
    /// Open a movie file (`.mp4`, `.mov`, `.m4v`).
    pub fn open(path: &Path) -> Result<Video, String> {
        let asset = open_asset(path)?;
        let track = first_track(&asset, "vide").ok_or("video: no video track")?;
        let size: CGSize = unsafe { msg_send![&*track, naturalSize] };
        let dur: CMTime = unsafe { msg_send![&*asset, duration] };
        let turns = {
            let t: Affine = unsafe { msg_send![&*track, preferredTransform] };
            t.quarter_turns()
        };
        let (w, h) = (size.w.round().max(1.0) as u32, size.h.round().max(1.0) as u32);
        let (w, h) = if turns % 2 == 1 { (h, w) } else { (w, h) };
        let (reader, output) = Self::video_reader(&asset, &track, 0.0)?;
        Ok(Video { asset, track, reader, output, w, h, turns, stored: (0, 0), duration: dur.seconds(), clock: 0.0, pending: None, pixels: Vec::new(), shown: 0, tex: None, ended: false, looping: false })
    }

    /// A reader of the video track from `start` seconds.
    fn video_reader(asset: &AnyObject, track: &AnyObject, start: f64) -> Result<(Retained<AnyObject>, Retained<AnyObject>), String> {
        // kCVPixelBufferPixelFormatTypeKey: kCVPixelFormatType_32BGRA.
        let settings = dictionary(&[("PixelFormatType", number_u32(u32::from_be_bytes(*b"BGRA")))]);
        reader_from(asset, track, &settings, start)
    }

    /// The size to draw it at, in pixels, upright (a video recorded in portrait is taller than
    /// wide).
    pub fn size(&self) -> (u32, u32) {
        (self.w, self.h)
    }

    pub fn duration(&self) -> f32 {
        self.duration as f32
    }

    /// Seconds played.
    pub fn time(&self) -> f32 {
        self.clock as f32
    }

    /// The last frame reached its time and nothing is looping.
    pub fn ended(&self) -> bool {
        self.ended
    }

    /// The texture with the current frame (after the first `update`).
    pub fn texture(&self) -> Option<TexId> {
        self.tex
    }

    /// Back to the start.
    pub fn restart(&mut self) -> Result<(), String> {
        self.seek_reader(0.0)?;
        self.clock = 0.0;
        self.ended = false;
        Ok(())
    }

    /// A new reader from `start` seconds (the old one is cancelled).
    fn seek_reader(&mut self, start: f64) -> Result<(), String> {
        let (reader, output) = Self::video_reader(&self.asset, &self.track, start)?;
        unsafe {
            let _: () = msg_send![&*self.reader, cancelReading];
        }
        (self.reader, self.output) = (reader, output);
        self.pending = None;
        Ok(())
    }

    /// The next sample from the reader.
    fn read_sample(&mut self) -> Read {
        objc2::rc::autoreleasepool(|_| unsafe {
            let sample = copy_next(&self.output);
            if sample.is_null() {
                // AVAssetReaderStatusFailed = 3.
                let status: isize = msg_send![&*self.reader, status];
                return Read::End { failed: status == 3 };
            }
            let sample = Sample(sample);
            if CMSampleBufferGetImageBuffer(sample.0).is_null() {
                return Read::Skip;
            }
            Read::Frame(CMSampleBufferGetPresentationTimeStamp(sample.0).seconds(), sample)
        })
    }

    /// A sample's picture, turned upright, into `self.pixels` (BGRA into RGBA); false if it
    /// has none.
    fn convert(&mut self, sample: &Sample) -> bool {
        unsafe {
            let pb = CMSampleBufferGetImageBuffer(sample.0);
            if pb.is_null() || CVPixelBufferLockBaseAddress(pb, 1) != 0 {
                return false;
            }
            let (w, h, row) = (CVPixelBufferGetWidth(pb), CVPixelBufferGetHeight(pb), CVPixelBufferGetBytesPerRow(pb));
            let base = CVPixelBufferGetBaseAddress(pb) as *const u8;
            let ok = !base.is_null() && w > 0 && h > 0;
            if ok {
                self.pixels.resize(w * h * 4, 0);
                self.stored = if self.turns % 2 == 1 { (h as u32, w as u32) } else { (w as u32, h as u32) };
                for y in 0..h {
                    let src = std::slice::from_raw_parts(base.add(y * row), w * 4);
                    if self.turns != 0 {
                        for (x, s) in src.chunks_exact(4).enumerate() {
                            let i = match self.turns {
                                1 => x * h + (h - 1 - y),
                                2 => (h - 1 - y) * w + (w - 1 - x),
                                _ => (w - 1 - x) * h + y,
                            };
                            self.pixels[i * 4..i * 4 + 4].copy_from_slice(&[s[2], s[1], s[0], 255]);
                        }
                        continue;
                    }
                    let dst = &mut self.pixels[y * w * 4..(y + 1) * w * 4];
                    for (d, s) in dst.chunks_exact_mut(4).zip(src.chunks_exact(4)) {
                        d.copy_from_slice(&[s[2], s[1], s[0], 255]);
                    }
                }
            }
            CVPixelBufferUnlockBaseAddress(pb, 1);
            ok
        }
    }

    /// Decode the next frame's pixels (tests).
    #[cfg(test)]
    fn read(&mut self) -> Option<(f64, Vec<u8>)> {
        loop {
            match self.read_sample() {
                Read::Frame(t, s) => {
                    if self.convert(&s) {
                        return Some((t, self.pixels.clone()));
                    }
                }
                Read::Skip => {}
                Read::End { .. } => return None,
            }
        }
    }

    /// Advance by `dt` seconds and show the newest frame that is due. Returns false once the
    /// video has ended (it then keeps showing its last frame). Only the frame shown is
    /// converted and uploaded; frames passed over in a long `dt` are skipped undecoded.
    pub fn update(&mut self, gfx: &mut Renderer, dt: f32) -> bool {
        if self.ended {
            return false;
        }
        self.clock += dt.max(0.0) as f64;
        let mut newest: Option<Sample> = None;
        let mut restarted = false;
        let mut reopened = false;
        loop {
            if self.pending.is_none() {
                match self.read_sample() {
                    Read::Frame(t, s) => self.pending = Some((t, s)),
                    Read::Skip => continue,
                    Read::End { failed: true } if !reopened => {
                        // The decoder was taken away (iOS, in the background): carry on
                        // from where the game's clock is.
                        reopened = true;
                        if self.seek_reader(self.clock.min(self.duration)).is_ok() {
                            continue;
                        }
                        self.ended = true;
                        break;
                    }
                    Read::End { .. } => {
                        // The last frame stays up until its time is over, then the loop
                        // starts again with the time past the end carried over, so a looping
                        // video keeps in step with its sound track.
                        if self.clock < self.duration {
                            break;
                        }
                        if self.looping && !restarted {
                            restarted = true;
                            let carry = (self.clock - self.duration).min(self.duration.max(0.0));
                            if self.restart().is_ok() {
                                self.clock = carry;
                                continue;
                            }
                        }
                        // Not looping, or a fresh reader had nothing either.
                        self.ended = !self.looping || restarted;
                        break;
                    }
                }
            }
            match &self.pending {
                Some((t, _)) if *t <= self.clock + 1e-6 => newest = self.pending.take().map(|p| p.1),
                _ => break,
            }
        }
        if let Some(sample) = newest {
            if self.convert(&sample) {
                self.shown += 1;
                match self.tex {
                    Some(t) if gfx.texture_size(t) == Some(self.stored) => gfx.update_texture(t, &self.pixels),
                    old => {
                        // The first frame, or the stored size changed part way (rare).
                        if let Some(t) = old {
                            gfx.destroy_texture(t);
                        }
                        self.tex = Some(gfx.create_texture(self.stored.0, self.stored.1, &self.pixels, Filter::Linear));
                    }
                }
            }
        }
        !self.ended
    }

    /// Decode the first sound track into a clip (16-bit stereo at 48 kHz) for the mixer.
    pub fn audio(&self) -> Result<Clip, String> {
        audio_clip(&self.asset)
    }

    /// The sound track of a movie file, without opening its video.
    pub fn audio_of(path: &Path) -> Result<Clip, String> {
        let asset = open_asset(path)?;
        audio_clip(&asset)
    }
}

fn audio_clip(asset: &AnyObject) -> Result<Clip, String> {
    let track = first_track(asset, "soun").ok_or("video: no sound track")?;
    let settings = dictionary(&[
        ("AVFormatIDKey", number_u32(u32::from_be_bytes(*b"lpcm"))),
        ("AVSampleRateKey", number_u32(48_000)),
        ("AVNumberOfChannelsKey", number_u32(2)),
        ("AVLinearPCMBitDepthKey", number_u32(16)),
        ("AVLinearPCMIsFloatKey", number_bool(false)),
        ("AVLinearPCMIsBigEndianKey", number_bool(false)),
        ("AVLinearPCMIsNonInterleaved", number_bool(false)),
    ]);
    let (_reader, output) = reader(asset, &track, &settings)?;
    let mut bytes: Vec<u8> = Vec::new();
    loop {
        let more = objc2::rc::autoreleasepool(|_| unsafe {
            let sample = copy_next(&output);
            if sample.is_null() {
                return false;
            }
            let bb = CMSampleBufferGetDataBuffer(sample);
            if !bb.is_null() {
                let n = CMBlockBufferGetDataLength(bb);
                let at = bytes.len();
                bytes.resize(at + n, 0);
                if CMBlockBufferCopyDataBytes(bb, 0, n, bytes[at..].as_mut_ptr() as *mut c_void) != 0 {
                    bytes.truncate(at);
                }
            }
            CFRelease(sample);
            true
        });
        if !more {
            break;
        }
    }
    let samples: Vec<i16> = bytes.chunks_exact(2).map(|b| i16::from_le_bytes([b[0], b[1]])).collect();
    Ok(Clip { channels: 2, rate: 48_000, samples })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn clip() -> std::path::PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("testdata/clip.mp4")
    }

    #[test]
    fn decodes_frames_in_order_on_the_game_clock() {
        // testdata/clip.mp4: 64 x 36, 10 fps, red for 0.5 s then blue, 440 Hz tone.
        let r = if crate::gfx::tests_gpu() { Some(Renderer::offscreen(16, 16)) } else { None };
        let Some(mut r) = r else { return };
        let mut v = Video::open(&clip()).expect("opens");
        assert_eq!(v.size(), (64, 36));
        assert!((v.duration() - 1.0).abs() < 0.05, "{}", v.duration());
        assert!(v.update(&mut r, 1.0 / 60.0));
        let tex = v.texture().expect("first frame uploaded");
        let mut seen = Vec::new();
        for _ in 0..70 {
            v.update(&mut r, 1.0 / 60.0);
            seen.push(v.time());
        }
        assert!(v.ended(), "ended after a second at {}", v.time());
        assert_eq!(v.texture(), Some(tex), "one texture, updated in place");
        // The colours, read straight from the decoder.
        let mut w = Video::open(&clip()).unwrap();
        let (_, first) = w.read().unwrap();
        assert!(first[0] > 200 && first[2] < 60, "red first: {:?}", &first[..4]);
        let mut last = first;
        while let Some((_, f)) = w.read() {
            last = f;
        }
        assert!(last[2] > 200 && last[0] < 60, "blue last: {:?}", &last[..4]);
        // Looping starts again instead of ending, shows every one of the ten frames each
        // time round, and keeps time with the sound track (2.5 s in, 0.5 s into a loop).
        let mut l = Video::open(&clip()).unwrap();
        l.looping = true;
        for _ in 0..150 {
            assert!(l.update(&mut r, 1.0 / 60.0));
        }
        assert!((l.time() - 0.5).abs() < 1.5 / 60.0, "{}", l.time());
        assert_eq!(l.shown, 26, "ten frames a loop: 20, then 0.0 to 0.5 s");
        // A long step skips frames without converting them, and ends a plain video.
        let mut k = Video::open(&clip()).unwrap();
        assert!(k.update(&mut r, 0.55));
        assert_eq!(k.shown, 1);
        assert!(!k.update(&mut r, 0.6));
        assert!(k.ended());
    }

    #[test]
    fn a_video_recorded_sideways_stands_upright() {
        // The test clip with its first track's matrix (in `tkhd`, 16.16 fixed point) turned.
        let plain = std::fs::read(clip()).unwrap();
        let tkhd = plain.windows(4).position(|w| w == b"tkhd").expect("a track");
        let matrix = tkhd + 4 + 40;
        let one = 0x1_0000i32;
        assert_eq!(plain[matrix..matrix + 4], one.to_be_bytes(), "identity to start with");
        let dir = std::env::temp_dir().join(format!("pk-video-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let first_frame = |name: &str, [a, b, c, d]: [i32; 4]| {
            let mut f = plain.clone();
            for (i, v) in [(0, a), (1, b), (3, c), (4, d)] {
                f[matrix + i * 4..matrix + i * 4 + 4].copy_from_slice(&v.to_be_bytes());
            }
            let p = dir.join(name);
            std::fs::write(&p, f).unwrap();
            let mut v = Video::open(&p).unwrap();
            let px = v.read().unwrap().1;
            (v.size(), v.stored, px)
        };
        let (size, _, flat) = first_frame("0.mp4", [one, 0, 0, one]);
        assert_eq!(size, (64, 36));
        let at = |px: &[u8], w: usize, x: usize, y: usize| px[(y * w + x) * 4..(y * w + x) * 4 + 4].to_vec();
        // Every pixel lands where a turn by hand puts it (right, half, left).
        for (name, m, turns) in [("90.mp4", [0, one, -one, 0], 1), ("180.mp4", [-one, 0, 0, -one], 2), ("270.mp4", [0, -one, one, 0], 3)] {
            let (size, stored, px) = first_frame(name, m);
            assert_eq!(size, if turns == 2 { (64, 36) } else { (36, 64) }, "{name}");
            assert_eq!(size, stored);
            for y in 0..36 {
                for x in 0..64 {
                    let (nx, ny) = match turns {
                        1 => (35 - y, x),
                        2 => (63 - x, 35 - y),
                        _ => (y, 63 - x),
                    };
                    assert_eq!(at(&px, size.0 as usize, nx, ny), at(&flat, 64, x, y), "{name} {x},{y}");
                }
            }
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn sound_track_decodes_to_a_clip() {
        let c = Video::audio_of(&clip()).expect("sound track");
        assert_eq!((c.channels, c.rate), (2, 48_000));
        assert!((c.duration() - 1.0).abs() < 0.1, "{}", c.duration());
        let peak = c.samples.iter().map(|s| s.unsigned_abs()).max().unwrap_or(0);
        assert!(peak > 1000, "a tone, not silence: {peak}");
        assert!(Video::open(Path::new("/nope.mp4")).is_err());
    }
}
