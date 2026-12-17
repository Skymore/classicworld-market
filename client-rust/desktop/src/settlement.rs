//! A crash must not turn an uncertain payment into another purchase.
//! Persist only the idempotent result body. The API key and the lease stay in memory.
use crate::{account, buyer::Order, Result};
use serde_json::{json, Value};
use std::{
    fs::{self, File, OpenOptions},
    io::Write,
    os::windows::fs::OpenOptionsExt,
    path::{Path, PathBuf},
};

struct Journal {
    dir: PathBuf,
    _lock: File,
}
impl Journal {
    fn open(home: &Path, device: &str) -> Result<Self> {
        if !account::identifier(device) {
            return Err("无效的设备编号".into());
        }
        let dir = home.join("settlements").join(device);
        fs::create_dir_all(&dir)?;
        // The OS drops the lock even on process death. A second client may
        // not report "unknown" while the first is waiting for a receipt.
        let lock = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .share_mode(0)
            .open(dir.join("queue.lock"))?;
        Ok(Self { dir, _lock: lock })
    }
    fn save(&self, path: &Path, body: &Value) -> Result<()> {
        let tmp = self.dir.join(format!("{}.part", account::random()?));
        let mut f = File::create_new(&tmp)?;
        let result = (|| -> Result<()> {
            f.write_all(&serde_json::to_vec(body)?)?;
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
}
fn deliver(path: &Path, body: Value, send: impl FnOnce(Value) -> Result<Value>) -> Result<()> {
    if send(body)?["ok"] != true {
        return Err("云端未确认结算，已保留结果".into());
    }
    fs::remove_file(path)?;
    Ok(())
}
pub struct Pending {
    journal: Journal,
    path: PathBuf,
    id: String,
    qty: u64,
    total: u64,
}
impl Pending {
    pub fn begin(home: &Path, device: &str, order: &Order) -> Result<Self> {
        if !account::identifier(&order.id) {
            return Err("预留编号无效".into());
        }
        let journal = Journal::open(home, device)?;
        let path = journal.dir.join(format!("{}.json", order.id));
        if path.try_exists()? || path.with_extension("review").try_exists()? {
            return Err("已有待核对的交易".into());
        }
        let unknown = json!({"reservation":order.id,"status":"unknown","quantity":0,"spent":0,"reason":"receipt_unverified"});
        journal.save(&path, &unknown)?;
        Ok(Self {
            journal,
            path,
            id: order.id.clone(),
            qty: order.qty,
            total: order.total,
        })
    }
    pub fn finish(
        self,
        status: &str,
        reason: &str,
        send: impl FnOnce(Value) -> Result<Value>,
    ) -> Result<()> {
        let bought = status == "bought";
        let body = json!({"reservation":self.id,"status":status,"quantity":if bought{self.qty}else{0},
            "spent":if bought{self.total}else{0},"reason":reason});
        let body = validated(&self.id, &body).ok_or("无效的结算结果")?;
        self.journal.save(&self.path, &body)?;
        deliver(&self.path, body, send)
    }
}
fn validated(id: &str, b: &Value) -> Option<Value> {
    let reason = b["reason"].as_str()?;
    let spent = b["spent"].as_u64()?;
    let quantity = b["quantity"].as_u64()?;
    if !account::identifier(id)
        || b["reservation"] != id
        || reason.len() > 40
        || !reason.bytes().all(|v| v.is_ascii_lowercase() || v == b'_')
        || spent > 1_000_000_000_000
        || quantity > i32::MAX as u64
    {
        return None;
    }
    match b["status"].as_str()? {
        "bought" if quantity > 0 => {}
        "not_bought" | "unknown" if quantity == 0 && spent == 0 => {}
        _ => return None,
    }
    Some(
        json!({"reservation":id,"status":b["status"],"spent":spent,"quantity":quantity,"reason":reason}),
    )
}
pub fn retry(
    home: &Path,
    device: &str,
    mut send: impl FnMut(Value) -> Result<Value>,
) -> Result<()> {
    if !account::identifier(device) {
        return Err("无效的设备编号".into());
    }
    let dir = home.join("settlements").join(device);
    if !dir.try_exists()? {
        return Ok(());
    }
    let journal = Journal::open(home, device)?;
    let mut failed = false;
    let mut attempted = 0;
    for item in fs::read_dir(&journal.dir)? {
        let entry = item?;
        let path = entry.path();
        if !entry.file_type()?.is_file() {
            continue;
        }
        if path.extension().is_some_and(|s| s == "review") {
            failed = true;
            continue;
        }
        if path.extension().is_none_or(|s| s != "json") {
            continue;
        }
        let body = path.file_stem().and_then(|x| x.to_str()).and_then(|id| {
            if entry.metadata().ok()?.len() > 512 {
                return None;
            }
            validated(id, &crate::sync::read(&path).ok()?)
        });
        let Some(body) = body else {
            failed = true;
            continue;
        };
        let review = path.with_extension("review");
        if review.try_exists()? {
            // Preserve both files for review. A local duplicate must not
            // repeatedly consume a delivery slot or overwrite evidence.
            failed = true;
            continue;
        }
        if attempted >= 8 {
            failed = true;
            break;
        }
        attempted += 1;
        if let Err(e) = deliver(&path, body, &mut send) {
            // Do not let one permanently conflicting receipt starve all others.
            if permanent_failure(&e.to_string()) {
                if !review.try_exists()? {
                    fs::rename(&path, review)?;
                }
                failed = true;
            } else {
                return Err(e);
            }
        }
    }
    if failed {
        return Err("存在待核对或未同步的扫货结算".into());
    }
    Ok(())
}
fn permanent_failure(message: &str) -> bool {
    message
        .strip_prefix("HTTP ")
        .and_then(|s| s.parse::<u16>().ok())
        .is_some_and(|s| (400..500).contains(&s) && !matches!(s, 401 | 408 | 425 | 429))
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn permanent_conflicts_are_separate_from_retryable_statuses() {
        for status in [400, 403, 404, 409, 410, 422] {
            assert!(permanent_failure(&format!("HTTP {status}")));
        }
        for message in [
            "HTTP 401", "HTTP 429", "HTTP 408", "HTTP 425", "HTTP 500", "offline",
        ] {
            assert!(!permanent_failure(message));
        }
    }
    #[test]
    fn crash_recovery_is_locked_and_does_not_repeat_input() -> Result<()> {
        let home = std::env::temp_dir().join(account::random()?);
        let o = Order {
            id: "check".into(),
            qty: 3,
            units: 6,
            total: 300,
            deadline: std::time::Instant::now(),
        };
        let held = Pending::begin(&home, "local", &o)?;
        assert!(retry(&home, "local", |_| panic!("receipt still in flight")).is_err());
        drop(held);
        let dir = home.join("settlements/local");
        for i in 0..12 {
            fs::write(dir.join(format!("{i}.json")), b"{")?
        }
        let mut sent = 0;
        assert!(retry(&home, "local", |v| {
            sent += 1;
            assert_eq!(v["status"], "unknown");
            assert_eq!(v["spent"], 0);
            assert_eq!(v["quantity"], 0);
            Ok(json!({"ok":false}))
        })
        .is_err());
        assert!(dir.join("check.json").exists());
        assert!(retry(&home, "local", |_| {
            sent += 1;
            Ok(json!({"ok":true}))
        })
        .is_err());
        assert_eq!(sent, 2);
        assert!(!dir.join("check.json").exists());
        for i in 0..12 {
            fs::remove_file(dir.join(format!("{i}.json")))?
        }
        fs::remove_file(dir.join("queue.lock"))?;
        fs::remove_dir(dir)?;
        fs::remove_dir(home.join("settlements"))?;
        fs::remove_dir(home)?;
        Ok(())
    }
    #[test]
    fn conflicts_are_not_retried_and_do_not_starve_valid_receipts() -> Result<()> {
        let home = std::env::temp_dir().join(account::random()?);
        let dir = home.join("settlements/local");
        for id in ["a", "b"] {
            let order = Order {
                id: id.into(),
                qty: 1,
                units: 1,
                total: 12,
                deadline: std::time::Instant::now(),
            };
            let held = Pending::begin(&home, "local", &order)?;
            assert!(held
                .finish(
                    "not_bought",
                    "listing_unverified",
                    |_| Err("offline".into())
                )
                .is_err());
        }
        let mut sent = 0;
        assert!(retry(&home, "local", |v| {
            sent += 1;
            if v["reservation"] == "a" {
                Err("HTTP 409".into())
            } else {
                Ok(json!({"ok":true}))
            }
        })
        .is_err());
        assert_eq!(sent, 2);
        let blocked = Order {
            id: "a".into(),
            qty: 1,
            units: 1,
            total: 12,
            deadline: std::time::Instant::now(),
        };
        assert!(Pending::begin(&home, "local", &blocked).is_err());
        assert!(retry(&home, "local", |_| panic!("already reviewed")).is_err());
        fs::remove_file(dir.join("a.review"))?;
        retry(&home, "local", |_| panic!("no pending entries"))?;
        fs::remove_file(dir.join("queue.lock"))?;
        fs::remove_dir(dir)?;
        fs::remove_dir(home.join("settlements"))?;
        fs::remove_dir(home)?;
        Ok(())
    }
    #[test]
    fn reject_invalid_or_private_fields() {
        for payload in [
            json!({"reservation":"a","status":"bought","spent":100,"quantity":0,"reason":""}),
            json!({"reservation":"a","status":"not_bought","spent":10,"quantity":1,"reason":""}),
            json!({"reservation":"a","status":"unknown","spent":0,"quantity":0,"reason":"bad reason"}),
            json!({"reservation":"b","status":"unknown","spent":0,"quantity":0,"reason":""}),
        ] {
            assert!(validated("a", &payload).is_none());
        }
        let valid = json!({"reservation":"a","status":"unknown","spent":0,"quantity":0,"reason":"","private":true});
        assert!(validated("a", &valid).unwrap().get("private").is_none());
    }
}
