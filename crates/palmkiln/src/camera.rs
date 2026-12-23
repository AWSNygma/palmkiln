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
