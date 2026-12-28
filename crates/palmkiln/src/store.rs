//! In-app purchases through StoreKit: load products, buy, restore, and remember what the
//! player owns. Results arrive as events; poll them each frame.
//!
//! ```ignore
//! store::start(&["com.me.game.fullgame"], &["com.me.game.coins100"]);  // in `init`
//! // a shop button
//! store::buy("com.me.game.fullgame");
//! // every frame
//! for e in store::poll() { match e { StoreEvent::Purchased(id) => unlock(&id), _ => {} } }
//! if store::owned("com.me.game.fullgame") { ... }
//! ```
//!
//! Non-consumables (unlocks) are remembered in the save folder (`store.txt`) and come back
//! with `restore`; their StoreKit transaction is finished once that file is written.
//! Consumables (coins) are only reported: the game adds them to its own save, then calls
//! [`finish`]. Until it does, StoreKit keeps the purchase and delivers it again at the next
//! launch, so coins are never lost to a crash between paying and saving. iOS uses StoreKit's original API (`SKPaymentQueue`), which Objective-C can call;
//! StoreKit 2 is Swift-only. Android has no store yet: purchases fail with "no store on this
//! platform". On the Mac, and on iOS and Android with `PK_STORE=fake` (the simulator has
//! no products without an Xcode StoreKit configuration), a stand-in store sells every
//! product at once; `PK_STORE=fail` makes purchases fail and `PK_STORE=cancel` cancels them.
//! The stand-in store keeps its unlocks in `store-fake.txt`, apart from real ones.

use std::collections::BTreeSet;
use std::sync::Mutex;

