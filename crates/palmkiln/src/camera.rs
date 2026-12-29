use crate::input::V2;
use crate::sprite::CamUniform;

/// 2D camera: `zoom` is screen pixels per world unit (tile).
#[derive(Clone, Copy, Debug)]
pub struct Camera2D {
    pub center: V2,
    pub zoom: f32,
    pub min_zoom: f32,
    pub max_zoom: f32,
}

impl Camera2D {
    pub fn new(center: V2, zoom: f32) -> Self {
        Camera2D { center, zoom, min_zoom: 4.0, max_zoom: 120.0 }
    }

    pub fn screen_to_world(&self, p: V2, screen: V2) -> V2 {
        V2::new((p.x - screen.x * 0.5) / self.zoom + self.center.x, (p.y - screen.y * 0.5) / self.zoom + self.center.y)
    }

    pub fn world_to_screen(&self, w: V2, screen: V2) -> V2 {
        V2::new((w.x - self.center.x) * self.zoom + screen.x * 0.5, (w.y - self.center.y) * self.zoom + screen.y * 0.5)
    }

    /// Pan by a screen-space delta (finger movement drags the world along).
    pub fn pan_pixels(&mut self, d: V2) {
        self.center.x -= d.x / self.zoom;
        self.center.y -= d.y / self.zoom;
    }

    /// Zoom by `factor` keeping the world point under `anchor` fixed.
    pub fn zoom_at(&mut self, anchor: V2, factor: f32, screen: V2) {
        let before = self.screen_to_world(anchor, screen);
        self.zoom = (self.zoom * factor).clamp(self.min_zoom, self.max_zoom);
        let after = self.screen_to_world(anchor, screen);
        self.center.x += before.x - after.x;
        self.center.y += before.y - after.y;
    }

    /// Visible world rect (x0, y0, x1, y1).
    pub fn view_rect(&self, screen: V2) -> (f32, f32, f32, f32) {
        let hw = screen.x * 0.5 / self.zoom;
        let hh = screen.y * 0.5 / self.zoom;
        (self.center.x - hw, self.center.y - hh, self.center.x + hw, self.center.y + hh)
    }

    pub fn uniform(&self, screen: V2) -> CamUniform {
        let sx = 2.0 * self.zoom / screen.x;
        let sy = -2.0 * self.zoom / screen.y;
        CamUniform { scale: [sx, sy], offset: [-self.center.x * sx, -self.center.y * sy] }
    }
}

/// Pixel-space UI camera: (0,0) top-left, y down.
pub fn ui_uniform(screen: V2) -> CamUniform {
    CamUniform { scale: [2.0 / screen.x, -2.0 / screen.y], offset: [-1.0, 1.0] }
}

/// Follows a target smoothly, stays inside limits and shakes, like Godot's `Camera2D`
/// smoothing, limits and a trauma-based shake. Drives a [`Camera2D`].
#[derive(Clone, Copy, Debug)]
pub struct CameraRig {
    /// Higher follows more tightly (exponential smoothing speed, per second); 0 snaps.
    pub follow_speed: f32,
    /// World rectangle the view must stay inside (x0, y0, x1, y1); `None` for no limit.
    pub limits: Option<(f32, f32, f32, f32)>,
    /// The target can move this far (world units) from the centre before the camera moves.
    pub dead_zone: V2,
    /// Shake amount 0..1; decays by `trauma_decay` per second. Shake grows with its square.
    pub trauma: f32,
    pub trauma_decay: f32,
    /// Largest shake offset in screen pixels at full trauma.
    pub shake_px: f32,
    /// Seconds of shake time so far (drives the shake pattern).
    pub time: f32,
    /// The last frame's shake offset in pixels (added by `uniform`).
    pub offset: V2,
}

impl Default for CameraRig {
    fn default() -> Self {
        CameraRig { follow_speed: 8.0, limits: None, dead_zone: V2::default(), trauma: 0.0, trauma_decay: 1.5, shake_px: 24.0, time: 0.0, offset: V2::default() }
    }
}

impl CameraRig {
    /// Add shake (clamped to 1).
    pub fn shake(&mut self, amount: f32) {
        self.trauma = (self.trauma + amount).clamp(0.0, 1.0);
    }

