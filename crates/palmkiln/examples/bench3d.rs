//! 3D benchmark: the same scene as Bevy's `many_cubes` stress test (sphere layout), so
//! the two engines can be compared on one machine. `COUNT` cubes (default 160,000) on a
//! sphere of radius 500 around a slowly turning camera, one directional light, 4x MSAA.
//!
//! `PK_BENCH=10 PK_WINDOW=1920x1080 PK_MUTE=1 COUNT=160000 cargo run --release -p palmkiln --features 3d --example bench3d`
//! matches `many_cubes --benchmark --instance-count 160000` (1920x1080, scale 1).
//! `SHADOWS=1` turns on the sun's shadow map (`--shadows`). `GROUP=1` uploads the cubes
//! once as a static instance group instead of submitting every cube every frame.
//! `BUDGET=ms` turns on dynamic resolution (`set_scene_gpu_budget`) with that GPU budget.

use palmkiln::gfx3d::PLAIN;
use palmkiln::glam::{Mat4, Quat, Vec3};
use palmkiln::mesh::{rgb, MeshBuilder};
use palmkiln::{Config, Ctx, Frame, Game, MeshId};

struct Bench3d {
    mesh: Option<MeshId>,
    group: Option<palmkiln::gfx3d::GroupId>,
    models: Vec<Mat4>,
    rot: Quat,
    count: usize,
    shadows: bool,
    use_group: bool,
    budget: Option<f32>,
    scale: f32,
}

impl Game for Bench3d {
    fn init(&mut self, ctx: &mut Ctx) {
        // One cube with a half-size from Bevy's seeded range (0.25..0.75).
        let mut b = MeshBuilder::new();
        b.cube(Vec3::ZERO, Vec3::splat(0.5), rgb(0xffffff));
        let mesh = ctx.gfx.upload_mesh(&b.finish());
        self.mesh = Some(mesh);
        let radius = 200.0f64 * 2.5;
        let golden = 0.5 * (1.0 + 5.0f64.sqrt());
        let n = self.count;
        let eps = f32::EPSILON as f64;
        self.models = (0..n)
            .map(|i| {
                let theta = std::f64::consts::TAU * (i as f64 / golden);
                let phi = (1.0 - 2.0 * (i as f64 + eps) / (n as f64 - 1.0 + 2.0 * eps)).acos();
                let p = Vec3::new((theta.cos() * phi.sin() * radius) as f32, (theta.sin() * phi.sin() * radius) as f32, (phi.cos() * radius) as f32);
                // Facing the origin, like Bevy's `looking_at(Vec3::ZERO, Vec3::Y)`.
                let up = if p.normalize().y.abs() > 0.999 { Vec3::Z } else { Vec3::Y };
                palmkiln::glam::camera::rh::view::look_at_mat4(p, Vec3::ZERO, up).inverse()
            })
            .collect();
        if self.use_group {
            let instances: Vec<palmkiln::Instance> = self.models.iter().map(|m| palmkiln::Instance { model: m.to_cols_array_2d(), tint: PLAIN }).collect();
            self.group = Some(ctx.gfx.create_instance_group(mesh, &instances));
        }
        ctx.gfx.set_scene_gpu_budget(self.budget.map(|ms| (ms, 0.5)));
        println!("[bench3d] cubes={n} shadows={} group={} window={}x{}", self.shadows, self.use_group, ctx.screen.x, ctx.screen.y);
    }

    fn frame(&mut self, ctx: &mut Ctx, frame: &mut Frame) {
        let scale = ctx.gfx.scene_scale();
        if scale != self.scale {
            println!("[bench3d] scene scale {scale:.2} gpu {:.3} ms", ctx.gfx.gpu_ms().unwrap_or(0.0));
            self.scale = scale;
        }
        // Bevy's camera: rotate_z then rotate_x by 0.15 rad/s about world axes, fixed 1/60 s.
        let d = 0.15 / 60.0;
        self.rot = Quat::from_rotation_x(d) * Quat::from_rotation_z(d) * self.rot;
        let s = &mut frame.scene;
        s.enabled = true;
        s.clear = [0.17, 0.17, 0.17, 1.0];
        let aspect = ctx.screen.x / ctx.screen.y;
        let view = Mat4::from_quat(self.rot).inverse();
        s.view_proj = palmkiln::glam::camera::rh::proj::directx::perspective(std::f32::consts::FRAC_PI_4, aspect, 0.1, 1000.0) * view;
        s.cam_pos = Vec3::ZERO;
        s.cam_right = self.rot * Vec3::X;
        s.cam_up = self.rot * Vec3::Y;
        s.near = 0.1;
        s.far = 1000.0;
        s.sun_dir = Vec3::new(0.0, 1.0, 1.0).normalize();
        s.sun_color = Vec3::splat(1.0);
        s.sky = Vec3::splat(0.3);
        s.ground = Vec3::splat(0.2);
        s.shadow_strength = if self.shadows { 1.0 } else { 0.0 };
        s.shadow_center = self.rot * Vec3::new(0.0, 0.0, -60.0);
        s.shadow_radius = 60.0;
        match self.group {
            Some(g) => s.draw_group(g),
            None => {
                let mesh = self.mesh.expect("init");
                for m in &self.models {
                    s.draw(mesh, *m, PLAIN);
                }
            }
        }
    }
}

fn main() {
    palmkiln::configure(Config { data_dir_name: "PalmkilnBench", env_prefix: "PK" });
    let env = |k: &str| std::env::var(k).ok().filter(|v| !v.is_empty());
    let count = env("COUNT").and_then(|v| v.parse().ok()).unwrap_or(160_000);
    let game = Bench3d {
        mesh: None,
        group: None,
        models: Vec::new(),
        rot: Quat::IDENTITY,
        count,
        shadows: env("SHADOWS").as_deref() == Some("1"),
        use_group: env("GROUP").as_deref() == Some("1"),
        budget: env("BUDGET").and_then(|v| v.parse().ok()),
        scale: 1.0,
    };
    palmkiln::run("Palmkiln bench3d", game);
}

palmkiln::android_main!(main);
