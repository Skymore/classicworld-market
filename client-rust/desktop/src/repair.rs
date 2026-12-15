//! Read-only reconciliation. Rebuild ordered recordings, preserve the original
//! run IDs and intervals, and never add an ambiguous or overlapping interval.
use crate::{
    business::{self, State, Stats},
    prices::Book,
    Result,
};
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, HashMap},
    fs,
    io::Write,
    path::{Path, PathBuf},
};
const JOBS: &[(u16, &str)] = include!(concat!(env!("OUT_DIR"), "/jobs.rs"));
#[derive(Default)]
pub struct Index {
    gaps: Vec<f64>,
    rejected: [u64; 5],
    sessions: HashMap<String, (u32, String, u16)>,
    spans: HashMap<u32, (f64, f64)>,
    starts: Vec<(f64, usize, String)>,
    ends: Vec<(f64, usize, f64)>,
    evidence: HashMap<usize, Option<Facts>>,
}
#[derive(Clone)]
struct Facts {
    actor: u32,
    key: String,
    job: u16,
    level: u8,
    map: u32,
}
impl Index {
    fn new(rows: &[Value]) -> Self {
        let mut ix = Self::default();
        for (i, r) in rows.iter().enumerate() {
            let (Some(a), Some(b)) = (r["started_at"].as_f64(), r["ended_at"].as_f64()) else {
                continue;
            };
            if a <= 0. || b < a {
                continue;
            }
            let key = match &r["character"]["key"] {
                Value::String(v) => v.clone(),
                Value::Number(n) => n.to_string(),
                _ => String::new(),
            };
            ix.starts.push((a, i, key));
            ix.ends.push((b, i, a));
        }
        ix.starts.sort_by(|a, b| a.0.total_cmp(&b.0));
        ix.ends.sort_by(|a, b| b.0.total_cmp(&a.0));
        ix
    }
    pub fn gap(&mut self, t: f64, reason: usize) {
        self.rejected[reason] += 1;
        if self.gaps.last() != Some(&t) {
            self.gaps.push(t)
        }
    }
    pub fn snapshot(&mut self, name: &str, d: &[u8]) {
        self.sessions.remove(name);
        if business::book_shift(d).is_none() {
            return;
        }
        let actor = business::word(d, 158);
        let raw = d[170..183].split(|c| *c == 0).next().unwrap_or_default();
        let Ok(key) = std::str::from_utf8(raw) else {
            return;
        };
        if actor == 0 || key.chars().any(char::is_control) {
            return;
        }
        let key = if key.is_empty() {
            actor.to_string()
        } else {
            key.to_owned()
        };
        if self.sessions.len() >= 4096 {
            self.sessions.clear()
        }
        self.sessions
            .insert(name.to_owned(), (actor, key, business::short(d, 201)));
    }
    pub fn observe(&mut self, name: &str, st: &State, t: f64) {
        let Some((actor, key, job)) = self.sessions.get(name) else {
            return;
        };
        if st.actor != Some(*actor) {
            return;
        }
        let Some((_, map)) = st.location else { return };
        let span = self.spans.entry(*actor).or_insert((t, t));
        span.0 = span.0.min(t);
        span.1 = span.1.max(t);
        let start = self.starts.partition_point(|r| r.0 < t - 0.002);
        for (time, i, k) in &self.starts[start..] {
            if *time > t + 0.002 {
                break;
            }
            if !k.is_empty() && k != key && *k != actor.to_string() {
                continue;
            }
            self.evidence
                .entry(*i)
                .and_modify(|v| {
                    if v.as_ref()
                        .is_some_and(|f| f.actor != *actor || f.key != *key)
                    {
                        *v = None
                    }
                })
                .or_insert_with(|| {
                    Some(Facts {
                        actor: *actor,
                        key: key.clone(),
                        level: st.level,
                        job: *job,
                        map,
                    })
                });
        }
    }
    pub fn advance(&mut self, stats: &mut Stats, t: f64) {
        while self.ends.last().is_some_and(|r| r.0 <= t) {
            let (end, i, start) = self.ends.pop().unwrap();
            if let Some(Some(f)) = self.evidence.get(&i) {
                stats.end_saved(f.actor, start, end)
            }
        }
    }
}
fn files(folder: &Path) -> Result<Vec<PathBuf>> {
    let mut rows = BTreeMap::new();
    if !folder.try_exists()? {
        return Ok(vec![]);
    }
    for x in fs::read_dir(folder)? {
        let e = x?;
        if !e.file_type()?.is_file() {
            continue;
        }
        let name = e.file_name();
        let Some(n) = name.to_str() else { continue };
        let base = n.strip_suffix(".gz").unwrap_or(n);
        if base.starts_with("frames_")
            && base.ends_with(".jsonl")
            && (n == base || !rows.contains_key(base))
        {
            rows.insert(base.to_owned(), e.path());
        }
    }
    Ok(rows.into_values().collect())
}
#[derive(Default, serde::Serialize)]
struct Report {
    files: usize,
    frames: u64,
    rejected: u64,
    history: usize,
    matched: usize,
    restored: usize,
    rebuilt: usize,
    repriced: usize,
    gear_rows: u64,
    gear_total: f64,
    gear_recent: u64,
    gear_combined: u64,
    gear_near: u64,
    unpriced: u64,
    uncovered: usize,
    rejected_reasons: [u64; 5],
    rejected_shops: u64,
    missing_candidate: usize,
    multiple: usize,
    split: usize,
    incomplete: usize,
    boundary: usize,
    duplicate: usize,
    equal_totals: usize,
}
fn item_id(v: &Value) -> Option<u32> {
    u32::try_from(v["item_id"].as_u64()?).ok()
}
fn reprice(r: &mut Value, book: &Book, report: &mut Report) {
    let mut loot = r["item_value"].as_f64().unwrap_or(0.);
    let mut cost = r["consume_cost"].as_f64().unwrap_or(0.);
    let mut basic = 0.;
    for (key, ex, field, qty, total, used) in [
        ("loot", "loot", "value", "quantity", &mut loot, false),
        ("consumables", "used", "cost", "used", &mut cost, true),
    ] {
        let excluded = r["excluded"][ex].as_array().cloned().unwrap_or_default();
        let Some(list) = r[key].as_array_mut().filter(|l| !l.is_empty()) else {
            continue;
        };
        *total = 0.;
        for row in list {
            let Some(id) = item_id(row) else {
                *total += row[field].as_f64().unwrap_or(0.);
                continue;
            };
            if row["excluded"] == true
                || excluded.contains(&json!(id))
                || book
                    .rules
                    .override_for(id, used)
                    .is_some_and(|v| v.1 == "不计入")
            {
                row[field] = 0.into();
                row["excluded"] = true.into();
                continue;
            }
            let gear = !used && id / 1000000 == 1;
            let specialized = gear.then(|| book.legacy(id, row)).flatten();
            if let Some((v, label)) = specialized {
                report.gear_rows += 1;
                report.gear_total += v;
                match label {
                    "同属性成交中位" => report.gear_recent += 1,
                    "同属性成交加在售" => report.gear_combined += 1,
                    "相近属性" => report.gear_near += 1,
                    _ => {}
                }
            }
            let unit = book
                .rules
                .override_for(id, used)
                .or(specialized)
                .or_else(|| {
                    if gear
                        && (!row["stats"].is_array()
                            || row.get("remaining_upgrades").is_some_and(Value::is_null))
                    {
                        return None;
                    }
                    book.price(id, used).map(|p| (p, "通用估值"))
                });
            if let (Some((v, label)), Some(n)) = (unit, row[qty].as_u64()) {
                row[field] = json!(v * n as f64);
                if !used {
                    row["unit"] = json!(v);
                    row["basis"] = label.into();
                    row["priced"] = true.into()
                }
            } else {
                report.unpriced += 1
            }
            let value = row[field].as_f64().unwrap_or(0.);
            *total += value;
            if !used
                && (matches!(id / 10000, 200..=202 | 401 | 402) || matches!(id / 1000, 4000 | 4004))
            {
                basic += value
            }
        }
    }
    let hours = r["active_seconds"].as_f64().unwrap_or(0.) / 3600.;
    let net = r["mesos"].as_f64().unwrap_or(0.) + loot
        - cost
        - if book.rules.count_mesos_spent {
            r["mesos_spent"].as_f64().unwrap_or(0.)
        } else {
            0.
        };
    for (k, v) in [
        ("item_value", loot),
        ("consume_cost", cost),
        ("basic_value", basic),
        ("net", net),
    ] {
        r[k] = json!(v.round_ties_even() as i64)
    }
    if hours > 0. {
        r["net_per_hour"] = json!(net / hours)
    }
    if book.rules.performance.enabled {
        r["points"] = json!(book.rules.performance.points(
            r["exp"].as_u64().unwrap_or(0),
            r["mesos"].as_u64().unwrap_or(0),
            loot,
            basic,
            cost,
            hours * 3600.
        ));
    }
    r["repriced"] = crate::REPLAY_VERSION.into();
    report.repriced += 1
}
fn restore(row: &mut Value, f: &Facts) -> bool {
    let mut changed = false;
    if row["character"]["key"].is_null() || row["character"]["key"] == "" {
        row["character"] = json!({"key":f.key,"name":f.key,"level":f.level,"job":f.job});
        changed = true
    }
    if row["job_name"].is_null() {
        row["job_name"] = JOBS
            .iter()
            .find(|e| e.0 == f.job)
            .map_or_else(|| format!("职业 {}", f.job), |e| e.1.to_owned())
            .into();
        changed = true
    }
    for k in ["level", "level_start"] {
        if row[k].as_u64().unwrap_or(0) == 0 {
            row[k] = f.level.into();
            changed = true
        }
    }
    if row["map_id"].is_null() {
        row["map_id"] = f.map.into();
        changed = true
    }
    let start = row["started_at"].as_f64().unwrap_or_default();
    if let Some(parts) = row["segments"].as_array_mut() {
        for p in parts {
            if p.is_object()
                && p["map_id"].is_null()
                && p["started_at"]
                    .as_f64()
                    .is_some_and(|v| (v - start).abs() <= 0.002)
            {
                p["map_id"] = f.map.into();
                changed = true
            }
        }
    }
    changed
}
fn reconcile(rows: &mut [Value], index: &Index, s: &Stats, book: &Book, report: &mut Report) {
    let mut taken = std::collections::HashSet::new();
    for (i, r) in rows.iter_mut().enumerate() {
        let (Some(start), Some(end)) = (r["started_at"].as_f64(), r["ended_at"].as_f64()) else {
            continue;
        };
        if start <= 0. || start >= end || r["status"].as_str().is_some_and(|v| v != "ended") {
            continue;
        }
        if let Some(Some(f)) = index.evidence.get(&i) {
            report.matched += 1;
            if restore(r, f) {
                report.restored += 1
            }
            let covered = index
                .spans
                .get(&f.actor)
                .is_some_and(|&(a, b)| a <= start && b >= end);
            let mut matches: Vec<_> = s
                .runs
                .iter()
                .enumerate()
                .filter(|(_, x)| {
                    x.actor == Some(f.actor) && x.start >= start - 5. && x.start < end - 1.
                })
                .collect();
            matches.sort_by(|a, b| a.1.start.total_cmp(&b.1.start));
            if let Some(&(_, head)) = matches.first() {
                if !covered || index.gaps.iter().any(|t| *t >= start && *t <= end) {
                    report.incomplete += 1
                } else if (head.start - start).abs() > 5.
                    || matches
                        .iter()
                        .any(|(_, x)| x.last > end + 10. || x.last < x.start)
                {
                    report.boundary += 1
                } else if matches.windows(2).any(|w| {
                    let (a, b) = (w[0].1, w[1].1);
                    a.chain.is_none()
                        || a.chain != b.chain
                        || b.start <= start + 5.
                        || a.last > b.start
                }) {
                    report.multiple += 1
                } else if matches.iter().any(|(n, _)| taken.contains(n)) {
                    report.duplicate += 1
                } else {
                    taken.extend(matches.iter().map(|(n, _)| *n));
                    let mut run = head.clone();
                    if matches.len() > 1 {
                        let pieces: Vec<_> = matches.iter().map(|(_, x)| *x).collect();
                        for next in &pieces[1..] {
                            run.absorb(next);
                        }
                        run.map = pieces
                            .iter()
                            .max_by(|a, b| a.active.total_cmp(&b.active))
                            .and_then(|x| x.map);
                        r["rebuilt_parts"] = json!(pieces);
                        report.split += 1;
                    }
                    if [("exp", run.exp), ("mesos", run.mesos), ("kills", run.kills)]
                        .iter()
                        .all(|(k, n)| r[*k].as_u64() == Some(*n))
                    {
                        report.equal_totals += 1
                    }
                    // Keep original evidence and exclusions even for a covered
                    // interval. A changed total is reviewable, not silently added.
                    r["rebuilt"] = json!(run);
                    report.rebuilt += 1;
                }
            } else {
                report.missing_candidate += 1
            }
        }
        let mut times = Vec::<(u32, f64)>::new();
        if let Some(parts) = r["segments"].as_array_mut() {
            for p in parts {
                if let Some(id) = p["map_id"].as_u64().and_then(|x| u32::try_from(x).ok()) {
                    let dt = p["active_seconds"].as_f64().unwrap_or(0.);
                    if let Some(x) = times.iter_mut().find(|x| x.0 == id) {
                        x.1 += dt
                    } else {
                        times.push((id, dt))
                    }
                    if let Some(v) = book.maps.get(&id).and_then(|m| m["name"].as_str()) {
                        p["map_name"] = v.into()
                    }
                }
            }
        }
        if let Some((id, _)) = times.into_iter().rev().max_by(|a, b| a.1.total_cmp(&b.1)) {
            if r["map_id"] != id {
                r["map_id"] = id.into();
                r["map_name"] = Value::Null
            }
        }
        if let Some(v) = r["map_id"]
            .as_u64()
            .and_then(|id| book.maps.get(&(id as u32)))
            .and_then(|m| m["name"].as_str())
        {
            r["map_name"] = v.into()
        }
        reprice(r, book, report);
    }
    report.uncovered = rows.len() - report.rebuilt;
}
pub fn process(db: &Path, save: bool, mut progress: impl FnMut(String) -> bool) -> Result<String> {
    let base = db.parent().ok_or("历史目录缺失")?;
    let mut rows = crate::legacy::rows(db)?;
    if rows.is_empty() {
        return Err("历史库为空".into());
    }
    let mut index = Index::new(&rows);
    let prices = base.join("prices.json");
    let book = if prices.try_exists()? {
        serde_json::from_value(crate::sync::read(&prices)?)?
    } else {
        Book::load()
    };
    let paths = files(&base.join("frames"))?;
    let mut stats = Stats::configured();
    crate::replay::run_files(&paths, &mut stats, &mut progress, Some(&mut index))?;
    let mut report = Report {
        history: rows.len(),
        frames: stats.frames,
        rejected: stats.rejected,
        rejected_reasons: index.rejected,
        rejected_shops: stats.rejected.saturating_sub(index.rejected.iter().sum()),
        files: paths.len(),
        ..Default::default()
    };
    reconcile(&mut rows, &index, &stats, &book, &mut report);
    if !save {
        return Ok(serde_json::to_string(&report)?);
    }
    if !progress("正在写入独立修复结果".into()) {
        return Err("已取消".into());
    }
    let dir = crate::home()?.join("history");
    fs::create_dir_all(&dir)?;
    let dest = dir.join(format!(
        "repaired-{}-{}.json",
        crate::now(),
        std::process::id()
    ));
    let temp = dest.with_extension("part");
    let mut f = fs::File::create_new(&temp)?;
    let result = (|| -> Result<()> {
        let out = json!({"replay_version":crate::REPLAY_VERSION,"report":report,"repaired":rows,"stats":stats});
        let data = serde_json::to_vec(&out)?;
        if data.len() > 64 * 1024 * 1024 {
            return Err("修复结果超过本机摘要上限".into());
        }
        f.write_all(&data)?;
        f.sync_all()?;
        fs::hard_link(&temp, &dest)?;
        Ok(())
    })();
    drop(f);
    let _ = fs::remove_file(temp);
    result?;
    Ok(format!("历史 {} 场    起点匹配 {}    补全 {}    可重算 {}    三项一致 {}    保留原边界 {}\r\n装备按属性估价 {} 行    录像 {} 份    跳过 {} 条\r\n已保存 {}",
        rows.len(),report.matched,report.restored,report.rebuilt,report.equal_totals,report.uncovered,report.gear_rows,report.files,report.rejected,dest.display()))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn strict_start_evidence_and_preserved_exclusions() {
        let mut rows = vec![
            json!({"started_at":10.0,"ended_at":100,"status":"ended","character":{},"exp":10,"mesos":1000,"mesos_spent":200,"active_seconds":90,"excluded":{"loot":[2020027]},"loot":[{"item_id":2020027,"quantity":5}],"consumables":[{"item_id":2020027,"used":1}],"segments":[{"started_at":10,"active_seconds":90}]}),
            json!({"started_at":10.0,"ended_at":100,"character":{"key":"Different"},"exp":30}),
        ];
        let mut ix = Index::new(&rows);
        let mut data = [0u8; 512];
        data[19] = 1;
        data[158] = 22;
        data[170] = b'A';
        data[197] = 30;
        data[201] = 100;
        ix.snapshot("s", &data);
        let mut st = State::default();
        st.actor = Some(22);
        st.level = 30;
        st.location = Some((1, 42));
        ix.observe("s", &st, 9.997);
        assert!(ix.evidence.is_empty());
        ix.observe("s", &st, 10.001);
        ix.observe("s", &st, 101.);
        assert_eq!(ix.evidence.len(), 1);
        let mut report = Report::default();
        let mut s = Stats::configured();
        s.runs.push(crate::ledger::Segment {
            actor: Some(22),
            start: 10.,
            last: 99.,
            exp: 17,
            ..Default::default()
        });
        let old = rows.clone();
        reconcile(&mut rows, &ix, &s, &Book::default(), &mut report);
        assert_eq!((report.restored, report.rebuilt), (1, 1));
        let r = &rows[0];
        assert_eq!(r["character"]["key"], "A");
        assert_eq!(r["segments"][0]["map_id"], 42);
        assert_eq!(r["exp"], 10);
        assert_eq!(r["rebuilt"]["exp"], 17);
        assert_eq!(r["net"], 50);
        assert_eq!(r["loot"][0]["value"], 0);
        assert_eq!(rows[1]["character"]["key"], "Different");
        let mut rows = old.clone();
        ix.gap(15., 0);
        reconcile(&mut rows, &ix, &s, &Book::default(), &mut Report::default());
        assert!(rows[0]["rebuilt"].is_null());
        ix.gaps.clear();
        s.runs.push(s.runs[0].clone());
        let mut rows = old;
        reconcile(&mut rows, &ix, &s, &Book::default(), &mut Report::default());
        assert!(rows[0]["rebuilt"].is_null());
        for r in &mut s.runs {
            r.chain = Some(9);
        }
        s.runs[0].last = 49.;
        s.runs[1].start = 50.;
        let mut report = Report::default();
        reconcile(&mut rows, &ix, &s, &Book::default(), &mut report);
        assert_eq!(report.split, 1);
        assert_eq!(rows[0]["rebuilt"]["exp"], 34);
        assert_eq!(rows[0]["rebuilt_parts"].as_array().unwrap().len(), 2);
        assert_eq!(rows[0]["exp"], 10);
    }
    #[test]
    fn interrupted_recording_and_compressed_duplicates() -> Result<()> {
        let dir =
            std::env::temp_dir().join(format!("cw-repair-{}-{}", std::process::id(), crate::now()));
        fs::create_dir(&dir)?;
        let a = dir.join("frames_01.jsonl");
        let other = dir.join("frames_01.jsonl.gz");
        let b = dir.join("frames_02.jsonl");
        fs::write(&other, b"unused")?;
        let mut corrupt = vec![0u8; 3_196_986];
        corrupt.push(10);
        corrupt.extend_from_slice(
            br#"{"t":1,"s":"a","h":"0100"}
"#,
        );
        fs::write(&a, corrupt)?;
        fs::write(
            &b,
            br#"{"t":2,"s":"a","h":"0100"}
{"t":3"#,
        )?;
        let paths = files(&dir)?;
        assert_eq!(paths.len(), 2);
        let mut stats = Stats::configured();
        crate::replay::run_files(&paths, &mut stats, &mut |_| true, None)?;
        assert_eq!((stats.frames, stats.rejected), (2, 2));
        for p in [a, b, other] {
            fs::remove_file(p)?
        }
        fs::remove_dir(dir)?;
        Ok(())
    }
}
