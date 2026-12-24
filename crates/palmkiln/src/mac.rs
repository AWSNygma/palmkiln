//! Mac services through AppKit (linked by winit): accessibility settings and the clipboard.

use objc2::msg_send;
use objc2::rc::Retained;
use objc2::runtime::{AnyClass, AnyObject};

pub(crate) fn nsstring(s: &str) -> Retained<AnyObject> {
    let bytes = std::ffi::CString::new(s.replace('\0', "")).unwrap_or_default();
    unsafe { msg_send![AnyClass::get(c"NSString").expect("Foundation"), stringWithUTF8String: bytes.as_ptr()] }
}

pub(crate) fn to_string(s: *mut AnyObject) -> Option<String> {
    if s.is_null() {
        return None;
    }
    let p: *const std::ffi::c_char = unsafe { msg_send![s, UTF8String] };
    (!p.is_null()).then(|| unsafe { std::ffi::CStr::from_ptr(p) }.to_string_lossy().into_owned())
}

pub(crate) fn accessibility() -> crate::platform::Accessibility {
    let mut a = crate::platform::Accessibility::default();
    let Some(cls) = AnyClass::get(c"NSWorkspace") else { return a };
    objc2::rc::autoreleasepool(|_| unsafe {
        let ws: *mut AnyObject = msg_send![cls, sharedWorkspace];
        if ws.is_null() {
            return;
        }
        a.reduce_motion = msg_send![ws, accessibilityDisplayShouldReduceMotion];
        a.reduce_transparency = msg_send![ws, accessibilityDisplayShouldReduceTransparency];
        a.increase_contrast = msg_send![ws, accessibilityDisplayShouldIncreaseContrast];
        a.voiceover = msg_send![ws, isVoiceOverEnabled];
    });
    a
}

const PLAIN_TEXT: &str = "public.utf8-plain-text";

pub(crate) fn set_clipboard(text: &str) {
    let Some(cls) = AnyClass::get(c"NSPasteboard") else { return };
    objc2::rc::autoreleasepool(|_| unsafe {
        let pb: *mut AnyObject = msg_send![cls, generalPasteboard];
        if pb.is_null() {
            return;
        }
        let _: isize = msg_send![pb, clearContents];
        let _: bool = msg_send![pb, setString: &*nsstring(text), forType: &*nsstring(PLAIN_TEXT)];
    });
}

pub(crate) fn clipboard() -> Option<String> {
    let cls = AnyClass::get(c"NSPasteboard")?;
    objc2::rc::autoreleasepool(|_| unsafe {
        let pb: *mut AnyObject = msg_send![cls, generalPasteboard];
        if pb.is_null() {
            return None;
        }
        let s: *mut AnyObject = msg_send![pb, stringForType: &*nsstring(PLAIN_TEXT)];
        to_string(s)
    })
}
