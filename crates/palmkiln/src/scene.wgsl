// Palmkiln's default 3D shader: vertex-coloured meshes lit by one sun (with a shadow map) and
// a sky/ground hemisphere, distance haze, and camera-facing billboard effects.
//
// A game can replace this file with its own (`Scene3DConfig::scene_shader`). It must keep
// the entry points (vs, fs, vs_shadow, vs_fx, fs_fx), the vertex inputs and the bindings
// below. Dustline's desert shader uses the same interface.
//
// Outputs are linear radiance into the HDR target; `finish.wgsl` tone-maps them.

struct Globals {
    view_proj: mat4x4<f32>,
    light_vp: mat4x4<f32>,
    cam_pos: vec4<f32>,
    cam_right: vec4<f32>,
    cam_up: vec4<f32>,
    sun_dir: vec4<f32>,
    sun_col: vec4<f32>,
    sky: vec4<f32>,
    ground: vec4<f32>,
    // rgb: haze colour (sRGB), a: amount.
    haze_col: vec4<f32>,
    // xy: haze centre (world x, z), z: near, w: far.
    haze: vec4<f32>,
    // x: 1 / shadow map size, y: depth bias, z: shadow strength, w: time (s).
    shadow: vec4<f32>,
    // x, y: 1 / projection scale, z: near, w: far.
    projection: vec4<f32>,
    // x: mirror plane height, y: 1 while drawing the reflection, zw: 1 / target size.
    mirror: vec4<f32>,
    // x: bloom intensity (0 when off).
    bloom: vec4<f32>,
    // `Scene::params`, for a game's own shaders.
    params: array<vec4<f32>, 8>,
};
@group(0) @binding(0) var<uniform> g: Globals;
@group(0) @binding(1) var shadow_tex: texture_depth_2d;
@group(0) @binding(2) var shadow_samp: sampler_comparison;
// Game texture arrays (`Renderer::set_scene_layers`); 1x1 white until set.
@group(0) @binding(3) var layers_a: texture_2d_array<f32>;
@group(0) @binding(4) var tiled: sampler;
@group(0) @binding(5) var layers_b: texture_2d_array<f32>;
// The scene reflected in `Scene::mirror`'s plane, in screen space: sample it at
// `position.xy * g.mirror.zw` on surfaces in the plane. Black without a mirror, and while
// the reflection itself is drawn. This shader doesn't reflect; a game's own can.
@group(0) @binding(6) var mirror_tex: texture_2d<f32>;

// While drawing the reflection, whatever is under the mirror would show through it.
fn below_mirror(world: vec3<f32>) -> bool {
    return g.mirror.y > 0.5 && world.y < g.mirror.x;
}

struct VIn {
    @location(0) pos: vec3<f32>,
    @location(1) normal: vec3<f32>,
    @location(2) color: vec4<f32>,
    @location(8) surface: u32,
    @location(9) uv: vec2<f32>,
    @location(3) m0: vec4<f32>,
    @location(4) m1: vec4<f32>,
    @location(5) m2: vec4<f32>,
    @location(6) m3: vec4<f32>,
    @location(7) tint: vec4<f32>,
};
struct VOut {
    @builtin(position) clip: vec4<f32>,
    @location(0) world: vec3<f32>,
    @location(1) normal: vec3<f32>,
    @location(2) color: vec3<f32>,
    @location(3) flash: f32,
    @location(4) uv: vec2<f32>,
    @location(5) @interpolate(flat) surface: u32,
};

// Surface 0 is plain vertex colour. Surface n > 0 multiplies in layer n - 1 of `layers_a`
// at the vertex UV. `UNLIT` glows at its own colour (lamps, screens).
const UNLIT: u32 = 0xFFFFFFFFu;

