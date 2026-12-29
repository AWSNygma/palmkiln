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
//! launch, so coins are never lost to a crash between paying and saving. A crash after
//! saving but before `finish` delivers them again too: a game that must never give coins
//! twice keeps the [`Purchase::transaction`] ids it has paid out in the same save, and works
//! from [`unfinished_purchases`]:
//!
//! ```ignore
//! for p in store::unfinished_purchases() {
//!     if save.paid.insert(p.transaction.clone()) { save.coins += 100; }
//!     if save.write().is_ok() { store::finish_transaction(&p.transaction); }
//! }
//! ```
//!
//! iOS uses StoreKit's original API (`SKPaymentQueue`), which Objective-C can call;
//! StoreKit 2 is Swift-only. On the Mac, and on iOS with `PK_STORE=fake` (the simulator has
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

/// A purchase the game hasn't `finish`ed yet.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Purchase {
    pub product: String,
    /// StoreKit's transaction identifier: the same each time this purchase is delivered,
    /// different for another purchase of the same product.
    pub transaction: String,
}

/// What to do with a transaction the store delivered.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Delivery {
    /// Recorded: finish it now.
    Finish,
    /// The game finishes it (a consumable), or it wasn't saved: leave it open.
    Hold,
}

#[derive(Default)]
struct State {
    started: bool,
    /// `owned` has been read from the save folder.
    loaded: bool,
    /// Consumable purchases the game hasn't `finish`ed yet, oldest first (iOS keeps their
    /// StoreKit transactions in `ios::OPEN`).
    unfinished: Vec<Purchase>,
    /// Consumable transactions finished in this run, in case StoreKit repeats one.
    finished: BTreeSet<String>,
    /// `owned` has something the save folder doesn't (a write failed).
    unsaved: bool,
    /// Numbers the stand-in store's transactions.
    fake_transactions: u64,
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

fn event(e: StoreEvent) {
    with(|s| s.events.push(e));
}

/// Record a purchase from the store's callbacks. A consumable is reported once however often
/// StoreKit repeats its transaction, and waits for the game to `finish` it; an unlock may be
/// finished once it is in the save folder (until then StoreKit delivers it again at the next
/// launch).
pub(crate) fn purchased(id: &str, transaction: &str) -> Delivery {
    with(|s| {
        if s.non_consumables.contains(id) {
            return own(s, id, StoreEvent::Purchased(id.to_string()));
        }
        if s.finished.contains(transaction) {
            return Delivery::Finish;
        }
        if !s.unfinished.iter().any(|p| p.transaction == transaction) {
            if !s.consumables.contains(id) {
                // Bought in an older version of the game, say: keep it rather than guess.
                crate::log::warn(format!("[store] {id} was bought but isn't in `start`'s lists; `finish` it to clear it"));
            }
            s.unfinished.push(Purchase { product: id.to_string(), transaction: transaction.to_string() });
            s.events.push(StoreEvent::Purchased(id.to_string()));
        }
        Delivery::Hold
    })
}

/// Record a restored unlock.
pub(crate) fn restored(id: &str) -> Delivery {
    with(|s| own(s, id, StoreEvent::Restored(id.to_string())))
}

fn own(s: &mut State, id: &str, e: StoreEvent) -> Delivery {
    if s.owned.insert(id.to_string()) || s.unsaved {
        s.unsaved = !save_owned(&s.owned);
    }
    s.events.push(e);
    if s.unsaved { Delivery::Hold } else { Delivery::Finish }
}

#[allow(dead_code)]
pub(crate) fn set_products(p: Vec<Product>) {
    with(|s| {
        s.products = p;
        s.events.push(StoreEvent::ProductsLoaded);
    });
}

#[cfg(target_os = "ios")]
pub(crate) fn is_consumable(id: &str) -> bool {
    with(|s| s.consumables.contains(id))
}

fn fake() -> Option<String> {
    let v = crate::platform::engine_env("STORE");
    if cfg!(target_os = "ios") {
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
            event(StoreEvent::Failed(id.to_string(), "the test store fails every purchase".into()));
        }
        Some("cancel") => {
            event(StoreEvent::Cancelled(id.to_string()));
        }
        Some(_) => {
            let known = with(|s| s.products.iter().any(|p| p.id == id));
            if known {
                let n = with(|s| {
                    s.fake_transactions += 1;
                    s.fake_transactions
                });
                // Different in every run, as StoreKit's are.
                purchased(id, &format!("fake-{:x}-{n}", crate::platform::now_unix()));
            } else {
                event(StoreEvent::Failed(id.to_string(), "unknown product".into()));
            }
        }
        None => {
            #[cfg(target_os = "ios")]
            ios::buy(id);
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
                restored(&id);
            }
            event(StoreEvent::RestoreFinished);
        }
        None => {
            #[cfg(target_os = "ios")]
            ios::restore();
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
    let t = with(|s| s.unfinished.iter().find(|p| p.product == id).map(|p| p.transaction.clone()));
    t.is_some_and(|t| finish_transaction(&t))
}

/// `finish` for one purchase from [`unfinished_purchases`]; false if it isn't open.
pub fn finish_transaction(transaction: &str) -> bool {
    let known = with(|s| {
        let i = s.unfinished.iter().position(|p| p.transaction == transaction)?;
        s.finished.insert(transaction.to_string());
        Some(s.unfinished.remove(i))
    });
    #[cfg(target_os = "ios")]
    if known.is_some() && fake().is_none() {
        ios::finish(transaction);
    }
    known.is_some()
}

/// Products of the consumable purchases reported but not yet `finish`ed, oldest first.
pub fn unfinished() -> Vec<String> {
    with(|s| s.unfinished.iter().map(|p| p.product.clone()).collect())
}

/// The consumable purchases not yet `finish`ed, oldest first, with their transaction ids.
pub fn unfinished_purchases() -> Vec<Purchase> {
    with(|s| s.unfinished.clone())
}

/// The player owns this non-consumable.
pub fn owned(id: &str) -> bool {
    with(|s| s.owned.contains(id))
}

/// Forget owned products on this device (tests, a "reset" debug option).
pub fn forget_owned() {
    with(|s| {
        s.owned.clear();
        s.unsaved = !save_owned(&s.owned);
    });
}

#[cfg(target_os = "ios")]
mod ios {
    use super::{Delivery, Product, StoreEvent};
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
    /// StoreKit's transactions waiting for `store::finish`, by transaction id.
    static OPEN: Mutex<Products> = Mutex::new(Products(Vec::new()));

