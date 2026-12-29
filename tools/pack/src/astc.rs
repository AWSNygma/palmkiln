//! ASTC 4x4 in a KTX2 file.

use ctt_astcenc::{bindings, config_init, Context, Flags, Preset, Profile, Swizzle};
use palmkiln::image::{downsample, Image};

/// `img` (premultiplied) as a KTX2 file with `levels` mip levels.
pub fn ktx2(img: &Image, quality: f32, levels: u32) -> Result<Vec<u8>, String> {
    let mut data = Vec::new();
    let (mut w, mut h) = (img.w, img.h);
    let mut px = img.data.clone();
    for i in 0..levels {
        if i > 0 {
            px = downsample(&px, w, h);
            (w, h) = ((w / 2).max(1), (h / 2).max(1));
        }
        data.push(blocks(&mut px, w, h, quality)?);
    }
    Ok(container(img.w, img.h, &data))
}

fn blocks(px: &mut [u8], w: u32, h: u32, quality: f32) -> Result<Vec<u8>, String> {
    // The texture is sampled as it is stored, without an sRGB conversion, like every sprite.
    let cfg = config_init(Profile::Ldr, 4, 4, 1, Preset::Custom(quality), Flags::empty()).map_err(|e| e.to_string())?;
    let mut ctx = Context::new(&cfg).map_err(|e| e.to_string())?;
    let mut out = vec![0u8; w.div_ceil(4) as usize * h.div_ceil(4) as usize * 16];
    let mut slice = px.as_mut_ptr() as *mut std::ffi::c_void;
    let mut image = bindings::astcenc_image { dim_x: w, dim_y: h, dim_z: 1, data_type: bindings::astcenc_type_ASTCENC_TYPE_U8, data: &mut slice };
    // `px` holds w * h RGBA pixels and outlives the call, which only reads it.
    assert_eq!(px.len(), w as usize * h as usize * 4);
    ctx.compress(&mut image, Swizzle::IDENTITY, &mut out).map_err(|e| e.to_string())?;
    Ok(out)
}

/// A KTX2 file of ASTC 4x4 UNORM levels, uncompressed, premultiplied alpha.
/// <https://registry.khronos.org/KTX/specs/2.0/ktxspec.v2.html>
fn container(w: u32, h: u32, levels: &[Vec<u8>]) -> Vec<u8> {
    let mut f = vec![0xAB, b'K', b'T', b'X', b' ', b'2', b'0', 0xBB, b'\r', b'\n', 0x1A, b'\n'];
    let u32s = |f: &mut Vec<u8>, v: &[u32]| v.iter().for_each(|x| f.extend(x.to_le_bytes()));
    // VK_FORMAT_ASTC_4x4_UNORM_BLOCK, type size, size, depth, layers, faces, levels, scheme.
    u32s(&mut f, &[157, 1, w, h, 0, 0, 1, levels.len() as u32, 0]);
    let dfd_at = 80 + 24 * levels.len() as u32;
    // Data format descriptor (Khronos Data Format 1.3): ASTC, BT.709, linear, premultiplied,
    // 4x4 blocks of 16 bytes, one sample of 128 bits.
    let mut dfd = Vec::new();
    u32s(&mut dfd, &[44, 0, 2 | 40 << 16]);
    dfd.extend([162, 1, 1, 1, 3, 3, 0, 0, 16, 0, 0, 0, 0, 0, 0, 0]);
    u32s(&mut dfd, &[127 << 16, 0, 0, u32::MAX]);
    u32s(&mut f, &[dfd_at, dfd.len() as u32, 0, 0]);
    f.extend([0; 16]);
    // The smallest level comes first in the file, each at a multiple of 16.
    let mut at = (dfd_at as usize + dfd.len()).next_multiple_of(16);
    let start = at;
    let mut offsets = vec![0; levels.len()];
    for (o, l) in offsets.iter_mut().zip(levels).rev() {
        *o = at;
        at += l.len();
    }
    for (o, l) in offsets.iter().zip(levels) {
        for v in [*o, l.len(), l.len()] {
            f.extend((v as u64).to_le_bytes());
        }
    }
    f.extend(dfd);
    f.resize(start, 0);
    levels.iter().rev().for_each(|l| f.extend(l));
    f
}
