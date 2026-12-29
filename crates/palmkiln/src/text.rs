//! TrueType and OpenType text (feature `text`).
//!
//! A [`Text`] holds any number of fonts and one glyph cache shared by all of them. Glyphs are
//! rasterized on first use at the size they are drawn in drawable pixels (so 2x and 3x screens
//! get their own crisp bitmaps), packed into atlas pages of white coverage, and uploaded only
//! where new glyphs landed. Pages are added as they fill, up to a limit; past it the least
//! recently drawn page is cleared and reused.
//!
//! Layout: kerning (OpenType `GPOS` pair adjustments, or the old `kern` table), word wrap to a
//! width, explicit newlines, left, centre or right alignment, line height, letter spacing.
//! Drawing: colour, drop shadow and outline, in the UI or the world camera, into the frame's
//! current clip (`Frame::set_clip`).
//!
//! Why fontdue: it is small, has no C code and rasterizes fast; Dustline, Midnight Snack and
//! Lymphworks already use it. Its own kerning reads only the legacy `kern` table
//! (fontdue 0.9.5 `src/font.rs`, `horizontal_kern`), which current Google Fonts such as Cinzel
//! and Noto Sans Display don't have, so pair kerning is read here from `GPOS` with
//! ttf-parser (already fontdue's parser). swash would add shaping (ligatures, marks) but is
//! several times larger; Latin UI text doesn't need it. No hinting: Apple's own text isn't
//! hinted, and at 2x and 3x it doesn't need to be.

use crate::gfx::{Filter, Renderer};
use crate::image::ShelfPacker;
use crate::sprite::{Cam, Frame, Rgba, TexId, Uv};
use std::collections::HashMap;
use std::hash::{BuildHasherDefault, Hasher};

/// A font added with [`Text::add_font`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct FontId(pub u8);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Align {
    #[default]
    Left,
    Center,
    Right,
}

/// How to lay out and draw a string. Build with [`Style::new`] and the setters.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Style {
    pub font: FontId,
    /// Em size in the camera's units: drawable pixels for `Cam::Ui` (points times `ctx.ppp`).
    pub px: f32,
    /// Premultiplied, as every sprite colour.
    pub color: Rgba,
    pub cam: Cam,
    /// Without `max_width`, `x` is the left edge, the centre or the right edge of each line.
    /// With it, lines are aligned inside `x .. x + max_width`.
    pub align: Align,
    /// Wrap at spaces to this width (a word longer than the width breaks between letters).
    pub max_width: Option<f32>,
    /// Multiple of the font's line spacing (ascent + descent + line gap).
    pub line_height: f32,
    /// Extra space after every glyph, in ems (0.05 is light tracking for capitals).
    pub tracking: f32,
    /// Drop shadow: offset in the camera's units and colour; drawn under the outline.
    pub shadow: Option<([f32; 2], Rgba)>,
    /// Outline width in raster pixels (up to 8) and colour.
    pub outline: Option<(f32, Rgba)>,
    /// Raster pixels per camera unit: 1 for `Cam::Ui`; for world text, the camera's
    /// pixels per world unit so glyphs are rasterized at the size they appear.
    pub raster_scale: f32,
}

impl Style {
    pub fn new(font: FontId, px: f32) -> Style {
        Style {
            font,
            px,
            color: Rgba::WHITE,
            cam: Cam::Ui,
            align: Align::Left,
            max_width: None,
            line_height: 1.0,
            tracking: 0.0,
            shadow: None,
            outline: None,
            raster_scale: 1.0,
        }
    }
    pub fn color(mut self, c: Rgba) -> Style {
        self.color = c;
        self
    }
    pub fn align(mut self, a: Align) -> Style {
        self.align = a;
        self
    }
    pub fn wrap(mut self, max_width: f32) -> Style {
        self.max_width = Some(max_width);
        self
    }
    pub fn line_height(mut self, multiple: f32) -> Style {
        self.line_height = multiple;
        self
    }
    pub fn tracking(mut self, ems: f32) -> Style {
        self.tracking = ems;
        self
    }
    pub fn shadow(mut self, dx: f32, dy: f32, c: Rgba) -> Style {
        self.shadow = Some(([dx, dy], c));
        self
    }
    pub fn outline(mut self, width_px: f32, c: Rgba) -> Style {
        self.outline = Some((width_px, c));
        self
    }
    /// Draw in world space, rasterized at `pixels_per_unit` (the world camera's zoom in pixels).
    pub fn world(mut self, pixels_per_unit: f32) -> Style {
        self.cam = Cam::World;
        self.raster_scale = pixels_per_unit;
        self
    }
}

/// Size of laid-out text in the camera's units.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct TextBox {
    /// Widest line (trailing spaces not counted).
    pub w: f32,
    /// `lines` times the line height.
    pub h: f32,
    pub lines: u32,
    /// Glyph quads drawn (all passes), 0 for `measure`.
    pub quads: u32,
}

/// Line metrics of a font at a size.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LineMetrics {
    /// Baseline to the top of the tallest glyphs (positive).
    pub ascent: f32,
    /// Baseline to the bottom of descenders (negative).
    pub descent: f32,
    /// Distance between baselines at `line_height` 1.
    pub line_height: f32,
}

#[derive(Clone, Copy)]
struct Glyph {
    page: u16,
    uv: Uv,
    /// Bitmap size and offset from the pen on the baseline to its top-left, raster pixels, y down.
    w: f32,
    h: f32,
    ox: f32,
    oy: f32,
}

struct FontData {
    font: fontdue::Font,
    /// The file, for GPOS lookups (ttf-parser borrows it per lookup).
    bytes: Vec<u8>,
    upem: f32,
    /// Ascent, descent (negative) and line gap in font units.
    ascent: f32,
    descent: f32,
    gap: f32,
    /// Glyph index and advance (font units) of ASCII characters, to skip two hash lookups.
    ascii: [(u16, f32); 128],
    /// GPOS lookups of the `kern` feature.
    kern_lookups: Vec<u16>,
    /// Pair adjustments in font units, filled as pairs are met.
    kern: HashMap<u32, i16, Fx>,
}

impl FontData {
    fn glyph(&self, c: char) -> (u16, f32) {
        if (c as u32) < 128 {
            return self.ascii[c as usize];
        }
        let gi = self.font.lookup_glyph_index(c);
        (gi, self.font.metrics_indexed(gi, self.upem).advance_width)
    }

