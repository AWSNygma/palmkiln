//! 5x7 bitmap font baked into the atlas. Uppercase-only by design (text is
//! upper-cased on draw). Rendered with nearest filtering at integer scales so it
//! stays crisp on Retina screens.

use crate::image::{Col, Image, ShelfPacker};
use crate::sprite::{Frame, Rgba, Uv};

const GLYPHS: &[(char, [u8; 7])] = &[
    ('A', [0b01110, 0b10001, 0b10001, 0b11111, 0b10001, 0b10001, 0b10001]),
    ('B', [0b11110, 0b10001, 0b10001, 0b11110, 0b10001, 0b10001, 0b11110]),
    ('C', [0b01110, 0b10001, 0b10000, 0b10000, 0b10000, 0b10001, 0b01110]),
    ('D', [0b11110, 0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b11110]),
    ('E', [0b11111, 0b10000, 0b10000, 0b11110, 0b10000, 0b10000, 0b11111]),
    ('F', [0b11111, 0b10000, 0b10000, 0b11110, 0b10000, 0b10000, 0b10000]),
    ('G', [0b01110, 0b10001, 0b10000, 0b10111, 0b10001, 0b10001, 0b01111]),
    ('H', [0b10001, 0b10001, 0b10001, 0b11111, 0b10001, 0b10001, 0b10001]),
    ('I', [0b01110, 0b00100, 0b00100, 0b00100, 0b00100, 0b00100, 0b01110]),
    ('J', [0b00111, 0b00010, 0b00010, 0b00010, 0b00010, 0b10010, 0b01100]),
    ('K', [0b10001, 0b10010, 0b10100, 0b11000, 0b10100, 0b10010, 0b10001]),
    ('L', [0b10000, 0b10000, 0b10000, 0b10000, 0b10000, 0b10000, 0b11111]),
    ('M', [0b10001, 0b11011, 0b10101, 0b10101, 0b10001, 0b10001, 0b10001]),
    ('N', [0b10001, 0b10001, 0b11001, 0b10101, 0b10011, 0b10001, 0b10001]),
    ('O', [0b01110, 0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b01110]),
    ('P', [0b11110, 0b10001, 0b10001, 0b11110, 0b10000, 0b10000, 0b10000]),
    ('Q', [0b01110, 0b10001, 0b10001, 0b10001, 0b10101, 0b10010, 0b01101]),
    ('R', [0b11110, 0b10001, 0b10001, 0b11110, 0b10100, 0b10010, 0b10001]),
    ('S', [0b01111, 0b10000, 0b10000, 0b01110, 0b00001, 0b00001, 0b11110]),
    ('T', [0b11111, 0b00100, 0b00100, 0b00100, 0b00100, 0b00100, 0b00100]),
    ('U', [0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b01110]),
    ('V', [0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b01010, 0b00100]),
    ('W', [0b10001, 0b10001, 0b10001, 0b10101, 0b10101, 0b10101, 0b01010]),
    ('X', [0b10001, 0b10001, 0b01010, 0b00100, 0b01010, 0b10001, 0b10001]),
    ('Y', [0b10001, 0b10001, 0b10001, 0b01010, 0b00100, 0b00100, 0b00100]),
    ('Z', [0b11111, 0b00001, 0b00010, 0b00100, 0b01000, 0b10000, 0b11111]),
    ('0', [0b01110, 0b10001, 0b10011, 0b10101, 0b11001, 0b10001, 0b01110]),
    ('1', [0b00100, 0b01100, 0b00100, 0b00100, 0b00100, 0b00100, 0b01110]),
    ('2', [0b01110, 0b10001, 0b00001, 0b00010, 0b00100, 0b01000, 0b11111]),
    ('3', [0b11111, 0b00010, 0b00100, 0b00010, 0b00001, 0b10001, 0b01110]),
    ('4', [0b00010, 0b00110, 0b01010, 0b10010, 0b11111, 0b00010, 0b00010]),
    ('5', [0b11111, 0b10000, 0b11110, 0b00001, 0b00001, 0b10001, 0b01110]),
    ('6', [0b00110, 0b01000, 0b10000, 0b11110, 0b10001, 0b10001, 0b01110]),
    ('7', [0b11111, 0b00001, 0b00010, 0b00100, 0b01000, 0b01000, 0b01000]),
    ('8', [0b01110, 0b10001, 0b10001, 0b01110, 0b10001, 0b10001, 0b01110]),
    ('9', [0b01110, 0b10001, 0b10001, 0b01111, 0b00001, 0b00010, 0b01100]),
    ('.', [0b00000, 0b00000, 0b00000, 0b00000, 0b00000, 0b01100, 0b01100]),
    (',', [0b00000, 0b00000, 0b00000, 0b00000, 0b01100, 0b00100, 0b01000]),
    (':', [0b00000, 0b01100, 0b01100, 0b00000, 0b01100, 0b01100, 0b00000]),
    ('!', [0b00100, 0b00100, 0b00100, 0b00100, 0b00100, 0b00000, 0b00100]),
    ('?', [0b01110, 0b10001, 0b00001, 0b00010, 0b00100, 0b00000, 0b00100]),
    ('-', [0b00000, 0b00000, 0b00000, 0b11111, 0b00000, 0b00000, 0b00000]),
    ('+', [0b00000, 0b00100, 0b00100, 0b11111, 0b00100, 0b00100, 0b00000]),
    ('/', [0b00001, 0b00010, 0b00010, 0b00100, 0b01000, 0b01000, 0b10000]),
    ('(', [0b00010, 0b00100, 0b01000, 0b01000, 0b01000, 0b00100, 0b00010]),
    (')', [0b01000, 0b00100, 0b00010, 0b00010, 0b00010, 0b00100, 0b01000]),
    ('%', [0b11000, 0b11001, 0b00010, 0b00100, 0b01000, 0b10011, 0b00011]),
    ('\'', [0b00100, 0b00100, 0b01000, 0b00000, 0b00000, 0b00000, 0b00000]),
    ('x', [0b00000, 0b00000, 0b10001, 0b01010, 0b00100, 0b01010, 0b10001]),
    ('>', [0b01000, 0b00100, 0b00010, 0b00001, 0b00010, 0b00100, 0b01000]),
    ('<', [0b00010, 0b00100, 0b01000, 0b10000, 0b01000, 0b00100, 0b00010]),
    ('=', [0b00000, 0b00000, 0b11111, 0b00000, 0b11111, 0b00000, 0b00000]),
    ('#', [0b01010, 0b01010, 0b11111, 0b01010, 0b11111, 0b01010, 0b01010]),
    ('*', [0b00000, 0b00100, 0b10101, 0b01110, 0b10101, 0b00100, 0b00000]),
];

