//! Height-blended terrain: one quad over the map, drawn before the sprite
//! layers. A small splat texture (one texel per tile, linearly filtered)
//! says how much of each material a point has; the materials' own height
//! maps decide which one shows through at a transition, so edges follow
//! stones, leaves and grass instead of a soft blur.
//!
//! Materials are a 2D array of square RGBA8 layers (rgb = lit albedo,
//! a = height). The last material layer is noise: r,g distort the splat
//! lookup, b varies brightness at large scale to hide repetition.
//! The splat is a 2-layer array of `w x h` RGBA8: layer 0 = materials 0-3,
//! layer 1 = materials 4-6; alpha = historical P62 broad relief.
//! P61B additionally supplies a registered projected RGBA8 relief field.

pub const MATERIALS: u32 = 8;

/// Optional application-supplied material response. The unextended
/// shader remains exactly the historical source.
pub(crate) fn extended_shader(fragment: &str) -> String {
    let binding =
        "@group(1) @binding(5) var geological: texture_2d<f32>;";

    let point =
        "    // P61C: shallow mineral accumulation";

    assert_eq!(SHADER.matches(binding).count(), 1);
    assert_eq!(SHADER.matches(point).count(), 1);

    let shader = SHADER.replacen(
        binding,
        &format!(
            "{}\n@group(1) @binding(6) var extension_field: texture_2d<f32>;",
            binding,
        ),
        1,
    );

    shader.replacen(
        point,
        &format!("{}\n{}", fragment, point),
        1,
    )
}

pub(crate) const SHADER: &str = r#"
struct Cam { scale: vec2<f32>, offset: vec2<f32> };
@group(0) @binding(0) var<uniform> cam: Cam;
struct T { size: vec2<f32>, repeat: f32, time: f32 };
@group(1) @binding(0) var<uniform> tu: T;
@group(1) @binding(1) var mats: texture_2d_array<f32>;
@group(1) @binding(2) var splat: texture_2d_array<f32>;
@group(1) @binding(3) var wrap: sampler;
@group(1) @binding(4) var clampd: sampler;
@group(1) @binding(5) var geological: texture_2d<f32>;

struct VO { @builtin(position) clip: vec4<f32>, @location(0) p: vec2<f32> };

@vertex
fn vs(@builtin(vertex_index) vi: u32) -> VO {
    let c = vec2<f32>(f32(vi & 1u), f32(vi >> 1u));
    let p = c * tu.size;
    var o: VO;
    o.clip = vec4<f32>(p * cam.scale + cam.offset, 0.0, 1.0);
    o.p = p;
    return o;
}

fn rot(p: vec2<f32>, a: f32) -> vec2<f32> {
    let c = cos(a);
    let s = sin(a);
    return vec2<f32>(p.x * c - p.y * s, p.x * s + p.y * c);
}

