//! Device motion (iPhone and iPad, through Core Motion): gravity, rotation rate, user
//! acceleration and attitude, and `tilt` in screen directions for tilt controls. Off until
//! `set_enabled(true)` (the sensors cost battery). Nothing on the Mac or in the simulator,
//! where input scripts set a tilt instead (`tilt 0.3,0`).

use crate::input::V2;
use std::sync::Mutex;

/// One reading, in the device's axes (x right and y up in portrait, z out of the screen).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Motion {
    /// Gravity in g (length about 1).
    pub gravity: [f32; 3],
    /// Acceleration the player gives the device, gravity removed, in g.
    pub user_accel: [f32; 3],
    /// Radians per second about each axis.
    pub rotation_rate: [f32; 3],
    /// Roll, pitch and yaw in radians.
    pub attitude: [f32; 3],
    /// Gravity in screen directions for the current interface orientation: x right, y
    /// down, so tipping the right edge of the screen down gives a positive x. -1..1.
    pub tilt: V2,
}

static ENABLED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
static LATEST: Mutex<Option<Motion>> = Mutex::new(None);
/// A tilt set by an input script, which wins over the sensors.
static SCRIPTED: Mutex<Option<V2>> = Mutex::new(None);

/// Start (`true`) or stop reading the sensors.
pub fn set_enabled(on: bool) {
    ENABLED.store(on, std::sync::atomic::Ordering::Relaxed);
    #[cfg(target_os = "ios")]
    crate::ios::set_motion(on);
}

pub fn enabled() -> bool {
    ENABLED.load(std::sync::atomic::Ordering::Relaxed)
}

/// This frame's reading: `None` until enabled and the first sample arrives, and always on
/// the Mac unless a script tilts.
pub fn motion() -> Option<Motion> {
    if let Some(t) = SCRIPTED.lock().ok().and_then(|s| *s) {
        return Some(Motion { tilt: t, gravity: [t.x, -t.y, -(1.0 - t.len_sq().min(1.0)).sqrt()], ..Default::default() });
    }
    if !enabled() {
        return None;
    }
    LATEST.lock().ok().and_then(|m| *m)
}

/// Gravity's screen tilt for UIKit's interface orientation (`UIInterfaceOrientation`: 1
/// portrait, 2 upside down, 3 landscape right with the home button on the right, 4
/// landscape left with it on the left).
pub fn screen_tilt(gravity: [f32; 3], orientation: i64) -> V2 {
    let [x, y, _] = gravity;
    match orientation {
        2 => V2::new(-x, y),
        // LandscapeRight, home button on the right: the device's top points left, so
        // screen right is the device's -y and screen down its -x.
        3 => V2::new(-y, -x),
        // LandscapeLeft, home button on the left: the device's top points right.
        4 => V2::new(y, x),
        _ => V2::new(x, -y),
    }
}

#[allow(dead_code)]
pub(crate) fn set_latest(m: Option<Motion>) {
    if let Ok(mut l) = LATEST.lock() {
        *l = m;
    }
}

pub(crate) fn set_scripted(t: Option<V2>) {
    if let Ok(mut s) = SCRIPTED.lock() {
        *s = t;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tilt_follows_the_interface_orientation() {
        // Portrait, lying flat then tipped right edge down.
        assert_eq!(screen_tilt([0.0, 0.0, -1.0], 1), V2::new(0.0, 0.0));
        assert_eq!(screen_tilt([0.5, 0.0, -0.8], 1), V2::new(0.5, 0.0));
        // Upright in portrait: gravity along -y is "down" on screen.
        assert_eq!(screen_tilt([0.0, -1.0, 0.0], 1), V2::new(0.0, 1.0));
        // UIInterfaceOrientationLandscapeRight (3, home button right, the device's top to
        // the left): gravity toward the device's top is screen left, toward its left edge
        // (-x, the screen's bottom) is screen down.
        assert_eq!(screen_tilt([0.0, 1.0, 0.0], 3), V2::new(-1.0, 0.0));
        assert_eq!(screen_tilt([-1.0, 0.0, 0.0], 3), V2::new(0.0, 1.0));
        // LandscapeLeft (4, the device's top to the right): the mirror image.
        assert_eq!(screen_tilt([0.0, 1.0, 0.0], 4), V2::new(1.0, 0.0));
        assert_eq!(screen_tilt([-1.0, 0.0, 0.0], 4), V2::new(0.0, -1.0));
        set_scripted(Some(V2::new(0.3, 0.0)));
        assert_eq!(motion().map(|m| m.tilt), Some(V2::new(0.3, 0.0)));
        set_scripted(None);
        assert_eq!(motion(), None);
    }
}