    /// Kerning between two glyphs in font units.
    fn kern(&mut self, a: u16, b: u16) -> f32 {
        let key = (a as u32) << 16 | b as u32;
        if let Some(&k) = self.kern.get(&key) {
            return k as f32;
        }
        let k = if self.kern_lookups.is_empty() {
            // Legacy `kern` table through fontdue (scaled to font units).
            self.font.horizontal_kern_indexed(a, b, self.upem).unwrap_or(0.0).round() as i16
        } else {
            gpos_pair(&self.bytes, &self.kern_lookups, a, b)
        };
        self.kern.insert(key, k);
        k as f32
    }
}

/// Lookups of the GPOS `kern` feature (any script: Latin fonts share them).
fn gpos_kern_lookups(bytes: &[u8]) -> Vec<u16> {
    let Ok(face) = ttf_parser::Face::parse(bytes, 0) else { return Vec::new() };
    let Some(gpos) = face.tables().gpos else { return Vec::new() };
    let kern = ttf_parser::Tag::from_bytes(b"kern");
    let mut out: Vec<u16> = Vec::new();
    for f in gpos.features {
        if f.tag == kern {
            out.extend(f.lookup_indices);
        }
    }
    out.sort_unstable();
    out.dedup();
    out
}

/// Sum of the pair adjustments for `a` then `b` (x advance of the first glyph), in font units.
/// Within a lookup the first subtable that covers the pair applies (OpenType GPOS spec,
/// "Lookup Table"); lookups add.
fn gpos_pair(bytes: &[u8], lookups: &[u16], a: u16, b: u16) -> i16 {
    use ttf_parser::gpos::{PairAdjustment, PositioningSubtable};
    let Ok(face) = ttf_parser::Face::parse(bytes, 0) else { return 0 };
    let Some(gpos) = face.tables().gpos else { return 0 };
    let (ga, gb) = (ttf_parser::GlyphId(a), ttf_parser::GlyphId(b));
    let mut total = 0i32;
    for &li in lookups {
        let Some(lookup) = gpos.lookups.get(li) else { continue };
        for st in lookup.subtables.into_iter::<PositioningSubtable>() {
            let PositioningSubtable::Pair(pair) = st else { continue };
            let Some(cov) = pair.coverage().get(ga) else { continue };
            let found = match pair {
                PairAdjustment::Format1 { sets, .. } => sets.get(cov).and_then(|s| s.get(gb)).map(|(v, _)| v.x_advance),
                PairAdjustment::Format2 { classes, matrix, .. } => matrix.get((classes.0.get(ga), classes.1.get(gb))).map(|(v, _)| v.x_advance),
            };
            if let Some(x) = found {
                total += x as i32;
                break;
            }
        }
    }
    total.clamp(i16::MIN as i32, i16::MAX as i32) as i16
}

struct Page {
    tex: Option<TexId>,
    /// Premultiplied white coverage, the whole page (`update_texture_region` copies from it).
    rgba: Vec<u8>,
    packer: ShelfPacker,
    dirty: Option<(u32, u32, u32, u32)>,
    /// `Text::clock` when the page was last drawn from, and the engine's frame.
    used: u64,
    frame: u64,
}

/// Where glyph pages live on the GPU (the renderer; a stand-in in tests).
trait Atlas {
    fn create(&mut self, size: u32, rgba: &[u8]) -> TexId;
    fn upload(&mut self, tex: TexId, rgba: &[u8], rect: (u32, u32, u32, u32));
}

impl Atlas for Renderer {
    fn create(&mut self, size: u32, rgba: &[u8]) -> TexId {
        self.create_texture(size, size, rgba, Filter::Linear)
    }
    fn upload(&mut self, tex: TexId, rgba: &[u8], (x, y, w, h): (u32, u32, u32, u32)) {
        self.update_texture_region(tex, rgba, x, y, w, h);
    }
}

#[derive(Clone, Copy)]
struct Line {
    start: usize,
    end: usize,
    w: f32,
}

/// Fonts and their shared glyph cache. Main thread; one per game is usual.
pub struct Text {
    fonts: Vec<FontData>,
    pages: Vec<Page>,
    page_size: u32,
    max_pages: usize,
    glyphs: HashMap<u64, Glyph, Fx>,
    lines: Vec<Line>,
    clock: u64,
    /// The engine's frame number (tests count their own).
    now: fn() -> u64,
    /// Fonts to look in, per font, for characters it lacks (`set_fallbacks`).
    fallbacks: Vec<Vec<usize>>,
    /// Line breaks of long or wrapped strings drawn recently (by a hash of the text and the
    /// style parts that move them), so a paragraph drawn every frame isn't wrapped again.
    layouts: HashMap<u64, CachedLayout, Fx>,
    /// Shaped runs of complex-script text (feature `shaping`), by font, size-free.
    #[cfg(feature = "shaping")]
    shaped: HashMap<u64, ShapedRun, Fx>,
}

/// A run shaped by rustybuzz: glyphs with advances and offsets in font units.
#[cfg(feature = "shaping")]
struct ShapedRun {
    font: usize,
    text: String,
    rtl: bool,
    glyphs: Vec<(u16, f32, f32, f32)>,
}

struct CachedLayout {
    text: String,
    key: (u8, u32, u32, u32),
    lines: Vec<Line>,
}

/// Strings shorter than this, and not wrapped, are laid out every time (HUD numbers change
/// every frame; caching them would only allocate).
const CACHE_MIN_LEN: usize = 48;
const CACHE_MAX: usize = 256;

impl Default for Text {
    fn default() -> Self {
        Self::new()
    }
}

/// Outline widths above this are clamped (the dilation costs width squared per pixel).
const MAX_OUTLINE: f32 = 8.0;

impl Text {
    /// Pages of 1024 x 1024 (4 MB each on the GPU), at most 8.
    pub fn new() -> Text {
        Self::with_pages(1024, 8)
    }

    /// Pages of `size` x `size` pixels, at most `max_pages` before the least recently used is
    /// reused. One 1024 page holds about 1,500 glyphs of 40 px.
    pub fn with_pages(size: u32, max_pages: usize) -> Text {
        Text {
            fonts: Vec::new(),
            pages: Vec::new(),
            page_size: size.clamp(64, 8192),
            max_pages: max_pages.max(1),
            glyphs: HashMap::default(),
            lines: Vec::new(),
            clock: 0,
            now: crate::log::frame,
            fallbacks: Vec::new(),
            layouts: HashMap::default(),
            #[cfg(feature = "shaping")]
            shaped: HashMap::default(),
        }
    }

