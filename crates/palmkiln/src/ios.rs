//! Native iOS host (UIKit via objc2). We own the platform layer instead of
//! using winit on iOS so we can:
//!  - adopt the UIScene lifecycle (mandatory for apps built with the iOS 26+ SDK),
//!  - drive frames from a CADisplayLink capped at 60 Hz (battery/thermals),
//!  - read raw multi-touch with exact safe-area insets,
//!  - hide the home indicator and defer edge gestures during play.
//!
//! Class names here must match `ios/Info.plist` (`PKSceneDelegate`).

use crate::core::{Core, Game, Insets};
use crate::gfx::Renderer;
use crate::input::V2;
use objc2::rc::Retained;
use objc2::runtime::{AnyClass, AnyObject, NSObjectProtocol};
use objc2::{class, define_class, msg_send, sel, ClassType, DefinedClass, MainThreadMarker, MainThreadOnly};
use objc2_foundation::{NSArray, NSDictionary, NSObject, NSPoint, NSRect, NSRunLoop, NSRunLoopCommonModes, NSSet, NSSize, NSString};
use objc2_quartz_core::{CADisplayLink, CAFrameRateRange, CAMetalLayer};
use objc2_ui_kit::{
    UIAccessibilityElement, UIApplication, UIApplicationDelegate, UIEvent, UIKeyInput, UITextInputTraits, UIInterfaceOrientationMask, UIRectEdge, UIResponder, UIScene,
    UISceneConnectionOptions, UISceneDelegate, UISceneSession, UITouch, UITouchPhase, UIView, UIViewController, UIWindow,
    UIWindowScene, UIWindowSceneDelegate,
};
use std::cell::RefCell;

thread_local! {
    static PENDING: RefCell<Option<Box<dyn Game>>> = const { RefCell::new(None) };
    /// Never dropped: `exit` (a capture, `quit`) destroys thread locals, and the renderer can't
    /// be taken down once wgpu's own are gone.
    static CORE: RefCell<Option<std::mem::ManuallyDrop<Core>>> = const { RefCell::new(None) };
    static WINDOW: RefCell<Option<Retained<UIWindow>>> = const { RefCell::new(None) };
    static LINK: RefCell<Option<Retained<CADisplayLink>>> = const { RefCell::new(None) };
    /// The screen's native points-to-pixels scale (before `platform::screen_scale`).
    static NATIVE_SCALE: std::cell::Cell<f64> = const { std::cell::Cell::new(0.0) };
    static VIEW: RefCell<Option<Retained<GameView>>> = const { RefCell::new(None) };
    static TEXT_INPUT: RefCell<Option<Retained<TextInput>>> = const { RefCell::new(None) };
    /// The on-screen keyboard's text input is first responder.
    static TYPING: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// VoiceOver elements for the last frame's targets: their names in order, the array
    /// handed to UIKit and the elements. Updated in place while the names stay the same,
    /// rebuilt when they change.
    static AX: RefCell<Option<AxCache>> = const { RefCell::new(None) };
    /// The view is new and the renderer still draws to the one before it.
    static NEW_LAYER: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// `PK_A11Y_LOG`, read once.
    static AX_LOG: std::cell::OnceCell<bool> = const { std::cell::OnceCell::new() };
}

struct AxCache {
    names: Vec<String>,
    array: Retained<NSArray<NSObject>>,
    elements: Vec<Retained<AxElement>>,
}

/// What a `PKAccessibilityElement` knows about its target.
pub(crate) struct AxIvars {
    name: RefCell<String>,
    adjustable: std::cell::Cell<bool>,
}

unsafe extern "C" {
    fn UIAccessibilityIsVoiceOverRunning() -> objc2::runtime::Bool;
    fn UIAccessibilityPostNotification(notification: u32, argument: *mut AnyObject);
    static UIAccessibilityLayoutChangedNotification: u32;
}

/// True on iPad (`UIUserInterfaceIdiomPad`).
fn is_pad() -> bool {
    let dev: *mut AnyObject = unsafe { msg_send![class!(UIDevice), currentDevice] };
    if dev.is_null() {
        return false;
    }
    let idiom: isize = unsafe { msg_send![dev, userInterfaceIdiom] };
    idiom == 1
}

fn with_core(f: impl FnOnce(&mut Core)) {
    CORE.with(|c| {
        if let Ok(mut c) = c.try_borrow_mut() {
            if let Some(core) = c.as_mut() {
                f(core);
            }
        }
    });
}

define_class!(
    #[unsafe(super(UIResponder, NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "PKAppDelegate"]
    struct AppDelegate;

    unsafe impl NSObjectProtocol for AppDelegate {}

    unsafe impl UIApplicationDelegate for AppDelegate {
        #[unsafe(method(application:didFinishLaunchingWithOptions:))]
        fn did_finish_launching(&self, _app: &UIApplication, _opts: Option<&NSDictionary>) -> bool {
            configure_audio_session();
            observe_audio_session();
            true
        }

        #[unsafe(method(applicationDidReceiveMemoryWarning:))]
        fn did_receive_memory_warning(&self, _app: &UIApplication) {
            crate::platform::simulate_memory_warning();
        }
    }
);

/// Set from an audio-session notification (any thread); the next frame restarts audio.
static AUDIO_RESTART: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

define_class!(
    // Not main-thread-only: AVAudioSession may post from any thread. It only sets a flag.
    #[unsafe(super(NSObject))]
    #[name = "PKAudioObserver"]
    struct AudioObserver;

    impl AudioObserver {
        /// Interruption ended (call, Siri, alarm) or the media services restarted.
        #[unsafe(method(audioNotice:))]
        fn audio_notice(&self, note: &AnyObject) {
            use objc2_avf_audio::{AVAudioSessionInterruptionNotification, AVAudioSessionInterruptionTypeKey};
            let name: Retained<NSString> = unsafe { msg_send![note, name] };
            let is_interruption = unsafe { AVAudioSessionInterruptionNotification }.is_some_and(|n| *n == *name);
            if is_interruption {
                let info: Option<Retained<NSDictionary>> = unsafe { msg_send![note, userInfo] };
                let ended = match (info, unsafe { AVAudioSessionInterruptionTypeKey }) {
                    (Some(info), Some(key)) => {
                        let v: Option<Retained<AnyObject>> = unsafe { msg_send![&*info, objectForKey: key] };
                        v.is_some_and(|v| {
                            let t: usize = unsafe { msg_send![&*v, unsignedIntegerValue] };
                            t == 0 // AVAudioSessionInterruptionTypeEnded
                        })
                    }
                    _ => false,
                };
                if !ended {
                    return;
                }
            }
            AUDIO_RESTART.store(true, std::sync::atomic::Ordering::Release);
        }
    }
);

/// Listen for audio interruptions ending and media-services resets, so sound comes back
/// after a phone call, Siri or an alarm.
fn observe_audio_session() {
    use objc2_avf_audio::{AVAudioSessionInterruptionNotification, AVAudioSessionMediaServicesWereResetNotification};
    use objc2_foundation::NSNotificationCenter;
    let obs: Retained<AudioObserver> = unsafe { msg_send![AudioObserver::class(), new] };
    let center = NSNotificationCenter::defaultCenter();
    for name in unsafe { [AVAudioSessionInterruptionNotification, AVAudioSessionMediaServicesWereResetNotification] }.into_iter().flatten() {
        unsafe { center.addObserver_selector_name_object(&obs, sel!(audioNotice:), Some(name), None) };
    }
    // The observer lives as long as the app.
    std::mem::forget(obs);
}

/// Called every frame on the main thread: restart audio after an interruption ended.
fn restart_audio_if_needed() {
    if AUDIO_RESTART.swap(false, std::sync::atomic::Ordering::Acquire) {
        configure_audio_session();
        with_core(|c| c.resume());
    }
}

