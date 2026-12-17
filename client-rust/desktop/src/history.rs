//! Local summaries. Actor metadata stays in an optional Windows-protected
//! field. Neither packets nor screen data enter this file.
use crate::{business::Stats, Result, REPLAY_VERSION};
use std::{
    fs::{self, File},
    io::{BufWriter, Read, Write},
    path::{Path, PathBuf},
    time::{Duration, Instant},
};
#[derive(serde::Deserialize)]
pub(crate) struct Saved {
    pub replay_version: String,
    pub stats: Stats,
    #[serde(default)]
    pub recordings: Vec<String>,
    #[serde(default)]
    protected: Option<String>,
    #[serde(skip)]
    restart: Option<crate::grind_restart::Resume>,
    #[serde(default)]
    repaired: Vec<serde_json::Value>,
}
pub fn save(dir: &Path, stats: &Stats, recordings: &[String]) -> Result<PathBuf> {
    let file = dir.join(format!(
        "session-{}-{}.json",
        crate::now(),
        std::process::id()
    ));
    persist(&file, stats, recordings)?;
    Ok(file)
}
// Both capture paths keep at most one pending snapshot. If disk stalls,
// coalesce changes into the next checkpoint instead of blocking packet reads.
pub struct Recovery {
    file: PathBuf,
    next: Instant,
    frames: u64,
    worker: Option<std::thread::JoinHandle<Option<(u64, usize)>>>,
    committed: usize,
    retry: Option<Instant>,
    extra: PathBuf,
    prior: Vec<String>,
    guard: Option<File>,
    resumed_at: Option<f64>,
    errors: u64,
}
impl Recovery {
    pub fn new(dir: &Path, extra: &Path) -> Self {
        Self {
            file: dir.join(format!(
                "recovery-{}-{}.json",
                std::process::id(),
                crate::now()
            )),
            next: Instant::now() + Duration::from_secs(10),
            committed: 0,
            retry: None,
            extra: extra.to_owned(),
            prior: Vec::new(),
            guard: None,
            resumed_at: None,
            frames: 0,
            worker: None,
            errors: 0,
        }
    }
    // The CLI and imported histories never claim a desktop checkpoint.
    pub(crate) fn restarted_at(&self) -> Option<f64> {
        self.resumed_at
    }
    pub fn attach(&mut self, stats: &mut Stats, now: f64) -> Result<bool> {
        let dir = self.file.parent().ok_or("历史目录不存在")?;
        fs::create_dir_all(dir)?;
        let lock = File::options()
            .write(true)
            .create(true)
            .truncate(false)
            .open(dir.join("desktop.lock"))?;
        lock.try_lock()?;
        self.guard = Some(lock);
        let candidate = dir
            .read_dir()?
            .flatten()
            .filter(|e| e.file_type().is_ok_and(|t| t.is_file()))
            .map(|e| e.path())
            .filter(|p| {
                p.file_name()
                    .and_then(|v| v.to_str())
                    .is_some_and(|n| n.starts_with("recovery-") && n.ends_with(".json"))
            })
            .max_by_key(|p| p.metadata().and_then(|m| m.modified()).ok());
        let Some(path) = candidate else {
            return Ok(false);
        };
        let Ok(mut saved) = read_saved(&path) else {
            return Ok(false);
        };
        saved.stats.rules = stats.rules.clone();
        let resumed_at = saved.restart.as_ref().map(|v| v.saved);
        let Some((done, queued)) = saved.restart.and_then(|r| r.restore(&mut saved.stats, now))
        else {
            return Ok(false);
        };
        saved.stats.towns = std::mem::take(&mut stats.towns);
        saved.stats.priced_finds = std::mem::take(&mut stats.priced_finds);
        *stats = saved.stats;
        self.prior = saved.recordings;
        self.file = path;
        // A crash can occur after the file rename and before the outbox
        // write. Replay only the uncertain suffix. Receipts deduplicate it.
        self.resumed_at = resumed_at;
        self.committed = queued;
        self.frames = stats.frames;
        visible(&self.file, Some(done));
        Ok(true)
    }
    pub fn handoff(&mut self, stats: &Stats, t: f64, recordings: &[String]) -> Result<bool> {
        if self.guard.is_none() {
            return Ok(false);
        }
        self.collect();
        let mut saved = stats.clone();
        let Some(open) = crate::grind_restart::Resume::prepare(&mut saved, t, self.committed)
        else {
            return Ok(false);
        };
        let completed = saved.runs.len();
        saved.control("end", t);
        let files = self.volumes(recordings);
        persist_checkpoint(&self.file, &saved, &files, Some(open))?;
        visible(&self.file, Some(completed));
        if self.flush(stats).is_err() {
            // The durable checkpoint retains the pending suffix for retry.
            self.errors += 1;
        }
        Ok(true)
    }
    pub fn volumes(&self, current: &[String]) -> Vec<String> {
        self.prior.iter().chain(current).cloned().collect()
    }
    fn collect(&mut self) {
        if let Some(w) = self.worker.take() {
            if let Ok(Some((n, committed))) = w.join() {
                self.frames = n;
                self.committed = committed
            } else {
                self.retry = Some(Instant::now() + Duration::from_secs(10));
                self.errors += 1
            }
        }
    }
    pub fn poll(&mut self, now: Instant, stats: &Stats, t: f64) {
        if self.worker.as_ref().is_some_and(|w| !w.is_finished()) {
            return;
        }
        self.collect();
        if self.retry.is_some_and(|until| now < until) {
            return;
        }
        self.retry = None;
        let first = self.committed;
        if stats.runs.len() == first {
            // Pause, disconnect and resume can all occur with no new frames.
            if now < self.next
                || (stats.frames == self.frames
                    && (self.guard.is_none()
                        || !stats
                            .ledgers
                            .values()
                            .any(|l| !l.pending_parts().is_empty())))
            {
                return;
            }
        }
        self.next = now + Duration::from_secs(10);
        let file = self.file.clone();
        let extra = self.extra.clone();
        let mut saved = stats.clone();
        let desktop = self.guard.is_some();
        let recordings = self.prior.clone();
        match std::thread::Builder::new()
            .name("history-save".into())
            .spawn(move || {
                // Publish only completed runs. The recovery snapshot also contains
                // a provisional end for any active run, solely for crash recovery.
                let completed = saved.runs.len();
                let restart = if desktop {
                    crate::grind_restart::Resume::prepare(&mut saved, t, first)
                } else {
                    None
                };
                saved.control("end", t);
                if persist_checkpoint(&file, &saved, &recordings, restart).is_err() {
                    persist(&file, &saved, &recordings).ok()?;
                }
                visible(&file, Some(completed));
                saved.runs.truncate(completed);
                publish(saved, &extra, first).ok()
            }) {
            Ok(w) => self.worker = Some(w),
            Err(_) => {
                self.retry = Some(self.next);
                self.errors += 1;
            }
        }
    }
    pub fn flush(&mut self, stats: &Stats) -> Result<()> {
        self.collect();
        if stats.runs.len() > self.committed {
            self.committed = publish(stats.clone(), &self.extra, self.committed)?.1;
        }
        Ok(())
    }
    pub fn errors(&self) -> u64 {
        self.errors
    }
    // Only discard the last known good checkpoint after the final save.
    pub fn complete(mut self) -> u64 {
        self.collect();
        if self.frames > 0 && fs::remove_file(&self.file).is_err() {
            self.errors += 1
        }
        self.errors
    }
}
impl Drop for Recovery {
    fn drop(&mut self) {
        self.collect();
        visible(&self.file, None);
    }
}
// A worker can finish more than one run on map changes and timeout. Only
// queue the new suffix once it has a durable local snapshot. Both queue
// writers use stable identities so retrying a partial write is idempotent.
fn publish(mut saved: Stats, extra: &Path, first: usize) -> Result<(u64, usize)> {
    let n = saved.runs.len();
    if first < n {
        saved.runs.drain(..first);
        if saved.rules.upload && crate::settings::current().upload {
            let prices = crate::prices::Book::load();
            for event in crate::evidence::uploads(&saved, &prices) {
                crate::sync::enqueue_extra(extra, &event, crate::now())?;
            }
            if extra.ends_with("outbox/statistics") {
                crate::grind_cloud::finished(&saved)?;
            }
        }
    }
    Ok((saved.frames, n))
}
static VISIBLE: std::sync::Mutex<Vec<(PathBuf, usize)>> = std::sync::Mutex::new(Vec::new());
fn visible(path: &Path, limit: Option<usize>) {
    let mut files = VISIBLE.lock().unwrap();
    files.retain(|(p, _)| p != path);
    if let Some(n) = limit {
        files.push((path.to_owned(), n));
    }
}
pub fn completed(path: &Path) -> Result<Stats> {
    let mut s = stats(path)?;
    if let Some((_, n)) = VISIBLE.lock().unwrap().iter().find(|(p, _)| p == path) {
        s.runs.truncate(*n);
    }
    Ok(s)
}
pub(crate) fn persist(file: &Path, stats: &Stats, recordings: &[String]) -> Result<()> {
    persist_checkpoint(file, stats, recordings, None)
}
fn persist_checkpoint(
    file: &Path,
    stats: &Stats,
    recordings: &[String],
    restart: Option<crate::grind_restart::Resume>,
) -> Result<()> {
    let required = restart.is_some();
    let protected = match crate::grind_restart::seal(stats, restart) {
        Err(e) if required => return Err(e),
        other => other.unwrap_or_default(),
    };
    fs::create_dir_all(file.parent().ok_or("缺少历史目录")?)?;
    let temp = file.with_extension(format!("{}.part", crate::account::random()?));
    #[derive(serde::Serialize)]
    struct Summary<'a> {
        replay_version: &'static str,
        stats: &'a Stats,
        #[serde(skip_serializing_if = "<[String]>::is_empty")]
        recordings: &'a [String],
        #[serde(skip_serializing_if = "Option::is_none")]
        protected: Option<String>,
    }
    let mut f = BufWriter::with_capacity(64 * 1024, File::create_new(&temp)?);
    let result = (|| -> Result<()> {
        serde_json::to_writer(
            &mut f,
            &Summary {
                replay_version: REPLAY_VERSION,
                stats,
                recordings,
                protected,
            },
        )?;
        f.flush()?;
        f.get_ref().sync_all()?;
        drop(f);
        fs::rename(&temp, file)?;
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(temp);
    }
    result
}
pub fn repaired(path: &Path) -> Result<Vec<serde_json::Value>> {
    #[derive(serde::Deserialize)]
    struct Repaired {
        repaired: Vec<serde_json::Value>,
    }
    let file = File::open(path)?;
    if file.metadata()?.len() > 64 * 1024 * 1024 {
        return Err("摘要过大".into());
    }
    let mut rows: Repaired =
        serde_json::from_reader(std::io::BufReader::new(file.take(64 * 1024 * 1024)))?;
    for row in &mut rows.repaired {
        if let Some(o) = row.as_object_mut() {
            if let Some(mut chart) = o
                .remove("rebuilt")
                .and_then(|mut replay| replay.get_mut("chart").map(serde_json::Value::take))
            {
                if chart["status"] == "verified" && chart["timeline"].is_object() {
                    for key in ["timeline", "rate_history", "net_per_hour"] {
                        if !chart[key].is_null() {
                            o.insert(key.into(), chart[key].take());
                        }
                    }
                }
            }
            o.remove("rebuilt_parts");
        }
    }
    Ok(rows.repaired)
}
// Older summaries remain usable even when their recordings are unavailable.
// Rebuilding from raw frames always uses the current accounting rules.
const READABLE_VERSIONS: &[&str] = &[
    "r24-2026-12-15",
    "r25-2026-12-15",
    "r26-2026-12-15",
    "r27-2026-12-15",
    "r28-2026-12-15",
    "r29-2026-12-15",
    "r30-2026-12-15",
    "r31-2026-12-16",
    "r32-2026-12-16",
    "r33-2026-12-16",
];
pub(crate) fn read_saved(path: &Path) -> Result<Saved> {
    let mut buf = Vec::new();
    File::open(path)?
        .take(64 * 1024 * 1024 + 1)
        .read_to_end(&mut buf)?;
    if buf.len() > 64 * 1024 * 1024 {
        return Err("摘要过大".into());
    }
    let mut data: Saved = serde_json::from_slice(&buf)?;
    if data.replay_version != REPLAY_VERSION
        && !READABLE_VERSIONS.contains(&data.replay_version.as_str())
    {
        return Err("摘要版本不同，请用录像重算".into());
    }
    if let Some(v) = data.protected.take() {
        data.restart = crate::grind_restart::open(&mut data.stats, &v)
            .ok()
            .flatten();
    }
    Ok(data)
}
pub fn stats(path: &Path) -> Result<Stats> {
    let data = read_saved(path)?;
    if data.replay_version != REPLAY_VERSION {
        if let Some(updated) = crate::rebuild::cached(path, &data.stats) {
            return Ok(updated);
        }
    }
    Ok(data.stats)
}
pub fn load(path: &Path) -> Result<(Stats, String)> {
    let data = read_saved(path)?;
    let mut text = String::new();
    if !data.repaired.is_empty() {
        use std::fmt::Write;
        let _ = write!(
            text,
            "旧库修复结果    {} 场（下方录像汇总单独计算）\r\n",
            data.repaired.len()
        );
        for row in data.repaired {
            let name = row["character"]["name"].as_str().unwrap_or("角色未知");
            let job = row["job_name"].as_str().unwrap_or("职业未知");
            let name_map = row["map_name"]
                .as_str()
                .map(str::to_owned)
                .unwrap_or_else(|| row["map_id"].to_string());
            let candidate = &row["rebuilt"];
            let exp = row["legacy_comparison"]
                .get("exp_net")
                .or_else(|| candidate.get("exp_net"))
                .unwrap_or(&candidate["exp"]);
            let state = if !candidate.is_object() {
                "保留原记录"
            } else if row["review_only"] == true {
                "仅供核对"
            } else if *exp == row["exp"]
                && ["mesos", "kills"].iter().all(|&k| candidate[k] == row[k])
            {
                "三项一致"
            } else {
                "重算有差异"
            };
            let _=write!(text,"{name}    {job}    {name_map}    {state}\r\n原场次    经验 {}    金币 {}    击杀 {}    重估净收益 {}\r\n",row["exp"],row["mesos"],row["kills"],row["net"]);
            if let Some(status) = candidate["chart"]["status"].as_str() {
                let reason = match status {
                    "verified" => "按录像和本次估价重绘",
                    "accounting" => "统计口径不同，保留旧曲线",
                    "clock" | "segments" => "有效时长或分段不同，保留旧曲线",
                    "drops" | "loot" => "掉落明细不同，保留旧曲线",
                    "consumables" => "消耗明细不同，保留旧曲线",
                    _ => "估价明细待核对，保留旧曲线",
                };
                let _ = write!(
                    text,
                    "收益曲线    {reason}    录像重算净收益 {}（单独核对）\r\n",
                    candidate["chart"]["net"]
                );
                if let Some(active) = candidate["chart"]["pre_r7_clock"]["active"].as_f64() {
                    let _ = write!(
                        text,
                        "按 r7 之前的暂停时钟核对，有效时长 {active:.3} 秒\r\n"
                    );
                }
                if let Some(n) = candidate["chart"]["r5_pet_control"]["matched"].as_u64() {
                    let _ = write!(
                        text,
                        "按 r5 旧映射核对消耗一致，新映射另确认宠物用药 {n} 次\r\n"
                    );
                }
            }
            if let Some(notes) = row["replay_notes"].as_array() {
                let _ = write!(
                    text,
                    "核对提示    {}\r\n",
                    notes
                        .iter()
                        .filter_map(serde_json::Value::as_str)
                        .collect::<Vec<_>>()
                        .join(" · ")
                );
            }
            if let Some(v) = row.get("segment_check") {
                let _ = write!(
                    text,
                    "旧分段核对    同级经验增加 {}    计入 {} 次    重叠未计 {} 次（仅供参考）\r\n",
                    v["xp"], v["events"], v["ambiguous"]
                );
            }
            if let Some(v) = row.get("connection_check") {
                let _=write!(text,"起点连接核对    同级经验 {}    金币增加 {}    估算击杀 {}    排除其他连接 {} 次（不可累加）\r\n",v["xp"],v["mesos"],v["estimated_kills"],v["other_events"]);
            }
            if let Some(parts) = row["rebuilt_parts"].as_array() {
                for (i, p) in parts.iter().enumerate() {
                    let _ = write!(
                        text,
                        "分段 {}    地图 {}    经验 {}    金币 {}    击杀 {}\r\n",
                        i + 1,
                        p["map"],
                        p["exp"],
                        p["mesos"],
                        p["kills"]
                    );
                }
            }
            if let Some(d) = row["replay_delta"].as_object() {
                let _ = write!(
                    text,
                    "差额（重算减原场次）    经验 {}    金币 {}    击杀 {}\r\n",
                    d["exp"], d["mesos"], d["kills"]
                );
            }
            if matches!(state, "重算有差异" | "仅供核对") {
                let _ = write!(
                    text,
                    "重算值    经验 {}    金币 {}    击杀 {}\r\n",
                    exp, candidate["mesos"], candidate["kills"]
                );
            }
        }
        text.push_str("\r\n录像重算\r\n");
    }
    Ok((data.stats, text))
}
#[test]
fn ended_runs_commit_before_shutdown_and_no_frame_is_needed_to_end() -> Result<()> {
    let dir = std::env::temp_dir().join(crate::account::random()?);
    let mut recovery = Recovery::new(&dir, &dir.join("statistics"));
    let now = Instant::now();
    let mut s = Stats {
        frames: 200,
        ..Default::default()
    };
    s.runs.push(crate::ledger::Segment {
        start: 14.,
        last: 25.,
        ..Default::default()
    });
    recovery.poll(now, &s, 25.);
    recovery.collect();
    assert_eq!(completed(&recovery.file)?.runs.len(), 1);
    assert_eq!(recovery.committed, 1);
    recovery.poll(now, &s, 26.);
    assert!(recovery.worker.is_none());
    s.runs.push(crate::ledger::Segment {
        start: 44.,
        last: 55.,
        ..Default::default()
    });
    recovery.poll(now, &s, 55.);
    recovery.collect();
    assert_eq!(recovery.committed, 2);
    assert_eq!(completed(&recovery.file)?.runs.len(), 2);
    recovery.flush(&s)?;
    assert_eq!(recovery.complete(), 0);
    fs::remove_dir_all(dir)?;
    Ok(())
}
#[test]
fn update_handoff_keeps_one_open_run_and_never_revives_a_manual_pause() -> Result<()> {
    use crate::ledger::Event;
    for manual in [false, true] {
        let dir = std::env::temp_dir().join(crate::account::random()?);
        let extra = dir.join("statistics");
        let mut s = Stats {
            frames: 300,
            ..Default::default()
        };
        let mut old = Recovery::new(&dir, &extra);
        assert!(!old.attach(&mut s, 120.)?);
        let actor = Some(776655);
        s.account(actor, 120., Event::Map(100, true));
        for t in 121..=125 {
            s.account(actor, t as f64, Event::Gain(100));
        }
        assert_eq!(s.phase(actor), Some(true));
        if manual {
            s.control("pause", 126.);
        }
        assert!(old.handoff(&s, 127., &["frames_1_1_1.jsonl.gz".into()])?);
        assert_eq!(completed(&old.file)?.runs.len(), 0);
        assert!(!fs::read_to_string(&old.file)?.contains("776655"));
        let mut next = Recovery::new(&dir, &extra);
        let mut restored = Stats::default();
        assert!(next.attach(&mut restored, 130.).is_err());
        drop(old);
        assert!(next.attach(&mut restored, 130.)?);
        assert_eq!(next.restarted_at(), Some(127.));
        assert_eq!(restored.phase(actor), Some(false));
        assert_eq!(
            restored.pause_reason(actor),
            Some(if manual { "manual" } else { "disconnect" })
        );
        assert_eq!(next.volumes(&[]), ["frames_1_1_1.jsonl.gz"]);
        restored.account(actor, 131., Event::Map(100, true));
        for t in 132..=136 {
            restored.account(actor, t as f64, Event::Gain(100));
        }
        restored.control("end", 137.);
        assert_eq!(restored.runs.len(), 1);
        assert_eq!(restored.runs[0].exp, if manual { 500 } else { 1000 });
        assert_eq!(next.complete(), 0);
        fs::remove_dir_all(dir)?;
    }
    Ok(())
}
#[test]
fn interrupted_checkpoint_retries_only_unqueued_runs_and_keeps_mixed_owners() -> Result<()> {
    use crate::ledger::Event;
    let dir = std::env::temp_dir().join(crate::account::random()?);
    let extra = dir.join("statistics");
    let mut s = Stats {
        frames: 50,
        ..Default::default()
    };
    let mut old = Recovery::new(&dir, &extra);
    assert!(!old.attach(&mut s, 110.)?);
    for id in [44, 45] {
        s.runs.push(crate::ledger::Segment {
            actor: Some(id),
            start: 94.,
            last: 100.,
            ..Default::default()
        });
    }
    old.committed = 1;
    for owner in [20, u64::MAX] {
        s.account(Some(owner), 120., Event::Map(100, true));
        for n in 121..=125 {
            s.account(Some(owner), n as f64, Event::Gain(100));
        }
    }
    let meta = crate::grind_restart::Resume::prepare(&mut s, 126., old.committed).unwrap();
    s.control("end", 126.);
    persist_checkpoint(&old.file, &s, &[], Some(meta))?;
    drop(old); // Crashed after saving, before publishing the second run.
    let mut next = Recovery::new(&dir, &extra);
    let mut restored = Stats::default();
    assert!(next.attach(&mut restored, 130.)?);
    assert_eq!(next.committed, 1);
    assert_eq!(restored.runs.len(), 3);
    assert_eq!(restored.runs[2].actor, None);
    assert_eq!(restored.runs[2].exp, 500);
    assert_eq!(restored.phase(Some(20)), Some(false));
    assert_eq!(restored.phase(Some(u64::MAX)), None);
    let tick = Instant::now();
    next.poll(tick, &restored, 132.);
    next.collect();
    assert_eq!(next.committed, 3);
    restored.control("resume", 133.);
    restored.control("pause", 134.);
    next.poll(tick + Duration::from_secs(11), &restored, 143.);
    next.collect();
    drop(next);
    let mut final_reader = Recovery::new(&dir, &extra);
    let mut latest = Stats::default();
    assert!(final_reader.attach(&mut latest, 145.)?);
    assert_eq!(latest.pause_reason(Some(20)), Some("manual"));
    assert_eq!(final_reader.committed, 3);
    assert_eq!(latest.runs.len(), 3);
    assert_eq!(final_reader.complete(), 0);
    fs::remove_dir_all(dir)?;
    Ok(())
}
#[test]
fn previous_desktop_summaries_when_requested() -> Result<()> {
    let Some(dir) = std::env::var_os("ONEBANANA_SUMMARY_FIXTURES") else {
        return Ok(());
    };
    let mut count = 0;
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        if !entry.file_type()?.is_file() || path.extension().is_none_or(|e| e != "json") {
            continue;
        }
        let original = fs::read(&path)?;
        let summary = read_saved(&path)?;
        let raw: serde_json::Value = serde_json::from_slice(&original)?;
        assert_eq!(raw["stats"]["frames"], summary.stats.frames);
        assert_eq!(
            raw["stats"]["runs"].as_array().map_or(0, Vec::len),
            summary.stats.runs.len()
        );
        assert!(original == fs::read(&path)?);
        count += 1;
    }
    assert!(count > 0);
    eprintln!("read-only desktop summaries verified={count}");
    Ok(())
}
#[test]
fn local_summary_without_identity() -> Result<()> {
    let dir = std::env::temp_dir().join(format!(
        "cw-summary-{}-{}",
        std::process::id(),
        crate::now()
    ));
    fs::create_dir(&dir)?;
    let mut s = Stats::default();
    s.account(Some(123456789), 0., crate::ledger::Event::Map(5, true));
    s.frames = 42;
    s.loot.insert(2000000, 10);
    let path = save(&dir, &s, &[])?;
    let mut recovery = Recovery::new(&dir, &dir.join("statistics"));
    let now = Instant::now();
    recovery.poll(now, &s, 1.);
    assert!(recovery.worker.is_none());
    recovery.poll(now + Duration::from_secs(31), &s, 1.);
    recovery.collect();
    assert_eq!(load(&recovery.file)?.0.frames, 42);
    recovery.poll(now + Duration::from_secs(62), &s, 2.);
    assert!(recovery.worker.is_none());
    s.frames = 43;
    recovery.poll(now + Duration::from_secs(93), &s, 3.);
    recovery.collect();
    assert_eq!(load(&recovery.file)?.0.frames, 43);
    assert_eq!(recovery.complete(), 0);
    let (t, extra) = load(&path)?;
    assert!(extra.is_empty());
    assert_eq!((t.frames, t.loot[&2000000]), (42, 10));
    let mut summary: serde_json::Value = serde_json::from_slice(&fs::read(&path)?)?;
    let revision = |v: &str| {
        v.split_once('-')
            .unwrap()
            .0
            .strip_prefix('r')
            .unwrap()
            .parse::<u32>()
            .unwrap()
    };
    assert_eq!(
        revision(READABLE_VERSIONS.last().unwrap()) + 1,
        revision(REPLAY_VERSION),
        "Check migration of summaries from the preceding release"
    );
    for version in READABLE_VERSIONS.iter().copied().chain([REPLAY_VERSION]) {
        summary["replay_version"] = version.into();
        fs::write(&path, serde_json::to_vec(&summary)?)?;
        assert_eq!(stats(&path)?.loot[&2000000], 10);
    }
    summary["replay_version"] = "r999-unknown".into();
    fs::write(&path, serde_json::to_vec(&summary)?)?;
    assert!(stats(&path).is_err());
    assert!(!fs::read_to_string(&path)?.contains("123456789"));
    // Repaired archives can exceed the size limit of a single upload.
    let large = serde_json::json!({"repaired":[{"exp":100,"rebuilt":{},"rebuilt_parts":["x".repeat(5*1024*1024)]}]});
    fs::write(&path, serde_json::to_vec(&large)?)?;
    assert_eq!(repaired(&path)?, vec![serde_json::json!({"exp":100})]);
    fs::remove_file(path)?;
    fs::remove_dir(dir)?;
    Ok(())
}
