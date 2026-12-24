// Palmkiln PBR post-processing: bloom and the finish (tone mapping) draw.
//
// Bloom follows Jimenez, "Next Generation Post Processing in Call of Duty: Advanced
// Warfare" (SIGGRAPH 2014) as Bevy 0.20 implements it (bevy_post_process/src/bloom):
// a 13-tap downsample with a Karis average on the first pass and a soft-knee threshold,
// then 3x3 tent upsamples blended with Bevy's per-mip energy-conserving factors. The last
// upsample, into the scene, happens here in the finish draw instead of a pass of its own.

struct VOut {
    @builtin(position) pos: vec4<f32>,
    @location(0) uv: vec2<f32>,
};

@vertex
fn vs_full(@builtin(vertex_index) i: u32) -> VOut {
    let uv = vec2<f32>(f32((i << 1u) & 2u), f32(i & 2u));
    var o: VOut;
    o.pos = vec4<f32>(uv * vec2<f32>(2.0, -2.0) + vec2<f32>(-1.0, 1.0), 0.0, 1.0);
    o.uv = uv;
    return o;
}

// ------------------------------------------------------------------ bloom

struct BloomU {
    // threshold, threshold - knee, 2 * knee, 0.25 / knee
    threshold: vec4<f32>,
};

@group(0) @binding(0) var bloom_in: texture_2d<f32>;
@group(0) @binding(1) var bloom_samp: sampler;
@group(0) @binding(2) var<uniform> bloom_u: BloomU;

fn luminance(v: vec3<f32>) -> f32 {
    return dot(v, vec3<f32>(0.2126, 0.7152, 0.0722));
}

fn karis(c: vec3<f32>) -> f32 {
    return 1.0 / (1.0 + luminance(c) * 0.25);
}

fn soft_threshold(c: vec3<f32>) -> vec3<f32> {
    let t = bloom_u.threshold;
    let brightness = max(c.r, max(c.g, c.b));
    var soft = clamp(brightness - t.y, 0.0, t.z);
    soft = soft * soft * t.w;
    let contribution = max(brightness - t.x, soft) / max(brightness, 1e-5);
    return c * contribution;
}

fn tap(uv: vec2<f32>, d: vec2<f32>) -> vec3<f32> {
    return textureSampleLevel(bloom_in, bloom_samp, uv + d, 0.0).rgb;
}

fn down13(uv: vec2<f32>, first: bool) -> vec3<f32> {
    let ps = 1.0 / vec2<f32>(textureDimensions(bloom_in));
    let pl = 2.0 * ps;
    let a = tap(uv, vec2<f32>(-pl.x, pl.y));
    let b = tap(uv, vec2<f32>(0.0, pl.y));
    let c = tap(uv, vec2<f32>(pl.x, pl.y));
    let d = tap(uv, vec2<f32>(-pl.x, 0.0));
    let e = tap(uv, vec2<f32>(0.0, 0.0));
    let f = tap(uv, vec2<f32>(pl.x, 0.0));
    let g = tap(uv, vec2<f32>(-pl.x, -pl.y));
    let h = tap(uv, vec2<f32>(0.0, -pl.y));
    let i = tap(uv, vec2<f32>(pl.x, -pl.y));
    let j = tap(uv, vec2<f32>(-ps.x, ps.y));
    let k = tap(uv, vec2<f32>(ps.x, ps.y));
    let l = tap(uv, vec2<f32>(-ps.x, -ps.y));
    let m = tap(uv, vec2<f32>(ps.x, -ps.y));
    if (first) {
        var g0 = (a + b + d + e) * (0.125 / 4.0);
        var g1 = (b + c + e + f) * (0.125 / 4.0);
        var g2 = (d + e + g + h) * (0.125 / 4.0);
        var g3 = (e + f + h + i) * (0.125 / 4.0);
        var g4 = (j + k + l + m) * (0.5 / 4.0);
        g0 *= karis(g0);
        g1 *= karis(g1);
        g2 *= karis(g2);
        g3 *= karis(g3);
        g4 *= karis(g4);
        return g0 + g1 + g2 + g3 + g4;
    }
    var s = (a + c + g + i) * 0.03125;
    s += (b + d + f + h) * 0.0625;
    s += (e + j + k + l + m) * 0.125;
    return s;
}