    /// Move `cam` toward `target` for a frame of `dt`, then apply limits and update the shake.
    pub fn update(&mut self, cam: &mut Camera2D, target: V2, screen: V2, dt: f32) {
        let mut goal = cam.center;
        for (c, t, dz) in [(&mut goal.x, target.x, self.dead_zone.x), (&mut goal.y, target.y, self.dead_zone.y)] {
            if t > *c + dz {
                *c = t - dz;
            } else if t < *c - dz {
                *c = t + dz;
            }
        }
        cam.center = if self.follow_speed <= 0.0 {
            goal
        } else {
            let k = 1.0 - (-self.follow_speed * dt).exp();
            cam.center + (goal - cam.center) * k
        };
        if let Some((x0, y0, x1, y1)) = self.limits {
            let (hw, hh) = (screen.x * 0.5 / cam.zoom, screen.y * 0.5 / cam.zoom);
            let clamp = |c: f32, lo: f32, hi: f32, half: f32| if hi - lo <= half * 2.0 { (lo + hi) * 0.5 } else { c.clamp(lo + half, hi - half) };
            cam.center = V2::new(clamp(cam.center.x, x0, x1, hw), clamp(cam.center.y, y0, y1, hh));
        }
        self.time += dt;
        self.trauma = (self.trauma - self.trauma_decay * dt).max(0.0);
        let s = self.trauma * self.trauma * self.shake_px;
        // Smooth pseudo-random shake: sums of incommensurate sines.
        let n = |a: f32, b: f32| (self.time * a).sin() * 0.6 + (self.time * b).sin() * 0.4;
        self.offset = V2::new(n(37.0, 61.0) * s, n(43.0, 53.0) * s);
    }

    /// The world rectangle on screen with the shake applied (x0, y0, x1, y1), for culling:
    /// `tiles.draw_rect(frame, &set, rig.view_rect(&cam, screen))`.
    pub fn view_rect(&self, cam: &Camera2D, screen: V2) -> (f32, f32, f32, f32) {
        let (x0, y0, x1, y1) = cam.view_rect(screen);
        let d = self.offset * (1.0 / cam.zoom);
        (x0 - d.x, y0 - d.y, x1 - d.x, y1 - d.y)
    }

    /// `cam.uniform(screen)` with the shake applied.
    pub fn uniform(&self, cam: &Camera2D, screen: V2) -> CamUniform {
        let mut u = cam.uniform(screen);
        u.offset[0] += self.offset.x * 2.0 / screen.x;
        u.offset[1] -= self.offset.y * 2.0 / screen.y;
        u
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rig_follows_limits_and_shakes() {
        let screen = V2::new(800.0, 600.0);
        let mut cam = Camera2D::new(V2::new(0.0, 0.0), 10.0);
        let mut rig = CameraRig { follow_speed: 0.0, limits: Some((0.0, 0.0, 200.0, 100.0)), ..Default::default() };
        rig.update(&mut cam, V2::new(500.0, -50.0), screen, 1.0 / 60.0);
        // Half view 40 x 30 world units: centre clamped to 160, 30.
        assert_eq!(cam.center, V2::new(160.0, 30.0));
        let mut rig = CameraRig::default();
        let mut cam = Camera2D::new(V2::new(0.0, 0.0), 10.0);
        rig.update(&mut cam, V2::new(10.0, 0.0), screen, 0.1);
        assert!(cam.center.x > 5.0 && cam.center.x < 10.0, "smoothed {}", cam.center.x);
        rig.shake(1.0);
        let at = cam.center;
            rig.update(&mut cam, at, screen, 0.016);
        assert!(rig.offset.x != 0.0 || rig.offset.y != 0.0);
        // The shaken view's corners are the screen's.
        let (u, (x0, y0, x1, y1)) = (rig.uniform(&cam, screen), rig.view_rect(&cam, screen));
        for (x, y, cx, cy) in [(x0, y0, -1.0, 1.0), (x1, y1, 1.0, -1.0)] {
            let clip = (x * u.scale[0] + u.offset[0], y * u.scale[1] + u.offset[1]);
            assert!((clip.0 - cx).abs() < 1e-4 && (clip.1 - cy).abs() < 1e-4, "{clip:?}");
        }
        for _ in 0..200 {
            let at = cam.center;
            rig.update(&mut cam, at, screen, 0.016);
        }
        assert_eq!(rig.trauma, 0.0);
        assert_eq!(rig.offset, V2::default());
    }
}

