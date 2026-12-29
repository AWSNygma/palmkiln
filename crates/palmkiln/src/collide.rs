//! 2D collision queries without a physics engine: overlap tests, rays and sweeps for
//! circles, rectangles and segments, the push that separates two shapes, and a spatial hash
//! for "what's near here" over thousands of objects (Godot's `Area2D` and
//! `PhysicsDirectSpaceState2D` queries, for games that run their own movement).

use crate::input::V2;
use crate::math::Rect;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Circle {
    pub c: V2,
    pub r: f32,
}

/// A ray or segment hit: distance along the ray (in units of the direction's length, so
/// 0..1 for a segment from `a` to `b`), the point and the surface normal.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Hit {
    pub t: f32,
    pub point: V2,
    pub normal: V2,
}

pub fn circle_circle(a: Circle, b: Circle) -> bool {
    a.c.dist_sq(b.c) < (a.r + b.r) * (a.r + b.r)
}

pub fn circle_rect(c: Circle, r: Rect) -> bool {
    r.clamp_point(c.c).dist_sq(c.c) < c.r * c.r
}

pub fn point_in_circle(p: V2, c: Circle) -> bool {
    p.dist_sq(c.c) < c.r * c.r
}

/// Point inside a polygon (any winding, even-odd rule).
pub fn point_in_polygon(p: V2, poly: &[V2]) -> bool {
    let mut inside = false;
    let mut j = poly.len().wrapping_sub(1);
    for i in 0..poly.len() {
        let (a, b) = (poly[i], poly[j]);
        if (a.y > p.y) != (b.y > p.y) && p.x < (b.x - a.x) * (p.y - a.y) / (b.y - a.y) + a.x {
            inside = !inside;
        }
        j = i;
    }
    inside
}

/// The vector to move `a` by so it no longer overlaps `b` (shortest way out), if they overlap.
pub fn separate_circles(a: Circle, b: Circle) -> Option<V2> {
    let d = a.c - b.c;
    let l = d.len();
    let pen = a.r + b.r - l;
    if pen <= 0.0 {
        return None;
    }
    Some(if l > 1e-6 { d * (pen / l) } else { V2::new(pen, 0.0) })
}

/// Move a circle out of a rectangle (slide along walls).
pub fn separate_circle_rect(c: Circle, r: Rect) -> Option<V2> {
    let q = r.clamp_point(c.c);
    let d = c.c - q;
    let l = d.len();
    if l >= c.r {
        return None;
    }
    if l > 1e-6 {
        return Some(d * ((c.r - l) / l));
    }
    // Centre inside: leave through the nearest side.
    let (left, right, top, bottom) = (c.c.x - r.x, r.right() - c.c.x, c.c.y - r.y, r.bottom() - c.c.y);
    let m = left.min(right).min(top).min(bottom);
    Some(if m == left {
        V2::new(-(left + c.r), 0.0)
    } else if m == right {
        V2::new(right + c.r, 0.0)
    } else if m == top {
        V2::new(0.0, -(top + c.r))
    } else {
        V2::new(0.0, bottom + c.r)
    })
}

/// Move rectangle `a` out of `b` the shortest way.
pub fn separate_rects(a: Rect, b: Rect) -> Option<V2> {
    a.intersection(b)?;
    // The four ways out. (The overlap's own size isn't one when `a` is inside `b`.)
    let least = |x: f32, y: f32| if x.abs() <= y.abs() { x } else { y };
    let x = least(b.x - a.right(), b.right() - a.x);
    let y = least(b.y - a.bottom(), b.bottom() - a.y);
    Some(if x.abs() < y.abs() { V2::new(x, 0.0) } else { V2::new(0.0, y) })
}

