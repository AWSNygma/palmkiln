// Palmkiln PBR: glTF metallic-roughness materials with GPU skinning and morph targets.
//
// BRDF and light units as Filament (https://google.github.io/filament/Filament.html) and
// Bevy 0.20's StandardMaterial (bevy_pbr/src/render/pbr_lighting.wesl, pbr_functions.wesl,
// pbr_ambient.wesl, light_probe/environment_map.wesl): GGX normal distribution,
// height-correlated Smith visibility, Schlick Fresnel with f90 from f0, Burley diffuse,
// multiple-scattering compensation, split-sum image-based lighting (Karis 2013). All
// light colours arrive multiplied by the camera exposure. Shadows use Castano's 9-tap
// filter over a 5x5 texel area (Bevy's "Gaussian" shadow filter).

const PI: f32 = 3.141592653589793;
const NO_JOINTS: u32 = 0xffffffffu;

struct PointLight {
    pos_range: vec4<f32>,   // xyz, 1/range^2
    color_radius: vec4<f32>, // rgb in candela times exposure, radius
};

struct View {
    view_proj: mat4x4<f32>,
    light_vp: mat4x4<f32>,
    cam_pos: vec4<f32>,     // w: 1 orthographic
    cam_fwd: vec4<f32>,
    cam_right: vec4<f32>,
    cam_up: vec4<f32>,
    sun_dir: vec4<f32>,     // toward the light; w: 1 shadows on
    sun_color: vec4<f32>,
    fill_dir: vec4<f32>,
    fill_color: vec4<f32>,
    ambient: vec4<f32>,     // rgb ambient; w: environment intensity
    env: vec4<f32>,         // cos(rot), sin(rot), specular mip count - 1, 1 if an environment
    sh: array<vec4<f32>, 9>,
    fog_color: vec4<f32>,   // rgb, amount
    fog: vec4<f32>,         // start, end, height, height falloff
    shadow: vec4<f32>,      // world size of a texel, depth bias, normal bias (texels), strength
    misc: vec4<f32>,        // time, point light count, exposure, unused
    points: array<PointLight, 8>,
};

@group(0) @binding(0) var<uniform> view: View;
@group(0) @binding(1) var shadow_map: texture_depth_2d;
@group(0) @binding(2) var shadow_samp: sampler_comparison;
@group(0) @binding(3) var dfg_lut: texture_2d<f32>;
@group(0) @binding(4) var clamp_samp: sampler;
@group(0) @binding(5) var<storage, read> palette: array<vec4<f32>>;
@group(0) @binding(6) var<storage, read> morph_weights: array<vec2<u32>>;

struct Material {
    base: vec4<f32>,
    emissive: vec4<f32>,
    pbr: vec4<f32>,         // metallic, roughness, normal scale, occlusion strength
    alpha: vec4<f32>,       // cutoff, unlit, double sided, mode (0 opaque, 1 mask, 2 blend, 3 additive)
    sets: vec4<f32>,        // 1 = TEXCOORD_1 for base colour, metallic-roughness, normal, occlusion
    sets2: vec4<f32>,       // x: emissive
};

@group(1) @binding(0) var<uniform> mat: Material;
@group(1) @binding(1) var base_tex: texture_2d<f32>;
@group(1) @binding(2) var mr_tex: texture_2d<f32>;
@group(1) @binding(3) var normal_tex: texture_2d<f32>;
@group(1) @binding(4) var occlusion_tex: texture_2d<f32>;
@group(1) @binding(5) var emissive_tex: texture_2d<f32>;
@group(1) @binding(6) var mat_samp: sampler;

// Skin data (4 words a vertex: joints as 4 x u16, weights as 4 x unorm16) and morph deltas
// (3 words a vertex and target: position and normal offsets as 6 x f16).
@group(2) @binding(0) var<storage, read> model_data: array<u32>;

@group(3) @binding(0) var env_map: texture_cube<f32>;
@group(3) @binding(1) var env_samp: sampler;

struct VIn {
    @builtin(vertex_index) vid: u32,
    @location(0) pos: vec3<f32>,
    @location(1) normal: vec4<f32>,
    @location(2) tangent: vec4<f32>,
    @location(3) uv: vec2<f32>,
    @location(13) uv1: vec2<f32>,
    @location(4) color: vec4<f32>,
};

