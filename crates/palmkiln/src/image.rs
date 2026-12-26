//! CPU-side RGBA8 images (premultiplied) with a tiny anti-aliased SDF painter
//! and a shelf atlas packer. Used to generate placeholder art at startup so the
//! game runs with zero asset files; real art drops into the same atlas slots.

#[derive(Clone)]
pub struct Image {
    pub w: u32,
    pub h: u32,
    /// Premultiplied RGBA8.
    pub data: Vec<u8>,
}

/// Straight-alpha colour in 0..1 floats for painting.
#[derive(Clone, Copy, Debug)]
pub struct Col(pub f32, pub f32, pub f32, pub f32);

impl Col {
    pub fn hex(v: u32) -> Col {
        Col(((v >> 16) & 255) as f32 / 255.0, ((v >> 8) & 255) as f32 / 255.0, (v & 255) as f32 / 255.0, 1.0)
    }
    pub fn a(self, a: f32) -> Col {
        Col(self.0, self.1, self.2, self.3 * a)
    }
    pub fn shade(self, f: f32) -> Col {
        Col((self.0 * f).min(1.0), (self.1 * f).min(1.0), (self.2 * f).min(1.0), self.3)
    }
    pub fn mix(self, o: Col, t: f32) -> Col {
        Col(self.0 + (o.0 - self.0) * t, self.1 + (o.1 - self.1) * t, self.2 + (o.2 - self.2) * t, self.3 + (o.3 - self.3) * t)
    }
}

impl Image {
    pub fn new(w: u32, h: u32) -> Image {
        Image { w, h, data: vec![0; (w * h * 4) as usize] }
    }

    #[inline]
    pub fn blend(&mut self, x: i32, y: i32, c: Col, cov: f32) {
        if x < 0 || y < 0 || x >= self.w as i32 || y >= self.h as i32 || cov <= 0.0 {
            return;
        }
        let a = (c.3 * cov).clamp(0.0, 1.0);
        let i = ((y as u32 * self.w + x as u32) * 4) as usize;
        let d = &mut self.data[i..i + 4];
        let inv = 1.0 - a;
        d[0] = (c.0 * a * 255.0 + d[0] as f32 * inv).round().min(255.0) as u8;
        d[1] = (c.1 * a * 255.0 + d[1] as f32 * inv).round().min(255.0) as u8;
        d[2] = (c.2 * a * 255.0 + d[2] as f32 * inv).round().min(255.0) as u8;
        d[3] = (a * 255.0 + d[3] as f32 * inv).round().min(255.0) as u8;
    }

    /// Overwrite a pixel (premultiplies `c`).
    #[inline]
    pub fn set(&mut self, x: i32, y: i32, c: Col) {
        if x < 0 || y < 0 || x >= self.w as i32 || y >= self.h as i32 {
            return;
        }
        let i = ((y as u32 * self.w + x as u32) * 4) as usize;
        let a = c.3.clamp(0.0, 1.0);
        self.data[i] = (c.0 * a * 255.0).round() as u8;
        self.data[i + 1] = (c.1 * a * 255.0).round() as u8;
        self.data[i + 2] = (c.2 * a * 255.0).round() as u8;
        self.data[i + 3] = (a * 255.0).round() as u8;
    }

    /// Paint a shape given by a signed distance function (in pixels, negative
    /// inside) over the bounding box, with 1px anti-aliasing.
    pub fn sdf(&mut self, x0: f32, y0: f32, x1: f32, y1: f32, c: Col, f: impl Fn(f32, f32) -> f32) {
        let xa = x0.floor() as i32 - 1;
        let ya = y0.floor() as i32 - 1;
        let xb = x1.ceil() as i32 + 1;
        let yb = y1.ceil() as i32 + 1;
        for y in ya..=yb {
            for x in xa..=xb {
                let d = f(x as f32 + 0.5, y as f32 + 0.5);
                let cov = (0.5 - d).clamp(0.0, 1.0);
                if cov > 0.0 {
                    self.blend(x, y, c, cov);
                }
            }
        }
    }

    /// Paint with a per-pixel colour function returning (colour, sdf).
    pub fn shade(&mut self, x0: f32, y0: f32, x1: f32, y1: f32, f: impl Fn(f32, f32) -> (Col, f32)) {
        for y in (y0.floor() as i32 - 1)..=(y1.ceil() as i32 + 1) {
            for x in (x0.floor() as i32 - 1)..=(x1.ceil() as i32 + 1) {
                let (c, d) = f(x as f32 + 0.5, y as f32 + 0.5);
                let cov = (0.5 - d).clamp(0.0, 1.0);
                if cov > 0.0 {
                    self.blend(x, y, c, cov);
                }
            }
        }
    }

    pub fn circle(&mut self, cx: f32, cy: f32, r: f32, c: Col) {
        self.sdf(cx - r, cy - r, cx + r, cy + r, c, |x, y| sd_circle(x - cx, y - cy, r));
    }

    pub fn ellipse(&mut self, cx: f32, cy: f32, rx: f32, ry: f32, c: Col) {
        self.sdf(cx - rx, cy - ry, cx + rx, cy + ry, c, |x, y| sd_ellipse_approx(x - cx, y - cy, rx, ry));
    }

