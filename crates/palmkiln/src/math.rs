//! 2D maths for games: vector operations on [`V2`], [`Rect`] (hit tests, layout cuts) and
//! [`Transform2D`]. With feature `3d`, `glam` covers 3D.

use crate::input::V2;
use std::ops::{AddAssign, Div, Mul, MulAssign, Neg, SubAssign};

impl V2 {
    pub const ZERO: V2 = V2::new(0.0, 0.0);
    pub const ONE: V2 = V2::new(1.0, 1.0);
    pub const X: V2 = V2::new(1.0, 0.0);
    pub const Y: V2 = V2::new(0.0, 1.0);

    pub fn splat(v: f32) -> V2 {
        V2::new(v, v)
    }
    pub fn dot(self, o: V2) -> f32 {
        self.x * o.x + self.y * o.y
    }
    /// z of the 3D cross product: positive when `o` is clockwise of `self` on screen (y down).
    pub fn cross(self, o: V2) -> f32 {
        self.x * o.y - self.y * o.x
    }
    pub fn len(self) -> f32 {
        self.len_sq().sqrt()
    }
    pub fn len_sq(self) -> f32 {
        self.dot(self)
    }
    pub fn dist_sq(self, o: V2) -> f32 {
        (self - o).len_sq()
    }
    /// Unit length, or zero for a zero vector.
    pub fn normalized(self) -> V2 {
        let l = self.len();
        if l > 1e-12 { self * (1.0 / l) } else { V2::ZERO }
    }
    pub fn lerp(self, o: V2, t: f32) -> V2 {
        self + (o - self) * t
    }
    /// Turned 90 degrees (x, y) -> (-y, x).
    pub fn perp(self) -> V2 {
        V2::new(-self.y, self.x)
    }
    pub fn rotate(self, radians: f32) -> V2 {
        let (s, c) = radians.sin_cos();
        V2::new(self.x * c - self.y * s, self.x * s + self.y * c)
    }
    /// Angle from +x in radians (`atan2`).
    pub fn angle(self) -> f32 {
        self.y.atan2(self.x)
    }
    pub fn from_angle(radians: f32) -> V2 {
        let (s, c) = radians.sin_cos();
        V2::new(c, s)
    }
    pub fn min(self, o: V2) -> V2 {
        V2::new(self.x.min(o.x), self.y.min(o.y))
    }
    pub fn max(self, o: V2) -> V2 {
        V2::new(self.x.max(o.x), self.y.max(o.y))
    }
    pub fn abs(self) -> V2 {
        V2::new(self.x.abs(), self.y.abs())
    }
    /// Shortened to at most `max` long.
    pub fn clamp_len(self, max: f32) -> V2 {
        let l = self.len();
        if l > max && l > 0.0 { self * (max / l) } else { self }
    }
    /// Moved toward `target` by at most `step`.
    pub fn move_toward(self, target: V2, step: f32) -> V2 {
        let d = target - self;
        let l = d.len();
        if l <= step || l == 0.0 { target } else { self + d * (step / l) }
    }
    /// Component-wise product.
    pub fn scale(self, o: V2) -> V2 {
        V2::new(self.x * o.x, self.y * o.y)
    }
}

impl Div<f32> for V2 {
    type Output = V2;
    fn div(self, s: f32) -> V2 {
        V2::new(self.x / s, self.y / s)
    }
}
impl Neg for V2 {
    type Output = V2;
    fn neg(self) -> V2 {
        V2::new(-self.x, -self.y)
    }
}
impl AddAssign for V2 {
    fn add_assign(&mut self, o: V2) {
        *self = *self + o;
    }
}
impl SubAssign for V2 {
    fn sub_assign(&mut self, o: V2) {
        *self = *self - o;
    }
}
impl MulAssign<f32> for V2 {
    fn mul_assign(&mut self, s: f32) {
        *self = *self * s;
    }
}
impl Mul<V2> for f32 {
    type Output = V2;
    fn mul(self, v: V2) -> V2 {
        v * self
    }
}

