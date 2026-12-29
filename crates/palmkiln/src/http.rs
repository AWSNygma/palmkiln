//! HTTP requests to a game's own backend (leaderboards, events, cloud config) through
//! `NSURLSession`, on iOS and the Mac. Requests run in the background; poll each frame:
//!
//! ```ignore
//! let req = http::get("https://example.com/motd.json");
//! // later frames
//! if let Some(r) = http::poll(req) { match r { Ok(resp) if resp.status == 200 => show(resp.text()), _ => {} } }
//! ```
//!
//! iOS allows only `https` unless the app's Info.plist adds an App Transport Security
//! exception. Responses up to the whole body are kept in memory.

use std::collections::BTreeMap;
use std::sync::Mutex;

/// A request in flight (`get`, `post`, `send`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Request(pub u64);

#[derive(Clone, Debug, PartialEq)]
pub struct Response {
    pub status: u16,
    pub body: Vec<u8>,
}

impl Response {
    /// The body as UTF-8 (invalid bytes replaced).
    pub fn text(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }

    /// The body parsed as JSON.
    pub fn json(&self) -> Result<crate::json::Json, String> {
        crate::json::Json::parse(&self.text())
    }
}

static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
static STATE: Mutex<State> = Mutex::new(State { waiting: BTreeMap::new(), done: BTreeMap::new() });

/// One lock over both lists, so `forget` and an arriving result can't miss each other.
struct State {
    /// Requests in flight; true once `forget`ten (the result is dropped when it arrives).
    waiting: BTreeMap<u64, bool>,
    done: BTreeMap<u64, Result<Response, String>>,
}

fn state() -> std::sync::MutexGuard<'static, State> {
    STATE.lock().unwrap_or_else(|e| e.into_inner())
}

fn finish(id: u64, r: Result<Response, String>) {
    let mut s = state();
    if s.waiting.remove(&id) == Some(false) {
        s.done.insert(id, r);
    }
}

/// Drop this request's result when it arrives (or now, if it has): for requests the game
/// never polls, such as analytics posts, so their bodies don't stay in memory.
pub fn forget(r: Request) {
    let mut s = state();
    s.done.remove(&r.0);
    if let Some(forgotten) = s.waiting.get_mut(&r.0) {
        *forgotten = true;
    }
}

/// `http://` or `https://` (other schemes aren't HTTP and are refused).
fn is_http(url: &str) -> bool {
    let u = url.trim_start().as_bytes();
    let starts = |p: &str| u.len() >= p.len() && u[..p.len()].eq_ignore_ascii_case(p.as_bytes());
    starts("https://") || starts("http://")
}

/// The result once the request has finished (then it is forgotten), else `None`.
pub fn poll(r: Request) -> Option<Result<Response, String>> {
    state().done.remove(&r.0)
}

pub fn get(url: &str) -> Request {
    send("GET", url, &[], &[])
}

/// POST `body` with a `Content-Type` (`"application/json"`).
pub fn post(url: &str, body: &[u8], content_type: &str) -> Request {
    send("POST", url, &[("Content-Type", content_type)], body)
}

/// Any method, headers and body, to an `http` or `https` URL (anything else fails at
/// once). Fails if no data arrives for 30 s; a slow but steady response can take longer.
pub fn send(method: &str, url: &str, headers: &[(&str, &str)], body: &[u8]) -> Request {
    let id = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    state().waiting.insert(id, false);
    if crate::platform::repeatable().is_some() {
        // An answer would come at another time each run, and might be another answer. Not while
        // recording either, or the recording would show what no replay can.
        finish(id, Err("http: no network in a recording or its replay".into()));
        return Request(id);
    }
    if !is_http(url) {
        finish(id, Err(format!("http: not an http or https URL: {url}")));
        return Request(id);
    }
    #[cfg(any(target_os = "ios", target_os = "macos"))]
    if let Err(e) = apple::send(id, method, url, headers, body) {
        finish(id, Err(e));
    }
    #[cfg(not(any(target_os = "ios", target_os = "macos")))]
    {
        let _ = (method, url, headers, body);
        finish(id, Err("http: not available on this platform".into()));
    }
    Request(id)
}

#[cfg(any(target_os = "ios", target_os = "macos"))]
mod apple {
    use block2::RcBlock;
    use objc2::msg_send;
    use objc2::rc::Retained;
    use objc2::runtime::{AnyClass, AnyObject};

    fn nsstring(s: &str) -> Retained<AnyObject> {
        let bytes = std::ffi::CString::new(s.replace('\0', "")).unwrap_or_default();
        unsafe { msg_send![AnyClass::get(c"NSString").expect("Foundation"), stringWithUTF8String: bytes.as_ptr()] }
    }

    fn to_string(s: *mut AnyObject) -> String {
        if s.is_null() {
            return String::new();
        }
        let p: *const std::ffi::c_char = unsafe { msg_send![s, UTF8String] };
        if p.is_null() {
            String::new()
        } else {
            unsafe { std::ffi::CStr::from_ptr(p) }.to_string_lossy().into_owned()
        }
    }

