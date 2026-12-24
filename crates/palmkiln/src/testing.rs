//! Image comparison for golden-image tests and agent checks: how many pixels differ, by how
//! much, and where, plus a heat-map image of the difference.
//!
//! ```ignore
//! let mut r = Renderer::offscreen(640, 360);
//! let shot = r.capture_image(&frame);
//! palmkiln::testing::assert_golden("tests/golden/title.png", &shot, 2, 0.001);
//! ```
//!
//! `assert_golden` writes the golden file when it is missing or `PK_UPDATE_GOLDEN=1` is set
//! (feature `png` reads it back).

use crate::image::Image;

/// The result of comparing two images of the same size.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Diff {
    pub w: u32,
    pub h: u32,
    /// Pixels where any channel differs by more than the tolerance.
    pub differing: u64,
    /// Largest difference in any channel, 0..255.
    pub max: u8,
    /// Mean of each pixel's largest channel difference, over the differing pixels.
    pub mean: f32,
    /// x0, y0, x1, y1 (inclusive) around the differing pixels; `None` when identical.
    pub bbox: Option<[u32; 4]>,
}

impl Diff {
    /// Share of pixels that differ, 0..1.
    pub fn fraction(&self) -> f64 {
        self.differing as f64 / (self.w as u64 * self.h as u64).max(1) as f64
    }

    pub fn identical(&self) -> bool {
        self.differing == 0
    }
}

impl std::fmt::Display for Diff {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self.bbox {
            None => write!(f, "identical ({}x{})", self.w, self.h),
            Some([x0, y0, x1, y1]) => write!(
                f,
                "{} of {} pixels differ ({:.3}%), max {}, mean {:.1}, in x {}..{} y {}..{}",
                self.differing,
                self.w as u64 * self.h as u64,
                self.fraction() * 100.0,
                self.max,
                self.mean,
                x0,
                x1,
                y0,
                y1
            ),
        }
    }
}

/// Compare two images channel by channel (alpha included). Differences of `tolerance` or
/// less don't count. Panics if the sizes differ.
pub fn compare(a: &Image, b: &Image, tolerance: u8) -> Diff {
    assert_eq!((a.w, a.h), (b.w, b.h), "images differ in size");
    let (mut differing, mut max, mut sum) = (0u64, 0u8, 0u64);
    let mut bbox: Option<[u32; 4]> = None;
    for (i, (pa, pb)) in a.data.chunks_exact(4).zip(b.data.chunks_exact(4)).enumerate() {
        let d = (0..4).map(|c| pa[c].abs_diff(pb[c])).max().unwrap_or(0);
        if d > tolerance {
            differing += 1;
            sum += d as u64;
            max = max.max(d);
            let (x, y) = ((i as u32) % a.w, (i as u32) / a.w);
            bbox = Some(match bbox {
                None => [x, y, x, y],
                Some([x0, y0, x1, y1]) => [x0.min(x), y0.min(y), x1.max(x), y1.max(y)],
            });
        }
    }
    Diff { w: a.w, h: a.h, differing, max, mean: if differing > 0 { sum as f32 / differing as f32 } else { 0.0 }, bbox }
}

/// A heat map: black where equal, red to yellow by how much a pixel differs.
pub fn diff_image(a: &Image, b: &Image) -> Image {
    assert_eq!((a.w, a.h), (b.w, b.h), "images differ in size");
    let mut out = Image::new(a.w, a.h);
    for ((pa, pb), o) in a.data.chunks_exact(4).zip(b.data.chunks_exact(4)).zip(out.data.chunks_exact_mut(4)) {
        let d = (0..4).map(|c| pa[c].abs_diff(pb[c])).max().unwrap_or(0) as u32;
        let v = (d * 8).min(255) as u8;
        let g = (d * 8).saturating_sub(255).min(255) as u8;
        o.copy_from_slice(&[v, g, 0, 255]);
    }
    out
}

/// Compare `image` with the PNG at `path` and panic with the difference (and write
/// `<path>.actual.png` and `<path>.diff.png`) if more than `max_fraction` of pixels differ
/// by more than `tolerance`. Writes the golden file when it doesn't exist yet or when
/// `PK_UPDATE_GOLDEN=1`.
#[cfg(feature = "png")]
pub fn assert_golden(path: impl AsRef<std::path::Path>, image: &Image, tolerance: u8, max_fraction: f64) {
    let path = path.as_ref();
    let update = crate::platform::engine_env("UPDATE_GOLDEN").is_some();
    if update || !path.exists() {
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        std::fs::write(path, image.to_png()).expect("write golden image");
        eprintln!("[golden] wrote {}", path.display());
        return;
    }
    let golden = Image::from_png(&std::fs::read(path).expect("read golden image")).expect("decode golden image");
    if (golden.w, golden.h) != (image.w, image.h) {
        panic!("{}: golden is {}x{}, image is {}x{}", path.display(), golden.w, golden.h, image.w, image.h);
    }
    let d = compare(&golden, image, tolerance);
    if d.fraction() > max_fraction {
        let side = |ext: &str| path.with_extension(format!("{ext}.png"));
        let _ = std::fs::write(side("actual"), image.to_png());
        let _ = std::fs::write(side("diff"), diff_image(&golden, image).to_png());
        panic!("{}: {d} (see {})", path.display(), side("diff").display());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counts_and_boxes_differences() {
        let a = Image::new(8, 4);
        let mut b = a.clone();
        assert!(compare(&a, &b, 0).identical());
        b.data[5 * 4 + 3] = 3;
        b.data[(2 + 8 * 2) * 4] = 200;
        let d = compare(&a, &b, 0);
        assert_eq!((d.differing, d.max, d.bbox), (2, 200, Some([2, 0, 5, 2])));
        assert_eq!(compare(&a, &b, 3).differing, 1, "tolerance");
        let heat = diff_image(&a, &b);
        assert_eq!(&heat.data[(2 + 8 * 2) * 4..][..4], &[255, 255, 0, 255]);
        assert!(format!("{d}").contains("2 of 32 pixels"));
    }
}