    /// Characters `font` doesn't have are drawn from the first of `chain` that has them (a
    /// CJK or symbol font behind a Latin one). Line height and baseline stay `font`'s.
    pub fn set_fallbacks(&mut self, font: FontId, chain: &[FontId]) {
        let fi = font.0 as usize;
        if self.fallbacks.len() <= fi {
            self.fallbacks.resize(fi + 1, Vec::new());
        }
        self.fallbacks[fi] = chain.iter().map(|f| f.0 as usize).filter(|&f| f != fi && f < self.fonts.len()).collect();
        self.layouts.clear();
    }

    /// The font, glyph and advance (font units) that draw `c` for font `fi`.
    fn glyph_for(&self, fi: usize, c: char) -> (usize, u16, f32) {
        let (gi, adv) = self.fonts[fi].glyph(c);
        if gi != 0 {
            return (fi, gi, adv);
        }
        if let Some(chain) = self.fallbacks.get(fi) {
            for &f in chain {
                let (g, a) = self.fonts[f].glyph(c);
                if g != 0 {
                    return (f, g, a);
                }
            }
        }
        (fi, gi, adv)
    }

    /// Add a TrueType or OpenType font (`.ttf`, `.otf`; the first face of a `.ttc`).
    /// Parsing takes a few milliseconds per 100 KB, so load fonts once, at start.
    pub fn add_font(&mut self, bytes: &[u8]) -> Result<FontId, String> {
        if self.fonts.len() >= 255 {
            return Err("too many fonts (255)".into());
        }
        let font = fontdue::Font::from_bytes(bytes, fontdue::FontSettings::default()).map_err(|e| e.to_string())?;
        let upem = font.units_per_em();
        let (ascent, descent, gap) = match font.horizontal_line_metrics(upem) {
            Some(m) => (m.ascent, m.descent, m.line_gap),
            None => (upem * 0.8, -upem * 0.2, 0.0),
        };
        let mut ascii = [(0u16, 0.0f32); 128];
        for (i, a) in ascii.iter_mut().enumerate() {
            let gi = font.lookup_glyph_index(i as u8 as char);
            *a = (gi, font.metrics_indexed(gi, upem).advance_width);
        }
        let kern_lookups = gpos_kern_lookups(bytes);
        self.fonts.push(FontData { font, bytes: bytes.to_vec(), upem, ascent, descent, gap, ascii, kern_lookups, kern: HashMap::default() });
        Ok(FontId(self.fonts.len() as u8 - 1))
    }

    /// The font has a glyph for `c` (its fallbacks aside).
    pub fn has_glyph(&self, font: FontId, c: char) -> bool {
        self.fonts[font.0 as usize].font.lookup_glyph_index(c) != 0
    }

    /// The font or one of its fallbacks has a glyph for `c`.
    pub fn can_draw(&self, font: FontId, c: char) -> bool {
        self.glyph_for(font.0 as usize, c).1 != 0
    }

    pub fn metrics(&self, font: FontId, px: f32) -> LineMetrics {
        let f = &self.fonts[font.0 as usize];
        let s = px / f.upem;
        LineMetrics { ascent: f.ascent * s, descent: f.descent * s, line_height: (f.ascent - f.descent + f.gap) * s }
    }

    /// Lay out without drawing: the size `draw` would cover.
    pub fn measure(&mut self, s: &str, style: &Style) -> TextBox {
        let n = self.layout(s, style);
        let lh = self.metrics(style.font, style.px).line_height * style.line_height;
        let w = self.lines.iter().map(|l| l.w).fold(0.0, f32::max);
        TextBox { w, h: n as f32 * lh, lines: n as u32, quads: 0 }
    }

    /// Draw `s` with the top of its first line at `y` (see `Style::align` for `x`). Uploads
    /// new glyphs, so call it during `Game::frame` with `ctx.gfx`. Afterwards the frame is back
    /// on the layer it was on, so the game's own sprites can follow.
    pub fn draw(&mut self, gfx: &mut Renderer, frame: &mut Frame, s: &str, x: f32, y: f32, style: &Style) -> TextBox {
        let b = self.draw_on(gfx, frame, s, x, y, style);
        if frame.record_text {
            let left = match (style.align, style.max_width) {
                (Align::Left, _) => x,
                (Align::Center, Some(mw)) => x + (mw - b.w) * 0.5,
                (Align::Right, Some(mw)) => x + mw - b.w,
                (Align::Center, None) => x - b.w * 0.5,
                (Align::Right, None) => x - b.w,
            };
            frame.note_text(s, left, y, b.w, b.h);
        }
        b
    }

    /// Forget every cached glyph (for example after changing the interface scale).
    pub fn clear(&mut self) {
        self.glyphs.clear();
        for p in &mut self.pages {
            p.rgba.fill(0);
            p.packer = ShelfPacker::with_pad(self.page_size, self.page_size, 1);
            p.dirty = Some((0, 0, self.page_size, self.page_size));
        }
    }

    /// Glyph bitmaps cached and atlas pages in use, for diagnostics.
    pub fn cache_stats(&self) -> (usize, usize) {
        (self.glyphs.len(), self.pages.len())
    }

    fn draw_on(&mut self, gfx: &mut dyn Atlas, frame: &mut Frame, s: &str, x: f32, y: f32, style: &Style) -> TextBox {
        self.clock += 1;
        let prev = frame.batches.last().map(|b| (b.tex, b.cam));
        let n = self.layout(s, style);
        let m = self.metrics(style.font, style.px);
        let lh = m.line_height * style.line_height;
        // Centre the glyph box (ascent to descent) in the line box, as CSS does.
        let base0 = y + (lh - (m.ascent - m.descent)) * 0.5 + m.ascent;
        let mut quads = 0u32;
        let outline = style.outline.map(|(w, c)| (w.clamp(0.0, MAX_OUTLINE), c)).filter(|o| o.0 > 0.0);
        let mut passes: [Option<(f32, f32, Rgba, f32)>; 3] = [None; 3];
        if let Some(([dx, dy], c)) = style.shadow {
            passes[0] = Some((dx, dy, c, outline.map_or(0.0, |o| o.0)));
        }
        if let Some((w, c)) = outline {
            passes[1] = Some((0.0, 0.0, c, w));
        }
        passes[2] = Some((0.0, 0.0, style.color, 0.0));
        let w_box = self.lines.iter().map(|l| l.w).fold(0.0, f32::max);
        for (dx, dy, color, ow) in passes.into_iter().flatten() {
            for li in 0..n {
                let line = self.lines[li];
                let lx = match (style.align, style.max_width) {
                    (Align::Left, _) => x,
                    (Align::Center, Some(mw)) => x + (mw - line.w) * 0.5,
                    (Align::Right, Some(mw)) => x + mw - line.w,
                    (Align::Center, None) => x - line.w * 0.5,
                    (Align::Right, None) => x - line.w,
                };
                let base = base0 + li as f32 * lh;
                quads += self.emit_line(gfx, frame, &s[line.start..line.end], lx + dx, base + dy, style, color, ow);
            }
        }
        self.upload(gfx);
        if let Some((t, c)) = prev {
            frame.layer(t, c);
        }
        TextBox { w: w_box, h: n as f32 * lh, lines: n as u32, quads }
    }

