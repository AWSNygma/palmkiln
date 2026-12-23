//! Physically based 3D renderer (feature `pbr`).

/// Tony McMapface display transform LUT (MIT, see `luts/LICENSE-tony-mc-mapface.txt`).
pub const TONY_MC_MAPFACE: &[u8] = include_bytes!("luts/tony_mc_mapface.ktx2");