define_class!(
    #[unsafe(super(UIResponder, NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "PKSceneDelegate"]
    struct SceneDelegate;

    unsafe impl NSObjectProtocol for SceneDelegate {}

    unsafe impl UISceneDelegate for SceneDelegate {
        #[unsafe(method(scene:willConnectToSession:options:))]
        fn will_connect(&self, scene: &UIScene, _session: &UISceneSession, _options: &UISceneConnectionOptions) {
            let mtm = self.mtm();
            // SAFETY: the app's only scene role is UIWindowSceneSessionRoleApplication.
            let scene: &UIWindowScene = unsafe { &*(scene as *const UIScene as *const UIWindowScene) };
            connect(scene, mtm);
        }

        #[unsafe(method(sceneDidBecomeActive:))]
        fn did_become_active(&self, _scene: &UIScene) {
            // Interruptions deactivate the session; activate it again before resuming audio.
            configure_audio_session();
            with_core(|c| c.resume());
            LINK.with(|l| {
                if let Some(l) = l.borrow().as_ref() {
                    l.setPaused(false);
                }
            });
        }

        #[unsafe(method(sceneWillResignActive:))]
        fn will_resign_active(&self, _scene: &UIScene) {
            LINK.with(|l| {
                if let Some(l) = l.borrow().as_ref() {
                    l.setPaused(true);
                }
            });
            with_core(|c| c.suspend());
        }

        #[unsafe(method(sceneDidEnterBackground:))]
        fn did_enter_background(&self, _scene: &UIScene) {
            with_core(|c| c.suspend());
        }
    }

    impl SceneDelegate {
        /// iOS took the scene away (to reclaim memory in the background, say) but may keep the
        /// app running and connect a new one later: let go of the old window. The game and
        /// its GPU resources stay.
        #[unsafe(method(sceneDidDisconnect:))]
        fn did_disconnect(&self, _scene: &UIScene) {
            with_core(|c| c.suspend());
            disconnect();
        }
    }

    unsafe impl UIWindowSceneDelegate for SceneDelegate {}
);

define_class!(
    #[unsafe(super(UIViewController, UIResponder, NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "PKGameViewController"]
    struct GameViewController;

    impl GameViewController {
        #[unsafe(method(prefersStatusBarHidden))]
        fn prefers_status_bar_hidden(&self) -> bool {
            true
        }

        #[unsafe(method(prefersHomeIndicatorAutoHidden))]
        fn prefers_home_indicator_hidden(&self) -> bool {
            true
        }

        #[unsafe(method(preferredScreenEdgesDeferringSystemGestures))]
        fn deferred_edges(&self) -> UIRectEdge {
            UIRectEdge::All
        }

        /// Landscape on iPhone. On iPad the window can be any shape (iPadOS 26+ windowing),
        /// so every orientation is allowed and the game lays out for whatever it gets.
        #[unsafe(method(supportedInterfaceOrientations))]
        fn orientations(&self) -> UIInterfaceOrientationMask {
            if is_pad() {
                UIInterfaceOrientationMask::All
            } else {
                UIInterfaceOrientationMask::Landscape
            }
        }
    }
);

define_class!(
    #[unsafe(super(UIView, UIResponder, NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "PKGameView"]
    struct GameView;

    impl GameView {
        #[unsafe(method(layerClass))]
        fn layer_class() -> &'static AnyClass {
            CAMetalLayer::class()
        }

        #[unsafe(method(layoutSubviews))]
        fn layout_subviews(&self) {
            let _: () = unsafe { msg_send![super(self), layoutSubviews] };
            self.sync_size();
        }

        #[unsafe(method(safeAreaInsetsDidChange))]
        fn safe_area_changed(&self) {
            let _: () = unsafe { msg_send![super(self), safeAreaInsetsDidChange] };
            self.sync_size();
        }

        #[unsafe(method(step:))]
        fn step(&self, link: &CADisplayLink) {
            restart_audio_if_needed();
            self.apply_screen_scale();
            // Step the game by the time between the frames' display times.
            let target = link.targetTimestamp();
            let mut changed = false;
            with_core(|c| {
                c.tick_display(target);
                changed = std::mem::take(&mut c.targets_changed);
            });
            if changed {
                // Same targets with new values or places (a slider moving, a list
                // scrolling): update the elements VoiceOver holds, so its cursor stays put
                // and nothing is announced. A different set of targets: rebuild and say so.
                let relaid = !self.update_ax_elements();
                if AX_LOG.with(|l| *l.get_or_init(|| crate::platform::engine_env("A11Y_LOG").is_some())) {
                    self.log_ax_elements();
                }
                if relaid && unsafe { UIAccessibilityIsVoiceOverRunning() }.as_bool() {
                    unsafe { UIAccessibilityPostNotification(UIAccessibilityLayoutChangedNotification, std::ptr::null_mut()) };
                }
            }
        }

        #[unsafe(method(touchesBegan:withEvent:))]
        fn touches_began(&self, touches: &NSSet<UITouch>, _e: Option<&UIEvent>) {
            self.forward(touches);
        }

        #[unsafe(method(touchesMoved:withEvent:))]
        fn touches_moved(&self, touches: &NSSet<UITouch>, _e: Option<&UIEvent>) {
            self.forward(touches);
        }

        #[unsafe(method(touchesEnded:withEvent:))]
        fn touches_ended(&self, touches: &NSSet<UITouch>, _e: Option<&UIEvent>) {
            self.forward(touches);
        }

        #[unsafe(method(touchesCancelled:withEvent:))]
        fn touches_cancelled(&self, touches: &NSSet<UITouch>, _e: Option<&UIEvent>) {
            self.forward(touches);
        }

        /// First responder, so a hardware keyboard's presses arrive (no on-screen keyboard:
        /// this view isn't a text input; `PKTextInput` is).
        #[unsafe(method(canBecomeFirstResponder))]
        fn can_become_first_responder(&self) -> bool {
            true
        }

        #[unsafe(method(pressesBegan:withEvent:))]
        fn presses_began(&self, presses: &NSSet<AnyObject>, e: Option<&AnyObject>) {
            if !presses_to_keyboard(presses, true) {
                let _: () = unsafe { msg_send![super(self), pressesBegan: presses, withEvent: e] };
            }
        }

        #[unsafe(method(pressesEnded:withEvent:))]
        fn presses_ended(&self, presses: &NSSet<AnyObject>, e: Option<&AnyObject>) {
            if !presses_to_keyboard(presses, false) {
                let _: () = unsafe { msg_send![super(self), pressesEnded: presses, withEvent: e] };
            }
        }

        #[unsafe(method(pressesCancelled:withEvent:))]
        fn presses_cancelled(&self, presses: &NSSet<AnyObject>, e: Option<&AnyObject>) {
            if !presses_to_keyboard(presses, false) {
                let _: () = unsafe { msg_send![super(self), pressesCancelled: presses, withEvent: e] };
            }
        }

        // VoiceOver: the view is a container of one element per named target.
        #[unsafe(method(isAccessibilityElement))]
        fn is_accessibility_element(&self) -> bool {
            false
        }

        #[unsafe(method_id(accessibilityElements))]
        fn accessibility_elements(&self) -> Option<Retained<NSArray<NSObject>>> {
            Some(self.ax_elements())
        }
    }
);

// The view the on-screen keyboard types into: hidden, first responder only while the
// game asks for text (`platform::set_text_input`). Typed text and Backspace and Enter go
// to `Core::keyboard`; other hardware keys travel on to the game view.
define_class!(
    #[unsafe(super(UIView, UIResponder, NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "PKTextInput"]
    struct TextInput;

    unsafe impl NSObjectProtocol for TextInput {}
    unsafe impl UITextInputTraits for TextInput {}

    unsafe impl UIKeyInput for TextInput {
        #[unsafe(method(hasText))]
        fn has_text(&self) -> bool {
            // Always true, so Backspace works on an empty field (the game owns the text).
            true
        }

        #[unsafe(method(insertText:))]
        fn insert_text(&self, text: &NSString) {
            let s = text.to_string();
            with_core(|c| {
                for ch in s.chars() {
                    if ch == '\n' || ch == '\r' {
                        c.keyboard.key(crate::input::KeyCode::Enter, true, false);
                        c.keyboard.key(crate::input::KeyCode::Enter, false, false);
                    } else if !ch.is_control() {
                        c.keyboard.text.push(ch);
                    }
                }
            });
        }

        #[unsafe(method(deleteBackward))]
        fn delete_backward(&self) {
            with_core(|c| {
                c.keyboard.key(crate::input::KeyCode::Backspace, true, false);
                c.keyboard.key(crate::input::KeyCode::Backspace, false, false);
            });
        }
    }

    impl TextInput {
        #[unsafe(method(canBecomeFirstResponder))]
        fn can_become_first_responder(&self) -> bool {
            true
        }

        // UITextInputTraits: names and chat, not prose.
        #[unsafe(method(autocorrectionType))]
        fn autocorrection_type(&self) -> isize {
            1 // UITextAutocorrectionTypeNo
        }

        #[unsafe(method(spellCheckingType))]
        fn spell_checking_type(&self) -> isize {
            1 // UITextSpellCheckingTypeNo
        }

        #[unsafe(method(returnKeyType))]
        fn return_key_type(&self) -> isize {
            9 // UIReturnKeyDone
        }
    }
);

