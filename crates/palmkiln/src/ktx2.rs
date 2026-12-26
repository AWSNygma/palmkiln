//! Textures on the CPU ([`TextureData`]: RGBA8, ASTC 4x4, BC7 and float levels) and KTX2
//! containers, the subset games ship (feature `ktx2`, which `pbr` turns on). Sprites can use
//! them through `Renderer::create_texture_data`, so a 2D game's atlases stay ASTC-compressed
//! on the GPU (4x smaller than RGBA8).
//!
//! Follows the Khronos KTX 2.0 specification
//! (<https://registry.khronos.org/KTX/specs/2.0/ktxspec.v2.html>): a 12-byte identifier, a
//! header of nine `u32`s, an index of the data format descriptor, key/value and
//! supercompression global data, then one `{offset, length, uncompressed length}` entry
//! per mip level, level 0 (the largest) first. Supported:
//!
//! - supercompression none (0) or Zstandard (2, decoded with `ruzstd`, pure Rust);
//! - `VK_FORMAT_R8G8B8A8_UNORM` / `_SRGB` (37, 43), `VK_FORMAT_ASTC_4x4_UNORM_BLOCK` /
//!   `_SRGB_BLOCK` (157, 158), `VK_FORMAT_BC7_UNORM_BLOCK` / `_SRGB_BLOCK` (145, 146),
//!   `VK_FORMAT_E5B9G9R9_UFLOAT_PACK32` (123), `VK_FORMAT_R16G16B16A16_SFLOAT` (97);
//! - 2D textures and 3D textures (one layer, one face). BasisLZ / UASTC transcoding and
//!   cube maps are not supported.


// ------------------------------------------------------------------ texture data

/// How a texture's texels are stored.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum TexelFormat {
    /// 8-bit RGBA, straight (not premultiplied) alpha.
    Rgba8,
    /// ASTC with 4x4 blocks (16 bytes per block). Needs `TEXTURE_COMPRESSION_ASTC` on the
    /// GPU (every Apple GPU since A8 and Apple silicon Macs); decoded on the CPU otherwise.
    Astc4x4,
    /// BC7 (16 bytes per 4x4 block). Uploaded only where the GPU supports BC compression.
    Bc7,
    /// Shared-exponent RGB float (`RGB9E5`), 4 bytes per texel.
    Rgb9e5,
    /// 16-bit float RGBA, 8 bytes per texel.
    Rgba16f,
}

impl TexelFormat {
    /// Bytes of one `w` x `h` level.
    pub fn level_bytes(self, w: u32, h: u32) -> usize {
        let (w, h) = (w as usize, h as usize);
        match self {
            TexelFormat::Rgba8 | TexelFormat::Rgb9e5 => w * h * 4,
            TexelFormat::Rgba16f => w * h * 8,
            TexelFormat::Astc4x4 | TexelFormat::Bc7 => w.div_ceil(4) * h.div_ceil(4) * 16,
        }
    }

    pub fn is_compressed(self) -> bool {
        matches!(self, TexelFormat::Astc4x4 | TexelFormat::Bc7)
    }
}

/// A texture on the CPU: level 0 first, then its mips.
#[derive(Clone, Debug)]
pub struct TextureData {
    pub name: String,
    pub width: u32,
    pub height: u32,
    /// 1 for 2D textures.
    pub depth: u32,
    pub format: TexelFormat,
    /// Colour data (base colour, emissive): stored with the sRGB transfer, and mips are
    /// averaged in linear light. Set from how materials use the image.
    pub srgb: bool,
    pub levels: Vec<Vec<u8>>,
}

impl TextureData {
    /// An RGBA8 texture (straight alpha) with its full mip chain.
    pub fn rgba8(name: &str, width: u32, height: u32, pixels: Vec<u8>, srgb: bool) -> TextureData {
        assert_eq!(pixels.len(), (width * height * 4) as usize, "pixel count");
        let mut t = TextureData { name: name.to_string(), width, height, depth: 1, format: TexelFormat::Rgba8, srgb, levels: vec![pixels] };
        t.rebuild_mips();
        t
    }

    /// A 1x1 texture of one colour (straight RGBA8).
    pub fn solid(rgba: [u8; 4], srgb: bool) -> TextureData {
        TextureData::rgba8("solid", 1, 1, rgba.to_vec(), srgb)
    }

