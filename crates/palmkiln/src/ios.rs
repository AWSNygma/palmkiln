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
use objc2::{class, define_class, msg_send, sel, ClassType, MainThreadMarker, MainThreadOnly};
use objc2_foundation::{NSDictionary, NSObject, NSRunLoop, NSRunLoopCommonModes, NSSet, NSSize, NSString};
use objc2_quartz_core::{CADisplayLink, CAFrameRateRange, CAMetalLayer};
use objc2_ui_kit::{
    UIApplication, UIApplicationDelegate, UIEvent, UIInterfaceOrientationMask, UIRectEdge, UIResponder, UIScene,
    UISceneConnectionOptions, UISceneDelegate, UISceneSession, UITouch, UITouchPhase, UIView, UIViewController, UIWindow,
    UIWindowScene, UIWindowSceneDelegate,
};
use std::cell::RefCell;

thread_local! {
    static PENDING: RefCell<Option<Box<dyn Game>>> = const { RefCell::new(None) };
    static CORE: RefCell<Option<Core>> = const { RefCell::new(None) };
    static WINDOW: RefCell<Option<Retained<UIWindow>>> = const { RefCell::new(None) };
    static LINK: RefCell<Option<Retained<CADisplayLink>>> = const { RefCell::new(None) };
    /// The screen's native points-to-pixels scale (before `platform::screen_scale`).
    static NATIVE_SCALE: std::cell::Cell<f64> = const { std::cell::Cell::new(0.0) };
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
            with_core(|c| c.tick_display(target));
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
    }
);

impl GameView {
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
            match c.gfx.as_mut() {
                Some(g) => {
                    if g.size() != (w, h) {
                        g.resize(w, h);
                    }
                }
                None => {
                    c.gfx = Some(Renderer::new(
                        |inst| unsafe {
                            inst.create_surface_unsafe(wgpu::SurfaceTargetUnsafe::CoreAnimationLayer(layer_ptr))
                                .expect("metal layer surface")
                        },
                        w,
                        h,
                    ));
                }
            }
        });
    }
}

fn connect(scene: &UIWindowScene, mtm: MainThreadMarker) {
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

    let game = PENDING.with(|p| p.borrow_mut().take()).expect("game already started");
    CORE.with(|c| *c.borrow_mut() = Some(Core::new(game, scale as f32)));

    // 60 Hz: halves GPU/CPU work on 120 Hz ProMotion phones; plenty for an RTS.
    let link = unsafe { CADisplayLink::displayLinkWithTarget_selector(&view, sel!(step:)) };
    link.setPreferredFrameRateRange(CAFrameRateRange { minimum: 30.0, maximum: 60.0, preferred: 60.0 });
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

pub(crate) fn set_fps(fps: u32) {
    // Above 60 needs `CADisableMinimumFrameDurationOnPhone` in Info.plist on iPhone; the
    // display link never exceeds what the screen can do.
    let f = fps.clamp(15, 120) as f32;
    LINK.with(|l| {
        if let Some(l) = l.borrow().as_ref() {
            l.setPreferredFrameRateRange(CAFrameRateRange { minimum: (f * 0.5).max(15.0), maximum: f, preferred: f });
        }
    });
}

/// Keep the screen from dimming and locking (main thread).
pub(crate) fn set_keep_awake(on: bool) {
    let Some(mtm) = MainThreadMarker::new() else { return };
    let app = UIApplication::sharedApplication(mtm);
    let _: () = unsafe { msg_send![&*app, setIdleTimerDisabled: on] };
}

#[link(name = "StoreKit", kind = "framework")]
unsafe extern "C" {}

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
        if docs.join(name).exists() {
            let _ = fm.removeItemAtURL_error(&dest);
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
