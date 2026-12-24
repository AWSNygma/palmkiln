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
use objc2::{msg_send, Encode, Encoding};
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
    duration: f64,
    /// Seconds into the video (the game's clock).
    clock: f64,
    /// The next decoded frame, not due yet: presentation time and RGBA pixels.
    pending: Option<(f64, Vec<u8>)>,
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
        let (reader, output) = Self::video_reader(&asset, &track)?;
        Ok(Video { asset, track, reader, output, w: size.w.round().max(1.0) as u32, h: size.h.round().max(1.0) as u32, duration: dur.seconds(), clock: 0.0, pending: None, tex: None, ended: false, looping: false })
    }

    fn video_reader(asset: &AnyObject, track: &AnyObject) -> Result<(Retained<AnyObject>, Retained<AnyObject>), String> {
        // kCVPixelBufferPixelFormatTypeKey: kCVPixelFormatType_32BGRA.
        let settings = dictionary(&[("PixelFormatType", number_u32(u32::from_be_bytes(*b"BGRA")))]);
        reader(asset, track, &settings)
    }

    /// Pixels, from the video track.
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
        let (reader, output) = Self::video_reader(&self.asset, &self.track)?;
        unsafe {
            let _: () = msg_send![&*self.reader, cancelReading];
        }
        (self.reader, self.output) = (reader, output);
        self.clock = 0.0;
        self.pending = None;
        self.ended = false;
        Ok(())
    }

    /// Decode the next frame (BGRA into RGBA).
    fn read(&mut self) -> Option<(f64, Vec<u8>)> {
        objc2::rc::autoreleasepool(|_| unsafe {
            let sample: *mut c_void = msg_send![&*self.output, copyNextSampleBuffer];
            if sample.is_null() {
                return None;
            }
            let t = CMSampleBufferGetPresentationTimeStamp(sample).seconds();
            let pb = CMSampleBufferGetImageBuffer(sample);
            let mut rgba = Vec::new();
            if !pb.is_null() && CVPixelBufferLockBaseAddress(pb, 1) == 0 {
                let (w, h, row) = (CVPixelBufferGetWidth(pb), CVPixelBufferGetHeight(pb), CVPixelBufferGetBytesPerRow(pb));
                let base = CVPixelBufferGetBaseAddress(pb) as *const u8;
                if !base.is_null() && w == self.w as usize && h == self.h as usize {
                    rgba.resize(w * h * 4, 0);
                    for y in 0..h {
                        let src = std::slice::from_raw_parts(base.add(y * row), w * 4);
                        let dst = &mut rgba[y * w * 4..(y + 1) * w * 4];
                        for (d, s) in dst.chunks_exact_mut(4).zip(src.chunks_exact(4)) {
                            d.copy_from_slice(&[s[2], s[1], s[0], 255]);
                        }
                    }
                }
                CVPixelBufferUnlockBaseAddress(pb, 1);
            }
            CFRelease(sample);
            (!rgba.is_empty()).then_some((t, rgba))
        })
    }

    /// Advance by `dt` seconds and show the newest frame that is due. Returns false once the
    /// video has ended (it then keeps showing its last frame).
    pub fn update(&mut self, gfx: &mut Renderer, dt: f32) -> bool {
        if self.ended {
            return false;
        }
        self.clock += dt.max(0.0) as f64;
        let mut newest = None;
        loop {
            if self.pending.is_none() {
                self.pending = self.read();
                if self.pending.is_none() {
                    if self.looping && self.restart().is_ok() {
                        // Keep the time past the end, so a long frame doesn't stall the loop.
                        self.clock = (self.clock - self.duration).max(0.0);
                        continue;
                    }
                    if self.clock >= self.duration {
                        self.ended = true;
                    }
                    break;
                }
            }
            match &self.pending {
                Some((t, _)) if *t <= self.clock + 1e-6 => newest = self.pending.take(),
                _ => break,
            }
        }
        if let Some((_, rgba)) = newest {
            match self.tex {
                Some(t) => gfx.update_texture(t, &rgba),
                None => self.tex = Some(gfx.create_texture(self.w, self.h, &rgba, Filter::Linear)),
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
            let sample: *mut c_void = msg_send![&*output, copyNextSampleBuffer];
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
        // Looping starts again instead of ending.
        let mut l = Video::open(&clip()).unwrap();
        l.looping = true;
        for _ in 0..150 {
            assert!(l.update(&mut r, 1.0 / 60.0));
        }
        assert!(l.time() < 1.0);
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