// A VoiceOver element for one target; sliders adjust through it.
define_class!(
    #[unsafe(super(UIAccessibilityElement, UIResponder, NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "PKAccessibilityElement"]
    #[ivars = AxIvars]
    struct AxElement;

    impl AxElement {
        #[unsafe(method(accessibilityIncrement))]
        fn increment(&self) {
            crate::ui::queue_adjust(&self.ivars().name.borrow(), 1);
        }

        #[unsafe(method(accessibilityDecrement))]
        fn decrement(&self) {
            crate::ui::queue_adjust(&self.ivars().name.borrow(), -1);
        }

        /// A double-tap on a slider does nothing (the default taps its centre, which would
        /// set it to the middle); swipes up and down adjust it. Other roles are tapped.
        #[unsafe(method(accessibilityActivate))]
        fn activate(&self) -> bool {
            self.ivars().adjustable.get()
        }
    }
);

// The on-screen keyboard moved: keep `platform::keyboard_inset` current.
define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "PKKeyboardObserver"]
    struct KeyboardObserver;

    impl KeyboardObserver {
        #[unsafe(method(keyboardNotice:))]
        fn keyboard_notice(&self, note: &AnyObject) {
            let name: Retained<NSString> = unsafe { msg_send![note, name] };
            let hide = unsafe { objc2_ui_kit::UIKeyboardWillHideNotification } == &*name;
            let mut inset = 0.0;
            if !hide {
                let info: Option<Retained<NSDictionary>> = unsafe { msg_send![note, userInfo] };
                let value: Option<Retained<AnyObject>> = info.and_then(|i| unsafe { msg_send![&*i, objectForKey: objc2_ui_kit::UIKeyboardFrameEndUserInfoKey] });
                if let Some(v) = value {
                    let r: NSRect = unsafe { msg_send![&*v, CGRectValue] };
                    VIEW.with(|view| {
                        if let Some(view) = view.borrow().as_ref() {
                            let Some(window) = view.window() else { return };
                            let screen: Retained<AnyObject> = unsafe { msg_send![&*window, screen] };
                            let space: Retained<AnyObject> = unsafe { msg_send![&*screen, coordinateSpace] };
                            let local: NSRect = unsafe { msg_send![&**view, convertRect: r, fromCoordinateSpace: &*space] };
                            let h = view.bounds().size.height;
                            inset = ((h - local.origin.y).clamp(0.0, h) * view.contentScaleFactor()) as f32;
                        }
                    });
                }
            }
            crate::platform::set_keyboard_inset(inset);
        }
    }
);

/// Apple's HID usage code to a key.
fn hid_key(code: isize) -> Option<crate::input::KeyCode> {
    use crate::input::KeyCode as K;
    const LETTERS: [K; 26] = [K::A, K::B, K::C, K::D, K::E, K::F, K::G, K::H, K::I, K::J, K::K, K::L, K::M, K::N, K::O, K::P, K::Q, K::R, K::S, K::T, K::U, K::V, K::W, K::X, K::Y, K::Z];
    const DIGITS: [K; 10] = [K::Digit1, K::Digit2, K::Digit3, K::Digit4, K::Digit5, K::Digit6, K::Digit7, K::Digit8, K::Digit9, K::Digit0];
    const FKEYS: [K; 12] = [K::F1, K::F2, K::F3, K::F4, K::F5, K::F6, K::F7, K::F8, K::F9, K::F10, K::F11, K::F12];
    Some(match code {
        4..=29 => LETTERS[(code - 4) as usize],
        30..=39 => DIGITS[(code - 30) as usize],
        40 => K::Enter,
        41 => K::Escape,
        42 => K::Backspace,
        43 => K::Tab,
        44 => K::Space,
        45 => K::Minus,
        46 => K::Equal,
        47 => K::BracketLeft,
        48 => K::BracketRight,
        49 => K::Backslash,
        51 => K::Semicolon,
        52 => K::Quote,
        53 => K::Backquote,
        54 => K::Comma,
        55 => K::Period,
        56 => K::Slash,
        58..=69 => FKEYS[(code - 58) as usize],
        74 => K::Home,
        75 => K::PageUp,
        76 => K::Delete,
        77 => K::End,
        78 => K::PageDown,
        79 => K::Right,
        80 => K::Left,
        81 => K::Down,
        82 => K::Up,
        86 => K::NumpadSubtract,
        87 => K::NumpadAdd,
        88 => K::NumpadEnter,
        224 | 228 => K::Control,
        225 | 229 => K::Shift,
        226 | 230 => K::Alt,
        227 | 231 => K::Super,
        _ => return None,
    })
}

/// Hardware keyboard presses (iPad keyboards, the simulator) into `Core::keyboard` and the
/// older `Core::keys`. Returns whether every press was a key we know. While the on-screen
/// keyboard's text input is active, typed characters, Backspace and Enter come through it
/// instead, so they aren't counted twice.
fn presses_to_keyboard(presses: &NSSet<AnyObject>, down: bool) -> bool {
    let typing = TYPING.with(|t| t.get());
    let mut all = true;
    with_core(|c| {
        for press in presses.iter() {
            let key: Option<Retained<AnyObject>> = unsafe { msg_send![&*press, key] };
            let Some(key) = key else {
                all = false;
                continue;
            };
            let code: isize = unsafe { msg_send![&*key, keyCode] };
            let flags: isize = unsafe { msg_send![&*key, modifierFlags] };
            let m = &mut c.keyboard.mods;
            m.shift = flags & (1 << 17) != 0;
            m.ctrl = flags & (1 << 18) != 0;
            m.alt = flags & (1 << 19) != 0;
            m.cmd = flags & (1 << 20) != 0;
            let Some(k) = hid_key(code) else {
                all = false;
                continue;
            };
            use crate::input::KeyCode as K;
            if typing && matches!(k, K::Backspace | K::Enter | K::NumpadEnter) {
                continue;
            }
            c.keyboard.key(k, down, false);
            if down {
                if let Some(old) = crate::core::legacy_key(k).filter(|_| crate::platform::ios_legacy_keys()) {
                    c.keys.push(old);
                }
                if !typing && !m_cmd(flags) {
                    let chars: Option<Retained<NSString>> = unsafe { msg_send![&*key, characters] };
                    if let Some(chars) = chars {
                        c.keyboard.text.extend(chars.to_string().chars().filter(|ch| !ch.is_control()));
                    }
                }
            }
        }
    });
    all
}

fn m_cmd(flags: isize) -> bool {
    flags & (1 << 20) != 0 || flags & (1 << 18) != 0
}

impl GameView {
    /// One `PKAccessibilityElement` per target the last frame drew, in drawing order,
    /// cached until the targets change.
    fn ax_elements(&self) -> Retained<NSArray<NSObject>> {
        if let Some(a) = AX.with(|a| a.borrow().as_ref().map(|c| c.array.clone())) {
            return a;
        }
        let mtm = MainThreadMarker::from(self);
        let scale = self.contentScaleFactor();
        let mut elements: Vec<Retained<AxElement>> = Vec::new();
        let mut names = Vec::new();
        CORE.with(|c| {
            let Ok(c) = c.try_borrow() else { return };
            let Some(core) = c.as_ref() else { return };
            for t in core.targets() {
                let e = AxElement::alloc(mtm).set_ivars(AxIvars { name: RefCell::new(t.name.clone()), adjustable: std::cell::Cell::new(false) });
                let e: Retained<AxElement> = unsafe { msg_send![super(e), initWithAccessibilityContainer: self] };
                set_ax(&e, t, scale);
                elements.push(e);
                names.push(t.name.clone());
            }
        });
        let objs: Vec<Retained<NSObject>> = elements.iter().map(|e| Retained::into_super(Retained::into_super(Retained::into_super(e.clone())))).collect();
        let array = NSArray::from_retained_slice(&objs);
        AX.with(|a| *a.borrow_mut() = Some(AxCache { names, array: array.clone(), elements }));
        array
    }

