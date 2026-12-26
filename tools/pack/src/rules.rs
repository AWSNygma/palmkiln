//! Settings, from `pack.json`.

use palmkiln::json::Json;

/// What `pack.json` can set, for its folder and those inside it. All optional:
///
/// ```json
/// { "textures": "astc", "quality": 60, "mips": false,
///   "trim": true, "pad": 4, "extrude": false, "max": 4096,
///   "ogg_from_secs": 3, "ogg_quality": 0.5 }
/// ```
#[derive(Clone, Debug, PartialEq)]
pub struct Rules {
    /// `"astc"`, or `"png"` to leave PNGs as they are (pixel art, art that is changed at run
    /// time).
    pub astc: bool,
    /// ASTC effort, 0 to 100.
    pub quality: f32,
    /// Smaller copies for pictures drawn at less than their size.
    pub mips: bool,
    /// Atlases: cut transparent edges off.
    pub trim: bool,
    /// Atlases: empty pixels between pictures (rounded up to a multiple of 4).
    pub pad: u32,
    /// Atlases: fill those by repeating each picture's edge, for tiles that must meet without
    /// a seam.
    pub extrude: bool,
    /// Atlases: the largest side.
    pub max: u32,
    /// WAVs at least this long become Ogg Vorbis; shorter ones stay WAV, which plays without
    /// decoding.
    pub ogg_from_secs: f32,
    /// -0.1 to 1; 0.5 is about 160 kbit/s for stereo music.
    pub ogg_quality: f32,
}

impl Default for Rules {
    fn default() -> Rules {
        Rules { astc: true, quality: 60.0, mips: false, trim: true, pad: 4, extrude: false, max: 4096, ogg_from_secs: 3.0, ogg_quality: 0.5 }
    }
}

impl Rules {
    pub fn read(&mut self, json: &str) -> Result<(), String> {
        let doc = Json::parse(json)?;
        for (k, v) in doc.as_object().ok_or("expected an object")? {
            let num = |lo: f32, hi: f32| v.as_f32().filter(|n| (lo..=hi).contains(n)).ok_or(format!("{k}: expected a number from {lo} to {hi}"));
            let on = || v.as_bool().ok_or(format!("{k}: expected true or false"));
            match k.as_str() {
                "textures" => {
                    self.astc = match v.as_str() {
                        Some("astc") => true,
                        Some("png") => false,
                        _ => return Err("textures: expected \"astc\" or \"png\"".into()),
                    }
                }
                "quality" => self.quality = num(0.0, 100.0)?,
                "mips" => self.mips = on()?,
                "trim" => self.trim = on()?,
                "pad" => self.pad = (num(0.0, 64.0)? as u32).next_multiple_of(4),
                "extrude" => self.extrude = on()?,
                "max" => self.max = num(64.0, 16384.0)? as u32 / 4 * 4,
                "ogg_from_secs" => self.ogg_from_secs = num(0.0, f32::MAX)?,
                "ogg_quality" => self.ogg_quality = num(-0.1, 1.0)?,
                _ => return Err(format!("unknown setting {k}")),
            }
        }
        Ok(())
    }
}
