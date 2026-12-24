//! Frame-by-frame sprite animation, like Godot's `AnimatedSprite2D`: named clips of atlas
//! frames with per-frame durations, played by an [`Animator`] that reports when a clip
//! ends or loops. [`SpriteSheet::from_aseprite`] reads Aseprite's JSON export (frames as
//! an array or a hash, frame tags as clips, per-frame durations).

use crate::json::Json;
use crate::sprite::Uv;

/// How a clip plays.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Playback {
    #[default]
    Loop,
    /// Stop on the last frame.
    Once,
    /// Forward then backward, repeating.
    PingPong,
}

/// One frame: where it is in the atlas, how long it shows, and its pivot offset in pixels
/// (trimmed frames are offset so the sprite doesn't jump).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Frame2D {
    pub uv: Uv,
    pub secs: f32,
    /// Size of the frame in atlas pixels.
    pub size: [f32; 2],
    /// Offset of the frame's centre from the untrimmed sprite's centre, in pixels.
    pub offset: [f32; 2],
}

/// A named sequence of frames.
#[derive(Clone, Debug, PartialEq)]
pub struct Clip {
    pub name: String,
    pub frames: Vec<Frame2D>,
    pub playback: Playback,
}

impl Clip {
    /// Frames from a grid in an atlas: `count` cells of `w` x `h` starting at (`x`, `y`),
    /// left to right then down, `cols` per row, at `fps`.
    #[allow(clippy::too_many_arguments)]
    pub fn grid(name: &str, x: u32, y: u32, w: u32, h: u32, cols: u32, count: u32, fps: f32, atlas: (u32, u32)) -> Clip {
        let frames = (0..count)
            .map(|i| {
                let (cx, cy) = (x + (i % cols.max(1)) * w, y + (i / cols.max(1)) * h);
                Frame2D { uv: Uv::from_px(cx, cy, w, h, atlas.0, atlas.1), secs: 1.0 / fps.max(0.01), size: [w as f32, h as f32], offset: [0.0, 0.0] }
            })
            .collect();
        Clip { name: name.to_string(), frames, playback: Playback::Loop }
    }

    pub fn length(&self) -> f32 {
        self.frames.iter().map(|f| f.secs).sum()
    }
}

/// A set of clips (one character's animations).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SpriteSheet {
    pub clips: Vec<Clip>,
}

impl SpriteSheet {
    pub fn clip(&self, name: &str) -> Option<usize> {
        self.clips.iter().position(|c| c.name == name)
    }