    pub fn rect(&mut self, x: f32, y: f32, w: f32, h: f32, c: Col) {
        let (cx, cy) = (x + w * 0.5, y + h * 0.5);
        self.sdf(x, y, x + w, y + h, c, |px, py| sd_box(px - cx, py - cy, w * 0.5, h * 0.5));
    }

    pub fn round_rect(&mut self, x: f32, y: f32, w: f32, h: f32, r: f32, c: Col) {
        let (cx, cy) = (x + w * 0.5, y + h * 0.5);
        self.sdf(x, y, x + w, y + h, c, |px, py| sd_box(px - cx, py - cy, w * 0.5 - r, h * 0.5 - r) - r);
    }

    pub fn line(&mut self, x0: f32, y0: f32, x1: f32, y1: f32, width: f32, c: Col) {
        let hw = width * 0.5;
        self.sdf(x0.min(x1) - hw, y0.min(y1) - hw, x0.max(x1) + hw, y0.max(y1) + hw, c, |x, y| {
            sd_segment(x, y, x0, y0, x1, y1) - hw
        });
    }

    pub fn poly(&mut self, pts: &[(f32, f32)], c: Col) {
        let (mut x0, mut y0, mut x1, mut y1) = (f32::MAX, f32::MAX, f32::MIN, f32::MIN);
        for &(x, y) in pts {
            x0 = x0.min(x);
            y0 = y0.min(y);
            x1 = x1.max(x);
            y1 = y1.max(y);
        }
        self.sdf(x0, y0, x1, y1, c, |x, y| sd_polygon(x, y, pts));
    }

    /// Copy another image in at (dx, dy).
    pub fn blit(&mut self, src: &Image, dx: u32, dy: u32) {
        for y in 0..src.h {
            let s = (y * src.w * 4) as usize;
            let d = (((dy + y) * self.w + dx) * 4) as usize;
            self.data[d..d + (src.w * 4) as usize].copy_from_slice(&src.data[s..s + (src.w * 4) as usize]);
        }
    }

    /// Copy the edge pixels of the rect (x, y, w, h) outward by `n` pixels, so
    /// linear filtering and mipmaps at the rect's border see its own colour
    /// instead of the transparent padding around it.
    pub fn extrude(&mut self, x: u32, y: u32, w: u32, h: u32, n: u32) {
        let px = |s: &Self, xx: u32, yy: u32| ((yy * s.w + xx) * 4) as usize;
        for e in 1..=n {
            for yy in y..y + h {
                if x >= e {
                    let (s, d) = (px(self, x, yy), px(self, x - e, yy));
                    self.data.copy_within(s..s + 4, d);
                }
                if x + w - 1 + e < self.w {
                    let (s, d) = (px(self, x + w - 1, yy), px(self, x + w - 1 + e, yy));
                    self.data.copy_within(s..s + 4, d);
                }
            }
        }
        let (x0, x1) = (x.saturating_sub(n), (x + w + n).min(self.w));
        for e in 1..=n {
            if y >= e {
                let (s, d) = (px(self, x0, y), px(self, x0, y - e));
                self.data.copy_within(s..s + ((x1 - x0) * 4) as usize, d);
            }
            if y + h - 1 + e < self.h {
                let (s, d) = (px(self, x0, y + h - 1), px(self, x0, y + h - 1 + e));
                self.data.copy_within(s..s + ((x1 - x0) * 4) as usize, d);
            }
        }
    }
}

pub fn sd_circle(x: f32, y: f32, r: f32) -> f32 {
    (x * x + y * y).sqrt() - r
}

pub fn sd_ellipse_approx(x: f32, y: f32, rx: f32, ry: f32) -> f32 {
    let k = ((x / rx).powi(2) + (y / ry).powi(2)).sqrt();
    (k - 1.0) * rx.min(ry)
}

pub fn sd_box(x: f32, y: f32, hw: f32, hh: f32) -> f32 {
    let dx = x.abs() - hw;
    let dy = y.abs() - hh;
    let ox = dx.max(0.0);
    let oy = dy.max(0.0);
    (ox * ox + oy * oy).sqrt() + dx.max(dy).min(0.0)
}

pub fn sd_segment(px: f32, py: f32, ax: f32, ay: f32, bx: f32, by: f32) -> f32 {
    let (pax, pay) = (px - ax, py - ay);
    let (bax, bay) = (bx - ax, by - ay);
    let h = ((pax * bax + pay * bay) / (bax * bax + bay * bay).max(1e-6)).clamp(0.0, 1.0);
    let dx = pax - bax * h;
    let dy = pay - bay * h;
    (dx * dx + dy * dy).sqrt()
}