/// A product as the store shows it.
#[derive(Clone, Debug, PartialEq)]
pub struct Product {
    pub id: String,
    pub title: String,
    pub description: String,
    /// Formatted in the player's currency (`"$4.99"`, `"4,99 €"`).
    pub price: String,
    pub consumable: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub enum StoreEvent {
    /// The products from `start` are in `products()` (ids the store didn't know are left out).
    ProductsLoaded,
    Purchased(String),
    /// A non-consumable bought before (from `restore`, or on a new device).
    Restored(String),
    /// `restore` finished (after any `Restored`).
    RestoreFinished,
    /// The player cancelled.
    Cancelled(String),
    Failed(String, String),
    /// Waiting for a parent's approval (Ask to Buy).
    Deferred(String),
}

#[derive(Default)]
struct State {
    started: bool,
    /// `owned` has been read from the save folder.
    loaded: bool,
    /// Consumable purchases the game hasn't `finish`ed yet, oldest first (the stand-in
    /// store's; iOS keeps the StoreKit transactions in `ios::PENDING`).
    unfinished: Vec<String>,
    non_consumables: BTreeSet<String>,
    consumables: BTreeSet<String>,
    products: Vec<Product>,
    events: Vec<StoreEvent>,
    owned: BTreeSet<String>,
}

static STATE: Mutex<Option<State>> = Mutex::new(None);

fn with<R>(f: impl FnOnce(&mut State) -> R) -> R {
    let mut g = STATE.lock().unwrap_or_else(|e| e.into_inner());
    let s = g.get_or_insert_with(State::default);
    // Read what the player owns on first use, so `owned` is right before `start` too.
    if !s.loaded {
        s.loaded = true;
        if let Ok(t) = std::fs::read_to_string(owned_path()) {
            s.owned = t.lines().map(str::trim).filter(|l| !l.is_empty()).map(str::to_string).collect();
        }
    }
    f(s)
}

fn owned_path() -> std::path::PathBuf {
    crate::platform::data_dir().join(if fake().is_some() { "store-fake.txt" } else { "store.txt" })
}

fn save_owned(owned: &BTreeSet<String>) -> bool {
    let text: String = owned.iter().map(|s| format!("{s}\n")).collect();
    match crate::platform::write_atomic(&owned_path(), text.as_bytes()) {
        Ok(()) => true,
        Err(e) => {
            crate::log::warn(format!("[store] couldn't save owned products: {e}"));
            false
        }
    }
}

/// Record a purchase or restore (from the store's callbacks). Returns whether its
/// transaction may be finished: false for a consumable (the game `finish`es it after
/// saving) and for an unlock that couldn't be written to the save folder (StoreKit then
/// delivers it again at the next launch).
pub(crate) fn report(e: StoreEvent) -> bool {
    with(|s| {
        let mut finish = true;
        if let StoreEvent::Purchased(id) | StoreEvent::Restored(id) = &e {
            let consumable = s.consumables.contains(id);
            if consumable || (s.owned.insert(id.clone()) && !save_owned(&s.owned)) {
                finish = false;
            }
        }
        s.events.push(e);
        finish
    })
}

#[allow(dead_code)]
pub(crate) fn set_products(p: Vec<Product>) {
    with(|s| {
        s.products = p;
        s.events.push(StoreEvent::ProductsLoaded);
    });
}

#[allow(dead_code)]
pub(crate) fn is_consumable(id: &str) -> bool {
    with(|s| s.consumables.contains(id))
}

fn fake() -> Option<String> {
    let v = crate::platform::engine_env("STORE");
    // Android has no store yet (Google Play Billing is a Java library): the stand-in only
    // with `PK_STORE`, as on iOS, so an Android build never hands out purchases.
    if cfg!(any(target_os = "ios", target_os = "android")) {
        v
    } else {
        Some(v.unwrap_or_else(|| "fake".into()))
    }
}

/// Start the store: load the products and listen for purchases (including ones that
/// finished while the game was closed). Call once, early.
pub fn start(non_consumables: &[&str], consumables: &[&str]) {
    let first = with(|s| {
        let first = !s.started;
        s.started = true;
        s.non_consumables = non_consumables.iter().map(|x| x.to_string()).collect();
        s.consumables = consumables.iter().map(|x| x.to_string()).collect();
        first
    });
    let ids: Vec<String> = non_consumables.iter().chain(consumables).map(|x| x.to_string()).collect();
    match fake() {
        Some(_) => {
            let products = ids
                .iter()
                .map(|id| Product { id: id.clone(), title: id.rsplit('.').next().unwrap_or(id).to_string(), description: String::new(), price: "$0.99".into(), consumable: consumables.contains(&id.as_str()) })
                .collect();
            set_products(products);
        }
        None => {
            #[cfg(target_os = "ios")]
            ios::start(&ids, first);
        }
    }
    let _ = first;
}

/// The loaded products, in the order the store returned them.
pub fn products() -> Vec<Product> {
    with(|s| s.products.clone())
}

/// Ask to buy a product (from `products`). The answer comes as an event.
pub fn buy(id: &str) {
    match fake().as_deref() {
        Some("fail") => {
            report(StoreEvent::Failed(id.to_string(), "the test store fails every purchase".into()));
        }
        Some("cancel") => {
            report(StoreEvent::Cancelled(id.to_string()));
        }
        Some(_) => {
            let known = with(|s| s.products.iter().any(|p| p.id == id));
            if known {
                if !report(StoreEvent::Purchased(id.to_string())) && is_consumable(id) {
                    with(|s| s.unfinished.push(id.to_string()));
                }
            } else {
                report(StoreEvent::Failed(id.to_string(), "unknown product".into()));
            }
        }
        None => {
            #[cfg(target_os = "ios")]
            ios::buy(id);
            #[cfg(not(target_os = "ios"))]
            report(StoreEvent::Failed(id.to_string(), "no store on this platform".into()));
        }
    }
}

/// Restore non-consumables bought before (a "Restore purchases" button, which the App
/// Store requires for games that sell unlocks).
pub fn restore() {
    match fake() {
        Some(_) => {
            let owned: Vec<String> = with(|s| s.owned.iter().cloned().collect());
            for id in owned {
                report(StoreEvent::Restored(id));
            }
            report(StoreEvent::RestoreFinished);
        }
        None => {
            #[cfg(target_os = "ios")]
            ios::restore();
            #[cfg(not(target_os = "ios"))]
            report(StoreEvent::RestoreFinished);
        }
    }
}

/// Events since the last poll.
pub fn poll() -> Vec<StoreEvent> {
    with(|s| std::mem::take(&mut s.events))
}

/// Tell the store a consumable purchase (`Purchased(id)`) has been delivered: call it
/// after the game has saved what was bought. Until then StoreKit keeps the purchase and
/// reports it again at the next launch. Finishes the oldest unfinished purchase of `id`;
/// returns false if there was none.
pub fn finish(id: &str) -> bool {
    if fake().is_some() {
        return with(|s| match s.unfinished.iter().position(|u| u == id) {
            Some(i) => {
                s.unfinished.remove(i);
                true
            }
            None => false,
        });
    }
    #[cfg(target_os = "ios")]
    return ios::finish(id);
    #[cfg(not(target_os = "ios"))]
    false
}

/// Consumable purchases reported but not yet `finish`ed, oldest first.
pub fn unfinished() -> Vec<String> {
    if fake().is_some() {
        return with(|s| s.unfinished.clone());
    }
    #[cfg(target_os = "ios")]
    return ios::unfinished();
    #[cfg(not(target_os = "ios"))]
    Vec::new()
}

/// The player owns this non-consumable.
pub fn owned(id: &str) -> bool {
    with(|s| s.owned.contains(id))
}

/// Forget owned products on this device (tests, a "reset" debug option).
pub fn forget_owned() {
    with(|s| {
        s.owned.clear();
        save_owned(&s.owned);
    });
}

#[cfg(target_os = "ios")]
mod ios {
    use super::{Product, StoreEvent};
    use objc2::msg_send;
    use objc2::rc::Retained;
    use objc2::runtime::{AnyClass, AnyObject, NSObjectProtocol};
    use objc2::{define_class, ClassType};
    use objc2_foundation::{NSObject, NSString};
    use std::sync::Mutex;