    /// Read an Aseprite JSON export (File > Export Sprite Sheet, "JSON Data", array or hash).
    /// Each frame tag becomes a clip (forward, reverse or ping-pong); with no tags, all
    /// frames make one clip named `default`. `atlas` is where the sheet image sits in your
    /// texture: its offset and the texture's size, so `Uv`s point into a shared atlas.
    pub fn from_aseprite(json: &str, at: (u32, u32), texture: (u32, u32)) -> Result<SpriteSheet, String> {
        let doc = Json::parse(json)?;
        let raw: Vec<&Json> = match doc.get("frames") {
            Some(Json::Arr(a)) => a.iter().collect(),
            // Hash form: keys are file names ("hero 0.aseprite"); keep their numeric order.
            Some(Json::Obj(m)) => {
                let mut v: Vec<(&String, &Json)> = m.iter().collect();
                v.sort_by_key(|(k, _)| k.rsplit(|c: char| !c.is_ascii_digit()).find(|s| !s.is_empty()).and_then(|n| n.parse::<u64>().ok()).unwrap_or(0));
                v.into_iter().map(|(_, j)| j).collect()
            }
            _ => return Err("aseprite: no \"frames\"".into()),
        };
        let num = |j: &Json, path: &[&str]| j.at(path).and_then(Json::as_f64).ok_or_else(|| format!("aseprite: missing {}", path.join(".")));
        let mut frames = Vec::with_capacity(raw.len());
        for f in raw {
            let (x, y, w, h) = (num(f, &["frame", "x"])? as u32, num(f, &["frame", "y"])? as u32, num(f, &["frame", "w"])? as u32, num(f, &["frame", "h"])? as u32);
            let secs = f.get("duration").and_then(Json::as_f64).unwrap_or(100.0) as f32 / 1000.0;
            // Trimmed frames: offset of the trimmed rect's centre from the source's centre.
            let (sx, sy) = (f.at(&["spriteSourceSize", "x"]).and_then(Json::as_f64).unwrap_or(0.0) as f32, f.at(&["spriteSourceSize", "y"]).and_then(Json::as_f64).unwrap_or(0.0) as f32);
            let (sw, sh) = (f.at(&["sourceSize", "w"]).and_then(Json::as_f64).unwrap_or(w as f64) as f32, f.at(&["sourceSize", "h"]).and_then(Json::as_f64).unwrap_or(h as f64) as f32);
            let pivot = [sx + w as f32 * 0.5 - sw * 0.5, sy + h as f32 * 0.5 - sh * 0.5];
            let uv = Uv::from_px(at.0 + x, at.1 + y, w, h, texture.0, texture.1);
            frames.push(Frame2D { uv, secs, size: [w as f32, h as f32], offset: pivot });
        }
        let tags = doc.at(&["meta", "frameTags"]).map(Json::as_array).unwrap_or(&[]);
        let mut clips = Vec::new();
        for t in tags {
            let name = t.get("name").and_then(Json::as_str).unwrap_or("clip").to_string();
            let (from, to) = (t.get("from").and_then(Json::as_f64).unwrap_or(0.0) as usize, t.get("to").and_then(Json::as_f64).unwrap_or(0.0) as usize);
            if from > to || to >= frames.len() {
                return Err(format!("aseprite: tag '{name}' frames {from}..{to} out of range"));
            }
            let mut fs: Vec<Frame2D> = frames[from..=to].to_vec();
            let dir = t.get("direction").and_then(Json::as_str).unwrap_or("forward");
            let playback = match dir {
                "pingpong" | "pingpong_reverse" => Playback::PingPong,
                _ => Playback::Loop,
            };
            if dir == "reverse" || dir == "pingpong_reverse" {
                fs.reverse();
            }
            clips.push(Clip { name, frames: fs, playback });
        }
        if clips.is_empty() {
            clips.push(Clip { name: "default".into(), frames, playback: Playback::Loop });
        }
        Ok(SpriteSheet { clips })
    }
}

/// What happened during an `Animator::update`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct AnimEvents {
    /// The frame index changed.
    pub frame_changed: bool,
    /// A looping clip wrapped around (once per wrap is reported as one).
    pub looped: bool,
    /// A `Once` clip reached its last frame.
    pub finished: bool,
}

/// Plays one clip of a sheet at a time.
#[derive(Clone, Debug, PartialEq)]
pub struct Animator {
    pub clip: usize,
    pub frame: usize,
    pub speed: f32,
    pub playing: bool,
    t: f32,
    /// Ping-pong direction.
    back: bool,
}

impl Default for Animator {
    fn default() -> Self {
        Animator { clip: 0, frame: 0, speed: 1.0, playing: true, t: 0.0, back: false }
    }
}

impl Animator {
    pub fn new(clip: usize) -> Animator {
        Animator { clip, ..Default::default() }
    }

    /// Switch clip (restarts it unless it is already playing).
    pub fn play(&mut self, clip: usize) {
        if clip != self.clip || !self.playing {
            *self = Animator { clip, speed: self.speed, ..Default::default() };
        }
    }

    pub fn update(&mut self, sheet: &SpriteSheet, dt: f32) -> AnimEvents {
        let mut ev = AnimEvents::default();
        let Some(clip) = sheet.clips.get(self.clip) else { return ev };
        let n = clip.frames.len();
        if n == 0 || !self.playing {
            return ev;
        }
        self.t += dt * self.speed;
        let mut guard = 0;
        while self.t >= clip.frames[self.frame.min(n - 1)].secs.max(1e-4) && guard < 10_000 {
            guard += 1;
            self.t -= clip.frames[self.frame.min(n - 1)].secs.max(1e-4);
            match clip.playback {
                Playback::Loop => {
                    self.frame += 1;
                    if self.frame >= n {
                        self.frame = 0;
                        ev.looped = true;
                    }
                }
                Playback::Once => {
                    if self.frame + 1 >= n {
                        self.playing = false;
                        ev.finished = true;
                        self.t = 0.0;
                        break;
                    }
                    self.frame += 1;
                }
                Playback::PingPong => {
                    if n == 1 {
                        continue;
                    }
                    if self.back {
                        if self.frame == 0 {
                            self.back = false;
                            self.frame = 1;
                            ev.looped = true;
                        } else {
                            self.frame -= 1;
                        }
                    } else if self.frame + 1 >= n {
                        self.back = true;
                        self.frame = n - 2;
                    } else {
                        self.frame += 1;
                    }
                }
            }
            ev.frame_changed = true;
        }
        ev
    }

