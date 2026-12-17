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
mod rechart;
pub(crate) const JOBS: &[(u16, &str)] = include!(concat!(env!("OUT_DIR"), "/jobs.rs"));
#[derive(Default)]
pub struct Index {
    gaps: Vec<f64>,
    rejected: [u64; 5],
    sessions: HashMap<String, (u32, String, u16)>,
    spans: HashMap<u32, (f64, f64)>,
    starts: Vec<(f64, usize, String)>,
    cursor: usize,
    replayed: HashMap<usize, f64>,
    windows: Vec<Window>,
    latest_end: Vec<f64>,
    subtotals: HashMap<usize, Subtotal>,
    connections: HashMap<usize, ConnectionCheck>,
    replay_windows: HashMap<u32, (f64, f64, usize)>,
    ends: Vec<(f64, usize, f64)>,
    evidence: HashMap<usize, Option<Facts>>,
}
// An old summary may end ten minutes after its last active segment.
// These bounded windows provide independent evidence, never a new run.
// Early live Tracker instances were keyed by connection, while history
// only recorded a character. This independent view is not additive. A
// connection can appear in several overlapping rows. Never serialize its ID.
#[derive(Default)]
struct ConnectionCheck {
    session: Option<String>,
    ambiguous: bool,
    xp: u64,
    gains: u64,
    money: u64,
    outside: u64,
}
struct Window {
    row: usize,
    start: f64,
    end: f64,
    map: u32,
}
#[derive(Default)]
struct Subtotal {
    xp: u64,
    gains: u64,
    shared: u64,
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
            // Identity-only repairs do not turn a live record into a
            // ReplayTracker output (see grind_history_repair.apply_identities).
            if r["replay_version"]
                .as_str()
                .is_some_and(|s| s.starts_with('r'))
            {
                ix.replayed.insert(i, b);
            }
            if !ix.replayed.contains_key(&i) && r["gaps"].as_u64().unwrap_or(0) == 0 {
                if let Some(parts) = r["segments"]
                    .as_array()
                    .filter(|v| !v.is_empty() && v.len() <= 128)
                {
                    let mut prior = a - 0.002;
                    let windows = parts
                        .iter()
                        .map(|seg| {
                            let start = seg["started_at"].as_f64()?;
                            let end = start + seg["active_seconds"].as_f64()?;
                            let map = u32::try_from(seg["map_id"].as_u64()?).ok()?;
                            if start < prior || end <= start || end > b + 0.51 {
                                return None;
                            }
                            prior = end;
                            Some(Window {
                                row: i,
                                start,
                                end,
                                map,
                            })
                        })
                        .collect::<Option<Vec<_>>>();
                    if let Some(parts) = windows {
                        // Early estimated-kill runs counted positive gains. Restrict
                        // this diagnostic to one recorded segment, never a chain.
                        if parts.len() == 1
                            && r["kills_estimated"] == true
                            && (parts[0].start - a).abs() <= 0.0005
                        {
                            ix.connections.insert(i, ConnectionCheck::default());
                        }
                        ix.windows.extend(parts)
                    }
                }
            }
            ix.starts.push((a, i, key));
            ix.ends.push((b, i, a));
        }
        ix.windows.sort_by(|a, b| a.start.total_cmp(&b.start));
        let mut longest = 0_f64;
        for w in &ix.windows {
            longest = longest.max(w.end);
            ix.latest_end.push(longest);
        }
        ix.starts.sort_by(|a, b| a.0.total_cmp(&b.0));
        // Frame timestamps have millisecond precision. A persisted end may
        // trail the next record’s first frame within that same millisecond.
        // Flush before that frame, or finish() discards its staged rewards.
        // Require one matching owner and one unambiguous later start.
        let mut keys = vec![""; rows.len()];
        for (_, i, key) in &ix.starts {
            keys[*i] = key
        }
        for (end, i, begin) in &mut ix.ends {
            let key = keys[*i];
            if key.is_empty() {
                continue;
            }
            let at = ix.starts.partition_point(|x| x.0 <= *end - 0.001);
            let mut matches = ix.starts[at..]
                .iter()
                .take_while(|x| x.0 <= *end)
                .filter(|(t, j, k)| *j != *i && *t > *begin && k == key);
            if let Some((start, _, _)) = matches.next().filter(|_| matches.next().is_none()) {
                *end = *start;
            }
        }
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
        // Walk once in chronological order; overlapping gzip files can
        // jump backwards, in which case binary search relocates the cursor.
        let bound = t - 0.002;
        if self.cursor > 0 && self.starts[self.cursor - 1].0 >= bound {
            self.cursor = self.starts.partition_point(|r| r.0 < bound)
        } else {
            while self.starts.get(self.cursor).is_some_and(|r| r.0 < bound) {
                self.cursor += 1;
            }
        }
        for (time, i, k) in &self.starts[self.cursor..] {
            if *time > t + 0.002 {
                break;
            }
            if !k.is_empty() && k != key && *k != actor.to_string() {
                continue;
            }
            if let Some(end) = self.replayed.get(i) {
                self.replay_windows.insert(*actor, (*time, *end, *i));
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
    pub fn record_changes(&mut self, name: &str, st: &State, t: f64, delta: u64, money: u64) {
        let (Some(actor), Some((_, map))) = (st.actor, st.location) else {
            return;
        };
        let lo = self.latest_end.partition_point(|end| *end <= t);
        let mut candidates = self.windows[lo..]
            .iter()
            .take_while(|w| w.start <= t + 0.0005)
            .filter(|w| {
                w.map == map
                    && t < w.end
                    && self
                        .evidence
                        .get(&w.row)
                        .is_some_and(|f| f.as_ref().is_some_and(|f| f.actor == actor))
            })
            .map(|w| (w.row, w.start));
        let mut first = None;
        let mut shared = false;
        for (i, start) in &mut candidates {
            if let Some(c) = self.connections.get_mut(&i) {
                // Require a positive EXP change in the exact starting
                // millisecond. Do not select a session by matching totals.
                if delta > 0 && (t - start).abs() <= 0.0005 {
                    if c.session.as_ref().is_some_and(|old| old != name) {
                        c.ambiguous = true;
                    }
                    c.session.get_or_insert_with(|| name.to_owned());
                }
                if c.session.as_deref() == Some(name) {
                    c.xp = c.xp.saturating_add(delta);
                    c.money = c.money.saturating_add(money);
                    c.gains += u64::from(delta > 0);
                } else if c.session.is_some() {
                    c.outside += 1;
                }
            }
            if delta == 0 {
                continue;
            }
            if let Some(k) = first {
                if !shared {
                    self.subtotals.entry(k).or_default().shared += 1;
                }
                self.subtotals.entry(i).or_default().shared += 1;
                shared = true;
            } else {
                first = Some(i);
            }
        }
        if let Some(i) = first.filter(|_| !shared) {
            let item = self.subtotals.entry(i).or_default();
            item.gains += 1;
            item.xp = item.xp.saturating_add(delta);
        }
    }
    pub fn adoption(&self, name: &str, t: f64) -> Option<u32> {
        let (actor, key, _) = self.sessions.get(name)?;
        let &(a, b, i) = self.replay_windows.get(actor)?;
        let f = self.evidence.get(&i)?.as_ref()?;
        (a < t && t < b && f.actor == *actor && f.key == *key).then_some(*actor)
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
pub(crate) fn files(folder: &Path) -> Result<Vec<PathBuf>> {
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
    aligned_segments: usize,
    manual_bridge_notes: usize,
    before_r7: usize,
    balance_bridge_notes: usize,
    idle_coin_notes: usize,
    review_only: usize,
    overlap_notes: usize,
    estimated_kill_notes: usize,
    bridge_notes: usize,
    inventory_notes: usize,
    charts_rebuilt: usize,
    charts_verified: usize,
    pet_controls: usize,
    clock_controls: usize,
    chart_review: BTreeMap<&'static str, usize>,
}
fn item_id(v: &Value) -> Option<u32> {
    u32::try_from(v["item_id"].as_u64()?).ok()
}
fn reprice(r: &mut Value, book: &Book, report: &mut Report) {
    // ReplayTracker.snapshot: the legacy row (including an empty/missing
    // list before exclusions were introduced) owns its accounting policy.
    // Today's manual prices remain valid but its exclusion toggle does not.
    let original = crate::ledger::Segment {
        excluded: Some(crate::ledger::Exclusions::default()),
        ..Default::default()
    };
    let prices = book.for_record(&original);
    let book = &prices;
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
            if row["excluded"] == true || excluded.contains(&json!(id)) {
                row[field] = 0.into();
                row["excluded"] = true.into();
                continue;
            }
            let gear = !used && id / 1000000 == 1;
            let slots = gear.then(|| book.legacy_slots(id, row)).flatten();
            // grind_replay.reprice_history preserves the recorded amount
            // for equipment that cannot be reconstructed. A generic median
            // would silently discard the original piece-specific value.
            let complete = !gear || (row["stats"].is_array() && slots.is_some());
            let specialized = slots
                .filter(|_| complete)
                .and_then(|n| book.legacy(id, row, n));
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
            let unit = specialized.or_else(|| if complete { book.quote(id, used) } else { None });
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
            if !used && crate::prices::basic_drop(id) {
                basic += value
            }
        }
    }
    let hours = r["active_seconds"].as_f64().unwrap_or(0.) / 3600.;
    let net =
        r["mesos"].as_f64().unwrap_or(0.) + loot - cost - r["mesos_spent"].as_f64().unwrap_or(0.);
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
            r["exp"].as_i64().unwrap_or(0),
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
// r7 introduced snapshot EXP bridging. Only documented legacy revisions
// without an explicit bridge field use the pre-r7 comparison. Keep the
// current replay and reconstructed gross/net totals intact for inspection.
fn predates_exp_bridge(r: &Value) -> bool {
    if r.get("exp_bridged").is_some() {
        return false;
    }
    let Some(version) = r
        .get("replay_version")
        .or_else(|| r.get("identity_replay_version"))
        .and_then(Value::as_str)
    else {
        return false;
    };
    let Some((rev, date)) = version.split_once('-') else {
        return false;
    };
    matches!(rev, "r1" | "r2" | "r3" | "r4" | "r5" | "r6")
        && date.len() == 10
        && date.starts_with("2026-11-")
        && date[8..].parse::<u8>().is_ok_and(|v| (1..=21).contains(&v))
}
fn reconcile(rows: &mut [Value], index: &Index, s: &Stats, book: &Book, report: &mut Report) {
    // Each lookup is limited to one actor and the original time window.
    let mut runs = HashMap::<u32, Vec<_>>::new();
    for (i, x) in s.runs.iter().enumerate() {
        if let Some(actor) = x.actor {
            runs.entry(actor).or_default().push((i, x));
        }
    }
    for group in runs.values_mut() {
        group.sort_by(|a, b| a.1.start.total_cmp(&b.1.start));
    }
    let mut taken = std::collections::HashSet::new();
    for (i, r) in rows.iter_mut().enumerate() {
        if let Some(record) = r.as_object_mut() {
            for key in [
                "rebuilt",
                "rebuilt_parts",
                "replay_notes",
                "replay_status",
                "replay_delta",
                "legacy_comparison",
                "segment_check",
                "connection_check",
                "review_only",
            ] {
                record.remove(key);
            }
        }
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
            let group = runs.get(&f.actor).map_or(&[][..], Vec::as_slice);
            let lo = group.partition_point(|(_, x)| x.start < start - 5.);
            let hi = group.partition_point(|(_, x)| x.start < end - 1.);
            let matches = &group[lo..hi];
            if let Some(&(_, head)) = matches.first() {
                if !covered || index.gaps.iter().any(|t| *t >= start && *t <= end) {
                    report.incomplete += 1
                } else if (head.start - start).abs() > 5.
                    || matches
                        .iter()
                        .any(|(_, x)| x.last > end + 10. || x.last < x.start)
                {
                    r["replay_status"] = "边界不一致".into();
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
                    let mut net = run.net_exp();
                    if run.bridged > 0 && predates_exp_bridge(r) {
                        if let Some(before) = i64::try_from(run.bridged)
                            .ok()
                            .and_then(|n| net.checked_sub(n))
                        {
                            r["legacy_comparison"] = json!({"exp_net":before,"excluded_bridge":run.bridged,"policy":"pre_r7"});
                            report.before_r7 += 1;
                            net = before;
                        }
                    }
                    if r["exp"].as_i64() == Some(net)
                        && [("mesos", run.mesos), ("kills", run.kills)]
                            .iter()
                            .all(|(k, n)| r[*k].as_u64() == Some(*n))
                    {
                        report.equal_totals += 1
                    }
                    // Keep original evidence and exclusions even for a covered
                    // interval. A changed total is reviewable, not silently added.
                    r["rebuilt"] = json!(run);
                    r["rebuilt"]["exp_net"] = run.net_exp().into();
                    report.rebuilt += 1;
                }
            } else {
                r["replay_status"] = "无独立场次".into();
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
                    if let Some(v) = book.map_name(id) {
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
        if let Some(v) = r["map_id"].as_u64().and_then(|id| book.map_name(id as u32)) {
            r["map_name"] = v.into()
        }
        reprice(r, book, report);
    }
    align_and_explain(rows, index, s, report);
    if s.history_charts || !s.totals_only {
        for row in rows.iter_mut().filter(|r| r["rebuilt"].is_object()) {
            rechart::project(row, s, book, report);
        }
    }
    report.uncovered = rows.len() - report.rebuilt;
}
fn difference(row: &Value, report: &mut Report) -> (Option<Value>, Vec<&'static str>) {
    let r = &row["rebuilt"];
    let mut notes = vec![];
    let diff = |new: &str, old: &str| {
        row["legacy_comparison"]
            .get(new)
            .unwrap_or(&r[new])
            .as_i64()?
            .checked_sub(row[old].as_i64()?)
    };
    let (Some(x), Some(m), Some(k)) = (
        diff("exp_net", "exp"),
        diff("mesos", "mesos"),
        diff("kills", "kills"),
    ) else {
        return (None, notes);
    };
    let has = |key: &str, n: i64| {
        r[key]
            .as_array()
            .is_some_and(|list| list.iter().any(|v| v.as_u64() == Some(n.unsigned_abs())))
    };
    let a = row["exp_bridged"].as_u64().unwrap_or_default();
    let b = r["bridged"].as_u64().unwrap_or_default();
    if x != 0 && a != b {
        report.bridge_notes += 1;
        if i128::from(b) - i128::from(a) == i128::from(x) {
            notes.push("经验差额与重连补记差额相同");
        } else {
            notes.push("重连经验补记不同")
        }
    }
    if m > 0 && has("balance_bridges", m) {
        report.inventory_notes += 1;
        report.balance_bridge_notes += 1;
        notes.push("金币差额与重连余额增量相同，缺少逐笔拾取证据");
    } else if m < 0 && has("idle_coins", m) {
        report.idle_coin_notes += 1;
        notes.push("空闲阈值后五秒内有同额金币，旧版检查时机可能不同");
    } else if m != 0 && r["estimated_changes"].as_u64().unwrap_or_default() > 0 {
        report.inventory_notes += 1;
        notes.push("存在背包或余额补记")
    }
    if let (Some(before), Some(after)) = (row["started_at"].as_f64(), r["start"].as_f64()) {
        if (before - after).abs() > 0.005 {
            notes.push("重算与原记录起点不同")
        }
    }
    (Some(json!({"exp":x,"mesos":m,"kills":k})), notes)
}

// Keep the longest prior interval per actor. An overlap with any shorter
// interval also overlaps the longest. Ignore contacts of <= 500 ms.
fn conflicts(spans: &mut [(usize, u32, f64, f64)], n: usize) -> (Vec<bool>, Vec<bool>) {
    spans.sort_unstable_by(|a, b| a.1.cmp(&b.1).then(a.2.total_cmp(&b.2)).then(a.0.cmp(&b.0)));
    let (mut overlap, mut duplicate) = (vec![false; n], vec![false; n]);
    let mut prior: Option<(usize, u32, f64)> = None;
    let mut prev: Option<(usize, u32, f64)> = None;
    for &(id, actor, start, end) in spans.iter() {
        if let Some((i, key, t)) = prev {
            if key == actor && start - t <= 0.002 {
                duplicate[i] = true;
                duplicate[id] = true;
            }
        }
        prev = Some((id, actor, start));
        if end - start <= 0.5 {
            continue;
        }
        if let Some((i, key, t)) = prior {
            if key == actor {
                if t - start > 0.5 {
                    overlap[i] = true;
                    overlap[id] = true;
                }
                if t >= end {
                    continue;
                }
            }
        }
        prior = Some((id, actor, end));
    }
    (overlap, duplicate)
}
// Some pre-split histories ended long after play stopped. A contiguous chain
// can contain a separate complete segment. Never use money or EXP to *select*
// it, and never claim a segment twice, even when old summaries overlap.
fn align_and_explain(rows: &mut [Value], index: &Index, s: &Stats, report: &mut Report) {
    let mut used = std::collections::HashSet::new();
    let mut spans = vec![];
    for (i, row) in rows.iter().enumerate() {
        if let Some(a) = row["rebuilt"]["indices"].as_array() {
            used.extend(a.iter().filter_map(Value::as_u64).map(|k| k as usize));
        }
        if let (Some(Some(f)), Some(a), Some(b)) = (
            index.evidence.get(&i),
            row["started_at"].as_f64(),
            row["ended_at"].as_f64(),
        ) {
            spans.push((i, f.actor, a, b));
        }
    }
    let (overlap, duplicate) = conflicts(&mut spans, rows.len());
    for &(i, actor, start, end) in &spans {
        let row = &mut rows[i];
        let status = row["replay_status"].as_str().unwrap_or_default();
        if matches!(status, "边界不一致" | "无独立场次")
            && row["segments"].as_array().is_some_and(|a| a.len() == 1)
            && index
                .spans
                .get(&actor)
                .is_some_and(|&(a, b)| a <= start && b >= end)
            && !index.gaps.iter().any(|t| *t >= start && *t <= end)
        {
            let seg = &row["segments"][0];
            let mut found = s.segments.iter().enumerate().filter(|(_, x)| {
                x.actor == Some(actor)
                    && (x.start - start).abs() <= 0.002
                    && x.last <= end + 0.5
                    && x.last > x.start
                    && x.map.is_some_and(|id| seg["map_id"] == id)
                    && seg["active_seconds"]
                        .as_f64()
                        .is_some_and(|d| (x.duration() - d).abs() <= 0.51)
            });
            if let Some((k, p)) = found.next().filter(|_| found.next().is_none()) {
                if !duplicate[i] && used.insert(k) {
                    let equal = row["exp"] == p.net_exp()
                        && row["mesos"] == p.mesos
                        && row["kills"] == p.kills;
                    if status == "边界不一致" {
                        report.boundary -= 1
                    } else {
                        report.missing_candidate -= 1
                    }
                    report.aligned_segments += 1;
                    report.rebuilt += 1;
                    report.equal_totals += usize::from(equal);
                    let mut summary = p.clone();
                    summary.track = Default::default();
                    row["rebuilt"] = json!(summary);
                    row["rebuilt"]["active"] = json!(p.duration());
                    row["rebuilt"]["indices"] = json!([k]);
                    row["rebuilt"]["exp_net"] = p.net_exp().into();
                    row["replay_status"] = "按独立分段核对".into();
                }
            }
        }
        let r = &row["rebuilt"];
        let legacy_pause = r["manual_xp"].as_array().is_some_and(|v| !v.is_empty());
        if legacy_pause {
            report.manual_bridge_notes += 1;
        }
        let before_r7 = row["legacy_comparison"]["policy"] == "pre_r7";
        if r.is_object()
            && row["exp"]
                == *row["legacy_comparison"]
                    .get("exp_net")
                    .unwrap_or(&r["exp_net"])
            && row["mesos"] == r["mesos"]
            && row["kills"] == r["kills"]
        {
            if before_r7 {
                row["replay_notes"] = json!([format!(
                    "按 r7 之前规则核对一致，当前规则另含 {} 重连经验",
                    r["bridged"]
                )]);
            } else if legacy_pause {
                row["replay_notes"] =
                    json!(["按旧版规则对照了手动暂停期间的重连经验，新版实时统计不计入"]);
            }
            continue;
        }
        let (delta, mut flags) = difference(row, report);
        if legacy_pause {
            flags.push("旧版重算含手动暂停期间的重连经验");
        }
        if before_r7 {
            flags.push("按 r7 之前规则对照，不含重连补记");
        }
        let mut review_only = false;
        if let Some(status) = row["replay_status"].as_str() {
            flags.push(status)
        }
        if overlap[i] {
            report.overlap_notes += 1;
            review_only = true;
            flags.push("与相邻记录的时间重叠")
        }
        if row["kills_estimated"] == true {
            report.estimated_kill_notes += 1;
            flags.push("原击杀为估算")
        }
        if let (Some(old), Some(new)) = (row["active_seconds"].as_f64(), r["active"].as_f64()) {
            if (old - new).abs() > 1. {
                flags.push("有效时长不同")
            }
        }
        if row["gaps"].as_u64().unwrap_or_default() > 0 {
            review_only = true;
            flags.push("旧记录有采集缺口");
        }
        if review_only && r.is_object() {
            report.review_only += 1;
        }
        if !r.is_object() {
            review_only = true;
        }
        if flags.is_empty() {
            flags.push("原始事件和场次边界待核对")
        }
        let check = index.subtotals.get(&i).map(|e| {
            if e.shared != 0 {
                flags.push("部分经验事件落在多个旧分段，已从核对小计排除");
            }
            let same = e.gains > 0 && e.shared == 0 && row["exp"] == e.xp;
            if same {
                flags.push("分段内同级经验增量与原值相等，仅核对经验");
            }
            json!({"xp":e.xp,"events":e.gains,"ambiguous":e.shared,"same_exp":same})
        });
        // Overlap, dropped frames and elapsed/active-time discrepancies
        // prevent these subtotals from being treated as a replay candidate.
        let connection = index.connections.get(&i).filter(|c| {
            !r.is_object()
                && !duplicate[i]
                && !c.ambiguous
                && c.session.is_some()
                && c.outside > 0
                && !index.gaps.iter().any(|t| *t >= start && *t <= end)
        });
        let connection = connection.map(|c| {
            let same = row["exp"] == c.xp && row["mesos"] == c.money && row["kills"] == c.gains;
            flags.push(if same {
                "仅按起点连接核对，分段经验、金币增量和估算击杀吻合，不作为独立场次"
            } else {
                "同角色出现多条连接，已另列起点连接的小计"
            });
            json!({
                "xp": c.xp, "mesos": c.money, "estimated_kills": c.gains,
                "other_events": c.outside, "same_totals": same
            })
        });
        let notes = json!(flags);
        if let Some(view) = connection {
            row["connection_check"] = view;
        }
        if let Some(check) = check {
            row["segment_check"] = check;
        }
        row["replay_notes"] = notes;
        if let Some(v) = delta {
            row["replay_delta"] = v
        }
        if review_only {
            row["review_only"] = true.into()
        }
    }
}
pub fn process(db: &Path, save: bool, progress: impl FnMut(String) -> bool) -> Result<String> {
    process_at(db, save, None, progress)
}
pub(crate) fn process_at(
    db: &Path,
    save: bool,
    target: Option<&Path>,
    mut progress: impl FnMut(String) -> bool,
) -> Result<String> {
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
    let mut stats = Stats::totals();
    stats.history_charts = rows.iter().any(|r| r["timeline"].is_object());
    stats.towns = book.towns();
    stats.priced_finds = book.priced_finds();
    stats.saved_clock = true;
    std::sync::Arc::make_mut(&mut stats.rules).exclude_enabled = false;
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
    // Only derived charts belong in the historical report. Do not
    // serialize the full replay's transient transaction logs.
    for part in &mut stats.segments {
        part.track = Default::default();
    }
    if !save {
        return Ok(serde_json::to_string(&report)?);
    }
    if !progress("正在写入独立修复结果".into()) {
        return Err("已取消".into());
    }
    let dest = if let Some(p) = target {
        p.to_owned()
    } else {
        crate::home()?.join("history").join(format!(
            "repaired-{}-{}.json",
            crate::now(),
            std::process::id()
        ))
    };
    fs::create_dir_all(dest.parent().ok_or("无效的本机历史目录")?)?;
    let temp = dest.with_extension("part");
    let mut f = fs::File::create_new(&temp)?;
    let result = (|| -> Result<()> {
        // Serialize borrowed fields once. Building a second JSON tree here
        // duplicates all charts and inventories while the original is live.
        #[derive(serde::Serialize)]
        struct Output<'a> {
            replay_version: &'static str,
            report: &'a Report,
            repaired: &'a [Value],
            stats: &'a Stats,
        }
        let data = serde_json::to_vec(&Output {
            replay_version: crate::REPLAY_VERSION,
            report: &report,
            repaired: &rows,
            stats: &stats,
        })?;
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
    Ok(format!("历史 {} 场    起点匹配 {}    补全 {}    有候选 {}    三项一致 {}    差异中仅供核对 {}    无完整候选 {}\r\n装备按属性估价 {} 行    录像 {} 份    跳过 {} 条\r\n重绘收益曲线 {} 场    保留旧曲线另列核对 {} 场\r\n已保存 {}",
        rows.len(),report.matched,report.restored,report.rebuilt,report.equal_totals,report.review_only,report.uncovered,report.gear_rows,report.files,report.rejected,report.charts_verified,report.charts_rebuilt-report.charts_verified,dest.display()))
}

#[cfg(test)]
mod equipment_regression;
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn index_matches_pairwise_for_nested_windows_and_ties() {
        let mut spans = vec![
            (0, 1, 1., 100.),
            (1, 1, 3., 5.),
            (2, 1, 4.5, 7.),
            (3, 1, 7., 7.5),
            (4, 2, 1., 9.),
            (5, 1, 100., 110.),
            (6, 1, 100.001, 100.1),
        ];
        let (overlap, duplicate) = conflicts(&mut spans, 7);
        for &(i, key, a, b) in &spans {
            assert_eq!(
                overlap[i],
                spans
                    .iter()
                    .any(|&(j, k, x, y)| i != j && k == key && b.min(y) - a.max(x) > 0.5)
            );
            assert_eq!(
                duplicate[i],
                spans
                    .iter()
                    .any(|&(j, k, x, _)| i != j && k == key && (x - a).abs() <= 0.002)
            );
        }
    }
    #[test]
    fn unique_session_evidence_does_not_count_as_a_rebuilt_run() {
        let sample = json!({"started_at":10.,"ended_at":700.,"segments":[{"started_at":10.,"active_seconds":50.,"map_id":9}],"kills_estimated":true,"exp":50,"kills":2,"mesos":12,"replay_status":"无独立场次"});
        let mut ix = Index::new(std::slice::from_ref(&sample));
        let mut st = State::default();
        st.actor = Some(1);
        st.location = Some((1, 9));
        for session in ["source", "other"] {
            ix.sessions.insert(session.into(), (1, "same".into(), 10));
            ix.observe(session, &st, 10.);
        }
        ix.record_changes("source", &st, 10., 20, 0);
        ix.record_changes("source", &st, 12., 30, 12);
        ix.record_changes("other", &st, 13., 50, 12);
        ix.record_changes("source", &st, 60., 20, 10);
        let mut rows = vec![sample.clone()];
        let mut report = Report::default();
        align_and_explain(&mut rows, &ix, &Stats::default(), &mut report);
        assert_eq!(rows[0]["connection_check"]["same_totals"], true);
        assert_eq!(rows[0]["connection_check"]["other_events"], 1);
        assert!(!rows[0]["connection_check"].to_string().contains("source"));
        assert_eq!(rows[0]["review_only"], true);
        assert!(rows[0]["rebuilt"].is_null());
        assert_eq!((report.rebuilt, report.equal_totals), (0, 0));
        // Same timestamp and actor on another session: do not guess.
        ix.record_changes("other", &st, 10., 20, 0);
        let mut rows = vec![sample];
        align_and_explain(&mut rows, &ix, &Stats::default(), &mut report);
        assert!(rows[0]["connection_check"].is_null());
    }
    #[test]
    fn segment_evidence_excludes_shared_events_and_wrong_maps() {
        let old = |t: f64| json!({"started_at":t,"ended_at":800.,"segments":[{"started_at":t,"active_seconds":30.,"map_id":5}]});
        let mut ix = Index::new(&[old(10.), old(30.)]);
        ix.sessions.insert("s".into(), (1, "same".into(), 10));
        let mut st = State::default();
        st.actor = Some(1);
        st.location = Some((1, 5));
        st.experience = Some(50);
        for t in [10., 30.] {
            ix.observe("s", &st, t);
            ix.record_changes("s", &st, t, 20, 0);
        }
        ix.record_changes("s", &st, 70., 50, 0);
        st.location = Some((1, 6));
        ix.record_changes("s", &st, 50., 30, 0);
        assert_eq!((ix.subtotals[&0].xp, ix.subtotals[&0].shared), (20, 1));
        assert_eq!((ix.subtotals[&1].xp, ix.subtotals[&1].shared), (0, 1));
    }
    #[test]
    fn identity_repair_is_not_a_tracker_replay() {
        for full in [false, true] {
            let mut row = json!({"started_at":10.,"ended_at":100.,"character":{"key":"actor"},"identity_replay_version":"r4-2026-11-17"});
            if full {
                row["replay_version"] = "r21-2026-12-14".into();
            }
            let mut index = Index::new(&[row]);
            index
                .sessions
                .insert("s".to_owned(), (22, "actor".to_owned(), 10));
            let mut st = State::default();
            st.actor = Some(22);
            st.location = Some((1, 456));
            index.observe("s", &st, 80.);
            index.observe("s", &st, 10.);
            assert_eq!(index.adoption("s", 30.), full.then_some(22));
            assert!(index.adoption("s", 100.).is_none());
            assert!(index.adoption("other", 30.).is_none());
        }
    }
    #[test]
    fn old_bridge_policy_requires_positive_revision_evidence() {
        assert!(predates_exp_bridge(
            &json!({"identity_replay_version":"r4-2026-11-17"})
        ));
        for r in [
            json!({}),
            json!({"identity_replay_version":"0.7.21"}),
            json!({"replay_version":"r7-2026-11-22","identity_replay_version":"r4-2026-11-17"}),
            json!({"replay_version":"r5-2026-11-19","exp_bridged":0}),
        ] {
            assert!(!predates_exp_bridge(&r))
        }
    }
    #[test]
    fn sub_ms_end_is_closed_before_first_frame_only_for_unique_owner() {
        let row = |key: &str, start: f64, end: f64| json!({"character":{"key":key},"started_at":start,"ended_at":end});
        let cut = |key: &str, end: f64, rest: &[Value]| {
            let mut v = vec![row(key, 1., end)];
            v.extend_from_slice(rest);
            Index::new(&v).ends.iter().find(|x| x.1 == 0).unwrap().0
        };
        let next = row("a", 100., 500.);
        let single = std::slice::from_ref(&next);
        assert_eq!(cut("a", 100.00094, single), 100.);
        assert_eq!(cut("b", 100.00094, single), 100.00094);
        assert_eq!(cut("a", 100.002, single), 100.002);
        assert_eq!(cut("a", 100.00094, &[next.clone(), next]), 100.00094);
        assert_eq!(cut("", 100.00094, &[row("", 100., 500.)]), 100.00094);
    }
    #[test]
    fn signed_reconciliation_never_mutates_totals() {
        let mut report = Report::default();
        let row = json!({"exp":500,"mesos":20,"kills":1,"exp_bridged":475,"rebuilt":{"exp_net":25,"mesos":2044,"kills":0,"bridged":0,"balance_bridges":[2024]}});
        let (delta, notes) = difference(&row, &mut report);
        assert_eq!(delta.unwrap(), json!({"exp":-475,"mesos":2024,"kills":-1}));
        assert_eq!(notes.len(), 2);
        assert_eq!((report.bridge_notes, report.balance_bridge_notes), (1, 1));
        assert_eq!(row["exp"], 500);
    }
    #[test]
    fn segment_alignment_requires_unique_continuous_evidence() {
        for (count, gap, duplicate, expected) in [
            (1, false, false, 1),
            (2, false, false, 0),
            (1, true, false, 0),
            (1, false, true, 0),
        ] {
            let mut rows = vec![
                json!({"started_at":10.0,"ended_at":100.0,"exp":12,"mesos":0,"kills":0,"replay_status":"边界不一致","segments":[{"map_id":42,"active_seconds":89}]});
                count
            ];
            let mut ix = Index::new(&rows);
            for i in 0..count {
                ix.evidence.insert(
                    i,
                    Some(Facts {
                        actor: 22,
                        key: "a".into(),
                        job: 100,
                        level: 30,
                        map: 42,
                    }),
                );
            }
            ix.spans.insert(22, (9., 101.));
            if gap {
                ix.gap(50., 0);
            }
            let mut stats = Stats::totals();
            stats.segments = vec![
                crate::ledger::Segment {
                    actor: Some(22),
                    map: Some(42),
                    start: 10.,
                    last: 99.,
                    exp: 12,
                    ..Default::default()
                };
                1 + usize::from(duplicate)
            ];
            let mut report = Report {
                boundary: count,
                ..Default::default()
            };
            align_and_explain(&mut rows, &ix, &stats, &mut report);
            assert_eq!(report.aligned_segments, expected);
            assert_eq!(report.equal_totals, expected);
            assert_eq!(report.boundary, count - expected);
            assert_eq!(rows[0]["exp"], 12);
        }
    }
    #[test]
    fn pre_083_gear_requires_stats_and_evidence_of_remaining_slots() {
        let mut book: Book = serde_json::from_value(json!({"items":{
            "1000001":{"typical": 25.5},
            "1000002":{"typical": 25.5,"upgrades":7}
        }}))
        .unwrap();
        book.rules = Default::default();
        let mut row = json!({"active_seconds":3600,"loot":[
            {"item_id":1000001,"stats":[],"quantity":1,"value":100},
            {"item_id":1000002,"stats":[],"remaining_upgrades":null,"quantity":1,"value":200},
            {"item_id":1000002,"quantity":1,"value":300},
            {"item_id":1000002,"stats":[],"quantity":1,"value":400},
            {"item_id":1000001,"stats":[],"remaining_upgrades":0,"quantity":1,"value":500}
        ]});
        let mut report = Report::default();
        reprice(&mut row, &book, &mut report);
        assert_eq!(report.unpriced, 3);
        for (i, amount) in [100, 200, 300].iter().enumerate() {
            assert_eq!(row["loot"][i]["value"], *amount);
        }
        for i in [3usize, 4] {
            assert_eq!(row["loot"][i]["value"], 25.5);
            assert_eq!(row["loot"][i]["basis"], "成交中位");
        }
        assert_eq!(row["net"], 651);
        assert_eq!(row["net_per_hour"], 651.);
    }
    #[test]
    fn repriced_points_use_signed_experience_after_death() {
        let mut book = Book::default();
        std::sync::Arc::make_mut(&mut book.rules)
            .performance
            .enabled = true;
        let mut row = json!({"exp":-15000,"active_seconds":60});
        reprice(&mut row, &book, &mut Report::default());
        assert_eq!(row["points"], -1.5);
    }
    #[test]
    fn repricing_does_not_apply_later_exclusions_or_erase_recorded_spending() {
        let mut book = Book::default();
        let rules = std::sync::Arc::make_mut(&mut book.rules);
        rules.exclude_enabled = true;
        rules.exclude_loot.insert(2020027);
        rules.count_mesos_spent = false;
        let mut report = Report::default();
        let mut row = json!({"mesos":1000,"mesos_spent":100,"active_seconds":60,"loot":[{"item_id":2020027,"quantity":2}]});
        reprice(&mut row, &book, &mut report);
        assert_eq!(row["net"], 2400);
        assert_eq!(row["item_value"], 1500);
        assert!(book.rules.exclude_enabled);
    }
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
        let mut s = Stats::totals();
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
        let mut stats = Stats::totals();
        crate::replay::run_files(&paths, &mut stats, &mut |_| true, None)?;
        assert_eq!((stats.frames, stats.rejected), (2, 2));
        for p in [a, b, other] {
            fs::remove_file(p)?
        }
        fs::remove_dir(dir)?;
        Ok(())
    }
}
