//! Only live desktop capture writes to this spool. The pre-existing offline
//! queues, manual imports, frame files and replays stay outside its root.
use crate::Result;
use std::{
    fs,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc::{self, SyncSender},
        OnceLock,
    },
    time::Duration,
};
static WAKE: OnceLock<SyncSender<()>> = OnceLock::new();
static BUSY: AtomicBool = AtomicBool::new(false);
pub fn sending() -> bool {
    BUSY.load(Ordering::Relaxed)
}
pub fn outbox() -> Result<PathBuf> {
    Ok(crate::home()?.join("outbox").join("pending"))
}
pub fn notify(dir: &Path) {
    if dir.ends_with("outbox/pending") || dir.ends_with("outbox/statistics") {
        if let Some(s) = WAKE.get() {
            let _ = s.try_send(());
        }
    }
}
fn queued(dir: &Path) -> bool {
    dir.read_dir().into_iter().flatten().flatten().any(|e| {
        e.path().extension().is_some_and(|x| x == "json")
            && e.file_type().is_ok_and(|t| t.is_file())
    })
}
fn pump(home: &Path) -> Result<bool> {
    let root = home.join("outbox");
    let market = root.join("pending");
    let extra = root.join("statistics");
    let jobs = [market, extra].map(|dir| {
        let needed = queued(&dir);
        (dir, needed)
    });
    if !jobs.iter().any(|(_, needed)| *needed) {
        return Ok(false);
    }
    let lock = fs::File::options()
        .write(true)
        .create(true)
        .truncate(false)
        .open(root.join("upload.lock"))?;
    lock.try_lock()?;
    let member = home.join("member.json");
    if !member.try_exists()? {
        crate::identity::register()?;
    }
    let mut more = false;
    let mut failure = None;
    for (dir, needed) in jobs {
        if !needed {
            continue;
        }
        BUSY.store(true, Ordering::Relaxed);
        let r = super::send_queue(&dir, &member, |_| true);
        BUSY.store(false, Ordering::Relaxed);
        match r {
            Ok(n) => more |= n == 100,
            Err(e) if super::retry::temporary(e.as_ref()) => failure = Some(e),
            Err(e) => return Err(e),
        }
    }
    if let Some(e) = failure {
        return Err(e);
    }
    Ok(more)
}
// Legacy uploader: exponentially increase to 30s with 80–100% jitter.
// A server-specified delay is always a lower bound, even above this cap.
fn backoff(seconds: u64, entropy: u64, embargo: Option<u32>) -> Duration {
    let jittered = Duration::from_millis(seconds.min(30) * (800 + entropy % 201));
    jittered.max(Duration::from_secs(embargo.map_or(0, u64::from)))
}
pub fn start() {
    if WAKE.get().is_some() {
        return;
    }
    let Ok(root) = crate::home() else { return };
    let (tx, rx) = mpsc::sync_channel(1);
    if std::thread::Builder::new()
        .name("collector-upload".into())
        .spawn(move || {
            let mut delay = 1;
            loop {
                match pump(&root) {
                    Ok(more) => {
                        delay = 1;
                        if !more
                            && matches!(
                                rx.recv_timeout(Duration::from_secs(30)),
                                Err(mpsc::RecvTimeoutError::Disconnected)
                            )
                        {
                            break;
                        }
                        std::thread::sleep(Duration::from_millis(750));
                        let _ = rx.try_recv();
                    }
                    Err(e) => {
                        // A burst of captures cannot bypass a service backoff.
                        use std::hash::BuildHasher;
                        let requested =
                            super::retry::Http::parse(e.as_ref()).and_then(|h| h.retry_after);
                        let jitter = std::collections::hash_map::RandomState::new().hash_one(delay);
                        std::thread::sleep(backoff(delay, jitter, requested));
                        delay = (delay * 2).min(30);
                    }
                }
            }
        })
        .is_ok()
    {
        let _ = WAKE.set(tx);
        if let Some(s) = WAKE.get() {
            let _ = s.try_send(());
        }
    }
}
#[test]
fn backoff_jitter_never_shortens_server_embargo() {
    assert_eq!(backoff(1, 0, None), Duration::from_millis(800));
    assert_eq!(backoff(100, 200, None), Duration::from_secs(30));
    assert_eq!(backoff(1, 0, Some(7200)), Duration::from_secs(7200));
}
#[test]
fn offline_files_never_wake_a_network_job() -> Result<()> {
    let dir = std::env::temp_dir().join(format!("ob-upload-{}", crate::account::random()?));
    for name in ["pending", "statistics", "frames", "outbox/pending"] {
        let sub = dir.join(name);
        fs::create_dir_all(&sub)?;
        fs::write(
            sub.join(if name.starts_with("outbox") {
                "x.sent"
            } else {
                "x.json"
            }),
            b"{}",
        )?;
    }
    assert!(!pump(&dir)?);
    fs::remove_dir_all(dir)?;
    Ok(())
}
