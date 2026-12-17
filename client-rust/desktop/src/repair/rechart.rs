//! Keep the SQLite chart as written. Repricing a summary without replaying
//! its transactions would leave every historical rate on a different basis.
use super::{item_id, Book, Report, Stats};
use crate::ledger::{Exclusions, Segment};
use serde_json::{json, Value};
use std::collections::BTreeMap;

type Check<T> = std::result::Result<T, &'static str>;

fn exclusions(row: &Value) -> Check<Exclusions> {
    let mut result = Exclusions::default();
    for (section, field, keys) in [
        ("loot", "loot", &mut result.loot),
        ("used", "consumables", &mut result.used),
    ] {
        let list = &row["excluded"][section];
        if !list.is_null() {
            for value in list.as_array().ok_or("exclusions")? {
                keys.insert(
                    value
                        .as_u64()
                        .and_then(|v| u32::try_from(v).ok())
                        .ok_or("exclusions")?,
                );
            }
        }
        for item in row[field].as_array().into_iter().flatten() {
            if item["excluded"] == true {
                keys.insert(item_id(item).ok_or("exclusions")?);
            }
        }
    }
    Ok(result)
}

// Equipment is priced per roll, never by the average for an item ID.
// Require an unambiguous pickup time. Ordinary items combine into one
// stack in Tracker.summarize, and consumed units are priced separately.
type Amounts = BTreeMap<(u32, u64), (u64, f64)>;
fn amounts(row: &Value, key: &str, qty: &str, field: Option<&str>) -> Check<Amounts> {
    let mut values = Amounts::new();
    for item in row[key].as_array().ok_or("missing_items")? {
        let n = item[qty].as_u64().ok_or("missing_items")?;
        let amount = match field {
            Some(k) => item[k]
                .as_f64()
                .filter(|v| *v >= 0.)
                .ok_or("missing_value")?,
            None => 0.,
        };
        if n == 0 && amount == 0. {
            continue;
        }
        let id = item_id(item).ok_or("missing_items")?;
        let piece = if key == "loot" && id / 1_000_000 == 1 {
            item["t"].as_f64().ok_or("missing_piece")?.to_bits()
        } else {
            0
        };
        if values.insert((id, piece), (n, amount)).is_some() {
            return Err("ambiguous_price");
        }
    }
    Ok(values)
}

fn verify(old: &Value, new: &Value) -> Check<()> {
    if old["review_only"] == true
        || old["replay_delta"].is_object()
        || ["exp", "kills", "mesos", "mesos_spent"]
            .into_iter()
            .any(|k| old[k] != new[k])
    {
        return Err("accounting");
    }
    if old["active_seconds"].as_f64() != new["active_seconds"].as_f64()
        || old["started_at"]
            .as_f64()
            .zip(new["started_at"].as_f64())
            .is_none_or(|(a, b)| (a - b).abs() > 0.002)
    {
        return Err("clock");
    }
    let saved = old["segments"].as_array().ok_or("segments")?;
    let current = new["segments"].as_array().ok_or("segments")?;
    if saved.len() != current.len()
        || !saved.iter().zip(current).all(|(a, b)| {
            ["map_id", "exp", "kills", "mesos"]
                .into_iter()
                .all(|k| a[k] == b[k])
                && a["active_seconds"]
                    .as_f64()
                    .zip(b["active_seconds"].as_f64())
                    .is_some_and(|(x, y)| (x - y).abs() <= 0.051)
        })
    {
        return Err("segments");
    }
    for (key, qty, field) in [
        ("drops", "quantity", None),
        ("consumables", "used", Some("cost")),
        ("loot", "quantity", Some("value")),
    ] {
        let a = amounts(old, key, qty, field)?;
        let b = amounts(new, key, qty, field)?;
        if a.len() != b.len()
            || a.iter()
                .any(|(k, v)| b.get(k).is_none_or(|other| other.0 != v.0))
        {
            return Err(key);
        }
        if a != b {
            return Err("prices");
        }
    }
    // Python rounded the public totals once; the rate uses the unrounded
    // amount and the actual active duration, including fractional seconds.
    if ["net", "basic_value", "item_value", "consume_cost"]
        .into_iter()
        .any(|k| {
            old[k]
                .as_f64()
                .zip(new[k].as_f64())
                .is_none_or(|(a, b)| a != b.round_ties_even())
        })
    {
        return Err("totals");
    }
    Ok(())
}

