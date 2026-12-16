//! Per-capture local summaries only. No identities, packet bodies or screen data.
use crate::{business::Stats, Result, REPLAY_VERSION};
use std::{
    fs::{self, File},
    io::{BufWriter, Read, Write},
    path::{Path, PathBuf},
    time::{Duration, Instant},
};
#[derive(serde::Deserialize)]
struct Saved {
    replay_version: String,
    stats: Stats,
    #[serde(default)]
    repaired: Vec<serde_json::Value>,
}
pub fn save(dir: &Path, stats: &Stats) -> Result<PathBuf> {
    let file = dir.join(format!(
        "session-{}-{}.json",
        crate::now(),
        std::process::id()
    ));
    persist(&file, stats)?;
    // Only a final, successfully saved capture can enter account history.
    crate::grind_cloud::finished(stats);
    Ok(file)
}
// Both capture paths keep at most one pending snapshot. If disk stalls,
// coalesce changes into the next checkpoint instead of blocking packet reads.
pub struct Recovery {
    file: PathBuf,
    next: Instant,
    frames: u64,
    worker: Option<std::thread::JoinHandle<Option<u64>>>,
    errors: u64,
}
impl Recovery {
    pub fn new(dir: &Path) -> Self {
        Self {
            file: dir.join(format!(
                "recovery-{}-{}.json",
                std::process::id(),
                crate::now()
            )),
            next: Instant::now() + Duration::from_secs(30),
            frames: 0,
            worker: None,
            errors: 0,
        }
    }
    fn collect(&mut self) {
        if let Some(w) = self.worker.take() {
            if let Ok(Some(n)) = w.join() {
                self.frames = n
            } else {
                self.errors += 1
            }
        }
    }
    pub fn poll(&mut self, now: Instant, stats: &Stats, t: f64) {
        if now < self.next {
            return;
        }
        if self.worker.as_ref().is_some_and(|w| !w.is_finished()) {
            self.next = now + Duration::from_secs(1);
            return;
        }
        self.collect();
        self.next = now + Duration::from_secs(30);
        if stats.frames == self.frames {
            return;
        }
        let file = self.file.clone();
        let mut saved = stats.clone();
        match std::thread::Builder::new()
            .name("history-save".into())
            .spawn(move || {
                saved.control("end", t);
                persist(&file, &saved).ok().map(|_| saved.frames)
            }) {
            Ok(w) => self.worker = Some(w),
            Err(_) => self.errors += 1,
        }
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
        self.collect()
    }
}
fn persist(file: &Path, stats: &Stats) -> Result<()> {
    fs::create_dir_all(file.parent().ok_or("缺少历史目录")?)?;
    let temp = file.with_extension("part");
    #[derive(serde::Serialize)]
    struct Summary<'a> {
        replay_version: &'static str,
        stats: &'a Stats,
    }
    let mut f = BufWriter::with_capacity(64 * 1024, File::create_new(&temp)?);
    let result = (|| -> Result<()> {
        serde_json::to_writer(
            &mut f,
            &Summary {
                replay_version: REPLAY_VERSION,
                stats,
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
            o.remove("rebuilt");
            o.remove("rebuilt_parts");
        }
    }
    Ok(rows.repaired)
}
fn read_saved(path: &Path) -> Result<Saved> {
    let mut buf = Vec::new();
    File::open(path)?
        .take(64 * 1024 * 1024 + 1)
        .read_to_end(&mut buf)?;
    if buf.len() > 64 * 1024 * 1024 {
        return Err("摘要过大".into());
    }
    let data: Saved = serde_json::from_slice(&buf)?;
    if data.replay_version != REPLAY_VERSION
        && !matches!(
            data.replay_version.as_str(),
            "r24-2026-12-15"
                | "r25-2026-12-15"
                | "r26-2026-12-15"
                | "r27-2026-12-15"
                | "r28-2026-12-15"
                | "r29-2026-12-15"
        )
    {
        return Err("摘要版本不同，请用录像重算".into());
    }
    Ok(data)
}
pub fn stats(path: &Path) -> Result<Stats> {
    Ok(read_saved(path)?.stats)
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
    let path = save(&dir, &s)?;
    let mut recovery = Recovery::new(&dir);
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
    assert!(!fs::read_to_string(&path)?.contains("123456789"));
    // Repaired archives can exceed the size limit of a single upload.
    let large = serde_json::json!({"repaired":[{"exp":100,"rebuilt":{},"rebuilt_parts":["x".repeat(5*1024*1024)]}]});
    fs::write(&path, serde_json::to_vec(&large)?)?;
    assert_eq!(repaired(&path)?, vec![serde_json::json!({"exp":100})]);
    fs::remove_file(path)?;
    fs::remove_dir(dir)?;
    Ok(())
}