/// Signed distance to a simple polygon (Inigo Quilez's formulation).
pub fn sd_polygon(px: f32, py: f32, v: &[(f32, f32)]) -> f32 {
    let n = v.len();
    let mut d = (px - v[0].0).powi(2) + (py - v[0].1).powi(2);
    let mut s = 1.0f32;
    let mut j = n - 1;
    for i in 0..n {
        let (ex, ey) = (v[j].0 - v[i].0, v[j].1 - v[i].1);
        let (wx, wy) = (px - v[i].0, py - v[i].1);
        let t = ((wx * ex + wy * ey) / (ex * ex + ey * ey).max(1e-6)).clamp(0.0, 1.0);
        let (bx, by) = (wx - ex * t, wy - ey * t);
        d = d.min(bx * bx + by * by);
        let c1 = py >= v[i].1;
        let c2 = py < v[j].1;
        let c3 = ex * wy > ey * wx;
        if (c1 && c2 && c3) || (!c1 && !c2 && !c3) {
            s = -s;
        }
        j = i;
    }
    s * d.sqrt()
}

#[derive(Clone, Debug)]
pub struct AtlasPlan {
    w: u32,
    h: u32,
    pad: u32,
    cells: Vec<(u32, u32, u32, u32)>,
    rows: u32,
    used_height: u32,
}

impl AtlasPlan {
    pub fn used_height(&self) -> u32 {
        self.used_height
    }
}

#[derive(Default)]
enum PackingMode {
    #[default]
    Shelf,
    Record(Vec<(u32, u32)>),
    Replay(AtlasPlan, usize),
}

/// Simple shelf packer with 2px padding (prevents filter bleed between sprites).
pub struct ShelfPacker {
    pub w: u32,
    pub h: u32,
    x: u32,
    y: u32,
    row_h: u32,
    pad: u32,
    content: u64,
    allocations: u32,
    rows: u32,
    mode: PackingMode,
    pinned_prefix: usize,
    frozen_prefix: Option<usize>,
}

impl ShelfPacker {
    pub fn new(w: u32, h: u32) -> Self {
        Self::with_pad(w, h, 2)
    }

    /// Packer with `pad` empty pixels around every rectangle (mipmapped atlases
    /// need more so lower mip levels don't blend neighbours together).
    pub fn with_pad(w: u32, h: u32, pad: u32) -> Self {
        ShelfPacker {
            w, h, x: pad, y: pad, row_h: 0, pad,
            content: 0, allocations: 0, rows: 0,
            mode: PackingMode::Shelf,
            pinned_prefix: 0,
            frozen_prefix: None,
        }
    }

    pub fn recording(w: u32, h: u32, pad: u32) -> Self {
        let mut p = Self::with_pad(w, h, pad);
        p.mode = PackingMode::Record(Vec::new());
        p
    }

    pub fn replay(plan: AtlasPlan) -> Self {
        let mut p = Self::with_pad(plan.w, plan.h, plan.pad);

        p.rows = plan.rows;
        p.y = plan.used_height.saturating_sub(plan.pad);
        p.x = plan.w.saturating_sub(plan.pad);
        p.mode = PackingMode::Replay(plan, 0);

        p
    }

    /// Preserve the sequential layout of fonts, UI and legacy assets.
    pub fn pin_recorded_prefix(&mut self) {
        if let PackingMode::Record(requests) = &self.mode {
            assert_eq!(self.pinned_prefix, 0);
            self.pinned_prefix = requests.len();
        }
    }

    /// Subsequent allocations must not change the plan of existing assets.
    pub fn freeze_recorded_prefix(&mut self) {
        if let PackingMode::Record(requests) = &self.mode {
            assert!(self.frozen_prefix.is_none());
            self.frozen_prefix = Some(requests.len());
        }
    }

    pub fn finish_replay(&self) {
        if let PackingMode::Replay(plan, cursor) = &self.mode {
            assert_eq!(*cursor, plan.cells.len(), "incomplete atlas replay");
        }
    }