    pub(super) fn send(id: u64, method: &str, url: &str, headers: &[(&str, &str)], body: &[u8]) -> Result<(), String> {
        objc2::rc::autoreleasepool(|_| unsafe {
            let url_obj: Option<Retained<AnyObject>> = msg_send![AnyClass::get(c"NSURL").ok_or("http: no Foundation")?, URLWithString: &*nsstring(url)];
            let url_obj = url_obj.ok_or_else(|| format!("http: bad URL {url}"))?;
            let req: Retained<AnyObject> = msg_send![AnyClass::get(c"NSMutableURLRequest").ok_or("http: no Foundation")?, requestWithURL: &*url_obj];
            let _: () = msg_send![&*req, setHTTPMethod: &*nsstring(method)];
            let _: () = msg_send![&*req, setTimeoutInterval: 30.0f64];
            for (k, v) in headers {
                let _: () = msg_send![&*req, setValue: &*nsstring(v), forHTTPHeaderField: &*nsstring(k)];
            }
            if !body.is_empty() {
                let data: Retained<AnyObject> = msg_send![AnyClass::get(c"NSData").ok_or("http: no Foundation")?, dataWithBytes: body.as_ptr() as *const std::ffi::c_void, length: body.len()];
                let _: () = msg_send![&*req, setHTTPBody: &*data];
            }
            let session: Retained<AnyObject> = msg_send![AnyClass::get(c"NSURLSession").ok_or("http: no Foundation")?, sharedSession];
            // Runs on a session queue: copy everything out, then hand it to `poll`.
            let done = RcBlock::new(move |data: *mut AnyObject, resp: *mut AnyObject, err: *mut AnyObject| {
                if !err.is_null() {
                    let desc: *mut AnyObject = msg_send![err, localizedDescription];
                    super::finish(id, Err(format!("http: {}", to_string(desc))));
                    return;
                }
                // Only an NSHTTPURLResponse has a status code (asking another response for
                // one raises an Objective-C exception).
                let http_cls = AnyClass::get(c"NSHTTPURLResponse");
                let is_http: bool = match http_cls {
                    Some(c) if !resp.is_null() => msg_send![resp, isKindOfClass: c],
                    _ => false,
                };
                let status: isize = if is_http { msg_send![resp, statusCode] } else { 0 };
                let mut body = Vec::new();
                if !data.is_null() {
                    let n: usize = msg_send![data, length];
                    let p: *const std::ffi::c_void = msg_send![data, bytes];
                    if !p.is_null() && n > 0 {
                        body.extend_from_slice(std::slice::from_raw_parts(p as *const u8, n));
                    }
                }
                super::finish(id, Ok(super::Response { status: status.clamp(0, u16::MAX as isize) as u16, body }));
            });
            let task: Retained<AnyObject> = msg_send![&*session, dataTaskWithRequest: &*req, completionHandler: &*done];
            let _: () = msg_send![&*task, resume];
            Ok(())
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};

    /// A one-shot local server that echoes the method and body.
    fn serve() -> u16 {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        std::thread::spawn(move || {
            for _ in 0..2 {
                let Ok((mut s, _)) = l.accept() else { return };
                // Read the head, then as much body as Content-Length says.
                let mut got = Vec::new();
                let mut buf = [0u8; 4096];
                loop {
                    let n = s.read(&mut buf).unwrap_or(0);
                    got.extend_from_slice(&buf[..n]);
                    let text = String::from_utf8_lossy(&got).to_string();
                    if let Some(head_end) = text.find("\r\n\r\n") {
                        let len = text[..head_end].lines().find_map(|l| l.to_ascii_lowercase().strip_prefix("content-length:").map(|v| v.trim().parse::<usize>().unwrap_or(0))).unwrap_or(0);
                        if got.len() >= head_end + 4 + len || n == 0 {
                            break;
                        }
                    } else if n == 0 {
                        break;
                    }
                }
                let req = String::from_utf8_lossy(&got).to_string();
                let method = req.split_whitespace().next().unwrap_or("").to_string();
                let body = req.split("\r\n\r\n").nth(1).unwrap_or("").to_string();
                let out = format!("{{\"method\":\"{method}\",\"body\":\"{body}\"}}");
                let _ = write!(s, "HTTP/1.1 201 Created\r\nContent-Length: {}\r\nContent-Type: application/json\r\nConnection: close\r\n\r\n{out}", out.len());
            }
        });
        port
    }

    fn wait(r: Request) -> Result<Response, String> {
        for _ in 0..500 {
            if let Some(x) = poll(r) {
                return x;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        Err("timed out".into())
    }

    #[test]
    fn get_and_post_to_a_local_server() {
        let port = serve();
        let base = format!("http://127.0.0.1:{port}/");
        let r2 = get(&base);
        let r = wait(r2).expect("get");
        assert_eq!(r.status, 201);
        assert_eq!(r.json().unwrap().get("method").and_then(|m| m.as_str()), Some("GET"));
        let r = wait(post(&base, b"hi", "text/plain")).expect("post");
        assert_eq!(r.text(), "{\"method\":\"POST\",\"body\":\"hi\"}");
        let bad = wait(get("http://127.0.0.1:1/"));
        assert!(bad.is_err(), "connection refused is an error: {bad:?}");
        assert!(poll(Request(999_999)).is_none());
        // Not HTTP: an error straight away (NSURLSession's file response has no status).
        assert!(wait(get("file:///etc/hosts")).is_err());
        assert!(wait(get("data:text/plain,hi")).is_err());
        // A forgotten request leaves nothing behind.
        let f = get("http://127.0.0.1:1/");
        forget(f);
        std::thread::sleep(std::time::Duration::from_millis(300));
        assert!(poll(f).is_none());
        assert!(!state().done.contains_key(&f.0) && !state().waiting.contains_key(&f.0));
        // Forgetting one that was already polled keeps no record of it.
        forget(r2);
        assert!(!state().waiting.contains_key(&r2.0));
    }
}
