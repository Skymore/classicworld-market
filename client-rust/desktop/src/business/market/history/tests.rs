//! Local-only acceptance. Fixtures and paths stay out of the repository.
use super::*;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;

#[test]
fn local_python_reference() -> Result<()> {
    let Some(index) = std::env::var_os("CW_MARKET_REFERENCE") else {
        return Ok(());
    };
    let network =
        std::path::PathBuf::from(std::env::var_os("USERPROFILE").ok_or("missing profile")?)
            .join("Documents/MapleStory/network_captures");
    let old = old_captures()?;
    let roots = [
        network.join("market_passive_live"),
        network.join("market_live"),
        old,
    ];
    let mut mismatches = BTreeMap::<&str, usize>::new();
    let mut matched = BTreeMap::<&str, usize>::new();

    for (source, root) in roots.iter().enumerate() {
        let mut miss = |k: &'static str| {
            *mismatches.entry(k).or_default() += 1;
        };
        let mut count = |k: &'static str, n: usize| {
            *matched.entry(k).or_default() += n;
        };
        let refs = File::open(Path::new(&index).join(format!("references-{source}.jsonl")))?;
        let timeline = Timeline::load(root, |_| true)?;
        for line in BufReader::new(refs).lines() {
            let row: Value = serde_json::from_str(&line?)?;
            assert_eq!(row[1], source);
            let kind = row[0].as_str().ok_or("reference kind")?;
            if kind == "maps" {
                let mut hash = Sha256::new();
                let maps = File::open(root.join("map_observations.jsonl"))?;
                let mut n = 0;
                for data in BufReader::new(maps)
                    .lines()
                    .take(row[2].as_u64().ok_or("map count")? as usize)
                {
                    let ctx = serde_json::from_str::<Value>(&data?)
                        .ok()
                        .and_then(|v| map_context(&v["evidence"]));
                    hash.update(digest(&json!(ctx)).as_bytes());
                    n += 1;
                }
                assert_eq!(n, row[2]);
                if row[3] != hex::encode(hash.finalize()) {
                    miss("map digest");
                }
                count("maps", n);
                continue;
            }
            let file = row[2].as_str().ok_or("missing file")?;
            if !matches!(kind, "shop" | "roster" | "presence")
                || named(file, &format!("{kind}_"), ".json").is_none()
            {
                return Err("source name".into());
            }
            let data = read(&root.join(file))?;
            if kind != "shop" {
                let event = evidence(kind, data);
                if event.is_none_or(|v| digest(&v) != row[3]) {
                    miss("event");
                }
                count("roster/departure", 1);
                continue;
            }
            let Some(value) = snapshot(root, &data, &timeline) else {
                miss("invalid legacy snapshot");
                continue;
            };
            let mut clean = value.payload;
            count("snapshots", 1);
            count("recovered", usize::from(value.recovered));
            count("stalls", usize::from(clean.get("stall").is_some()));
            count("items", clean["items"].as_array().unwrap().len());
            let ctx = value.context.flatten();
            if digest(&json!(ctx)) != row[4] {
                miss("context");
            }
            for key in ["stall", "map_context"] {
                clean.as_object_mut().unwrap().remove(key);
            }
            if digest(&clean) != row[5] {
                miss("historical digest");
            }
            let Some((a, b)) = raw_pair(root, &data) else {
                miss("pair");
                continue;
            };
            let t = data["time"].as_f64().ok_or("time")?;
            let loc = ctx.or_else(|| fallback(&data["market_location"]));
            let Ok(open) = shop(
                &a,
                &b,
                data["session"].as_str().unwrap(),
                t,
                loc,
                &Market::default(),
            ) else {
                miss("live decoder");
                continue;
            };
            let mut packet = crate::sync::clean_market(&open, t)?;
            packet.as_object_mut().unwrap().remove("map_context");
            if digest(&packet) != row[5] {
                miss("live digest");
                for (i, key) in [
                    "shop_id",
                    "title",
                    "owner",
                    "observation_id",
                    "observed_at",
                    "location",
                    "items",
                ]
                .iter()
                .enumerate()
                {
                    if digest(&packet[*key]) != row[3][i] {
                        miss(key);
                    }
                }
            }
        }
        eprintln!("source {source} cumulative counts {matched:?}, differences {mismatches:?}");
    }
    assert!(mismatches.is_empty());
    Ok(())
}
fn old_captures() -> Result<std::path::PathBuf> {
    if let Some(root) = std::env::var_os("CW_MARKET_CAPTURE_DIR") {
        return Ok(root.into());
    }
    Ok(
        std::path::PathBuf::from(std::env::var_os("LOCALAPPDATA").ok_or("missing local")?)
            .join("ClassicWorldMarket/captures"),
    )
}

