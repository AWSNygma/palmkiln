//! The 2D toolkit in one scene: a tile map with an A* path across it, a flow of particles,
//! an animated sprite, a nine-slice panel that slides in with a tween, a camera rig that
//! shakes on tap, and a noise texture. Tap to shake and burst; drag to pan.
//!
//! `cargo run --release -p palmkiln --example toolkit`

use palmkiln::anim2d::{Animator, Clip, Playback, SpriteSheet};
use palmkiln::camera::ui_uniform;
use palmkiln::font::Font;
use palmkiln::image::{Col, Image, ShelfPacker};
use palmkiln::particles::{ParticleConfig, Particles};
use palmkiln::path::{Grid, Moves};
use palmkiln::rng::{Basis, Noise};
use palmkiln::tilemap::{TileMap, TileSet};
use palmkiln::{Cam, Camera2D, CameraRig, Config, Ctx, Ease, Filter, Frame, Game, Gesture, Rect, Rgba, TexId, Tween, Uv, V2};

const ATLAS: u32 = 512;

struct Art {
    tex: TexId,
    white: Uv,
    disc: Uv,
    panel: Uv,
    noise: Uv,
    tiles: TileSet,
    sheet: SpriteSheet,
    font: Font,
}

struct Toolkit {
    art: Option<Art>,
    map: TileMap,
    path: Vec<(i32, i32)>,
    cam: Camera2D,
    rig: CameraRig,
    sparks: Particles,
    walker: Animator,
    slide: Tween<f32>,
    t: f32,
}

fn paint() -> (Image, Art) {
    let mut img = Image::new(ATLAS, ATLAS);
    let mut pk = ShelfPacker::new(ATLAS, ATLAS);
    let (wx, wy) = pk.alloc(4, 4).unwrap();
    img.rect(wx as f32, wy as f32, 4.0, 4.0, Col(1.0, 1.0, 1.0, 1.0));
    let (dx, dy) = pk.alloc(32, 32).unwrap();
    img.circle(dx as f32 + 16.0, dy as f32 + 16.0, 15.0, Col(1.0, 1.0, 1.0, 1.0));
    // Four 32 px tiles: grass, dirt, stone wall, water.
    let (tx, ty) = pk.alloc(4 * 32, 32).unwrap();
    let cols = [0x4f7a3a, 0x8a6a45, 0x6d6d78, 0x3a6ea5];
    for (i, c) in cols.iter().enumerate() {
        let x = tx as f32 + i as f32 * 32.0;
        img.rect(x, ty as f32, 32.0, 32.0, Col::hex(*c));
        img.rect(x + 2.0, ty as f32 + 2.0, 28.0, 28.0, Col::hex(*c).shade(1.12));
        if i == 2 {
            img.rect(x, ty as f32 + 15.0, 32.0, 2.0, Col::hex(0x55555f));
            img.rect(x + 15.0, ty as f32, 2.0, 15.0, Col::hex(0x55555f));
        }
    }
    // A 48 px panel with an 12 px border for nine-slicing.
    let (px, py) = pk.alloc(48, 48).unwrap();
    img.round_rect(px as f32, py as f32, 48.0, 48.0, 10.0, Col::hex(0xe8c070));
    img.round_rect(px as f32 + 4.0, py as f32 + 4.0, 40.0, 40.0, 7.0, Col::hex(0x2a2440).a(0.95));
    // Walk cycle: 4 frames of a bobbing figure.
    let (ax, ay) = pk.alloc(4 * 32, 32).unwrap();
    for f in 0..4 {
        let x = ax as f32 + f as f32 * 32.0;
        let bob = [0.0, 2.0, 0.0, -2.0][f];
        img.circle(x + 16.0, ay as f32 + 9.0 + bob, 6.0, Col::hex(0xffd7a8));
        img.round_rect(x + 10.0, ay as f32 + 15.0 + bob, 12.0, 11.0, 3.0, Col::hex(0xd04848));
        let leg = [3.0, 0.0, -3.0, 0.0][f];
        img.line(x + 13.0, ay as f32 + 25.0 + bob, x + 13.0 - leg, ay as f32 + 31.0, 3.0, Col::hex(0x303048));
        img.line(x + 19.0, ay as f32 + 25.0 + bob, x + 19.0 + leg, ay as f32 + 31.0, 3.0, Col::hex(0x303048));
    }
    // 128 px noise swatch (ridged simplex).
    let (nx, ny) = pk.alloc(128, 128).unwrap();
    let mut n = Noise::new(3);
    n.basis = Basis::Simplex;
    n.frequency = 0.04;
    n.fractal = palmkiln::rng::Fractal::Ridged;
    for y in 0..128 {
        for x in 0..128 {
            let v = n.get01(x as f32, y as f32);
            img.set((nx + x) as i32, (ny + y) as i32, Col(v * 0.6, v * 0.8, v, 1.0));
        }
    }
    let font = Font::bake(&mut img, &mut pk);
    let mut clip = Clip::grid("walk", ax, ay, 32, 32, 4, 4, 8.0, (ATLAS, ATLAS));
    clip.playback = Playback::Loop;
    let art = Art {
        tex: TexId(0),
        white: Uv::from_px(wx + 1, wy + 1, 2, 2, ATLAS, ATLAS),
        disc: Uv::from_px(dx, dy, 32, 32, ATLAS, ATLAS),
        panel: Uv::from_px(px, py, 48, 48, ATLAS, ATLAS),
        noise: Uv::from_px(nx, ny, 128, 128, ATLAS, ATLAS),
        tiles: TileSet::grid(tx, ty, 32, 32, 4, 1, 0, ATLAS, ATLAS),
        sheet: SpriteSheet { clips: vec![clip] },
        font,
    };
    (img, art)
}

