//! KTX2 texture containers (feature `pbr`): the subset games ship, read into a
//! [`TextureData`].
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

use crate::model::{TexelFormat, TextureData};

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
    }

    #[test]
    fn reads_tony_mc_mapface_lut() {
        // Zstandard-supercompressed 48^3 RGB9E5 3D texture (Bevy's copy of the LUT).
        let t = decode(crate::pbr::TONY_MC_MAPFACE).unwrap();
        assert_eq!((t.width, t.height, t.depth, t.format), (48, 48, 48, TexelFormat::Rgb9e5));
        assert_eq!(t.levels[0].len(), 48 * 48 * 48 * 4);
    }
}