    /// After the targets changed: update the cached elements in place when the names are
    /// the same, in the same order (true), else drop them to be rebuilt (false).
    fn update_ax_elements(&self) -> bool {
        let scale = self.contentScaleFactor();
        CORE.with(|c| {
            let Ok(c) = c.try_borrow() else { return false };
            let Some(core) = c.as_ref() else { return false };
            let targets = core.targets();
            AX.with(|a| {
                let mut a = a.borrow_mut();
                let same = a.as_ref().is_some_and(|cache| cache.names.len() == targets.len() && cache.names.iter().zip(targets).all(|(n, t)| *n == t.name));
                if !same {
                    // Nothing cached (nobody asked yet) counts as unchanged for VoiceOver
                    // only if there are still no targets.
                    let had = a.is_some();
                    *a = None;
                    return !had && targets.is_empty();
                }
                if let Some(cache) = a.as_ref() {
                    for (e, t) in cache.elements.iter().zip(targets) {
                        set_ax(e, t, scale);
                    }
                }
                true
            })
        })
    }

    /// `PK_A11Y_LOG=1`: build the VoiceOver elements now and log what VoiceOver would read
    /// (the simulator has no VoiceOver).
    fn log_ax_elements(&self) {
        let els = self.ax_elements();
        let mut line = format!("[a11y] {} elements:", els.count());
        for e in els.iter() {
            let label: Option<Retained<NSString>> = unsafe { msg_send![&*e, accessibilityLabel] };
            let value: Option<Retained<NSString>> = unsafe { msg_send![&*e, accessibilityValue] };
            let traits: u64 = unsafe { msg_send![&*e, accessibilityTraits] };
            // The container-space frame we set (screen frames are only filled in while an
            // accessibility client runs).
            let f: NSRect = unsafe { msg_send![&*e, accessibilityFrameInContainerSpace] };
            let value = value.map(|v| format!("={v}")).unwrap_or_default();
            let label = label.map(|l| l.to_string()).unwrap_or_default();
            line.push_str(&format!(" \"{label}\"{value} traits={traits} [{:.0},{:.0} {:.0}x{:.0}];", f.origin.x, f.origin.y, f.size.width, f.size.height));
        }
        crate::log::info(line);
    }

    /// Follow `platform::set_screen_scale`: a smaller content scale gives a smaller
    /// drawable, which Core Animation scales up to the screen.
    fn apply_screen_scale(&self) {
        let native = NATIVE_SCALE.with(|n| n.get());
        if native <= 0.0 {
            return;
        }
        let want = native * crate::platform::screen_scale() as f64;
        if (self.contentScaleFactor() - want).abs() > 1e-3 {
            self.setContentScaleFactor(want);
            self.layer().setContentsScale(want);
            self.sync_size();
        }
    }

    fn forward(&self, touches: &NSSet<UITouch>) {
        let scale = self.contentScaleFactor() as f32;
        with_core(|c| {
            for t in touches.iter() {
                let id = &*t as *const UITouch as u64;
                let p = t.locationInView(Some(self));
                let pos = V2::new(p.x as f32 * scale, p.y as f32 * scale);
                let phase = t.phase();
                if phase == UITouchPhase::Began {
                    c.gestures.touch_down(id, pos);
                } else if phase == UITouchPhase::Moved {
                    c.gestures.touch_move(id, pos);
                } else if phase == UITouchPhase::Ended {
                    c.gestures.touch_up(id, pos, false);
                } else if phase == UITouchPhase::Cancelled {
                    c.gestures.touch_up(id, pos, true);
                }
            }
        });
    }

    /// Create the renderer on first layout; resize on rotation; refresh safe area.
    fn sync_size(&self) {
        let scale = self.contentScaleFactor();
        let b = self.bounds();
        let w = (b.size.width * scale).round() as u32;
        let h = (b.size.height * scale).round() as u32;
        if w == 0 || h == 0 {
            return;
        }
        let i = self.safeAreaInsets();
        let s = scale as f32;
        let safe = Insets { left: i.left as f32 * s, top: i.top as f32 * s, right: i.right as f32 * s, bottom: i.bottom as f32 * s };
        let layer = self.layer();
        let layer_ptr = Retained::as_ptr(&layer) as *mut std::ffi::c_void;
        with_core(|c| {
            c.safe = safe;
            if c.ppp != s && c.ppp > 0.0 {
                // Touch slop is in pixels; keep it the same distance in points.
                c.gestures.slop *= s / c.ppp;
            }
            c.ppp = s;
            let surface = |inst: &wgpu::Instance| unsafe { inst.create_surface_unsafe(wgpu::SurfaceTargetUnsafe::CoreAnimationLayer(layer_ptr)).expect("metal layer surface") };
            match c.gfx.as_mut() {
                Some(g) if NEW_LAYER.with(|n| n.replace(false)) => g.replace_surface(surface, w, h),
                Some(g) => {
                    if g.size() != (w, h) {
                        g.resize(w, h);
                    }
                }
                None => {
                    c.gfx = Some(Renderer::new(surface, w, h));
                }
            }
        });
    }
}

/// Set an element's label, value, traits and frame from its target.
fn set_ax(e: &AxElement, t: &crate::sprite::Target, scale: f64) {
    use crate::sprite::Role;
    e.ivars().adjustable.set(t.role == Role::Adjustable);
    if *e.ivars().name.borrow() != t.name {
        *e.ivars().name.borrow_mut() = t.name.clone();
    }
    let label = NSString::from_str(t.label.as_deref().unwrap_or(&t.name));
    let mut traits: u64 = match t.role {
        Role::Adjustable => 1 << 12,
        Role::Text => 1 << 6,
        Role::Header => 1 << 16,
        Role::TextField => 0,
        _ => 1, // Button
    };
    if !t.enabled {
        traits |= 1 << 8; // NotEnabled
    }
    let [x, y, w, h] = t.rect.map(|v| v as f64 / scale);
    let frame = NSRect::new(NSPoint::new(x, y), NSSize::new(w, h));
    unsafe {
        let _: () = msg_send![e, setAccessibilityLabel: &*label];
        let value = t.value.as_deref().filter(|v| !v.is_empty()).map(NSString::from_str);
        let _: () = msg_send![e, setAccessibilityValue: value.as_deref()];
        let _: () = msg_send![e, setAccessibilityTraits: traits];
        let _: () = msg_send![e, setAccessibilityFrameInContainerSpace: frame];
    }
}

/// Drop the window, view and display link of a scene that has gone.
fn disconnect() {
    if let Some(l) = LINK.with(|l| l.borrow_mut().take()) {
        // Also releases the view, the link's target.
        l.invalidate();
    }
    TEXT_INPUT.with(|t| t.borrow_mut().take());
    TYPING.with(|t| t.set(false));
    AX.with(|a| a.borrow_mut().take());
    VIEW.with(|v| v.borrow_mut().take());
    WINDOW.with(|w| w.borrow_mut().take());
    crate::platform::set_keyboard_inset(0.0);
    with_core(|c| {
        // Touches and keys that were down never report going up.
        c.gestures.reset();
        c.keyboard.release_all();
    });
}

fn connect(scene: &UIWindowScene, mtm: MainThreadMarker) {
    disconnect();
    if is_pad() {
        // iPad windows can be resized freely; keep them big enough for the HUD and menus.
        let r: *mut AnyObject = unsafe { msg_send![scene, sizeRestrictions] };
        if !r.is_null() {
            let _: () = unsafe { msg_send![r, setMinimumSize: NSSize::new(700.0, 480.0)] };
        }
    }
    let window = UIWindow::initWithWindowScene(UIWindow::alloc(mtm), scene);
    let vc: Retained<GameViewController> = unsafe { msg_send![GameViewController::alloc(mtm), init] };
    let view: Retained<GameView> = unsafe { msg_send![GameView::alloc(mtm), initWithFrame: window.bounds()] };
    let native = scene.screen().scale();
    NATIVE_SCALE.with(|n| n.set(native));
    let scale = native * crate::platform::screen_scale() as f64;
    view.setContentScaleFactor(scale);
    view.setMultipleTouchEnabled(true);
    let layer = view.layer();
    layer.setContentsScale(scale);
    layer.setOpaque(true);
    vc.setView(Some(&view));
    window.setRootViewController(Some(&vc));
    window.makeKeyAndVisible();
    let text: Retained<TextInput> = unsafe { msg_send![TextInput::alloc(mtm), initWithFrame: NSRect::ZERO] };
    text.setHidden(true);
    view.addSubview(&text);
    view.becomeFirstResponder();
    TEXT_INPUT.with(|t| *t.borrow_mut() = Some(text));
    VIEW.with(|v| *v.borrow_mut() = Some(view.clone()));
    observe_keyboard();

    // The first scene starts the game; a later one shows the same game in its new window.
    match PENDING.with(|p| p.borrow_mut().take()) {
        Some(game) => CORE.with(|c| *c.borrow_mut() = Some(std::mem::ManuallyDrop::new(Core::new(game, scale as f32)))),
        None => {
            NEW_LAYER.with(|n| n.set(true));
            crate::log::info("[ios] scene connected again");
        }
    }

    // 60 Hz: halves GPU/CPU work on 120 Hz ProMotion phones; plenty for an RTS.
    let link = unsafe { CADisplayLink::displayLinkWithTarget_selector(&view, sel!(step:)) };
    link.setPreferredFrameRateRange(frame_rates(FPS.with(|f| f.get())));
    unsafe { link.addToRunLoop_forMode(&NSRunLoop::mainRunLoop(), NSRunLoopCommonModes) };
    LINK.with(|l| *l.borrow_mut() = Some(link));
    WINDOW.with(|w| *w.borrow_mut() = Some(window));
    let _ = vc;
}