/// An axis-aligned rectangle: top-left `x, y`, size `w, h` (y down, as on screen).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Rect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl Rect {
    pub const fn new(x: f32, y: f32, w: f32, h: f32) -> Rect {
        Rect { x, y, w, h }
    }
    pub fn from_center(c: V2, w: f32, h: f32) -> Rect {
        Rect::new(c.x - w * 0.5, c.y - h * 0.5, w, h)
    }
    /// The rectangle spanning two corners, in either order.
    pub fn from_points(a: V2, b: V2) -> Rect {
        let (lo, hi) = (a.min(b), a.max(b));
        Rect::new(lo.x, lo.y, hi.x - lo.x, hi.y - lo.y)
    }
    pub fn from_array(r: [f32; 4]) -> Rect {
        Rect::new(r[0], r[1], r[2], r[3])
    }
    pub fn to_array(self) -> [f32; 4] {
        [self.x, self.y, self.w, self.h]
    }
    pub fn right(self) -> f32 {
        self.x + self.w
    }
    pub fn bottom(self) -> f32 {
        self.y + self.h
    }
    pub fn center(self) -> V2 {
        V2::new(self.x + self.w * 0.5, self.y + self.h * 0.5)
    }
    pub fn min(self) -> V2 {
        V2::new(self.x, self.y)
    }
    pub fn max(self) -> V2 {
        V2::new(self.right(), self.bottom())
    }
    pub fn size(self) -> V2 {
        V2::new(self.w, self.h)
    }
    pub fn area(self) -> f32 {
        self.w.max(0.0) * self.h.max(0.0)
    }
    pub fn contains(self, p: V2) -> bool {
        p.x >= self.x && p.y >= self.y && p.x < self.right() && p.y < self.bottom()
    }
    pub fn intersects(self, o: Rect) -> bool {
        self.x < o.right() && o.x < self.right() && self.y < o.bottom() && o.y < self.bottom()
    }
    /// The overlap, if any.
    pub fn intersection(self, o: Rect) -> Option<Rect> {
        let (lo, hi) = (self.min().max(o.min()), self.max().min(o.max()));
        (hi.x > lo.x && hi.y > lo.y).then(|| Rect::from_points(lo, hi))
    }
    pub fn union(self, o: Rect) -> Rect {
        Rect::from_points(self.min().min(o.min()), self.max().max(o.max()))
    }
    /// Shrunk by `d` on every side (negative grows).
    pub fn inset(self, d: f32) -> Rect {
        self.inset_by(d, d, d, d)
    }
    pub fn inset_by(self, left: f32, top: f32, right: f32, bottom: f32) -> Rect {
        Rect::new(self.x + left, self.y + top, (self.w - left - right).max(0.0), (self.h - top - bottom).max(0.0))
    }
    pub fn offset(self, d: V2) -> Rect {
        Rect::new(self.x + d.x, self.y + d.y, self.w, self.h)
    }
    /// Closest point inside to `p`.
    /// (A rectangle with negative size or NaN gives its corner, never a panic.)
    pub fn clamp_point(self, p: V2) -> V2 {
        V2::new(p.x.max(self.x).min(self.right().max(self.x)), p.y.max(self.y).min(self.bottom().max(self.y)))
    }
    /// Cut `amount` off the left; returns (the cut part, the rest). The UI layout uses these.
    pub fn cut_left(self, amount: f32) -> (Rect, Rect) {
        let a = amount.max(0.0).min(self.w.max(0.0));
        (Rect::new(self.x, self.y, a, self.h), Rect::new(self.x + a, self.y, self.w - a, self.h))
    }
    pub fn cut_right(self, amount: f32) -> (Rect, Rect) {
        let a = amount.max(0.0).min(self.w.max(0.0));
        (Rect::new(self.right() - a, self.y, a, self.h), Rect::new(self.x, self.y, self.w - a, self.h))
    }
    pub fn cut_top(self, amount: f32) -> (Rect, Rect) {
        let a = amount.max(0.0).min(self.h.max(0.0));
        (Rect::new(self.x, self.y, self.w, a), Rect::new(self.x, self.y + a, self.w, self.h - a))
    }
    pub fn cut_bottom(self, amount: f32) -> (Rect, Rect) {
        let a = amount.max(0.0).min(self.h.max(0.0));
        (Rect::new(self.x, self.bottom() - a, self.w, a), Rect::new(self.x, self.y, self.w, self.h - a))
    }
    /// `n` equal columns with `gap` between them.
    pub fn columns(self, n: usize, gap: f32) -> Vec<Rect> {
        let n = n.max(1);
        let w = ((self.w - gap * (n - 1) as f32) / n as f32).max(0.0);
        (0..n).map(|i| Rect::new(self.x + i as f32 * (w + gap), self.y, w, self.h)).collect()
    }
    /// `n` equal rows with `gap` between them.
    pub fn rows(self, n: usize, gap: f32) -> Vec<Rect> {
        let n = n.max(1);
        let h = ((self.h - gap * (n - 1) as f32) / n as f32).max(0.0);
        (0..n).map(|i| Rect::new(self.x, self.y + i as f32 * (h + gap), self.w, h)).collect()
    }
    /// A `w` x `h` rectangle placed inside at `(ax, ay)`: 0 left/top, 0.5 centre, 1 right/bottom.
    pub fn place(self, w: f32, h: f32, ax: f32, ay: f32) -> Rect {
        Rect::new(self.x + (self.w - w) * ax, self.y + (self.h - h) * ay, w, h)
    }
}