    pub fn make_plan(&self) -> AtlasPlan {
        let PackingMode::Record(requests) = &self.mode else {
            panic!("atlas plan requested without recording");
        };

        let pin = self.pinned_prefix;
        let freeze = self.frozen_prefix.unwrap_or(requests.len());

        assert!(pin <= freeze && freeze <= requests.len());

        // Three total mip levels. Relocated old cells must retain their
        // level-two box-filter grid phase in both dimensions.
        const PERIOD: u32 = 4;

        let phase_at = |v: u32, phase: u32| -> u32 {
            v + (phase + PERIOD - v % PERIOD) % PERIOD
        };

        #[derive(Clone, Copy)]
        struct Shelf {
            y: u32,
            height: u32,
            x: u32,
        }

        let mut cells = vec![(0, 0, 0, 0); requests.len()];
        let mut original = vec![(0u32, 0u32); freeze];

        // Recover the actual P62D sequential coordinates. This pass is
        // independent of the discard-image recording destinations.
        let mut legacy = Self::with_pad(self.w, self.h, self.pad);

        let mut pinned_bottom = self.pad;
        let mut pinned_rows = 0u32;

        for (i, &(w, h)) in requests[..freeze].iter().enumerate() {
            let Some((x, y)) = legacy.alloc(w, h) else {
                panic!(
                    "registered sequential parent does not fit: \
                     index={} size={}x{}",
                    i, w, h,
                );
            };

            original[i] = (x, y);

            if i < pin {
                cells[i] = (x, y, w, h);
                pinned_bottom = pinned_bottom.max(y + h + self.pad);
                pinned_rows = legacy.rows;
            }
        }

        // No photographic cell is allowed to occupy the pinned prefix.
        let mut bottom = pinned_bottom;
        let mut shelves: Vec<Shelf> = Vec::new();

        // First pack the existing photographic library. Then append the
        // new architectural library without changing any old position.
        for (start, stop) in [(pin, freeze), (freeze, requests.len())] {
            let mut order: Vec<usize> = (start..stop).collect();

            order.sort_by_key(|&i| {
                (
                    std::cmp::Reverse(requests[i].1),
                    std::cmp::Reverse(requests[i].0),
                    i,
                )
            });

            for i in order {
                let (w, h) = requests[i];

                assert!(w > 0 && h > 0);
                assert!(w + self.pad * 2 <= self.w);
                assert!(h + self.pad * 2 <= self.h);

                let (px, py) = if i < freeze {
                    (
                        original[i].0 % PERIOD,
                        original[i].1 % PERIOD,
                    )
                } else {
                    // New architecture has no historical mip phase.
                    (0, 0)
                };

                let mut best: Option<((u32, u32, u32), usize, u32, u32)> =
                    None;

                for (j, shelf) in shelves.iter().enumerate() {
                    let x = phase_at(shelf.x, px);
                    let y = phase_at(shelf.y, py);

                    if x + w + self.pad > self.w
                        || y + h > shelf.y + shelf.height
                    {
                        continue;
                    }

                    let score = (
                        shelf.y + shelf.height - y - h,
                        self.w - x - w,
                        shelf.y,
                    );

                    if best.as_ref().is_none_or(|v| score < v.0) {
                        best = Some((score, j, x, y));
                    }
                }

                let (j, x, y) = if let Some((_, j, x, y)) = best {
                    (j, x, y)
                } else {
                    let x = phase_at(self.pad, px);
                    let y = phase_at(bottom, py);

                    assert!(
                        x + w + self.pad <= self.w,
                        "phase-aligned width exceeds page: item={} size={}x{}",
                        i, w, h,
                    );

                    // Reserve up to three rows for other cells on this shelf
                    // whose historical Y phase differs.
                    let reserve = if i < freeze { PERIOD - 1 } else { 0 };

                    assert!(
                        y + h + self.pad <= self.h,
                        "registered atlas full: item={} size={}x{} \
                         pinned_bottom={} bottom={}",
                        i, w, h, pinned_bottom, bottom,
                    );

                    let shelf_height =
                        (h + reserve).min(self.h - self.pad - y);

                    shelves.push(Shelf {
                        y,
                        height: shelf_height,
                        x,
                    });

                    bottom = y + shelf_height + self.pad;

                    (shelves.len() - 1, x, y)
                };

                assert!(x + w + self.pad <= self.w);
                assert!(y + h + self.pad <= self.h);

                cells[i] = (x, y, w, h);
                shelves[j].x = x + w + self.pad;
            }
        }

        let mut moved = 0usize;
        let mut phase_mismatches = 0usize;

        for (i, &(x, y, w, h)) in cells.iter().enumerate() {
            assert!(x >= self.pad && y >= self.pad);
            assert!(x + w + self.pad <= self.w);
            assert!(y + h + self.pad <= self.h);

            if i < pin {
                assert_eq!(
                    (x, y), original[i],
                    "pinned prefix moved: {}",
                    i,
                );
            }

            if i < freeze {
                let (ox, oy) = original[i];

                if (x, y) != (ox, oy) {
                    moved += 1;
                }

                if x % PERIOD != ox % PERIOD
                    || y % PERIOD != oy % PERIOD
                {
                    phase_mismatches += 1;
                }
            }

            for &(u, v, a, b) in &cells[..i] {
                assert!(
                    x + w + self.pad <= u
                    || u + a + self.pad <= x
                    || y + h + self.pad <= v
                    || v + b + self.pad <= y,
                    "registered atlas cells overlap: {}",
                    i,
                );
            }
        }

        assert_eq!(phase_mismatches, 0);

        if crate::platform::engine_env("ART_LOG").is_some() {
        println!(
            "[atlas] registered plan pinned={} frozen={} \
             new={} moved={} phase={} mismatches={} \
             pinned_bottom={} height={}",
            pin,
            freeze,
            requests.len() - freeze,
            moved,
            PERIOD,
            phase_mismatches,
            pinned_bottom,
            bottom,
        );
        }

        #[cfg(target_os = "macos")]
        if let Some(path) = crate::platform::engine_env("ATLAS_MANIFEST") {
            let mut csv = String::from(
                "index,x,y,w,h,old_x,old_y,pinned,frozen\n"
            );

            for (i, &(x, y, w, h)) in cells.iter().enumerate() {
                let origin = original.get(i).copied();

                csv.push_str(&format!(
                    "{},{},{},{},{},{},{},{},{}\n",
                    i, x, y, w, h,
                    origin.map_or(-1, |o| o.0 as i64),
                    origin.map_or(-1, |o| o.1 as i64),
                    u8::from(i < pin),
                    u8::from(i < freeze),
                ));
            }

            std::fs::write(path, csv)
                .expect("write atlas placement manifest");
        }

        AtlasPlan {
            w: self.w,
            h: self.h,
            pad: self.pad,
            cells,
            rows: pinned_rows + shelves.len() as u32,
            used_height: bottom,
        }
    }