thread_local! {
    static IMPACT: RefCell<Option<[Retained<objc2_ui_kit::UIImpactFeedbackGenerator>; 3]>> = const { RefCell::new(None) };
    static NOTIFY: RefCell<Option<Retained<objc2_ui_kit::UINotificationFeedbackGenerator>>> = const { RefCell::new(None) };
}

// initWithStyle is deprecated in favour of view-bound generators (iOS 17.5+) but
// still works and keeps our 16.0 deployment target.
#[allow(deprecated)]
pub(crate) fn haptic(h: crate::platform::Haptic) {
    use crate::platform::Haptic;
    use objc2_ui_kit::{UIImpactFeedbackGenerator, UIImpactFeedbackStyle, UINotificationFeedbackGenerator, UINotificationFeedbackType};
    let Some(mtm) = MainThreadMarker::new() else { return };
    match h {
        Haptic::Light | Haptic::Medium | Haptic::Heavy => IMPACT.with(|g| {
            let mut g = g.borrow_mut();
            let gens = g.get_or_insert_with(|| {
                [UIImpactFeedbackStyle::Light, UIImpactFeedbackStyle::Medium, UIImpactFeedbackStyle::Heavy]
                    .map(|s| UIImpactFeedbackGenerator::initWithStyle(UIImpactFeedbackGenerator::alloc(mtm), s))
            });
            let i = match h {
                Haptic::Light => 0,
                Haptic::Medium => 1,
                _ => 2,
            };
            gens[i].impactOccurred();
        }),
        _ => NOTIFY.with(|g| {
            let mut g = g.borrow_mut();
            let gen = g.get_or_insert_with(|| UINotificationFeedbackGenerator::new(mtm));
            let t = match h {
                Haptic::Success => UINotificationFeedbackType::Success,
                Haptic::Warning => UINotificationFeedbackType::Warning,
                _ => UINotificationFeedbackType::Error,
            };
            gen.notificationOccurred(t);
        }),
    }
}

thread_local! {
    /// What `set_preferred_fps` last asked for (60 until then), for links made later.
    static FPS: std::cell::Cell<u32> = const { std::cell::Cell::new(60) };
}

fn frame_rates(fps: u32) -> CAFrameRateRange {
    let f = fps.clamp(15, 120) as f32;
    CAFrameRateRange { minimum: (f * 0.5).max(15.0), maximum: f, preferred: f }
}

pub(crate) fn set_fps(fps: u32) {
    FPS.with(|f| f.set(fps));
    // Above 60 needs `CADisableMinimumFrameDurationOnPhone` in Info.plist on iPhone; the
    // display link never exceeds what the screen can do.
    LINK.with(|l| {
        if let Some(l) = l.borrow().as_ref() {
            l.setPreferredFrameRateRange(frame_rates(fps));
        }
    });
}

fn observe_keyboard() {
    use objc2_foundation::NSNotificationCenter;
    static ONCE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    if ONCE.swap(true, std::sync::atomic::Ordering::Relaxed) {
        return;
    }
    let Some(mtm) = MainThreadMarker::new() else { return };
    let obs: Retained<KeyboardObserver> = unsafe { msg_send![KeyboardObserver::alloc(mtm), init] };
    let center = NSNotificationCenter::defaultCenter();
    for name in unsafe { [objc2_ui_kit::UIKeyboardWillChangeFrameNotification, objc2_ui_kit::UIKeyboardWillHideNotification] } {
        unsafe { center.addObserver_selector_name_object(&obs, sel!(keyboardNotice:), Some(name), None) };
    }
    std::mem::forget(obs);
}

/// Show or hide the on-screen keyboard (main thread).
pub(crate) fn set_text_input(on: bool) {
    if MainThreadMarker::new().is_none() {
        return;
    }
    TYPING.with(|t| t.set(on));
    TEXT_INPUT.with(|t| {
        let Some(t) = t.borrow().clone() else { return };
        if on {
            t.becomeFirstResponder();
        } else {
            t.resignFirstResponder();
            VIEW.with(|v| {
                if let Some(v) = v.borrow().as_ref() {
                    v.becomeFirstResponder();
                }
            });
        }
    });
}

unsafe extern "C" {
    fn UIAccessibilityIsReduceMotionEnabled() -> objc2::runtime::Bool;
    fn UIAccessibilityIsReduceTransparencyEnabled() -> objc2::runtime::Bool;
    fn UIAccessibilityDarkerSystemColorsEnabled() -> objc2::runtime::Bool;
    fn UIAccessibilityIsBoldTextEnabled() -> objc2::runtime::Bool;
}

pub(crate) fn accessibility() -> crate::platform::Accessibility {
    let mut a = crate::platform::Accessibility {
        reduce_motion: unsafe { UIAccessibilityIsReduceMotionEnabled() }.as_bool(),
        reduce_transparency: unsafe { UIAccessibilityIsReduceTransparencyEnabled() }.as_bool(),
        increase_contrast: unsafe { UIAccessibilityDarkerSystemColorsEnabled() }.as_bool(),
        bold_text: unsafe { UIAccessibilityIsBoldTextEnabled() }.as_bool(),
        voiceover: unsafe { UIAccessibilityIsVoiceOverRunning() }.as_bool(),
        text_scale: 1.0,
    };
    if let Some(mtm) = MainThreadMarker::new() {
        let app = UIApplication::sharedApplication(mtm);
        let cat: Option<Retained<NSString>> = unsafe { msg_send![&*app, preferredContentSizeCategory] };
        // The body text sizes Apple uses for each category, over the default (17 pt).
        a.text_scale = match cat.map(|c| c.to_string()).unwrap_or_default().trim_start_matches("UICTContentSizeCategory") {
            "XS" => 14.0,
            "S" => 15.0,
            "M" => 16.0,
            "XL" => 19.0,
            "XXL" => 21.0,
            "XXXL" => 23.0,
            "AccessibilityM" => 28.0,
            "AccessibilityL" => 33.0,
            "AccessibilityXL" => 40.0,
            "AccessibilityXXL" => 47.0,
            "AccessibilityXXXL" => 53.0,
            _ => 17.0,
        } / 17.0;
    }
    a
}

fn general_pasteboard() -> Option<Retained<AnyObject>> {
    let cls = AnyClass::get(c"UIPasteboard")?;
    unsafe { msg_send![cls, generalPasteboard] }
}

pub(crate) fn set_clipboard(text: &str) {
    if let Some(pb) = general_pasteboard() {
        let _: () = unsafe { msg_send![&*pb, setString: &*NSString::from_str(text)] };
    }
}

pub(crate) fn clipboard() -> Option<String> {
    let pb = general_pasteboard()?;
    let s: Option<Retained<NSString>> = unsafe { msg_send![&*pb, string] };
    s.map(|s| s.to_string())
}

