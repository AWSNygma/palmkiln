// Palmkiln PBR environments: one face and mip of the prefiltered specular cube map from an
// equirectangular source with mips.
//
// GGX importance sampling with N = V = R (Karis, "Real Shading in Unreal Engine 4", 2013),
// each sample read from the source mip whose texel matches the sample's solid angle
// (Colbert & Krivanek, "GPU-Based Importance Sampling", GPU Gems 3 ch. 20).

const PI: f32 = 3.141592653589793;

struct EnvU {
    // face, perceptual roughness, sample count, source texel solid angle
    a: vec4<f32>,
};

@group(0) @binding(0) var src: texture_2d<f32>;
@group(0) @binding(1) var samp: sampler;
@group(0) @binding(2) var<uniform> u: EnvU;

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

// Cube face texel to direction (the layout Metal and wgpu sample cube maps with).
fn face_dir(face: u32, uv: vec2<f32>) -> vec3<f32> {
    let a = uv * 2.0 - 1.0;
    var d: vec3<f32>;
    switch face {
        case 0u: { d = vec3<f32>(1.0, -a.y, -a.x); }
        case 1u: { d = vec3<f32>(-1.0, -a.y, a.x); }
        case 2u: { d = vec3<f32>(a.x, 1.0, a.y); }
        case 3u: { d = vec3<f32>(a.x, -1.0, -a.y); }
        case 4u: { d = vec3<f32>(a.x, -a.y, 1.0); }
        default: { d = vec3<f32>(-a.x, -a.y, -1.0); }
    }
    return normalize(d);
}

// Equirectangular lookup: row 0 is +Y, the image centre faces -Z.
fn equirect_uv(d: vec3<f32>) -> vec2<f32> {
    let u = atan2(d.x, -d.z) / (2.0 * PI) + 0.5;
    let v = acos(clamp(d.y, -1.0, 1.0)) / PI;
    return vec2<f32>(u, v);
}

fn radical_inverse(i: u32) -> f32 {
    var b = i;
    b = (b << 16u) | (b >> 16u);
    b = ((b & 0x55555555u) << 1u) | ((b & 0xAAAAAAAAu) >> 1u);
    b = ((b & 0x33333333u) << 2u) | ((b & 0xCCCCCCCCu) >> 2u);
    b = ((b & 0x0F0F0F0Fu) << 4u) | ((b & 0xF0F0F0F0u) >> 4u);
    b = ((b & 0x00FF00FFu) << 8u) | ((b & 0xFF00FF00u) >> 8u);
    return f32(b) * 2.3283064365386963e-10;
}

@fragment
fn fs_prefilter(i: VOut) -> @location(0) vec4<f32> {
    let N = face_dir(u32(u.a.x + 0.5), i.uv);
    let perceptual = u.a.y;
    if (perceptual <= 0.0) {
        return vec4<f32>(textureSampleLevel(src, samp, equirect_uv(N), 0.0).rgb, 1.0);
    }
    let a = perceptual * perceptual;
    let a2 = a * a;
    let up = select(vec3<f32>(1.0, 0.0, 0.0), vec3<f32>(0.0, 1.0, 0.0), abs(N.y) < 0.999);
    let T = normalize(cross(up, N));
    let B = cross(N, T);
    let n = u32(u.a.z);
    var sum = vec3<f32>(0.0);
    var weight = 0.0;
    for (var k = 0u; k < n; k = k + 1u) {
        let xi = vec2<f32>(f32(k) / f32(n), radical_inverse(k));
        let phi = 2.0 * PI * xi.x;
        let cos_t = sqrt((1.0 - xi.y) / (1.0 + (a2 - 1.0) * xi.y));
        let sin_t = sqrt(1.0 - cos_t * cos_t);
        let H = T * (sin_t * cos(phi)) + B * (sin_t * sin(phi)) + N * cos_t;
        let L = 2.0 * dot(N, H) * H - N;
        let NoL = dot(N, L);
        if (NoL > 0.0) {
            let NoH = saturate(cos_t);
            let d = (NoH * NoH * (a2 - 1.0) + 1.0);
            let D = a2 / (PI * d * d);
            // pdf(L) = D * NoH / (4 VoH), with V = N so VoH = NoH.
            let pdf = D * 0.25 + 1e-6;
            let omega_s = 1.0 / (f32(n) * pdf);
            let lod = max(0.5 * log2(omega_s / u.a.w) + 1.0, 0.0);
            sum += textureSampleLevel(src, samp, equirect_uv(L), lod).rgb * NoL;
            weight += NoL;
        }
    }
    return vec4<f32>(sum / max(weight, 1e-6), 1.0);
}
