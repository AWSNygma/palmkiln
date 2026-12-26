//! 2D rigid-body physics (feature `physics`), a small layer over Rapier: bodies with circle,
//! box, capsule and polygon shapes in the game's world units, contacts as events, ray
//! casts, a few joints, and an outline drawing for debugging. `rapier2d` is re-exported and
//! `World::raw` gives the whole Rapier world for anything else.
//!
//! Rapier works in metres; `World::new(pixels_per_metre)` converts positions, sizes,
//! velocities, impulses and gravity, so the game keeps its own units (50 world units a
//! metre by default: a 1.8 m person is 90 units tall). Mass stays in kilograms: `density`
//! is kilograms per square metre, so a body's mass is its size in metres times its
//! density. Spring stiffness (N/m, which is kg/s²) and damping (kg/s) have no length in
//! them and mean the same at any scale. Step it from the game's fixed step for repeatable
//! results.

use crate::input::V2;
use crate::sprite::{Frame, Rgba, Uv};
pub use rapier2d;
use rapier2d::prelude::*;

/// A body in the world.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct BodyId(pub RigidBodyHandle);

/// A joint between two bodies.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct JointId(pub ImpulseJointHandle);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// Moved by forces and collisions.
    Dynamic,
    /// Never moves (walls, ground).
    Static,
    /// Moved by the game (`set_position`); pushes dynamic bodies.
    Kinematic,
}

/// A collision shape, in world units, centred on the body.
#[derive(Clone, Debug, PartialEq)]
pub enum Shape {
    Circle(f32),
    /// Width, height.
    Box(f32, f32),
    /// A vertical capsule: total height, radius.
    Capsule(f32, f32),
    /// A convex polygon (its convex hull is used).
    Polygon(Vec<V2>),
    /// An open chain of segments (terrain); for static bodies.
    Chain(Vec<V2>),
}

/// A body to add (`World::add`). Start from `Body::dynamic(shape)` and set fields.
#[derive(Clone, Debug, PartialEq)]
pub struct Body {
    pub kind: Kind,
    pub shape: Shape,
    pub pos: V2,
    pub angle: f32,
    pub velocity: V2,
    /// Kilograms per square metre (Rapier's unit, not per world unit): the mass is the
    /// shape's area in square metres times this.
    pub density: f32,
    pub friction: f32,
    /// Bounciness, 0..1.
    pub restitution: f32,
    /// Detects overlaps (contact events) without colliding.
    pub sensor: bool,
    /// Never rotates (characters).
    pub fixed_rotation: bool,
    /// Continuous collision detection, for fast bullets.
    pub bullet: bool,
    pub linear_damping: f32,
    /// Anything the game wants back from contacts and ray hits (an entity index).
    pub user: u64,
}

impl Body {
    pub fn new(kind: Kind, shape: Shape, pos: V2) -> Body {
        Body { kind, shape, pos, angle: 0.0, velocity: V2::default(), density: 1.0, friction: 0.5, restitution: 0.0, sensor: false, fixed_rotation: false, bullet: false, linear_damping: 0.0, user: 0 }
    }
    pub fn dynamic(shape: Shape, pos: V2) -> Body {
        Body::new(Kind::Dynamic, shape, pos)
    }
    pub fn fixed(shape: Shape, pos: V2) -> Body {
        Body::new(Kind::Static, shape, pos)
    }
    pub fn kinematic(shape: Shape, pos: V2) -> Body {
        Body::new(Kind::Kinematic, shape, pos)
    }
}

/// Two bodies started or stopped touching during the last step.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Contact {
    pub a: BodyId,
    pub b: BodyId,
    pub a_user: u64,
    pub b_user: u64,
    pub started: bool,
    /// One of the two is a sensor.
    pub sensor: bool,
}

/// What a ray hit.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RayHit {
    pub body: BodyId,
    pub user: u64,
    pub point: V2,
    pub normal: V2,
    pub distance: f32,
}

/// Collision events from Rapier, kept in one buffer that is reused every step.
#[derive(Default)]
struct Events(std::sync::Mutex<Vec<CollisionEvent>>);