/// `UIActivityViewController` with the text and image, from the game's view controller (a
/// popover from the bottom centre on iPad).
pub(crate) fn share(text: &str, png: Option<&[u8]>) {
    let Some(mtm) = MainThreadMarker::new() else { return };
    let (Some(avc_cls), Some(arr_cls)) = (AnyClass::get(c"UIActivityViewController"), AnyClass::get(c"NSMutableArray")) else { return };
    objc2::rc::autoreleasepool(|_| unsafe {
        let items: Retained<AnyObject> = msg_send![arr_cls, array];
        if !text.is_empty() {
            let _: () = msg_send![&*items, addObject: &*NSString::from_str(text)];
        }
        if let (Some(png), Some(data_cls), Some(img_cls)) = (png, AnyClass::get(c"NSData"), AnyClass::get(c"UIImage")) {
            let data: Retained<AnyObject> = msg_send![data_cls, dataWithBytes: png.as_ptr() as *const std::ffi::c_void, length: png.len()];
            let img: Option<Retained<AnyObject>> = msg_send![img_cls, imageWithData: &*data];
            if let Some(img) = img {
                let _: () = msg_send![&*items, addObject: &*img];
            }
        }
        let none: *const AnyObject = std::ptr::null();
        let alloc: objc2::rc::Allocated<AnyObject> = msg_send![avc_cls, alloc];
        let avc: Option<Retained<AnyObject>> = msg_send![alloc, initWithActivityItems: &*items, applicationActivities: none];
        let Some(avc) = avc else { return };
        WINDOW.with(|w| {
            let w = w.borrow();
            let Some(w) = w.as_ref() else { return };
            let Some(root) = w.rootViewController() else { return };
            let pop: *mut AnyObject = msg_send![&*avc, popoverPresentationController];
            if !pop.is_null() {
                let view = root.view();
                if let Some(view) = view {
                    let b = view.bounds();
                    let _: () = msg_send![pop, setSourceView: &*view];
                    let r = NSRect::new(NSPoint::new(b.size.width * 0.5, b.size.height - 1.0), NSSize::new(1.0, 1.0));
                    let _: () = msg_send![pop, setSourceRect: r];
                }
            }
            let _: () = msg_send![&*root, presentViewController: &*avc, animated: true, completion: none];
        });
        let _ = mtm;
    });
}

/// `NSLocale.preferredLanguages`.
pub(crate) fn preferred_languages() -> Vec<String> {
    let langs: Option<Retained<NSArray<NSString>>> = unsafe { msg_send![class!(NSLocale), preferredLanguages] };
    langs.map(|l| l.iter().map(|s| s.to_string()).collect()).unwrap_or_default()
}

/// Keep the screen from dimming and locking (main thread).
pub(crate) fn set_keep_awake(on: bool) {
    let Some(mtm) = MainThreadMarker::new() else { return };
    let app = UIApplication::sharedApplication(mtm);
    let _: () = unsafe { msg_send![&*app, setIdleTimerDisabled: on] };
}

#[link(name = "StoreKit", kind = "framework")]
unsafe extern "C" {}
#[link(name = "GameController", kind = "framework")]
unsafe extern "C" {}
#[link(name = "CoreMotion", kind = "framework")]
unsafe extern "C" {}

thread_local! {
    static MOTION: RefCell<Option<Retained<AnyObject>>> = const { RefCell::new(None) };
}

/// `CMAcceleration` and `CMRotationRate`.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
struct Xyz {
    x: f64,
    y: f64,
    z: f64,
}

unsafe impl objc2::Encode for Xyz {
    const ENCODING: objc2::Encoding = objc2::Encoding::Struct("?", &[f64::ENCODING, f64::ENCODING, f64::ENCODING]);
}

/// Start or stop Core Motion's device-motion updates (read each frame by `poll_motion`).
pub(crate) fn set_motion(on: bool) {
    if MainThreadMarker::new().is_none() {
        return;
    }
    MOTION.with(|m| {
        let mut m = m.borrow_mut();
        if on && m.is_none() {
            let Some(cls) = AnyClass::get(c"CMMotionManager") else { return };
            let mgr: Retained<AnyObject> = unsafe { msg_send![cls, new] };
            let available: bool = unsafe { msg_send![&*mgr, isDeviceMotionAvailable] };
            if !available {
                crate::log::info("[motion] no device motion here (the simulator has none)");
                return;
            }
            unsafe {
                let _: () = msg_send![&*mgr, setDeviceMotionUpdateInterval: 1.0f64 / 60.0];
                let _: () = msg_send![&*mgr, startDeviceMotionUpdates];
            }
            *m = Some(mgr);
        } else if !on {
            if let Some(mgr) = m.take() {
                let _: () = unsafe { msg_send![&*mgr, stopDeviceMotionUpdates] };
            }
            crate::motion::set_latest(None);
        }
    });
}

/// Copy the latest device-motion sample (main thread, before each frame).
pub(crate) fn poll_motion() {
    MOTION.with(|m| {
        let m = m.borrow();
        let Some(mgr) = m.as_ref() else { return };
        let dm: Option<Retained<AnyObject>> = unsafe { msg_send![&**mgr, deviceMotion] };
        let Some(dm) = dm else { return };
        let (g, ua, rr): (Xyz, Xyz, Xyz) = unsafe { (msg_send![&*dm, gravity], msg_send![&*dm, userAcceleration], msg_send![&*dm, rotationRate]) };
        let att: Retained<AnyObject> = unsafe { msg_send![&*dm, attitude] };
        let (roll, pitch, yaw): (f64, f64, f64) = unsafe { (msg_send![&*att, roll], msg_send![&*att, pitch], msg_send![&*att, yaw]) };
        let orientation = WINDOW.with(|w| {
            w.borrow().as_ref().map_or(1, |w| {
                let scene: *mut AnyObject = unsafe { msg_send![&**w, windowScene] };
                if scene.is_null() {
                    1
                } else {
                    let o: isize = unsafe { msg_send![scene, interfaceOrientation] };
                    o as i64
                }
            })
        });
        let v = |a: Xyz| [a.x as f32, a.y as f32, a.z as f32];
        let gravity = v(g);
        crate::motion::set_latest(Some(crate::motion::Motion {
            gravity,
            user_accel: v(ua),
            rotation_rate: v(rr),
            attitude: [roll as f32, pitch as f32, yaw as f32],
            tilt: crate::motion::screen_tilt(gravity, orientation),
        }));
    });
}

/// Ask StoreKit to show the rating prompt in the game's window scene (iOS decides whether
/// it appears: at most three times a year per app, never in TestFlight builds).
pub(crate) fn request_review() {
    if MainThreadMarker::new().is_none() {
        return;
    }
    let Some(cls) = AnyClass::get(c"SKStoreReviewController") else { return };
    WINDOW.with(|w| {
        if let Some(w) = w.borrow().as_ref() {
            let scene: *mut AnyObject = unsafe { msg_send![&**w, windowScene] };
            if !scene.is_null() {
                let _: () = unsafe { msg_send![cls, requestReviewInScene: scene] };
            }
        }
    });
}

/// Phone or pad (main thread only; `None` elsewhere).
pub(crate) fn device_kind() -> Option<&'static str> {
    MainThreadMarker::new()?;
    let dev: Retained<AnyObject> = unsafe { msg_send![class!(UIDevice), currentDevice] };
    let idiom: isize = unsafe { msg_send![&*dev, userInterfaceIdiom] };
    Some(match idiom {
        1 => "IPAD",
        5 => "MAC",
        _ => "IPHONE",
    })
}

pub(crate) fn power_constrained() -> bool {
    use objc2_foundation::{NSProcessInfo, NSProcessInfoThermalState};
    let p = NSProcessInfo::processInfo();
    let t = p.thermalState();
    p.isLowPowerModeEnabled() || t == NSProcessInfoThermalState::Serious || t == NSProcessInfoThermalState::Critical
}

pub(crate) fn open_url(url: &str) {
    let Some(mtm) = MainThreadMarker::new() else { return };
    if let Some(u) = objc2_foundation::NSURL::URLWithString(&NSString::from_str(url)) {
        let app = UIApplication::sharedApplication(mtm);
        let opts: Retained<NSDictionary<NSString, AnyObject>> = NSDictionary::new();
        let none: *const AnyObject = std::ptr::null();
        let _: () = unsafe { msg_send![&*app, openURL: &*u, options: &*opts, completionHandler: none] };
    }
}

/// Ambient: mixes with the user's music/podcasts and respects the silent switch,
/// which is what players expect from a casual game.
fn configure_audio_session() {
    use objc2_avf_audio::{AVAudioSession, AVAudioSessionCategoryAmbient};
    unsafe {
        let s = AVAudioSession::sharedInstance();
        if let Some(cat) = AVAudioSessionCategoryAmbient {
            let _ = s.setCategory_error(cat);
        }
        let _ = s.setActive_error(true);
    }
}