    /// Draw one line with its pen starting at (`x`, baseline `base`).
    fn emit_line(&mut self, gfx: &mut dyn Atlas, frame: &mut Frame, s: &str, x: f32, base: f32, st: &Style, color: Rgba, outline: f32) -> u32 {
        let fi = st.font.0 as usize;
        let raster = ((st.px * st.raster_scale * 2.0).round() / 2.0).clamp(1.0, 1000.0);
        // Camera units per raster pixel.
        let k = st.px / raster;
        let snap = st.cam == Cam::Ui && (st.raster_scale - 1.0).abs() < 1e-3;
        let track = st.tracking * st.px;
        let base = if snap { base.round() } else { base };
        let mut pen = x;
        let mut prev: Option<(usize, u16)> = None;
        let mut quads = 0;
        #[cfg(feature = "shaping")]
        if needs_shaping(s) {
            for (font, glyphs, _) in self.shape_line(fi, s) {
                let scale = st.px / self.fonts[font].upem;
                for (gi, adv, ox, oy) in glyphs {
                    if let Some(g) = self.raster(gfx, font, gi, raster, outline) {
                        let gx = pen + ox * scale + g.ox * k;
                        let gy = base - oy * scale + g.oy * k;
                        let gx = if snap { gx.round() } else { gx };
                        let tex = self.pages[g.page as usize].tex.expect("page created with its first glyph");
                        self.touch(g.page);
                        frame.layer(tex, st.cam);
                        frame.rect(gx, gy, g.w * k, g.h * k, g.uv, color);
                        quads += 1;
                    }
                    pen += adv * scale + track;
                }
            }
            return quads;
        }
        for c in s.chars() {
            let c = if c == '\t' { ' ' } else { c };
            if c.is_control() {
                continue;
            }
            let (f, gi, adv) = self.glyph_for(fi, c);
            let scale = st.px / self.fonts[f].upem;
            if let Some((pf, p)) = prev {
                if pf == f {
                    pen += self.fonts[f].kern(p, gi) * scale;
                }
            }
            prev = Some((f, gi));
            if !c.is_whitespace() {
                if let Some(g) = self.raster(gfx, f, gi, raster, outline) {
                    let px = pen + g.ox * k;
                    let py = base + g.oy * k;
                    let (px, py) = if snap { (px.round(), py) } else { (px, py) };
                    let tex = self.pages[g.page as usize].tex.expect("page created with its first glyph");
                    self.touch(g.page);
                    frame.layer(tex, st.cam);
                    frame.rect(px, py, g.w * k, g.h * k, g.uv, color);
                    quads += 1;
                }
            }
            pen += adv * scale + track;
        }
        quads
    }

    /// Cached bitmap of glyph `gi` at `raster` px with `outline` px of outline (0: the fill).
    /// `None` for empty glyphs.
    fn raster(&mut self, gfx: &mut dyn Atlas, fi: usize, gi: u16, raster: f32, outline: f32) -> Option<Glyph> {
        let ol = (outline * 4.0).round() as u64;
        let key = (fi as u64) << 56 | ol << 40 | ((raster * 2.0) as u64) << 16 | gi as u64;
        if let Some(g) = self.glyphs.get(&key) {
            return (g.w > 0.0).then_some(*g);
        }
        let (m, cov) = self.fonts[fi].font.rasterize_indexed(gi, raster);
        let (mut w, mut h, mut cov) = (m.width, m.height, cov);
        let (mut ox, mut oy) = (m.xmin as f32, -(m.height as f32 + m.ymin as f32));
        if w > 0 && h > 0 && ol > 0 {
            let r = (ol as f32 / 4.0).ceil() as usize + 1;
            cov = dilate(&cov, w, h, ol as f32 / 4.0, r);
            (w, h) = (w + 2 * r, h + 2 * r);
            (ox, oy) = (ox - r as f32, oy - r as f32);
        }
        if w == 0 || h == 0 {
            self.glyphs.insert(key, Glyph { page: 0, uv: Uv::FULL, w: 0.0, h: 0.0, ox: 0.0, oy: 0.0 });
            return None;
        }
        let (page, x, y) = self.alloc(gfx, w as u32, h as u32)?;
        let size = self.page_size;
        let p = &mut self.pages[page];
        for row in 0..h {
            let o = (((y as usize + row) * size as usize) + x as usize) * 4;
            for (col, &a) in cov[row * w..(row + 1) * w].iter().enumerate() {
                p.rgba[o + col * 4..o + col * 4 + 4].copy_from_slice(&[a, a, a, a]);
            }
        }
        let (x1, y1) = (x + w as u32, y + h as u32);
        p.dirty = Some(match p.dirty {
            Some((a, b, c, d)) => (a.min(x), b.min(y), c.max(x1), d.max(y1)),
            None => (x, y, x1, y1),
        });
        let g = Glyph { page: page as u16, uv: Uv::from_px(x, y, w as u32, h as u32, size, size), w: w as f32, h: h as f32, ox, oy };
        self.glyphs.insert(key, g);
        Some(g)
    }