    pub fn alloc(&mut self, w: u32, h: u32) -> Option<(u32, u32)> {
        let border = self.pad.checked_mul(2)?;

        match &mut self.mode {
            PackingMode::Record(requests) => {
                if w == 0 || h == 0
                    || w.checked_add(border)? > self.w
                    || h.checked_add(border)? > self.h
                {
                    return None;
                }

                requests.push((w, h));

                self.content += u64::from(w) * u64::from(h);
                self.allocations += 1;

                // Recording image is discarded. Every painter still receives
                // a valid, in-bounds scratch destination.
                return Some((self.pad, self.pad));
            }

            PackingMode::Replay(plan, cursor) => {
                let &(x, y, rw, rh) = plan.cells.get(*cursor)?;

                assert_eq!(
                    (w, h), (rw, rh),
                    "atlas request changed between passes: {}",
                    cursor,
                );

                *cursor += 1;

                self.content += u64::from(w) * u64::from(h);
                self.allocations += 1;

                return Some((x, y));
            }

            PackingMode::Shelf => {}
        }

        if w.checked_add(border)? > self.w
            || h.checked_add(border)? > self.h
        {
            return None;
        }

        let wrap = self.x.checked_add(w)?.checked_add(self.pad)? > self.w;

        let (x, y) = if wrap {
            (self.pad, self.y.checked_add(self.row_h)?.checked_add(self.pad)?)
        } else {
            (self.x, self.y)
        };

        if y.checked_add(h)?.checked_add(self.pad)? > self.h {
            return None;
        }

        if wrap || self.allocations == 0 {
            self.rows += 1;
        }

        self.x = x + w + self.pad;
        self.y = y;
        self.row_h = if wrap { h } else { self.row_h.max(h) };
        self.content += u64::from(w) * u64::from(h);
        self.allocations += 1;

        Some((x, y))
    }

    /// Diagnostic accounting. Content excludes padding and shelf losses.
    pub fn usage(&self) -> (u64, u32, u32, u32, u32, u32) {
        let used_height = self.y
            .saturating_add(self.row_h)
            .saturating_add(self.pad);

        (
            self.content,
            self.allocations,
            self.rows,
            used_height,
            self.w.saturating_sub(self.x.saturating_add(self.pad)),
            self.h.saturating_sub(used_height),
        )
    }
}

/// Halve an RGBA8 image with a 2x2 box filter (premultiplied, so no fringes).
pub fn downsample(src: &[u8], w: u32, h: u32) -> Vec<u8> {
    let (nw, nh) = ((w / 2).max(1), (h / 2).max(1));
    let mut out = vec![0u8; (nw * nh * 4) as usize];
    for y in 0..nh {
        for x in 0..nw {
            for c in 0..4 {
                let px = |xx: u32, yy: u32| src[((yy.min(h - 1) * w + xx.min(w - 1)) * 4 + c) as usize] as u32;
                let sum = px(2 * x, 2 * y) + px(2 * x + 1, 2 * y) + px(2 * x, 2 * y + 1) + px(2 * x + 1, 2 * y + 1);
                out[((y * nw + x) * 4 + c) as usize] = ((sum + 2) / 4) as u8;
            }
        }
    }
    out
}

impl Image {
    /// Decode a PNG into a premultiplied RGBA8 image (feature `png`). Any bit depth and
    /// colour type; palette images are expanded.
    #[cfg(feature = "png")]
    pub fn from_png(bytes: &[u8]) -> Result<Image, String> {
        let mut dec = png::Decoder::new(std::io::Cursor::new(bytes));
        dec.set_transformations(png::Transformations::normalize_to_color8());
        let mut reader = dec.read_info().map_err(|e| e.to_string())?;
        let mut buf = vec![0; reader.output_buffer_size().ok_or("png too large")?];
        let info = reader.next_frame(&mut buf).map_err(|e| e.to_string())?;
        let (w, h) = (info.width, info.height);
        let mut data = vec![0u8; (w * h) as usize * 4];
        let src = &buf[..info.buffer_size()];
        let pm = |c: u8, a: u8| ((c as u16 * a as u16 + 127) / 255) as u8;
        match info.color_type {
            png::ColorType::Rgba => {
                for (d, s) in data.chunks_exact_mut(4).zip(src.chunks_exact(4)) {
                    d.copy_from_slice(&[pm(s[0], s[3]), pm(s[1], s[3]), pm(s[2], s[3]), s[3]]);
                }
            }
            png::ColorType::Rgb => {
                for (d, s) in data.chunks_exact_mut(4).zip(src.chunks_exact(3)) {
                    d.copy_from_slice(&[s[0], s[1], s[2], 255]);
                }
            }
            png::ColorType::GrayscaleAlpha => {
                for (d, s) in data.chunks_exact_mut(4).zip(src.chunks_exact(2)) {
                    let g = pm(s[0], s[1]);
                    d.copy_from_slice(&[g, g, g, s[1]]);
                }
            }
            png::ColorType::Grayscale => {
                for (d, s) in data.chunks_exact_mut(4).zip(src.iter()) {
                    d.copy_from_slice(&[*s, *s, *s, 255]);
                }
            }
            png::ColorType::Indexed => return Err("indexed png was not expanded".into()),
        }
        Ok(Image { w, h, data })
    }