/// Pixels per font dot in the atlas.
const BAKE: u32 = 2;
pub const GLYPH_W: f32 = 5.0;
pub const GLYPH_H: f32 = 7.0;
/// Advance in font dots (glyph + 1 dot spacing).
pub const ADVANCE: f32 = 6.0;

pub struct Font {
    uvs: [Option<Uv>; 128],
}

impl Font {
    /// Bake glyphs into `atlas` using `packer`.
    pub fn bake(atlas: &mut Image, packer: &mut ShelfPacker) -> Font {
        let mut uvs = [None; 128];
        // Each glyph cell includes a 1px transparent border so nearest sampling
        // at fractional positions never picks up a neighbour.
        let gw = 5 * BAKE;
        let gh = 7 * BAKE;
        for &(ch, rows) in GLYPHS {
            let (x, y) = packer.alloc(gw, gh).expect("atlas full (font)");
            for (ry, bits) in rows.iter().enumerate() {
                for rx in 0..5 {
                    if bits & (1 << (4 - rx)) != 0 {
                        for sy in 0..BAKE {
                            for sx in 0..BAKE {
                                atlas.set((x + rx * BAKE + sx) as i32, (y + ry as u32 * BAKE + sy) as i32, Col(1.0, 1.0, 1.0, 1.0));
                            }
                        }
                    }
                }
            }
            uvs[ch as usize] = Some(Uv::from_px(x, y, gw, gh, atlas.w, atlas.h));
        }
        Font { uvs }
    }

    /// Use another atlas face while retaining the logical advance, case folding
    /// and line height used to lay out text and its surrounding controls.
    pub fn from_cells(cells: impl IntoIterator<Item=(char,Uv)>) -> Font {
        let mut uvs = [None; 128];
        for (c, uv) in cells {
            assert!(c.is_ascii() && uvs[c as usize].replace(uv).is_none());
        }
        Font { uvs }
    }

    pub fn glyph(&self, c: char) -> Option<Uv> {
        let c = if c.is_ascii_lowercase() && c != 'x' { c.to_ascii_uppercase() } else { c };
        if (c as u32) < 128 {
            self.uvs[c as usize]
        } else {
            None
        }
    }

    /// Width in pixels of `text` at `dot` pixels per font dot.
    pub fn measure(&self, text: &str, dot: f32) -> f32 {
        let n = text.chars().count() as f32;
        if n == 0.0 {
            0.0
        } else {
            (n * ADVANCE - 1.0) * dot
        }
    }

    pub fn height(dot: f32) -> f32 {
        GLYPH_H * dot
    }

    /// Draw text with its top-left at (x, y). Returns the end x.
    pub fn draw(&self, frame: &mut Frame, text: &str, x: f32, y: f32, dot: f32, color: Rgba) -> f32 {
        if frame.record_text {
            frame.note_text(text, x, y, self.measure(text, dot), Self::height(dot));
        }
        self.glyphs(frame, text, x, y, dot, color)
    }

    /// The glyph quads, without recording the text (shadow passes).
    fn glyphs(&self, frame: &mut Frame, text: &str, x: f32, y: f32, dot: f32, color: Rgba) -> f32 {
        let mut cx = x;
        for c in text.chars() {
            if let Some(uv) = self.glyph(c) {
                frame.rect(cx.round(), y.round(), GLYPH_W * dot, GLYPH_H * dot, uv, color);
            }
            cx += ADVANCE * dot;
        }
        cx
    }

    /// Draw with a 1-dot drop shadow for legibility over the map.
    pub fn draw_shadowed(&self, frame: &mut Frame, text: &str, x: f32, y: f32, dot: f32, color: Rgba) -> f32 {
        let off = (dot * 0.5).max(1.0);
        self.glyphs(frame, text, x + off, y + off, dot, Rgba::new(0, 0, 0, (color.0[3] as f32 * 0.8) as u8));
        self.draw(frame, text, x, y, dot, color)
    }

    pub fn draw_centered(&self, frame: &mut Frame, text: &str, cx: f32, cy: f32, dot: f32, color: Rgba) {
        let w = self.measure(text, dot);
        self.draw_shadowed(frame, text, cx - w * 0.5, cy - Self::height(dot) * 0.5, dot, color);
    }
}