    /// Room for a `w` x `h` bitmap: an existing page, a new page, or the least recently used
    /// page cleared (its glyphs are dropped from the cache).
    fn alloc(&mut self, gfx: &mut dyn Atlas, w: u32, h: u32) -> Option<(usize, u32, u32)> {
        if w + 2 > self.page_size || h + 2 > self.page_size {
            return None;
        }
        for (i, p) in self.pages.iter_mut().enumerate() {
            if let Some((x, y)) = p.packer.alloc(w, h) {
                return Some((i, x, y));
            }
        }
        let size = self.page_size;
        // Sprites already in this frame keep pointing at the pages they were drawn from, so
        // clearing one of those would change text on screen. When a frame needs more than
        // the limit, go past it (up to twice) instead. Frame 0: used outside the frame loop.
        let now = (self.now)();
        let busy = now > 0 && self.pages.iter().all(|p| p.frame == now);
        if self.pages.len() >= self.max_pages && busy {
            static ONCE: std::sync::Once = std::sync::Once::new();
            ONCE.call_once(|| crate::log::warn(format!("[text] one frame fills {} glyph pages; raise Text::with_pages", self.pages.len())));
        }
        let i = if self.pages.len() < self.max_pages || busy && self.pages.len() < self.max_pages * 2 {
            let rgba = vec![0u8; (size * size * 4) as usize];
            let tex = gfx.create(size, &rgba);
            self.pages.push(Page { tex: Some(tex), rgba, packer: ShelfPacker::with_pad(size, size, 1), dirty: None, used: self.clock, frame: now });
            self.pages.len() - 1
        } else {
            let i = (0..self.pages.len()).min_by_key(|&i| self.pages[i].used).unwrap_or(0);
            if self.pages[i].used == self.clock {
                eprintln!("[text] glyph pages full within one draw; raise Text::with_pages");
            }
            let p = &mut self.pages[i];
            p.rgba.fill(0);
            p.packer = ShelfPacker::with_pad(size, size, 1);
            p.dirty = Some((0, 0, size, size));
            self.glyphs.retain(|_, g| g.page as usize != i);
            i
        };
        let (x, y) = self.pages[i].packer.alloc(w, h)?;
        Some((i, x, y))
    }

    fn touch(&mut self, page: u16) {
        let p = &mut self.pages[page as usize];
        p.used = self.clock;
        p.frame = (self.now)();
    }

    fn upload(&mut self, gfx: &mut dyn Atlas) {
        for p in &mut self.pages {
            if let (Some(t), Some((x0, y0, x1, y1))) = (p.tex, p.dirty.take()) {
                gfx.upload(t, &p.rgba, (x0, y0, x1 - x0, y1 - y0));
            }
        }
    }

    /// Break `s` into lines in `self.lines`; returns how many.
    fn layout(&mut self, s: &str, st: &Style) -> usize {
        self.lines.clear();
        let fi = st.font.0 as usize;
        let px = st.px;
        let track = st.tracking * st.px;
        let max = st.max_width.unwrap_or(f32::INFINITY);
        let cache = st.max_width.is_some() || s.len() >= CACHE_MIN_LEN;
        let key = (st.font.0, st.px.to_bits(), st.tracking.to_bits(), st.max_width.map_or(u32::MAX, f32::to_bits));
        let hash = cache.then(|| {
            use std::hash::BuildHasher;
            Fx::default().hash_one((s, key))
        });
        if let Some(c) = hash.and_then(|h| self.layouts.get(&h)).filter(|c| c.key == key && c.text == s) {
            self.lines.extend_from_slice(&c.lines);
            return self.lines.len();
        }
        let mut para = 0;
        for p in s.split('\n') {
            let (ps, pe) = (para, para + p.len());
            para = pe + 1;
            self.wrap_paragraph(fi, s, ps, pe, px, track, max);
        }
        if let Some(h) = hash {
            if self.layouts.len() >= CACHE_MAX {
                self.layouts.clear();
            }
            self.layouts.insert(h, CachedLayout { text: s.to_string(), key, lines: self.lines.clone() });
        }
        self.lines.len()
    }

    /// Width of `s` at `px` and its last glyph, continuing from glyph `prev` (kerned against
    /// it when it's from the same font).
    fn run(&mut self, fi: usize, s: &str, prev: Option<(usize, u16)>, px: f32, track: f32) -> (f32, Option<(usize, u16)>) {
        #[cfg(feature = "shaping")]
        if needs_shaping(s) {
            let mut w = 0.0;
            for (font, glyphs, _) in self.shape_line(fi, s) {
                let scale = px / self.fonts[font].upem;
                w += glyphs.iter().map(|g| g.1 * scale + track).sum::<f32>();
            }
            return (w, None);
        }
        let (mut w, mut prev) = (0.0, prev);
        for c in s.chars() {
            let c = if c == '\t' { ' ' } else { c };
            if c.is_control() {
                continue;
            }
            let (f, gi, adv) = self.glyph_for(fi, c);
            let scale = px / self.fonts[f].upem;
            if let Some((pf, p)) = prev {
                if pf == f {
                    w += self.fonts[f].kern(p, gi) * scale;
                }
            }
            w += adv * scale + track;
            prev = Some((f, gi));
        }
        (w, prev)
    }

    fn wrap_paragraph(&mut self, fi: usize, s: &str, ps: usize, pe: usize, scale: f32, track: f32, max: f32) {
        let text = &s[ps..pe];
        if max.is_infinite() {
            let end = ps + text.trim_end().len();
            let (w, _) = self.run(fi, &s[ps..end], None, scale, track);
            self.lines.push(Line { start: ps, end, w });
            return;
        }
        // Greedy: words are runs of non-spaces; a line ends at the last word that fits.
        let mut line_start = ps;
        let mut line_end = ps; // end of the last word on the line
        let mut line_w = 0.0f32;
        let mut last: Option<(usize, u16)> = None;
        let mut has_word = false;
        let mut i = ps;
        // Leading spaces of a paragraph are kept as indentation.
        let lead = text.len() - text.trim_start_matches(' ').len();
        if lead > 0 {
            let (w, l) = self.run(fi, &s[ps..ps + lead], None, scale, track);
            line_w = w;
            last = l;
            line_end = ps + lead;
            i = ps + lead;
        }
        while i < pe {
            let ws = i + s[i..pe].len() - s[i..pe].trim_start_matches(' ').len();
            if ws >= pe {
                break;
            }
            let we = s[ws..pe].find(' ').map_or(pe, |o| ws + o);
            // Width if this word joins the line (with the spaces before it).
            let (add, l) = self.run(fi, &s[line_end..we], last, scale, track);
            if line_w + add <= max || (!has_word && line_end == line_start) {
                if line_w + add > max {
                    // A word wider than the line on its own: break it between letters.
                    self.break_word(fi, s, line_start, we, scale, track, max, &mut line_start, &mut line_w, &mut last);
                    line_end = we;
                } else {
                    line_w += add;
                    last = l;
                    line_end = we;
                }
                has_word = true;
            } else {
                self.lines.push(Line { start: line_start, end: line_end, w: line_w });
                line_start = ws;
                let (w, l) = self.run(fi, &s[ws..we], None, scale, track);
                if w > max {
                    line_w = 0.0;
                    last = None;
                    self.break_word(fi, s, ws, we, scale, track, max, &mut line_start, &mut line_w, &mut last);
                } else {
                    line_w = w;
                    last = l;
                }
                line_end = we;
                has_word = true;
            }
            i = we;
        }
        self.lines.push(Line { start: line_start, end: line_end, w: line_w });
    }