impl EventHandler for Events {
    fn handle_collision_event(&self, _bodies: &RigidBodySet, _colliders: &ColliderSet, event: CollisionEvent, _pair: Option<&ContactPair>) {
        if let Ok(mut v) = self.0.lock() {
            v.push(event);
        }
    }
    fn handle_contact_force_event(&self, _dt: Real, _bodies: &RigidBodySet, _colliders: &ColliderSet, _pair: &ContactPair, _force: Real) {}
    fn handle_soft_body_tear_event(&self, _soft_bodies: &SoftBodySet, _event: &SoftBodyTearEvent) {}
}

/// The simulation.
pub struct World {
    w: PhysicsWorld,
    /// World units per metre.
    ppm: f32,
    contacts: Vec<Contact>,
    /// Events Rapier reports during a step, turned into `contacts` at its end.
    events: Events,
    /// `Stopped` contacts of bodies removed since the last step.
    removed: Vec<Contact>,
    /// Bodies changed since the broad phase last ran; queries update it first.
    dirty: bool,
    /// Bodies added or moved since `refresh` or the last step.
    touched: Vec<RigidBodyHandle>,
    /// The game had the Rapier world in its hands (`raw`): any body may have changed.
    all_touched: bool,
}

fn v(p: V2, k: f32) -> Vector {
    Vector::new(p.x / k, p.y / k)
}

fn back(p: Vector, k: f32) -> V2 {
    V2::new(p.x * k, p.y * k)
}

impl World {
    /// A world with gravity pointing down the screen (+y) at 9.81 m/s².
    pub fn new(pixels_per_metre: f32) -> World {
        let mut w = PhysicsWorld::new();
        w.gravity = Vector::new(0.0, 9.81);
        World { w, ppm: pixels_per_metre.max(1e-3), contacts: Vec::new(), events: Events::default(), removed: Vec::new(), dirty: false, touched: Vec::new(), all_touched: false }
    }

    /// Gravity in world units per second squared.
    pub fn set_gravity(&mut self, g: V2) {
        self.w.gravity = v(g, self.ppm);
    }

    pub fn add(&mut self, b: &Body) -> BodyId {
        let k = self.ppm;
        let builder = match b.kind {
            Kind::Dynamic => RigidBodyBuilder::dynamic(),
            Kind::Static => RigidBodyBuilder::fixed(),
            Kind::Kinematic => RigidBodyBuilder::kinematic_position_based(),
        };
        let mut rb = builder.translation(v(b.pos, k)).rotation(b.angle).linvel(v(b.velocity, k)).linear_damping(b.linear_damping).ccd_enabled(b.bullet).user_data(b.user as u128);
        if b.fixed_rotation {
            rb = rb.lock_rotations();
        }
        let shape = match &b.shape {
            Shape::Circle(r) => ColliderBuilder::ball(r / k),
            Shape::Box(w, h) => ColliderBuilder::cuboid(w / k * 0.5, h / k * 0.5),
            Shape::Capsule(h, r) => ColliderBuilder::capsule_y(((h - 2.0 * r) / k * 0.5).max(0.0), r / k),
            Shape::Polygon(pts) => {
                let pts: Vec<Vector> = pts.iter().map(|p| v(*p, k)).collect();
                // (Fewer than two points would panic in there.)
                (pts.len() > 2).then(|| ColliderBuilder::convex_hull(&pts)).flatten().unwrap_or_else(|| ColliderBuilder::ball(0.01))
            }
            Shape::Chain(pts) => ColliderBuilder::polyline(pts.iter().map(|p| v(*p, k)).collect(), None),
        };
        let mut col = shape.density(b.density).friction(b.friction).restitution(b.restitution).sensor(b.sensor).active_events(ActiveEvents::COLLISION_EVENTS).user_data(b.user as u128);
        // Rapier leaves kinematic-fixed and kinematic-kinematic pairs out by default, so a
        // body the game moves would never enter a fixed trigger or touch a wall.
        if b.sensor || b.kind == Kind::Kinematic {
            col = col.active_collision_types(ActiveCollisionTypes::all());
        }
        let (h, _) = self.w.insert(rb, col);
        self.touched.push(h);
        self.dirty = true;
        BodyId(h)
    }

