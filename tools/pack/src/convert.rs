//! Single files: checked by reading them as the engine does, and converted where that helps.

use crate::rules::Rules;
use crate::{kb, Made};
use palmkiln::audio::Clip;
use palmkiln::image::Image;

pub fn build(name: &str, bytes: &[u8], rules: &Rules) -> Result<Made, String> {
    let ext = name.rsplit_once('.').map_or(String::new(), |e| e.1.to_lowercase());
    let mut notes = Vec::new();
    let copy = |notes| Ok(Made { files: vec![("", bytes.to_vec())], notes });
    if bytes.is_empty() && ["png", "ktx2", "wav", "flac", "ogg", "glb", "ttf", "otf", "json"].contains(&ext.as_str()) {
        return Err("empty".into());
    }
    match ext.as_str() {
        "png" => {
            let img = Image::from_png(bytes)?;
            if img.w > 16384 || img.h > 16384 {
                return Err(format!("{}x{}: no iPhone takes more than 16384", img.w, img.h));
            }
            if !rules.astc {
                return copy(notes);
            }
            if img.w % 4 != 0 || img.h % 4 != 0 {
                notes.push(format!("{}x{} isn't a multiple of 4, so it stays a PNG: {} on the GPU", img.w, img.h, kb(img.data.len())));
                return copy(notes);
            }
            let levels = if rules.mips { 32 - img.w.max(img.h).leading_zeros() } else { 1 };
            notes.push(format!("{} on the GPU, was {}", kb(img.data.len() / 4), kb(img.data.len())));
            Ok(Made { files: vec![("ktx2", texture(&img, rules, levels)?)], notes })
        }
        "ktx2" => palmkiln::ktx2::decode(bytes).and_then(|_| copy(notes)),
        "wav" => {
            let clip = sound(bytes)?;
            if clip.duration() < rules.ogg_from_secs {
                return copy(notes);
            }
            let ogg = vorbis(&clip, rules.ogg_quality)?;
            // Loops depend on the length.
            let back = Clip::from_ogg(&ogg)?;
            if back.frames() != clip.frames() {
                return Err(format!("came out {} samples long, not {}", back.frames(), clip.frames()));
            }
            Ok(Made { files: vec![("ogg", ogg)], notes })
        }
        "flac" | "ogg" => sound(bytes).and_then(|_| copy(notes)),
        "glb" => {
            let m = palmkiln::ModelData::from_glb(bytes)?;
            notes.extend(m.warnings.iter().cloned());
            copy(notes)
        }
        "ttf" | "otf" => palmkiln::text::Text::new().add_font(bytes).and_then(|_| copy(notes)),
        "json" => {
            let text = std::str::from_utf8(bytes).map_err(|e| e.to_string())?;
            palmkiln::json::Json::parse(text).and_then(|_| copy(notes))
        }
        _ => copy(notes),
    }
}

/// A KTX2 file, read back to be sure of it.
pub fn texture(img: &Image, rules: &Rules, levels: u32) -> Result<Vec<u8>, String> {
    let f = crate::astc::ktx2(img, rules.quality, levels)?;
    palmkiln::ktx2::decode(&f)?;
    Ok(f)
}

fn sound(bytes: &[u8]) -> Result<Clip, String> {
    let c = Clip::decode(bytes)?;
    if c.frames() == 0 { Err("no sound in it".into()) } else { Ok(c) }
}

fn vorbis(clip: &Clip, quality: f32) -> Result<Vec<u8>, String> {
    use vorbis_rs::{VorbisBitrateManagementStrategy as B, VorbisEncoderBuilder};
    let ch = clip.channels as usize;
    let rate = clip.rate.try_into().map_err(|_| "no sample rate")?;
    // A fixed serial number, so the same sound always makes the same file.
    let mut b = VorbisEncoderBuilder::new_with_serial(rate, clip.channels.try_into().map_err(|_| "no channels")?, Vec::new(), 1);
    let mut enc = b.bitrate_management_strategy(B::QualityVbr { target_quality: quality }).build().map_err(|e| e.to_string())?;
    for block in clip.samples.chunks(4096 * ch) {
        let planes: Vec<Vec<f32>> = (0..ch).map(|c| block[c..].iter().step_by(ch).map(|&s| s as f32 / 32768.0).collect()).collect();
        enc.encode_audio_block(&planes).map_err(|e| e.to_string())?;
    }
    enc.finish().map_err(|e| e.to_string())
}
