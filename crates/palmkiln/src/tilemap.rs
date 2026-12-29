//! Tile maps, like Godot's `TileMapLayer`: a grid of tile indices drawn from an atlas,
//! culled to the camera's view, one quad per visible tile.

use crate::camera::Camera2D;
use crate::input::V2;
use crate::sprite::{Frame, Rgba, Uv};

/// A tile set: tiles in a grid of `cols` columns in an atlas region.
#[derive(Clone, Debug, PartialEq)]
pub struct TileSet {
    /// UV of each tile index (index 0 is drawn too; use `TileMap::EMPTY` for no tile).
    pub tiles: Vec<Uv>,
}

impl TileSet {
    /// Tiles of `tw` x `th` pixels starting at (`x`, `y`) in a `tex_w` x `tex_h` atlas,
    /// `cols` x `rows` of them, with `spacing` pixels between them.
    #[allow(clippy::too_many_arguments)]
    pub fn grid(x: u32, y: u32, tw: u32, th: u32, cols: u32, rows: u32, spacing: u32, tex_w: u32, tex_h: u32) -> TileSet {
        let mut tiles = Vec::with_capacity((cols * rows) as usize);
        for r in 0..rows {
            for c in 0..cols {
                tiles.push(Uv::from_px(x + c * (tw + spacing), y + r * (th + spacing), tw, th, tex_w, tex_h));
            }
        }
        TileSet { tiles }
    }
}

/// One layer of tiles, `w` x `h` cells of `tile_size` world units, origin at (0, 0).
#[derive(Clone, Debug, PartialEq)]
pub struct TileMap {
    pub w: u32,
    pub h: u32,
    pub tile_size: f32,
    pub cells: Vec<u16>,
    /// Multiplies every tile.
    pub tint: Rgba,
}

impl TileMap {
    pub const EMPTY: u16 = u16::MAX;

    pub fn new(w: u32, h: u32, tile_size: f32) -> TileMap {
        TileMap { w, h, tile_size, cells: vec![Self::EMPTY; (w * h) as usize], tint: Rgba::WHITE }
    }

    /// Read a map from text rows, one character per cell, with `key` giving each character's
    /// tile (characters not in `key` are empty). Handy for small levels in code.
    pub fn from_rows(rows: &[&str], tile_size: f32, key: impl Fn(char) -> Option<u16>) -> TileMap {
        let h = rows.len() as u32;
        let w = rows.iter().map(|r| r.chars().count()).max().unwrap_or(0) as u32;
        let mut m = TileMap::new(w, h, tile_size);
        for (y, row) in rows.iter().enumerate() {
            for (x, c) in row.chars().enumerate() {
                if let Some(t) = key(c) {
                    m.set(x as i32, y as i32, t);
                }
            }
        }
        m
    }

    pub fn in_bounds(&self, x: i32, y: i32) -> bool {
        x >= 0 && y >= 0 && (x as u32) < self.w && (y as u32) < self.h
    }

    pub fn get(&self, x: i32, y: i32) -> u16 {
        if self.in_bounds(x, y) { self.cells[(y as u32 * self.w + x as u32) as usize] } else { Self::EMPTY }
    }

    pub fn set(&mut self, x: i32, y: i32, tile: u16) {
        if self.in_bounds(x, y) {
            self.cells[(y as u32 * self.w + x as u32) as usize] = tile;
        }
    }

    pub fn fill(&mut self, tile: u16) {
        self.cells.fill(tile);
    }

    /// The cell holding world point `p`.
    pub fn cell_at(&self, p: V2) -> (i32, i32) {
        ((p.x / self.tile_size).floor() as i32, (p.y / self.tile_size).floor() as i32)
    }

    /// Centre of a cell in world units.
    pub fn cell_center(&self, x: i32, y: i32) -> V2 {
        V2::new((x as f32 + 0.5) * self.tile_size, (y as f32 + 0.5) * self.tile_size)
    }

    /// Draw the tiles inside the view (world camera, on the current layer). Returns tiles drawn.
    /// With a `CameraRig` that shakes, use `draw_rect` with `CameraRig::view_rect`, or a shake
    /// shows bare edges.
    pub fn draw(&self, frame: &mut Frame, set: &TileSet, cam: &Camera2D, screen: V2) -> u32 {
        let (x0, y0, x1, y1) = cam.view_rect(screen);
        self.draw_rect(frame, set, (x0, y0, x1, y1))
    }

    /// Draw the tiles overlapping a world rectangle (x0, y0, x1, y1).
    pub fn draw_rect(&self, frame: &mut Frame, set: &TileSet, view: (f32, f32, f32, f32)) -> u32 {
        let ts = self.tile_size;
        let cx0 = ((view.0 / ts).floor() as i32).max(0);
        let cy0 = ((view.1 / ts).floor() as i32).max(0);
        let cx1 = ((view.2 / ts).ceil() as i32).min(self.w as i32);
        let cy1 = ((view.3 / ts).ceil() as i32).min(self.h as i32);
        let mut n = 0;
        for y in cy0..cy1 {
            for x in cx0..cx1 {
                let t = self.cells[(y as u32 * self.w + x as u32) as usize];
                if let Some(uv) = set.tiles.get(t as usize) {
                    // A hair of overlap hides seams from rounding when zoomed.
                    frame.rect(x as f32 * ts, y as f32 * ts, ts * 1.0005, ts * 1.0005, *uv, self.tint);
                    n += 1;
                }
            }
        }
        n
    }

    /// Cells for which `solid(tile)` is true, as a grid for `path::Grid`.
    pub fn walls(&self, solid: impl Fn(u16) -> bool) -> Vec<bool> {
        self.cells.iter().map(|&t| t != Self::EMPTY && solid(t)).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cells_culling_and_text_maps() {
        let m = TileMap::from_rows(&["#..#", "####"], 16.0, |c| (c == '#').then_some(3));
        assert_eq!((m.w, m.h), (4, 2));
        assert_eq!(m.get(0, 0), 3);
        assert_eq!(m.get(1, 0), TileMap::EMPTY);
        assert_eq!(m.get(-1, 0), TileMap::EMPTY);
        assert_eq!(m.cell_at(V2::new(17.0, 31.0)), (1, 1));
        let set = TileSet::grid(0, 0, 16, 16, 4, 1, 0, 64, 16);
        let mut f = Frame::default();
        assert_eq!(m.draw_rect(&mut f, &set, (0.0, 0.0, 64.0, 32.0)), 6);
        assert_eq!(m.draw_rect(&mut f, &set, (20.0, 20.0, 30.0, 30.0)), 1, "culled to the view");
        assert_eq!(m.walls(|t| t == 3).iter().filter(|w| **w).count(), 6);
    }
}