    /// Remove a body. Anything it was touching gets a `Stopped` contact in the next step.
    pub fn remove(&mut self, id: BodyId) {
        if let Some(b) = self.w.bodies.get(id.0) {
            let np = &self.w.narrow_phase;
            let cols = &self.w.colliders;
            for &h in b.colliders() {
                let touching = np.contact_pairs_with(h).filter(|p| p.has_any_active_contact()).map(|p| (p.collider1, p.collider2));
                let overlapping = np.intersection_pairs_with(h).filter(|p| p.2).map(|p| (p.0, p.1));
                for (c1, c2) in touching.chain(overlapping) {
                    let (Some(a), Some(b)) = (cols.get(c1), cols.get(c2)) else { continue };
                    let (Some(pa), Some(pb)) = (a.parent(), b.parent()) else { continue };
                    self.removed.push(Contact { a: BodyId(pa), b: BodyId(pb), a_user: a.user_data as u64, b_user: b.user_data as u64, started: false, sensor: a.is_sensor() || b.is_sensor() });
                }
            }
        }
        self.w.remove_body_with_colliders(id.0, true);
        self.dirty = true;
    }

    /// Advance by `dt` seconds (call from a fixed step: 1/60 or 1/30). Contacts from this
    /// step are in `contacts` until the next.
    pub fn step(&mut self, dt: f32) {
        self.w.integration_parameters.dt = dt.max(1e-4);
        self.w.step_with_events(&(), &self.events);
        self.touched.clear();
        self.all_touched = false;
        self.dirty = false;
        self.contacts.clear();
        self.contacts.append(&mut self.removed);
        let mut events = self.events.0.lock().unwrap_or_else(|e| e.into_inner());
        for e in events.drain(..) {
            let (c1, c2, started) = match e {
                CollisionEvent::Started(a, b, _) => (a, b, true),
                CollisionEvent::Stopped(a, b, _) => (a, b, false),
            };
            let (Some(a), Some(b)) = (self.w.colliders.get(c1), self.w.colliders.get(c2)) else { continue };
            let (Some(pa), Some(pb)) = (a.parent(), b.parent()) else { continue };
            self.contacts.push(Contact { a: BodyId(pa), b: BodyId(pb), a_user: a.user_data as u64, b_user: b.user_data as u64, started, sensor: a.is_sensor() || b.is_sensor() });
        }
    }

    /// Contacts that started or stopped in the last step (including `Stopped` for bodies
    /// removed since the one before).
    pub fn contacts(&self) -> &[Contact] {
        &self.contacts
    }

    pub fn position(&self, id: BodyId) -> Option<(V2, f32)> {
        self.w.bodies.get(id.0).map(|b| (back(b.translation(), self.ppm), b.rotation().angle()))
    }

    pub fn velocity(&self, id: BodyId) -> Option<V2> {
        self.w.bodies.get(id.0).map(|b| back(b.linvel(), self.ppm))
    }

    pub fn set_velocity(&mut self, id: BodyId, vel: V2) {
        let k = self.ppm;
        if let Some(b) = self.w.bodies.get_mut(id.0) {
            b.set_linvel(v(vel, k), true);
        }
    }

    /// An instant push, in mass times world units per second.
    pub fn apply_impulse(&mut self, id: BodyId, impulse: V2) {
        let k = self.ppm;
        if let Some(b) = self.w.bodies.get_mut(id.0) {
            b.apply_impulse(v(impulse, k), true);
        }
    }

    /// Move a body: kinematic bodies move there by the next step (pushing what's in the way),
    /// others jump there.
    pub fn set_position(&mut self, id: BodyId, pos: V2, angle: f32) {
        let k = self.ppm;
        if let Some(b) = self.w.bodies.get_mut(id.0) {
            if b.is_kinematic() {
                b.set_next_kinematic_position(Pose::new(v(pos, k), angle));
            } else {
                b.set_translation(v(pos, k), true);
                b.set_rotation(Rotation::from_angle(angle), true);
            }
            self.touched.push(id.0);
        }
        self.dirty = true;
    }

    /// The body's `user` value.
    pub fn user(&self, id: BodyId) -> Option<u64> {
        self.w.bodies.get(id.0).map(|b| b.user_data as u64)
    }

