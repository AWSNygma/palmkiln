//! Sprites by name from an atlas that `tools/pack` made: one compressed texture and a JSON
//! file that says where each picture went.
//!
//! ```ignore
//! // art/units.atlas/tank.png, walk_01.png, walk_02.png ... packed into assets/units.*
//! let units = Atlas::open(ctx.gfx, "units")?;                    // feature `ktx2`
//! let walk = units.clip("walk", 12.0).ok_or("no walk")?;         // walk_01, walk_02, ... (anim2d)
//! // each frame
//! frame.layer(units.tex, Cam::World);
//! units["tank"].draw(frame, tank.x, tank.y, 0.5, Rgba::WHITE);   // centred, half size
//! ```

use crate::anim2d::{Clip, Frame2D, Playback};
use crate::json::Json;
use crate::sprite::{Frame, Rgba, TexId, Uv};
use std::collections::BTreeMap;

/// One picture in an atlas.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Region {
    pub uv: Uv,
    /// Pixels kept, after its transparent edges were trimmed.
    pub size: [f32; 2],
    /// The picture's size before that.
    pub full: [f32; 2],
    /// From the centre of the full picture to the centre of what was kept, in pixels.
    pub offset: [f32; 2],
}

impl Region {
    /// Draw it on the current layer with the full picture's centre at `x, y`, `scale` units a
    /// pixel: trimming doesn't move it.
    pub fn draw(&self, frame: &mut Frame, x: f32, y: f32, scale: f32, color: Rgba) {
        frame.quad(x + self.offset[0] * scale, y + self.offset[1] * scale, self.size[0] * scale, self.size[1] * scale, self.uv, color);
    }

    /// Draw it with the full picture filling a rectangle.
    pub fn draw_in(&self, frame: &mut Frame, x: f32, y: f32, w: f32, h: f32, color: Rgba) {
        let (sx, sy) = (w / self.full[0], h / self.full[1]);
        frame.quad(x + w * 0.5 + self.offset[0] * sx, y + h * 0.5 + self.offset[1] * sy, self.size[0] * sx, self.size[1] * sy, self.uv, color);
    }
}

/// Named pictures in one texture.
#[derive(Clone, Debug)]
pub struct Atlas {
    pub tex: TexId,
    /// The texture's size in pixels.
    pub w: u32,
    pub h: u32,
    regions: BTreeMap<String, Region>,
}

impl Atlas {
    /// The atlas `name` from the game's assets: `name.ktx2` and `name.json`.
    #[cfg(feature = "ktx2")]
    pub fn open(gfx: &mut crate::Renderer, name: &str) -> Result<Atlas, String> {
        let read = |ext: &str| crate::assets::read_asset(format!("{name}.{ext}")).map_err(|e| e.to_string());
        let json = String::from_utf8(read("json")?).map_err(|e| format!("{name}.json: {e}"))?;
        let data = crate::ktx2::decode(&read("ktx2")?).map_err(|e| format!("{name}.ktx2: {e}"))?;
        let mut a = Atlas::parse(&json, TexId(0)).map_err(|e| format!("{name}.json: {e}"))?;
        if (a.w, a.h) != (data.width, data.height) {
            return Err(format!("{name}: the JSON is for a {}x{} texture, not {}x{}: pack again", a.w, a.h, data.width, data.height));
        }
        a.tex = gfx.create_texture_data(&data, crate::Filter::Linear)?;
        Ok(a)
    }

    /// The JSON alone, for a texture loaded some other way (or on another thread).
    pub fn parse(json: &str, tex: TexId) -> Result<Atlas, String> {
        let doc = Json::parse(json)?;
        let nums = |v: Option<&Json>, n: usize, what: &str| -> Result<Vec<f32>, String> {
            let v: Vec<f32> = v.map_or(&[][..], Json::as_array).iter().filter_map(Json::as_f32).filter(|v| *v >= 0.0).collect();
            if v.len() == n { Ok(v) } else { Err(format!("{what}: expected {n} numbers")) }
        };
        let size = nums(doc.get("size"), 2, "size")?;
        let (w, h) = (size[0] as u32, size[1] as u32);
        if w == 0 || h == 0 {
            return Err("size: empty".into());
        }
        let mut regions = BTreeMap::new();
        for (name, r) in doc.get("sprites").and_then(Json::as_object).ok_or("no sprites")? {
            // x, y, w, h in the texture; where that sat in the full picture; its size.
            let v = nums(Some(r), 8, name)?;
            if v[0] + v[2] > w as f32 || v[1] + v[3] > h as f32 || v[6] == 0.0 || v[7] == 0.0 {
                return Err(format!("{name}: outside the texture"));
            }
            let region = Region {
                uv: Uv::from_px(v[0] as u32, v[1] as u32, v[2] as u32, v[3] as u32, w, h),
                size: [v[2], v[3]],
                full: [v[6], v[7]],
                offset: [v[4] + (v[2] - v[6]) * 0.5, v[5] + (v[3] - v[7]) * 0.5],
            };
            regions.insert(name.clone(), region);
        }
        Ok(Atlas { tex, w, h, regions })
    }

