//! Persist only schema-clean observations. Network is opt-in and bound to the
//! official host. A durable success marker prevents resends after a restart.
use crate::{
    evidence::{Evidence, DEPARTURE, GRIND, ROSTER},
    wide, Result,
};
use market_core::protocol::validate;
use serde_json::Value;
use std::{
    ffi::c_void,
    fs::{self, File},
    io::{self, Read, Write},
    path::Path,
    ptr::{null, null_mut},
    sync::atomic::{AtomicBool, Ordering},
    time::Duration,
};
use windows_sys::Win32::Networking::WinHttp::*;
#[path = "outbox.rs"]
mod background;
#[path = "upload_retry.rs"]
mod retry;
pub use background::{outbox, sending, start};
pub fn retry_pending() -> Result<()> {
    background::notify(&outbox()?);
    Ok(())
}
struct Handle(*mut c_void);
impl Drop for Handle {
    fn drop(&mut self) {
        unsafe {
            WinHttpCloseHandle(self.0);
        }
    }
}
fn handle(p: *mut c_void) -> io::Result<Handle> {
    if p.is_null() {
        Err(io::Error::last_os_error())
    } else {
        Ok(Handle(p))
    }
}
fn check(rc: i32) -> io::Result<()> {
    if rc == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}
fn price_path(path: &str) -> bool {
    let Some(query) = path.strip_prefix("/api/v1/grind/prices?ids=") else {
        return false;
    };
    let Some((items, tail)) = query.split_once("&maps=") else {
        return false;
    };
    let Some((maps, mobs)) = tail.split_once("&mobs=") else {
        return false;
    };
    query.len() <= 3100
        && ![items, maps, mobs].iter().all(|s| s.is_empty())
        && [items, maps, mobs].into_iter().all(|s| {
            s.is_empty()
                || s.split(',').count() <= 100
                    && s.split(',').all(|v| {
                        v.bytes().all(|b| b.is_ascii_digit())
                            && v.parse::<u32>()
                                .is_ok_and(|id| (1..1_000_000_000).contains(&id))
                    })
        })
}
#[test]
fn prices_require_three_numeric_lists() {
    assert!(price_path("/api/v1/grind/prices?ids=1,2&maps=3&mobs="));
    for path in [
        "ids=&maps=&mobs=",
        "ids=1&maps=4&mobs=3&x=0",
        "ids=x&maps=&mobs=",
        "ids=1&maps=0&mobs=2",
    ] {
        assert!(!price_path(&format!("/api/v1/grind/prices?{path}")))
    }
}
pub fn request(
    host: &str,
    path: &str,
    token: Option<&str>,
    body: &[u8],
    limit: usize,
) -> Result<Vec<u8>> {
    if !matches!(host, "mxd.ruit.me" | "download.ruit.me")
        || !path.starts_with('/')
        || path.contains(['\0', '\r', '\n'])
        || body.len() > 4 * 1024 * 1024
    {
        return Err("拒绝非官方请求".into());
    }
    let mut header = String::from("Cache-Control: no-cache\r\n");
    if token.is_none() && !body.is_empty() {
        if host != "mxd.ruit.me"
            || (path != "/api/v1/device/token" && (path != "/api/v1/register" || body != b"{}"))
        {
            return Err("无效的注册请求".into());
        }
        header.push_str("Content-Type: application/json\r\n");
    }
    if let Some(t) = token {
        if host != "mxd.ruit.me"
            || !(body.is_empty() && crate::watch::collector_path(path)
                || crate::cloud::route(path, !body.is_empty())
                || matches!(path, MARKET | BATCH | GRIND | ROSTER | DEPARTURE) && !body.is_empty()
                || body.is_empty() && price_path(path))
            || !(30..=512).contains(&t.len())
            || !t.bytes().all(|b| b.is_ascii_graphic())
        {
            return Err("上传身份无效".into());
        }
        header.push_str(&format!(
            "Content-Type: application/json\r\nAuthorization: Bearer {t}\r\n"
        ));
    }
    let mut data = Vec::new();
    receive(host, path, &header, body, false, |chunk| {
        if data.len() + chunk.len() > limit {
            return Err("响应过大".into());
        }
        data.extend_from_slice(chunk);
        Ok(true)
    })?;
    Ok(data)
}
pub(crate) fn account_stream(
    token: &str,
    on_chunk: impl FnMut(&[u8]) -> Result<bool>,
) -> Result<()> {
    if !token
        .strip_prefix("cwd_")
        .is_some_and(|v| v.len() == 43 && crate::account::identifier(v))
    {
        return Err("设备授权无效".into());
    }
    receive("mxd.ruit.me","/api/v1/account/events",&format!("Accept: text/event-stream\r\nAuthorization: Bearer {token}\r\nCache-Control: no-cache\r\n"),&[],true,on_chunk)
}
pub(crate) fn release_stream(on_chunk: impl FnMut(&[u8]) -> Result<bool>) -> Result<()> {
    receive(
        "mxd.ruit.me",
        "/api/v1/collector/updates",
        "Accept: text/event-stream\r\nCache-Control: no-cache\r\n",
        &[],
        true,
        on_chunk,
    )
}
// Only the account's two documented conflicts may cross the WebView
// bridge. A gateway error or arbitrary server text stays private.
pub(crate) fn watch_conflict(body: &[u8]) -> Box<dyn std::error::Error + Send + Sync> {
    let mut http = retry::Http::status(409);
    if body.len() <= 4096 {
        http.conflict =
            serde_json::from_slice::<Value>(body)
                .ok()
                .and_then(|v| match v["error"].as_str()? {
                    "sync_conflict" => Some("sync_conflict"),
                    "watch_limit" => Some("watch_limit"),
                    _ => None,
                });
    }
    Box::new(http)
}
pub(crate) fn watch_rejection(e: &(dyn std::error::Error + 'static)) -> Option<&'static str> {
    let h = retry::Http::parse(e)?;
    Some(match h.status {
        400 => "invalid_data",
        403 => "login_required",
        409 => h.conflict.unwrap_or("conflict"),
        429 => "rate_limited",
        _ => return None,
    })
}
#[test]
fn watch_errors_are_bounded_and_do_not_forward_gateway_or_private_text() {
    for data in [
        br#"{"error":"private"}"#.as_slice(),
        b"<html>gateway</html>".as_slice(),
        &[0; 4097],
    ] {
        let err = watch_conflict(data);
        assert_eq!(watch_rejection(err.as_ref()), Some("conflict"));
        assert_eq!(err.to_string(), "HTTP 409");
    }
    assert_eq!(
        watch_rejection(&retry::Http::status(429)),
        Some("rate_limited")
    );
    assert_eq!(
        watch_rejection(&retry::Http::status(403)),
        Some("login_required")
    );
    assert_eq!(watch_rejection(&retry::Http::status(401)), None);
    assert_eq!(watch_rejection(&retry::Http::status(503)), None);
}
fn receive(
    host: &str,
    path: &str,
    header: &str,
    body: &[u8],
    stream: bool,
    mut on_chunk: impl FnMut(&[u8]) -> Result<bool>,
) -> Result<()> {
    // SAFETY: synchronous WinHTTP; owned handles close in reverse order.
    // TLS validation is left enabled, and redirects are refused even for GET.
    unsafe {
        let agent = wide(concat!("OneBanana/", env!("CARGO_PKG_VERSION")));
        let s = handle(WinHttpOpen(
            agent.as_ptr(),
            WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
            null(),
            null(),
            0,
        ))?;
        if stream {
            check(WinHttpSetTimeouts(s.0, 5000, 8000, 12000, 45000))?;
        } else if path.starts_with("/api/v1/scanner/") {
            check(WinHttpSetTimeouts(s.0, 1500, 2000, 2000, 3000))?;
        } else if crate::cloud::route(path, !body.is_empty()) {
            check(WinHttpSetTimeouts(s.0, 3000, 4000, 4000, 6000))?;
        } else {
            check(WinHttpSetTimeouts(s.0, 5000, 8000, 12000, 15000))?;
        }
        let conn = handle(WinHttpConnect(s.0, wide(host).as_ptr(), 443, 0))?;
        let req = handle(WinHttpOpenRequest(
            conn.0,
            wide(if !body.is_empty() { "POST" } else { "GET" }).as_ptr(),
            wide(path).as_ptr(),
            null(),
            null(),
            null(),
            WINHTTP_FLAG_SECURE,
        ))?;
        let no = WINHTTP_OPTION_REDIRECT_POLICY_NEVER;
        check(WinHttpSetOption(
            req.0,
            WINHTTP_OPTION_REDIRECT_POLICY,
            std::ptr::from_ref(&no).cast(),
            4,
        ))?;
        let headers = wide(header);
        check(WinHttpSendRequest(
            req.0,
            headers.as_ptr(),
            (headers.len() - 1) as u32,
            if body.is_empty() {
                null()
            } else {
                body.as_ptr().cast()
            },
            body.len() as u32,
            body.len() as u32,
            0,
        ))?;
        check(WinHttpReceiveResponse(req.0, null_mut()))?;
        let mut status = 0u32;
        let mut size = 4;
        check(WinHttpQueryHeaders(
            req.0,
            WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
            null(),
            std::ptr::addr_of_mut!(status).cast(),
            &mut size,
            null_mut(),
        ))?;
        if status == 409 && path == "/api/v1/device/data" {
            let mut data = [0u8; 4097];
            let mut used = 0;
            while used < data.len() {
                let mut n = 0;
                check(WinHttpReadData(
                    req.0,
                    data[used..].as_mut_ptr().cast(),
                    (data.len() - used) as u32,
                    &mut n,
                ))?;
                if n == 0 {
                    break;
                }
                used += n as usize;
            }
            return Err(watch_conflict(&data[..used]));
        }
        if !(200..300).contains(&status) {
            return Err(retry::Http::response(req.0, status).into());
        }
        let mut buf = [0u8; 32768];
        if stream {
            let mut kind = [0u16; 128];
            let mut bytes = std::mem::size_of_val(&kind) as u32;
            check(WinHttpQueryHeaders(
                req.0,
                WINHTTP_QUERY_CONTENT_TYPE,
                null(),
                kind.as_mut_ptr().cast(),
                &mut bytes,
                null_mut(),
            ))?;
            let content = String::from_utf16_lossy(&kind[..bytes as usize / 2]);
            if content.trim_end_matches('\0').split(';').next() != Some("text/event-stream") {
                return Err("无效版本通知".into());
            }
        }
        loop {
            let mut n = 0;
            // WinHTTP may wait for a full buffer on an open SSE response.
            // Limit each streaming read to bytes actually available.
            let mut available = buf.len() as u32;
            if stream {
                check(WinHttpQueryDataAvailable(req.0, &mut available))?;
                if available == 0 {
                    break;
                }
            }
            check(WinHttpReadData(
                req.0,
                buf.as_mut_ptr().cast(),
                available.min(buf.len() as u32),
                &mut n,
            ))?;
            if n == 0 || !on_chunk(&buf[..n as usize])? {
                break;
            }
        }
        Ok(())
    }
}
pub(crate) fn retry_delay(error: &(dyn std::error::Error + 'static), backoff: u64) -> Option<u64> {
    let response = retry::Http::parse(error);
    if !retry::temporary(error) && !response.is_some_and(|r| r.status == 429) {
        return None;
    }
    Some(backoff.max(response.and_then(|r| r.retry_after).map_or(0, u64::from)))
}
pub fn read(path: &Path) -> Result<Value> {
    let mut buf = Vec::new();
    File::open(path)?
        .take(4 * 1024 * 1024 + 1)
        .read_to_end(&mut buf)?;
    if buf.len() > 4 * 1024 * 1024 {
        return Err("文件过大".into());
    }
    Ok(serde_json::from_slice(&buf)?)
}
// map_context is deliberately outside the observation fingerprint. Keep
// only these two validated integers on both sides of the durable queue.
pub(crate) fn clean_market(v: &Value, now: f64) -> Result<Value> {
    let upload = validate(v, now)?;
    let mut clean = upload.clean_json();
    if upload.source == market_core::protocol::Source::Packet {
        let ctx = &v["map_context"];
        if let (Some(channel), Some(map_id)) = (ctx["channel"].as_u64(), ctx["map_id"].as_u64()) {
            let matches_location = upload.location.is_none_or(|loc| {
                channel == u64::from(loc.channel) && map_id == 80002000 + u64::from(loc.room)
            });
            if matches_location && (1..=255).contains(&channel) && map_id < 1_000_000_000 {
                clean["map_context"] = serde_json::json!({"channel":channel,"map_id":map_id});
            }
        }
    }
    Ok(clean)
}
pub fn enqueue(dir: &Path, v: &Value, now: f64) -> Result<()> {
    let clean = clean_market(v, now)?;
    let id = clean["observation_id"].as_str().ok_or("没有观测编号")?;
    let screen = clean["source"] == "screen"
        && id.starts_with("scr-")
        && id[4..].bytes().all(|b| b.is_ascii_hexdigit() || b == b'-');
    if !screen && (id.len() != 64 || !id.bytes().all(|b| b.is_ascii_hexdigit())) {
        return Err("观测编号无效".into());
    }
    if store(dir, id, &serde_json::to_vec(&clean)?)? && dir.ends_with("pending") {
        crate::desktop::queued(clean["items"].as_array().map_or(0, Vec::len), now);
        background::notify(dir);
    }
    Ok(())
}
pub fn enqueue_extra(dir: &Path, event: &Evidence, t: f64) -> Result<()> {
    event.clean(t)?;
    if store(dir, &event.filename(), &serde_json::to_vec(event)?)? {
        background::notify(dir);
    }
    Ok(())
}
fn store(dir: &Path, id: &str, data: &[u8]) -> Result<bool> {
    fs::create_dir_all(dir)?;
    let path = dir.join(format!("{id}.json"));
    if path.exists() || receipt(&path).exists() || retry::rejected(&path) {
        return Ok(false);
    }
    let tmp = path.with_extension(format!("{}.part", std::process::id()));
    let mut f = File::create_new(&tmp)?;
    let result = (|| -> Result<bool> {
        f.write_all(data)?;
        f.sync_all()?;
        drop(f);
        fs::rename(&tmp, path)?;
        Ok(true)
    })();
    if result.is_err() {
        let _ = fs::remove_file(tmp);
    }
    result
}
const MARKET: &str = "/api/v1/observations";
const BATCH: &str = "/api/v1/observations/batch";
// Keep durable dedupe markers out of the hot directory. The old manual
// queue layout remains readable without a migration.
fn receipt(path: &Path) -> std::path::PathBuf {
    let marker = path.with_extension("sent");
    let Some(parent) = path.parent() else {
        return marker;
    };
    if !parent.ends_with("outbox/pending") && !parent.ends_with("outbox/statistics") {
        return marker;
    }
    parent.join("receipts").join(marker.file_name().unwrap())
}
fn mark(path: &Path) -> Result<()> {
    let marker = receipt(path);
    if marker.parent() != path.parent() {
        fs::create_dir_all(marker.parent().unwrap())?;
    }
    fs::rename(path, &marker)?;
    let _ = File::options().write(true).truncate(true).open(marker);
    if path
        .parent()
        .is_some_and(|dir| dir.ends_with("outbox/pending"))
    {
        crate::desktop::uploaded(1);
    }
    Ok(())
}
// Like shared_client._batch_unsupported, cache only an explicit 404/405
// for this process. All live requests use the same fixed upload host.
static NO_BATCH: AtomicBool = AtomicBool::new(false);
struct MarketBatch<'a> {
    pending: Vec<(std::path::PathBuf, Vec<u8>)>,
    bytes: usize,
    singles: &'a AtomicBool,
}
impl MarketBatch<'_> {
    fn flush(
        &mut self,
        pass: &mut retry::Pass,
        send: &mut impl FnMut(&str, &[u8]) -> Result<Value>,
    ) -> Result<usize> {
        let count = self.pending.len();
        if count == 0 {
            return Ok(0);
        }
        let mut confirmed = 0;
        let mut single = count == 1 || self.singles.load(Ordering::Relaxed);
        if !single {
            let mut body = br#"{"observations":["#.to_vec();
            for (i, (_, data)) in self.pending.iter().enumerate() {
                if i != 0 {
                    body.push(b',');
                }
                body.extend_from_slice(data);
            }
            body.extend_from_slice(b"]}");
            match send(BATCH, &body) {
                Ok(ack) => {
                    let results = ack["results"]
                        .as_array()
                        .filter(|r| ack["ok"] == true && r.len() == count)
                        .ok_or("批量回执不完整，保留队列")?;
                    let mut failure = None;
                    let mut priority = 0;
                    for ((path, data), v) in self.pending.iter().zip(results) {
                        let result = match v["status"].as_u64().and_then(|v| u32::try_from(v).ok())
                        {
                            Some(200 | 201) => pass.accepted(path).map(|_| {
                                confirmed += 1;
                            }),
                            Some(code) => {
                                let mut http = retry::Http::status(code);
                                http.date = ack["server_time"].as_f64();
                                pass.reject(path, data, http)
                            }
                            None => Err("批量回执缺少状态，保留未确认记录".into()),
                        };
                        // An earlier bad row must never conceal later acknowledgements.
                        if let Err(e) = result {
                            // A temporary row error must not mask a later
                            // collector-wide authentication or quota failure.
                            let rank = match retry::Http::parse(e.as_ref()).map(|h| h.status) {
                                Some(429) => 3,
                                Some(401 | 403) => 2,
                                _ if retry::temporary(e.as_ref()) => 0,
                                _ => 1,
                            };
                            if failure.is_none() || rank > priority {
                                priority = rank;
                                failure = Some(e);
                            }
                        }
                    }
                    if let Some(e) = failure {
                        return Err(e);
                    }
                }
                Err(e) => match retry::Http::parse(e.as_ref()).map(|h| h.status) {
                    Some(404 | 405) => {
                        self.singles.store(true, Ordering::Relaxed);
                        single = true;
                    }
                    Some(400 | 413) => single = true, // rejected envelope: decide per row
                    _ => return Err(e),
                },
            }
        }
        if single {
            for (path, data) in &self.pending {
                confirmed += pass.single(send, MARKET, path, data)?;
            }
        }
        self.pending.clear();
        self.bytes = 0;
        Ok(confirmed)
    }
}
#[cfg(test)]
fn drain(dir: &Path, now: f64, send: impl FnMut(&str, &[u8]) -> Result<Value>) -> Result<usize> {
    drain_with(dir, now, &AtomicBool::new(false), send)
}
fn drain_with(
    dir: &Path,
    now: f64,
    singles: &AtomicBool,
    mut send: impl FnMut(&str, &[u8]) -> Result<Value>,
) -> Result<usize> {
    if !dir.is_dir() {
        return Ok(0);
    }
    let mut pass = retry::Pass::new(dir, now);
    let mut total = 0;
    let mut processed = 0;
    let mut batch = MarketBatch {
        pending: Vec::new(),
        bytes: 0,
        singles,
    };
    let mut deferred = std::collections::HashSet::new();
    let mut failure = None;
    let mut metadata_error = None;
    // A corrupted retry sidecar cannot authorize a retry. Keep that record
    // untouched, but still flush unrelated observations before reporting it.
    let mut ready = |pass: &mut retry::Pass, path: &Path| match pass.ready(path) {
        Ok(ready) => ready,
        Err(e) => {
            metadata_error.get_or_insert(e);
            false
        }
    };
    // New observations go first. Never scan or sort the entire backlog to
    // service a small live batch. Only hold entries with a retry sidecar.
    let mut entries = fs::read_dir(dir)?;
    let mut later = std::collections::VecDeque::new();
    let retries = dir.join("retries");
    let prioritize = retry::live(dir) && retries.is_dir();
    let ordered = std::iter::from_fn(|| {
        for entry in entries.by_ref() {
            if prioritize
                && entry
                    .as_ref()
                    .is_ok_and(|e| retries.join(e.file_name()).is_file())
            {
                later.push_back(entry);
            } else {
                return Some(entry);
            }
        }
        later.pop_front()
    });
    for entry in ordered {
        if processed >= 100 {
            break;
        }
        let entry = entry?;
        let p = entry.path();
        if !entry.file_type()?.is_file() || p.extension().is_none_or(|x| x != "json") {
            continue;
        }
        let Ok(v) = read(&p) else {
            continue;
        };
        let stem = p.file_stem().and_then(|k| k.to_str()).unwrap_or_default();
        if dir.ends_with("statistics") {
            let Ok(record) = serde_json::from_value::<Evidence>(v) else {
                continue;
            };
            if stem != record.filename() {
                continue;
            }
            let Ok((route, data)) = record.clean(now) else {
                pass.retain_local(&p, "expired_or_invalid")?;
                continue;
            };
            if deferred.contains(route) || !ready(&mut pass, &p) {
                continue;
            }
            processed += 1;
            match pass.single(&mut send, route, &p, &data) {
                Ok(n) => total += n,
                Err(e) if retry::temporary(e.as_ref()) => {
                    deferred.insert(route);
                    failure.get_or_insert(e);
                }
                Err(e) => return Err(e),
            }
        } else {
            if Some(stem) != v["observation_id"].as_str() {
                continue;
            }
            let Ok(upload) = clean_market(&v, now) else {
                pass.retain_local(&p, "expired_or_invalid")?;
                continue;
            };
            let data = serde_json::to_vec(&upload)?;
            if data.len() > 256 * 1024 {
                pass.retain_local(&p, "oversize")?;
                continue;
            }
            if batch.bytes + data.len() > 2 * 1024 * 1024 - 64 || batch.pending.len() >= 25 {
                total += batch.flush(&mut pass, &mut send)?;
            }
            if !ready(&mut pass, &p) {
                continue;
            }
            processed += 1;
            batch.bytes += data.len();
            batch.pending.push((p, data));
        }
    }
    total += batch.flush(&mut pass, &mut send)?;
    if let Some(e) = failure {
        return Err(e);
    }
    if let Some(e) = metadata_error {
        // A bad sidecar in one directory must not suppress the other route.
        return Err(io::Error::new(io::ErrorKind::InvalidData, e).into());
    }
    Ok(total)
}
pub fn upload(dir: &Path, member: &Path, progress: impl FnMut(String) -> bool) -> Result<String> {
    let n = send_queue(dir, member, progress)?;
    Ok(format!("官网确认了 {n} 条记录"))
}
fn send_queue(
    dir: &Path,
    member: &Path,
    mut progress: impl FnMut(String) -> bool,
) -> Result<usize> {
    let t = crate::identity::load(member)?;
    let mut sent = 0;
    let n = drain_with(dir, crate::now(), &NO_BATCH, |route, body| {
        if !progress(format!("正在上传，已发送 {sent} 次请求")) {
            return Err("上传已停止，未发送记录仍在队列中".into());
        }
        if sent > 0 {
            std::thread::sleep(Duration::from_millis(if route == GRIND {
                2100
            } else {
                550
            }))
        }
        if sent > 0 && !progress(format!("正在上传，已发送 {sent} 次请求")) {
            return Err("已停止上传".into());
        }
        sent += 1;
        Ok(serde_json::from_slice(&request(
            "mxd.ruit.me",
            route,
            Some(&t),
            body,
            1024 * 1024,
        )?)?)
    })?;
    Ok(n)
}
#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn receipt_keeps_hot_queue_bounded() -> Result<()> {
        let root = std::env::temp_dir().join(crate::account::random()?);
        let dir = root.join("outbox/statistics");
        for i in 0..40 {
            let id = i.to_string();
            assert!(store(&dir, &id, b"{}")?);
            let path = dir.join(format!("{id}.json"));
            mark(&path)?;
            assert!(!store(&dir, &id, b"{}")?);
            assert_eq!(receipt(&path).metadata()?.len(), 0);
        }
        assert_eq!(dir.read_dir()?.count(), 1);
        fs::remove_dir_all(root)?;
        Ok(())
    }
    #[test]
    fn extra_upload_retry_and_strict_schema() -> Result<()> {
        use crate::evidence::ROSTER;
        let root =
            std::env::temp_dir().join(format!("cw-extra-{}-{}", std::process::id(), crate::now()));
        fs::create_dir(&root)?;
        let dir = root.join("statistics");
        let room = json!({"kind":"Room","record":{"event_id":"a".repeat(32),"version":1,
            "world":"ClassicWorld","parser":"cw_room_roster_v1","complete":true,
            "location":{"channel":3,"room":5},"started_at":301,"observed_at":302,"character_ids":[1,2]}});
        let run = json!({"kind":"Run","record":{"event_id":"b".repeat(32),"started_at":1,"ended_at":301,
            "segments":[{"map_id":42,"level":31,"job":210,"active_seconds":300,"exp":500,
                "kills":1,"kills_estimated":false,"mesos":50,"item_value":99,"consume_cost":8,
                "drops":[],"mobs":[]}] }});
        let departure = json!({"kind":"Departure","record":{"event_id":"c".repeat(32),"version":1,
            "world":"ClassicWorld","parser":"cw_player_departure_v1","character_id":1,"name":"Store_1",
            "location":{"channel":3,"room":5},"seen_at":301,"observed_at":302}});
        for body in [room, run, departure] {
            let event: Evidence = serde_json::from_value(body.clone())?;
            enqueue_extra(&dir, &event, 303.)?;
            let p = dir.join(format!("{}.json", event.filename()));
            let mut foreign = body.clone();
            foreign["record"]["private"] = json!("discard");
            fs::write(&p, serde_json::to_vec(&foreign)?)?;
            assert_eq!(drain(&dir, 303., |_, _| panic!())?, 0);
            fs::write(&p, serde_json::to_vec(&body)?)?;
            assert_eq!(drain(&dir, 3e6, |_, _| panic!())?, 0);
            assert!(drain(&dir, 303., |_, _| Ok(json!({"ok":false}))).is_err());
            assert!(p.exists());
            assert_eq!(
                drain(&dir, 303., |route, bytes| {
                    assert_eq!(
                        route,
                        if body["kind"] == "Room" {
                            ROSTER
                        } else if body["kind"] == "Departure" {
                            DEPARTURE
                        } else {
                            GRIND
                        }
                    );
                    assert_eq!(
                        serde_json::from_slice::<Value>(bytes)?["event_id"],
                        body["record"]["event_id"]
                    );
                    Ok(json!({"ok":true}))
                })?,
                1
            );
            enqueue_extra(&dir, &event, 303.)?;
            assert_eq!(drain(&dir, 303., |_, _| panic!())?, 0);
            assert_eq!(p.with_extension("sent").metadata()?.len(), 0);
            fs::remove_file(p.with_extension("sent"))?;
        }
        fs::remove_dir(dir)?;
        fs::remove_dir(root)?;
        Ok(())
    }
    #[test]
    fn only_consistent_numeric_packet_map_context_survives() -> Result<()> {
        let mut value = json!({"version":1,"world":"ClassicWorld","complete":true,"observation_id":"c".repeat(64),"observed_at":123,"title":"shop","shop_id":9,"items":[]});
        for bad in [
            json!({"channel":0,"map_id":1}),
            json!({"channel":1,"map_id":-1}),
            json!({"channel":256,"map_id":0}),
            json!({"channel":1,"map_id":1_000_000_000}),
            json!({"channel":"7","map_id":1}),
            json!({"channel":7,"map_id":1.1}),
        ] {
            value["map_context"] = bad;
            assert!(clean_market(&value, 123.)?.get("map_context").is_none());
        }
        value["map_context"] = json!({"channel":255,"map_id":10004040,"extra":"discard"});
        assert_eq!(
            clean_market(&value, 123.)?["map_context"],
            json!({"channel":255,"map_id":10004040})
        );
        value["location"] = json!({"channel":255,"room":7});
        assert!(clean_market(&value, 123.)?.get("map_context").is_none());
        value["map_context"]["map_id"] = json!(80002007);
        let clean = clean_market(&value, 123.)?;
        assert_eq!(
            clean["map_context"],
            json!({"channel":255,"map_id":80002007})
        );
        assert_eq!(clean, clean_market(&clean, 123.)?);
        value["source"] = json!("screen");
        value["reader_version"] = json!("r1");
        assert!(clean_market(&value, 123.)?.get("map_context").is_none());
        Ok(())
    }
    #[test]
    fn market_batch_acks_and_fallback() -> Result<()> {
        let dir =
            std::env::temp_dir().join(format!("cw-batch-{}-{}", std::process::id(), crate::now()));
        fs::create_dir(&dir)?;
        for i in 0..27 {
            let v = json!({"version":1,"world":"ClassicWorld","complete":true,"observation_id":format!("{i:064x}"),"observed_at":123,"title":"test","shop_id":9,"items":[],"map_context":{"channel":4,"map_id":80002022,"raw":"forbidden"},"secret":"forbidden"});
            enqueue(&dir, &v, 123.)?
        }
        assert!(drain(&dir, 123., |_, _| Ok(json!({"ok":true,"results":[]}))).is_err());
        assert!(drain(&dir, 123., |r, b| {
            assert_eq!(r, BATCH);
            assert_eq!(
                serde_json::from_slice::<Value>(b)?["observations"][0]["map_context"]["map_id"],
                80002022
            );
            assert!(!String::from_utf8_lossy(b).contains("forbidden"));
            assert_eq!(
                serde_json::from_slice::<Value>(b)?["observations"]
                    .as_array()
                    .unwrap()
                    .len(),
                25
            );
            let mut res = vec![json!({"status":201}); 25];
            res[1] = json!({"status":200});
            res[2] = json!({"status":503});
            Ok(json!({"ok":true,"results":res}))
        })
        .is_err());
        let mut batch_calls = 0;
        assert_eq!(
            drain(&dir, 123., |r, b| {
                if r == BATCH {
                    batch_calls += 1;
                    return Err("HTTP 404".into());
                }
                assert_eq!(r, MARKET);
                assert_eq!(
                    serde_json::from_slice::<Value>(b)?["map_context"]["channel"],
                    4
                );
                Ok(json!({"ok":true}))
            })?,
            3
        );
        assert_eq!(batch_calls, 1);
        assert_eq!(drain(&dir, 123., |_, _| panic!())?, 0);
        for file in fs::read_dir(&dir)? {
            let p = file?.path();
            assert_eq!(p.extension().unwrap(), "sent");
            fs::remove_file(p)?;
        }
        fs::remove_dir(dir)?;
        Ok(())
    }
    #[test]
    fn clean_retry_ack_and_dedupe() -> Result<()> {
        let root =
            std::env::temp_dir().join(format!("cw-test-{}-{}", std::process::id(), crate::now()));
        fs::create_dir(&root)?;
        let v = json!({"version":1,"world":"ClassicWorld","complete":true,"observation_id":"b".repeat(64),"observed_at":123,"title":"test","shop_id":9,"items":[],"secret":"forbidden"});
        enqueue(&root, &v, 123.)?;
        assert!(drain(&root, 123., |_, _| Ok(json!({"ok":false}))).is_err());
        assert_eq!(
            drain(&root, 123., |_, b| {
                assert!(!String::from_utf8_lossy(b).contains("forbidden"));
                Ok(json!({"ok":true}))
            })?,
            1
        );
        enqueue(&root, &v, 123.)?;
        assert_eq!(drain(&root, 123., |_, _| panic!())?, 0);
        fs::remove_file(root.join(format!("{}.sent", "b".repeat(64))))?;
        let screen = json!({"version":1,"source":"screen","world":"ClassicWorld","reader_version":"r1","complete":true,"observation_id":"scr-11111111-1234-00000000","observed_at":123,"title":"screen","shop_id":9,"items":[]});
        enqueue(&root, &screen, 123.)?;
        assert_eq!(
            drain(&root, 123., |_, b| {
                assert_eq!(serde_json::from_slice::<Value>(b)?["source"], "screen");
                Ok(json!({"ok":true}))
            })?,
            1
        );
        let marker = root.join("scr-11111111-1234-00000000.sent");
        assert_eq!(marker.metadata()?.len(), 0);
        fs::remove_file(marker)?;
        fs::remove_dir(root)?;
        Ok(())
    }
}
