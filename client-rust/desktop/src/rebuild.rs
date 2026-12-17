//! Version-triggered, read-only replay of the collector's own recordings.
//! No account API, packet capture or input is opened by this worker.
use crate::{business::Stats, history, repair, Result, REPLAY_VERSION};
use sha2::{Digest, Sha256};
use std::{
    fs,
    path::{Path, PathBuf},
    time::UNIX_EPOCH,
};

// Scanning takes priority over the automatic replay. The worker only
// acquires the write lock at a checkpoint and immediately releases it.
// It never holds the lock across I/O, decoding, or a UI operation.
use std::sync::{RwLock, RwLockReadGuard};
static FOREGROUND: RwLock<()> = RwLock::new(());

pub(crate) fn foreground_scan() -> RwLockReadGuard<'static, ()> {
    FOREGROUND.read().unwrap_or_else(|e| e.into_inner())
}
fn checkpoint(lock: &RwLock<()>) {
    drop(lock.write().unwrap_or_else(|e| e.into_inner()));
}
fn background_progress(_: String) -> bool {
    checkpoint(&FOREGROUND);
    true
}

#[test]
fn replay_waits_for_all_foreground_tasks_and_resumes() {
    use std::{sync::mpsc, time::Duration};
    let lock = RwLock::new(());
    let (tx, rx) = mpsc::channel();
    std::thread::scope(|scope| {
        let first = lock.read().unwrap();
        let second = lock.read().unwrap();
        scope.spawn(|| {
            tx.send(0).unwrap();
            checkpoint(&lock);
            tx.send(1).unwrap();
        });
        assert_eq!(rx.recv().unwrap(), 0);
        drop(first);
        assert!(matches!(
            rx.recv_timeout(Duration::from_millis(30)),
            Err(mpsc::RecvTimeoutError::Timeout)
        ));
        drop(second);
        assert_eq!(rx.recv_timeout(Duration::from_secs(2)).unwrap(), 1);
    });
}