// r5 did not translate unmarked client indexes. Only count a comparison
// when removing the individually matched pet receipts accounts for every
// per-item difference, not just the same total number of consumables.
fn pet_control(old: &Value, run: &Segment, stats: &Stats) -> Option<Value> {
    let mut legacy = run.consumption.clone();
    let mut receipts = BTreeMap::<u32, u64>::new();
    for i in &run.indices {
        if let Some(items) = stats.unmarked_pet_uses.get(i) {
            for (&item, &quantity) in items {
                let n = legacy.get_mut(&item)?;
                *n = n.checked_sub(quantity)?;
                *receipts.entry(item).or_default() += quantity;
            }
        }
    }
    if receipts.is_empty() {
        return None;
    }
    legacy.retain(|_, n| *n > 0);
    let saved = amounts(old, "consumables", "used", None).ok()?;
    if legacy.len() != saved.len()
        || !legacy
            .iter()
            .all(|(&id, &n)| saved.get(&(id, 0)) == Some(&(n, 0.)))
    {
        return None;
    }
    Some(json!({"matched":receipts.values().sum::<u64>(), "by_item":receipts}))
}

// Pre-r7 saves kept the clock at full precision in rate_history, but
// rounded frame timestamps down to milliseconds. Recover each pause from
// measured (wall - run time) changes only if every interval has its own
// timestamp. No income or XP samples are inputs to this reconstruction.
fn prior_clock(old: &Value, run: &Segment, stats: &Stats, book: &Book) -> Option<Value> {
    if !super::predates_exp_bridge(old) || run.indices.is_empty() || run.indices.len() > 128 {
        return None;
    }
    let start = old["started_at"].as_f64()?;
    let rates = old["rate_history"].as_array()?;
    let mut previous = (start, start);
    let mut pairs = Vec::new();
    for r in rates {
        let pair = (r["t"].as_f64()?, r["clock"].as_f64()?);
        if pair.0 <= previous.0 || pair.1 <= previous.1 || pair.1 < pair.0 {
            return None;
        }
        previous = pair;
        pairs.push(pair);
    }
    let &(to, end) = pairs.last()?;
    let active = to - start;
    if (start - run.start).abs() > 0.002
        || active < 60.
        || old["active_seconds"].as_f64()? != active.round_ties_even()
        || (end - stats.segments.get(*run.indices.last()?)?.last).abs() > 0.002
    {
        return None;
    }
    let mut segments = Vec::new();
    let mut removed = 0u64;
    let mut gone = 0.;
    for &i in &run.indices {
        let mut part = stats.segments.get(i)?.clone();
        removed = removed.checked_add(part.track.remove_legacy_bridges()?)?;
        if let Some(prior) = segments.last_mut() {
            let prior: &mut Segment = prior;
            let &(elapsed, wall) = pairs
                .iter()
                .find(|(_, wall)| *wall >= part.start - 0.002 && *wall <= part.last + 0.002)?;
            let cumulative = wall - elapsed;
            if cumulative <= gone || part.start <= prior.last {
                return None;
            }
            let stop = part.start - (cumulative - gone);
            // A disconnect could precede the next complete map by many
            // seconds. Without a reconnect bridge, admit only sub-ms drift.
            if stop <= prior.start || ((stop - prior.last).abs() > 0.002 && prior.bridged == 0) {
                return None;
            }
            prior.last = stop;
            gone = cumulative;
        } else {
            part.start = start;
        }
        segments.push(part);
    }
    if removed != run.bridged || (gone - (end - to)).abs() > 0.002 {
        return None;
    }
    segments.last_mut()?.last = end;
    let parts = segments
        .iter()
        .map(|p| (p, p.duration()))
        .collect::<Vec<_>>();
    if (parts.iter().map(|p| p.1).sum::<f64>() - active).abs() > 0.002 {
        return None;
    }
    let shadow = Segment {
        start,
        last: end,
        active,
        excluded: run.excluded.clone(),
        ..Default::default()
    };
    let mut data = json!({});
    crate::timeline::fill(&mut data, &shadow, &parts, book, false, end);
    // Rounded wall labels are an independent check of the rebuilt axis.
    // Do not publish a candidate where a pause could fall in multiple slots.
    if old["timeline"]["times"] != data["timeline"]["times"] {
        return None;
    }
    Some(json!({"active":active,"excluded_bridge":removed,"exp":data["timeline"]["exp"].take()}))
}