struct IIn {
    @location(5) m0: vec4<f32>,
    @location(6) m1: vec4<f32>,
    @location(7) m2: vec4<f32>,
    @location(8) m3: vec4<f32>,
    @location(9) tint: vec4<f32>,
    @location(10) params: vec4<f32>,
    @location(11) idx0: vec4<u32>,
    @location(12) idx1: vec4<u32>,
};

struct VOut {
    @builtin(position) clip: vec4<f32>,
    @location(0) world: vec3<f32>,
    @location(1) normal: vec3<f32>,
    @location(2) tangent: vec4<f32>,
    @location(3) uv: vec2<f32>,
    @location(4) color: vec4<f32>,
    @location(5) @interpolate(flat) params: vec4<f32>,
    @location(6) uv1: vec2<f32>,
    // Per-draw opacity (DrawOpts::opacity).
    @location(7) @interpolate(flat) opacity: f32,
};

struct Deformed {
    world: vec3<f32>,
    normal: vec3<f32>,
    tangent: vec4<f32>,
};

fn joint_rows(j: u32) -> array<vec4<f32>, 3> {
    let k = j * 3u;
    return array<vec4<f32>, 3>(palette[k], palette[k + 1u], palette[k + 2u]);
}

fn deform(v: VIn, i: IIn) -> Deformed {
    let lv = v.vid - i.idx1.z;
    var p = v.pos;
    var n = v.normal.xyz;
    // Morph targets: only the weights that are not zero.
    for (var k = 0u; k < i.idx1.y; k = k + 1u) {
        let w = morph_weights[i.idx1.x + k];
        let wt = bitcast<f32>(w.y);
        let o = i.idx0.z + (w.x * i.idx0.w + lv) * 3u;
        let a = unpack2x16float(model_data[o]);
        let b = unpack2x16float(model_data[o + 1u]);
        let c = unpack2x16float(model_data[o + 2u]);
        p = p + wt * vec3<f32>(a.x, a.y, b.x);
        n = n + wt * vec3<f32>(b.y, c.x, c.y);
    }
    var m = mat4x4<f32>(i.m0, i.m1, i.m2, i.m3);
    if (i.idx0.x != NO_JOINTS) {
        // Linear blend skinning with four influences.
        let s = i.idx0.y + lv * 4u;
        let j01 = model_data[s];
        let j23 = model_data[s + 1u];
        let w01 = unpack2x16unorm(model_data[s + 2u]);
        let w23 = unpack2x16unorm(model_data[s + 3u]);
        let base = i.idx0.x;
        let r0 = joint_rows(base + (j01 & 0xffffu));
        let r1 = joint_rows(base + (j01 >> 16u));
        let r2 = joint_rows(base + (j23 & 0xffffu));
        let r3 = joint_rows(base + (j23 >> 16u));
        let a = r0[0] * w01.x + r1[0] * w01.y + r2[0] * w23.x + r3[0] * w23.y;
        let b = r0[1] * w01.x + r1[1] * w01.y + r2[1] * w23.x + r3[1] * w23.y;
        let c = r0[2] * w01.x + r1[2] * w01.y + r2[2] * w23.x + r3[2] * w23.y;
        let skin = transpose(mat4x4<f32>(a, b, c, vec4<f32>(0.0, 0.0, 0.0, 1.0)));
        m = m * skin;
    }
    let m3 = mat3x3<f32>(m[0].xyz, m[1].xyz, m[2].xyz);
    // Cofactor matrix: the inverse transpose up to scale, right for non-uniform scale.
    let cof = mat3x3<f32>(cross(m3[1], m3[2]), cross(m3[2], m3[0]), cross(m3[0], m3[1]));
    let det = dot(m3[0], cross(m3[1], m3[2]));
    var o: Deformed;
    o.world = (m * vec4<f32>(p, 1.0)).xyz;
    // Unit length here, at the vertices, as MikkTSpace expects: otherwise the model's scale
    // would weaken or strengthen its normal maps.
    let nw = cof * n * select(1.0, -1.0, det < 0.0);
    let tw = m3 * v.tangent.xyz;
    o.normal = nw * inverseSqrt(max(dot(nw, nw), 1e-30));
    o.tangent = vec4<f32>(tw * inverseSqrt(max(dot(tw, tw), 1e-30)), v.tangent.w * select(1.0, -1.0, det < 0.0));
    return o;
}