/// A 2D affine transform: `p' = [a c; b d] p + [tx; ty]`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Transform2D {
    pub a: f32,
    pub b: f32,
    pub c: f32,
    pub d: f32,
    pub tx: f32,
    pub ty: f32,
}

impl Default for Transform2D {
    fn default() -> Self {
        Transform2D::IDENTITY
    }
}

impl Transform2D {
    pub const IDENTITY: Transform2D = Transform2D { a: 1.0, b: 0.0, c: 0.0, d: 1.0, tx: 0.0, ty: 0.0 };

    pub fn translate(t: V2) -> Transform2D {
        Transform2D { tx: t.x, ty: t.y, ..Self::IDENTITY }
    }
    pub fn rotate(radians: f32) -> Transform2D {
        let (s, c) = radians.sin_cos();
        Transform2D { a: c, b: s, c: -s, d: c, tx: 0.0, ty: 0.0 }
    }
    pub fn scale(s: V2) -> Transform2D {
        Transform2D { a: s.x, d: s.y, ..Self::IDENTITY }
    }
    /// Scale, then rotate, then move (the usual order for a sprite).
    pub fn from_srt(scale: V2, rotation: f32, translation: V2) -> Transform2D {
        Self::translate(translation).then(Self::rotate(rotation)).then(Self::scale(scale))
    }
    /// `self` applied after `inner`: `(self.then(inner)).apply(p) == self.apply(inner.apply(p))`.
    pub fn then(self, inner: Transform2D) -> Transform2D {
        Transform2D {
            a: self.a * inner.a + self.c * inner.b,
            b: self.b * inner.a + self.d * inner.b,
            c: self.a * inner.c + self.c * inner.d,
            d: self.b * inner.c + self.d * inner.d,
            tx: self.a * inner.tx + self.c * inner.ty + self.tx,
            ty: self.b * inner.tx + self.d * inner.ty + self.ty,
        }
    }
    pub fn apply(self, p: V2) -> V2 {
        V2::new(self.a * p.x + self.c * p.y + self.tx, self.b * p.x + self.d * p.y + self.ty)
    }
    pub fn apply_vector(self, v: V2) -> V2 {
        V2::new(self.a * v.x + self.c * v.y, self.b * v.x + self.d * v.y)
    }
    /// The inverse, or `None` when it squashes everything to a line.
    pub fn inverse(self) -> Option<Transform2D> {
        let det = self.a * self.d - self.b * self.c;
        if det.abs() < 1e-12 {
            return None;
        }
        let i = 1.0 / det;
        let (a, b, c, d) = (self.d * i, -self.b * i, -self.c * i, self.a * i);
        Some(Transform2D { a, b, c, d, tx: -(a * self.tx + c * self.ty), ty: -(b * self.tx + d * self.ty) })
    }
}

/// Linear interpolation of numbers.
pub fn lerp(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t
}