    /// SKProduct objects by id, for `buy` (StoreKit wants the product, not its id).
    struct Products(Vec<(String, Retained<AnyObject>)>);
    // StoreKit's objects are thread-safe to retain and pass around.
    unsafe impl Send for Products {}
    static PRODUCTS: Mutex<Products> = Mutex::new(Products(Vec::new()));
    /// The products request and the observer, kept alive.
    struct Keep(Vec<Retained<AnyObject>>);
    unsafe impl Send for Keep {}
    static KEEP: Mutex<Keep> = Mutex::new(Keep(Vec::new()));
    /// Consumable transactions waiting for `store::finish`, oldest first.
    static PENDING: Mutex<Products> = Mutex::new(Products(Vec::new()));

    fn finish_tx(t: &AnyObject) {
        if let Some(q) = queue() {
            let _: () = unsafe { msg_send![&*q, finishTransaction: t] };
        }
    }

    pub(super) fn finish(id: &str) -> bool {
        let t = PENDING.lock().ok().and_then(|mut g| g.0.iter().position(|p| p.0 == id).map(|i| g.0.remove(i).1));
        match t {
            Some(t) => {
                finish_tx(&t);
                true
            }
            None => false,
        }
    }

    pub(super) fn unfinished() -> Vec<String> {
        PENDING.lock().map(|g| g.0.iter().map(|p| p.0.clone()).collect()).unwrap_or_default()
    }

    fn s(o: *mut AnyObject) -> String {
        if o.is_null() {
            return String::new();
        }
        let p: *const std::ffi::c_char = unsafe { msg_send![o, UTF8String] };
        if p.is_null() {
            String::new()
        } else {
            unsafe { std::ffi::CStr::from_ptr(p) }.to_string_lossy().into_owned()
        }
    }

