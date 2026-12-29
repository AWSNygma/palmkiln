//! Skeletal and morph animation on the CPU (feature `pbr`).
//!
//! A [`Pose`] holds every node's local transform and every mesh's morph weights. Clips are
//! sampled into it as the glTF 2.0 specification describes (§3.11, Appendix C): keys
//! clamp at both ends; LINEAR interpolates translations, scales and weights linearly and
//! rotations by spherical interpolation; STEP holds the previous key; CUBICSPLINE is the
//! Hermite spline over (in-tangent, value, out-tangent) triplets with tangents scaled by
//! the key interval, and rotations are normalised afterwards.
//!
//! Two ways to mix clips:
//! - [`ModelInfo::sample`] lerps a clip into the pose by `weight` (1 replaces). A
//!   crossfade is `sample(old, .., 1.0)` then `sample(new, .., t)`.
//! - [`Pose::begin_blend`], any number of [`ModelInfo::accumulate`] calls with weights,
//!   then [`ModelInfo::end_blend`]: weighted sums, normalised per node, with whatever
//!   weight is missing (below 1) taken from the rest pose. Rotations are summed in the
//!   hemisphere of the rest rotation and normalised (nlerp).
//!
//! Nothing here allocates once a pose exists, so twenty animated characters cost a few
//! tens of microseconds a frame (see `tests::twenty_characters`).

use crate::model::{Channel, Interpolation, ModelInfo, Property, Trs};
use glam::{Mat4, Quat, Vec3};

/// Local transforms and morph weights of one model instance.
#[derive(Clone, Debug, Default)]
pub struct Pose {
    pub local: Vec<Trs>,
    /// All meshes' morph weights; mesh `m` owns `weights[info.meshes[m].weight_offset..]`.
    pub weights: Vec<f32>,
    acc: Vec<Acc>,
    acc_weights: Vec<f32>,
    acc_weight_sum: Vec<f32>,
}

#[derive(Clone, Copy, Debug, Default)]
struct Acc {
    t: Vec3,
    r: glam::Vec4,
    s: Vec3,
    wt: f32,
    wr: f32,
    ws: f32,
}

impl Pose {
    /// Clear the blend accumulators (see the module docs).
    pub fn begin_blend(&mut self) {
        self.acc.clear();
        self.acc.resize(self.local.len(), Acc::default());
        self.acc_weights.clear();
        self.acc_weights.resize(self.weights.len(), 0.0);
        self.acc_weight_sum.clear();
        self.acc_weight_sum.resize(self.weights.len(), 0.0);
    }

    /// The weights of mesh `mesh` (empty if it has no morph targets).
    pub fn mesh_weights<'a>(&'a self, info: &ModelInfo, mesh: usize) -> &'a [f32] {
        let m = &info.meshes[mesh];
        &self.weights[m.weight_offset..m.weight_offset + m.default_weights.len()]
    }

    pub fn mesh_weights_mut<'a>(&'a mut self, info: &ModelInfo, mesh: usize) -> &'a mut [f32] {
        let m = &info.meshes[mesh];
        &mut self.weights[m.weight_offset..m.weight_offset + m.default_weights.len()]
    }
}

/// Index of the key at or before `t` and the fraction toward the next one.
#[inline]
fn locate(times: &[f32], t: f32) -> (usize, usize, f32, f32) {
    let n = times.len();
    if n == 1 || t <= times[0] {
        return (0, 0, 0.0, 0.0);
    }
    if t >= times[n - 1] {
        return (n - 1, n - 1, 0.0, 0.0);
    }
    let i = times.partition_point(|&k| k <= t).clamp(1, n - 1) - 1;
    let dt = times[i + 1] - times[i];
    let f = if dt > 0.0 { (t - times[i]) / dt } else { 0.0 };
    (i, i + 1, f, dt)
}

