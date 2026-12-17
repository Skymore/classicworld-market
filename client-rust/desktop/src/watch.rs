//! WebView2 loopback gateway for the unchanged watch page. No local HTTP server.
//! COM objects are only touched on the window thread. All network I/O runs off it.
use crate::{account, cloud, web, wide, Result};
use serde_json::{json, Value};
use std::{
    cell::{Cell, RefCell},
    collections::HashMap,
    sync::mpsc::{self, Receiver, SyncSender},
    time::{Duration, Instant},
};
use webview2_com::{Microsoft::Web::WebView2::Win32::*, *};
use windows::{
    core::{w, PCWSTR, PWSTR},
    Win32::UI::Shell::SHCreateMemStream,
};
struct Pending {
    env: ICoreWebView2Environment,
    args: ICoreWebView2WebResourceRequestedEventArgs,
    deferral: ICoreWebView2Deferral,
    at: Instant,
}
impl Drop for Pending {
    fn drop(&mut self) {
        unsafe {
            let _ = self.deferral.Complete();
        }
    }
}
struct Public {
    tx: SyncSender<(u64, String)>,
    rx: Receiver<(u64, Value)>,
}
thread_local! {
 static EVENTS:RefCell<Vec<Pending>>=const{RefCell::new(Vec::new())};
 static REQUESTS:RefCell<HashMap<u64,Pending>>=RefCell::new(HashMap::new());
 static NEXT:Cell<u64>=const{Cell::new(1<<62)};
 static PUBLIC:RefCell<Option<Public>>=const{RefCell::new(None)};
}
pub fn collector_path(s: &str) -> bool {
    s.strip_prefix("/api/v1/collector/watch-listings?ids=")
        .is_some_and(ids)
}
fn ids(s: &str) -> bool {
    s.len() <= 1100
        && s.split(',').count() <= 100
        && s.split(',').all(|n| {
            n.len() == 7
                && n.parse::<u32>()
                    .is_ok_and(|x| (1000000..6000000).contains(&x))
        })
}
fn public_path(s: &str) -> Option<String> {
    let path = s.replace("%2C", ",").replace("%2c", ",");
    if matches!(
        s,
        "/api/v1/i18n/ko"
            | "/api/v1/watchlist/catalog"
            | "/api/v1/market/period-default"
            | "/api/v1/dex/counts"
            | "/api/v1/dex/dropped-items"
    ) || s
        .strip_prefix("/api/v1/watchlist/catalog?q=")
        .is_some_and(|q| {
            q.len() <= 512
                && q.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"%+-_.".contains(&b))
        })
        || path
            .strip_prefix("/api/v1/watchlist/listings?ids=")
            .is_some_and(ids)
        || collector_path(&path)
        || s.strip_prefix("/api/v1/item/")
            .is_some_and(|i| i.len() == 7 && i.bytes().all(|b| b.is_ascii_digit()))
    {
        Some(path)
    } else {
        None
    }
}
pub fn bases(ids: &str) -> Result<Value> {
    let p = format!("/api/v1/watchlist/listings?ids={ids}");
    let path = public_path(&p).ok_or("装备编号无效")?;
    Ok(load(&path)?["base_stats"].take())
}
fn load(path: &str) -> Result<Value> {
    let member = if collector_path(path) {
        Some(crate::identity::load(&crate::home()?.join("member.json"))?)
    } else {
        None
    };
    let bytes = crate::sync::request("mxd.ruit.me", path, member.as_deref(), &[], 8 * 1024 * 1024)?;
    Ok(serde_json::from_slice(&bytes)?)
}
fn send(id: u64, path: String) -> Result<()> {
    PUBLIC.with_borrow_mut(|slot| {
        if slot.is_none() {
            let (tx, input) = mpsc::sync_channel::<(u64, String)>(10);
            let (output, rx) = mpsc::sync_channel(10);
            std::thread::Builder::new()
                .name("watch-quotes".into())
                .spawn(move || {
                    while let Ok((i, p)) = input.recv() {
                        let value = load(&p).unwrap_or_default();
                        if output.send((i, value)).is_err() {
                            break;
                        }
                    }
                })?;
            *slot = Some(Public { tx, rx })
        }
        slot.as_ref()
            .unwrap()
            .tx
            .try_send((id, path))
            .map_err(|_| "请求过多".into())
    })
}
unsafe fn reply(
    env: &ICoreWebView2Environment,
    args: &ICoreWebView2WebResourceRequestedEventArgs,
    code: i32,
    kind: &str,
    body: &str,
) -> windows::core::Result<()> {
    let stream = SHCreateMemStream(Some(body.as_bytes()))
        .ok_or_else(|| windows::core::Error::from(windows::Win32::Foundation::E_POINTER))?;
    let hdr = wide(&format!(
        "Content-Type: {kind}\r\nCache-Control: no-store\r\nX-Content-Type-Options: nosniff\r\n"
    ));
    let response =
        env.CreateWebResourceResponse(&stream, code, w!("Response"), PCWSTR(hdr.as_ptr()))?;
    args.SetResponse(&response)
}
unsafe fn body(req: &ICoreWebView2WebResourceRequest) -> Option<Value> {
    let stream = req.Content().ok()?;
    let mut data = Vec::new();
    loop {
        let mut chunk = [0u8; 8192];
        let mut n = 0;
        stream
            .Read(chunk.as_mut_ptr().cast(), chunk.len() as u32, Some(&mut n))
            .ok()
            .ok()?;
        if n == 0 {
            break;
        }
        if data.len() + n as usize > 512 * 1024 {
            return None;
        }
        data.extend_from_slice(&chunk[..n as usize]);
    }
    serde_json::from_slice(&data).ok()
}
pub unsafe fn handle(
    env: &ICoreWebView2Environment,
    args: &ICoreWebView2WebResourceRequestedEventArgs,
    path: &str,
) -> windows::core::Result<()> {
    let req = args.Request()?;
    let mut p = PWSTR::null();
    req.Method(&mut p)?;
    let method = CoTaskMemPWSTR::from(p).to_string();
    let headers = req.Headers()?;
    let header = |k: PCWSTR| {
        let mut raw = PWSTR::null();
        if headers.GetHeader(k, &mut raw).is_ok() {
            CoTaskMemPWSTR::from(raw).to_string()
        } else {
            String::new()
        }
    };
    let json_reply =
        |code, body: &str| reply(env, args, code, "application/json; charset=utf-8", body);
    let origin = web::WORKSPACE.trim_end_matches('/');
    if header(w!("Sec-Fetch-Site")) != "same-origin"
        && !header(w!("Referer")).starts_with(web::WORKSPACE)
    {
        return json_reply(403, r#"{"error":"origin"}"#);
    }
    let get = method == "GET";
    if !get
        && (method != "POST"
            || header(w!("Origin")) != origin
            || !header(w!("Content-Type")).starts_with("application/json"))
    {
        return json_reply(403, r#"{"error":"invalid_request"}"#);
    }
    if get && path == "/api/v1/i18n/ko-ui" {
        return json_reply(
            200,
            include_str!("../../../server/crates/market-web/src/i18n/ko.json"),
        );
    }
    if web::testing() {
        if get && path == "/api/v1/i18n/ko" {
            return json_reply(200, r#"{"zh":{},"en":{}}"#);
        }
        if path.starts_with("/api/v1/account") && get {
            return json_reply(
                200,
                r#"{"mode":"collector","linked":false,"signed_in":true,"sync_scope":"watch"}"#,
            );
        }
        if path.starts_with("/api/v1/watchlist/catalog") {
            return json_reply(200, r#"{"items":[],"presets":[]}"#);
        }
        return json_reply(404, "{}");
    }
    if get && path == "/api/v1/events" {
        // EventSource reconnects after this bounded catch-up, with no idle socket.
        return reply(
            env,
            args,
            200,
            "text/event-stream",
            "retry: 15000\nevent: market\ndata: {}\n\n",
        );
    }
    if get && path == "/api/v1/account/events" {
        if EVENTS.with_borrow(|pages| pages.len() >= 32) {
            return json_reply(429, "{}");
        }
        let page = Pending {
            env: env.clone(),
            args: args.clone(),
            at: Instant::now(),
            deferral: args.GetDeferral()?,
        };
        EVENTS.with_borrow_mut(|pages| pages.push(page));
        return Ok(());
    }
    if get && path == "/api/v1/collector/status" {
        let ready = crate::home().is_ok_and(|p| p.join("member.json").is_file());
        return json_reply(200, &json!({"local_collector":ready}).to_string());
    }
    if REQUESTS.with_borrow(|r| r.len() >= 24) {
        return json_reply(429, "{}");
    }
    let id = NEXT.get();
    NEXT.set(id + 1);
    let send = if let Some(public) = public_path(path).filter(|_| get) {
        send(id, public)
    } else {
        let mut payload = json!({"path":path,"get":get});
        if !get {
            let Some(data) = body(&req) else {
                return json_reply(400, "{}");
            };
            payload["body"] = data;
            payload["csrf"] = header(w!("X-CSRF-Token")).into();
        }
        cloud::enqueue(id, "watch", payload)
    };
    if send.is_err() {
        return json_reply(503, r#"{"error":"unavailable"}"#);
    }
    let request = Pending {
        at: Instant::now(),
        env: env.clone(),
        args: args.clone(),
        deferral: args.GetDeferral()?,
    };
    REQUESTS.with_borrow_mut(|r| r.insert(id, request));
    Ok(())
}
pub(crate) fn error_status(code: &str) -> Option<i32> {
    Some(match code {
        "invalid_data" => 400,
        "login_required" => 403,
        "sync_conflict" | "watch_limit" | "conflict" => 409,
        "rate_limited" => 429,
        _ => return None,
    })
}
pub fn complete(id: u64, data: &Value) {
    if let Some(q) = REQUESTS.with_borrow_mut(|r| r.remove(&id)) {
        let (code, v) = if data.is_null() {
            (503, json!({"error":"unavailable"}))
        } else if let Some(code) = data["error"].as_str().and_then(error_status) {
            (code, json!({"error":data["error"]}))
        } else {
            (200, data.clone())
        };
        unsafe {
            let _ = reply(
                &q.env,
                &q.args,
                code,
                "application/json; charset=utf-8",
                &v.to_string(),
            );
        }
    }
}
fn subscribers<T>(pages: &mut Vec<T>, topics: u8, age: impl Fn(&T) -> Duration) -> Vec<T> {
    if topics != 0 {
        return std::mem::take(pages);
    }
    let expired = pages
        .iter()
        .take_while(|page| age(page) >= Duration::from_secs(29))
        .count();
    pages.drain(..expired).collect()
}

#[test]
fn account_events_reach_all_pages_and_stale_pages_expire_independently() {
    let mut pages = vec![30, 29, 28, 1];
    let age = |s: &u64| Duration::from_secs(*s);
    assert_eq!(subscribers(&mut pages, 0, age), [30, 29]);
    assert!(subscribers(&mut pages, 0, age).is_empty());
    assert_eq!(subscribers(&mut pages, 1, age), [28, 1]);
    assert!(pages.is_empty());
}

pub fn drain() {
    // Bounded EventSource responses use WebView2 deferrals. No COM object
    // or session data leaves the UI thread.
    if EVENTS.with_borrow(|pages| !pages.is_empty()) {
        let topics = crate::account_events::take();
        // collector_dashboard.Relay fans out a single upstream stream. A
        // stale page being replaced must not hold up its successor for 29 s.
        let ready =
            EVENTS.with_borrow_mut(|pages| subscribers(pages, topics, |page| page.at.elapsed()));
        if !ready.is_empty() {
            let body = crate::account_events::sse(topics);
            // Complete COM deferrals only after releasing the RefCell borrow.
            for p in ready {
                unsafe {
                    let _ = reply(&p.env, &p.args, 200, "text/event-stream", &body);
                }
            }
        }
    }
    PUBLIC.with_borrow(|p| {
        if let Some(worker) = p {
            for (id, value) in worker.rx.try_iter() {
                complete(id, &value)
            }
        }
    });
    let expired = REQUESTS.with_borrow(|rows| {
        rows.iter()
            .filter_map(|(&i, q)| (q.at.elapsed() > Duration::from_secs(15)).then_some(i))
            .collect::<Vec<_>>()
    });
    for id in expired {
        complete(id, &Value::Null)
    }
}
pub fn close() {
    drop(EVENTS.take());
    drop(REQUESTS.take());
    drop(PUBLIC.take())
}
pub fn owner(path: &str) -> Option<&str> {
    path.strip_prefix("/api/v1/account/data?account=")
        .filter(|s| account::identifier(s))
}
#[test]
fn paths() {
    assert!(public_path("/api/v1/watchlist/listings?ids=1000001%2C2000001").is_some());
    for p in [
        "/api/v1/watchlist/catalog?q=a&b=1",
        "/api/v1/watchlist/listings?ids=1000001,",
        "/api/v1/device/token",
        "/api/v1/item/../test",
    ] {
        assert!(public_path(p).is_none())
    }
    assert!(owner("/api/v1/account/data?account=abc&account=x").is_none())
}
