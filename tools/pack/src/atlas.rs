//! A folder of PNGs into one texture.

use crate::{Job, Made};
use palmkiln::image::Image;
use palmkiln::json::write_str;

struct Pic {
    name: String,
    img: Image,
    /// What is kept of it: x, y, w, h.
    keep: [u32; 4],
    /// Where that goes, padding aside.
    at: (u32, u32),
}

pub fn build(job: &Job, contents: &[Vec<u8>]) -> Result<Made, String> {
    let rules = &job.rules;
    let mut pics = Vec::new();
    for (f, bytes) in job.files.iter().zip(contents) {
        // Its path in the atlas folder, without the extension.
        let path = f.with_extension("").to_string_lossy().replace('\\', "/");
        let name = path.rsplit_once(&format!("{}/", job.name)).map_or(path.as_str(), |p| p.1).to_string();
        let img = Image::from_png(bytes).map_err(|e| format!("{name}.png: {e}"))?;
        let keep = if rules.trim { opaque(&img) } else { [0, 0, img.w, img.h] };
        pics.push(Pic { name, img, keep, at: (0, 0) });
    }
    if pics.is_empty() {
        return Err("no PNGs in it".into());
    }
    let (w, h) = pack(&mut pics, rules.pad, rules.max)?;
    let mut sheet = Image::new(w, h);
    for p in &pics {
        let [kx, ky, kw, kh] = p.keep;
        let border = if rules.extrude { (rules.pad / 2) as i64 } else { 0 };
        for y in -border..kh as i64 + border {
            for x in -border..kw as i64 + border {
                let (sx, sy) = (kx + x.clamp(0, kw as i64 - 1) as u32, ky + y.clamp(0, kh as i64 - 1) as u32);
                let (dx, dy) = ((p.at.0 as i64 + x) as u32, (p.at.1 as i64 + y) as u32);
                let (s, d) = (((sy * p.img.w + sx) * 4) as usize, ((dy * w + dx) * 4) as usize);
                sheet.data[d..d + 4].copy_from_slice(&p.img.data[s..s + 4]);
            }
        }
    }
    // Smaller copies blend neighbours once the padding is less than a pixel.
    let levels = if rules.mips { 1 + rules.pad.max(1).ilog2() } else { 1 };
    let used: u64 = pics.iter().map(|p| p.keep[2] as u64 * p.keep[3] as u64).sum();
    let mut json = format!("{{\"size\":[{w},{h}],\"sprites\":{{");
    for (i, p) in pics.iter().enumerate() {
        json.push_str(if i > 0 { ",\n" } else { "\n" });
        write_str(&mut json, &p.name);
        let [kx, ky, kw, kh] = p.keep;
        json.push_str(&format!(":[{},{},{kw},{kh},{kx},{ky},{},{}]", p.at.0, p.at.1, p.img.w, p.img.h));
    }
    json.push_str("\n}}\n");
    palmkiln::atlas::Atlas::parse(&json, palmkiln::TexId(0))?;
    Ok(Made {
        files: vec![("ktx2", crate::convert::texture(&sheet, rules, levels)?), ("json", json.into_bytes())],
        notes: vec![format!("{} pictures in {w}x{h}, {}% full", pics.len(), used * 100 / (w as u64 * h as u64))],
    })
}

/// The box around everything that isn't transparent, never empty.
fn opaque(img: &Image) -> [u32; 4] {
    let (mut x0, mut y0, mut x1, mut y1) = (img.w, img.h, 0, 0);
    for y in 0..img.h {
        for x in 0..img.w {
            if img.data[((y * img.w + x) * 4 + 3) as usize] > 0 {
                (x0, y0, x1, y1) = (x0.min(x), y0.min(y), x1.max(x + 1), y1.max(y + 1));
            }
        }
    }
    if x0 >= x1 { [0, 0, 1, 1] } else { [x0, y0, x1 - x0, y1 - y0] }
}

/// Place every picture in the smallest texture that holds them; returns its size.
fn pack(pics: &mut [Pic], pad: u32, max: u32) -> Result<(u32, u32), String> {
    // Cells are whole ASTC blocks, so no block is shared by two pictures.
    let cell = |p: &Pic| ((p.keep[2] + pad).next_multiple_of(4), (p.keep[3] + pad).next_multiple_of(4));
    let mut order: Vec<usize> = (0..pics.len()).collect();
    order.sort_by_key(|&i| {
        let (w, h) = cell(&pics[i]);
        (std::cmp::Reverse(h.max(w)), std::cmp::Reverse(h), i)
    });
    let area: u64 = pics.iter().map(|p| cell(p).0 as u64 * cell(p).1 as u64).sum();
    let mut sizes: Vec<(u32, u32)> = Vec::new();
    let mut steps: Vec<u32> = (6..=14).flat_map(|b| [1u32 << b, 3 << (b - 1)]).filter(|&s| s <= max).collect();
    steps.push(max);
    for &w in &steps {
        for &h in &steps {
            if w as u64 * h as u64 >= area && w <= h * 4 && h <= w * 4 {
                sizes.push((w, h));
            }
        }
    }
    sizes.sort_by_key(|&(w, h)| (w as u64 * h as u64, w.abs_diff(h), w));
    sizes.dedup();
    for (w, h) in sizes {
        // Bottom-left on a skyline: (x, width, y), left to right.
        let mut line: Vec<(u32, u32, u32)> = vec![(0, w, 0)];
        let mut at = vec![(0, 0); pics.len()];
        let all = order.iter().all(|&i| {
            let (cw, ch) = cell(&pics[i]);
            let mut best: Option<(u32, u32, usize)> = None;
            for k in 0..line.len() {
                let x = line[k].0;
                if x + cw > w {
                    break;
                }
                let y = line[k..].iter().take_while(|s| s.0 < x + cw).map(|s| s.2).max().unwrap_or(0);
                if y + ch <= h && best.is_none_or(|b| (y + ch, x) < (b.0, b.1)) {
                    best = Some((y + ch, x, k));
                }
            }
            let Some((top, x, k)) = best else { return false };
            at[i] = (x + pad / 2, top - ch + pad / 2);
            line.insert(k, (x, cw, top));
            // Cut what it now covers off the segments after it.
            while let Some(&(sx, sw, sy)) = line.get(k + 1) {
                if sx >= x + cw {
                    break;
                }
                line.remove(k + 1);
                if sx + sw > x + cw {
                    line.insert(k + 1, (x + cw, sx + sw - x - cw, sy));
                }
            }
            true
        });
        if all {
            for (p, a) in pics.iter_mut().zip(at) {
                p.at = a;
            }
            return Ok((w, h));
        }
    }
    Err(format!("doesn't fit in {max}x{max}: make two atlases of it"))
}
