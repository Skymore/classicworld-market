//! Optional offline comparison against a user's own previous desktop.
//! Set ONEBANANA_GRIND_REFERENCE to an idle local history.sqlite with
//! its sibling frames directory. Only summary counts go to stdout.
use super::*;
use sha2::{Digest, Sha256};

#[derive(Default, PartialEq)]
struct Counts {
    drops: BTreeMap<u32, u64>,
    used: BTreeMap<u32, u64>,
}
impl Counts {
    fn saved(row: &Value) -> Self {
        let collect = |key: &str, qty: &str| {
            let mut counts = BTreeMap::new();
            for item in row[key].as_array().into_iter().flatten() {
                if let (Some(id), Some(n)) = (item_id(item), item[qty].as_u64().filter(|n| *n > 0))
                {
                    *counts.entry(id).or_default() += n;
                }
            }
            counts
        };
        Self {
            drops: collect("drops", "quantity"),
            used: collect("consumables", "used"),
        }
    }
    fn rebuilt(row: &Value) -> Option<Self> {
        let run = &row["rebuilt"];
        if !run.is_object() || !row["replay_delta"].is_null() {
            return None;
        }
        Some(Self {
            drops: serde_json::from_value(run["loot"].clone()).ok()?,
            used: serde_json::from_value(run["consumption"].clone()).ok()?,
        })
    }
}

fn compare(
    base: &Path,
    paths: &[PathBuf],
    old: &[Value],
    classic: bool,
) -> Result<Vec<Option<Counts>>> {
    let mut rows = old.to_vec();
    let mut index = Index::new(&rows);
    let prices = base.join("prices.json");
    let book = if prices.try_exists()? {
        serde_json::from_value(crate::sync::read(&prices)?)?
    } else {
        Book::default()
    };
    let mut s = Stats {
        totals_only: true,
        saved_clock: true,
        legacy_single_equipment: classic,
        towns: book.towns(),
        priced_finds: book.priced_finds(),
        ..Default::default()
    };
    crate::replay::run_files(paths, &mut s, &mut |_| true, Some(&mut index))?;
    let mut report = Report::default();
    reconcile(&mut rows, &index, &s, &book, &mut report);
    println!(
        "single_equipment={classic} volumes={} frames={} gaps={} equal_totals={}",
        paths.len(),
        s.frames,
        s.bag_gaps,
        report.equal_totals
    );
    Ok(rows.iter().map(Counts::rebuilt).collect())
}

#[test]
#[ignore = "requires an explicitly supplied idle private history and recordings"]
fn legacy_batch_comparison() -> Result<()> {
    let db = PathBuf::from(
        std::env::var_os("ONEBANANA_GRIND_REFERENCE").ok_or("missing offline reference")?,
    );
    let base = db.parent().ok_or("missing history parent")?;
    let old = crate::legacy::rows(&db)?;
    let hash = || -> Result<_> { Ok(Sha256::digest(fs::read(&db)?)) };
    let original = hash()?;
    let paths = files(&base.join("frames"))?;
    let classic = compare(base, &paths, &old, true)?;
    let current = compare(base, &paths, &old, false)?;
    assert!(
        hash()? == original,
        "source database changed during comparison"
    );
    let (mut checked, mut changed, mut explained, mut more_drops, mut more_used) =
        (0, 0, 0, 0i128, 0i128);
    let (mut other_drops, mut other_used) = (0, 0);
    for ((saved, classic), current) in old.iter().zip(classic).zip(current) {
        let (Some(a), Some(b)) = (classic, current) else {
            continue;
        };
        let actual = Counts::saved(saved);
        checked += 1;
        if a == b {
            other_drops += usize::from(actual.drops != b.drops);
            other_used += usize::from(actual.used != b.used);
            continue;
        }
        changed += 1;
        let sum = |x: &BTreeMap<u32, u64>| x.values().copied().map(i128::from).sum::<i128>();
        let drops = sum(&b.drops) - sum(&a.drops);
        let used = sum(&b.used) - sum(&a.used);
        more_drops += drops;
        more_used += used;
        explained += usize::from(actual == a);
        println!(
            "changed_run={changed} baseline_matches_saved={} extra_drops={drops} extra_used={used}",
            actual == a
        );
    }
    println!("checked={checked} changed={changed} explained={explained} extra_drops={more_drops} extra_used={more_used} unrelated_drop_diffs={other_drops} unrelated_usage_diffs={other_used}");
    assert!(checked > 0, "no unambiguous reference runs");
    assert_eq!(
        changed, explained,
        "inspect other accounting differences before attributing them to equipment"
    );
    Ok(())
}

