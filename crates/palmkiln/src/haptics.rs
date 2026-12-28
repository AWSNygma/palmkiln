//! Haptic patterns through Core Haptics (iPhone): taps and buzzes at chosen times, strengths
//! and sharpness, beyond the six fixed `platform::haptic` effects. Android plays them as a
//! vibration waveform (strength only; Android vibrators have no sharpness). Nothing on the
//! Mac, the simulator, iPads, or after `platform::set_haptics(false)`.
//!
//! ```ignore
//! haptics::play(&Pattern::heartbeat());
//! haptics::play(&Pattern::new().tap(0.0, 1.0, 0.8).buzz(0.05, 0.4, 0.6, 0.3));
//! ```

/// One event: a tap (`duration` 0) or a buzz.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Event {
    /// Seconds from the start.
    pub time: f32,
    /// 0 for a tap, else seconds of a continuous buzz.
    pub duration: f32,
    /// 0..1.
    pub intensity: f32,
    /// 0 (dull thud) to 1 (crisp tick).
    pub sharpness: f32,
}

/// A sequence of haptic events.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Pattern {
    pub events: Vec<Event>,
}

impl Pattern {
    pub fn new() -> Pattern {
        Pattern::default()
    }

    /// Add a tap at `time` seconds.
    pub fn tap(mut self, time: f32, intensity: f32, sharpness: f32) -> Pattern {
        self.events.push(Event { time, duration: 0.0, intensity, sharpness });
        self
    }

    /// Add a buzz from `time` for `duration` seconds.
    pub fn buzz(mut self, time: f32, duration: f32, intensity: f32, sharpness: f32) -> Pattern {
        self.events.push(Event { time, duration: duration.max(0.01), intensity, sharpness });
        self
    }

    /// Two beats.
    pub fn heartbeat() -> Pattern {
        Pattern::new().tap(0.0, 1.0, 0.3).tap(0.18, 0.6, 0.2)
    }

    /// A sharp hit that rumbles off.
    pub fn explosion() -> Pattern {
        Pattern::new().tap(0.0, 1.0, 1.0).buzz(0.0, 0.5, 0.8, 0.1).buzz(0.5, 0.4, 0.3, 0.0)
    }

    /// A low rumble for `secs` (an engine, an earthquake).
    pub fn rumble(secs: f32, intensity: f32) -> Pattern {
        Pattern::new().buzz(0.0, secs, intensity, 0.05)
    }

    /// Seconds until the last event ends.
    pub fn duration(&self) -> f32 {
        self.events.iter().map(|e| e.time + e.duration).fold(0.0, f32::max)
    }
}

/// Play a pattern now.
pub fn play(p: &Pattern) {
    #[cfg(target_os = "ios")]
    if crate::platform::haptics() && !p.events.is_empty() {
        ios::play(p);
    }
    #[cfg(target_os = "android")]
    if crate::platform::haptics() && !p.events.is_empty() {
        crate::android::play_pattern(p);
    }
    let _ = p;
}

/// The device can play patterns (iPhone 8 and later, Android phones).
pub fn supported() -> bool {
    #[cfg(target_os = "ios")]
    return ios::supported();
    #[cfg(target_os = "android")]
    return true;
    #[cfg(not(any(target_os = "ios", target_os = "android")))]
    false
}

/// Milliseconds a tap lasts as a vibration (Android has no transient events).
const TAP_MS: i64 = 12;

/// A pattern as Android's `VibrationEffect.createWaveform` takes it: segment lengths in
/// milliseconds and an amplitude (0 off, 1..255) for each. Where events overlap the
/// stronger wins. At most 10 seconds.
#[cfg_attr(not(target_os = "android"), allow(dead_code))]
pub(crate) fn waveform(p: &Pattern) -> (Vec<i64>, Vec<i32>) {
    const STEP: i64 = 4;
    let end = p
        .events
        .iter()
        .map(|e| (e.time.max(0.0) * 1000.0) as i64 + if e.duration > 0.0 { (e.duration * 1000.0) as i64 } else { TAP_MS })
        .max()
        .unwrap_or(0)
        .min(10_000);
    let (mut t, mut a) = (Vec::new(), Vec::new());
    let mut ms = 0;
    while ms < end {
        let amp = p
            .events
            .iter()
            .filter(|e| {
                let s = (e.time.max(0.0) * 1000.0) as i64;
                let len = if e.duration > 0.0 { (e.duration * 1000.0) as i64 } else { TAP_MS };
                ms >= s && ms < s + len
            })
            .map(|e| (e.intensity.clamp(0.0, 1.0) * 255.0).round() as i32)
            .max()
            .unwrap_or(0);
        if a.last() == Some(&amp) {
            *t.last_mut().unwrap() += STEP.min(end - ms);
        } else {
            t.push(STEP.min(end - ms));
            a.push(amp);
        }
        ms += STEP;
    }
    (t, a)
}

#[cfg(target_os = "ios")]
mod ios {
    use objc2::msg_send;
    use objc2::rc::Retained;
    use objc2::runtime::{AnyClass, AnyObject};
    use objc2_foundation::NSString;
    use std::cell::RefCell;

    #[link(name = "CoreHaptics", kind = "framework")]
    unsafe extern "C" {}