/// Evaluate a channel at `t` into `out` (`width` floats).
fn eval(ch: &Channel, t: f32, out: &mut [f32]) {
    let w = ch.width;
    let (a, b, f, dt) = locate(&ch.times, t);
    match ch.interpolation {
        Interpolation::Step => out.copy_from_slice(&ch.values[a * w..a * w + w]),
        Interpolation::Linear => {
            let va = &ch.values[a * w..a * w + w];
            let vb = &ch.values[b * w..b * w + w];
            if ch.property == Property::Rotation {
                let qa = Quat::from_slice(va);
                let qb = Quat::from_slice(vb);
                let q = if a == b { qa } else { slerp(qa, qb, f) };
                out.copy_from_slice(&q.to_array());
            } else {
                for k in 0..w {
                    out[k] = va[k] + (vb[k] - va[k]) * f;
                }
            }
        }
        Interpolation::CubicSpline => {
            // Key k stores [in-tangent, value, out-tangent], each `w` wide.
            let v = |k: usize, part: usize| &ch.values[(k * 3 + part) * w..(k * 3 + part) * w + w];
            if a == b {
                out.copy_from_slice(v(a, 1));
            } else {
                let (t2, t3) = (f * f, f * f * f);
                let h00 = 2.0 * t3 - 3.0 * t2 + 1.0;
                let h10 = t3 - 2.0 * t2 + f;
                let h01 = -2.0 * t3 + 3.0 * t2;
                let h11 = t3 - t2;
                let (p0, m0, p1, m1) = (v(a, 1), v(a, 2), v(b, 1), v(b, 0));
                for k in 0..w {
                    out[k] = h00 * p0[k] + h10 * dt * m0[k] + h01 * p1[k] + h11 * dt * m1[k];
                }
            }
            if ch.property == Property::Rotation {
                let q = Quat::from_slice(out).normalize();
                out.copy_from_slice(&q.to_array());
            }
        }
    }
}

/// Shortest-path spherical interpolation (falls back to nlerp for nearly equal rotations).
#[inline]
pub fn slerp(a: Quat, b: Quat, t: f32) -> Quat {
    let mut d = a.dot(b);
    let b = if d < 0.0 {
        d = -d;
        -b
    } else {
        b
    };
    if d > 0.9995 {
        return Quat::from_vec4(a.lerp(b, t).into()).normalize();
    }
    let theta = d.acos();
    let s = theta.sin();
    let wa = ((1.0 - t) * theta).sin() / s;
    let wb = (t * theta).sin() / s;
    Quat::from_xyzw(a.x * wa + b.x * wb, a.y * wa + b.y * wb, a.z * wa + b.z * wb, a.w * wa + b.w * wb)
}

/// Normalised lerp along the shortest path.
#[inline]
pub fn nlerp(a: Quat, b: Quat, t: f32) -> Quat {
    let b = if a.dot(b) < 0.0 { -b } else { b };
    Quat::from_vec4(glam::Vec4::from(a).lerp(glam::Vec4::from(b), t)).normalize()
}

/// Time within a clip: wrapped when looping, clamped otherwise.
#[inline]
pub fn clip_time(t: f32, duration: f32, looped: bool) -> f32 {
    if duration <= 0.0 || !t.is_finite() {
        0.0
    } else if looped {
        t.rem_euclid(duration)
    } else {
        t.clamp(0.0, duration)
    }
}

impl ModelInfo {
    /// Every node at its rest transform, every mesh at its default weights.
    pub fn rest_pose(&self) -> Pose {
        let mut weights = Vec::with_capacity(self.weight_count);
        for m in &self.meshes {
            weights.extend_from_slice(&m.default_weights);
        }
        Pose { local: self.nodes.iter().map(|n| n.rest).collect(), weights, ..Default::default() }
    }

    /// Put `pose` back to the rest pose without allocating.
    pub fn reset_pose(&self, pose: &mut Pose) {
        pose.local.clear();
        pose.local.extend(self.nodes.iter().map(|n| n.rest));
        pose.weights.clear();
        for m in &self.meshes {
            pose.weights.extend_from_slice(&m.default_weights);
        }
    }

    /// Sample clip `clip` at `time` seconds and lerp it into `pose` by `weight` (1 replaces
    /// what the clip animates; other nodes keep their values).
    pub fn sample(&self, clip: usize, time: f32, looped: bool, pose: &mut Pose, weight: f32) {
        let Some(c) = self.clips.get(clip) else { return };
        let t = clip_time(time, c.duration, looped);
        let w = weight.clamp(0.0, 1.0);
        let mut buf = [0.0f32; 4];
        for ch in &c.channels {
            if ch.node >= pose.local.len() {
                continue;
            }
            match ch.property {
                Property::Weights => {
                    let Some(mi) = self.nodes[ch.node].mesh else { continue };
                    let m = &self.meshes[mi];
                    let n = ch.width.min(m.default_weights.len());
                    for k in 0..n {
                        let v = eval_one(ch, t, k);
                        let dst = &mut pose.weights[m.weight_offset + k];
                        *dst += (v - *dst) * w;
                    }
                }
                _ => {
                    eval(ch, t, &mut buf[..ch.width]);
                    let l = &mut pose.local[ch.node];
                    match ch.property {
                        Property::Translation => l.t = l.t.lerp(Vec3::from_slice(&buf), w),
                        Property::Scale => l.s = l.s.lerp(Vec3::from_slice(&buf), w),
                        Property::Rotation => {
                            let q = Quat::from_slice(&buf);
                            l.r = if w >= 1.0 { q } else { nlerp(l.r, q, w) };
                        }
                        Property::Weights => {}
                    }
                }
            }
        }
    }