/// A ray from `o` along `d` against a circle; `max_t` limits the length (1 for a segment
/// `o..o+d`). From inside the circle it hits at `t = 0` with the normal from the centre to
/// `o` (zero when `o` is the centre).
pub fn ray_circle(o: V2, d: V2, c: Circle, max_t: f32) -> Option<Hit> {
    let m = o - c.c;
    let a = d.dot(d);
    if a <= 0.0 {
        return None;
    }
    let b = m.dot(d);
    let cc = m.dot(m) - c.r * c.r;
    if cc > 0.0 && b > 0.0 {
        return None;
    }
    let disc = b * b - a * cc;
    if disc < 0.0 {
        return None;
    }
    let t = ((-b - disc.sqrt()) / a).max(0.0);
    if t > max_t {
        return None;
    }
    let point = o + d * t;
    Some(Hit { t, point, normal: (point - c.c).normalized() })
}

/// A ray against a rectangle (slab test). From inside the rectangle it hits at `t = 0` with
/// a zero normal: nothing to reflect off, so test for that before bouncing. On an edge it
/// hits (at `t = 0`, with the edge's normal) only if it goes in, not along or away.
pub fn ray_rect(o: V2, d: V2, r: Rect, max_t: f32) -> Option<Hit> {
    let (mut t0, mut t1) = (0.0f32, max_t);
    let mut normal = V2::ZERO;
    for (oo, dd, lo, hi, n) in [(o.x, d.x, r.x, r.right(), V2::X), (o.y, d.y, r.y, r.bottom(), V2::Y)] {
        if dd.abs() < 1e-12 {
            if oo <= lo || oo >= hi {
                return None;
            }
            continue;
        }
        let (mut a, mut b) = ((lo - oo) / dd, (hi - oo) / dd);
        let mut na = -n;
        if a > b {
            std::mem::swap(&mut a, &mut b);
            na = n;
        }
        if a > t0 || (a == 0.0 && t0 == 0.0 && normal == V2::ZERO) {
            t0 = a;
            normal = na;
        }
        t1 = t1.min(b);
        if t0 > t1 || (b <= 0.0 && max_t > 0.0) {
            return None;
        }
    }
    Some(Hit { t: t0, point: o + d * t0, normal })
}

/// A ray against segment `a..b`.
pub fn ray_segment(o: V2, d: V2, a: V2, b: V2, max_t: f32) -> Option<Hit> {
    let e = b - a;
    let den = d.cross(e);
    if den.abs() < 1e-12 {
        return None;
    }
    let w = a - o;
    let t = w.cross(e) / den;
    let u = w.cross(d) / den;
    if t < 0.0 || t > max_t || !(0.0..=1.0).contains(&u) {
        return None;
    }
    let mut n = e.perp().normalized();
    if n.dot(d) > 0.0 {
        n = -n;
    }
    Some(Hit { t, point: o + d * t, normal: n })
}

/// A circle moving from `c.c` along `v` against a rectangle: where it first touches
/// (Minkowski sum: the ray against the rectangle grown by the radius, with rounded corners).
/// A circle already touching or overlapping hits at `t = 0`, with the way out as the normal,
/// unless it moves along the surface or away from it, so one moved to its hit can slide on.
pub fn sweep_circle_rect(c: Circle, v: V2, r: Rect) -> Option<Hit> {
    let gap = c.c - r.clamp_point(c.c);
    if gap.len() <= c.r + 1e-4 * (1.0 + c.r) {
        let normal = if gap.len() > 1e-6 { gap.normalized() } else { separate_circle_rect(c, r).unwrap_or(V2::ZERO).normalized() };
        return (v.dot(normal) < -1e-4 * v.len()).then_some(Hit { t: 0.0, point: c.c, normal });
    }
    let grown = r.inset(-c.r);
    let hit = ray_rect(c.c, v, grown, 1.0)?;
    let p = hit.point;
    // In a corner region the true shape is a quarter circle around the corner.
    let cx = if p.x < r.x { Some(r.x) } else if p.x > r.right() { Some(r.right()) } else { None };
    let cy = if p.y < r.y { Some(r.y) } else if p.y > r.bottom() { Some(r.bottom()) } else { None };
    match (cx, cy) {
        (Some(x), Some(y)) => ray_circle(c.c, v, Circle { c: V2::new(x, y), r: c.r }, 1.0),
        _ => Some(hit),
    }
}