@vertex
fn vs_main(v: VIn, i: IIn) -> VOut {
    let d = deform(v, i);
    var o: VOut;
    o.clip = view.view_proj * vec4<f32>(d.world, 1.0);
    o.world = d.world;
    o.normal = d.normal;
    o.tangent = d.tangent;
    // Per-draw offset of TEXCOORD_0 (scrolling surfaces).
    o.uv = v.uv + i.params.zw;
    o.uv1 = v.uv1;
    o.color = v.color * i.tint;
    o.params = i.params;
    o.opacity = i.tint.a;
    return o;
}

struct SOut {
    @builtin(position) clip: vec4<f32>,
    @location(0) uv: vec2<f32>,
    @location(1) alpha: f32,
    @location(2) uv1: vec2<f32>,
    // DrawOpts::opacity, which `alpha` has in it.
    @location(3) @interpolate(flat) opacity: f32,
};

fn pick_uv(which: f32, uv0: vec2<f32>, uv1: vec2<f32>) -> vec2<f32> {
    return select(uv0, uv1, which > 0.5);
}

@vertex
fn vs_shadow(v: VIn, i: IIn) -> SOut {
    let d = deform(v, i);
    var o: SOut;
    o.clip = view.light_vp * vec4<f32>(d.world, 1.0);
    o.uv = v.uv + i.params.zw;
    o.uv1 = v.uv1;
    o.alpha = v.color.a * i.tint.a;
    o.opacity = bitcast<f32>(i.idx1.w);
    return o;
}

@fragment
fn fs_shadow_mask(i: SOut) {
    let a = mat.base.a * i.alpha * textureSample(base_tex, mat_samp, pick_uv(mat.sets.x, i.uv, i.uv1)).a;
    if (a < mat.alpha.x * i.opacity) {
        discard;
    }
}

// ------------------------------------------------------------------ BRDF

fn D_GGX(roughness: f32, NoH: f32) -> f32 {
    let one_minus = 1.0 - NoH * NoH;
    let a = NoH * roughness;
    let k = roughness / (one_minus + a * a);
    return k * k * (1.0 / PI);
}

fn V_SmithGGXCorrelated(roughness: f32, NoV: f32, NoL: f32) -> f32 {
    let a2 = roughness * roughness;
    let lv = NoL * sqrt((NoV - a2 * NoV) * NoV + a2);
    let ll = NoV * sqrt((NoL - a2 * NoL) * NoL + a2);
    return 0.5 / (lv + ll);
}

fn F_Schlick3(f0: vec3<f32>, f90: f32, VoH: f32) -> vec3<f32> {
    return f0 + (f90 - f0) * pow(1.0 - VoH, 5.0);
}

fn F_Schlick1(f0: f32, f90: f32, VoH: f32) -> f32 {
    return f0 + (f90 - f0) * pow(1.0 - VoH, 5.0);
}

fn Fd_Burley(roughness: f32, NoV: f32, NoL: f32, LoH: f32) -> f32 {
    let f90 = 0.5 + 2.0 * roughness * LoH * LoH;
    return F_Schlick1(1.0, f90, NoL) * F_Schlick1(1.0, f90, NoV) * (1.0 / PI);
}

struct Surface {
    P: vec3<f32>,
    N: vec3<f32>,
    V: vec3<f32>,
    NoV: f32,
    diffuse: vec3<f32>,
    f0: vec3<f32>,
    perceptual: f32,
    roughness: f32,
    F_ab: vec2<f32>,
};

// Light from direction L (unit, toward the light) with colour `c` (already times NoL-free
// illuminance and exposure).
fn direct(s: Surface, L: vec3<f32>, c: vec3<f32>, spec_scale: f32) -> vec3<f32> {
    let H = normalize(L + s.V);
    let NoL = saturate(dot(s.N, L));
    let NoH = saturate(dot(s.N, H));
    let LoH = saturate(dot(L, H));
    let D = D_GGX(s.roughness, NoH);
    let Vis = V_SmithGGXCorrelated(s.roughness, s.NoV, NoL);
    let f90 = saturate(dot(s.f0, vec3<f32>(50.0 * 0.33)));
    let F = F_Schlick3(s.f0, f90, LoH);
    // Multiple-scattering energy compensation (Filament 4.7.2).
    let spec = (D * Vis * spec_scale) * F * (1.0 + s.f0 * (1.0 / (s.F_ab.x + s.F_ab.y) - 1.0));
    let diff = s.diffuse * Fd_Burley(s.roughness, s.NoV, NoL, LoH);
    return (diff + spec) * NoL * c;
}