    /// Bring the broad phase up to date after adding, moving or removing bodies outside a
    /// step (queries do this themselves).
    pub fn refresh(&mut self) {
        if !self.dirty {
            return;
        }
        // Only the tree that queries read. Running Rapier's collision detection here would
        // use up its lists of what changed without telling its islands, which decide what
        // moves: new bodies would never fall, and ones asleep on a removed floor never wake.
        self.w.bodies.propagate_modified_body_positions_to_colliders(&mut self.w.colliders);
        let mut touched = std::mem::take(&mut self.touched);
        if self.all_touched {
            touched = self.w.bodies.iter().map(|b| b.0).collect();
        }
        for h in touched.drain(..) {
            for &c in self.w.bodies.get(h).map_or(&[][..], |b| b.colliders()) {
                let Some(aabb) = self.w.colliders.get(c).map(|c| c.compute_aabb()) else { continue };
                if aabb.mins.is_finite() && aabb.maxs.is_finite() {
                    self.w.broad_phase.set_aabb(&self.w.integration_parameters, c, aabb);
                }
            }
        }
        self.touched = touched;
        self.all_touched = false;
        self.dirty = false;
    }

    /// The first body a ray from `origin` along `dir` hits within `max` world units.
    pub fn ray(&mut self, origin: V2, dir: V2, max: f32) -> Option<RayHit> {
        self.refresh();
        let k = self.ppm;
        let d = dir.normalized();
        let ray = Ray::new(v(origin, k), Vector::new(d.x, d.y));
        let (h, hit) = self.w.cast_ray_and_get_normal(&ray, max / k, true, QueryFilter::default())?;
        let c = self.w.colliders.get(h)?;
        let toi = hit.time_of_impact;
        Some(RayHit { body: BodyId(c.parent()?), user: c.user_data as u64, point: origin + d * (toi * k), normal: V2::new(hit.normal.x, hit.normal.y), distance: toi * k })
    }

    /// Bodies whose shapes contain `p`.
    pub fn bodies_at(&mut self, p: V2) -> Vec<BodyId> {
        self.refresh();
        let mut out = Vec::new();
        for (h, _) in self.w.intersect_point(v(p, self.ppm), QueryFilter::default()) {
            if let Some(parent) = self.w.colliders.get(h).and_then(|c| c.parent()) {
                out.push(BodyId(parent));
            }
        }
        out
    }

    /// A hinge: the two bodies turn about `anchor` (world units, given in world space).
    pub fn hinge(&mut self, a: BodyId, b: BodyId, anchor: V2) -> Option<JointId> {
        let (la, lb) = (self.local(a, anchor)?, self.local(b, anchor)?);
        let j = RevoluteJointBuilder::new().local_anchor1(la).local_anchor2(lb);
        Some(JointId(self.w.insert_impulse_joint(a.0, b.0, j)))
    }

    /// Rapier panics in its next step on a joint to a body that isn't there.
    fn join(&mut self, a: BodyId, b: BodyId, j: impl Into<GenericJoint>) -> JointId {
        if self.w.bodies.get(a.0).is_none() || self.w.bodies.get(b.0).is_none() {
            return JointId(ImpulseJointHandle::invalid());
        }
        JointId(self.w.insert_impulse_joint(a.0, b.0, j))
    }

    /// A rope: the bodies' centres stay at most `length` apart. Does nothing (and returns an
    /// id that names no joint) if either body has been removed.
    pub fn rope(&mut self, a: BodyId, b: BodyId, length: f32) -> JointId {
        let j = RopeJointBuilder::new(length / self.ppm);
        self.join(a, b, j)
    }

    /// A spring between the centres, resting at `length` (world units), with `stiffness` in
    /// N/m and `damping` in N·s/m. Neither has a length in it once masses are in kilograms,
    /// so they mean the same at any `pixels_per_metre`. Removed bodies are as in `rope`.
    pub fn spring(&mut self, a: BodyId, b: BodyId, length: f32, stiffness: f32, damping: f32) -> JointId {
        let j = SpringJointBuilder::new(length / self.ppm, stiffness, damping);
        self.join(a, b, j)
    }

    pub fn remove_joint(&mut self, j: JointId) {
        self.w.remove_impulse_joint(j.0);
    }

