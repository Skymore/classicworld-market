//! Per-capture local summaries only. No identities, packet bodies or screen data.
use crate::{business::Stats, Result, REPLAY_VERSION};
use std::{
    fs::{self, File},
    io::{Read, Write},
    path::{Path, PathBuf},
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
    Ok(file)
}
pub fn checkpoint(path: &Path, stats: &Stats, t: f64) -> Result<()> {
    let mut saved = stats.clone();
    saved.control("end", t);
    persist(path, &saved)
}
fn persist(file: &Path, stats: &Stats) -> Result<()> {
    fs::create_dir_all(file.parent().ok_or("缺少历史目录")?)?;
    let temp = file.with_extension("part");
    let mut f = File::create_new(&temp)?;
    let data = serde_json::json!({"replay_version":REPLAY_VERSION,"stats":stats});
    f.write_all(&serde_json::to_vec(&data)?)?;
    f.sync_all()?;
    drop(f);
    fs::rename(temp, file)?;
    Ok(())
}
pub fn load(path: &Path) -> Result<(Stats, String)> {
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
            "r24-2026-12-15" | "r25-2026-12-15" | "r26-2026-12-15"
        )
    {
        return Err("摘要版本不同，请用录像重算".into());
    }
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
            let state = if !candidate.is_object() {
                "保留原记录"
            } else if ["exp", "mesos", "kills"]
                .iter()
                .all(|&k| candidate[k] == row[k])
            {
                "三项一致"
            } else {
                "重算有差异"
            };
            let _=write!(text,"{name}    {job}    {name_map}    {state}\r\n原场次    经验 {}    金币 {}    击杀 {}    重估净收益 {}\r\n",row["exp"],row["mesos"],row["kills"],row["net"]);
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
            if state == "重算有差异" {
                let _ = write!(
                    text,
                    "重算值    经验 {}    金币 {}    击杀 {}\r\n",
                    candidate["exp"], candidate["mesos"], candidate["kills"]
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
    checkpoint(&path, &s, 1.)?;
    let (t, extra) = load(&path)?;
    assert!(extra.is_empty());
    assert_eq!((t.frames, t.loot[&2000000]), (42, 10));
    assert!(!fs::read_to_string(&path)?.contains("123456789"));
    fs::remove_file(path)?;
    fs::remove_dir(dir)?;
    Ok(())
}