    define_class!(
        // StoreKit may call from any thread; the handlers only record events.
        #[unsafe(super(NSObject))]
        #[name = "PKStoreObserver"]
        struct StoreObserver;

        unsafe impl NSObjectProtocol for StoreObserver {}

        impl StoreObserver {
            #[unsafe(method(productsRequest:didReceiveResponse:))]
            fn did_receive(&self, _req: &AnyObject, resp: &AnyObject) {
                let list: *mut AnyObject = unsafe { msg_send![resp, products] };
                let n: usize = if list.is_null() { 0 } else { unsafe { msg_send![list, count] } };
                let mut out = Vec::new();
                let mut objs = Vec::new();
                for i in 0..n {
                    unsafe {
                        let p: *mut AnyObject = msg_send![list, objectAtIndex: i];
                        let id = s(msg_send![p, productIdentifier]);
                        let fmt: Retained<AnyObject> = msg_send![AnyClass::get(c"NSNumberFormatter").expect("Foundation"), new];
                        let _: () = msg_send![&*fmt, setNumberStyle: 2usize]; // currency
                        let locale: *mut AnyObject = msg_send![p, priceLocale];
                        let _: () = msg_send![&*fmt, setLocale: locale];
                        let amount: *mut AnyObject = msg_send![p, price];
                        let price = s(msg_send![&*fmt, stringFromNumber: amount]);
                        out.push(Product { consumable: super::is_consumable(&id), id: id.clone(), title: s(msg_send![p, localizedTitle]), description: s(msg_send![p, localizedDescription]), price });
                        if let Some(r) = Retained::retain(p) {
                            objs.push((id, r));
                        }
                    }
                }
                if let Ok(mut g) = PRODUCTS.lock() {
                    g.0 = objs;
                }
                super::set_products(out);
            }

            #[unsafe(method(request:didFailWithError:))]
            fn did_fail(&self, _req: &AnyObject, err: &AnyObject) {
                crate::log::warn(format!("[store] products: {}", s(unsafe { msg_send![err, localizedDescription] })));
                super::set_products(Vec::new());
            }

            #[unsafe(method(paymentQueue:updatedTransactions:))]
            fn updated(&self, queue: &AnyObject, txs: &AnyObject) {
                let n: usize = unsafe { msg_send![txs, count] };
                for i in 0..n {
                    unsafe {
                        let t: *mut AnyObject = msg_send![txs, objectAtIndex: i];
                        let state: isize = msg_send![t, transactionState];
                        let payment: *mut AnyObject = msg_send![t, payment];
                        let id = s(msg_send![payment, productIdentifier]);
                        let event = match state {
                            0 => None, // purchasing
                            1 => Some(StoreEvent::Purchased(id)),
                            3 => Some(StoreEvent::Restored(id)),
                            4 => Some(StoreEvent::Deferred(id)),
                            _ => {
                                let err: *mut AnyObject = msg_send![t, error];
                                let code: isize = if err.is_null() { 0 } else { msg_send![err, code] };
                                Some(if code == 2 { StoreEvent::Cancelled(id) } else { StoreEvent::Failed(id, if err.is_null() { String::new() } else { s(msg_send![err, localizedDescription]) }) })
                            }
                        };
                        if let Some(e) = event {
                            let deferred = matches!(e, StoreEvent::Deferred(_));
                            let purchased = matches!(e, StoreEvent::Purchased(_));
                            let pid = match &e {
                                StoreEvent::Purchased(id) => id.clone(),
                                _ => String::new(),
                            };
                            // A consumable waits for `store::finish` (after the game saves);
                            // an unlock is finished once `store.txt` is written.
                            if super::report(e) {
                                if !deferred {
                                    let _: () = msg_send![queue, finishTransaction: t];
                                }
                            } else if purchased && super::is_consumable(&pid) {
                                if let (Ok(mut g), Some(r)) = (PENDING.lock(), Retained::retain(t)) {
                                    // StoreKit can report the same transaction again.
                                    if !g.0.iter().any(|p| std::ptr::eq(&*p.1, &*r)) {
                                        g.0.push((pid, r));
                                    }
                                }
                            }
                        }
                    }
                }
            }

            #[unsafe(method(paymentQueueRestoreCompletedTransactionsFinished:))]
            fn restore_done(&self, _queue: &AnyObject) {
                super::report(StoreEvent::RestoreFinished);
            }

            #[unsafe(method(paymentQueue:restoreCompletedTransactionsFailedWithError:))]
            fn restore_failed(&self, _queue: &AnyObject, err: &AnyObject) {
                super::report(StoreEvent::Failed(String::new(), s(unsafe { msg_send![err, localizedDescription] })));
                super::report(StoreEvent::RestoreFinished);
            }
        }
    );