    /// Number of mip levels a full chain has for this size.
    pub fn full_chain(&self) -> u32 {
        32 - self.width.max(self.height).max(1).leading_zeros()
    }

    /// Recompute every mip from level 0 (2x2 box filter; in linear light when `srgb`).
    /// Call it after painting into `levels[0]` of an RGBA8 texture. Compressed textures
    /// keep the levels they came with.
    pub fn rebuild_mips(&mut self) {
        if self.format != TexelFormat::Rgba8 || self.depth != 1 {
            return;
        }
        self.levels.truncate(1);
        let (mut w, mut h) = (self.width, self.height);
        while w > 1 || h > 1 {
            let next = downsample_rgba(self.levels.last().unwrap(), w, h, self.srgb);
            w = (w / 2).max(1);
            h = (h / 2).max(1);
            self.levels.push(next);
        }
    }

    /// The texture as RGBA8 with mips (ASTC is decoded on the CPU). `None` for formats this
    /// can't decode (BC7, float).
    pub fn to_rgba8(&self) -> Option<TextureData> {
        match self.format {
            TexelFormat::Rgba8 => Some(self.clone()),
            TexelFormat::Astc4x4 => {
                let (w, h) = (self.width, self.height);
                let mut px = vec![0u8; (w * h * 4) as usize];
                astc_decode::astc_decode(&self.levels[0][..], w, h, astc_decode::Footprint::ASTC_4X4, |x, y, c| {
                    let i = ((y * w + x) * 4) as usize;
                    px[i..i + 4].copy_from_slice(&c);
                })
                .ok()?;
                let mut t = TextureData { name: self.name.clone(), width: w, height: h, depth: 1, format: TexelFormat::Rgba8, srgb: self.srgb, levels: vec![px] };
                t.rebuild_mips();
                Some(t)
            }
            _ => None,
        }
    }

    /// Bytes of all levels.
    pub fn bytes(&self) -> usize {
        self.levels.iter().map(|l| l.len()).sum()
    }
}

/// sRGB transfer functions as tables (8-bit in, 12-bit out).
struct SrgbTables {
    to_linear: [f32; 256],
    to_srgb: Vec<u8>,
}

fn srgb_tables() -> &'static SrgbTables {
    static T: std::sync::OnceLock<SrgbTables> = std::sync::OnceLock::new();
    T.get_or_init(|| {
        let mut to_linear = [0.0; 256];
        for (i, v) in to_linear.iter_mut().enumerate() {
            *v = srgb_to_linear(i as f32 / 255.0);
        }
        let to_srgb = (0..4096).map(|i| (linear_to_srgb(i as f32 / 4095.0) * 255.0 + 0.5) as u8).collect();
        SrgbTables { to_linear, to_srgb }
    })
}

/// sRGB electro-optical transfer (IEC 61966-2-1).
pub fn srgb_to_linear(c: f32) -> f32 {
    if c <= 0.04045 { c / 12.92 } else { ((c + 0.055) / 1.055).powf(2.4) }
}

pub fn linear_to_srgb(c: f32) -> f32 {
    if c <= 0.0031308 { c * 12.92 } else { 1.055 * c.powf(1.0 / 2.4) - 0.055 }
}

/// Halve a straight-alpha RGBA8 level with a 2x2 box filter. Colour channels are weighted
/// by alpha so transparent texels don't bleed their (often black) colour into the edge.
fn downsample_rgba(src: &[u8], w: u32, h: u32, srgb: bool) -> Vec<u8> {
    let (nw, nh) = ((w / 2).max(1), (h / 2).max(1));
    let t = srgb_tables();
    let mut out = vec![0u8; (nw * nh * 4) as usize];
    for y in 0..nh {
        for x in 0..nw {
            let mut acc = [0.0f32; 4];
            let mut plain = [0.0f32; 3];
            for (dx, dy) in [(0, 0), (1, 0), (0, 1), (1, 1)] {
                let sx = (2 * x + dx).min(w - 1);
                let sy = (2 * y + dy).min(h - 1);
                let i = ((sy * w + sx) * 4) as usize;
                let a = src[i + 3] as f32 / 255.0;
                for c in 0..3 {
                    let v = if srgb { t.to_linear[src[i + c] as usize] } else { src[i + c] as f32 / 255.0 };
                    acc[c] += v * a;
                    plain[c] += v;
                }
                acc[3] += a;
            }
            let o = ((y * nw + x) * 4) as usize;
            for c in 0..3 {
                let v = if acc[3] > 1e-4 { acc[c] / acc[3] } else { plain[c] * 0.25 };
                out[o + c] = if srgb { t.to_srgb[(v.clamp(0.0, 1.0) * 4095.0 + 0.5) as usize] } else { (v * 255.0 + 0.5) as u8 };
            }
            out[o + 3] = (acc[3] * 0.25 * 255.0 + 0.5) as u8;
        }
    }
    out
}