    /// Encode as PNG (RGBA8, un-premultiplied), compressed with the engine's own small
    /// deflate (row filters, LZ77, fixed Huffman codes): no dependencies, and a game
    /// capture comes out 10 to 50 times smaller than stored blocks.
    pub fn to_png(&self) -> Vec<u8> {
        self.encode_png(true)
    }

    /// Opaque RGB PNG (alpha dropped) - required for the App Store icon.
    pub fn to_png_rgb(&self) -> Vec<u8> {
        self.encode_png(false)
    }

    fn encode_png(&self, alpha: bool) -> Vec<u8> {
        let bpp = if alpha { 4 } else { 3 };
        let stride = (self.w * bpp) as usize;
        let mut raw = Vec::with_capacity((stride + 1) * self.h as usize);
        let (mut row, mut prev) = (vec![0u8; stride], vec![0u8; stride]);
        let mut cand = [vec![0u8; stride], vec![0u8; stride], vec![0u8; stride]];
        let bpp = bpp as usize;
        for y in 0..self.h {
            for x in 0..self.w as usize {
                let i = ((y * self.w) as usize + x) * 4;
                let a = self.data[i + 3];
                if bpp == 4 {
                    let un = |c: u8| if a == 0 { 0 } else { ((c as u32 * 255 + a as u32 / 2) / a as u32).min(255) as u8 };
                    row[x * 4..x * 4 + 4].copy_from_slice(&[un(self.data[i]), un(self.data[i + 1]), un(self.data[i + 2]), a]);
                } else {
                    row[x * 3..x * 3 + 3].copy_from_slice(&self.data[i..i + 3]);
                }
            }
            // Filter each row with None, Sub or Up, whichever leaves the smallest values
            // (the usual heuristic); flat game art compresses best after Sub or Up.
            for i in 0..stride {
                let left = if i >= bpp { row[i - bpp] } else { 0 };
                cand[0][i] = row[i];
                cand[1][i] = row[i].wrapping_sub(left);
                cand[2][i] = row[i].wrapping_sub(prev[i]);
            }
            let cost = |v: &Vec<u8>| v.iter().map(|&b| (b as i8).unsigned_abs() as u32).sum::<u32>();
            let best = (0..3).min_by_key(|&k| cost(&cand[k])).unwrap_or(0);
            raw.push(best as u8);
            raw.extend_from_slice(&cand[best]);
            std::mem::swap(&mut row, &mut prev);
        }
        let z = zlib(&raw);
        let mut out = vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
        let mut ihdr = Vec::new();
        ihdr.extend_from_slice(&self.w.to_be_bytes());
        ihdr.extend_from_slice(&self.h.to_be_bytes());
        ihdr.extend_from_slice(&[8, if alpha { 6 } else { 2 }, 0, 0, 0]);
        png_chunk(&mut out, b"IHDR", &ihdr);
        png_chunk(&mut out, b"IDAT", &z);
        png_chunk(&mut out, b"IEND", &[]);
        out
    }
}