impl Game for Toolkit {
    fn init(&mut self, ctx: &mut Ctx) {
        let (img, mut art) = paint();
        art.tex = ctx.gfx.create_texture(ATLAS, ATLAS, &img.data, Filter::Linear);
        self.sparks.config.uv = art.disc;
        self.art = Some(art);
        self.cam.zoom = (ctx.screen.y / (self.map.h as f32 * 1.1)).max(1.0);
        self.cam.center = V2::new(self.map.w as f32 * 0.5, self.map.h as f32 * 0.5);
    }

    fn frame(&mut self, ctx: &mut Ctx, frame: &mut Frame) {
        let dt = ctx.dt;
        self.t += dt;
        for g in ctx.gestures {
            match *g {
                Gesture::Tap { pos } => {
                    self.rig.shake(0.6);
                    self.sparks.pos = self.cam.screen_to_world(pos, ctx.screen);
                    self.sparks.burst(80);
                }
                Gesture::Drag { delta, .. } => self.cam.pan_pixels(delta),
                _ => {}
            }
        }
        let Some(art) = &self.art else { return };
        // Walk along the path, one cell every 0.25 s.
        let k = (self.t / 0.25) as usize % self.path.len().max(1);
        let (cx, cy) = self.path[k];
        let (nx, ny) = self.path[(k + 1) % self.path.len()];
        let f = (self.t / 0.25).fract();
        let pos = V2::new(cx as f32 + 0.5, cy as f32 + 0.5).lerp(V2::new(nx as f32 + 0.5, ny as f32 + 0.5), f);
        let center = self.cam.center;
        self.rig.update(&mut self.cam, center, ctx.screen, dt);
        self.sparks.update(dt);
        self.walker.update(&art.sheet, dt);

        frame.clear = [0.06, 0.07, 0.1, 1.0];
        frame.world = self.rig.uniform(&self.cam, ctx.screen);
        frame.ui = ui_uniform(ctx.screen);
        frame.layer(art.tex, Cam::World);
        self.map.draw(frame, &art.tiles, &self.cam, ctx.screen);
        for w in self.path.windows(2) {
            let (a, b) = (V2::new(w[0].0 as f32 + 0.5, w[0].1 as f32 + 0.5), V2::new(w[1].0 as f32 + 0.5, w[1].1 as f32 + 0.5));
            frame.line(a.x, a.y, b.x, b.y, 0.12, art.white, Rgba::new(255, 230, 120, 200));
        }
        if let Some(fr) = self.walker.current(&art.sheet) {
            frame.quad(pos.x, pos.y - 0.2, 1.2, 1.2, fr.uv, Rgba::WHITE);
        }
        self.sparks.draw(frame);

        frame.layer(art.tex, Cam::Ui);
        let p = ctx.ppp;
        let x = self.slide.update(dt);
        let panel = Rect::new(ctx.safe.left + 16.0 * p + x * p, ctx.screen.y - 150.0 * p, 300.0 * p, 130.0 * p);
        frame.nine_slice(panel.x, panel.y, panel.w, panel.h, art.panel, ATLAS, ATLAS, [12.0; 4], p, Rgba::WHITE);
        let inner = panel.inset(14.0 * p);
        let (sw, rest) = inner.cut_left(inner.h);
        frame.rect(sw.x, sw.y, sw.w, sw.h, art.noise, Rgba::WHITE);
        let dot = (2.0 * p).round();
        art.font.draw(frame, "TOOLKIT", rest.x + 10.0 * p, rest.y, dot, Rgba::rgb(255, 214, 120));
        art.font.draw(frame, &format!("PATH {} CELLS", self.path.len()), rest.x + 10.0 * p, rest.y + 26.0 * p, (dot * 0.75).round(), Rgba::rgb(220, 224, 232));
        art.font.draw(frame, &format!("SPARKS {}", self.sparks.count()), rest.x + 10.0 * p, rest.y + 46.0 * p, (dot * 0.75).round(), Rgba::rgb(220, 224, 232));
        frame.target("panel", panel.x, panel.y, panel.w, panel.h);
    }
}