@fragment
fn fs_down_first(i: VOut) -> @location(0) vec4<f32> {
    var s = clamp(down13(i.uv, true), vec3<f32>(1e-4), vec3<f32>(6.0e4));
    if (bloom_u.threshold.x > 0.0) {
        s = soft_threshold(s);
    }
    return vec4<f32>(s, 1.0);
}

@fragment
fn fs_down(i: VOut) -> @location(0) vec4<f32> {
    return vec4<f32>(down13(i.uv, false), 1.0);
}

fn tent(tex: texture_2d<f32>, uv: vec2<f32>) -> vec3<f32> {
    let p = 1.0 / vec2<f32>(textureDimensions(tex));
    let s = bloom_samp;
    var c = textureSampleLevel(tex, s, uv, 0.0).rgb * 0.25;
    c += (textureSampleLevel(tex, s, uv + vec2<f32>(0.0, p.y), 0.0).rgb + textureSampleLevel(tex, s, uv + vec2<f32>(-p.x, 0.0), 0.0).rgb
        + textureSampleLevel(tex, s, uv + vec2<f32>(p.x, 0.0), 0.0).rgb + textureSampleLevel(tex, s, uv + vec2<f32>(0.0, -p.y), 0.0).rgb) * 0.125;
    c += (textureSampleLevel(tex, s, uv + vec2<f32>(-p.x, p.y), 0.0).rgb + textureSampleLevel(tex, s, uv + vec2<f32>(p.x, p.y), 0.0).rgb
        + textureSampleLevel(tex, s, uv + vec2<f32>(-p.x, -p.y), 0.0).rgb + textureSampleLevel(tex, s, uv + vec2<f32>(p.x, -p.y), 0.0).rgb) * 0.0625;
    return c;
}

@fragment
fn fs_up(i: VOut) -> @location(0) vec4<f32> {
    return vec4<f32>(tent(bloom_in, i.uv), 1.0);
}

// ------------------------------------------------------------------ finish

struct FinishU {
    // bloom factor at mip 0, tone map (0 Tony, 1 PBR Neutral, 2 ACES, 3 none), dither, alpha out
    a: vec4<f32>,
    // midtone contrast, midtone saturation, post saturation, vignette
    grade: vec4<f32>,
};

@group(0) @binding(0) var scene_hdr: texture_2d<f32>;
@group(0) @binding(1) var bloom_mip0: texture_2d<f32>;
@group(0) @binding(2) var lin_samp: sampler;
@group(0) @binding(3) var tony_lut: texture_3d<f32>;
@group(0) @binding(4) var<uniform> fin: FinishU;

fn tony(c: vec3<f32>) -> vec3<f32> {
    // Tony McMapface: sample the 48^3 LUT at c / (c + 1) (the LUT's own encoding).
    let uv = (c / (c + 1.0)) * (47.0 / 48.0) + 0.5 / 48.0;
    return textureSampleLevel(tony_lut, lin_samp, saturate(uv), 0.0).rgb;
}

// Khronos PBR Neutral (https://github.com/KhronosGroup/ToneMapping/tree/main/PBR_Neutral).
fn pbr_neutral(c_in: vec3<f32>) -> vec3<f32> {
    let start = 0.8 - 0.04;
    let desat = 0.15;
    let x = min(c_in.r, min(c_in.g, c_in.b));
    let offset = select(0.04, x - 6.25 * x * x, x < 0.08);
    let c = c_in - offset;
    let peak = max(c.r, max(c.g, c.b));
    if (peak < start) {
        return c;
    }
    let d = 1.0 - start;
    let new_peak = 1.0 - d * d / (peak + d - start);
    let scaled = c * (new_peak / peak);
    let g = 1.0 - 1.0 / (desat * (peak - new_peak) + 1.0);
    return mix(scaled, vec3<f32>(new_peak), g);
}

fn aces(c: vec3<f32>) -> vec3<f32> {
    return saturate((c * (2.51 * c + 0.03)) / (c * (2.43 * c + 0.59) + 0.14));
}