/// What the GPU can sample directly.
#[derive(Clone, Copy, Debug, Default)]
pub struct TextureCaps {
    pub astc: bool,
    pub bc: bool,
}

impl TextureCaps {
    pub fn supports(&self, f: TexelFormat) -> bool {
        match f {
            TexelFormat::Astc4x4 => self.astc,
            TexelFormat::Bc7 => self.bc,
            _ => true,
        }
    }
}

const IDENTIFIER: [u8; 12] = [0xAB, b'K', b'T', b'X', b' ', b'2', b'0', 0xBB, b'\r', b'\n', 0x1A, b'\n'];

/// Whether `bytes` start with the KTX2 identifier.
pub fn is_ktx2(bytes: &[u8]) -> bool {
    bytes.len() >= 12 && bytes[..12] == IDENTIFIER
}

fn u32_at(b: &[u8], at: usize) -> Result<u32, String> {
    b.get(at..at + 4).map(|s| u32::from_le_bytes(s.try_into().unwrap())).ok_or_else(|| "ktx2: truncated header".to_string())
}

fn u64_at(b: &[u8], at: usize) -> Result<u64, String> {
    b.get(at..at + 8).map(|s| u64::from_le_bytes(s.try_into().unwrap())).ok_or_else(|| "ktx2: truncated header".to_string())
}

