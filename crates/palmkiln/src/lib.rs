//! Palmkiln: an agent-first engine for mobile games in Rust.
//!
//! A small layer over wgpu (Metal) with a native UIKit host for iPhone and iPad and a
//! winit host for developing on the Mac. A game implements [`Game`]; the host calls
//! `init` once and `frame` every display refresh, and the game fills a [`Frame`] with
//! sprites. Everything else is optional services.
//!
//! - `sprite`: the draw list (`Frame` of layers of 32-byte instanced quads).
//! - `gfx`: the wgpu renderer, textures, offscreen capture to PNG.
//! - `image`: CPU raster, SDF shape painter and atlas packer for procedural art.
//! - `terrain`: height-blended splat terrain drawn under the sprite layers.
//! - `gfx3d`, `mesh` (feature `3d`): 3D scene under the sprite layers (instanced meshes,
//!   sun shadows, billboard effects), mesh builder, GLB loading (feature `gltf`).
//! - `font`: 5x7 bitmap font; `text` (feature `text`): TrueType text with a glyph atlas.
//! - `model`, `anim`, `pbr`, `ktx2` (feature `pbr`): glTF models with skins, morph targets,
//!   clips and variants; CPU animation; a physically based renderer (IBL, sun shadows,
//!   point lights, bloom, tone mapping, render targets); KTX2 textures.
//! - `input`: touch gesture recognizer (tap, double tap, long press, drag, pinch).
//! - `camera`: 2D camera.
//! - `audio`, `synth`: 40-voice mixer, procedural music, offline synthesis helpers.
//! - `cloud`: iCloud key-value store and documents (a plain folder on the Mac).
//! - `platform`: config, data directory, atomic writes, haptics, frame rate, power
//!   state, environment flags, Game Center.
//! - `core`: the platform-neutral frame loop; `app` (macOS), `ios` (UIKit) and `android`
//!   (NativeActivity) host it.

#[cfg(not(any(target_os = "ios", target_os = "android")))]
mod app;
#[cfg(target_os = "android")]
#[doc(hidden)]
pub mod android;
#[cfg(not(target_os = "ios"))]
mod keymap;
#[cfg(target_os = "macos")]
mod mac;
pub mod anim2d;
pub mod assets;
pub mod audio;
pub mod audio_fx;
pub mod audio_stream;
pub mod camera;
pub(crate) mod control;
pub mod cloud;
pub mod collide;
pub mod core;
pub mod font;
pub mod gfx;
pub mod fx2d;
pub mod post2d;
#[cfg(feature = "3d")]
pub mod gfx3d;
#[cfg(feature = "3d")]
pub mod mesh;
pub mod image;
pub mod http;
pub mod haptics;
pub mod notify;
pub mod store;
pub mod json;
pub mod math;
pub mod log;
pub mod input;
#[cfg(feature = "pbr")]
pub mod anim;
#[cfg(feature = "ktx2")]
pub mod ktx2;
#[cfg(feature = "pbr")]
pub mod model;
#[cfg(feature = "pbr")]
pub mod pbr;
#[cfg(feature = "pbr")]
mod pbr_gpu;
pub mod particles;
#[cfg(feature = "physics")]
pub mod physics;
pub mod pads;
pub mod actions;
pub mod motion;
pub mod path;
pub mod platform;
pub mod rng;
pub mod script;
pub mod synth;
#[cfg(target_os = "ios")]
mod ios;
pub mod sprite;
pub mod testing;
pub mod terrain;
pub mod tilemap;
pub mod tween;
#[cfg(all(feature = "video", any(target_os = "ios", target_os = "macos")))]
pub mod video;
pub mod ui;
pub mod i18n;
#[cfg(feature = "text")]
pub mod text;

#[cfg(not(any(target_os = "ios", target_os = "android")))]
pub use app::run;
#[cfg(target_os = "android")]
pub use android::run;
pub use core::{Ctx, Game, Insets, Key};
#[cfg(target_os = "ios")]
pub use ios::run;
pub use camera::{CameraRig, Camera2D};
pub use gfx::{Filter, RenderStats, Renderer};
pub use math::{Rect, Transform2D};
pub use rng::Rng;
pub use tween::{Ease, FixedStep, Timer, Tween};
pub use input::{Gesture, KeyCode, Keyboard, Mods, Mouse, V2};
pub use platform::{configure, Config};
pub use sprite::{Blend, Cam, DrawnText, Frame, Rgba, Role, ShaderId, Sprite, SpriteMaterial, Target, TerrainDraw, TexId, Uv};
pub use ui::{Theme, ThemeArt, Ui, UiInput, UiState};
pub use pads::{pads, Button, Pad, Pads};
pub use actions::{ActionInput, Actions, Axis, Bind};
pub use i18n::{tr, tr_n};
#[cfg(feature = "3d")]
pub use gfx3d::{Fx, GroupId, Hdr, Instance, MeshId, Scene, Scene3DConfig};
#[cfg(feature = "pbr")]
pub use model::{Material, ModelData, ModelInfo, Primitive, TextureData};
#[cfg(feature = "pbr")]
pub use anim::Pose;
#[cfg(feature = "pbr")]
pub use pbr::{DrawOpts, EnvId, EnvSource, Model, PbrConfig, PbrScene};
#[cfg(feature = "ktx2")]
pub use ktx2::TextureCaps;
/// The math crate the 3D API uses (feature `3d`).
#[cfg(feature = "3d")]
pub use glam;

/// The Android entry point: `palmkiln::android_main!(main);` beside the game's `fn main()`
/// (which calls `palmkiln::run`). Nothing on other platforms, so the same file builds as a
/// Mac binary and, with `cargo rustc --crate-type cdylib`, as an Android library
/// (`scripts/android.sh`).
#[macro_export]
macro_rules! android_main {
    ($main:path) => {
        #[cfg(target_os = "android")]
        #[no_mangle]
        extern "C" fn palmkiln_main() {
            $main()
        }
    };
}