/// Hand control to UIKit. Never returns.
pub fn run<G: Game>(_title: &str, game: G) {
    let mtm = MainThreadMarker::new().expect("must run on the main thread");
    PENDING.with(|p| *p.borrow_mut() = Some(Box::new(game)));
    // Register classes before UIKit looks them up by name from Info.plist.
    let _ = (AppDelegate::class(), SceneDelegate::class(), GameViewController::class(), GameView::class());
    let delegate = NSString::from_str("PKAppDelegate");
    let _: Option<&AnyObject> = None;
    UIApplication::main(None, Some(&delegate), mtm);
}

// ------------------------------------------------------------------ iCloud

/// Set when another device changes the key-value store, the iCloud account changes, or the
/// document query sees an update (any thread); read by `ICloud::take_changed`.
static CLOUD_CHANGED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);

define_class!(
    // Not main-thread-only: iCloud notifications may arrive on any thread. It only sets a flag.
    #[unsafe(super(NSObject))]
    #[name = "PKCloudObserver"]
    struct CloudObserver;

    impl CloudObserver {
        #[unsafe(method(cloudNotice:))]
        fn cloud_notice(&self, _note: &AnyObject) {
            CLOUD_CHANGED.store(true, std::sync::atomic::Ordering::Release);
        }
    }
);

thread_local! {
    /// Keeps the iCloud folder's metadata current while the app runs, so files saved on
    /// another device show up here and can be downloaded.
    static DOC_QUERY: RefCell<Option<Retained<objc2_foundation::NSMetadataQuery>>> = const { RefCell::new(None) };
}

/// iCloud key-value store plus the app's iCloud container (`Documents/`).
pub(crate) struct ICloud;

impl ICloud {
    /// Call on the main thread: registers for change notifications and starts the
    /// document query.
    pub(crate) fn new() -> ICloud {
        use objc2_foundation::{
            NSArray, NSMetadataQuery, NSMetadataQueryDidUpdateNotification, NSMetadataQueryUbiquitousDocumentsScope, NSNotificationCenter,
            NSPredicate, NSUbiquitousKeyValueStore, NSUbiquitousKeyValueStoreDidChangeExternallyNotification, NSUbiquityIdentityDidChangeNotification,
        };
        let obs: Retained<CloudObserver> = unsafe { msg_send![CloudObserver::class(), new] };
        let center = NSNotificationCenter::defaultCenter();
        let store = NSUbiquitousKeyValueStore::defaultStore();
        unsafe {
            center.addObserver_selector_name_object(&obs, sel!(cloudNotice:), Some(NSUbiquitousKeyValueStoreDidChangeExternallyNotification), Some(&store));
            center.addObserver_selector_name_object(&obs, sel!(cloudNotice:), Some(NSUbiquityIdentityDidChangeNotification), None);
            center.addObserver_selector_name_object(&obs, sel!(cloudNotice:), Some(NSMetadataQueryDidUpdateNotification), None);
        }
        std::mem::forget(obs);
        let _ = store.synchronize();
        if MainThreadMarker::new().is_some() {
            let q = NSMetadataQuery::new();
            let scope: &AnyObject = unsafe { NSMetadataQueryUbiquitousDocumentsScope }.as_ref();
            unsafe { q.setSearchScopes(&NSArray::from_slice(&[scope])) };
            q.setPredicate(Some(&NSPredicate::predicateWithValue(true)));
            q.setNotificationBatchingInterval(1.0);
            let _ = q.startQuery();
            DOC_QUERY.with(|d| *d.borrow_mut() = Some(q));
        }
        ICloud
    }

    fn url(docs: &std::path::Path, name: &str) -> Retained<objc2_foundation::NSURL> {
        objc2_foundation::NSURL::fileURLWithPath(&NSString::from_str(&docs.join(name).to_string_lossy()))
    }
}

impl crate::cloud::Backend for ICloud {
    fn available(&self) -> bool {
        objc2_foundation::NSFileManager::defaultManager().ubiquityIdentityToken().is_some()
    }

    fn get(&self, key: &str) -> Option<String> {
        objc2_foundation::NSUbiquitousKeyValueStore::defaultStore().stringForKey(&NSString::from_str(key)).map(|s| s.to_string())
    }

    fn keys(&self) -> Vec<String> {
        let dict = objc2_foundation::NSUbiquitousKeyValueStore::defaultStore().dictionaryRepresentation();
        let keys: Retained<objc2_foundation::NSArray<NSString>> = unsafe { msg_send![&*dict, allKeys] };
        keys.to_vec().iter().map(|k| k.to_string()).collect()
    }

    fn set(&self, key: &str, value: Option<&str>) {
        let store = objc2_foundation::NSUbiquitousKeyValueStore::defaultStore();
        let k = NSString::from_str(key);
        match value {
            Some(v) => store.setString_forKey(Some(&NSString::from_str(v)), &k),
            None => store.removeObjectForKey(&k),
        }
    }

    fn sync(&self) {
        let _ = objc2_foundation::NSUbiquitousKeyValueStore::defaultStore().synchronize();
    }

    fn resolve_docs(&self) -> Option<std::path::PathBuf> {
        // Can take a while the first time; only the cloud thread calls it.
        let url = objc2_foundation::NSFileManager::defaultManager().URLForUbiquityContainerIdentifier(None)?;
        let docs = std::path::PathBuf::from(url.path()?.to_string()).join("Documents");
        std::fs::create_dir_all(&docs).ok()?;
        Some(docs)
    }

    fn put(&self, docs: &std::path::Path, name: &str, bytes: &[u8]) -> std::io::Result<()> {
        // Write the file in the sandbox, then hand it to iCloud, which moves it into the container.
        let out = crate::platform::data_dir().join("cloud-out");
        std::fs::create_dir_all(&out)?;
        let src = out.join(name);
        crate::platform::write_atomic(&src, bytes)?;
        let fm = objc2_foundation::NSFileManager::defaultManager();
        let dest = Self::url(docs, name);
        // Replace the copy in iCloud in one step: removing it first left nothing there if the
        // new one then couldn't be moved in (iCloud full, signed out, or the app ended).
        if docs.join(name).exists() {
            return crate::cloud::replace_coordinated(&src, &docs.join(name)).inspect_err(|_| {
                let _ = std::fs::remove_file(&src);
            });
        }
        let src_url = objc2_foundation::NSURL::fileURLWithPath(&NSString::from_str(&src.to_string_lossy()));
        fm.setUbiquitous_itemAtURL_destinationURL_error(true, &src_url, &dest).map_err(|e| {
            let _ = std::fs::remove_file(&src);
            std::io::Error::other(e.localizedDescription().to_string())
        })
    }

    fn fetch(&self, docs: &std::path::Path, name: &str) -> crate::cloud::Fetch {
        use crate::cloud::Fetch;
        use objc2_foundation::{NSURLUbiquitousItemDownloadingStatusCurrent, NSURLUbiquitousItemDownloadingStatusDownloaded, NSURLUbiquitousItemDownloadingStatusKey};
        let url = Self::url(docs, name);
        let mut status: Option<Retained<AnyObject>> = None;
        let known = unsafe { url.getResourceValue_forKey_error(&mut status, NSURLUbiquitousItemDownloadingStatusKey) }.is_ok();
        let local = status.and_then(|s| s.downcast::<NSString>().ok()).is_some_and(|s| {
            let (cur, down) = unsafe { (NSURLUbiquitousItemDownloadingStatusCurrent, NSURLUbiquitousItemDownloadingStatusDownloaded) };
            *s == *cur || *s == *down
        });
        if known && local {
            if let Ok(b) = std::fs::read(docs.join(name)) {
                return Fetch::Ready(b);
            }
        }
        let _ = objc2_foundation::NSFileManager::defaultManager().startDownloadingUbiquitousItemAtURL_error(&url);
        Fetch::Pending
    }

    fn remove(&self, docs: &std::path::Path, name: &str) {
        let _ = objc2_foundation::NSFileManager::defaultManager().removeItemAtURL_error(&Self::url(docs, name));
    }

    fn take_changed(&self) -> bool {
        CLOUD_CHANGED.swap(false, std::sync::atomic::Ordering::AcqRel)
    }
}

// ------------------------------------------------------------------ background time