    fn observer() -> Retained<AnyObject> {
        static OBS: Mutex<Keep> = Mutex::new(Keep(Vec::new()));
        let mut g = OBS.lock().unwrap_or_else(|e| e.into_inner());
        if g.0.is_empty() {
            let o: Retained<StoreObserver> = unsafe { msg_send![StoreObserver::class(), new] };
            g.0.push(Retained::into_super(o).into());
        }
        g.0[0].clone()
    }

    fn queue() -> Option<Retained<AnyObject>> {
        unsafe { msg_send![AnyClass::get(c"SKPaymentQueue")?, defaultQueue] }
    }

    pub(super) fn start(ids: &[String], first: bool) {
        let obs = observer();
        objc2::rc::autoreleasepool(|_| unsafe {
            if first {
                if let Some(q) = queue() {
                    let _: () = msg_send![&*q, addTransactionObserver: &*obs];
                }
            }
            let Some(set_cls) = AnyClass::get(c"NSMutableSet") else { return };
            let set: Retained<AnyObject> = msg_send![set_cls, set];
            for id in ids {
                let _: () = msg_send![&*set, addObject: &*NSString::from_str(id)];
            }
            let Some(req_cls) = AnyClass::get(c"SKProductsRequest") else { return };
            let a: objc2::rc::Allocated<AnyObject> = msg_send![req_cls, alloc];
            let req: Option<Retained<AnyObject>> = msg_send![a, initWithProductIdentifiers: &*set];
            if let Some(req) = req {
                let _: () = msg_send![&*req, setDelegate: &*obs];
                let _: () = msg_send![&*req, start];
                if let Ok(mut k) = KEEP.lock() {
                    k.0.push(req);
                }
            }
        });
    }

    pub(super) fn buy(id: &str) {
        let product = PRODUCTS.lock().ok().and_then(|g| g.0.iter().find(|p| p.0 == id).map(|p| p.1.clone()));
        let Some(product) = product else {
            super::report(StoreEvent::Failed(id.to_string(), "product not loaded".into()));
            return;
        };
        objc2::rc::autoreleasepool(|_| unsafe {
            let Some(pay_cls) = AnyClass::get(c"SKPayment") else { return };
            let payment: *mut AnyObject = msg_send![pay_cls, paymentWithProduct: &*product];
            if let Some(q) = queue() {
                let _: () = msg_send![&*q, addPayment: payment];
            }
        });
    }

    pub(super) fn restore() {
        if let Some(q) = queue() {
            let _: () = unsafe { msg_send![&*q, restoreCompletedTransactions] };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_stand_in_store_sells_restores_and_remembers() {
        // The only test touching the store (it is global); a private save folder.
        let dir = std::env::temp_dir().join(format!("pk-store-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::env::set_var("PK_DATA_DIR", &dir);
        start(&["com.x.full"], &["com.x.coins"]);
        assert_eq!(poll(), vec![StoreEvent::ProductsLoaded]);
        let p = products();
        assert_eq!(p.len(), 2);
        assert!(p.iter().any(|p| p.id == "com.x.coins" && p.consumable && p.title == "coins"));
        buy("com.x.full");
        buy("com.x.coins");
        buy("com.x.nope");
        let e = poll();
        assert_eq!(e[0], StoreEvent::Purchased("com.x.full".into()));
        assert_eq!(e[1], StoreEvent::Purchased("com.x.coins".into()));
        assert!(matches!(&e[2], StoreEvent::Failed(id, _) if id == "com.x.nope"));
        assert!(owned("com.x.full") && !owned("com.x.coins"), "consumables aren't remembered");
        // The stand-in store keeps its own file, so test unlocks never become real ones.
        assert_eq!(std::fs::read_to_string(dir.join("store-fake.txt")).unwrap(), "com.x.full\n");
        assert!(!dir.join("store.txt").exists());
        // Coins stay unfinished until the game has saved them.
        assert_eq!(unfinished(), vec!["com.x.coins".to_string()]);
        assert!(finish("com.x.coins"));
        assert!(!finish("com.x.coins"));
        assert!(unfinished().is_empty());
        restore();
        assert_eq!(poll(), vec![StoreEvent::Restored("com.x.full".into()), StoreEvent::RestoreFinished]);
        forget_owned();
        assert!(!owned("com.x.full"));
        std::env::remove_var("PK_DATA_DIR");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