    /// The picture called `name`: its file's path in the atlas folder, without `.png`.
    pub fn get(&self, name: &str) -> Option<&Region> {
        self.regions.get(name)
    }

    /// Every name, sorted.
    pub fn names(&self) -> impl Iterator<Item = &str> {
        self.regions.keys().map(String::as_str)
    }

    /// An animation of the pictures named `name` and a number (`walk_01`, `walk_02`;
    /// `walk1`; `walk-1`; `walk/1`), in the order of their numbers. `None` if there are none.
    pub fn clip(&self, name: &str, fps: f32) -> Option<Clip> {
        let mut frames: Vec<(u64, &Region)> = self
            .regions
            .range(name.to_string()..)
            .take_while(|(k, _)| k.starts_with(name))
            .filter_map(|(k, r)| {
                let n = &k[name.len()..];
                let n = n.strip_prefix(['_', '-', '/', ' ']).unwrap_or(n);
                Some((n.bytes().all(|b| b.is_ascii_digit()).then(|| n.parse().ok())??, r))
            })
            .collect();
        frames.sort_by_key(|f| f.0);
        let secs = 1.0 / fps.max(0.01);
        let frames: Vec<Frame2D> = frames.into_iter().map(|(_, r)| Frame2D { uv: r.uv, secs, size: r.size, offset: r.offset }).collect();
        (!frames.is_empty()).then(|| Clip { name: name.to_string(), frames, playback: Playback::Loop })
    }
}

impl std::ops::Index<&str> for Atlas {
    type Output = Region;

    /// Panics, with the name, if there is no such picture: see `get`.
    fn index(&self, name: &str) -> &Region {
        self.regions.get(name).unwrap_or_else(|| panic!("no picture '{name}' in the atlas"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_places_and_animates() {
        let json = r#"{"size":[64,32],"sprites":{
            "tank":[4,4,10,8, 3,2,20,12],
            "walk_10":[20,4,8,8,0,0,8,8],"walk_2":[32,4,8,8,0,0,8,8],"walk_1":[44,4,8,8,0,0,8,8],"walk_x":[44,4,8,8,0,0,8,8],"walking_1":[44,4,8,8,0,0,8,8]}}"#;
        let a = Atlas::parse(json, TexId(3)).unwrap();
        let t = a["tank"];
        assert_eq!((t.size, t.full, t.offset), ([10.0, 8.0], [20.0, 12.0], [-2.0, 0.0]));
        assert_eq!(t.uv, Uv::from_px(4, 4, 10, 8, 64, 32));
        let mut f = Frame::default();
        f.layer(a.tex, crate::Cam::Ui);
        t.draw(&mut f, 100.0, 50.0, 2.0, Rgba::WHITE);
        t.draw_in(&mut f, 80.0, 38.0, 40.0, 24.0, Rgba::WHITE);
        assert_eq!((f.sprites[0].pos, f.sprites[0].size), ([96.0, 50.0], [20.0, 16.0]));
        assert_eq!(f.sprites[0].pos, f.sprites[1].pos, "the same place either way");
        let w = a.clip("walk", 10.0).unwrap();
        let at = |n: &str| a[n].uv;
        assert_eq!(w.frames.iter().map(|f| f.uv).collect::<Vec<_>>(), [at("walk_1"), at("walk_2"), at("walk_10")]);
        assert!(a.clip("tan", 10.0).is_none() && a.get("nope").is_none());
        for bad in ["{}", r#"{"size":[0,1],"sprites":{}}"#, r#"{"size":[8,8],"sprites":{"a":[4,4,8,8,0,0,8,8]}}"#, r#"{"size":[8,8],"sprites":{"a":[1,2]}}"#] {
            assert!(Atlas::parse(bad, TexId(0)).is_err(), "{bad}");
        }
    }
}