@vertex
fn vs(v: VIn) -> VOut {
    let m = mat4x4<f32>(v.m0, v.m1, v.m2, v.m3);
    let w = m * vec4<f32>(v.pos, 1.0);
    var o: VOut;
    o.clip = g.view_proj * w;
    o.world = w.xyz;
    // Inverse transpose for orthogonal, non-uniformly scaled instance axes.
    let scales = vec3<f32>(dot(v.m0.xyz, v.m0.xyz), dot(v.m1.xyz, v.m1.xyz), dot(v.m2.xyz, v.m2.xyz));
    o.normal = (m * vec4<f32>(v.normal / max(scales, vec3<f32>(0.0001)), 0.0)).xyz;
    o.color = v.color.rgb * v.tint.rgb;
    o.flash = v.tint.a;
    o.uv = v.uv;
    o.surface = v.surface;
    return o;
}

fn shadow_at(world: vec3<f32>, n: vec3<f32>) -> f32 {
    let lp = g.light_vp * vec4<f32>(world + n * 0.05, 1.0);
    let uv = vec2<f32>(lp.x * 0.5 + 0.5, 0.5 - lp.y * 0.5);
    if (uv.x <= 0.0 || uv.x >= 1.0 || uv.y <= 0.0 || uv.y >= 1.0 || lp.z >= 1.0) {
        return 1.0;
    }
    let d = lp.z - g.shadow.y;
    let t = g.shadow.x;
    // Four bilinear comparison taps: a 4x4 texel soft edge.
    var s = textureSampleCompareLevel(shadow_tex, shadow_samp, uv + vec2<f32>(-t, -t), d);
    s += textureSampleCompareLevel(shadow_tex, shadow_samp, uv + vec2<f32>(t, -t), d);
    s += textureSampleCompareLevel(shadow_tex, shadow_samp, uv + vec2<f32>(-t, t), d);
    s += textureSampleCompareLevel(shadow_tex, shadow_samp, uv + vec2<f32>(t, t), d);
    return s * 0.25;
}

fn to_linear(c: vec3<f32>) -> vec3<f32> {
    return pow(max(c, vec3<f32>(0.0)), vec3<f32>(2.2));
}

fn hazed(c: vec3<f32>, world: vec3<f32>) -> vec3<f32> {
    let dist = length(world.xz - g.haze.xy);
    let h = smoothstep(g.haze.z, g.haze.w, dist) * g.haze_col.a;
    return mix(c, to_linear(g.haze_col.rgb), h);
}

@fragment
fn fs(i: VOut) -> @location(0) vec4<f32> {
    if (below_mirror(i.world)) {
        discard;
    }
    var base = i.color;
    if (i.surface != 0u && i.surface != UNLIT) {
        base *= textureSample(layers_a, tiled, i.uv, i32(i.surface - 1u)).rgb;
    }
    let albedo = to_linear(base);
    var c: vec3<f32>;
    if (i.surface == UNLIT) {
        c = albedo * 2.0;
    } else {
        let n = normalize(i.normal);
        let sun = g.sun_dir.xyz;
        let view = normalize(g.cam_pos.xyz - i.world);
        let nl = max(dot(n, sun), 0.0);
        let sh = mix(1.0, shadow_at(i.world, n), g.shadow.z);
        let sky = mix(g.ground.rgb, g.sky.rgb, clamp(n.y * 0.5 + 0.5, 0.0, 1.0));
        // A broad, weak highlight so shapes read under a flat sun.
        let h = normalize(sun + view);
        let spec = pow(max(dot(n, h), 0.0), 32.0) * 0.08;
        c = albedo * (sky + g.sun_col.rgb * nl * sh) + g.sun_col.rgb * spec * nl * sh;
    }
    c = mix(c, vec3<f32>(1.6), clamp(i.flash, 0.0, 1.0));
    return vec4<f32>(hazed(c, i.world), 1.0);
}

@vertex
fn vs_shadow(v: VIn) -> @builtin(position) vec4<f32> {
    let m = mat4x4<f32>(v.m0, v.m1, v.m2, v.m3);
    return g.light_vp * (m * vec4<f32>(v.pos, 1.0));
}

