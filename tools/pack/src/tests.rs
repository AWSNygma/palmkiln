use super::*;
use palmkiln::atlas::Atlas;
use palmkiln::image::{Col, Image};
use palmkiln::TexId;

struct Temp(PathBuf);
impl Drop for Temp {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn temp(name: &str) -> (Temp, PathBuf, PathBuf) {
    let t = std::env::temp_dir().join(format!("pk-pack-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&t);
    std::fs::create_dir_all(t.join("art")).unwrap();
    (Temp(t.clone()), t.join("art"), t.join("out"))
}

fn put(p: PathBuf, bytes: impl AsRef<[u8]>) {
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, bytes).unwrap();
}

/// A disc of one colour with `margin` transparent pixels on the left and top.
fn disc(w: u32, h: u32, margin: f32, c: u32) -> Vec<u8> {
    let mut i = Image::new(w, h);
    let r = (w.min(h) as f32 - margin) / 2.0 - 1.0;
    i.circle(margin + r, margin + r, r, Col::hex(c));
    i.to_png()
}

fn wav(secs: f32, stereo: bool) -> Vec<u8> {
    let ch = 1 + stereo as u16;
    let mut d = Vec::new();
    for i in 0..(secs * 44_100.0) as usize {
        for c in 0..ch {
            d.extend((((i as f32 * 0.06 * (c + 1) as f32).sin() * 12000.0) as i16).to_le_bytes());
        }
    }
    let mut b = b"RIFF".to_vec();
    b.extend((36 + d.len() as u32).to_le_bytes());
    b.extend(b"WAVEfmt \x10\0\0\0\x01\0");
    b.extend(ch.to_le_bytes());
    b.extend(44_100u32.to_le_bytes());
    b.extend((44_100 * 2 * ch as u32).to_le_bytes());
    b.extend((2 * ch).to_le_bytes());
    b.extend(b"\x10\0data");
    b.extend((d.len() as u32).to_le_bytes());
    b.extend(d);
    b
}

#[test]
fn an_atlas_holds_what_went_in() {
    let (_t, art, out) = temp("atlas");
    let mut want = Vec::new();
    for i in 0..40u32 {
        let (w, h) = (9 + i * 7 % 60, 12 + i * 11 % 50);
        let png = disc(w, h, (i % 5) as f32, 0x4080c0 + i * 0x010203);
        put(art.join(format!("u.atlas/{}/p_{i}.png", if i % 2 == 0 { "even" } else { "odd" })), &png);
        want.push((format!("{}/p_{i}", if i % 2 == 0 { "even" } else { "odd" }), Image::from_png(&png).unwrap()));
    }
    assert_eq!(run(&art, Some(&out)), Ok(true));
    let a = Atlas::parse(&std::fs::read_to_string(out.join("u.json")).unwrap(), TexId(0)).unwrap();
    let t = palmkiln::ktx2::decode(&std::fs::read(out.join("u.ktx2")).unwrap()).unwrap().to_rgba8().unwrap();
    assert_eq!((t.width, t.height, a.names().count()), (a.w, a.h, 40));
    let mut boxes: Vec<[i32; 4]> = Vec::new();
    for (name, img) in &want {
        let r = a[name.as_str()];
        assert_eq!(r.full, [img.w as f32, img.h as f32]);
        let px = |v: u16, s: u32| (v as f32 / 65535.0 * s as f32).round() as i32;
        let b = [px(r.uv.0[0], a.w), px(r.uv.0[1], a.h), px(r.uv.0[2], a.w), px(r.uv.0[3], a.h)];
        for o in &boxes {
            assert!(b[0] >= o[2] + 4 || o[0] >= b[2] + 4 || b[1] >= o[3] + 4 || o[1] >= b[3] + 4, "{name} is within 4 pixels of another");
        }
        boxes.push(b);
        // Put back where it was, it is the picture that went in (as near as ASTC gets).
        let left = (r.full[0] - r.size[0]) / 2.0 + r.offset[0];
        let top = (r.full[1] - r.size[1]) / 2.0 + r.offset[1];
        let mut off = 0u64;
        for y in 0..img.h as i32 {
            for x in 0..img.w as i32 {
                let (sx, sy) = (x - left as i32, y - top as i32);
                let inside = sx >= 0 && sy >= 0 && sx < b[2] - b[0] && sy < b[3] - b[1];
                let i = ((y * img.w as i32 + x) * 4) as usize;
                for c in 0..4 {
                    let got = if inside { t.levels[0][(((b[1] + sy) * a.w as i32 + b[0] + sx) * 4) as usize + c] } else { 0 };
                    off += got.abs_diff(img.data[i + c]) as u64;
                }
            }
        }
        assert!(off / (img.w as u64 * img.h as u64 * 4) < 4, "{name}: off by {off}");
    }
}

#[test]
fn builds_what_changed_and_reports_what_is_bad() {
    let (_t, art, out) = temp("build");
    put(art.join("a.png"), disc(64, 32, 0.0, 0xff8000));
    put(art.join("odd.png"), disc(63, 32, 0.0, 0xff8000));
    put(art.join("ui/pack.json"), r#"{"textures":"png"}"#);
    put(art.join("ui/b.png"), disc(64, 64, 0.0, 0xff8000));
    put(art.join("snd/song.wav"), wav(3.5, true));
    put(art.join("snd/click.wav"), wav(0.2, false));
    put(art.join("lang/en.json"), r#"{"play":"Play"}"#);
    put(art.join("notes.txt"), "hello");
    put(art.join(".DS_Store"), "x");
    assert_eq!(run(&art, Some(&out)), Ok(true));
    let files = || {
        let mut v = Vec::new();
        let mut dirs = vec![out.clone()];
        while let Some(d) = dirs.pop() {
            for e in std::fs::read_dir(d).unwrap().flatten() {
                if e.path().is_dir() {
                    dirs.push(e.path());
                } else {
                    v.push(e.path().strip_prefix(&out).unwrap().to_string_lossy().into_owned());
                }
            }
        }
        v.sort();
        v
    };
    let all = [".pack.json", "a.ktx2", "lang/en.json", "notes.txt", "odd.png", "snd/click.wav", "snd/song.ogg", "ui/b.png"];
    assert_eq!(files(), all);
    let song = palmkiln::audio::Clip::decode(&std::fs::read(out.join("snd/song.ogg")).unwrap()).unwrap();
    assert_eq!((song.channels, song.frames()), (2, 154_350));
    // The same again: nothing is written.
    let stamp = |f: &str| std::fs::metadata(out.join(f)).unwrap().modified().unwrap();
    let (a, s) = (stamp("a.ktx2"), stamp("snd/song.ogg"));
    let first = std::fs::read(out.join("a.ktx2")).unwrap();
    put(out.join("mine.txt"), "not made here");
    std::thread::sleep(std::time::Duration::from_millis(20));
    assert_eq!(run(&art, Some(&out)), Ok(true));
    assert_eq!((stamp("a.ktx2"), stamp("snd/song.ogg")), (a, s));
    // A setting, a deleted source and a lost result count as changes.
    put(art.join("pack.json"), r#"{"quality":10}"#);
    std::fs::remove_file(art.join("notes.txt")).unwrap();
    std::fs::remove_file(out.join("lang/en.json")).unwrap();
    assert_eq!(run(&art, Some(&out)), Ok(true));
    assert!(stamp("a.ktx2") > a && !out.join("notes.txt").exists() && out.join("lang/en.json").exists());
    assert!(out.join("mine.txt").exists(), "what it didn't make is left alone");
    std::fs::remove_file(art.join("pack.json")).unwrap();
    assert_eq!(run(&art, Some(&out)), Ok(true));
    assert_eq!(std::fs::read(out.join("a.ktx2")).unwrap(), first, "the same source makes the same file");
    // Bad files are named; the good are built; what a bad one made before stays.
    put(art.join("a.png"), "not a png");
    put(art.join("lang/en.json"), "{");
    put(art.join("m.glb"), "glTFxxxx");
    put(art.join("f.ttf"), "nope");
    put(art.join("snd/none.wav"), wav(0.0, false));
    put(art.join("new.txt"), "new");
    put(art.join("x.atlas/readme.md"), "?");
    assert_eq!(run(&art, Some(&out)), Ok(false));
    assert!(out.join("a.ktx2").exists() && out.join("new.txt").exists() && !out.join("m.glb").exists());
    assert_eq!(run(&art, None), Ok(false));
    // Two sources for one result, and folders that hold each other.
    let (_t2, art2, out2) = temp("clash");
    put(art2.join("a.png"), disc(8, 8, 0.0, 0xffffff));
    put(art2.join("A.ktx2"), &first);
    assert_eq!(run(&art2, Some(&out2)), Ok(false));
    assert!(run(&art2, Some(&art2.join("out"))).is_err());
    put(art2.join("pack.json"), r#"{"qualty":1}"#);
    assert!(run(&art2, Some(&out2)).unwrap_err().contains("qualty"));
}

#[test]
fn levels_and_edges() {
    let (_t, art, out) = temp("levels");
    let mut tile = Image::new(16, 16);
    tile.rect(0.0, 0.0, 16.0, 16.0, Col::hex(0x20c040));
    put(art.join("t.atlas/grass.png"), tile.to_png());
    put(art.join("t.atlas/pack.json"), r#"{"extrude":true,"mips":true,"pad":8}"#);
    assert_eq!(run(&art, Some(&out)), Ok(true));
    let t = palmkiln::ktx2::decode(&std::fs::read(out.join("t.ktx2")).unwrap()).unwrap();
    assert_eq!(t.levels.len(), 4);
    let a = Atlas::parse(&std::fs::read_to_string(out.join("t.json")).unwrap(), TexId(0)).unwrap();
    let x = (a["grass"].uv.0[0] as f32 / 65535.0 * a.w as f32).round() as usize;
    let rgba = t.to_rgba8().unwrap();
    let at = |x: usize| rgba.levels[0][(x * a.w as usize + x) * 4 + 3];
    assert!(at(x) > 250 && at(x - 1) > 250 && at(x - 4) > 250, "the edge goes on into the padding");
    assert!(at(x + 16 + 5) < 5);
    // Too much for the size allowed.
    put(art.join("t.atlas/pack.json"), r#"{"max":64}"#);
    put(art.join("t.atlas/big.png"), Image::new(80, 8).to_png());
    put(art.join("t.atlas/pack.json"), r#"{"max":64,"trim":false}"#);
    assert_eq!(run(&art, Some(&out)), Ok(false));
}

#[test]
fn a_moved_picture_gets_its_new_name() {
    let (_t, art, out) = temp("moved");
    put(art.join("u.atlas/red/p.png"), disc(16, 16, 0.0, 0xff0000));
    assert_eq!(run(&art, Some(&out)), Ok(true));
    std::fs::rename(art.join("u.atlas/red"), art.join("u.atlas/blue")).unwrap();
    assert_eq!(run(&art, Some(&out)), Ok(true));
    let a = Atlas::parse(&std::fs::read_to_string(out.join("u.json")).unwrap(), TexId(0)).unwrap();
    assert_eq!(a.names().collect::<Vec<_>>(), ["blue/p"]);
}