fn sh_irradiance(n: vec3<f32>) -> vec3<f32> {
    let x = n.x;
    let y = n.y;
    let z = n.z;
    let e = view.sh[0].rgb * 0.282095
        + view.sh[1].rgb * (0.488603 * y)
        + view.sh[2].rgb * (0.488603 * z)
        + view.sh[3].rgb * (0.488603 * x)
        + view.sh[4].rgb * (1.092548 * x * y)
        + view.sh[5].rgb * (1.092548 * y * z)
        + view.sh[6].rgb * (0.315392 * (3.0 * z * z - 1.0))
        + view.sh[7].rgb * (1.092548 * x * z)
        + view.sh[8].rgb * (0.546274 * (x * x - y * y));
    return max(e, vec3<f32>(0.0));
}

fn env_dir(d: vec3<f32>) -> vec3<f32> {
    let c = view.env.x;
    let s = view.env.y;
    return vec3<f32>(c * d.x + s * d.z, d.y, -s * d.x + c * d.z);
}

fn sun_shadow(P: vec3<f32>, Ng: vec3<f32>) -> f32 {
    if (view.sun_dir.w < 0.5) {
        return 1.0;
    }
    let L = view.sun_dir.xyz;
    let biased = P + Ng * (view.shadow.z * view.shadow.x) + L * view.shadow.y;
    let lp = view.light_vp * vec4<f32>(biased, 1.0);
    let uv = lp.xy * vec2<f32>(0.5, -0.5) + 0.5;
    if (any(uv < vec2<f32>(0.0)) || any(uv > vec2<f32>(1.0)) || lp.z > 1.0) {
        return 1.0;
    }
    // Castano 2013: 9 bilinear-comparison taps covering 5x5 texels.
    let size = vec2<f32>(textureDimensions(shadow_map));
    let inv = 1.0 / size;
    let t = uv * size;
    var b = floor(t + 0.5);
    let sx = t.x + 0.5 - b.x;
    let sy = t.y + 0.5 - b.y;
    b = (b - 0.5) * inv;
    let uw0 = 4.0 - 3.0 * sx;
    let uw1 = 7.0;
    let uw2 = 1.0 + 3.0 * sx;
    let u0 = (3.0 - 2.0 * sx) / uw0 - 2.0;
    let u1 = (3.0 + sx) / uw1;
    let u2 = sx / uw2 + 2.0;
    let vw0 = 4.0 - 3.0 * sy;
    let vw1 = 7.0;
    let vw2 = 1.0 + 3.0 * sy;
    let v0 = (3.0 - 2.0 * sy) / vw0 - 2.0;
    let v1 = (3.0 + sy) / vw1;
    let v2 = sy / vw2 + 2.0;
    let z = lp.z;
    var sum = 0.0;
    sum += uw0 * vw0 * textureSampleCompareLevel(shadow_map, shadow_samp, b + vec2<f32>(u0, v0) * inv, z);
    sum += uw1 * vw0 * textureSampleCompareLevel(shadow_map, shadow_samp, b + vec2<f32>(u1, v0) * inv, z);
    sum += uw2 * vw0 * textureSampleCompareLevel(shadow_map, shadow_samp, b + vec2<f32>(u2, v0) * inv, z);
    sum += uw0 * vw1 * textureSampleCompareLevel(shadow_map, shadow_samp, b + vec2<f32>(u0, v1) * inv, z);
    sum += uw1 * vw1 * textureSampleCompareLevel(shadow_map, shadow_samp, b + vec2<f32>(u1, v1) * inv, z);
    sum += uw2 * vw1 * textureSampleCompareLevel(shadow_map, shadow_samp, b + vec2<f32>(u2, v1) * inv, z);
    sum += uw0 * vw2 * textureSampleCompareLevel(shadow_map, shadow_samp, b + vec2<f32>(u0, v2) * inv, z);
    sum += uw1 * vw2 * textureSampleCompareLevel(shadow_map, shadow_samp, b + vec2<f32>(u1, v2) * inv, z);
    sum += uw2 * vw2 * textureSampleCompareLevel(shadow_map, shadow_samp, b + vec2<f32>(u2, v2) * inv, z);
    let lit = sum * (1.0 / 144.0);
    return mix(1.0, lit, view.shadow.w);
}