pub(super) fn project(row: &mut Value, stats: &Stats, book: &Book, report: &mut Report) {
    if !row["timeline"].is_object() {
        return;
    }
    let Ok(mut run) = serde_json::from_value::<Segment>(row["rebuilt"].clone()) else {
        return;
    };
    let Ok(ignore) = exclusions(row) else { return };
    run.excluded = Some(ignore);
    if run.active <= 0.
        || run.indices.is_empty()
        || !run.indices.iter().all(|&i| stats.segments.get(i).is_some())
    {
        return;
    }
    let mut new = crate::details::row(&run, stats, book, "ended", None, run.last);
    if !new["timeline"].is_object() {
        return;
    }
    let audit = match verify(row, &new) {
        Ok(()) => {
            report.charts_verified += 1;
            "verified"
        }
        Err(reason) => {
            *report.chart_review.entry(reason).or_default() += 1;
            reason
        }
    };
    report.charts_rebuilt += 1;
    // The original remains on the row. Only a verified candidate replaces
    // its chart in the read-only view. Keep conflicting results reviewable.
    let mut projection = json!({"status":audit});
    if audit != "verified" {
        if let Some(clock) = prior_clock(row, &run, stats, book) {
            projection["pre_r7_clock"] = clock;
            report.clock_controls += 1;
        }
        if let Some(control) = pet_control(row, &run, stats) {
            projection["r5_pet_control"] = control;
            report.pet_controls += 1;
        }
    }
    for key in [
        "timeline",
        "rate_history",
        "net",
        "item_value",
        "basic_value",
        "consume_cost",
        "net_per_hour",
    ] {
        projection[key] = new[key].take();
    }
    row["rebuilt"]["chart"] = projection;
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ledger::Event;

    #[test]
    fn legacy_clock_uses_only_time_coordinates_and_known_bridges() {
        let mut first = Segment {
            start: 100.,
            last: 160.9,
            bridged: 400,
            ..Default::default()
        };
        first.track.push(104., Event::Gain(10));
        first.track.push(160.9, Event::Gain(400));
        first.track.replay_bridges.push((160.9, 400));
        let mut second = Segment {
            start: 181.,
            last: 260.,
            ..Default::default()
        };
        second.track.push(190., Event::Gain(10));
        let stats = Stats {
            segments: vec![first, second],
            ..Default::default()
        };
        let run = Segment {
            start: 100.,
            last: 260.,
            active: 139.9,
            bridged: 400,
            indices: vec![0, 1],
            ..Default::default()
        };
        let mut old = json!({"started_at":100,"active_seconds":134,"identity_replay_version":"r4-2026-11-17",
            "rate_history":[{"t":234.,"clock":260.}],"timeline":{"exp":[999999],"times":[186.,196.,206.,216.,226.,236.,246.,256.,260.]}});
        let book = Book::default();
        let a = prior_clock(&old, &run, &stats, &book).unwrap();
        assert_eq!(a["excluded_bridge"], 400);
        assert!(a["exp"]
            .as_array()
            .unwrap()
            .iter()
            .all(|xp| xp.as_u64().unwrap() <= 20));
        old["timeline"]["exp"] = Value::Null;
        assert_eq!(prior_clock(&old, &run, &stats, &book), Some(a));
        old["timeline"]["times"][0] = 185.into();
        assert!(prior_clock(&old, &run, &stats, &book).is_none());
        assert_eq!(stats.segments[0].track.replay_bridges.len(), 1);
    }
    #[test]
    fn repaint_uses_actual_transactions_duration_and_recorded_exclusions() {
        let mut book = Book::default();
        let rules = std::sync::Arc::make_mut(&mut book.rules);
        rules.loot_prices.insert(4000001, 100.);
        rules.use_prices.insert(2000001, 20.);
        rules.exclude_enabled = true;
        rules.exclude_used.insert(2000001);
        let mut part = Segment {
            start: 100.,
            last: 190.25,
            map: Some(10),
            exp: 16,
            loot: [(4000001, 2)].into(),
            consumption: [(2000001, 3)].into(),
            ..Default::default()
        };
        part.track.push(110., Event::Gain(16));
        part.track.push(125., Event::Item(4000001, 2));
        part.track.push(133., Event::Used(2000001, 3, false));
        let run = Segment {
            indices: vec![0],
            active: part.duration(),
            excluded: Some(Exclusions {
                loot: [4000001].into(),
                used: Default::default(),
            }),
            track: Default::default(),
            ..part.clone()
        };
        let stats = Stats {
            segments: vec![part],
            ..Default::default()
        };
        let mut row = crate::details::row(&run, &stats, &book, "ended", None, run.last);
        row["rebuilt"] = json!(run);
        row["active_seconds"] = 90.into();
        row["rebuilt"]["excluded"] = Value::Null;
        row["timeline"] = json!({"net":[-45]});
        let mut report = Report::default();
        super::super::reprice(&mut row, &book, &mut report);
        project(&mut row, &stats, &book, &mut report);
        assert_eq!(row["timeline"], json!({"net":[-45]}));
        let candidate = &row["rebuilt"]["chart"];
        assert_eq!(candidate["status"], "verified");
        assert_eq!(candidate["timeline"]["net"][0], -60);
        assert_eq!(
            candidate["net_per_hour"].as_f64(),
            Some(-60. * 3600. / 90.25)
        );
        for (path, expected) in [
            ("/rebuilt/consumption/2000001", "consumables"),
            ("/consumables/0/cost", "prices"),
            ("/segments/0/map_id", "segments"),
            ("/active_seconds", "clock"),
            ("/exp", "accounting"),
        ] {
            let mut other = row.clone();
            *other.pointer_mut(path).unwrap() = 101.into();
            project(&mut other, &stats, &book, &mut report);
            assert_eq!(other["rebuilt"]["chart"]["status"], expected);
            assert_eq!(other["timeline"], row["timeline"]);
        }
        assert_eq!((report.charts_rebuilt, report.charts_verified), (6, 1));
    }
}