    /// Add clip `clip` at `time` with `weight` to the pose's blend (between
    /// `Pose::begin_blend` and `end_blend`).
    pub fn accumulate(&self, clip: usize, time: f32, looped: bool, pose: &mut Pose, weight: f32) {
        let Some(c) = self.clips.get(clip) else { return };
        if weight <= 0.0 {
            return;
        }
        if pose.acc.len() != pose.local.len() {
            pose.begin_blend();
        }
        let t = clip_time(time, c.duration, looped);
        let mut buf = [0.0f32; 4];
        for ch in &c.channels {
            if ch.node >= pose.local.len() {
                continue;
            }
            match ch.property {
                Property::Weights => {
                    let Some(mi) = self.nodes[ch.node].mesh else { continue };
                    let m = &self.meshes[mi];
                    for k in 0..ch.width.min(m.default_weights.len()) {
                        pose.acc_weights[m.weight_offset + k] += eval_one(ch, t, k) * weight;
                        pose.acc_weight_sum[m.weight_offset + k] += weight;
                    }
                }
                _ => {
                    eval(ch, t, &mut buf[..ch.width]);
                    let a = &mut pose.acc[ch.node];
                    match ch.property {
                        Property::Translation => {
                            a.t += Vec3::from_slice(&buf) * weight;
                            a.wt += weight;
                        }
                        Property::Scale => {
                            a.s += Vec3::from_slice(&buf) * weight;
                            a.ws += weight;
                        }
                        Property::Rotation => {
                            let rest = self.nodes[ch.node].rest.r;
                            let mut q = glam::Vec4::from_slice(&buf);
                            if q.dot(glam::Vec4::from(rest)) < 0.0 {
                                q = -q;
                            }
                            a.r += q * weight;
                            a.wr += weight;
                        }
                        Property::Weights => {}
                    }
                }
            }
        }
    }

    /// Finish a blend: every node and weight becomes its weighted average, with weight
    /// missing below 1 taken from the rest pose.
    pub fn end_blend(&self, pose: &mut Pose) {
        if pose.acc.len() != pose.local.len() {
            return;
        }
        for (i, a) in pose.acc.iter().enumerate() {
            let rest = self.nodes[i].rest;
            let l = &mut pose.local[i];
            l.t = if a.wt > 0.0 { (a.t + rest.t * (1.0 - a.wt).max(0.0)) / a.wt.max(1.0) } else { rest.t };
            l.s = if a.ws > 0.0 { (a.s + rest.s * (1.0 - a.ws).max(0.0)) / a.ws.max(1.0) } else { rest.s };
            l.r = if a.wr > 0.0 {
                let q = a.r + glam::Vec4::from(rest.r) * (1.0 - a.wr).max(0.0);
                Quat::from_vec4(q).normalize()
            } else {
                rest.r
            };
        }
        for m in &self.meshes {
            for k in 0..m.default_weights.len() {
                let i = m.weight_offset + k;
                let ws = pose.acc_weight_sum[i];
                pose.weights[i] = if ws > 0.0 { (pose.acc_weights[i] + m.default_weights[k] * (1.0 - ws).max(0.0)) / ws.max(1.0) } else { m.default_weights[k] };
            }
        }
    }

    /// Model-space matrix of every node for `pose`.
    pub fn world_matrices(&self, pose: &Pose, out: &mut Vec<Mat4>) {
        out.clear();
        out.resize(self.nodes.len(), Mat4::IDENTITY);
        for &i in &self.order {
            let local = pose.local.get(i).copied().unwrap_or(self.nodes[i].rest).matrix();
            out[i] = match self.nodes[i].parent {
                Some(p) => out[p] * local,
                None => local,
            };
        }
    }

    /// Model-space matrix of one node (for attaching weapons and effects to bones). Multiply
    /// by the model's transform for world space.
    pub fn node_world(&self, pose: &Pose, node: usize) -> Mat4 {
        let mut m = Mat4::IDENTITY;
        let mut at = Some(node);
        while let Some(i) = at {
            m = pose.local.get(i).copied().unwrap_or(self.nodes[i].rest).matrix() * m;
            at = self.nodes[i].parent;
        }
        m
    }
}