    fn finish_tx(t: &AnyObject) {
        if let Some(q) = queue() {
            let _: () = unsafe { msg_send![&*q, finishTransaction: t] };
        }
    }

    pub(super) fn finish(transaction: &str) {
        let t = OPEN.lock().ok().and_then(|mut g| g.0.iter().position(|p| p.0 == transaction).map(|i| g.0.remove(i).1));
        if let Some(t) = t {
            finish_tx(&t);
        }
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
                        let delivery = match state {
                            0 => Delivery::Hold, // purchasing
                            1 => {
                                let tid = s(msg_send![t, transactionIdentifier]);
                                // Kept before the game can hear of it, so `finish` finds it.
                                // A repeat replaces the object: it's the one to finish.
                                if let (Ok(mut g), Some(r)) = (OPEN.lock(), Retained::retain(t)) {
                                    g.0.retain(|p| p.0 != tid);
                                    g.0.push((tid.clone(), r));
                                }
                                let d = super::purchased(&id, &tid);
                                if d == Delivery::Finish || !super::unfinished_purchases().iter().any(|p| p.transaction == tid) {
                                    if let Ok(mut g) = OPEN.lock() {
                                        g.0.retain(|p| p.0 != tid);
                                    }
                                }
                                d
                            }
                            3 => super::restored(&id),
                            4 => {
                                super::event(StoreEvent::Deferred(id));
                                Delivery::Hold
                            }
                            _ => {
                                let err: *mut AnyObject = msg_send![t, error];
                                let code: isize = if err.is_null() { 0 } else { msg_send![err, code] };
                                super::event(if code == 2 { StoreEvent::Cancelled(id) } else { StoreEvent::Failed(id, if err.is_null() { String::new() } else { s(msg_send![err, localizedDescription]) }) });
                                Delivery::Finish
                            }
                        };
                        if delivery == Delivery::Finish {
                            let _: () = msg_send![queue, finishTransaction: t];
                        }
                    }
                }
            }

            #[unsafe(method(paymentQueueRestoreCompletedTransactionsFinished:))]
            fn restore_done(&self, _queue: &AnyObject) {
                super::event(StoreEvent::RestoreFinished);
            }

            #[unsafe(method(paymentQueue:restoreCompletedTransactionsFailedWithError:))]
            fn restore_failed(&self, _queue: &AnyObject, err: &AnyObject) {
                super::event(StoreEvent::Failed(String::new(), s(unsafe { msg_send![err, localizedDescription] })));
                super::event(StoreEvent::RestoreFinished);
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
            super::event(StoreEvent::Failed(id.to_string(), "product not loaded".into()));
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
        // StoreKit repeating a transaction reports it once, and finishes it again if the game
        // already has; another purchase of the same product is separate.
        assert_eq!((purchased("com.x.coins", "t1"), purchased("com.x.coins", "t1")), (Delivery::Hold, Delivery::Hold));
        assert_eq!(poll(), vec![StoreEvent::Purchased("com.x.coins".into())]);
        purchased("com.x.coins", "t2");
        assert_eq!(unfinished_purchases().iter().map(|p| p.transaction.as_str()).collect::<Vec<_>>(), ["t1", "t2"]);
        assert!(finish_transaction("t2") && !finish_transaction("t2"));
        assert_eq!(purchased("com.x.coins", "t2"), Delivery::Finish);
        assert!(finish("com.x.coins"));
        // Something bought that the game no longer lists is reported and kept, not unlocked.
        assert_eq!(purchased("com.x.old", "t3"), Delivery::Hold);
        assert!(!owned("com.x.old") && finish("com.x.old"));
        // An unlock that can't be saved stays open however often it is delivered (a folder
        // in the temporary file's place makes the write fail).
        forget_owned();
        std::fs::create_dir_all(dir.join("store-fake.txt.tmp")).unwrap();
        assert_eq!((purchased("com.x.full", "t4"), purchased("com.x.full", "t4")), (Delivery::Hold, Delivery::Hold));
        std::fs::remove_dir_all(dir.join("store-fake.txt.tmp")).unwrap();
        assert_eq!(purchased("com.x.full", "t4"), Delivery::Finish);
        assert_eq!(std::fs::read_to_string(dir.join("store-fake.txt")).unwrap(), "com.x.full\n");
        poll();
        restore();
        assert_eq!(poll(), vec![StoreEvent::Restored("com.x.full".into()), StoreEvent::RestoreFinished]);
        forget_owned();
        assert!(!owned("com.x.full"));
        std::env::remove_var("PK_DATA_DIR");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