/// The background task held while iCloud uploads finish after the app leaves the screen (0: none).
static BG_TASK: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// Ask iOS for a little time in the background (main thread). Ended by `end_background`, or
/// when iOS's time runs out.
pub(crate) fn begin_background() {
    let Some(mtm) = MainThreadMarker::new() else { return };
    let app = UIApplication::sharedApplication(mtm);
    let name = NSString::from_str("Save to iCloud");
    let handler = block2::RcBlock::new(end_background);
    let id: usize = unsafe { msg_send![&*app, beginBackgroundTaskWithName: &*name, expirationHandler: &*handler] };
    let old = BG_TASK.swap(id, std::sync::atomic::Ordering::AcqRel);
    if old != 0 {
        let _: () = unsafe { msg_send![&*app, endBackgroundTask: old] };
    }
}

/// Give the background time back (any thread).
pub(crate) fn end_background() {
    let id = BG_TASK.swap(0, std::sync::atomic::Ordering::AcqRel);
    if id != 0 {
        let app: *mut AnyObject = unsafe { msg_send![class!(UIApplication), sharedApplication] };
        let _: () = unsafe { msg_send![app, endBackgroundTask: id] };
    }
}

// ------------------------------------------------------------------ Game Center

#[link(name = "GameKit", kind = "framework")]
unsafe extern "C" {}

static GC_AUTHED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
/// Set when the player signs in, so the game can send everything earned so far.
static GC_NEW_AUTH: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

fn local_player() -> Option<Retained<AnyObject>> {
    let cls = AnyClass::get(c"GKLocalPlayer")?;
    unsafe { msg_send![cls, localPlayer] }
}

/// Sign in to Game Center (main thread, once). iOS shows its sign-in sheet if needed.
pub(crate) fn gc_authenticate() {
    if MainThreadMarker::new().is_none() {
        return;
    }
    let Some(player) = local_player() else { return };
    let handler = block2::RcBlock::new(|vc: *mut AnyObject, _err: *mut AnyObject| {
        if !vc.is_null() {
            // Present Apple's sign-in view over the game.
            WINDOW.with(|w| {
                if let Some(w) = w.borrow().as_ref() {
                    if let Some(root) = w.rootViewController() {
                        let none: *const AnyObject = std::ptr::null();
                        let _: () = unsafe { msg_send![&*root, presentViewController: vc, animated: true, completion: none] };
                    }
                }
            });
            return;
        }
        let authed = local_player().is_some_and(|p| unsafe { msg_send![&*p, isAuthenticated] });
        let was = GC_AUTHED.swap(authed, std::sync::atomic::Ordering::AcqRel);
        if authed && !was {
            GC_NEW_AUTH.store(true, std::sync::atomic::Ordering::Release);
        }
    });
    let _: () = unsafe { msg_send![&*player, setAuthenticateHandler: &*handler] };
}

pub(crate) fn gc_authenticated() -> bool {
    GC_AUTHED.load(std::sync::atomic::Ordering::Acquire)
}

pub(crate) fn gc_take_new_auth() -> bool {
    GC_NEW_AUTH.swap(false, std::sync::atomic::Ordering::AcqRel)
}

/// Mark achievements complete (Game Center ignores ones already earned).
pub(crate) fn gc_report(ids: &[&str]) {
    if !gc_authenticated() || ids.is_empty() {
        return;
    }
    let Some(cls) = AnyClass::get(c"GKAchievement") else { return };
    let list: Vec<Retained<AnyObject>> = ids
        .iter()
        .filter_map(|id| {
            let a: objc2::rc::Allocated<AnyObject> = unsafe { msg_send![cls, alloc] };
            let a: Option<Retained<AnyObject>> = unsafe { msg_send![a, initWithIdentifier: &*NSString::from_str(id)] };
            let a = a?;
            let _: () = unsafe { msg_send![&*a, setPercentComplete: 100.0f64] };
            // The game shows its own unlock banner.
            let _: () = unsafe { msg_send![&*a, setShowsCompletionBanner: false] };
            Some(a)
        })
        .collect();
    let arr = objc2_foundation::NSArray::from_retained_slice(&list);
    let done = block2::RcBlock::new(|err: *mut AnyObject| {
        if !err.is_null() {
            eprintln!("[gamecenter] achievement report failed");
        }
    });
    let _: () = unsafe { msg_send![cls, reportAchievements: &*arr, withCompletionHandler: &*done] };
}

/// Submit a score to a leaderboard (Game Center keeps the best).
pub(crate) fn gc_submit(board: &str, score: i64) {
    if !gc_authenticated() {
        return;
    }
    let (Some(cls), Some(player)) = (AnyClass::get(c"GKLeaderboard"), local_player()) else { return };
    let ids = objc2_foundation::NSArray::from_retained_slice(&[NSString::from_str(board)]);
    let done = block2::RcBlock::new(|err: *mut AnyObject| {
        if !err.is_null() {
            eprintln!("[gamecenter] score submit failed");
        }
    });
    let _: () = unsafe { msg_send![cls, submitScore: score as isize, context: 0usize, player: &*player, leaderboardIDs: &*ids, completionHandler: &*done] };
}

/// Open the Game Center dashboard (achievements and leaderboards).
pub(crate) fn gc_show() {
    if MainThreadMarker::new().is_none() || !gc_authenticated() {
        return;
    }
    let Some(cls) = AnyClass::get(c"GKAccessPoint") else { return };
    let ap: Option<Retained<AnyObject>> = unsafe { msg_send![cls, shared] };
    let Some(ap) = ap else { return };
    let done = block2::RcBlock::new(|| {});
    let _: () = unsafe { msg_send![&*ap, triggerAccessPointWithHandler: &*done] };
}

// ------------------------------------------------------------------ MetricKit diagnostics

#[link(name = "MetricKit", kind = "framework")]
unsafe extern "C" {}

define_class!(
    // MetricKit calls from its own queue; the handler only writes files.
    #[unsafe(super(NSObject))]
    #[name = "PKMetricsSubscriber"]
    struct MetricsSubscriber;

    impl MetricsSubscriber {
        /// Crash, hang, CPU and disk-write reports (iOS 14+), delivered at the next launch.
        #[unsafe(method(didReceiveDiagnosticPayloads:))]
        fn diagnostics(&self, payloads: &NSArray<NSObject>) {
            save_payloads(payloads, "diagnostic");
        }

        /// Daily performance summaries (launch time, hitches, memory, battery).
        #[unsafe(method(didReceiveMetricPayloads:))]
        fn metrics(&self, payloads: &NSArray<NSObject>) {
            save_payloads(payloads, "metrics");
        }
    }
);

fn save_payloads(payloads: &NSArray<NSObject>, kind: &str) {
    let dir = crate::platform::diagnostics_dir();
    let _ = std::fs::create_dir_all(&dir);
    let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
    for (i, p) in payloads.iter().enumerate() {
        let data: Option<Retained<AnyObject>> = unsafe { msg_send![&*p, JSONRepresentation] };
        let Some(data) = data else { continue };
        let n: usize = unsafe { msg_send![&*data, length] };
        let ptr: *const std::ffi::c_void = unsafe { msg_send![&*data, bytes] };
        if ptr.is_null() || n == 0 {
            continue;
        }
        let bytes = unsafe { std::slice::from_raw_parts(ptr as *const u8, n) };
        let path = dir.join(format!("{stamp}-{kind}-{i}.json"));
        if crate::platform::write_atomic(&path, bytes).is_ok() {
            crate::log::info(format!("[diagnostics] saved {}", path.display()));
        }
    }
}

/// Subscribe to MetricKit (once).
pub(crate) fn start_diagnostics() {
    static STARTED: std::sync::Once = std::sync::Once::new();
    STARTED.call_once(|| {
        let Some(mgr_cls) = AnyClass::get(c"MXMetricManager") else { return };
        // `addSubscriber:` wants an object conforming to MXMetricManagerSubscriber.
        if let Some(proto) = objc2::runtime::AnyProtocol::get(c"MXMetricManagerSubscriber") {
            unsafe { objc2::ffi::class_addProtocol(MetricsSubscriber::class() as *const AnyClass as *mut AnyClass, proto) };
        }
        let sub: Retained<MetricsSubscriber> = unsafe { msg_send![MetricsSubscriber::class(), new] };
        let mgr: Option<Retained<AnyObject>> = unsafe { msg_send![mgr_cls, sharedManager] };
        if let Some(mgr) = mgr {
            let _: () = unsafe { msg_send![&*mgr, addSubscriber: &*sub] };
        }
        // Lives as long as the app.
        std::mem::forget(sub);
    });
}