/// One weight of a weights channel at `t`.
#[inline]
fn eval_one(ch: &Channel, t: f32, k: usize) -> f32 {
    let w = ch.width;
    let (a, b, f, dt) = locate(&ch.times, t);
    match ch.interpolation {
        Interpolation::Step => ch.values[a * w + k],
        Interpolation::Linear => {
            let va = ch.values[a * w + k];
            va + (ch.values[b * w + k] - va) * f
        }
        Interpolation::CubicSpline => {
            let v = |key: usize, part: usize| ch.values[(key * 3 + part) * w + k];
            if a == b {
                return v(a, 1);
            }
            let (t2, t3) = (f * f, f * f * f);
            (2.0 * t3 - 3.0 * t2 + 1.0) * v(a, 1) + (t3 - 2.0 * t2 + f) * dt * v(a, 2) + (-2.0 * t3 + 3.0 * t2) * v(b, 1) + (t3 - t2) * dt * v(b, 0)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Clip, ModelData, Node};

    fn two_bones() -> ModelData {
        let mut d = ModelData::default();
        d.nodes.push(Node { name: "root".into(), children: vec![1], ..Default::default() });
        d.nodes.push(Node { name: "arm".into(), parent: Some(0), local: Trs { t: Vec3::X, ..Default::default() }, ..Default::default() });
        d.roots = vec![0];
        let ch = |p, interpolation, times: Vec<f32>, values: Vec<f32>, width| Channel { node: 1, property: p, interpolation, times, values, width };
        d.clips.push(Clip {
            name: "lift".into(),
            duration: 1.0,
            channels: vec![
                ch(Property::Translation, Interpolation::Linear, vec![0.0, 1.0], vec![1.0, 0.0, 0.0, 1.0, 2.0, 0.0], 3),
                ch(Property::Rotation, Interpolation::Linear, vec![0.0, 1.0], {
                    let q = Quat::from_rotation_z(std::f32::consts::FRAC_PI_2);
                    vec![0.0, 0.0, 0.0, 1.0, q.x, q.y, q.z, q.w]
                }, 4),
            ],
        });
        d.clips.push(Clip {
            name: "step".into(),
            duration: 2.0,
            channels: vec![ch(Property::Scale, Interpolation::Step, vec![0.0, 1.0, 2.0], vec![1.0, 1.0, 1.0, 2.0, 2.0, 2.0, 3.0, 3.0, 3.0], 3)],
        });
        d.clips.push(Clip {
            name: "cubic".into(),
            duration: 1.0,
            // in-tangent, value, out-tangent per key: from 0 to 1 with zero tangents.
            channels: vec![ch(Property::Translation, Interpolation::CubicSpline, vec![0.0, 1.0], vec![0., 0., 0., 0., 0., 0., 0., 0., 0., 0., 0., 0., 1., 0., 0., 0., 0., 0.], 3)],
        });
        d
    }

    #[test]
    fn linear_translation_and_slerp() {
        let info = two_bones().info();
        let mut pose = info.rest_pose();
        info.sample(0, 0.5, false, &mut pose, 1.0);
        assert!((pose.local[1].t - Vec3::new(1.0, 1.0, 0.0)).length() < 1e-5);
        let (_, angle) = pose.local[1].r.to_axis_angle();
        assert!((angle - std::f32::consts::FRAC_PI_4).abs() < 1e-4);
        // Clamped past the end, wrapped when looping.
        info.sample(0, 1.5, false, &mut pose, 1.0);
        assert!((pose.local[1].t.y - 2.0).abs() < 1e-5);
        info.sample(0, 1.25, true, &mut pose, 1.0);
        assert!((pose.local[1].t.y - 0.5).abs() < 1e-5);
    }

    #[test]
    fn step_and_cubic() {
        let info = two_bones().info();
        let mut pose = info.rest_pose();
        info.sample(1, 1.5, false, &mut pose, 1.0);
        assert_eq!(pose.local[1].s, Vec3::splat(2.0));
        info.sample(2, 0.5, false, &mut pose, 1.0);
        // Hermite with zero tangents at the midpoint: 0.5.
        assert!((pose.local[1].t.x - 0.5).abs() < 1e-5);
        info.sample(2, 0.25, false, &mut pose, 1.0);
        assert!((pose.local[1].t.x - 0.15625).abs() < 1e-5);
    }

    #[test]
    fn crossfade_and_accumulate_agree() {
        let info = two_bones().info();
        let mut a = info.rest_pose();
        info.sample(0, 1.0, false, &mut a, 0.25);
        let mut b = info.rest_pose();
        b.begin_blend();
        info.accumulate(0, 1.0, false, &mut b, 0.25);
        info.end_blend(&mut b);
        assert!((a.local[1].t - b.local[1].t).length() < 1e-5);
        assert!((a.local[1].t.y - 0.5).abs() < 1e-5);
        // Weights over 1 normalise.
        b.begin_blend();
        info.accumulate(0, 0.0, false, &mut b, 1.0);
        info.accumulate(0, 1.0, false, &mut b, 1.0);
        info.end_blend(&mut b);
        assert!((b.local[1].t.y - 1.0).abs() < 1e-5);
    }

    #[test]
    fn a_nan_time_is_the_start() {
        assert_eq!(clip_time(f32::NAN, 2.0, true), 0.0);
        assert_eq!(clip_time(f32::INFINITY, 2.0, true), 0.0);
        assert_eq!(locate(&[0.0, 1.0], f32::NAN).0, 0);
    }

    #[test]
    fn world_matrices_follow_parents() {
        let info = two_bones().info();
        let mut pose = info.rest_pose();
        pose.local[0].t = Vec3::new(0.0, 5.0, 0.0);
        let mut w = Vec::new();
        info.world_matrices(&pose, &mut w);
        assert!((w[1].transform_point3(Vec3::ZERO) - Vec3::new(1.0, 5.0, 0.0)).length() < 1e-5);
        assert!(w[1].abs_diff_eq(info.node_world(&pose, 1), 1e-5));
    }

    /// Twenty characters with Ryzom-sized skeletons (100 nodes, 80 animated channels,
    /// 2 clips crossfading): sampling, world matrices and palettes.
    #[test]
    fn twenty_characters() {
        let mut d = ModelData::default();
        let n = 100;
        for i in 0..n {
            d.nodes.push(Node { name: format!("b{i}"), parent: (i > 0).then(|| i - 1), children: if i + 1 < n { vec![i + 1] } else { vec![] }, ..Default::default() });
        }
        d.roots = vec![0];
        let keys = 60;
        let times: Vec<f32> = (0..keys).map(|k| k as f32 / 30.0).collect();
        for c in 0..2 {
            let mut channels = Vec::new();
            for node in 0..80 {
                let rot: Vec<f32> = (0..keys).flat_map(|k| Quat::from_rotation_y(0.01 * (k + c + node) as f32).to_array()).collect();
                channels.push(Channel { node, property: Property::Rotation, interpolation: Interpolation::Linear, times: times.clone(), values: rot, width: 4 });
            }
            d.clips.push(Clip { name: format!("c{c}"), duration: 2.0, channels });
        }
        d.skins.push(crate::model::Skin { name: "s".into(), joints: (0..n).collect(), inverse_bind: vec![Mat4::IDENTITY; n] });
        let info = d.info();
        let mut poses: Vec<Pose> = (0..20).map(|_| info.rest_pose()).collect();
        let mut world = Vec::new();
        let mut pal = Vec::new();
        let frames = 120;
        let start = std::time::Instant::now();
        for f in 0..frames {
            for (i, p) in poses.iter_mut().enumerate() {
                let t = f as f32 / 60.0 + i as f32;
                info.sample(0, t, true, p, 1.0);
                info.sample(1, t, true, p, 0.3);
                info.world_matrices(p, &mut world);
                info.palettes_into(&world, &mut pal);
            }
        }
        let per_frame = start.elapsed().as_secs_f64() * 1000.0 / frames as f64;
        println!("[anim] 20 characters: {per_frame:.3} ms per frame");
        assert!(per_frame < 4.0, "{per_frame} ms");
    }
}

/// `PK_TEST_GLB=a.glb PK_TEST_CLIP=idle PK_TEST_T=0.5 cargo test --release --features pbr print_node_worlds -- --ignored --nocapture`
#[cfg(test)]
#[test]
#[ignore]
fn print_node_worlds() {
    let Ok(path) = std::env::var("PK_TEST_GLB") else { return };
    let d = crate::model::ModelData::from_glb(&std::fs::read(path).unwrap()).unwrap();
    let info = d.info();
    let clip = info.clip(&std::env::var("PK_TEST_CLIP").unwrap_or("idle".into())).unwrap();
    let t: f32 = std::env::var("PK_TEST_T").ok().and_then(|v| v.parse().ok()).unwrap_or(0.5);
    let mut pose = info.rest_pose();
    info.sample(clip, t, false, &mut pose, 1.0);
    let mut w = Vec::new();
    info.world_matrices(&pose, &mut w);
    for i in [16, 18, 20, 22, 9, 14] {
        println!("{i} {} {:?}", info.nodes[i].name, w[i].w_axis.truncate());
    }
}