    /// Split `s[a..b]` (one word) into lines no wider than `max`; the last piece stays open
    /// as the current line (`line_start`, `line_w`, `last`).
    fn break_word(&mut self, fi: usize, s: &str, a: usize, b: usize, scale: f32, track: f32, max: f32, line_start: &mut usize, line_w: &mut f32, last: &mut Option<(usize, u16)>) {
        let mut start = a;
        let mut w = 0.0;
        let mut prev = None;
        for (o, c) in s[a..b].char_indices() {
            let at = a + o;
            let (cw, l) = self.run(fi, c.encode_utf8(&mut [0; 4]), prev, scale, track);
            if w + cw > max && at > start {
                self.lines.push(Line { start, end: at, w });
                start = at;
                let (cw, l) = self.run(fi, c.encode_utf8(&mut [0; 4]), None, scale, track);
                w = cw;
                prev = l;
            } else {
                w += cw;
                prev = l;
            }
        }
        *line_start = start;
        *line_w = w;
        *last = prev;
    }
}

#[cfg(feature = "shaping")]
impl Text {
    /// One line in visual order: its bidi runs, left to right, each shaped with the first
    /// of the font and its fallbacks that has the run's first letter. Glyphs in font units.
    fn shape_line(&mut self, fi: usize, s: &str) -> Vec<(usize, Vec<(u16, f32, f32, f32)>, bool)> {
        let bidi = unicode_bidi::BidiInfo::new(s, None);
        let mut out = Vec::new();
        for para in &bidi.paragraphs {
            let (levels, runs) = bidi.visual_runs(para, para.range.clone());
            for run in runs {
                let rtl = levels[run.start].is_rtl();
                let text = &s[run];
                let first = text.chars().find(|c| !c.is_whitespace() && !c.is_ascii_punctuation()).unwrap_or(' ');
                let font = self.glyph_for(fi, first).0;
                let glyphs = self.shape_run(font, text, rtl);
                out.push((font, glyphs, rtl));
            }
        }
        out
    }

    /// Shape one run (cached by font, text and direction).
    fn shape_run(&mut self, font: usize, text: &str, rtl: bool) -> Vec<(u16, f32, f32, f32)> {
        use std::hash::BuildHasher;
        let key = Fx::default().hash_one((font, text, rtl));
        if let Some(r) = self.shaped.get(&key).filter(|r| r.font == font && r.rtl == rtl && r.text == text) {
            return r.glyphs.clone();
        }
        let glyphs = match rustybuzz::Face::from_slice(&self.fonts[font].bytes, 0) {
            Some(face) => {
                let mut buf = rustybuzz::UnicodeBuffer::new();
                buf.push_str(text);
                buf.guess_segment_properties();
                buf.set_direction(if rtl { rustybuzz::Direction::RightToLeft } else { rustybuzz::Direction::LeftToRight });
                let shaped = rustybuzz::shape(&face, &[], buf);
                shaped.glyph_infos().iter().zip(shaped.glyph_positions()).map(|(i, p)| (i.glyph_id as u16, p.x_advance as f32, p.x_offset as f32, p.y_offset as f32)).collect()
            }
            None => Vec::new(),
        };
        if self.shaped.len() >= CACHE_MAX {
            self.shaped.clear();
        }
        self.shaped.insert(key, ShapedRun { font, text: text.to_string(), rtl, glyphs: glyphs.clone() });
        glyphs
    }
}

/// Text that needs bidi or OpenType shaping: Hebrew, Arabic, Syriac, Thaana, the Indic
/// scripts, Thai, Lao, Tibetan, Myanmar, Khmer, combining marks, and the presentation forms.
/// Everything else keeps the faster per-character path (and its pixels).
#[cfg(feature = "shaping")]
fn needs_shaping(s: &str) -> bool {
    s.chars().any(|c| matches!(c as u32, 0x0300..=0x036F | 0x0590..=0x08FF | 0x0900..=0x0DFF | 0x0E00..=0x0FFF | 0x1000..=0x109F | 0x1780..=0x17FF | 0x200C..=0x200F | 0x202A..=0x202E | 0x2066..=0x2069 | 0xFB1D..=0xFDFF | 0xFE70..=0xFEFF))
}

/// Grow coverage by `width` pixels (anti-aliased disc), padding the bitmap by `r` on each side.
fn dilate(cov: &[u8], w: usize, h: usize, width: f32, r: usize) -> Vec<u8> {
    let (ow, oh) = (w + 2 * r, h + 2 * r);
    let ri = r as i32;
    // Kernel weights: 1 inside the radius, fading over the last pixel.
    let mut kernel = Vec::new();
    for dy in -ri..=ri {
        for dx in -ri..=ri {
            let d = ((dx * dx + dy * dy) as f32).sqrt();
            // A source pixel covers +-0.5 around its centre, so the grown edge is width + 0.5
            // out; the weight is that edge's coverage of this pixel.
            let k = (width + 1.0 - d).clamp(0.0, 1.0);
            if k > 0.0 {
                kernel.push((dx, dy, k));
            }
        }
    }
    let mut out = vec![0u8; ow * oh];
    for y in 0..oh as i32 {
        for x in 0..ow as i32 {
            let mut best = 0.0f32;
            for &(dx, dy, k) in &kernel {
                let (sx, sy) = (x - ri + dx, y - ri + dy);
                if sx >= 0 && sy >= 0 && (sx as usize) < w && (sy as usize) < h {
                    let v = cov[sy as usize * w + sx as usize] as f32 * k;
                    if v > best {
                        best = v;
                    }
                }
            }
            out[y as usize * ow + x as usize] = best as u8;
        }
    }
    out
}

/// FxHash (rustc's): glyph and kerning keys are small integers, which SipHash is slow for.
#[derive(Default, Clone, Copy)]
struct FxHasher(u64);

impl Hasher for FxHasher {
    fn write(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.write_u64(b as u64);
        }
    }
    fn write_u32(&mut self, v: u32) {
        self.write_u64(v as u64);
    }
    fn write_u64(&mut self, v: u64) {
        self.0 = (self.0.rotate_left(5) ^ v).wrapping_mul(0x51_7c_c1_b7_27_22_0a_95);
    }
    fn finish(&self) -> u64 {
        self.0
    }
}

type Fx = BuildHasherDefault<FxHasher>;

#[cfg(test)]
mod tests {
    use super::*;