#[test]
fn local_player_and_stall_reference() -> Result<()> {
    let Some(index) = std::env::var_os("CW_MARKET_REFERENCE") else {
        return Ok(());
    };
    let refs = File::open(Path::new(&index).join("entries.jsonl"))?;
    let folder = old_captures()?.join("grind/frames");
    let mut sources = HashMap::new();
    for entry in fs::read_dir(&folder)? {
        let file = entry?;
        if file.path().extension().is_some_and(|s| s == "gz") {
            sources.insert(
                digest(&json!(file.file_name().to_string_lossy())),
                file.path(),
            );
        }
    }
    let mut totals = [0usize; 6];
    for line in BufReader::new(refs).lines() {
        let target: Value = serde_json::from_str(&line?)?;
        let path = sources
            .get(target[0].as_str().ok_or("fixture key")?)
            .ok_or("missing old recording")?;
        let input = flate2::read::MultiGzDecoder::new(BufReader::new(File::open(path)?))
            .take(target[1].as_u64().ok_or("fixture size")?);
        let mut streams =
            HashMap::<String, (crate::evidence::Observer, Market, Option<Place>)>::new();
        let mut digest_state = Sha256::new();
        let mut record =
            |kind: &str, row: Value| digest_state.update(digest(&json!([kind, row])).as_bytes());
        let mut counts = [0usize; 6];
        for data in BufReader::new(input).lines() {
            let Ok(v) = serde_json::from_str::<Value>(&data?) else {
                continue;
            };
            if v["c"].as_u64().unwrap_or_default() != 0 {
                continue;
            }
            let (Some(session), Some(t), Some(body)) =
                (v["s"].as_str(), v["t"].as_f64(), v["h"].as_str())
            else {
                continue;
            };
            if session.is_empty() || body.len() < 4 {
                continue;
            }
            let mut d = hex::decode(body)?;
            let old = u16::from_le_bytes([d[0], d[1]]);
            let op =
                crate::business::normalize(old, t, v["n"].as_u64().unwrap_or(0) as usize, false);
            d[..2].copy_from_slice(&op.to_le_bytes());
            let (roster, market, loc) = streams.entry(session.into()).or_default();
            counts[0] += 1;
            if matches!(op, 0x1a6 | 0x1a9) {
                *market = Market::default();
                *loc = Entry::parse(&d, d.len()).and_then(|entry| entry.context(&d));
                let (ch, map) = loc.unwrap_or_default();
                if (80002000..=80002022).contains(&map) {
                    counts[1] += 1;
                }
                roster.begin(&d, ch, map, t);
                continue;
            }
            if let Some(event) = roster.observe(&d, t) {
                counts[2] += 1;
                record("roster", json!(event.character_ids));
            }
            if let Some(event) = market.observe(&d, *loc, t) {
                let payload = serde_json::to_value(event)?;
                let r = &payload["record"];
                counts[3] += 1;
                record(
                    "departure",
                    json!([r["character_id"], r["name"], r["seen_at"], r["observed_at"]]),
                );
            }
            if matches!(op, 0x577 | 0x57a) && d.len() >= 20 {
                let n = crate::business::short(&d, 18) as usize;
                let Some(title) = d.get(20..20 + n).and_then(|x| std::str::from_utf8(x).ok())
                else {
                    continue;
                };
                if let Some((id, name)) = cw_transport::facts::shop_owner(
                    &d,
                    Some(title),
                    Some(crate::business::word(&d, 14).into()),
                ) {
                    counts[4] += 1;
                    record(
                        "owner",
                        json!({"parser":"cw_shop_owner_v1","character_id":id,"name":name}),
                    );
                    if let Some(stall) = market.stall(id, title) {
                        counts[5] += 1;
                        record("stall", stall);
                    }
                }
            }
        }
        for (i, key) in ["frames", "map", "roster", "departure", "owner", "stall"]
            .iter()
            .enumerate()
        {
            assert_eq!(
                counts[i],
                target[3][*key].as_u64().unwrap_or_default() as usize,
                "count {key}"
            );
            totals[i] += counts[i];
        }
        assert!(
            hex::encode(digest_state.finalize()) == target[2],
            "market event digest differs"
        );
    }
    eprintln!(
        "Legacy frames, market maps, rosters, departures, owners, stalls+appearance: {totals:?}"
    );
    assert!(totals.iter().all(|n| *n > 0));
    Ok(())
}