// Bevy's sectional grading, midtones only: contrast about 0.5 and saturation, weighted by
// the average level with the 0.2..0.7 midtone range and 0.1 margins.
fn grade_midtones(c_in: vec3<f32>) -> vec3<f32> {
    var c = c_in;
    let level = (c.r + c.g + c.b) / 3.0;
    let lo = 0.2;
    let hi = 0.7;
    let m = 0.1;
    var w = 0.0;
    if (level < lo - m) {
        w = 0.0;
    } else if (level < lo + m) {
        w = (level - lo) * (0.5 / m) + 0.5;
    } else if (level < hi - m) {
        w = 1.0;
    } else if (level < hi + m) {
        w = 1.0 - ((level - hi) * (0.5 / m) + 0.5);
    }
    let contrast = mix(1.0, fin.grade.x, w);
    let sat = mix(1.0, fin.grade.y, w);
    let l = luminance(c);
    c = l + sat * (c - l);
    c = 0.5 + (c - 0.5) * contrast;
    return max(c, vec3<f32>(0.0));
}

fn srgb_encode(c: vec3<f32>) -> vec3<f32> {
    let lo = c * 12.92;
    let hi = 1.055 * pow(c, vec3<f32>(1.0 / 2.4)) - 0.055;
    return select(hi, lo, c <= vec3<f32>(0.0031308));
}

@fragment
fn fs_finish(i: VOut) -> @location(0) vec4<f32> {
    let hdr = textureSampleLevel(scene_hdr, lin_samp, i.uv, 0.0);
    var c = hdr.rgb;
    let k = fin.a.x;
    if (k > 0.0) {
        // Energy-conserving composite of the bloom chain (Bevy's final upsample).
        let p = 1.0 / vec2<f32>(textureDimensions(bloom_mip0));
        let s = lin_samp;
        let uv = i.uv;
        var b = textureSampleLevel(bloom_mip0, s, uv, 0.0).rgb * 0.25;
        b += (textureSampleLevel(bloom_mip0, s, uv + vec2<f32>(0.0, p.y), 0.0).rgb + textureSampleLevel(bloom_mip0, s, uv + vec2<f32>(-p.x, 0.0), 0.0).rgb
            + textureSampleLevel(bloom_mip0, s, uv + vec2<f32>(p.x, 0.0), 0.0).rgb + textureSampleLevel(bloom_mip0, s, uv + vec2<f32>(0.0, -p.y), 0.0).rgb) * 0.125;
        b += (textureSampleLevel(bloom_mip0, s, uv + vec2<f32>(-p.x, p.y), 0.0).rgb + textureSampleLevel(bloom_mip0, s, uv + vec2<f32>(p.x, p.y), 0.0).rgb
            + textureSampleLevel(bloom_mip0, s, uv + vec2<f32>(-p.x, -p.y), 0.0).rgb + textureSampleLevel(bloom_mip0, s, uv + vec2<f32>(p.x, -p.y), 0.0).rgb) * 0.0625;
        c = c * (1.0 - k) + b * k;
    }
    c = grade_midtones(max(c, vec3<f32>(0.0)));
    let mode = u32(fin.a.y + 0.5);
    if (mode == 0u) {
        c = tony(c);
    } else if (mode == 1u) {
        c = pbr_neutral(c);
    } else if (mode == 2u) {
        c = aces(c);
    } else {
        c = saturate(c);
    }
    let l = luminance(c);
    c = max(mix(vec3<f32>(l), c, fin.grade.z), vec3<f32>(0.0));
    if (fin.grade.w > 0.0) {
        let d = (i.uv - 0.5) * vec2<f32>(1.0, 0.8);
        c = c * (1.0 - fin.grade.w * smoothstep(0.25, 0.75, length(d) * 1.2));
    }
    var out = srgb_encode(saturate(c));
    // With an alpha channel (backdrop, transparent clear) the result is premultiplied.
    let a = select(1.0, saturate(hdr.a), fin.a.w > 0.5);
    if (fin.a.z > 0.5) {
        // Bevy's screen-space dither, one 8-bit step.
        var d = vec3<f32>(dot(vec2<f32>(171.0, 231.0), i.pos.xy));
        d = fract(d / vec3<f32>(103.0, 71.0, 97.0));
        out = out + (d - 0.5) * (a / 255.0);
    }
    return vec4<f32>(out, a);
}