fn fog_factor(P: vec3<f32>) -> f32 {
    if (view.fog_color.a <= 0.0) {
        return 0.0;
    }
    let d = distance(P, view.cam_pos.xyz);
    var f = saturate((d - view.fog.x) / max(view.fog.y - view.fog.x, 1e-4));
    if (view.fog.w > 0.0) {
        f = f * exp(-max(P.y - view.fog.z, 0.0) * view.fog.w);
    }
    return f * view.fog_color.a;
}

// Frostbite specular occlusion from ambient occlusion (Lagarde & de Rousiers 2014, eq. 54).
fn specular_occlusion(NoV: f32, ao: f32, roughness: f32) -> f32 {
    return saturate(pow(NoV + ao, exp2(-16.0 * roughness - 1.0)) - 1.0 + ao);
}

fn shade(in: VOut, front: bool, base: vec4<f32>) -> vec3<f32> {
    // Sample everything first: implicit-derivative samples must stay in uniform control flow.
    let tn = textureSample(normal_tex, mat_samp, pick_uv(mat.sets.z, in.uv, in.uv1)).rgb * 2.0 - 1.0;
    let mr = textureSample(mr_tex, mat_samp, pick_uv(mat.sets.y, in.uv, in.uv1));
    let occlusion = textureSample(occlusion_tex, mat_samp, pick_uv(mat.sets.w, in.uv, in.uv1)).r;
    let emissive = mat.emissive.rgb * textureSample(emissive_tex, mat_samp, pick_uv(mat.sets2.x, in.uv, in.uv1)).rgb;
    let unlit = mat.alpha.y > 0.5 || in.params.y > 0.5;
    if (unlit) {
        return base.rgb;
    }
    var Ng = normalize(in.normal);
    var T = in.tangent.xyz;
    if (mat.alpha.z > 0.5 && !front) {
        Ng = -Ng;
    }
    // Normal map in MikkTSpace (glTF: bitangent = cross(N, T) * w); not renormalised per
    // pixel before use, as the reference implementation expects.
    var N = Ng;
    if (dot(T, T) > 1e-8) {
        let B = cross(Ng, T) * in.tangent.w * select(1.0, -1.0, mat.alpha.z > 0.5 && !front);
        let nt = vec3<f32>(tn.xy * mat.pbr.z, tn.z);
        N = normalize(nt.x * T + nt.y * B + nt.z * Ng);
    }
    let metallic = saturate(mat.pbr.x * mr.b);
    let perceptual = clamp(mat.pbr.y * mr.g, 0.089, 1.0);
    let ao = 1.0 + mat.pbr.w * (occlusion - 1.0);
    var s: Surface;
    s.P = in.world;
    s.N = N;
    s.V = select(normalize(view.cam_pos.xyz - in.world), -view.cam_fwd.xyz, view.cam_pos.w > 0.5);
    s.NoV = max(dot(N, s.V), 1e-4);
    s.diffuse = base.rgb * (1.0 - metallic);
    s.f0 = mix(vec3<f32>(0.04), base.rgb, metallic);
    s.perceptual = perceptual;
    s.roughness = perceptual * perceptual;
    s.F_ab = textureSampleLevel(dfg_lut, clamp_samp, vec2<f32>(s.NoV, perceptual), 0.0).rg;

    var color = vec3<f32>(0.0);
    if (view.sun_color.r + view.sun_color.g + view.sun_color.b > 0.0) {
        color += direct(s, view.sun_dir.xyz, view.sun_color.rgb, 1.0) * sun_shadow(in.world, Ng);
    }
    if (view.fill_color.r + view.fill_color.g + view.fill_color.b > 0.0) {
        color += direct(s, view.fill_dir.xyz, view.fill_color.rgb, 1.0);
    }
    let lights = u32(view.misc.y);
    for (var k = 0u; k < lights; k = k + 1u) {
        let l = view.points[k];
        let to = l.pos_range.xyz - in.world;
        let d2 = dot(to, to);
        let f = d2 * l.pos_range.w;
        let window = saturate(1.0 - f * f);
        let atten = window * window / max(d2, 1e-4);
        if (atten > 0.0) {
            let L = to * inverseSqrt(max(d2, 1e-8));
            // Sphere lights: widen the highlight by the light's angular size (Karis 2013).
            let r = l.color_radius.w;
            let a2 = saturate(s.roughness + r / (2.0 * sqrt(max(d2, 1e-8))));
            let norm = s.roughness / max(a2, 1e-4);
            color += direct(s, L, l.color_radius.rgb * atten, norm * norm);
        }
    }
    // Indirect light: environment (split sum, Bevy's multiple-scattering form) and ambient.
    let so = specular_occlusion(s.NoV, ao, s.roughness);
    let spec_occl = saturate(dot(s.f0, vec3<f32>(50.0 * 0.33)));
    if (view.env.w > 0.5) {
        let R = reflect(-s.V, N);
        let smooth_ = saturate(1.0 - s.roughness);
        let Rd = mix(N, R, smooth_ * (sqrt(smooth_) + s.roughness));
        let radiance = textureSampleLevel(env_map, env_samp, env_dir(Rd), perceptual * view.env.z).rgb * view.ambient.w;
        let irradiance = sh_irradiance(env_dir(N)) * view.ambient.w;
        let Ems = 1.0 - (s.F_ab.x + s.F_ab.y);
        let f0d = vec3<f32>(0.04);
        let fss_d = (f0d * s.F_ab.x + s.F_ab.y) * spec_occl;
        let fss_m = (base.rgb * s.F_ab.x + s.F_ab.y) * spec_occl;
        let favg_d = f0d + (1.0 - f0d) / 21.0;
        let favg_m = base.rgb + (1.0 - base.rgb) / 21.0;
        let fms_d = fss_d * favg_d / (1.0 - Ems * favg_d) * Ems;
        let fms_m = fss_m * favg_m / (1.0 - Ems * favg_m) * Ems;
        let FssEss = mix(fss_d, fss_m, metallic);
        let FmsEms = mix(fms_d, fms_m, metallic);
        let kD = s.diffuse * (1.0 - (fss_d + fms_d));
        color += (FmsEms + kD) * irradiance * ao + FssEss * radiance * so;
    }
    // Uniform ambient as Bevy's pbr_ambient: both lobes through the DFG terms.
    let ab1 = textureSampleLevel(dfg_lut, clamp_samp, vec2<f32>(s.NoV, 1.0), 0.0).rg;
    let amb_diffuse = s.diffuse * ab1.x + ab1.y;
    let amb_spec = (s.f0 * s.F_ab.x + s.F_ab.y) * spec_occl;
    color += (amb_diffuse * ao + amb_spec * so) * view.ambient.rgb;
    return color + emissive;
}