/// A grid of buckets over world space, for finding what's near a point or a rectangle
/// without testing everything. Items are `u32` ids (indices into the game's own arrays).
/// Rebuild it each frame (`clear` then `insert`), or move items with `remove`/`insert`.
#[derive(Clone, Debug)]
pub struct SpatialHash {
    pub cell: f32,
    buckets: std::collections::HashMap<(i32, i32), Vec<u32>>,
    /// Scratch for de-duplicating results.
    stamp: Vec<u32>,
    epoch: u32,
}

impl SpatialHash {
    /// `cell` about the size of a typical object (or a query radius).
    pub fn new(cell: f32) -> SpatialHash {
        SpatialHash { cell: cell.max(1e-3), buckets: Default::default(), stamp: Vec::new(), epoch: 0 }
    }

    /// Cells a rectangle covers, at most `MAX_SPAN` cells a side (a huge, infinite or NaN
    /// rectangle from stray movement code would otherwise loop over billions of cells).
    fn range(&self, r: Rect) -> (i32, i32, i32, i32) {
        const MAX_SPAN: i32 = 1024;
        let c = self.cell;
        let cell = |v: f32| if v.is_nan() { 0 } else { (v / c).floor().clamp(-1e9, 1e9) as i32 };
        let (x0, y0) = (cell(r.x), cell(r.y));
        let (x1, y1) = (cell(r.right()).max(x0), cell(r.bottom()).max(y0));
        (x0, y0, x1.min(x0.saturating_add(MAX_SPAN)), y1.min(y0.saturating_add(MAX_SPAN)))
    }

    /// Drop the items. Bucket memory is kept for the cells in use; buckets that were already
    /// empty (unused since the last `clear`) are freed when they are most of the map, so a
    /// world roamed over doesn't keep every cell it ever touched.
    pub fn clear(&mut self) {
        let stale = self.buckets.values().filter(|b| b.is_empty()).count();
        if stale > 64 && stale * 2 > self.buckets.len() {
            self.buckets.retain(|_, b| !b.is_empty());
        }
        for b in self.buckets.values_mut() {
            b.clear();
        }
    }

    /// Buckets held (for tests and memory checks).
    pub fn buckets(&self) -> usize {
        self.buckets.len()
    }

    pub fn insert(&mut self, id: u32, bounds: Rect) {
        let (x0, y0, x1, y1) = self.range(bounds);
        for y in y0..=y1 {
            for x in x0..=x1 {
                self.buckets.entry((x, y)).or_default().push(id);
            }
        }
    }

    pub fn insert_point(&mut self, id: u32, p: V2) {
        self.insert(id, Rect::new(p.x, p.y, 0.0, 0.0));
    }

    pub fn remove(&mut self, id: u32, bounds: Rect) {
        let (x0, y0, x1, y1) = self.range(bounds);
        for y in y0..=y1 {
            for x in x0..=x1 {
                if let Some(b) = self.buckets.get_mut(&(x, y)) {
                    if let Some(i) = b.iter().position(|&v| v == id) {
                        b.swap_remove(i);
                    }
                    // Items moved about with `remove` and `insert` leave no trail of cells.
                    if b.is_empty() {
                        self.buckets.remove(&(x, y));
                    }
                }
            }
        }
    }

    /// Ids whose buckets touch `area`, each once, appended to `out`. These are candidates:
    /// test the exact shapes afterwards.
    pub fn query(&mut self, area: Rect, out: &mut Vec<u32>) {
        self.epoch = self.epoch.wrapping_add(1);
        if self.epoch == 0 {
            self.stamp.fill(0);
            self.epoch = 1;
        }
        let (x0, y0, x1, y1) = self.range(area);
        for y in y0..=y1 {
            for x in x0..=x1 {
                if let Some(b) = self.buckets.get(&(x, y)) {
                    for &id in b {
                        let i = id as usize;
                        if i >= self.stamp.len() {
                            self.stamp.resize(i + 1, 0);
                        }
                        if self.stamp[i] != self.epoch {
                            self.stamp[i] = self.epoch;
                            out.push(id);
                        }
                    }
                }
            }
        }
    }

