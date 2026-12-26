//! Local notifications ("your colony needs you"): ask once, then schedule reminders by id
//! a number of seconds ahead. iOS shows them when the game isn't in front. On the Mac they
//! are only recorded and logged; `pending` lists what is scheduled on every platform, so a
//! test or an agent can check it.
//!
//! ```ignore
//! notify::request_permission();                       // at a sensible moment, not at launch
//! notify::schedule("colony", "Deadwall", "The walls are holding. Barely.", 6.0 * 3600.0);
//! notify::cancel("colony");                           // the player came back
//! ```

use std::sync::Mutex;

/// A scheduled notification, as recorded by `schedule`.
#[derive(Clone, Debug, PartialEq)]
pub struct Scheduled {
    pub id: String,
    pub title: String,
    pub body: String,
    /// Seconds from when it was scheduled.
    pub after: f64,
    /// `SystemTime` seconds since the Unix epoch when it fires.
    pub at: f64,
}

static PENDING: Mutex<Vec<Scheduled>> = Mutex::new(Vec::new());
/// 0 unknown, 1 granted, 2 denied.
static PERMISSION: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);

fn now() -> f64 {
    if crate::platform::repeatable().is_some() {
        return crate::platform::now_unix() as f64;
    }
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0.0, |d| d.as_secs_f64())
}

/// Ask the player to allow alerts, sounds and badges (iOS shows its prompt once; later
/// calls just refresh `permission`). The Mac grants at once.
pub fn request_permission() {
    #[cfg(target_os = "ios")]
    ios::request();
    #[cfg(not(target_os = "ios"))]
    PERMISSION.store(1, std::sync::atomic::Ordering::Relaxed);
}

/// `Some(true)` allowed, `Some(false)` refused, `None` not asked (or the answer hasn't
/// arrived yet).
pub fn permission() -> Option<bool> {
    match PERMISSION.load(std::sync::atomic::Ordering::Relaxed) {
        1 => Some(true),
        2 => Some(false),
        _ => None,
    }
}

/// Show `title` and `body` in `after_secs` seconds (at least 1), replacing any pending one
/// with the same id.
pub fn schedule(id: &str, title: &str, body: &str, after_secs: f64) {
    let after = after_secs.max(1.0);
    if let Ok(mut p) = PENDING.lock() {
        p.retain(|s| s.id != id);
        p.push(Scheduled { id: id.to_string(), title: title.to_string(), body: body.to_string(), after, at: now() + after });
    }
    #[cfg(target_os = "ios")]
    ios::schedule(id, title, body, after);
    #[cfg(not(target_os = "ios"))]
    crate::log::info(format!("[notify] \"{id}\" in {after:.0} s: {title}: {body}"));
}

pub fn cancel(id: &str) {
    if let Ok(mut p) = PENDING.lock() {
        p.retain(|s| s.id != id);
    }
    #[cfg(target_os = "ios")]
    ios::cancel(Some(id));
}

pub fn cancel_all() {
    if let Ok(mut p) = PENDING.lock() {
        p.clear();
    }
    #[cfg(target_os = "ios")]
    ios::cancel(None);
}

/// What this run has scheduled and not cancelled, without those whose time has passed.
pub fn pending() -> Vec<Scheduled> {
    let t = now();
    PENDING.lock().map(|p| p.iter().filter(|s| s.at > t).cloned().collect()).unwrap_or_default()
}

#[cfg(target_os = "ios")]
mod ios {
    use block2::RcBlock;
    use objc2::msg_send;
    use objc2::rc::Retained;
    use objc2::runtime::{AnyClass, AnyObject, Bool};
    use objc2_foundation::NSString;

    #[link(name = "UserNotifications", kind = "framework")]
    unsafe extern "C" {}

    fn center() -> Option<Retained<AnyObject>> {
        let cls = AnyClass::get(c"UNUserNotificationCenter")?;
        unsafe { msg_send![cls, currentNotificationCenter] }
    }

    pub(super) fn request() {
        let Some(c) = center() else { return };
        let done = RcBlock::new(|granted: Bool, _err: *mut AnyObject| {
            super::PERMISSION.store(if granted.as_bool() { 1 } else { 2 }, std::sync::atomic::Ordering::Relaxed);
        });
        // Alert, sound and badge.
        let _: () = unsafe { msg_send![&*c, requestAuthorizationWithOptions: 7usize, completionHandler: &*done] };
    }

    pub(super) fn schedule(id: &str, title: &str, body: &str, after: f64) {
        let (Some(c), Some(content_cls), Some(trig_cls), Some(req_cls), Some(sound_cls)) = (
            center(),
            AnyClass::get(c"UNMutableNotificationContent"),
            AnyClass::get(c"UNTimeIntervalNotificationTrigger"),
            AnyClass::get(c"UNNotificationRequest"),
            AnyClass::get(c"UNNotificationSound"),
        ) else {
            return;
        };
        objc2::rc::autoreleasepool(|_| unsafe {
            let content: Retained<AnyObject> = msg_send![content_cls, new];
            let _: () = msg_send![&*content, setTitle: &*NSString::from_str(title)];
            let _: () = msg_send![&*content, setBody: &*NSString::from_str(body)];
            let sound: *mut AnyObject = msg_send![sound_cls, defaultSound];
            let _: () = msg_send![&*content, setSound: sound];
            let trigger: *mut AnyObject = msg_send![trig_cls, triggerWithTimeInterval: after, repeats: false];
            let req: *mut AnyObject = msg_send![req_cls, requestWithIdentifier: &*NSString::from_str(id), content: &*content, trigger: trigger];
            let none: *const AnyObject = std::ptr::null();
            let _: () = msg_send![&*c, addNotificationRequest: req, withCompletionHandler: none];
        });
    }

    pub(super) fn cancel(id: Option<&str>) {
        let Some(c) = center() else { return };
        objc2::rc::autoreleasepool(|_| unsafe {
            match id {
                Some(id) => {
                    let arr: Retained<AnyObject> = msg_send![AnyClass::get(c"NSArray").expect("Foundation"), arrayWithObject: &*NSString::from_str(id)];
                    let _: () = msg_send![&*c, removePendingNotificationRequestsWithIdentifiers: &*arr];
                }
                None => {
                    let _: () = msg_send![&*c, removeAllPendingNotificationRequests];
                }
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn schedule_replace_cancel() {
        schedule("a", "Title", "Body", 3600.0);
        schedule("b", "B", "Later", 0.2);
        schedule("a", "Title 2", "Body 2", 7200.0);
        let p = pending();
        let a = p.iter().find(|s| s.id == "a").unwrap();
        assert_eq!((a.title.as_str(), a.after), ("Title 2", 7200.0), "the same id replaces");
        assert_eq!(p.iter().filter(|s| s.id == "a").count(), 1);
        assert_eq!(p.iter().find(|s| s.id == "b").unwrap().after, 1.0, "at least a second");
        cancel("a");
        assert!(pending().iter().all(|s| s.id != "a"));
        request_permission();
        assert_eq!(permission(), Some(true));
        cancel_all();
        assert!(pending().is_empty());
    }
}