fn finish(in: VOut, rgb: vec3<f32>, a: f32, additive: bool) -> vec4<f32> {
    var c = rgb;
    // Hit flash toward white (in display terms: about 1.0 after exposure).
    c = mix(c, vec3<f32>(1.2), in.params.x);
    let f = fog_factor(in.world);
    c = mix(c, view.fog_color.rgb, f);
    if (additive) {
        return vec4<f32>(c * a * (1.0 - f), 0.0);
    }
    return vec4<f32>(c * a, a);
}

fn base_color(in: VOut) -> vec4<f32> {
    return mat.base * in.color * textureSample(base_tex, mat_samp, pick_uv(mat.sets.x, in.uv, in.uv1));
}

@fragment
fn fs_opaque(in: VOut, @builtin(front_facing) front: bool) -> @location(0) vec4<f32> {
    let base = base_color(in);
    return finish(in, shade(in, front, base), 1.0, false);
}

// Alpha mask with MSAA: the alpha drives sample coverage, sharpened to the cutoff over one
// pixel of screen-space change (Golus, "Anti-aliased Alpha Test", 2017).
@fragment
fn fs_mask(in: VOut, @builtin(front_facing) front: bool) -> @location(0) vec4<f32> {
    let base = base_color(in);
    let cutoff = mat.alpha.x;
    let a = saturate((base.a - cutoff) / max(fwidth(base.a), 1e-4) + 0.5);
    let c = finish(in, shade(in, front, base), 1.0, false);
    return vec4<f32>(c.rgb, a);
}