// This third, test-only price control must not collapse multiple rolls
// into one estimate. Require a single pickup in both summary sections
// and a matching equipment fingerprint from both decoders.
fn archived_gear_prices(saved: &Value, fresh: &Value) -> BTreeMap<u32, f64> {
    fn unique(row: &Value, key: &str, id: u32) -> Option<()> {
        let mut rows = row[key]
            .as_array()?
            .iter()
            .filter(|v| item_id(v) == Some(id));
        (rows.next()?["quantity"] == 1 && rows.next().is_none()).then_some(())
    }
    fn fingerprint(row: &Value) -> Option<(u8, BTreeMap<&str, i64>)> {
        let slots = u8::try_from(row["remaining_upgrades"].as_u64()?).ok()?;
        let mut stats = BTreeMap::new();
        for stat in row["stats"].as_array()? {
            let key = stat["key"].as_str()?.trim();
            if key.is_empty() || stats.insert(key, stat["value"].as_i64()?).is_some() {
                return None;
            }
        }
        (!stats.is_empty()).then_some((slots, stats))
    }
    saved["loot"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|old| {
            let id = item_id(old).filter(|id| id / 1_000_000 == 1)?;
            for row in [saved, fresh] {
                unique(row, "loot", id)?;
                unique(row, "drops", id)?;
            }
            let new = fresh["loot"]
                .as_array()?
                .iter()
                .find(|v| item_id(v) == Some(id))?;
            if old["priced"] != true
                || [old, new]
                    .iter()
                    .any(|v| v["kind"] != "loot" || v["excluded"] == true || v["estimated"] == true)
                || fingerprint(old)? != fingerprint(new)?
                || (!old["enhancements"].is_null() && old["enhancements"] != new["enhancements"])
            {
                return None;
            }
            let unit = old["unit"].as_f64()?;
            (unit > 0. && unit <= 1e13 && Some(unit) == old["value"].as_f64()).then_some((id, unit))
        })
        .collect()
}

#[test]
fn equipment_control_rejects_multiple_or_unverifiable_rolls() {
    let row = json!({"drops":[{"item_id":1000001,"quantity":1}],"loot":[{
        "item_id":1000001,"quantity":1,"unit":75,"value":75,"kind":"loot","priced":true,
        "remaining_upgrades":0,"stats":[{"key":"str","value":1},{"key":"dex","value":2}]
    }]});
    let mut current = row.clone();
    current["loot"][0]["stats"]
        .as_array_mut()
        .unwrap()
        .reverse();
    current["loot"][0]["unit"] = json!(88);
    assert_eq!(
        archived_gear_prices(&row, &current),
        [(1000001, 75.)].into()
    );
    for key in ["stats", "remaining_upgrades"] {
        let mut incomplete = current.clone();
        incomplete["loot"][0][key] = Value::Null;
        assert!(archived_gear_prices(&row, &incomplete).is_empty());
    }
    let mut changed = current.clone();
    changed["loot"][0]["stats"][0]["value"] = json!(3);
    assert!(archived_gear_prices(&row, &changed).is_empty());
    current["loot"]
        .as_array_mut()
        .unwrap()
        .push(row["loot"][0].clone());
    assert!(archived_gear_prices(&row, &current).is_empty());
}

#[derive(Default, Debug)]
struct ArchiveGroup {
    runs: usize,
    gear: usize,
    net_changes: [usize; 3],
}

#[test]
#[ignore = "requires an explicitly supplied idle private history and recordings"]
fn legacy_chart_comparison() -> Result<()> {
    compare_charts(false)
}

#[test]
#[ignore = "historical single-equipment control, requires private offline recordings"]
fn legacy_chart_comparison_single_equipment() -> Result<()> {
    compare_charts(true)
}