/// A zlib stream of one fixed-Huffman deflate block (RFC 1950, 1951) with greedy LZ77
/// matches found through a hash of the next three bytes.
fn zlib(data: &[u8]) -> Vec<u8> {
    struct Bits {
        out: Vec<u8>,
        acc: u64,
        n: u32,
    }
    impl Bits {
        fn put(&mut self, v: u32, len: u32) {
            self.acc |= (v as u64) << self.n;
            self.n += len;
            while self.n >= 8 {
                self.out.push(self.acc as u8);
                self.acc >>= 8;
                self.n -= 8;
            }
        }
        /// A Huffman code, most significant bit first.
        fn code(&mut self, code: u32, len: u32) {
            self.put(code.reverse_bits() >> (32 - len), len);
        }
        fn lit(&mut self, v: u32) {
            match v {
                0..=143 => self.code(0x30 + v, 8),
                144..=255 => self.code(0x190 + v - 144, 9),
                256..=279 => self.code(v - 256, 7),
                _ => self.code(0xC0 + v - 280, 8),
            }
        }
    }
    const LEN_BASE: [u16; 29] = [3, 4, 5, 6, 7, 8, 9, 10, 11, 13, 15, 17, 19, 23, 27, 31, 35, 43, 51, 59, 67, 83, 99, 115, 131, 163, 195, 227, 258];
    const LEN_EXTRA: [u8; 29] = [0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 2, 2, 3, 3, 3, 3, 4, 4, 4, 4, 5, 5, 5, 5, 0];
    const DIST_BASE: [u16; 30] = [1, 2, 3, 4, 5, 7, 9, 13, 17, 25, 33, 49, 65, 97, 129, 193, 257, 385, 513, 769, 1025, 1537, 2049, 3073, 4097, 6145, 8193, 12289, 16385, 24577];
    const DIST_EXTRA: [u8; 30] = [0, 0, 0, 0, 1, 1, 2, 2, 3, 3, 4, 4, 5, 5, 6, 6, 7, 7, 8, 8, 9, 9, 10, 10, 11, 11, 12, 12, 13, 13];
    const WINDOW: usize = 32768;
    const HASH: usize = 1 << 15;
    let mut b = Bits { out: Vec::with_capacity(data.len() / 4 + 64), acc: 0, n: 0 };
    b.out.extend_from_slice(&[0x78, 0x01]);
    b.put(1, 1); // last block
    b.put(1, 2); // fixed Huffman codes
    let mut head = vec![usize::MAX; HASH];
    let hash = |i: usize| ((data[i] as usize) << 10 ^ (data[i + 1] as usize) << 5 ^ data[i + 2] as usize) & (HASH - 1);
    let mut i = 0;
    while i < data.len() {
        let mut best = (0usize, 0usize);
        if i + 3 <= data.len() {
            let h = hash(i);
            let cand = head[h];
            head[h] = i;
            if cand != usize::MAX && i - cand <= WINDOW {
                let max = (data.len() - i).min(258);
                let mut l = 0;
                while l < max && data[cand + l] == data[i + l] {
                    l += 1;
                }
                if l >= 3 {
                    best = (l, i - cand);
                }
            }
        }
        if best.0 >= 3 {
            let (len, dist) = best;
            let li = LEN_BASE.iter().rposition(|&x| x as usize <= len).unwrap_or(0);
            b.lit(257 + li as u32);
            b.put((len - LEN_BASE[li] as usize) as u32, LEN_EXTRA[li] as u32);
            let di = DIST_BASE.iter().rposition(|&x| x as usize <= dist).unwrap_or(0);
            b.code(di as u32, 5);
            b.put((dist - DIST_BASE[di] as usize) as u32, DIST_EXTRA[di] as u32);
            // Index the positions the match covers (sparsely in long runs, to stay fast).
            let end = i + len;
            let mut j = i + 1;
            while j < end && j + 3 <= data.len() {
                head[hash(j)] = j;
                j += if len > 32 { 4 } else { 1 };
            }
            i = end;
        } else {
            b.lit(data[i] as u32);
            i += 1;
        }
    }
    b.lit(256);
    b.put(0, 7); // flush to a byte
    let (mut a, mut s) = (1u32, 0u32);
    for chunk in data.chunks(5552) {
        for &v in chunk {
            a += v as u32;
            s += a;
        }
        a %= 65521;
        s %= 65521;
    }
    let mut out = b.out;
    out.extend_from_slice(&((s << 16) | a).to_be_bytes());
    out
}

fn png_chunk(out: &mut Vec<u8>, kind: &[u8; 4], data: &[u8]) {
    out.extend_from_slice(&(data.len() as u32).to_be_bytes());
    let start = out.len();
    out.extend_from_slice(kind);
    out.extend_from_slice(data);
    let mut crc = 0xFFFF_FFFFu32;
    for &byte in &out[start..] {
        crc ^= byte as u32;
        for _ in 0..8 {
            crc = if crc & 1 != 0 { (crc >> 1) ^ 0xEDB8_8320 } else { crc >> 1 };
        }
    }
    out.extend_from_slice(&(!crc).to_be_bytes());
}

#[cfg(all(test, feature = "png"))]
mod png_tests {
    #[test]
    fn png_round_trip() {
        let mut img = super::Image::new(3, 2);
        img.set(0, 0, super::Col(1.0, 0.0, 0.0, 1.0));
        img.set(1, 0, super::Col(0.0, 1.0, 0.0, 0.5));
        let back = super::Image::from_png(&img.to_png()).unwrap();
        assert_eq!((back.w, back.h), (3, 2));
        assert_eq!(&back.data[0..4], &[255, 0, 0, 255]);
        // Half-transparent green stays premultiplied (within rounding).
        assert!((back.data[5] as i32 - 128).abs() <= 1 && (back.data[7] as i32 - 128).abs() <= 1);
        assert_eq!(back.data[11], 0);
        let rgb = super::Image::from_png(&img.to_png_rgb()).unwrap();
        assert_eq!(&rgb.data[0..4], &[255, 0, 0, 255]);
    }