    /// The frame to draw now.
    pub fn current<'a>(&self, sheet: &'a SpriteSheet) -> Option<&'a Frame2D> {
        sheet.clips.get(self.clip).and_then(|c| c.frames.get(self.frame.min(c.frames.len().saturating_sub(1))))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sheet() -> SpriteSheet {
        let mut s = SpriteSheet { clips: vec![Clip::grid("run", 0, 0, 16, 16, 4, 4, 10.0, (64, 64))] };
        let mut once = Clip::grid("die", 0, 16, 16, 16, 4, 3, 10.0, (64, 64));
        once.playback = Playback::Once;
        let mut pp = Clip::grid("idle", 0, 32, 16, 16, 4, 3, 10.0, (64, 64));
        pp.playback = Playback::PingPong;
        s.clips.push(once);
        s.clips.push(pp);
        s
    }

    #[test]
    fn plays_loops_once_and_pingpong() {
        let s = sheet();
        let mut a = Animator::new(0);
        assert!(a.update(&s, 0.25).frame_changed);
        assert_eq!(a.frame, 2);
        assert!(a.update(&s, 0.2).looped);
        assert_eq!(a.frame, 0);
        a.play(1);
        let e = a.update(&s, 1.0);
        assert!(e.finished && !a.playing && a.frame == 2);
        a.play(2);
        let mut seen = Vec::new();
        for _ in 0..6 {
            a.update(&s, 0.1);
            seen.push(a.frame);
        }
        assert_eq!(seen, [1, 2, 1, 0, 1, 2]);
        assert_eq!(a.current(&s).unwrap().size, [16.0, 16.0]);
    }

    #[test]
    fn reads_aseprite_exports() {
        let arr = r#"{"frames":[
            {"filename":"a 0","frame":{"x":0,"y":0,"w":8,"h":8},"spriteSourceSize":{"x":2,"y":0,"w":8,"h":8},"sourceSize":{"w":12,"h":8},"duration":50},
            {"filename":"a 1","frame":{"x":8,"y":0,"w":8,"h":8},"duration":150},
            {"filename":"a 2","frame":{"x":16,"y":0,"w":8,"h":8},"duration":100}],
          "meta":{"frameTags":[{"name":"walk","from":0,"to":1,"direction":"forward"},{"name":"back","from":1,"to":2,"direction":"reverse"}]}}"#;
        let s = SpriteSheet::from_aseprite(arr, (32, 0), (128, 64)).unwrap();
        assert_eq!(s.clips.len(), 2);
        assert_eq!(s.clip("back"), Some(1));
        assert_eq!(s.clips[0].frames[0].secs, 0.05);
        assert_eq!(s.clips[0].frames[0].offset, [0.0, 0.0]);
        assert_eq!(s.clips[0].frames[1].uv, Uv::from_px(40, 0, 8, 8, 128, 64));
        assert_eq!(s.clips[1].frames[0].uv, Uv::from_px(48, 0, 8, 8, 128, 64), "reversed");
        let hash = r#"{"frames":{"b 10.png":{"frame":{"x":8,"y":0,"w":8,"h":8}},"b 2.png":{"frame":{"x":0,"y":0,"w":8,"h":8}}},"meta":{}}"#;
        let s = SpriteSheet::from_aseprite(hash, (0, 0), (16, 8)).unwrap();
        assert_eq!(s.clips[0].name, "default");
        assert_eq!(s.clips[0].frames[0].uv, Uv::from_px(0, 0, 8, 8, 16, 8), "numeric order");
        assert!(SpriteSheet::from_aseprite("{}", (0, 0), (1, 1)).is_err());
    }
}