struct FIn {
    @builtin(vertex_index) vi: u32,
    @location(0) a: vec3<f32>,
    @location(1) width: f32,
    @location(2) b: vec3<f32>,
    @location(3) soft: f32,
    @location(4) color: vec4<f32>,
    @location(5) cloud: f32,
};
struct FOut {
    @builtin(position) clip: vec4<f32>,
    @location(0) local: vec4<f32>,
    @location(1) color: vec4<f32>,
    @location(2) soft: f32,
    @location(3) cloud: f32,
    @location(4) world: vec3<f32>,
};

// `cloud` < -1.5: ground stroke (lies flat); < 0: capsule facing the camera; >= 0: a
// soft puff lit by the sun, with `cloud` as its noise seed.
@vertex
fn vs_fx(f: FIn) -> FOut {
    let corner = vec2<f32>(f32(f.vi & 1u), f32(f.vi >> 1u));
    let ab = f.b - f.a;
    let len = length(ab);
    var dir = g.cam_right.xyz;
    var side = g.cam_up.xyz;
    if (len > 1e-4) {
        dir = ab / len;
        let to_cam = normalize(g.cam_pos.xyz - (f.a + f.b) * 0.5);
        let s = cross(dir, to_cam);
        if (length(s) > 1e-4) {
            side = normalize(s);
        }
    }
    if (f.cloud < -1.5) {
        side = normalize(cross(dir, vec3<f32>(0.0, 1.0, 0.0)));
    }
    let along = mix(-f.width, len + f.width, corner.x);
    let across = mix(-f.width, f.width, corner.y);
    let p = f.a + dir * along + side * across;
    var o: FOut;
    o.clip = g.view_proj * vec4<f32>(p, 1.0);
    o.local = vec4<f32>(along, across, len, f.width);
    o.color = f.color;
    o.soft = f.soft;
    o.cloud = f.cloud;
    o.world = p;
    return o;
}

fn hash(p: vec2<f32>) -> f32 {
    return fract(sin(dot(p, vec2<f32>(127.1, 311.7))) * 43758.5453);
}

fn noise(p: vec2<f32>) -> f32 {
    let i = floor(p);
    let f = fract(p);
    let u = f * f * (3.0 - 2.0 * f);
    return mix(mix(hash(i), hash(i + vec2<f32>(1.0, 0.0)), u.x), mix(hash(i + vec2<f32>(0.0, 1.0)), hash(i + vec2<f32>(1.0, 1.0)), u.x), u.y);
}

@fragment
fn fs_fx(i: FOut) -> @location(0) vec4<f32> {
    if (below_mirror(i.world)) {
        discard;
    }
    let over = max(max(-i.local.x, i.local.x - i.local.z), 0.0);
    let d = length(vec2<f32>(over, i.local.y)) / max(i.local.w, 1e-4);
    var a = 1.0 - smoothstep(1.0 - max(i.soft, 0.02), 1.0, d);
    var color = i.color;
    if (i.cloud >= 0.0) {
        let q = i.local.xy / max(i.local.w, 1e-4);
        let n = noise(q * 2.1 + vec2<f32>(i.cloud * 1.73, i.cloud * 0.97));
        a = smoothstep(0.0, 0.5, 1.0 - dot(q, q) + (n - 0.5) * 1.2) * (0.3 + n * 0.6);
        let light = 0.62 + 0.38 * mix(1.0, shadow_at(i.world, vec3<f32>(0.0, 1.0, 0.0)), g.shadow.z);
        color = vec4<f32>(color.rgb * (0.8 + n * 0.4) * light, color.a);
    }
    if (a <= 0.001) {
        discard;
    }
    // Alpha 0 with colour: additive light.
    if (color.a < 0.0001) {
        return vec4<f32>(color.rgb * 2.8 * a, 0.0);
    }
    return vec4<f32>(to_linear(color.rgb / color.a) * color.a * a, color.a * a);
}
