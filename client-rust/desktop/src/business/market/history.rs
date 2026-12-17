//! Read-only interpretation of the older collector's immutable files.
//! No upload API, directory traversal, or raw frame export.
use super::{attach_map, digest, equipment, location, shop, Entry, MARKET};
use crate::{
    evidence::{Evidence, Market},
    Result,
};
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    fs::{self, File, Metadata},
    io::{BufRead, BufReader, Read},
    os::windows::fs::MetadataExt,
    path::Path,
};

mod cache;
#[cfg(test)]
mod tests;
pub use cache::migrate;

const MAX_FILE: u64 = 4 * 1024 * 1024;
const MAX_LINE: u64 = 512 * 1024;
type Place = (u8, u32);
type SessionKey = [u8; 16];
fn key(session: &str) -> SessionKey {
    use sha2::Digest;
    sha2::Sha256::digest(session.as_bytes())[..16]
        .try_into()
        .unwrap()
}
fn regular(meta: &Metadata) -> bool {
    meta.is_file() && meta.file_attributes() & 0x400 == 0
}
fn read(path: &Path) -> Result<Value> {
    let meta = fs::symlink_metadata(path)?;
    if !regular(&meta) || meta.len() > MAX_FILE {
        return Err("旧采集文件格式无效".into());
    }
    let mut bytes = Vec::with_capacity(meta.len() as usize);
    File::open(path)?
        .take(MAX_FILE + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_FILE {
        return Err("旧采集文件过大".into());
    }
    Ok(serde_json::from_slice(
        bytes.strip_prefix(&[239, 187, 191]).unwrap_or(&bytes),
    )?)
}
fn named(name: &str, prefix: &str, ext: &str) -> Option<[u8; 16]> {
    let token = name.strip_prefix(prefix)?.strip_suffix(ext)?;
    let mut id = [0; 16];
    if token.len() != 32 || token.bytes().any(|c| c.is_ascii_uppercase()) {
        return None;
    }
    hex::decode_to_slice(token, &mut id).ok()?;
    Some(id)
}
fn line(r: &mut impl BufRead, buf: &mut Vec<u8>, max: u64) -> Result<usize> {
    buf.clear();
    let count = r.take(max + 1).read_until(b'\n', buf)?;
    if count as u64 > max {
        return Err("旧采集记录过长".into());
    }
    Ok(count)
}
fn map_context(v: &Value) -> Option<Place> {
    let hex = v["prefix_hex"].as_str()?;
    if hex.len() > 640 {
        return None;
    }
    let bytes = hex::decode(hex).ok()?;
    let len = usize::try_from(v["length"].as_u64()?).ok()?;
    Entry::parse(&bytes, len)?.context(&bytes)
}
#[derive(Default)]
struct Timeline {
    sessions: HashMap<SessionKey, Vec<(f64, Option<Place>)>>,
}
impl Timeline {
    fn load(folder: &Path, mut progress: impl FnMut(String) -> bool) -> Result<Self> {
        let path = folder.join("map_observations.jsonl");
        let mut timeline = Self::default();
        if !path.try_exists()? {
            return Ok(timeline);
        }
        let meta = fs::symlink_metadata(&path)?;
        if !regular(&meta) {
            return Err("地图历史必须是本地普通文件".into());
        }
        let mut r = BufReader::new(File::open(path)?.take(meta.len()));
        let mut buf = Vec::new();
        let mut n = 0;
        while line(&mut r, &mut buf, MAX_LINE)? != 0 {
            if !buf.ends_with(b"\n") {
                break;
            }
            n += 1;
            if n % 4096 == 0 && !progress(format!("正在核对地图记录 {n} 条")) {
                return Err("已取消".into());
            }
            let Ok(v) = serde_json::from_slice::<Value>(&buf) else {
                continue;
            };
            let (Some(session), Some(t)) = (v["session"].as_str(), v["time"].as_f64()) else {
                continue;
            };
            // A structurally unknown map entry cancels the previous location.
            timeline
                .sessions
                .entry(key(session))
                .or_default()
                .push((t, map_context(&v["evidence"])));
        }
        for entries in timeline.sessions.values_mut() {
            entries.sort_by(|a, b| a.0.total_cmp(&b.0));
        }
        Ok(timeline)
    }
    // Distinguish no previous entry from a known transition to an unknown map.
    fn lookup(&self, session: &SessionKey, t: f64) -> Option<Option<Place>> {
        let entries = self.sessions.get(session)?;
        let n = entries.partition_point(|(at, _)| *at <= t);
        Some(entries.get(n.checked_sub(1)?)?.1)
    }
}
fn fallback(v: &Value) -> Option<Place> {
    let channel = u8::try_from(v["channel"].as_u64()?).ok()?;
    let room = u32::try_from(v["room"].as_u64()?).ok()?;
    (channel > 0 && room <= 22).then_some((channel, MARKET + room))
}
fn raw_pair(folder: &Path, snapshot: &Value) -> Option<(Vec<u8>, Vec<u8>)> {
    let name = snapshot["raw_source"].as_str()?;
    named(name, "raw_shop_", ".jsonl")?;
    let path = folder.join(name);
    let meta = fs::symlink_metadata(&path).ok()?;
    if !regular(&meta) || meta.len() > 2 * MAX_LINE {
        return None;
    }
    let mut reader = BufReader::new(File::open(path).ok()?);
    let mut buf = Vec::new();
    let mut next = || {
        line(&mut reader, &mut buf, MAX_LINE).ok()?;
        let v: Value = serde_json::from_slice(&buf).ok()?;
        if v["session"].as_str()? != snapshot["session"].as_str()? {
            return None;
        }
        hex::decode(v["body_hex"].as_str()?).ok()
    };
    let pair = (next()?, next()?);
    if !reader.fill_buf().ok()?.is_empty() {
        return None;
    }
    Some(pair)
}
fn recover_owner(folder: &Path, source: &Value, items: &[Value]) -> Option<Value> {
    let (open, listing) = raw_pair(folder, source)?;
    let decoded = shop(
        &open,
        &listing,
        source["session"].as_str()?,
        source["time"].as_f64()?,
        None,
        &Market::default(),
    )
    .ok()?;
    let recovered = decoded["items"].as_array()?;
    // Never attach an identity from a different visit, even with the same shop ID.
    if source["title"] != decoded["title"]
        || source["shop_id"] != decoded["shop_id"]
        || items.len() != recovered.len()
        || items.iter().zip(recovered).any(|(a, b)| {
            ["category", "slot", "item_id", "price", "bundle", "stock"]
                .iter()
                .any(|k| a[*k] != b[*k])
        })
    {
        return None;
    }
    decoded.get("owner").filter(|v| !v.is_null()).cloned()
}

struct Snapshot {
    payload: Value,
    recovered: bool,
    session: SessionKey,
    context: Option<Option<Place>>,
}
fn snapshot(folder: &Path, v: &Value, timeline: &Timeline) -> Option<Snapshot> {
    if !matches!(
        v.get("triggered_by_python"),
        None | Some(Value::Bool(false)) | Some(Value::Null)
    ) {
        return None;
    }
    let session = key(v["session"].as_str()?);
    let t = v["time"].as_f64()?;
    let context = timeline.lookup(&session, t);
    let loc = context.unwrap_or_else(|| fallback(&v["market_location"]));
    let observation = digest(&json!([v["session"], v["time"], v["shop_id"]]));
    let rows = v["items"].as_array()?;
    if rows.len() > 200 {
        return None;
    }
    let mut items = Vec::with_capacity(rows.len());
    for row in rows {
        let iid = u32::try_from(row["item_id"].as_u64()?).ok()?;
        let category = row
            .get("category")
            .map_or_else(|| Some(u64::from(iid / 1_000_000)), Value::as_u64)?;
        let mut item = json!({"slot":row["slot"],"category":category,"item_id":iid,"price":row["price_mesos_candidate"],
            "bundle":row["bundle_quantity_candidate"],"stock":row["available_quantity_candidate"]});
        if iid / 1_000_000 == 1 {
            if let Some(bytes) = row["raw_record_hex"]
                .as_str()
                .and_then(|s| hex::decode(s).ok())
            {
                item["equipment"] = equipment(&bytes, iid);
            }
        }
        items.push(item);
    }
    let recovered = if v["owner"].is_null() {
        recover_owner(folder, v, &items)
    } else {
        None
    };
    let mut payload = json!({"version":1,"world":"ClassicWorld","complete":true,"observation_id":observation,
        "observed_at":v["time"],"shop_id":v["shop_id"],"title":v["title"],"items":items,
        "location":location(loc),"owner":recovered.as_ref().unwrap_or(&v["owner"]),"stall":v["stall"]});
    attach_map(&mut payload, context.flatten());
    Some(Snapshot {
        payload: crate::sync::clean_market(&payload, t).ok()?,
        recovered: recovered.is_some(),
        session,
        context,
    })
}
fn evidence(kind: &str, record: Value) -> Option<Value> {
    let kind = match kind {
        "roster" => "Room",
        "presence" => "Departure",
        _ => return None,
    };
    let t = record["observed_at"].as_f64()?;
    let event: Evidence = serde_json::from_value(json!({"kind":kind,"record":record})).ok()?;
    let (_, bytes) = event.clean(t).ok()?;
    serde_json::from_slice(&bytes).ok()
}
