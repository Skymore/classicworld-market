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
pub fn load(path: &Path) -> Result<Stats> {
    let mut buf = Vec::new();
    File::open(path)?
        .take(16 * 1024 * 1024 + 1)
        .read_to_end(&mut buf)?;
    if buf.len() > 16 * 1024 * 1024 {
        return Err("摘要过大".into());
    }
    let data: Saved = serde_json::from_slice(&buf)?;
    if data.replay_version != REPLAY_VERSION && data.replay_version != "r24-2026-12-15" {
        return Err("摘要版本不同，请用录像重算".into());
    }
    Ok(data.stats)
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
    let t = load(&path)?;
    assert_eq!((t.frames, t.loot[&2000000]), (42, 10));
    assert!(!fs::read_to_string(&path)?.contains("123456789"));
    fs::remove_file(path)?;
    fs::remove_dir(dir)?;
    Ok(())
}