fn main() {
    palmkiln::configure(Config { data_dir_name: "Toolkit", env_prefix: "PK" });
    let rows = [
        "########################",
        "#......~~~.....#.......#",
        "#..##..~~~..#..#..###..#",
        "#..#...~~~..#.....#....#",
        "#..#........#######..###",
        "#..####..........#.....#",
        "#.......###..~~..#..#..#",
        "#####...#....~~.....#..#",
        "#.......#..######...#..#",
        "#..###..#...........#..#",
        "#......................#",
        "########################",
    ];
    let map = TileMap::from_rows(&rows, 1.0, |c| match c {
        '#' => Some(2),
        '~' => Some(3),
        '.' => Some(0),
        _ => None,
    });
    let mut grid = Grid::from_walls(map.w, map.h, &map.walls(|t| t == 2), Moves::Eight);
    for (i, c) in map.cells.iter().enumerate() {
        if *c == 3 {
            grid.cost[i] = 8.0; // water is slow
        }
    }
    let mut path = grid.find_path((1, 1), (22, 10)).expect("a path");
    let back: Vec<_> = path.iter().rev().skip(1).copied().collect();
    path.extend(back);
    let sparks = ParticleConfig {
        rate: 0.0,
        life: (0.4, 1.0),
        speed: (3.0, 9.0),
        spread: std::f32::consts::PI,
        gravity: V2::new(0.0, 12.0),
        drag: 1.5,
        size: (0.35, 0.05),
        colors: [Rgba::additive(255, 230, 150), Rgba::additive(255, 120, 40), Rgba::CLEAR],
        stretch: 0.03,
        uv: Uv::FULL,
        max: 2000,
        ..Default::default()
    };
    let mut sparks = Particles::new(sparks, 7);
    sparks.pos = V2::new(12.0, 6.0);
    sparks.burst(120);
    let game = Toolkit {
        art: None,
        map,
        path,
        cam: Camera2D::new(V2::new(12.0, 6.0), 30.0),
        rig: CameraRig { follow_speed: 0.0, ..Default::default() },
        sparks,
        walker: Animator::new(0),
        slide: Tween::new(-340.0, 0.0, 0.6, Ease::OutBack).delay(0.2),
        t: 0.0,
    };
    palmkiln::run("Palmkiln toolkit", game);
}

palmkiln::android_main!(main);
