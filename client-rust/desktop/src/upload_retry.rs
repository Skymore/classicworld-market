//! Local delivery decisions for the live collector only. A rejected record
//! never becomes a receipt, and cannot hold later observations behind it.
use super::{read, Result};
use serde::{Deserialize, Serialize};
use std::{
    collections::VecDeque,
    ffi::c_void,
    fs,
    io::Write,
    path::{Path, PathBuf},
    ptr::{null, null_mut},
};
use windows_sys::Win32::{
    Foundation::{FILETIME, SYSTEMTIME},
    Networking::WinHttp::*,
    System::Time::SystemTimeToFileTime,
};

#[derive(Debug, Clone, Copy)]
pub(super) struct Http {
    pub status: u32,
    pub date: Option<f64>,
    pub retry_after: Option<u32>,
    pub conflict: Option<&'static str>,
}
impl std::fmt::Display for Http {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "HTTP {}", self.status)
    }
}
impl std::error::Error for Http {}
impl Http {
    pub fn status(status: u32) -> Self {
        Self {
            status,
            date: None,
            retry_after: None,
            conflict: None,
        }
    }
    pub fn parse(error: &(dyn std::error::Error + 'static)) -> Option<Self> {
        error.downcast_ref::<Self>().copied().or_else(|| {
            Some(Self::status(
                error.to_string().strip_prefix("HTTP ")?.parse().ok()?,
            ))
        })
    }
    // SAFETY: the request handle is live and owned by receive(); the
    // response has already arrived. Read only dates and an integer delay.
    pub unsafe fn response(req: *mut c_void, status: u32) -> Self {
        let mut out = Self::status(status);
        let mut system: SYSTEMTIME = std::mem::zeroed();
        let mut stamp: FILETIME = std::mem::zeroed();
        let mut size = std::mem::size_of_val(&system) as u32;
        if WinHttpQueryHeaders(
            req,
            WINHTTP_QUERY_DATE | WINHTTP_QUERY_FLAG_SYSTEMTIME,
            null(),
            std::ptr::addr_of_mut!(system).cast(),
            &mut size,
            null_mut(),
        ) != 0
            && SystemTimeToFileTime(&system, &mut stamp) != 0
        {
            let ticks = (u64::from(stamp.dwHighDateTime) << 32) | u64::from(stamp.dwLowDateTime);
            out.date = ticks
                .checked_sub(116444736000000000)
                .map(|t| t as f64 / 10_000_000.);
        }
        let mut raw = [0u16; 128];
        let mut length = std::mem::size_of_val(&raw) as u32;
        if WinHttpQueryHeaders(
            req,
            WINHTTP_QUERY_RETRY_AFTER,
            null(),
            raw.as_mut_ptr().cast(),
            &mut length,
            null_mut(),
        ) != 0
        {
            let end = raw.iter().position(|c| *c == 0).unwrap_or(raw.len());
            if let Ok(header) = String::from_utf16(&raw[..end]) {
                out.retry_after = retry_after(&header, out.date.unwrap_or_else(crate::now));
            }
        }
        out
    }
}

// RFC Retry-After accepts either seconds or an HTTP date. Use the
// server's Date when available, even if the local clock is out of sync.
fn retry_after(header: &str, now: f64) -> Option<u32> {
    let value = header.trim();
    if value.is_empty() || value.chars().any(char::is_control) {
        return None;
    }
    let seconds = if let Ok(n) = value.parse::<f64>() {
        n
    } else {
        if !value.is_ascii() || !value.contains(':') {
            return None;
        }
        let wide = crate::wide(value);
        // SAFETY: a NUL-terminated Windows HTTP date and stack outputs.
        unsafe {
            let mut system: SYSTEMTIME = std::mem::zeroed();
            let mut stamp: FILETIME = std::mem::zeroed();
            if WinHttpTimeToSystemTime(wide.as_ptr(), &mut system) == 0
                || SystemTimeToFileTime(&system, &mut stamp) == 0
            {
                return None;
            }
            let ticks = (u64::from(stamp.dwHighDateTime) << 32) | u64::from(stamp.dwLowDateTime);
            ticks.checked_sub(116444736000000000)? as f64 / 10_000_000. - now
        }
    };
    (seconds.is_finite() && seconds > 0.).then(|| seconds.ceil() as u32)
}

pub(super) fn live(dir: &Path) -> bool {
    dir.ends_with("outbox/pending") || dir.ends_with("outbox/statistics")
}
fn sidecar(path: &Path, sub: &str) -> PathBuf {
    path.parent()
        .unwrap()
        .join(sub)
        .join(path.file_name().unwrap())
}
pub(super) fn rejected(path: &Path) -> bool {
    path.parent().is_some_and(live) && sidecar(path, "rejected").exists()
}
#[derive(Serialize, Deserialize)]
struct Retry {
    attempts: u8,
    after: f64,
}
fn save(path: &Path, v: impl Serialize) -> Result<()> {
    fs::create_dir_all(path.parent().unwrap())?;
    let tmp = path.with_extension(format!(
        "{}.{}.part",
        std::process::id(),
        crate::now().to_bits()
    ));
    let mut f = fs::File::create_new(&tmp)?;
    let result = (|| -> Result<()> {
        f.write_all(&serde_json::to_vec(&v)?)?;
        f.sync_all()?;
        drop(f);
        fs::rename(&tmp, path)?;
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(tmp);
    }
    result
}

pub(super) struct Pass {
    now: f64,
    active: bool,
    budget: PathBuf,
    retried: Option<VecDeque<f64>>,
    pub refresh: bool,
}
impl Pass {
    pub fn new(dir: &Path, now: f64) -> Self {
        Self {
            now,
            active: live(dir),
            budget: dir.with_file_name("retry-window.json"),
            retried: None,
            refresh: false,
        }
    }
    pub fn ready(&mut self, path: &Path) -> Result<bool> {
        if !self.active {
            return Ok(true);
        }
        let retry = sidecar(path, "retries");
        if !retry.try_exists()? {
            return Ok(true);
        }
        let info: Retry = serde_json::from_value(read(&retry)?)?;
        if self.now < info.after {
            return Ok(false);
        }
        if self.retried.is_none() {
            let entries = if self.budget.try_exists()? {
                serde_json::from_value(read(&self.budget)?)?
            } else {
                VecDeque::new()
            };
            self.retried = Some(entries);
        }
        // Persist before dispatch. A restart cannot give a burst of retries
        // an unlimited share of the live collector's minute/hour quota.
        let log = self.retried.as_mut().unwrap();
        log.retain(|t| *t > self.now - 3600. && *t <= self.now);
        if log.len() >= 60 || log.iter().filter(|t| **t > self.now - 60.).count() >= 10 {
            return Ok(false);
        }
        log.push_back(self.now);
        save(&self.budget, log)?;
        Ok(true)
    }
    pub fn accepted(&self, path: &Path) -> Result<()> {
        super::mark(path)?;
        if self.active {
            let _ = fs::remove_file(sidecar(path, "retries"));
        }
        Ok(())
    }
    pub fn retain_local(&mut self, path: &Path, reason: &str) -> Result<()> {
        if !self.active {
            return Ok(());
        }
        let dst = sidecar(path, "rejected");
        fs::create_dir_all(dst.parent().unwrap())?;
        if dst.try_exists()? {
            return Err("已有同名拒收记录，原件已保留".into());
        }
        fs::rename(path, &dst)?;
        let _ = fs::remove_file(sidecar(path, "retries"));
        self.refresh |= path.parent().is_some_and(|p| p.ends_with("outbox/pending"));
        let _ = save(
            &dst.with_file_name("last-error.json"),
            serde_json::json!({"reason":reason,"time":self.now}),
        );
        Ok(())
    }
    pub fn reject(&mut self, path: &Path, body: &[u8], http: Http) -> Result<()> {
        if !self.active {
            return Err(http.into());
        }
        match http.status {
            409 => self.retain_local(path, "conflict"),
            413 => self.retain_local(path, "oversize"),
            400 => {
                let v: serde_json::Value = serde_json::from_slice(body)?;
                if http
                    .date
                    .zip(v["observed_at"].as_f64())
                    .is_some_and(|(now, t)| t > now + 120.)
                {
                    return self.retain_local(path, "capture_time_ahead");
                }
                let retry = sidecar(path, "retries");
                let attempts = if retry.try_exists()? {
                    serde_json::from_value::<Retry>(read(&retry)?)?
                        .attempts
                        .saturating_add(1)
                } else {
                    1
                };
                if attempts >= 3 {
                    return self.retain_local(path, "rejected_final");
                }
                save(
                    &retry,
                    Retry {
                        attempts,
                        after: self.now + 3600.,
                    },
                )
            }
            _ => Err(http.into()),
        }
    }
    pub fn single(
        &mut self,
        send: &mut impl FnMut(&str, &[u8]) -> Result<serde_json::Value>,
        route: &str,
        path: &Path,
        body: &[u8],
    ) -> Result<usize> {
        match send(route, body) {
            Ok(ack) if ack["ok"] == true => {
                self.accepted(path)?;
                Ok(1)
            }
            Ok(_) => Err("服务器未确认，保留队列".into()),
            Err(e) => {
                let Some(http) = Http::parse(e.as_ref()) else {
                    return Err(e);
                };
                if !matches!(http.status, 400 | 409 | 413) {
                    return Err(e);
                }
                self.reject(path, body, http)?;
                Ok(0)
            }
        }
    }
}
impl Drop for Pass {
    fn drop(&mut self) {
        if self.refresh {
            crate::desktop::refresh_pending();
        }
    }
}

pub(super) fn temporary(e: &(dyn std::error::Error + 'static)) -> bool {
    Http::parse(e).is_some_and(|h| matches!(h.status, 408 | 500..=599))
        || e.downcast_ref::<std::io::Error>().is_some()
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::sync::{drain, store, BATCH, DEPARTURE, MARKET, ROSTER};
    use serde_json::{json, Value};

    struct Scratch(PathBuf);
    impl Scratch {
        fn new() -> Result<Self> {
            let root =
                std::env::temp_dir().join(format!("cw-status-{}", crate::account::random()?));
            fs::create_dir(&root)?;
            fs::create_dir_all(root.join("outbox/pending"))?;
            Ok(Self(root))
        }
        fn market(&self) -> PathBuf {
            self.0.join("outbox/pending")
        }
        fn stage(&self, n: u32) -> Result<PathBuf> {
            let id = format!("{n:064x}");
            let body = json!({"version":1,"observation_id":id,"observed_at":1000.,"complete":true,"world":"ClassicWorld","shop_id":n,"title":"shop","items":[]});
            let path = self.market().join(format!("{id}.json"));
            fs::write(&path, serde_json::to_vec(&body)?)?;
            Ok(path)
        }
    }
    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn server_embargo_uses_seconds_or_http_date() {
        let date = "Wed, 21 Oct 2015 07:28:00 GMT";
        assert_eq!(retry_after(date, 1445412400.), Some(80));
        assert_eq!(retry_after(date, 1445412500.), None);
        assert_eq!(retry_after("7200", 0.), Some(7200));
        assert_eq!(retry_after(" 29.1 ", 0.), Some(30));
        for bad in ["", "inf", "NaN", "-2", "no date"] {
            assert_eq!(retry_after(bad, 0.), None);
        }
        let mut h = Http::status(429);
        h.retry_after = Some(90);
        assert_eq!(crate::sync::retry_delay(&h, 10), Some(90));
        assert_eq!(crate::sync::retry_delay(&Http::status(401), 10), None);
    }

    #[test]
    fn corrupt_retry_metadata_only_holds_that_observation() -> Result<()> {
        let temp = Scratch::new()?;
        let held = temp.stage(1)?;
        let fresh = temp.stage(2)?;
        let metadata = sidecar(&held, "retries");
        fs::create_dir_all(metadata.parent().unwrap())?;
        fs::write(&metadata, b"{")?;
        let outcome = drain(&temp.market(), 1000., |route, body| {
            assert_eq!(route, MARKET);
            let v: Value = serde_json::from_slice(body)?;
            assert_eq!(v["shop_id"], 2);
            Ok(json!({"ok":true}))
        });
        assert!(outcome.is_err());
        assert!(held.exists() && metadata.exists());
        assert!(!crate::sync::receipt(&held).exists());
        assert!(crate::sync::receipt(&fresh).exists());
        Ok(())
    }

    #[test]
    fn fresh_market_records_precede_eligible_retries() -> Result<()> {
        let temp = Scratch::new()?;
        for n in 1..=4 {
            let path = temp.stage(n)?;
            if n % 2 != 0 {
                save(
                    &sidecar(&path, "retries"),
                    Retry {
                        attempts: 1,
                        after: 999.,
                    },
                )?;
            }
        }
        let mut order = vec![];
        assert_eq!(
            drain(&temp.market(), 1000., |route, body| {
                assert_eq!(route, BATCH);
                let items: Value = serde_json::from_slice(body)?;
                for item in items["observations"].as_array().unwrap() {
                    order.push(item["shop_id"].as_u64().unwrap() % 2);
                }
                Ok(json!({"ok":true,"results":vec![json!({"status":201});4]}))
            })?,
            4
        );
        assert_eq!(order, [0, 0, 1, 1]);
        Ok(())
    }
    #[test]
    fn collector_wide_refusals_beat_earlier_temporary_batch_failures() -> Result<()> {
        for code in [401, 403, 429] {
            let temp = Scratch::new()?;
            let paths = (1..=3).map(|n| temp.stage(n)).collect::<Result<Vec<_>>>()?;
            let result = drain(&temp.market(), 1000., |route, _| {
                assert_eq!(route, BATCH);
                Ok(json!({"ok":true,"results":[{"status":503},{"status":code},{"status":200}]}))
            });
            let error = result.unwrap_err();
            assert!(!temporary(error.as_ref()));
            assert_eq!(Http::parse(error.as_ref()).unwrap().status, code);
            assert_eq!(paths.iter().filter(|p| p.exists()).count(), 2);
        }
        Ok(())
    }
    #[test]
    fn only_an_unsupported_batch_route_persists_across_upload_passes() -> Result<()> {
        for code in [400, 404, 405, 413] {
            let temp = Scratch::new()?;
            let disabled = std::sync::atomic::AtomicBool::new(false);
            let mut probes = 0;
            for n in [1, 3] {
                temp.stage(n)?;
                temp.stage(n + 1)?;
                assert_eq!(
                    crate::sync::drain_with(&temp.market(), 1000., &disabled, |route, _| {
                        if route == BATCH {
                            probes += 1;
                            return Err(Http::status(code).into());
                        }
                        assert_eq!(route, MARKET);
                        Ok(json!({"ok":true}))
                    })?,
                    2
                );
            }
            assert_eq!(probes, if matches!(code, 404 | 405) { 1 } else { 2 });
        }
        Ok(())
    }
    #[test]
    fn mixed_batch_preserves_per_record_outcomes() -> Result<()> {
        let temp = Scratch::new()?;
        let paths = (1..=6).map(|n| temp.stage(n)).collect::<Result<Vec<_>>>()?;
        let response = drain(&temp.market(), 1000., |route, body| {
            assert_eq!(route, BATCH);
            let items: Value = serde_json::from_slice(body)?;
            let results: Vec<_> = items["observations"]
                .as_array()
                .unwrap()
                .iter()
                .map(|v| {
                    let code =
                        [0, 503, 409, 400, 413, 201, 200][v["shop_id"].as_u64().unwrap() as usize];
                    json!({"status":code})
                })
                .collect();
            Ok(json!({"ok":true,"server_time":700.,"results":results}))
        });
        assert_eq!(response.unwrap_err().to_string(), "HTTP 503");
        assert!(paths[0].exists());
        for p in &paths[1..4] {
            assert!(rejected(p));
            assert!(!p.exists());
            assert!(!crate::sync::receipt(p).exists());
            assert!(!store(
                &temp.market(),
                p.file_stem().unwrap().to_str().unwrap(),
                b"{}"
            )?);
        }
        for p in &paths[4..] {
            assert!(crate::sync::receipt(p).exists());
        }
        assert_eq!(
            drain(&temp.market(), 1001., |route, _| {
                assert_eq!(route, MARKET);
                Ok(json!({"ok":true}))
            })?,
            1
        );
        Ok(())
    }

    #[test]
    fn invalid_batch_envelope_falls_back_and_400_is_spaced_and_bounded() -> Result<()> {
        for code in [400, 413] {
            let temp = Scratch::new()?;
            let retry = temp.stage(1)?;
            temp.stage(2)?;
            assert_eq!(
                drain(&temp.market(), 1000., |route, body| {
                    if route == BATCH {
                        return Err(Http::status(code).into());
                    }
                    if serde_json::from_slice::<Value>(body)?["shop_id"] == 1 {
                        return Err(Http::status(400).into());
                    }
                    Ok(json!({"ok":true}))
                })?,
                1
            );
            assert!(retry.exists());
            assert_eq!(drain(&temp.market(), 4599., |_, _| panic!())?, 0);
            assert_eq!(
                drain(&temp.market(), 4600., |_, _| Err(Http::status(400).into()))?,
                0
            );
            assert!(retry.exists());
            assert_eq!(drain(&temp.market(), 8199., |_, _| panic!())?, 0);
            assert_eq!(
                drain(&temp.market(), 8200., |_, _| Err(Http::status(400).into()))?,
                0
            );
            assert!(rejected(&retry));
            assert_eq!(drain(&temp.market(), 20000., |_, _| panic!())?, 0);
        }
        Ok(())
    }
    #[test]
    fn retry_quota_survives_worker_restarts() -> Result<()> {
        let temp = Scratch::new()?;
        let path = temp.stage(1)?;
        save(
            &sidecar(&path, "retries"),
            Retry {
                attempts: 1,
                after: 1000.,
            },
        )?;
        for minute in 0..6 {
            let now = 1000. + 60. * f64::from(minute);
            for _ in 0..10 {
                assert!(Pass::new(&temp.market(), now).ready(&path)?);
            }
            assert!(!Pass::new(&temp.market(), now).ready(&path)?);
        }
        assert!(!Pass::new(&temp.market(), 4599.).ready(&path)?);
        assert!(Pass::new(&temp.market(), 4600.).ready(&path)?);
        Ok(())
    }
    #[test]
    fn failures_defer_one_statistics_route_but_authentication_halts_all() -> Result<()> {
        let temp = Scratch::new()?;
        let dir = temp.0.join("outbox/statistics");
        fs::create_dir(&dir)?;
        let roster = json!({"kind":"Room","record":{"event_id":"a".repeat(32),"version":1,
            "world":"ClassicWorld","parser":"cw_room_roster_v1","complete":true,
            "location":{"channel":3,"room":5},"started_at":301,"observed_at":302,"character_ids":[1,2]}});
        let departure = json!({"kind":"Departure","record":{"event_id":"b".repeat(32),"version":1,
            "world":"ClassicWorld","parser":"cw_player_departure_v1","character_id":1,"name":"Store_1",
            "location":{"channel":3,"room":5},"seen_at":301,"observed_at":302}});
        let one = dir.join(format!("roster_{}.json", "a".repeat(32)));
        let two = dir.join(format!("presence_{}.json", "b".repeat(32)));
        fs::write(&one, serde_json::to_vec(&roster)?)?;
        fs::write(&two, serde_json::to_vec(&departure)?)?;
        for code in [401, 403, 429] {
            let mut calls = 0;
            assert!(drain(&dir, 303., |_, _| {
                calls += 1;
                Err(Http::status(code).into())
            })
            .is_err());
            assert_eq!(calls, 1);
        }
        assert!(drain(&dir, 303., |route, _| {
            if route == DEPARTURE {
                return Err(Http::status(503).into());
            }
            assert_eq!(route, ROSTER);
            Ok(json!({"ok":true,"created":false}))
        })
        .is_err());
        assert!(crate::sync::receipt(&one).exists());
        assert!(two.exists());
        assert_eq!(drain(&dir, 303., |_, _| Ok(json!({"ok":true})))?, 1);
        Ok(())
    }
}