pub(crate) fn start() {
    let _ = std::thread::Builder::new()
        .name("grind-rebuild".into())
        .spawn(|| {
            use windows_sys::Win32::System::Threading::{
                GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_IDLE,
            };
            unsafe {
                SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_IDLE);
            }
            let Ok(root) = crate::home() else { return };
            let legacy = root
                .with_file_name("ClassicWorldMarket")
                .join("captures/grind");
            let _ = run(&root, &legacy);
        });
}
fn stamp(path: &Path, h: &mut Sha256) -> Result<()> {
    let meta = fs::symlink_metadata(path)?;
    if !meta.is_file() {
        return Err("只读取本机普通文件".into());
    }
    h.update(path.file_name().ok_or("缺少文件名")?.as_encoded_bytes());
    h.update(meta.len().to_le_bytes());
    h.update(
        meta.modified()?
            .duration_since(UNIX_EPOCH)?
            .as_nanos()
            .to_le_bytes(),
    );
    Ok(())
}
fn legacy_key(dir: &Path) -> Result<String> {
    let mut h = Sha256::new();
    h.update(REPLAY_VERSION);
    stamp(&dir.join("history.sqlite"), &mut h)?;
    for side in ["-wal", "-shm", "-journal"] {
        if dir.join(format!("history.sqlite{side}")).try_exists()? {
            return Err("旧库正在使用".into());
        }
    }
    let book = dir.join("prices.json");
    if book.try_exists()? {
        stamp(&book, &mut h)?;
    }
    for path in repair::files(&dir.join("frames"))? {
        stamp(&path, &mut h)?
    }
    Ok(hex::encode(h.finalize()))
}
fn run(root: &Path, legacy: &Path) -> Result<()> {
    let dir = root.join("history");
    let db = legacy.join("history.sqlite");
    if !dir.is_dir() && !db.try_exists()? {
        return Ok(());
    }
    let work = dir.join("rebuild");
    fs::create_dir_all(&work)?;
    let lock = fs::File::options()
        .create(true)
        .truncate(false)
        .write(true)
        .open(work.join("worker.lock"))?;
    lock.try_lock()?;
    // A missing or incomplete volume only skips its own session.
    let mut local = dir
        .read_dir()?
        .flatten()
        .filter(|f| {
            let n = f.file_name();
            let n = n.to_string_lossy();
            n.starts_with("session-")
                && n.ends_with(".json")
                && f.file_type().is_ok_and(|v| v.is_file())
        })
        .collect::<Vec<_>>();
    local.sort_by_cached_key(|p| std::cmp::Reverse(p.file_name()));
    for p in local {
        let _ = native(&p.path(), &root.join("frames"));
    }
    if !db.try_exists()? || !legacy.join("frames").is_dir() {
        return Ok(());
    }
    let fingerprint = legacy_key(legacy)?;
    let marker = work.join("legacy.key");
    let target = dir.join("repaired-auto.json");
    if target.is_file() && fs::read_to_string(&marker).is_ok_and(|key| key == fingerprint) {
        return Ok(());
    }
    let tag = crate::account::random()?;
    let pending = work.join(format!("legacy-{tag}.json"));
    let result = (|| -> Result<()> {
        checkpoint(&FOREGROUND);
        repair::process_at(&db, true, Some(&pending), background_progress)?;
        // The SQLite handle is immutable, but a different program may have
        // started a capture while the volume replay was running.
        if fingerprint != legacy_key(legacy)? {
            return Err("旧历史已变化".into());
        }
        fs::rename(&pending, &target)?;
        let tmp = work.join(format!("legacy-{tag}.key"));
        fs::write(&tmp, &fingerprint)?;
        fs::rename(tmp, &marker)?;
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(pending);
    }
    result
}
fn destination(source: &Path) -> Option<PathBuf> {
    Some(
        source
            .parent()?
            .join("rebuild")
            .join(REPLAY_VERSION)
            .join(source.file_name()?),
    )
}
fn compatible(old: &Stats, updated: &Stats) -> bool {
    old.frames > 0
        && old.frames == updated.frames
        && old.client == updated.client
        && updated.rejected == 0
        && old.runs.len() == updated.runs.len()
        && old.runs.iter().zip(&updated.runs).all(|(a, b)| {
            a.start.to_bits() == b.start.to_bits()
                && (a.last - b.last).abs() <= 10.
                && a.indices.first() == b.indices.first()
                && a.map == b.map
        })
}
// The comparison settings belong to the recorded run, not to the day
// on which a new decoder happens to replay it (including legacy None).
fn restore_exclusions(old: &Stats, updated: &mut Stats) {
    for (new, prior) in updated.runs.iter_mut().zip(&old.runs) {
        new.excluded.clone_from(&prior.excluded);
    }
}
pub(crate) fn cached(source: &Path, old: &Stats) -> Option<Stats> {
    let hit = destination(source)?;
    if fs::metadata(&hit).ok()?.modified().ok()? < fs::metadata(source).ok()?.modified().ok()? {
        return None;
    }
    let mut data = history::read_saved(&hit).ok()?;
    if data.replay_version != REPLAY_VERSION || !compatible(old, &data.stats) {
        return None;
    }
    restore_exclusions(old, &mut data.stats);
    Some(data.stats)
}
fn volume(parent: &Path, name: &str) -> Result<PathBuf> {
    let raw = name
        .strip_prefix("frames_")
        .and_then(|v| v.strip_suffix(".jsonl.gz"))
        .ok_or("录像名称无效")?;
    let mut fields = raw.split('_');
    for _ in 0..3 {
        let n = fields.next().ok_or("录像名称无效")?;
        if n.is_empty() || n.len() > 20 || !n.bytes().all(|k| k.is_ascii_digit()) {
            return Err("录像名称无效".into());
        }
    }
    if fields.next().is_some() {
        return Err("录像名称无效".into());
    }
    Ok(parent.join(name))
}
fn native(source: &Path, frames: &Path) -> Result<()> {
    let s = history::read_saved(source)?;
    if s.replay_version == REPLAY_VERSION
        || s.recordings.is_empty()
        || s.stats.runs.is_empty()
        || cached(source, &s.stats).is_some()
    {
        return Ok(());
    }
    let volumes = s
        .recordings
        .iter()
        .map(|v| volume(frames, v))
        .collect::<Result<Vec<_>>>()?;
    let mut digest = Sha256::new();
    stamp(source, &mut digest)?;
    for p in &volumes {
        stamp(p, &mut digest)?;
    }
    let mut current = Stats::configured();
    crate::replay::run_files(&volumes, &mut current, &mut background_progress, None)?;
    if !compatible(&s.stats, &current) {
        return Ok(());
    }
    let mut check = Sha256::new();
    stamp(source, &mut check)?;
    for p in &volumes {
        stamp(p, &mut check)?;
    }
    if digest.finalize() != check.finalize() {
        return Ok(());
    }
    let dest = destination(source).ok_or("缺少历史目录")?;
    restore_exclusions(&s.stats, &mut current);
    history::persist(&dest, &current, &s.recordings)
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn volume_list_is_local_and_exact() {
        let root = Path::new("frames");
        assert_eq!(
            volume(root, "frames_0169882700200600_321_000001.jsonl.gz")
                .unwrap()
                .parent(),
            Some(root)
        );
        for n in [
            "../x",
            "frames_1/2_3_4.jsonl.gz",
            "frames_1_2_3.jsonl.gz:ads",
            "frames_1_2_3_4.jsonl.gz",
            "frames_1_0_.jsonl.gz",
        ] {
            assert!(volume(root, n).is_err())
        }
    }
    #[test]
    fn cached_history_requires_all_frames_and_stable_run_ids() -> Result<()> {
        let base = std::env::temp_dir().join(crate::account::random()?);
        let source = base.join("session-1-10.json");
        let mut old = Stats {
            frames: 100,
            client: 5,
            ..Default::default()
        };
        old.runs.push(crate::ledger::Segment {
            start: 124.,
            last: 231.,
            active: 100.,
            ..Default::default()
        });
        history::persist(&source, &old, &[])?;
        let dest = destination(&source).unwrap();
        let mut changed = old.clone();
        changed.frames -= 1;
        history::persist(&dest, &changed, &[])?;
        assert!(cached(&source, &old).is_none());
        changed.frames += 1;
        changed.runs[0].indices.push(1);
        history::persist(&dest, &changed, &[])?;
        assert!(cached(&source, &old).is_none());
        changed.runs[0].indices.clear();
        changed.runs[0].start += 0.001;
        assert!(!compatible(&old, &changed));
        changed.runs[0].start = old.runs[0].start;
        changed.runs[0].mesos = 75;
        changed.runs[0].excluded = Some(Default::default());
        history::persist(&dest, &changed, &[])?;
        let hit = cached(&source, &old).unwrap();
        assert_eq!(hit.runs[0].mesos, 75);
        assert!(hit.runs[0].excluded.is_none());
        let mut snapshot = crate::ledger::Exclusions::default();
        snapshot.used.insert(2_000_000);
        old.runs[0].excluded = Some(snapshot);
        let hit = cached(&source, &old).unwrap();
        assert!(hit.runs[0]
            .excluded
            .as_ref()
            .unwrap()
            .used
            .contains(&2_000_000));
        assert_eq!(history::read_saved(&source)?.stats.runs[0].mesos, 0);
        fs::remove_dir_all(base)?;
        Ok(())
    }
    #[test]
    fn legacy_rollover_invalidates_replay_marker() -> Result<()> {
        let root = std::env::temp_dir().join(crate::account::random()?);
        let dir = root.join("frames");
        fs::create_dir_all(&dir)?;
        fs::write(root.join("history.sqlite"), b"test")?;
        let old = legacy_key(&root)?;
        fs::write(dir.join("frames_1.jsonl.gz"), b"new")?;
        assert_ne!(legacy_key(&root)?, old);
        fs::write(root.join("history.sqlite-wal"), b"test")?;
        assert!(legacy_key(&root).is_err());
        fs::remove_dir_all(root)?;
        Ok(())
    }
    #[test]
    fn existing_legacy_archive_when_requested() -> Result<()> {
        let Some(old) = std::env::var_os("ONEBANANA_LEGACY_REPLAY_DIR") else {
            return Ok(());
        };
        let base = std::env::temp_dir().join(crate::account::random()?);
        let old = Path::new(&old);
        let key = legacy_key(old)?;
        run(&base, old)?;
        let saved = base.join("history/repaired-auto.json");
        assert!(!history::repaired(&saved)?.is_empty());
        let time = fs::metadata(&saved)?.modified()?;
        run(&base, old)?;
        assert_eq!(fs::metadata(saved)?.modified()?, time);
        assert_eq!(legacy_key(old)?, key);
        fs::remove_dir_all(base)?;
        Ok(())
    }
}