fn compare_charts(single: bool) -> Result<()> {
    let db = PathBuf::from(
        std::env::var_os("ONEBANANA_GRIND_REFERENCE").ok_or("missing offline reference")?,
    );
    let hash = || -> Result<_> { Ok(Sha256::digest(fs::read(&db)?)) };
    let original = hash()?;
    let base = db.parent().ok_or("missing history parent")?;
    let mut rows = crate::legacy::rows(&db)?;
    let mut index = Index::new(&rows);
    let mut book: Book = serde_json::from_value(crate::sync::read(&base.join("prices.json"))?)?;
    let paths = files(&base.join("frames"))?;
    let mut s = Stats {
        totals_only: true,
        history_charts: true,
        legacy_single_equipment: single,
        saved_clock: true,
        towns: book.towns(),
        priced_finds: book.priced_finds(),
        ..Default::default()
    };
    crate::replay::run_files(&paths, &mut s, &mut |_| true, Some(&mut index))?;
    let mut report = Report::default();
    // Reconciliation also estimates current prices in memory. The control
    // must read the original units, before that transformation.
    let original_rows = rows.clone();
    reconcile(&mut rows, &index, &s, &book, &mut report);
    println!(
        "rebuilt_charts={} verified_charts={} review={:?}",
        report.charts_rebuilt, report.charts_verified, report.chart_review
    );
    let mut tested = 0;
    let mut count = BTreeMap::new();
    let mut samples = BTreeMap::<&str, (usize, usize)>::new();
    let mut recorded = BTreeMap::<&str, (usize, usize)>::new();
    let mut changed_runs = BTreeMap::<&str, (usize, usize)>::new();
    let mut archived = BTreeMap::<&str, (usize, usize, usize)>::new();
    let mut groups = BTreeMap::<&str, ArchiveGroup>::new();
    let mut chart_audit = BTreeMap::<&str, (usize, usize)>::new();
    let mut prior_exp = (0usize, 0usize, 0usize);
    for (i, row) in rows
        .iter()
        .enumerate()
        .filter(|(_, r)| r["replay_delta"].is_null() && r["rebuilt"].is_object())
    {
        let rebuilt: crate::ledger::Segment = serde_json::from_value(row["rebuilt"].clone())?;
        let fresh = crate::details::row(&rebuilt, &s, &book, "ended", None, rebuilt.last);
        let (Some(saved), Some(map)) = (row["segments"].as_array(), fresh["segments"].as_array())
        else {
            continue;
        };
        tested += 1;
        for key in [
            "map_id",
            "job",
            "level",
            "buffs",
            "buff_totals",
            "seen_drops",
            "seen_kills",
            "hp_drops",
            "max_hit",
            "mp_cost",
            "exp",
            "mesos",
            "kills",
        ] {
            if saved.iter().any(|p| p.get(key).is_none()) {
                continue;
            }
            let entry = count.entry(key).or_insert((0usize, 0usize));
            entry.0 += 1;
            entry.1 += usize::from(
                saved.len() == map.len() && saved.iter().zip(map).all(|(a, b)| a[key] == b[key]),
            );
        }
        // Hold historical per-unit prices fixed to isolate rate differences
        // caused by today's quote cache. A single historical unit cannot
        // represent different equipment rolls, so keep those at current value.
        let original_rules = book.rules.clone();
        let rules = std::sync::Arc::make_mut(&mut book.rules);
        for item in original_rows[i]["consumables"]
            .as_array()
            .into_iter()
            .flatten()
        {
            if let (Some(id), Some(n), Some(cost)) = (
                item_id(item),
                item["used"].as_u64().filter(|&n| n > 0),
                item["cost"].as_f64(),
            ) {
                rules.use_prices.insert(id, cost / n as f64);
            }
        }
        for item in original_rows[i]["loot"].as_array().into_iter().flatten() {
            if let (Some(id), Some(unit)) = (
                item_id(item).filter(|id| id / 1_000_000 != 1),
                item["unit"].as_f64(),
            ) {
                rules.loot_prices.insert(id, unit);
            }
        }
        let control = crate::details::row(&rebuilt, &s, &book, "ended", None, rebuilt.last);
        let original = &original_rows[i];
        // An old reprice updated units but did not repaint the timeline.
        // This takes precedence over any earlier full replay marker.
        let group = groups
            .entry(if !original["repriced"].is_null() {
                "repriced"
            } else if !original["replay_version"].is_null() {
                "replayed"
            } else {
                "unknown"
            })
            .or_default();
        let gear = archived_gear_prices(original, &fresh);
        let verified = if gear.is_empty() {
            None
        } else {
            std::sync::Arc::make_mut(&mut book.rules)
                .loot_prices
                .extend(&gear);
            Some(crate::details::row(
                &rebuilt,
                &s,
                &book,
                "ended",
                None,
                rebuilt.last,
            ))
        };
        book.rules = original_rules;
        for key in ["exp", "net", "mesos", "cost", "basic", "other"] {
            let (Some(old), Some(new)) = (
                row["timeline"][key].as_array(),
                fresh["timeline"][key].as_array(),
            ) else {
                continue;
            };
            let entry = samples.entry(key).or_default();
            entry.0 += old.len().max(new.len());
            let matched = |points: &Vec<Value>| {
                old.iter()
                    .zip(points)
                    .filter(|(a, b)| a.as_f64() == b.as_f64())
                    .count()
            };
            entry.1 += matched(new);
            if key == "exp" {
                let candidate = row["rebuilt"]["chart"]["pre_r7_clock"]["exp"]
                    .as_array()
                    .unwrap_or(new);
                prior_exp.0 += old.len().max(candidate.len());
                prior_exp.1 += matched(candidate);
                prior_exp.2 += usize::from(matched(candidate) != old.len().max(candidate.len()));
            }
            let same_prices = control["timeline"][key].as_array().ok_or("missing chart")?;
            let comparison = recorded.entry(key).or_default();
            comparison.0 += old.len().max(same_prices.len());
            comparison.1 += matched(same_prices);
            let changes = changed_runs.entry(key).or_default();
            changes.0 += usize::from(matched(new) != old.len().max(new.len()));
            changes.1 += usize::from(matched(same_prices) != old.len().max(same_prices.len()));
            let with_gear = verified.as_ref().unwrap_or(&control)["timeline"][key]
                .as_array()
                .ok_or("missing archive comparison")?;
            let entry = archived.entry(key).or_default();
            entry.0 += old.len().max(with_gear.len());
            entry.1 += matched(with_gear);
            entry.2 += usize::from(matched(with_gear) != old.len().max(with_gear.len()));
            if key == "net" {
                let status = row["rebuilt"]["chart"]["status"]
                    .as_str()
                    .ok_or("missing projection")?;
                let audit = chart_audit.entry(status).or_default();
                audit.0 += 1;
                audit.1 += usize::from(matched(with_gear) != old.len().max(with_gear.len()));
                group.runs += 1;
                group.gear += gear.len();
                for (count, line) in group
                    .net_changes
                    .iter_mut()
                    .zip([new, same_prices, with_gear])
                {
                    *count += usize::from(matched(line) != old.len().max(line.len()));
                }
            }
        }
    }
    assert!(hash()? == original, "source database changed during replay");
    assert!(tested > 0);
    println!("single_equipment={single} reconciled=(runs,changed_archived_net) {chart_audit:?}");
    println!(
        "historical_clock_controls={} exp=(points,equal,changed_runs) {prior_exp:?}",
        report.clock_controls
    );
    println!("archived_gear=(points,equal,changed_runs) {archived:?} net_changes=(current,saved,archived_gear) {groups:?}");
    println!(
        "frames={} matched={tested} segments={count:?} chart={samples:?} saved_unit_prices={recorded:?} changed_runs=(current,saved) {changed_runs:?}",
        s.frames
    );
    Ok(())
}