    /// A font to test with: `PK_TEST_FONT`, else one of macOS's (not shipped with Palmkiln).
    fn font_bytes() -> Option<Vec<u8>> {
        let candidates = [
            std::env::var("PK_TEST_FONT").unwrap_or_default(),
            "/System/Library/Fonts/Supplemental/Arial.ttf".into(),
            "/System/Library/Fonts/Supplemental/Verdana.ttf".into(),
            "/Library/Fonts/Arial Unicode.ttf".into(),
        ];
        candidates.iter().filter(|p| !p.is_empty()).find_map(|p| std::fs::read(p).ok())
    }

    struct FakeAtlas {
        created: u32,
        uploads: Vec<(u32, u32, u32, u32)>,
    }

    impl Atlas for FakeAtlas {
        fn create(&mut self, _size: u32, _rgba: &[u8]) -> TexId {
            self.created += 1;
            TexId(100 + self.created)
        }
        fn upload(&mut self, _tex: TexId, _rgba: &[u8], rect: (u32, u32, u32, u32)) {
            self.uploads.push(rect);
        }
    }

    fn setup() -> Option<(Text, FontId)> {
        let Some(bytes) = font_bytes() else {
            eprintln!("no test font found; set PK_TEST_FONT");
            return None;
        };
        let mut t = Text::new();
        let f = t.add_font(&bytes).unwrap();
        Some((t, f))
    }

    #[test]
    fn wraps_at_spaces_and_newlines() {
        let Some((mut t, f)) = setup() else { return };
        let st = Style::new(f, 20.0);
        let one = t.measure("hello world", &st);
        assert_eq!(one.lines, 1);
        let hello = t.measure("hello", &st).w;
        // Wrap just wider than "hello": two lines.
        let b = t.measure("hello hello", &st.wrap(hello + 1.0));
        assert_eq!(b.lines, 2);
        assert!(b.w <= hello + 1.0);
        assert_eq!(t.measure("a\nb\n\nc", &st).lines, 4);
        // Trailing spaces don't count.
        assert_eq!(t.measure("hello   ", &st).w, hello);
        // A word longer than the width breaks between letters, every piece fits.
        let long = t.measure("abcdefghijklmnopqrstuvwxyz", &st.wrap(60.0));
        assert!(long.lines >= 3 && long.w <= 60.0, "{long:?}");
        let lh = t.metrics(f, 20.0).line_height;
        assert!((t.measure("a\nb", &st.line_height(1.5)).h - 3.0 * lh).abs() < 1e-3);
    }

    #[test]
    fn kerning_tightens_av() {
        let Some((mut t, f)) = setup() else { return };
        let st = Style::new(f, 100.0);
        let av = t.measure("AV", &st).w;
        let sum = t.measure("A", &st).w + t.measure("V", &st).w;
        assert!(av < sum, "AV {av} vs A+V {sum}");
    }

    #[test]
    fn gpos_kerning_in_google_fonts() {
        // Hivebreakers' fonts when present (local only): kerning only in GPOS.
        let dir = std::path::Path::new(&std::env::var("HOME").unwrap_or_default()).join("Desktop/Hivebreakers/assets/fonts");
        for name in ["cinzel.ttf", "noto_sans_display.ttf"] {
            let Ok(bytes) = std::fs::read(dir.join(name)) else { continue };
            let mut t = Text::new();
            let t0 = std::time::Instant::now();
            let f = t.add_font(&bytes).unwrap();
            eprintln!("{name}: {} KB loaded in {:.1} ms", bytes.len() / 1024, t0.elapsed().as_secs_f64() * 1000.0);
            assert!(!t.fonts[0].kern_lookups.is_empty(), "{name}: GPOS kern lookups");
            let st = Style::new(f, 100.0);
            let av = t.measure("AV", &st).w;
            let sum = t.measure("A", &st).w + t.measure("V", &st).w;
            assert!(av < sum - 2.0, "{name}: AV {av} vs {sum}");
        }
    }

    #[test]
    fn draws_into_pages_and_restores_the_layer() {
        let Some((mut t, f)) = setup() else { return };
        let mut atlas = FakeAtlas { created: 0, uploads: Vec::new() };
        let mut frame = Frame::default();
        frame.layer(TexId(7), Cam::Ui);
        let st = Style::new(f, 32.0).shadow(2.0, 2.0, Rgba::BLACK).outline(2.0, Rgba::BLACK).color(Rgba::WHITE);
        let b = t.draw_on(&mut atlas, &mut frame, "Hi there", 10.0, 10.0, &st);
        assert_eq!(b.quads, 3 * 7, "three passes of 7 glyphs");
        assert_eq!(atlas.created, 1);
        assert_eq!(atlas.uploads.len(), 1);
        assert_eq!(frame.batches.last().unwrap().tex, TexId(7));
        // Cached: drawing again uploads nothing.
        t.draw_on(&mut atlas, &mut frame, "Hi there", 10.0, 50.0, &st);
        assert_eq!(atlas.uploads.len(), 1);
        // Centre alignment puts the line's middle on x.
        let mut f2 = Frame::default();
        let c = t.draw_on(&mut atlas, &mut f2, "Hi", 200.0, 0.0, &Style::new(f, 32.0).align(Align::Center));
        let (l, r) = f2.sprites.iter().fold((f32::MAX, f32::MIN), |(l, r), s| (l.min(s.pos[0] - s.size[0] / 2.0), r.max(s.pos[0] + s.size[0] / 2.0)));
        assert!((((l + r) / 2.0) - 200.0).abs() < c.w * 0.2, "{l} {r}");
    }

    #[test]
    fn pages_grow_then_reuse_the_oldest() {
        let Some(bytes) = font_bytes() else { return };
        let mut t = Text::with_pages(128, 2);
        t.now = || 0;
        let f = t.add_font(&bytes).unwrap();
        let mut atlas = FakeAtlas { created: 0, uploads: Vec::new() };
        let mut frame = Frame::default();
        for px in [40.0, 41.0, 42.0, 43.0, 44.0, 45.0] {
            t.draw_on(&mut atlas, &mut frame, "ABCDEFGHIJ", 0.0, 0.0, &Style::new(f, px));
        }
        assert_eq!(atlas.created, 2);
        assert_eq!(t.pages.len(), 2);
        // Every cached glyph still points at the right page area (no stale entries).
        assert!(t.glyphs.values().all(|g| (g.page as usize) < 2));
        // Within one frame of the game no page it drew from is cleared: it goes past the limit.
        thread_local!(static FRAME: std::cell::Cell<u64> = const { std::cell::Cell::new(1) });
        let mut t = Text::with_pages(128, 1);
        t.now = || FRAME.with(|f| f.get());
        let f = t.add_font(&bytes).unwrap();
        t.draw_on(&mut atlas, &mut frame, "ABCDEFGHIJ", 0.0, 0.0, &Style::new(f, 40.0));
        let first: Vec<u8> = t.pages[0].rgba.clone();
        t.draw_on(&mut atlas, &mut frame, "KLMNOPQRST", 0.0, 0.0, &Style::new(f, 40.0));
        assert_eq!(t.pages.len(), 2);
        assert!(first.iter().zip(&t.pages[0].rgba).all(|(a, b)| *a == 0 || a == b), "what the first string drew is still there");
        // The next frame may reuse them.
        FRAME.with(|f| f.set(2));
        t.draw_on(&mut atlas, &mut frame, "0123456789", 0.0, 0.0, &Style::new(f, 44.0));
        assert_eq!(t.pages.len(), 2);
    }