@fragment
fn fs(i: VO) -> @location(0) vec4<f32> {
    let p = i.p;
    let nz = textureSample(mats, wrap, p / 19.0, 7);

    // Preserve the identity of the gameplay tile at its centre.
    // Only the transition towards its neighbours is substantially warped.
    let local = abs(fract(p) - vec2<f32>(0.5));
    let edge = smoothstep(0.12, 0.46, max(local.x, local.y));
    let warp = (nz.rg - vec2<f32>(0.5)) * (0.08 + 0.60 * edge);
    let sp = (p + warp) / tu.size;
    let s0 = textureSample(splat, clampd, sp, 0);
    let s1 = textureSample(splat, clampd, sp, 1);
    var w = array<f32, 7>(s0.r, s0.g, s0.b, s0.a, s1.r, s1.g, s1.b);
    // Each material at its own angle and offset so seams never line up.
    let fractured = tu.repeat < 0.0;
    let material_repeat = abs(tu.repeat);
    let q = p / material_repeat;
    var m: array<vec4<f32>, 7>;
    m[0] = textureSample(mats, wrap, rot(q, 0.0), 0);
    m[1] = textureSample(mats, wrap, rot(q, 1.1) + vec2<f32>(0.31, 0.17), 1);
    m[2] = textureSample(mats, wrap, rot(q * 0.8, 2.3) + vec2<f32>(0.57, 0.83), 2);
    m[3] = textureSample(mats, wrap, rot(q, 0.6) + vec2<f32>(0.11, 0.49), 3);
    let flow = vec2<f32>(tu.time * 0.011, tu.time * 0.007);
    let wa = textureSample(mats, wrap, q * 0.7 + flow, 4);
    let wb = textureSample(mats, wrap, rot(q * 0.9, 1.7) - flow * 1.3, 4);
    m[4] = (wa + wb) * 0.5;
    m[5] = textureSample(mats, wrap, rot(q * 0.6, 0.9) + vec2<f32>(0.71, 0.29), 5);
    m[6] = textureSample(mats, wrap, rot(q, 2.9) + vec2<f32>(0.23, 0.61), 6);
    // P62: one broad geological light field, independent of tile frequency.
    let relief = (s1.a - 0.5) * 0.64;
    m[5] = vec4<f32>(
        m[5].rgb * vec3<f32>(1.03, 1.0, 0.96) * (0.96 + relief),
        m[5].a
    );

    // P61B: the existing mountain classification is authoritative.
    // The registered field changes its appearance, not its coverage.
    let geological_size = textureDimensions(geological, 0);

    let rock_grad = rot(q * 0.83, 2.3);
    let rock_dx = dpdx(rock_grad);
    let rock_dy = dpdy(rock_grad);

    let face_grad = rot(q * 0.73, 0.9);
    let face_dx = dpdx(face_grad);
    let face_dy = dpdy(face_grad);

    // P61C: projected face material owns a separate photographic
    // coordinate system. Its vertical extent is not reconstructed
    // from a narrow horizontal source interval.
    let cliff_q = vec2<f32>(
        p.x * 0.96 + p.y * 0.135,
        p.y * 1.04 - p.x * 0.087
    ) / material_repeat;

    let cliff_grad = rot(cliff_q, -0.31);
    let cliff_dx = dpdx(cliff_grad);
    let cliff_dy = dpdy(cliff_grad);

    // Explicit source gradients are evaluated in uniform control flow.
    // The historical sampling path below retains its original gradients.
    var projected_q = q;

    if (fractured) {
        let projected_field = textureSampleLevel(
            geological, clampd, p / tu.size, 0.0
        );

        projected_q = (
            p + vec2<f32>(
                0.0, projected_field.b * 1.92 * 0.70710678
            )
        ) / material_repeat;
    }

    let cap_grad = rot(projected_q * 0.83, 2.3);
    let cap_dx = dpdx(cap_grad);
    let cap_dy = dpdy(cap_grad);

    let weather_grad = rot(projected_q * 0.73, 0.9);
    let weather_dx = dpdx(weather_grad);
    let weather_dy = dpdy(weather_grad);

    if (geological_size.x > 1u && w[5] > 0.002) {
        let field = textureSampleLevel(
            geological, clampd, p / tu.size, 0.0
        );

        let height = field.b * 1.92;
        let steep = field.g;
        let cavity = field.a;

        // Reconstruct the source-side north/south material position.
        let source_p = p + vec2<f32>(
            0.0, height * 0.70710678
        );

        let source_q = source_p / material_repeat;

        // Preserve the existing rock material's photographed direction.
        let bed = textureSampleGrad(
            mats, wrap,
            rot(source_q * 0.83, 2.3)
                + vec2<f32>(0.57, 0.83),
            2, rock_dx, rock_dy
        );

        let exposed = textureSampleGrad(
            mats, wrap,
            rot(source_q * 0.73, 0.9)
                + vec2<f32>(0.71, 0.29),
            5, face_dx, face_dy
        );

        // Prefer the geological colour family already established by
        // the natural rock field. The faces remain cooler than the caps.
        let mineral = bed.rgb * vec3<f32>(0.93, 0.94, 0.92);
        let lichen = exposed.rgb * vec3<f32>(1.07, 1.01, 0.93);

        let high = smoothstep(0.12, 1.10, height);

        let blend_rock = clamp(
            0.68 + steep * 0.21 - high * 0.23,
            0.38, 0.92
        );

        var rock = mix(lichen, mineral, blend_rock);

        if (fractured) {
            let cap_stone = textureSampleGrad(
                mats, wrap,
                rot(source_q * 0.83, 2.3)
                    + vec2<f32>(0.57, 0.83),
                2, cap_dx, cap_dy
            );

            let cap_weather = textureSampleGrad(
                mats, wrap,
                rot(source_q * 0.73, 0.9)
                    + vec2<f32>(0.71, 0.29),
                5, weather_dx, weather_dy
            );

            let face = textureSampleGrad(
                mats, wrap,
                cliff_grad + vec2<f32>(0.173, 0.638),
                2, cliff_dx, cliff_dy
            );

            let cap = mix(
                cap_weather.rgb * vec3<f32>(1.055, 1.012, 0.945),
                cap_stone.rgb * vec3<f32>(0.945, 0.948, 0.928),
                clamp(0.67 - high * 0.19, 0.43, 0.71)
            );

            let face_mineral = face.rgb
                * vec3<f32>(0.96, 0.963, 0.958);

            // Mineral breakup across exposed faces. Retain some cap
            // continuity at shallow transitions, without dragging cap
            // photography down the steepest portions.
            let face_weight = smoothstep(
                0.12, 0.82,
                steep + (face.a - 0.5) * 0.105
            );

            rock = mix(cap, face_mineral, face_weight * 0.95);
        }

        // Large-plane directional response from projected topography.
        let directional = clamp(
            1.0 + (field.r - 0.5019608) * 1.05,
            0.49, 1.23
        );

        // Exposed lower shelves are warm-grey. Recessed faces retain
        // cool reflected light instead of collapsing to black.
        let face_tint = mix(
            vec3<f32>(1.0, 0.99, 0.945),
            vec3<f32>(0.86, 0.91, 0.99),
            steep * 0.79
        );

        rock *= face_tint;
        rock *= directional;
        rock *= 1.0 - cavity * 0.36;

        // A small lifted value on upper sunlit planes.
        rock += vec3<f32>(0.016, 0.014, 0.010)
            * high * (1.0 - steep);

        let strength = smoothstep(0.025, 0.29, w[5]);

        m[5] = vec4<f32>(
            mix(m[5].rgb, rock, strength),
            m[5].a
        );
    }

    // Material height perturbs an existing transition rather than allowing
    // a trace weight to replace the dominant ground material.
    var top = -10.0;
    for (var k = 0; k < 7; k++) {
        if (w[k] > 0.002) {
            let relief = (m[k].a - 0.5) * 0.38;
            top = max(top, w[k] + relief);
        }
    }

    var acc = vec3<f32>(0.0);
    var sum = 0.0;
    for (var k = 0; k < 7; k++) {
        let h = w[k] + (m[k].a - 0.5) * 0.38;
        let b = w[k] * max(h - top + 0.21, 0.0);
        acc += m[k].rgb * b;
        sum += b;
    }

    var col = acc / max(sum, 1e-4);

    // P61C: shallow mineral accumulation and a bounded receiving shadow
    // on existing earth. No terrain-classification mutation, sprite
    // coverage, occupancy change or independent draw pass.
    if (fractured && geological_size.x > 1u) {
        let ground = clamp(w[0] + w[3] + w[6], 0.0, 1.0);

        // Keep the geologically distinct resource, forest and water
        // materials out of the receiving treatment.
        let receiver = ground
            * (1.0 - smoothstep(0.035, 0.40, w[2] + w[1] + w[4]))
            * (1.0 - smoothstep(0.09, 0.68, w[5]));

        if (receiver > 0.015) {
            let inv_map = vec2<f32>(1.0) / tu.size;

            // The key comes from the upper left. These source samples
            // represent elevated surfaces projected toward the north,
            // not a circular ambient border around the mountain.
            let near_key = textureSampleLevel(
                geological, clampd,
                (p - vec2<f32>(0.145, 0.265)) * inv_map, 0.0
            );

            let middle_key = textureSampleLevel(
                geological, clampd,
                (p - vec2<f32>(0.335, 0.605)) * inv_map, 0.0
            );

            let far_key = textureSampleLevel(
                geological, clampd,
                (p - vec2<f32>(0.595, 1.045)) * inv_map, 0.0
            );

            let near_height = near_key.b * 1.92;
            let middle_height = middle_key.b * 1.92;
            let far_height = far_key.b * 1.92;

            let blockage = max(
                smoothstep(0.105, 0.40, near_height),
                max(
                    smoothstep(0.32, 0.76, middle_height) * 0.87,
                    smoothstep(0.64, 1.24, far_height) * 0.68
                )
            );

            // Unequal lower aprons. The normal stone resource is never
            // replaced or reassigned to mountain terrain.
            let west = textureSampleLevel(
                geological, clampd,
                (p + vec2<f32>(-0.31, 0.0)) * inv_map, 0.0
            );

            let east = textureSampleLevel(
                geological, clampd,
                (p + vec2<f32>(0.31, 0.0)) * inv_map, 0.0
            );

            let north = textureSampleLevel(
                geological, clampd,
                (p + vec2<f32>(0.0, -0.36)) * inv_map, 0.0
            );

            let south = textureSampleLevel(
                geological, clampd,
                (p + vec2<f32>(0.0, 0.25)) * inv_map, 0.0
            );

            let foot = max(
                max(west.b, east.b),
                max(north.b, south.b)
            );

            let edge_rock = max(
                max(west.g, east.g),
                max(north.g, south.g)
            );

            let proximity = smoothstep(
                0.006, 0.155,
                foot + edge_rock * 0.044
            );

            let breakup = smoothstep(
                0.31, 0.76,
                m[2].a * 0.55 + nz.r * 0.25 + nz.g * 0.20
            );

            let mineral = m[2].rgb
                * vec3<f32>(0.89, 0.875, 0.83);

            let soil = m[6].rgb
                * vec3<f32>(0.98, 0.955, 0.91);

            let apron = mix(
                soil, mineral,
                clamp(0.20 + breakup * 0.73, 0.0, 0.91)
            );

            let wear = receiver * proximity
                * (0.12 + breakup * 0.39)
                * (0.68 + 0.32 * nz.b);

            col = mix(col, apron, min(wear, 0.52));

            // Contact is restrained and local. This is a receiving
            // surface, not a second unrestricted global shadow field.
            let contact = proximity
                * (0.032 + 0.038 * edge_rock);

            let shade = receiver
                * min(0.24, blockage * 0.185 + contact);

            col *= vec3<f32>(
                1.0 - shade,
                1.0 - shade * 0.955,
                1.0 - shade * 0.865
            );
        }
    }

    // Broad illumination variation is subordinate to object illumination.
    // Never use the macro noise field as a second black shadow layer.
    let broad = clamp(0.97 + (nz.b - 0.5) * 0.38, 0.80, 1.12);
    col *= broad;

    return vec4<f32>(col, 1.0);
}
"#;