// Alpha mask without MSAA.
@fragment
fn fs_cutout(in: VOut, @builtin(front_facing) front: bool) -> @location(0) vec4<f32> {
    let base = base_color(in);
    let c = finish(in, shade(in, front, base), 1.0, false);
    if (base.a < mat.alpha.x) {
        discard;
    }
    return c;
}

// Alpha blend (premultiplied output); additive materials output alpha 0. Opaque and mask
// materials come here when drawn with an opacity below 1: glTF says their colour alpha
// means nothing (Ryzom armour keeps a specular mask there), so only the opacity counts.
@fragment
fn fs_blend(in: VOut, @builtin(front_facing) front: bool) -> @location(0) vec4<f32> {
    let base = base_color(in);
    let mode = u32(mat.alpha.w + 0.5);
    var a = base.a;
    if (mode < 2u) {
        a = in.opacity;
    }
    let c = finish(in, shade(in, front, base), a, mode == 3u);
    if (mode == 1u && base.a < mat.alpha.x * in.opacity) {
        discard;
    }
    return c;
}

// Depth only (colour writes are masked off), with the holes `fs_blend` leaves.
@fragment
fn fs_depth(in: VOut) -> @location(0) vec4<f32> {
    let a = base_color(in).a;
    if (u32(mat.alpha.w + 0.5) == 1u && a < mat.alpha.x * in.opacity) {
        discard;
    }
    return vec4<f32>(0.0);
}

// ------------------------------------------------------------------ quads

@group(1) @binding(0) var quad_tex: texture_2d<f32>;
@group(1) @binding(1) var quad_samp: sampler;

struct QIn {
    @builtin(vertex_index) vi: u32,
    @location(0) a: vec3<f32>,
    @location(1) kind: f32,
    @location(2) b: vec3<f32>,
    @location(3) size: f32,
    @location(4) c: vec3<f32>,
    @location(5) rot: f32,
    @location(6) uv: vec4<f32>,
    @location(7) color: vec4<f32>,
};

struct QOut {
    @builtin(position) clip: vec4<f32>,
    @location(0) uv: vec2<f32>,
    @location(1) color: vec4<f32>,
    @location(2) fog: f32,
};

@vertex
fn vs_quad(q: QIn) -> QOut {
    let corner = vec2<f32>(f32(q.vi & 1u), f32(q.vi >> 1u));
    let xy = corner * 2.0 - 1.0;
    var p: vec3<f32>;
    if (q.kind < 0.5) {
        p = q.a + xy.x * q.b + xy.y * q.c;
    } else if (q.kind < 1.5) {
        let cs = cos(q.rot);
        let sn = sin(q.rot);
        let r = view.cam_right.xyz * cs + view.cam_up.xyz * sn;
        let u = -view.cam_right.xyz * sn + view.cam_up.xyz * cs;
        p = q.a + (xy.x * r - xy.y * u) * q.size;
    } else {
        let dir = q.b - q.a;
        let to_cam = select(view.cam_pos.xyz - q.a, -view.cam_fwd.xyz, view.cam_pos.w > 0.5);
        var side = cross(dir, to_cam);
        side = side * inverseSqrt(max(dot(side, side), 1e-12));
        p = mix(q.a, q.b, corner.y) + side * (xy.x * q.size);
    }
    var o: QOut;
    o.clip = view.view_proj * vec4<f32>(p, 1.0);
    o.uv = mix(q.uv.xy, q.uv.zw, corner);
    o.color = q.color;
    o.fog = fog_factor(p);
    return o;
}

@fragment
fn fs_quad(i: QOut) -> @location(0) vec4<f32> {
    let t = textureSample(quad_tex, quad_samp, i.uv);
    var c = t * i.color;
    // Premultiplied: alpha-blended quads fade to fog, additive ones (alpha 0) fade out.
    c = vec4<f32>(mix(c.rgb, view.fog_color.rgb * c.a, i.fog) * select(1.0, 1.0 - i.fog, i.color.a <= 0.0), c.a);
    return c;
}