#[test]
#[ignore = "requires explicitly supplied private offline recordings"]
fn legacy_chart_repair_roundtrip() -> Result<()> {
    let db = PathBuf::from(
        std::env::var_os("ONEBANANA_GRIND_REFERENCE").ok_or("missing offline reference")?,
    );
    let before = Sha256::digest(fs::read(&db)?);
    let dir = std::env::temp_dir().join(format!(
        "chart-check-{}-{}",
        std::process::id(),
        crate::now()
    ));
    fs::create_dir(&dir)?;
    let path = dir.join("report.json");
    let result = (|| -> Result<_> {
        process_at(&db, true, Some(&path), |_| true)?;
        let bytes = fs::read(&path)?;
        let report: Value = serde_json::from_slice(&bytes)?;
        let rows = report["repaired"].as_array().ok_or("missing rows")?;
        let original = crate::legacy::rows(&db)?;
        let shown = crate::history::repaired(&path)?;
        let mut verified = 0;
        let mut reviewed = 0;
        let mut refreshed = 0;
        if rows.len() != original.len() || shown.len() != rows.len() {
            return Err("row count changed".into());
        }
        for ((row, old), view) in rows.iter().zip(&original).zip(&shown) {
            if row["timeline"] != old["timeline"] || view.get("rebuilt").is_some() {
                return Err("archive changed or internal data disclosed".into());
            }
            let c = &row["rebuilt"]["chart"];
            let expect = if c["status"] == "verified" {
                verified += 1;
                refreshed += usize::from(old["timeline"]["net"] != c["timeline"]["net"]);
                c
            } else {
                reviewed += usize::from(c.is_object());
                old
            };
            if view["timeline"] != expect["timeline"]
                || view["rate_history"] != expect["rate_history"]
            {
                return Err("wrong view selected".into());
            }
        }
        let counts = &report["report"];
        println!("files={} frames={} bytes={} rows={} verified={verified} refreshed_net={refreshed} review={reviewed} reasons={} r5_pet_controls={}",counts["files"],counts["frames"],bytes.len(),rows.len(),counts["chart_review"],counts["pet_controls"]);
        if verified == 0
            || counts["charts_verified"] != verified
            || counts["charts_rebuilt"] != verified + reviewed
        {
            return Err("chart verification incomplete".into());
        }
        Ok(())
    })();
    if path.exists() {
        fs::remove_file(path)?;
    }
    fs::remove_dir(dir)?;
    assert!(before == Sha256::digest(fs::read(&db)?));
    result
}