    #[test]
    fn two_thousand_glyphs_a_frame_are_cheap() {
        let Some((mut t, f)) = setup() else { return };
        let mut atlas = FakeAtlas { created: 0, uploads: Vec::new() };
        let mut frame = Frame::default();
        let para = "The quick brown fox jumps over the lazy dog, 0123456789 times. ";
        let st = Style::new(f, 28.0).wrap(900.0).shadow(1.0, 1.0, Rgba::BLACK);
        let s: String = para.repeat(20); // ~1,050 glyphs, two passes
        t.draw_on(&mut atlas, &mut frame, &s, 0.0, 0.0, &st); // warm the cache
        let runs = 50;
        let t0 = std::time::Instant::now();
        let mut quads = 0;
        for _ in 0..runs {
            frame.reset();
            quads = t.draw_on(&mut atlas, &mut frame, &s, 0.0, 0.0, &st).quads;
        }
        let ms = t0.elapsed().as_secs_f64() * 1000.0 / runs as f64;
        eprintln!("text: {quads} glyph quads laid out and emitted in {ms:.3} ms");
        assert!(quads >= 1800);
        assert!(ms < 2.0, "{ms} ms");
    }

    #[test]
    fn outline_dilates() {
        let cov = vec![255u8];
        let out = dilate(&cov, 1, 1, 1.0, 2);
        assert_eq!(out.len(), 25);
        assert_eq!(out[2 * 5 + 2], 255);
        assert_eq!(out[2 * 5 + 3], 255);
        // Diagonal neighbour at 1.41: partly covered; corner at 2.83: empty.
        assert!(out[6] > 100 && out[6] < 255);
        assert_eq!(out[0], 0);
    }

    #[test]
    fn fallback_fonts_draw_what_the_first_lacks() {
        let Some((mut t, f)) = setup() else { return };
        let Ok(cjk) = std::fs::read("/System/Library/Fonts/Hiragino Sans GB.ttc") else { return };
        let c = t.add_font(&cjk).expect("the first face of a collection");
        assert!(!t.has_glyph(f, '日') && !t.can_draw(f, '日'));
        let st = Style::new(f, 24.0);
        let before = t.measure("Day 日本", &st).w;
        t.set_fallbacks(f, &[c]);
        assert!(t.can_draw(f, '日'));
        let after = t.measure("Day 日本", &st).w;
        assert!(after != before, "the fallback's advances are used: {before} -> {after}");
        let mut atlas = FakeAtlas { created: 0, uploads: Vec::new() };
        let mut frame = Frame::default();
        let b = t.draw_on(&mut atlas, &mut frame, "Day 日本", 0.0, 0.0, &st);
        assert_eq!(b.quads, 5, "D, a, y and two CJK glyphs");
    }

    #[test]
    fn wrapped_layouts_are_cached_and_match() {
        let Some((mut t, f)) = setup() else { return };
        let st = Style::new(f, 18.0).wrap(200.0);
        let para = "The walls are holding, barely. Every night more of them come out of the dark, and every morning there are fewer of us to fix what they broke.";
        let a = t.measure(para, &st);
        assert_eq!(t.layouts.len(), 1);
        let b = t.measure(para, &st);
        assert_eq!((a.w, a.h, a.lines), (b.w, b.h, b.lines));
        // A different width is another layout; short unwrapped text isn't cached.
        t.measure(para, &st.wrap(120.0));
        t.measure("42", &Style::new(f, 18.0));
        assert_eq!(t.layouts.len(), 2);
    }

    #[cfg(feature = "shaping")]
    #[test]
    fn arabic_joins_and_right_to_left_runs_reorder() {
        let Some((mut t, latin)) = setup() else { return };
        let Ok(bytes) = std::fs::read("/System/Library/Fonts/SFArabic.ttf") else { return };
        let ar = t.add_font(&bytes).expect("SF Arabic");
        t.set_fallbacks(latin, &[ar]);
        // "Salam": four letters that join; shaping picks their joined forms.
        let word = "سلام";
        let isolated: Vec<u16> = word.chars().map(|c| t.glyph_for(ar.0 as usize, c).1).collect();
        let runs = t.shape_line(ar.0 as usize, word);
        assert_eq!(runs.len(), 1);
        let (font, glyphs, rtl) = &runs[0];
        assert!(*rtl && *font == ar.0 as usize);
        let shaped: Vec<u16> = glyphs.iter().map(|g| g.0).collect();
        assert_ne!(shaped, isolated, "joined forms differ from the isolated ones");
        // Glyphs come in visual order: the first letter (rightmost) is last.
        let mut rev = isolated.clone();
        rev.reverse();
        assert_ne!(shaped, rev);
        // A mixed line: the Latin run on the left, then the Arabic run (in whichever of the
        // two fonts has Arabic first: macOS's Arial does).
        let mixed = t.shape_line(latin.0 as usize, "Hi سلام");
        assert_eq!(mixed.len(), 2);
        assert!(!mixed[0].2 && mixed[1].2);
        assert_eq!(mixed[0].0, latin.0 as usize);
        // Measured and drawn through the same shaping.
        let st = Style::new(latin, 24.0);
        let w = t.measure(word, &st).w;
        assert!(w > 10.0);
        let mut atlas = FakeAtlas { created: 0, uploads: Vec::new() };
        let mut frame = Frame::default();
        let b = t.draw_on(&mut atlas, &mut frame, word, 0.0, 0.0, &st);
        assert_eq!(b.quads as usize, glyphs.len());
        // Latin text keeps the per-character path.
        assert!(!needs_shaping("Hello, world"));
    }
}