/// Decode a KTX2 file. `depth` of the result is the 3D depth (1 for 2D textures).
pub fn decode(bytes: &[u8]) -> Result<TextureData, String> {
    if !is_ktx2(bytes) {
        return Err("not a KTX2 file".into());
    }
    let vk = u32_at(bytes, 12)?;
    let width = u32_at(bytes, 20)?;
    let height = u32_at(bytes, 24)?.max(1);
    let depth = u32_at(bytes, 28)?.max(1);
    let layers = u32_at(bytes, 32)?;
    let faces = u32_at(bytes, 36)?;
    let level_count = u32_at(bytes, 40)?.max(1);
    let scheme = u32_at(bytes, 44)?;
    if layers > 1 || faces > 1 {
        return Err(format!("ktx2: arrays and cube maps are not supported ({layers} layers, {faces} faces)"));
    }
    let (format, srgb) = match vk {
        37 => (TexelFormat::Rgba8, false),
        43 => (TexelFormat::Rgba8, true),
        157 => (TexelFormat::Astc4x4, false),
        158 => (TexelFormat::Astc4x4, true),
        145 => (TexelFormat::Bc7, false),
        146 => (TexelFormat::Bc7, true),
        123 => (TexelFormat::Rgb9e5, false),
        97 => (TexelFormat::Rgba16f, false),
        0 => return Err("ktx2: VK_FORMAT_UNDEFINED (Basis Universal) is not supported".into()),
        other => return Err(format!("ktx2: unsupported vkFormat {other}")),
    };
    if width == 0 {
        return Err("ktx2: zero width".into());
    }
    // Past what any Apple GPU holds. The sizes below come from the file, so they are checked
    // before anything is allocated for them.
    if width > 16384 || height > 16384 || depth > 2048 {
        return Err(format!("ktx2: {width} x {height} x {depth} is too large"));
    }
    if level_count > 32 - width.max(height).max(depth).leading_zeros() {
        return Err(format!("ktx2: {level_count} mip levels for {width} x {height} x {depth}"));
    }
    let mut levels = Vec::with_capacity(level_count as usize);
    let mut decoder = None;
    for level in 0..level_count {
        let at = 80 + 24 * level as usize;
        let offset = u64_at(bytes, at)? as usize;
        let length = u64_at(bytes, at + 8)? as usize;
        let full = u64_at(bytes, at + 16)? as usize;
        let data = bytes.get(offset..offset.checked_add(length).ok_or("ktx2: bad level")?).ok_or("ktx2: level outside the file")?;
        let (w, h, d) = ((width >> level).max(1), (height >> level).max(1), (depth >> level).max(1));
        let expect = format.level_bytes(w, h) * d as usize;
        if scheme == 2 && full != expect {
            return Err(format!("ktx2: level {level} unpacks to {full} bytes, expected {expect}"));
        }
        let pixels = match scheme {
            0 => data.to_vec(),
            2 => {
                let dec = decoder.get_or_insert_with(ruzstd::decoding::FrameDecoder::new);
                let mut out = vec![0u8; full];
                let n = dec.decode_all(data, &mut out).map_err(|e| format!("ktx2: zstd: {e}"))?;
                out.truncate(n);
                out
            }
            1 => return Err("ktx2: BasisLZ supercompression is not supported".into()),
            3 => return Err("ktx2: zlib supercompression is not supported".into()),
            other => return Err(format!("ktx2: unknown supercompression {other}")),
        };
        if pixels.len() != expect {
            return Err(format!("ktx2: level {level} has {} bytes, expected {expect}", pixels.len()));
        }
        levels.push(pixels);
    }
    Ok(TextureData { name: String::new(), width, height, depth, format, srgb, levels })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A one-level, uncompressed RGBA8 KTX2 file.
    pub(crate) fn rgba_file(w: u32, h: u32, srgb: bool, pixels: &[u8]) -> Vec<u8> {
        let mut b = IDENTIFIER.to_vec();
        for v in [if srgb { 43 } else { 37 }, 1, w, h, 0, 0, 1, 1, 0] {
            b.extend_from_slice(&u32::to_le_bytes(v));
        }
        b.extend_from_slice(&[0; 32]); // dfd, kvd, sgd index (empty)
        let offset = 80 + 24;
        for v in [offset as u64, pixels.len() as u64, pixels.len() as u64] {
            b.extend_from_slice(&v.to_le_bytes());
        }
        b.extend_from_slice(pixels);
        b
    }

    #[test]
    fn reads_uncompressed_rgba() {
        let px: Vec<u8> = (0..2 * 2 * 4).map(|i| i as u8).collect();
        let t = decode(&rgba_file(2, 2, true, &px)).unwrap();
        assert_eq!((t.width, t.height, t.format, t.srgb), (2, 2, TexelFormat::Rgba8, true));
        assert_eq!(t.levels, vec![px]);
    }

    #[test]
    fn rejects_bad_files() {
        assert!(decode(b"nope").is_err());
        let mut f = rgba_file(2, 2, false, &[0; 16]);
        f.truncate(f.len() - 1);
        assert!(decode(&f).is_err());
        // Sizes in the file are not trusted: each of these asked for terabytes, or overflowed.
        let patch = |at: usize, v: &[u8]| {
            let mut f = rgba_file(2, 2, false, &[0; 16]);
            f[at..at + v.len()].copy_from_slice(v);
            f
        };
        let mut packed = patch(44, &2u32.to_le_bytes());
        packed[96..104].copy_from_slice(&(u64::MAX / 2 + 1).to_le_bytes());
        assert!(decode(&packed).unwrap_err().contains("unpacks to"));
        assert!(decode(&patch(40, &u32::MAX.to_le_bytes())).unwrap_err().contains("mip levels"));
        assert!(decode(&patch(20, &u32::MAX.to_le_bytes())).unwrap_err().contains("too large"));
        assert!(decode(&patch(80, &u64::MAX.to_le_bytes())).is_err());
    }

    #[cfg(feature = "pbr")]
    #[test]
    fn reads_tony_mc_mapface_lut() {
        // Zstandard-supercompressed 48^3 RGB9E5 3D texture (Bevy's copy of the LUT).
        let t = decode(crate::pbr::TONY_MC_MAPFACE).unwrap();
        assert_eq!((t.width, t.height, t.depth, t.format), (48, 48, 48, TexelFormat::Rgb9e5));
        assert_eq!(t.levels[0].len(), 48 * 48 * 48 * 4);
    }
}
