// Palmkiln's default 3D finish: scales the HDR scene to the screen and tone-maps it. It is
// drawn as the first thing in the main pass, so the terrain and sprites (HUD) go on top.
//
// A game can replace it (`Scene3DConfig::finish_shader`), keeping the entry points vs and
// fs and these bindings. With `finish_reads_depth`, binding 2 is the scene's multisampled
// depth (`texture_depth_multisampled_2d`), for effects such as contact shadows.
@group(0) @binding(0) var radiance: texture_2d<f32>;
@group(0) @binding(1) var linear_samp: sampler;
struct Globals {
    // The scene shader's uniform; the matrices and vectors before `bloom` aren't needed here.
    head: array<vec4<f32>, 20>,
    // x: bloom intensity (0 when off).
    bloom: vec4<f32>,
};
@group(0) @binding(3) var<uniform> g: Globals;
// The blurred bright parts of the scene (`Scene::bloom`); black when bloom is off.
@group(0) @binding(4) var bloom_tex: texture_2d<f32>;

struct O { @builtin(position) p: vec4<f32>, @location(0) uv: vec2<f32> };

@vertex
fn vs(@builtin(vertex_index) i: u32) -> O {
    let uv = vec2<f32>(f32((i << 1u) & 2u), f32(i & 2u));
    var o: O;
    o.p = vec4<f32>(uv * vec2<f32>(2.0, -2.0) + vec2<f32>(-1.0, 1.0), 0.0, 1.0);
    o.uv = uv;
    return o;
}

@fragment
fn fs(i: O) -> @location(0) vec4<f32> {
    var c = textureSampleLevel(radiance, linear_samp, i.uv, 0.0).rgb;
    if (g.bloom.x > 0.0) {
        c += textureSampleLevel(bloom_tex, linear_samp, i.uv, 0.0).rgb * g.bloom.x;
    }
    // Filmic shoulder (Narkowicz's ACES fit), then the sRGB transfer for the Unorm target.
    let film = clamp((c * (2.51 * c + 0.03)) / (c * (2.43 * c + 0.59) + 0.14), vec3<f32>(0.0), vec3<f32>(1.0));
    let srgb = select(1.055 * pow(film, vec3<f32>(1.0 / 2.4)) - 0.055, 12.92 * film, film <= vec3<f32>(0.0031308));
    return vec4<f32>(srgb, 1.0);
}