    #[test]
    fn compressed_png_round_trips_exactly() {
        // Flat areas, gradients, noise and long runs, so every code path is used.
        let (w, h) = (300u32, 200u32);
        let mut img = super::Image::new(w, h);
        let mut seed = 1u32;
        for y in 0..h {
            for x in 0..w {
                seed ^= seed << 13;
                seed ^= seed >> 17;
                seed ^= seed << 5;
                let i = ((y * w + x) * 4) as usize;
                let px = match (x / 100, y / 100) {
                    (0, _) => [30, 40, 50, 255],
                    (1, 0) => [(x * 2) as u8, (y * 2) as u8, 128, 255],
                    (1, _) => [seed as u8, (seed >> 8) as u8, (seed >> 16) as u8, 255],
                    _ => [(x % 7 * 30) as u8, 0, (y % 3 * 60) as u8, 255],
                };
                img.data[i..i + 4].copy_from_slice(&px);
            }
        }
        for png in [img.to_png(), img.to_png_rgb()] {
            let back = super::Image::from_png(&png).unwrap();
            assert_eq!(back.data, img.data);
        }
        assert!(img.to_png_rgb().len() < (w * h * 3) as usize / 2, "compressed: {} bytes", img.to_png_rgb().len());
    }
}

#[cfg(test)]
mod shelf62d_tests {
    use super::ShelfPacker;

    #[test]
    fn sorted_recording_replays_original_request_order() {
        let mut p = ShelfPacker::recording(128, 128, 4);

        let requests = [
            (18, 12), (40, 55), (21, 19), (32, 52),
            (19, 12), (40, 29), (12, 10),
        ];

        for &(w, h) in &requests {
            assert!(p.alloc(w, h).is_some());
        }

        let plan = p.make_plan();
        assert!(plan.used_height() <= 128);

        let mut a = ShelfPacker::replay(plan.clone());
        let mut b = ShelfPacker::replay(plan);

        for &(w, h) in &requests {
            assert_eq!(a.alloc(w, h), b.alloc(w, h));
        }

        a.finish_replay();
        b.finish_replay();

        assert!(a.alloc(1, 1).is_none());
        assert_eq!(a.usage().1, requests.len() as u32);
    }

    #[test]
    #[should_panic(expected = "atlas request changed")]
    fn sorted_replay_rejects_changed_dimensions() {
        let mut p = ShelfPacker::recording(64, 64, 4);

        p.alloc(12, 18).unwrap();

        let mut q = ShelfPacker::replay(p.make_plan());

        q.alloc(18, 12).unwrap();
    }

    #[test]
    fn registered_relocation_preserves_mip_phase_and_ui() {
        let requests = [
            (13, 17), (29, 19), (31, 11),
            (37, 33), (41, 29), (23, 17),
            (19, 39), (17, 18),
        ];

        let mut old = ShelfPacker::with_pad(512, 512, 8);
        let mut recording = ShelfPacker::recording(512, 512, 8);
        let mut original = Vec::new();

        for (i, &(w, h)) in requests.iter().enumerate() {
            if i == 3 {
                recording.pin_recorded_prefix();
            }

            original.push(old.alloc(w, h).unwrap());
            recording.alloc(w, h).unwrap();
        }

        recording.freeze_recorded_prefix();

        let mut replay = ShelfPacker::replay(recording.make_plan());

        for (i, &(w, h)) in requests.iter().enumerate() {
            let (x, y) = replay.alloc(w, h).unwrap();
            let (ox, oy) = original[i];

            if i < 3 {
                assert_eq!((x, y), (ox, oy));
            }

            assert_eq!((x % 4, y % 4), (ox % 4, oy % 4));
        }

        replay.finish_replay();
    }

    #[test]
    fn append_does_not_move_frozen_library() {
        fn plan(extra: bool) -> super::AtlasPlan {
            let mut p = ShelfPacker::recording(512, 512, 8);

            p.alloc(17, 23).unwrap();
            p.alloc(41, 31).unwrap();
            p.pin_recorded_prefix();

            p.alloc(135, 123).unwrap();
            p.alloc(107, 114).unwrap();
            p.alloc(67, 58).unwrap();

            p.freeze_recorded_prefix();

            if extra {
                p.alloc(154, 177).unwrap();
                p.alloc(72, 82).unwrap();
            }

            p.make_plan()
        }

        let a = plan(false);
        let b = plan(true);

        assert_eq!(a.cells.len(), 5);
        assert_eq!(b.cells.len(), 7);
        assert_eq!(a.cells, b.cells[..5]);
    }

    #[test]
    fn oversized_rectangle_does_not_corrupt_shelf() {
        let mut p = ShelfPacker::with_pad(64, 64, 8);

        assert_eq!(p.alloc(16, 16), Some((8, 8)));

        let before = p.usage();

        assert_eq!(p.alloc(49, 10), None);
        assert_eq!(p.alloc(10, 49), None);
        assert_eq!(p.alloc(u32::MAX, 10), None);
        assert_eq!(p.usage(), before);
        assert_eq!(p.alloc(16, 16), Some((32, 8)));
    }

    #[test]
    fn valid_shelves_retain_existing_placement() {
        let mut p = ShelfPacker::with_pad(80, 80, 8);

        assert_eq!(p.alloc(32, 16), Some((8, 8)));
        assert_eq!(p.alloc(24, 24), Some((48, 8)));
        assert_eq!(p.alloc(48, 32), Some((8, 40)));
        assert_eq!(p.alloc(16, 32), None);
        assert_eq!(p.usage().0, 32 * 16 + 24 * 24 + 48 * 32);
    }
}
