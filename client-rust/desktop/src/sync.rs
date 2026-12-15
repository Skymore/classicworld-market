//! Persist only schema-clean observations. Network is opt-in and bound to the
//! official host. A durable success marker prevents resends after a restart.
use crate::{wide, Result};
use market_core::protocol::validate;
use serde_json::Value;
use std::{
    ffi::c_void,
    fs::{self, File},
    io::{self, Read, Write},
    path::Path,
    ptr::{null, null_mut},
    time::Duration,
};
use windows_sys::Win32::Networking::WinHttp::*;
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
    if let Some(t) = token {
        if host != "mxd.ruit.me"
            || path != "/api/v1/observations"
            || !(30..=512).contains(&t.len())
            || !t.bytes().all(|b| b.is_ascii_graphic())
        {
            return Err("上传身份无效".into());
        }
        header.push_str(&format!(
            "Content-Type: application/json\r\nAuthorization: Bearer {t}\r\n"
        ));
    }
    // SAFETY: synchronous WinHTTP; owned handles close in reverse order.
    // TLS validation is left enabled, and redirects are refused even for GET.
    unsafe {
        let agent = wide("ClassicWorldRust/0.8.34");
        let s = handle(WinHttpOpen(
            agent.as_ptr(),
            WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
            null(),
            null(),
            0,
        ))?;
        check(WinHttpSetTimeouts(s.0, 5000, 8000, 12000, 15000))?;
        let conn = handle(WinHttpConnect(s.0, wide(host).as_ptr(), 443, 0))?;
        let req = handle(WinHttpOpenRequest(
            conn.0,
            wide(if token.is_some() { "POST" } else { "GET" }).as_ptr(),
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
        let headers = wide(&header);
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
        if !(200..300).contains(&status) {
            return Err(format!("HTTP {status}").into());
        }
        let mut buf = [0u8; 32768];
        let mut data = vec![];
        loop {
            let mut n = 0;
            check(WinHttpReadData(
                req.0,
                buf.as_mut_ptr().cast(),
                buf.len() as u32,
                &mut n,
            ))?;
            if n == 0 {
                break;
            }
            if data.len() + n as usize > limit {
                return Err("响应过大".into());
            }
            data.extend_from_slice(&buf[..n as usize]);
        }
        Ok(data)
    }
}
fn read(path: &Path) -> Result<Value> {
    let mut buf = Vec::new();
    File::open(path)?
        .take(4 * 1024 * 1024 + 1)
        .read_to_end(&mut buf)?;
    if buf.len() > 4 * 1024 * 1024 {
        return Err("文件过大".into());
    }
    Ok(serde_json::from_slice(&buf)?)
}
pub fn enqueue(dir: &Path, v: &Value, now: f64) -> Result<()> {
    let clean = validate(v, now)?.clean_json();
    let id = clean["observation_id"].as_str().ok_or("没有观测编号")?;
    let screen = clean["source"] == "screen"
        && id.starts_with("scr-")
        && id[4..].bytes().all(|b| b.is_ascii_hexdigit() || b == b'-');
    if !screen && (id.len() != 64 || !id.bytes().all(|b| b.is_ascii_hexdigit())) {
        return Err("观测编号无效".into());
    }
    fs::create_dir_all(dir)?;
    let path = dir.join(format!("{id}.json"));
    if path.exists() || path.with_extension("sent").exists() {
        return Ok(());
    }
    let tmp = path.with_extension(format!("{}.part", std::process::id()));
    let mut f = File::create_new(&tmp)?;
    f.write_all(&serde_json::to_vec(&clean)?)?;
    f.sync_all()?;
    drop(f);
    fs::rename(tmp, path)?;
    Ok(())
}
fn drain(dir: &Path, now: f64, mut send: impl FnMut(&[u8]) -> Result<Value>) -> Result<usize> {
    if !dir.is_dir() {
        return Ok(0);
    }
    let mut total = 0;
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let p = entry.path();
        if !entry.file_type()?.is_file() || p.extension().is_none_or(|x| x != "json") {
            continue;
        }
        let Ok(v) = read(&p) else { continue };
        if p.file_stem().and_then(|k| k.to_str()) != v["observation_id"].as_str() {
            continue;
        }
        let Ok(upload) = validate(&v, now) else {
            continue;
        };
        let ack = send(&serde_json::to_vec(&upload.clean_json())?)?;
        if ack["ok"] != true {
            return Err("服务器未确认，保留队列".into());
        }
        let marker = p.with_extension("sent");
        fs::rename(&p, &marker)?;
        // After acknowledgment the filename alone suppresses repeat uploads.
        let _ = File::options().write(true).truncate(true).open(marker);
        total += 1;
        if total == 100 {
            break;
        }
    }
    Ok(total)
}
pub fn upload(
    dir: &Path,
    member: &Path,
    mut progress: impl FnMut(String) -> bool,
) -> Result<String> {
    let config = read(member)?;
    if config["endpoint"] != "https://mxd.ruit.me" {
        return Err("仅允许官网身份文件".into());
    }
    let t = config["token"].as_str().ok_or("未找到上传身份")?;
    let mut sent = 0;
    let n = drain(dir, crate::now(), |body| {
        if !progress(format!("已确认 {sent} 条，正在发送下一条")) {
            return Err("上传已停止，未发送记录仍在队列中".into());
        }
        if sent > 0 {
            std::thread::sleep(Duration::from_millis(550))
        }
        sent += 1;
        Ok(serde_json::from_slice(&request(
            "mxd.ruit.me",
            "/api/v1/observations",
            Some(t),
            body,
            1024 * 1024,
        )?)?)
    })?;
    Ok(format!("官网确认了 {n} 条市场记录"))
}
#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn clean_retry_ack_and_dedupe() -> Result<()> {
        let root =
            std::env::temp_dir().join(format!("cw-test-{}-{}", std::process::id(), crate::now()));
        fs::create_dir(&root)?;
        let v = json!({"version":1,"world":"ClassicWorld","complete":true,"observation_id":"b".repeat(64),"observed_at":123,"title":"test","shop_id":9,"items":[],"secret":"forbidden"});
        enqueue(&root, &v, 123.)?;
        assert!(drain(&root, 123., |_| Ok(json!({"ok":false}))).is_err());
        assert_eq!(
            drain(&root, 123., |b| {
                assert!(!String::from_utf8_lossy(b).contains("forbidden"));
                Ok(json!({"ok":true}))
            })?,
            1
        );
        enqueue(&root, &v, 123.)?;
        assert_eq!(drain(&root, 123., |_| panic!())?, 0);
        fs::remove_file(root.join(format!("{}.sent", "b".repeat(64))))?;
        let screen = json!({"version":1,"source":"screen","world":"ClassicWorld","reader_version":"r1","complete":true,"observation_id":"scr-11111111-1234-00000000","observed_at":123,"title":"screen","shop_id":9,"items":[]});
        enqueue(&root, &screen, 123.)?;
        assert_eq!(
            drain(&root, 123., |b| {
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