    /// Candidates within `radius` of `p`.
    pub fn query_radius(&mut self, p: V2, radius: f32, out: &mut Vec<u32>) {
        self.query(Rect::from_center(p, radius * 2.0, radius * 2.0), out);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_swept_circle_slides_along_what_it_hit() {
        let wall = Rect::new(0.0, 0.0, 2.0, 2.0);
        let hit = sweep_circle_rect(Circle { c: V2::new(-3.1, 0.7), r: 0.37 }, V2::new(6.0, 0.0), wall).unwrap();
        let at = Circle { c: hit.point, r: 0.37 };
        assert!(sweep_circle_rect(at, V2::new(0.0, 5.0), wall).is_none(), "along");
        assert!(sweep_circle_rect(at, V2::new(-1.0, 0.2), wall).is_none(), "away");
        let again = sweep_circle_rect(at, V2::new(1.0, 0.5), wall).unwrap();
        assert!(again.t == 0.0 && (again.normal - V2::new(-1.0, 0.0)).len() < 1e-3, "{again:?}");
        // The same for a ray from an edge.
        let from = V2::new(0.0, 1.0);
        assert!(ray_rect(from, V2::new(0.0, 1.0), wall, 9.0).is_none());
        assert!(ray_rect(from, V2::new(-1.0, 0.0), wall, 9.0).is_none());
        assert_eq!(ray_rect(from, V2::new(1.0, 0.0), wall, 9.0).unwrap().normal, V2::new(-1.0, 0.0));
        assert_eq!(ray_rect(V2::new(1.0, 1.0), V2::new(1.0, 0.0), wall, 9.0).unwrap().normal, V2::ZERO, "inside, as before");
    }

    #[test]
    fn separated_rectangles_are_apart() {
        for (a, b) in [((4.0, 4.0, 2.0, 2.0), (0.0, 0.0, 10.0, 10.0)), ((50.0, -3.0, 10.0, 20.0), (0.0, 0.0, 1000.0, 40.0)), ((-1.0, 1.0, 9.0, 1.0), (0.0, 0.0, 3.0, 3.0))] {
            let (a, b) = (Rect::new(a.0, a.1, a.2, a.3), Rect::new(b.0, b.1, b.2, b.3));
            let d = separate_rects(a, b).unwrap();
            assert!(separate_rects(Rect::new(a.x + d.x, a.y + d.y, a.w, a.h), b).is_none(), "{a:?} by {d:?}");
        }
        let mut h = SpatialHash::new(1.0);
        for i in 0..100 {
            h.insert_point(1, V2::new(i as f32, 0.0));
            h.remove(1, Rect::new(i as f32, 0.0, 0.0, 0.0));
        }
        assert_eq!(h.buckets(), 0);
    }

    #[test]
    fn overlaps_and_separation() {
        let a = Circle { c: V2::new(0.0, 0.0), r: 1.0 };
        let b = Circle { c: V2::new(1.5, 0.0), r: 1.0 };
        assert!(circle_circle(a, b));
        let push = separate_circles(a, b).unwrap();
        assert!((push - V2::new(-0.5, 0.0)).len() < 1e-5);
        let wall = Rect::new(2.0, -5.0, 10.0, 10.0);
        let c = Circle { c: V2::new(1.5, 0.0), r: 1.0 };
        assert!(circle_rect(c, wall));
        let out = separate_circle_rect(c, wall).unwrap();
        assert!((out - V2::new(-0.5, 0.0)).len() < 1e-5);
        assert!(separate_circle_rect(Circle { c: V2::new(3.0, 0.0), r: 0.5 }, wall).unwrap().x < -1.0, "centre inside leaves left");
        assert_eq!(separate_rects(Rect::new(0.0, 0.0, 2.0, 2.0), Rect::new(1.5, 0.0, 2.0, 2.0)), Some(V2::new(-0.5, 0.0)));
        let tri = [V2::new(0.0, 0.0), V2::new(4.0, 0.0), V2::new(0.0, 4.0)];
        assert!(point_in_polygon(V2::new(1.0, 1.0), &tri) && !point_in_polygon(V2::new(3.0, 3.0), &tri));
    }

    #[test]
    fn rays_and_sweeps() {
        let h = ray_circle(V2::new(-5.0, 0.0), V2::new(10.0, 0.0), Circle { c: V2::ZERO, r: 1.0 }, 1.0).unwrap();
        assert!((h.t - 0.4).abs() < 1e-5 && (h.normal - V2::new(-1.0, 0.0)).len() < 1e-5);
        let r = Rect::new(0.0, 0.0, 2.0, 2.0);
        let h = ray_rect(V2::new(1.0, -4.0), V2::new(0.0, 8.0), r, 1.0).unwrap();
        assert!((h.t - 0.5).abs() < 1e-5 && h.normal == V2::new(0.0, -1.0));
        assert!(ray_rect(V2::new(5.0, -4.0), V2::new(0.0, 8.0), r, 1.0).is_none());
        let h = ray_segment(V2::new(0.0, 0.0), V2::new(4.0, 0.0), V2::new(2.0, -1.0), V2::new(2.0, 1.0), 1.0).unwrap();
        assert!((h.t - 0.5).abs() < 1e-5 && h.normal.x < 0.0);
        let s = sweep_circle_rect(Circle { c: V2::new(-3.0, 1.0), r: 0.5 }, V2::new(6.0, 0.0), r).unwrap();
        assert!((s.point.x - -0.5).abs() < 1e-4, "touches at x = -r");
        // Diagonal into a corner: rounded, so later than the square corner.
        let s = sweep_circle_rect(Circle { c: V2::new(-2.0, -2.0), r: 0.5 }, V2::new(4.0, 4.0), r).unwrap();
        assert!((s.point - V2::ZERO).len() - 0.5 < 1e-3);
    }

    #[test]
    fn spatial_hash_finds_neighbours_once() {
        let mut h = SpatialHash::new(10.0);
        h.insert(1, Rect::new(0.0, 0.0, 25.0, 5.0));
        h.insert_point(2, V2::new(50.0, 50.0));
        h.insert_point(3, V2::new(-15.0, 1.0));
        let mut out = Vec::new();
        h.query(Rect::new(0.0, 0.0, 30.0, 10.0), &mut out);
        assert_eq!(out, vec![1], "once, though in 3 buckets");
        out.clear();
        h.query_radius(V2::new(-10.0, 0.0), 6.0, &mut out);
        assert_eq!(out, vec![3]);
        out.clear();
        h.query_radius(V2::new(-4.0, 0.0), 6.0, &mut out);
        assert_eq!(out, vec![1], "item 3 is two buckets away");
        h.remove(1, Rect::new(0.0, 0.0, 25.0, 5.0));
        out.clear();
        h.query(Rect::new(0.0, 0.0, 30.0, 10.0), &mut out);
        assert!(out.is_empty());
        // A huge or NaN query stays bounded; a world roamed over doesn't keep every cell.
        out.clear();
        h.query(Rect::new(f32::NEG_INFINITY, 0.0, f32::INFINITY, 1.0), &mut out);
        h.query(Rect::new(f32::NAN, f32::NAN, 1.0, 1.0), &mut out);
        let mut roam = SpatialHash::new(1.0);
        for frame in 0..200 {
            roam.clear();
            roam.insert_point(0, V2::new(frame as f32 * 5.0, 0.0));
        }
        assert!(roam.buckets() < 140, "{}", roam.buckets());
    }
}