    thread_local! {
        static ENGINE: RefCell<Option<Retained<AnyObject>>> = const { RefCell::new(None) };
    }

    pub(super) fn supported() -> bool {
        let Some(cls) = AnyClass::get(c"CHHapticEngine") else { return false };
        objc2::rc::autoreleasepool(|_| unsafe {
            let caps: *mut AnyObject = msg_send![cls, capabilitiesForHardware];
            !caps.is_null() && msg_send![caps, supportsHaptics]
        })
    }

    fn engine() -> Option<Retained<AnyObject>> {
        ENGINE.with(|e| {
            let mut e = e.borrow_mut();
            if e.is_none() && supported() {
                let cls = AnyClass::get(c"CHHapticEngine")?;
                let mut err: *mut AnyObject = std::ptr::null_mut();
                let alloc: objc2::rc::Allocated<AnyObject> = unsafe { msg_send![cls, alloc] };
                let eng: Option<Retained<AnyObject>> = unsafe { msg_send![alloc, initAndReturnError: &mut err] };
                if let Some(eng) = eng.as_ref() {
                    // Stops itself when idle; `play` starts it again.
                    let _: () = unsafe { msg_send![&**eng, setAutoShutdownEnabled: true] };
                }
                *e = eng;
            }
            e.clone()
        })
    }

    pub(super) fn play(p: &super::Pattern) {
        let Some(eng) = engine() else { return };
        let (Some(param_cls), Some(event_cls), Some(pattern_cls), Some(arr_cls)) = (AnyClass::get(c"CHHapticEventParameter"), AnyClass::get(c"CHHapticEvent"), AnyClass::get(c"CHHapticPattern"), AnyClass::get(c"NSMutableArray")) else { return };
        objc2::rc::autoreleasepool(|_| unsafe {
            let mut err: *mut AnyObject = std::ptr::null_mut();
            let _: bool = msg_send![&*eng, startAndReturnError: &mut err];
            let events: Retained<AnyObject> = msg_send![arr_cls, array];
            for e in &p.events {
                let param = |id: &str, v: f32| -> Retained<AnyObject> {
                    let a: objc2::rc::Allocated<AnyObject> = msg_send![param_cls, alloc];
                    msg_send![a, initWithParameterID: &*NSString::from_str(id), value: v.clamp(0.0, 1.0)]
                };
                let params: Retained<AnyObject> = msg_send![arr_cls, array];
                let _: () = msg_send![&*params, addObject: &*param("HapticIntensity", e.intensity)];
                let _: () = msg_send![&*params, addObject: &*param("HapticSharpness", e.sharpness)];
                let a: objc2::rc::Allocated<AnyObject> = msg_send![event_cls, alloc];
                let ev: Retained<AnyObject> = if e.duration > 0.0 {
                    msg_send![a, initWithEventType: &*NSString::from_str("HapticContinuous"), parameters: &*params, relativeTime: e.time.max(0.0) as f64, duration: e.duration as f64]
                } else {
                    msg_send![a, initWithEventType: &*NSString::from_str("HapticTransient"), parameters: &*params, relativeTime: e.time.max(0.0) as f64]
                };
                let _: () = msg_send![&*events, addObject: &*ev];
            }
            let empty: Retained<AnyObject> = msg_send![arr_cls, array];
            let a: objc2::rc::Allocated<AnyObject> = msg_send![pattern_cls, alloc];
            let pattern: Option<Retained<AnyObject>> = msg_send![a, initWithEvents: &*events, parameters: &*empty, error: &mut err];
            let Some(pattern) = pattern else { return };
            let player: Option<Retained<AnyObject>> = msg_send![&*eng, createPlayerWithPattern: &*pattern, error: &mut err];
            if let Some(player) = player {
                let _: bool = msg_send![&*player, startAtTime: 0.0f64, error: &mut err];
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn waveform_has_taps_gaps_and_the_stronger_overlap() {
        let (t, a) = waveform(&Pattern::heartbeat());
        assert_eq!(a, [255, 0, 153]);
        assert_eq!(t.iter().sum::<i64>(), 180 + TAP_MS);
        assert_eq!(t[0], TAP_MS);
        let (t, a) = waveform(&Pattern::new().buzz(0.0, 0.1, 0.3, 0.0).tap(0.02, 1.0, 1.0));
        assert_eq!(a, [77, 255, 77]);
        assert_eq!(t, [20, TAP_MS, 100 - 20 - TAP_MS]);
        assert_eq!(waveform(&Pattern::new()), (vec![], vec![]));
        assert_eq!(waveform(&Pattern::rumble(60.0, 0.5)).0.iter().sum::<i64>(), 10_000);
    }

    #[test]
    fn patterns_build_and_measure() {
        let p = Pattern::new().tap(0.0, 1.0, 0.5).buzz(0.2, 0.3, 0.5, 0.5);
        assert_eq!(p.events.len(), 2);
        assert!((p.duration() - 0.5).abs() < 1e-6);
        assert!((Pattern::explosion().duration() - 0.9).abs() < 1e-6);
        assert!(!supported(), "no haptics on the Mac");
        play(&Pattern::heartbeat());
    }
}