/// Where `v` sits between `a` and `b` (0 at `a`, 1 at `b`), unclamped.
pub fn inverse_lerp(a: f32, b: f32, v: f32) -> f32 {
    if b == a { 0.0 } else { (v - a) / (b - a) }
}

/// Map `v` from `a0..a1` to `b0..b1`, unclamped.
pub fn remap(v: f32, a0: f32, a1: f32, b0: f32, b1: f32) -> f32 {
    lerp(b0, b1, inverse_lerp(a0, a1, v))
}

/// Frame-rate independent smoothing: move `current` toward `target`, keeping
/// `exp(-speed * dt)` of the gap. `speed` 10 closes about 63% of the gap in 0.1 s.
pub fn damp(current: f32, target: f32, speed: f32, dt: f32) -> f32 {
    target + (current - target) * (-speed * dt).exp()
}

/// `damp` for vectors.
pub fn damp_v2(current: V2, target: V2, speed: f32, dt: f32) -> V2 {
    target + (current - target) * (-speed * dt).exp()
}

/// The shortest signed angle from `a` to `b`, in -pi..pi.
pub fn angle_diff(a: f32, b: f32) -> f32 {
    let d = (b - a).rem_euclid(std::f32::consts::TAU);
    if d > std::f32::consts::PI { d - std::f32::consts::TAU } else { d }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vectors() {
        let v = V2::new(3.0, 4.0);
        assert_eq!(v.len(), 5.0);
        assert!((v.normalized().len() - 1.0).abs() < 1e-6);
        assert_eq!(V2::ZERO.normalized(), V2::ZERO);
        let r = V2::X.rotate(std::f32::consts::FRAC_PI_2);
        assert!(r.x.abs() < 1e-6 && (r.y - 1.0).abs() < 1e-6);
        assert_eq!(V2::new(10.0, 0.0).move_toward(V2::ZERO, 3.0), V2::new(7.0, 0.0));
        assert_eq!(v.clamp_len(1.0).len(), 1.0);
        assert!((angle_diff(3.0, -3.0) - (std::f32::consts::TAU - 6.0)).abs() < 1e-5);
        assert!((damp(0.0, 1.0, 10.0, 0.1) - (1.0 - (-1.0f32).exp())).abs() < 1e-6);
    }

    #[test]
    fn rects_cut_and_test() {
        let r = Rect::new(0.0, 0.0, 100.0, 50.0);
        let (bar, rest) = r.cut_top(10.0);
        assert_eq!((bar, rest), (Rect::new(0.0, 0.0, 100.0, 10.0), Rect::new(0.0, 10.0, 100.0, 40.0)));
        let cols = r.columns(3, 5.0);
        assert_eq!(cols.len(), 3);
        assert!((cols[2].right() - 100.0).abs() < 1e-4);
        assert!(r.contains(V2::new(99.0, 49.0)) && !r.contains(V2::new(100.0, 10.0)));
        assert_eq!(r.intersection(Rect::new(90.0, 40.0, 20.0, 20.0)), Some(Rect::new(90.0, 40.0, 10.0, 10.0)));
        assert_eq!(r.intersection(Rect::new(200.0, 0.0, 1.0, 1.0)), None);
        assert_eq!(r.place(20.0, 10.0, 0.5, 1.0), Rect::new(40.0, 40.0, 20.0, 10.0));
        assert_eq!(Rect::from_points(V2::new(5.0, 9.0), V2::new(1.0, 2.0)), Rect::new(1.0, 2.0, 4.0, 7.0));
    }

    #[test]
    fn transforms_compose_and_invert() {
        let t = Transform2D::from_srt(V2::new(2.0, 3.0), 0.7, V2::new(10.0, -4.0));
        let p = V2::new(1.5, -2.0);
        let q = t.apply(p);
        let back = t.inverse().unwrap().apply(q);
        assert!((back - p).len() < 1e-5);
        let u = Transform2D::rotate(0.3).then(Transform2D::translate(V2::new(1.0, 0.0)));
        let expect = Transform2D::rotate(0.3).apply(V2::new(1.0, 0.0) + p);
        assert!((u.apply(p) - expect).len() < 1e-5);
        assert!(Transform2D::scale(V2::new(0.0, 1.0)).inverse().is_none());
    }
}
