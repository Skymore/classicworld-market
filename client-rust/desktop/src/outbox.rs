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
            Err(e) => failure = Some(e),
        }
    }
    if let Some(e) = failure {
        return Err(e);
    }
    Ok(more)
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
                        if !more && rx.recv().is_err() {
                            break;
                        }
                        std::thread::sleep(Duration::from_millis(750));
                        let _ = rx.try_recv();
                    }
                    Err(_) => {
                        // A burst of captures cannot bypass a service backoff.
                        std::thread::sleep(Duration::from_secs(delay));
                        delay = (delay * 2).min(60);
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