    fn local(&self, id: BodyId, world: V2) -> Option<Vector> {
        let b = self.w.bodies.get(id.0)?;
        Some(b.position().inverse_transform_point(v(world, self.ppm)))
    }

    /// Number of bodies.
    pub fn len(&self) -> usize {
        self.w.bodies.len()
    }

    pub fn is_empty(&self) -> bool {
        self.w.bodies.is_empty()
    }

    /// The Rapier world, for everything this layer doesn't cover (in metres).
    pub fn raw(&mut self) -> &mut PhysicsWorld {
        self.dirty = true;
        self.all_touched = true;
        &mut self.w
    }

    /// World units per metre.
    pub fn scale(&self) -> f32 {
        self.ppm
    }

    /// Outline every collider into the current (world-camera) layer with `white`, `width`
    /// world units thick: green awake, grey asleep, yellow sensors.
    pub fn debug_draw(&self, frame: &mut Frame, white: Uv, width: f32) {
        let k = self.ppm;
        for (_, c) in self.w.colliders.iter() {
            let awake = c.parent().and_then(|p| self.w.bodies.get(p)).is_some_and(|b| !b.is_sleeping() && b.is_dynamic());
            let col = if c.is_sensor() { Rgba::rgb(240, 220, 60) } else if awake { Rgba::rgb(80, 230, 120) } else { Rgba::rgb(150, 150, 160) };
            let pose = c.position();
            let tp = |p: Vector| back(pose.transform_point(p), k);
            let shape = c.shape();
            let mut poly: Vec<V2> = Vec::new();
            if let Some(b) = shape.as_ball() {
                for i in 0..20 {
                    let a = i as f32 / 20.0 * std::f32::consts::TAU;
                    poly.push(tp(Vector::new(a.cos() * b.radius, a.sin() * b.radius)));
                }
                // A spoke shows the rotation.
                frame.line(tp(Vector::ZERO).x, tp(Vector::ZERO).y, poly[0].x, poly[0].y, width, white, col);
            } else if let Some(r) = shape.as_cuboid() {
                let h = r.half_extents;
                poly = [(-h.x, -h.y), (h.x, -h.y), (h.x, h.y), (-h.x, h.y)].iter().map(|&(x, y)| tp(Vector::new(x, y))).collect();
            } else if let Some(cap) = shape.as_capsule() {
                let (a, b, r) = (cap.segment.a, cap.segment.b, cap.radius);
                for i in 0..=10 {
                    let t = std::f32::consts::PI * i as f32 / 10.0;
                    poly.push(tp(b + Vector::new(t.cos() * r, t.sin() * r)));
                }
                for i in 0..=10 {
                    let t = std::f32::consts::PI + std::f32::consts::PI * i as f32 / 10.0;
                    poly.push(tp(a + Vector::new(t.cos() * r, t.sin() * r)));
                }
            } else if let Some(p) = shape.as_convex_polygon() {
                poly = p.points().iter().map(|q| tp(*q)).collect();
            } else if let Some(pl) = shape.as_polyline() {
                for s in pl.segments() {
                    let (a, b) = (tp(s.a), tp(s.b));
                    frame.line(a.x, a.y, b.x, b.y, width, white, col);
                }
            }
            for i in 0..poly.len() {
                let (a, b) = (poly[i], poly[(i + 1) % poly.len()]);
                frame.line(a.x, a.y, b.x, b.y, width, white, col);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ground(w: &mut World) -> BodyId {
        w.add(&Body::fixed(Shape::Box(2000.0, 40.0), V2::new(0.0, 500.0)))
    }

    #[test]
    fn falls_lands_and_reports_contacts() {
        let mut w = World::new(50.0);
        let g = ground(&mut w);
        let ball = w.add(&Body { user: 7, ..Body::dynamic(Shape::Circle(20.0), V2::new(0.0, 0.0)) });
        let mut landed = None;
        for i in 0..240 {
            w.step(1.0 / 60.0);
            if let Some(c) = w.contacts().iter().find(|c| c.started) {
                assert!((c.a == g && c.b == ball) || (c.b == g && c.a == ball));
                assert!(c.a_user == 7 || c.b_user == 7);
                landed.get_or_insert(i);
            }
        }
        let (p, _) = w.position(ball).unwrap();
        // Resting on the ground's top (y 480) at its radius.
        assert!((p.y - 460.0).abs() < 2.0, "rests on the ground: {p:?}");
        // Falling 460 units (9.2 m) takes about 1.37 s.
        let f = landed.expect("landed") as f32 / 60.0;
        assert!((f - 1.37).abs() < 0.1, "landed after {f} s");
        assert!(w.velocity(ball).unwrap().len() < 5.0);
    }

    #[test]
    fn kinematic_triggers_query_events_and_removal() {
        let mut w = World::new(50.0);
        w.set_gravity(V2::default());
        let zone = w.add(&Body { sensor: true, ..Body::fixed(Shape::Box(100.0, 100.0), V2::new(500.0, 0.0)) });
        // A kinematic body the game moves enters a fixed trigger.
        let k = w.add(&Body::kinematic(Shape::Circle(10.0), V2::new(0.0, 0.0)));
        let mut entered = false;
        for i in 1..=60 {
            w.set_position(k, V2::new(i as f32 * 10.0, 0.0), 0.0);
            w.step(1.0 / 60.0);
            entered |= w.contacts().iter().any(|c| c.started && c.sensor && (c.a == zone || c.b == zone));
        }
        assert!(entered, "kinematic body entered the fixed sensor");
        // A body placed in the trigger, then a ray cast before the step: the query runs
        // collision detection, and its Started still reaches the next step's contacts.
        let d = w.add(&Body::dynamic(Shape::Circle(5.0), V2::new(500.0, 20.0)));
        let _ = w.ray(V2::new(0.0, 300.0), V2::new(1.0, 0.0), 10.0);
        w.step(1.0 / 60.0);
        assert!(w.contacts().iter().any(|c| c.started && (c.a == d || c.b == d)), "{:?}", w.contacts());
        // Removing it reports that it left.
        w.remove(d);
        w.step(1.0 / 60.0);
        assert!(w.contacts().iter().any(|c| !c.started && (c.a == d || c.b == d)), "{:?}", w.contacts());
    }

    #[test]
    fn a_query_before_the_first_step_does_not_freeze_a_body() {
        // Dropped with a ray cast in between (a line-of-sight check after spawning).
        let mut w = World::new(50.0);
        let a = w.add(&Body::dynamic(Shape::Circle(5.0), V2::new(0.0, 0.0)));
        let _ = w.ray(V2::new(0.0, 300.0), V2::new(1.0, 0.0), 10.0);
        for _ in 0..30 {
            w.step(1.0 / 60.0);
        }
        assert!(w.position(a).unwrap().0.y > 20.0, "it falls: {:?}", w.position(a));
        // The same for one added through `raw`.
        let mut w = World::new(50.0);
        let (h, _) = w.raw().insert(RigidBodyBuilder::dynamic(), ColliderBuilder::ball(0.1));
        let _ = w.ray(V2::new(0.0, 300.0), V2::new(1.0, 0.0), 10.0);
        for _ in 0..30 {
            w.step(1.0 / 60.0);
        }
        assert!(w.position(BodyId(h)).unwrap().0.y > 20.0);
        // A ball added touching a floor, both after the first step: it rests there.
        let mut w = World::new(50.0);
        w.step(1.0 / 60.0);
        let floor = w.add(&Body::fixed(Shape::Box(400.0, 20.0), V2::new(0.0, 100.0)));
        let c = w.add(&Body::dynamic(Shape::Box(20.0, 20.0), V2::new(0.0, 80.1)));
        assert_eq!(w.bodies_at(V2::new(0.0, 80.0)), [c], "found before any step");
        let mut landed = false;
        for _ in 0..300 {
            w.step(1.0 / 60.0);
            landed |= w.contacts().iter().any(|c| c.started);
            w.bodies_at(V2::new(0.0, 0.0));
        }
        assert!(landed && (w.position(c).unwrap().0.y - 80.0).abs() < 1.0);
        // The floor goes, with a query before the step: the sleeping box still falls.
        w.remove(floor);
        assert!(w.bodies_at(V2::new(0.0, 100.0)).is_empty());
        for _ in 0..60 {
            w.step(1.0 / 60.0);
        }
        assert!(w.position(c).unwrap().0.y > 150.0, "it falls: {:?}", w.position(c));
        // A joint to a removed body, and a polygon without corners, are harmless.
        w.remove(c);
        let d = w.add(&Body::dynamic(Shape::Polygon(vec![V2::default()]), V2::default()));
        let j = w.rope(d, c, 10.0);
        w.spring(c, d, 10.0, 1.0, 1.0);
        w.step(1.0 / 60.0);
        w.remove_joint(j);
        // And one asleep, pushed, then a query.
        let mut w = World::new(50.0);
        w.set_gravity(V2::default());
        let b = w.add(&Body::dynamic(Shape::Circle(5.0), V2::new(0.0, 0.0)));
        for _ in 0..300 {
            w.step(1.0 / 60.0);
        }
        w.set_velocity(b, V2::new(100.0, 0.0));
        w.add(&Body::fixed(Shape::Circle(5.0), V2::new(0.0, 900.0)));
        w.bodies_at(V2::new(0.0, 300.0));
        for _ in 0..30 {
            w.step(1.0 / 60.0);
        }
        assert!(w.position(b).unwrap().0.x > 20.0, "it moves: {:?}", w.position(b));
    }

    #[test]
    fn rays_sensors_impulses_and_joints() {
        let mut w = World::new(50.0);
        w.set_gravity(V2::default());
        let wall = w.add(&Body { user: 3, ..Body::fixed(Shape::Box(20.0, 200.0), V2::new(300.0, 0.0)) });
        let hit = w.ray(V2::new(0.0, 0.0), V2::new(1.0, 0.0), 1000.0).expect("hits the wall");
        assert_eq!((hit.body, hit.user), (wall, 3));
        assert!((hit.distance - 290.0).abs() < 0.5 && (hit.normal.x + 1.0).abs() < 1e-3, "{hit:?}");
        assert!(w.ray(V2::new(0.0, 0.0), V2::new(-1.0, 0.0), 1000.0).is_none());
        assert_eq!(w.bodies_at(V2::new(305.0, 50.0)), vec![wall]);
        // A sensor reports overlaps without stopping the body.
        let zone = w.add(&Body { sensor: true, ..Body::fixed(Shape::Box(40.0, 40.0), V2::new(100.0, 0.0)) });
        let b = w.add(&Body::dynamic(Shape::Circle(5.0), V2::new(0.0, 0.0)));
        w.apply_impulse(b, V2::new(0.0, 0.0));
        w.set_velocity(b, V2::new(200.0, 0.0));
        let mut entered = false;
        for _ in 0..60 {
            w.step(1.0 / 60.0);
            entered |= w.contacts().iter().any(|c| c.sensor && c.started && (c.a == zone || c.b == zone));
        }
        assert!(entered, "the sensor saw it");
        assert!(w.position(b).unwrap().0.x > 150.0, "and it passed through");
        // A rope keeps two bodies within reach.
        let anchor = w.add(&Body::fixed(Shape::Circle(2.0), V2::new(0.0, -300.0)));
        let bob = w.add(&Body::dynamic(Shape::Circle(5.0), V2::new(0.0, -300.0)));
        w.rope(anchor, bob, 100.0);
        w.set_velocity(bob, V2::new(500.0, 0.0));
        for _ in 0..120 {
            w.step(1.0 / 60.0);
        }
        let d = (w.position(bob).unwrap().0 - V2::new(0.0, -300.0)).len();
        assert!(d < 105.0, "rope holds: {d}");
        // Kinematic bodies follow the game.
        let k = w.add(&Body::kinematic(Shape::Box(10.0, 10.0), V2::new(0.0, 200.0)));
        w.set_position(k, V2::new(50.0, 200.0), 0.5);
        w.step(1.0 / 60.0);
        let (p, a) = w.position(k).unwrap();
        assert!((p.x - 50.0).abs() < 1e-3 && (a - 0.5).abs() < 1e-3);
        let n = w.len();
        w.remove(k);
        assert_eq!(w.len(), n - 1);
        let mut f = Frame::default();
        w.debug_draw(&mut f, Uv::FULL, 1.0);
        assert!(f.sprites.len() > 20);
    }
}
