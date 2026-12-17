//! Work that must not hold the WebView's COM thread or a sweep lease.
use crate::{account, cloud, desktop, identity, web, Result};
use base64::{engine::general_purpose::STANDARD, Engine};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    cell::RefCell,
    sync::mpsc::{self, Receiver, SyncSender},
};
use windows_sys::Win32::Foundation::HWND;
pub const SHARE: &str = "/api/v1/collector/grind-share";
pub const COMPARE: &str = "/api/v1/collector/grind-compare";
pub const REPORT: &str = "/api/v1/collector/diagnostics";

pub fn run_id(start: f64, index: usize) -> String {
    hex::encode(&Sha256::digest(format!("OneBanana/{start}/{index}"))[..16])
}
fn scalars(source: &Value, keys: &[&str]) -> Value {
    let mut out = json!({});
    for &key in keys {
        if let Some(v) = source.get(key).filter(|v| !v.is_array() && !v.is_object()) {
            out[key] = v.clone();
        }
    }
    out
}
fn rows(
    source: &Value,
    key: &str,
    fields: &[&str],
    nested: Option<(&str, &[&str])>,
) -> Option<Value> {
    let mut out = Vec::new();
    for item in source
        .get(key)?
        .as_array()?
        .iter()
        .filter(|v| v.is_object())
    {
        let mut row = scalars(item, fields);
        if let Some((k, f)) = nested {
            if let Some(children) = rows(item, k, f, None) {
                row[k] = children
            }
        }
        out.push(row);
    }
    Some(Value::Array(out))
}
pub(crate) fn summary(run: &Value, name: bool, profit: bool) -> Value {
    let mut clean = json!({});
    for key in [
        "id",
        "started_at",
        "ended_at",
        "status",
        "level",
        "level_start",
        "job_name",
        "map_id",
        "map_name",
        "active_seconds",
        "idle_seconds",
        "exp",
        "exp_per_hour",
        "exp_percent",
        "exp_now",
        "kills",
        "kills_per_hour",
        "kills_estimated",
        "deaths",
        "exp_lost",
        "gaps",
        "damage",
        "attack_count",
        "average_dps",
        "hp_lost",
        "hp_drops",
    ] {
        if let Some(v) = run.get(key).filter(|v| !v.is_object() && !v.is_array()) {
            clean[key] = v.clone()
        }
    }
    clean["character"] = scalars(
        &run["character"],
        if name {
            &["job", "level", "name"]
        } else {
            &["job", "level"]
        },
    );
    for key in ["attacks", "casts"] {
        if let Some(v) = rows(run, key, &["skill", "count", "follow_up", "name"], None) {
            clean[key] = v
        }
    }
    if let Some(v) = rows(
        run,
        "mobs",
        &["mob_id", "name", "kills", "attack_samples"],
        Some(("attack_distribution", &["attacks", "kills"])),
    ) {
        clean["mobs"] = v
    }
    if profit {
        for key in [
            "mesos",
            "mesos_spent",
            "item_value",
            "basic_value",
            "consume_cost",
            "net",
            "net_per_hour",
            "cash_per_hour",
            "pending_prices",
        ] {
            if let Some(v) = run.get(key).filter(|v| !v.is_object() && !v.is_array()) {
                clean[key] = v.clone()
            }
        }
        for key in ["loot", "consumables", "drops", "finds"] {
            if let Some(v) = rows(
                run,
                key,
                &[
                    "item_id",
                    "name",
                    "quantity",
                    "value",
                    "used",
                    "cost",
                    "unit",
                    "priced",
                    "basis",
                    "alert",
                    "excluded",
                    "kind",
                    "acquired",
                    "per_hour",
                    "t",
                    "tier",
                    "notable",
                    "remaining_upgrades",
                    "enhancements",
                ],
                Some(("stats", &["key", "value"])),
            ) {
                clean[key] = v
            }
        }
        if let Some(v) = rows(
            run,
            "segments",
            &[
                "map_id",
                "level",
                "job",
                "started_at",
                "active_seconds",
                "exp",
                "kills",
                "mesos",
            ],
            None,
        ) {
            clean["segments"] = v
        }
        if let Some(chart) = run.get("timeline").filter(|c| c.is_object()) {
            let mut safe = scalars(chart, &["start", "first", "step", "window", "bucket"]);
            for k in ["exp", "net", "mesos", "basic", "cost", "other", "times"] {
                if let Some(a) = chart[k]
                    .as_array()
                    .filter(|a| a.iter().all(|v| v.is_number() || v.is_null()))
                {
                    safe[k] = json!(a)
                }
            }
            clean["timeline"] = safe;
        }
    }
    clean
}
fn member() -> Result<String> {
    let path = crate::home()?.join("member.json");
    if !path.exists() {
        identity::register()?;
    }
    identity::load(&path)
}
fn compare(run: &Value) -> Result<Value> {
    if run["active_seconds"].as_f64().unwrap_or_default() < 300. {
        return Ok(Value::Null);
    }
    // An automatic comparison does not register, send names, or publish a run.
    let Ok(key) = identity::load(&crate::home()?.join("member.json")) else {
        return Ok(Value::Null);
    };
    let data = json!({"map_id":run["map_id"],"level":run["level"],"character":{"job":run["character"]["job"]},"active_seconds":run["active_seconds"],"exp":run["exp"]});
    Ok(cloud::api(COMPARE, Some(&key), Some(json!({"run":data})))?["comparison"].take())
}
fn share(run: &Value, opts: &Value) -> Result<Value> {
    let name = opts["show_name"] == true;
    let profit = opts["show_profit"] == true;
    let b = json!({"run":summary(run,name,profit),"show_name":name,"show_profit":profit});
    if serde_json::to_vec(&b)?.len() > 192 * 1024 {
        return Err("记录超过官网分享上限".into());
    }
    let a = cloud::api(SHARE, Some(&member()?), Some(b))?;
    let code = a["code"]
        .as_str()
        .filter(|s| valid_code(s))
        .ok_or("分享编号无效")?;
    let url = format!("https://mxd.ruit.me/g/{code}");
    if a["ok"] != true || a["url"] != url {
        return Err("分享地址无效".into());
    }
    if let Some(id) = run["id"].as_str() {
        let path = share_path(&crate::home()?.join("history"), id);
        // A successful remote share must still return its URL if the local disk is full.
        let _ = crate::grind_cloud::write(&path, &json!({"code":code}));
    }
    Ok(json!({"code":code,"url":url}))
}
fn share_path(history: &std::path::Path, id: &str) -> std::path::PathBuf {
    history.join("links").join(format!(
        "{}.json",
        hex::encode(Sha256::digest(id.as_bytes()))
    ))
}
pub fn attach_shares(history: &std::path::Path, runs: &mut [Value], old: Vec<Value>) {
    let mut links = std::collections::HashMap::new();
    for row in &old {
        if let (Some(id), Some(url)) = (row["id"].as_str(), row["url"].as_str()) {
            if url
                .strip_prefix("https://mxd.ruit.me/g/")
                .is_some_and(valid_code)
            {
                links.insert(id, url);
            }
        }
    }
    for run in runs {
        let Some(id) = run["id"].as_str() else {
            continue;
        };
        let url = crate::sync::read(&share_path(history, id))
            .ok()
            .and_then(|v| {
                v["code"]
                    .as_str()
                    .filter(|s| valid_code(s))
                    .map(|code| format!("https://mxd.ruit.me/g/{code}"))
            })
            .or_else(|| links.get(id).map(|s| s.to_string()));
        run["share_url"] = json!(url);
    }
}
#[test]
fn share_links_persist_and_only_the_latest_valid_local_link_wins() -> Result<()> {
    let base = std::env::temp_dir().join(crate::account::random()?);
    let mut runs = [json!({"id":"a"}), json!({"id":"b"}), json!({"id":"c"})];
    let url = "https://mxd.ruit.me/g/ABCDEFGHJKLMNPQR";
    crate::grind_cloud::write(&share_path(&base, "b"), &json!({"code":"ABCDEFGHJKLMNPQS"}))?;
    attach_shares(
        &base,
        &mut runs,
        vec![
            json!({"id":"a","url":url}),
            json!({"id":"a","url":"https://example.invalid/"}),
            json!({"id":"b","url":url}),
        ],
    );
    assert_eq!(runs[0]["share_url"], url);
    assert_eq!(
        runs[1]["share_url"],
        "https://mxd.ruit.me/g/ABCDEFGHJKLMNPQS"
    );
    assert!(runs[2]["share_url"].is_null());
    std::fs::remove_dir_all(base)?;
    Ok(())
}
fn lookup(id: &Value, live: bool) -> Result<Value> {
    let id = id
        .as_str()
        .filter(|v| !v.is_empty() && v.len() <= 128)
        .ok_or("无效记录编号")?;
    let find = |runs: &Value| runs.as_array()?.iter().find(|v| v["id"] == id).cloned();
    if live {
        if let Some(row) = desktop::grind_live().and_then(|s| find(&s["runs"])) {
            return Ok(row);
        }
    }
    Ok(find(&desktop::history_limit(500)?).unwrap_or(Value::Null))
}
fn resolve(cache: &HistoryCache, id: &Value) -> Result<Value> {
    if let Ok(v) = cache.find(id) {
        return Ok(v);
    }
    let v = lookup(id, true)?;
    if v.is_null() {
        return Err("找不到刷图记录".into());
    }
    Ok(summary(&v, true, true))
}
pub fn valid_code(s: &str) -> bool {
    s.len() == 16
        && s.bytes()
            .all(|x| b"ABCDEFGHJKLMNPQRSTUVWXYZabcdefghijkmnopqrstuvwxyz23456789".contains(&x))
}
// The desktop canvas already decodes the selected PNG/JPEG/WebP, draws it
// onto a blank background and re-encodes a baseline RGB JPEG. Accept only
// that bounded structure across the WebView bridge. Drop optional display
// profiles and reject thumbnails, EXIF/XMP, comments and appended data.
fn screenshot(data: &[u8]) -> Option<Vec<u8>> {
    if data.len() > 1_048_576 || !data.starts_with(&[0xff, 0xd8]) {
        return None;
    }
    let mut clean = Vec::with_capacity(data.len());
    clean.extend_from_slice(&data[..2]);
    let mut rest = &data[2..];
    let (mut frame, mut quantization, mut huffman) = (false, false, false);
    loop {
        let [0xff, marker, hi, lo, ..] = rest else {
            return None;
        };
        let end = usize::from(u16::from_be_bytes([*hi, *lo])) + 2;
        let body = rest.get(4..end)?;
        let mut keep = true;
        match *marker {
            0xe0 if body.len() == 14 && body.starts_with(b"JFIF\0") && body[12..] == [0, 0] => (),
            0xe2 if body.starts_with(b"ICC_PROFILE\0") => keep = false,
            0xdb if body.len() >= 65 => quantization = true,
            0xc4 if body.len() >= 18 => huffman = true,
            0xdd if body.len() == 2 => (),
            0xc0 if !frame && body.len() == 15 && body[0] == 8 && body[5] == 3 => {
                let h = u32::from(u16::from_be_bytes([body[1], body[2]]));
                let w = u32::from(u16::from_be_bytes([body[3], body[4]]));
                if !(1..=4_000_000).contains(&(w * h)) {
                    return None;
                }
                frame = true;
            }
            0xda if frame
                && quantization
                && huffman
                && body.len() == 10
                && body[0] == 3
                && body[7..] == [0, 63, 0] =>
            {
                let scan = rest.get(end..)?.strip_suffix(&[0xff, 0xd9])?;
                if scan.is_empty() {
                    return None;
                }
                // Only byte stuffing and restart markers can interrupt the
                // entropy stream of the canvas' single baseline scan.
                let mut iter = scan.iter();
                while let Some(&b) = iter.next() {
                    if b == 0xff && !matches!(iter.next(), Some(0 | 0xd0..=0xd7)) {
                        return None;
                    }
                }
                clean.extend_from_slice(rest);
                return Some(clean);
            }
            _ => return None,
        }
        if keep {
            clean.extend_from_slice(&rest[..end]);
        }
        rest = &rest[end..];
    }
}

#[test]
fn manual_report_only_accepts_a_bounded_canvas_jpeg() -> Result<()> {
    // A synthetic, solid-color 2x2 RGB test image.
    let bytes = STANDARD.decode("/9j/4AAQSkZJRgABAQAAAQABAAD/2wBDAAUDBAQEAwUEBAQFBQUGBwwIBwcHBw8LCwkMEQ8SEhEPERETFhwXExQaFRERGCEYGh0dHx8fExciJCIeJBweHx7/2wBDAQUFBQcGBw4ICA4eFBEUHh4eHh4eHh4eHh4eHh4eHh4eHh4eHh4eHh4eHh4eHh4eHh4eHh4eHh4eHh4eHh4eHh7/wAARCAACAAIDASIAAhEBAxEB/8QAFQABAQAAAAAAAAAAAAAAAAAAAAj/xAAUEAEAAAAAAAAAAAAAAAAAAAAA/8QAFQEBAQAAAAAAAAAAAAAAAAAABQb/xAAUEQEAAAAAAAAAAAAAAAAAAAAA/9oADAMBAAIRAxEAPwCdQFmEf//Z")?;
    assert_eq!(screenshot(&bytes).as_deref(), Some(bytes.as_slice()));
    let insert = |extra: &[u8]| [&bytes[..2], extra, &bytes[2..]].concat();
    for forbidden in [0xe1, 0xed, 0xfe] {
        assert!(screenshot(&insert(&[0xff, forbidden, 0, 3, 1])).is_none());
    }
    let profile = insert(b"\xff\xe2\x00\x10ICC_PROFILE\0\x01\x01");
    assert_eq!(screenshot(&profile).as_deref(), Some(bytes.as_slice()));
    let mut oversized = bytes.clone();
    let pos = oversized
        .windows(2)
        .position(|w| w == [0xff, 0xc0])
        .unwrap();
    oversized[pos + 5..pos + 9].fill(255);
    assert!(screenshot(&oversized).is_none());
    assert!(screenshot(&[255, 216, 255, 217]).is_none());
    for n in 0..bytes.len() {
        assert!(screenshot(&bytes[..n]).is_none());
    }
    let mut trailing = bytes;
    trailing.extend_from_slice(b"private\xff\xd9");
    assert!(screenshot(&trailing).is_none());
    Ok(())
}
fn report(v: &Value) -> Result<Value> {
    let image = v
        .as_str()
        .filter(|s| s.len() <= 1400000)
        .ok_or("截图过大")?;
    let bytes = STANDARD.decode(image).map_err(|_| "截图无效")?;
    let image = STANDARD.encode(screenshot(&bytes).ok_or("截图格式无效")?);
    let id = hex::encode(&Sha256::digest(account::random()?)[..16]);
    let b = json!({"schema":1,"id":id,"version":env!("CARGO_PKG_VERSION"),"created_at":crate::now(),"kind":"manual","screenshot":image,"files":{"summary.json":desktop::counters().to_string()},"state":{"capture":desktop::connected()}});
    let answer = cloud::api(REPORT, Some(&member()?), Some(b))?;
    if answer["report_id"] != id {
        return Err("报告回执无效".into());
    }
    Ok(json!({"message":"报告已提交","report_id":id}))
}
fn calibration_inputs(dir: &std::path::Path, limit: u64) -> Result<(Vec<std::path::PathBuf>, u64)> {
    // The newest volume is always eligible, even if it alone exceeds
    // the budget. Read the selected sequence oldest first, preserving
    // character and inventory state across volume boundaries.
    let mut paths = crate::repair::files(dir)?;
    paths.sort_by_cached_key(|p| std::cmp::Reverse(p.metadata().and_then(|m| m.modified()).ok()));
    let mut bytes = 0u64;
    let mut chosen = vec![];
    for path in paths {
        let n = bytes.saturating_add(path.metadata()?.len());
        if !chosen.is_empty() && n > limit {
            break;
        }
        chosen.push(path);
        bytes = n;
    }
    chosen.sort();
    Ok((chosen, bytes))
}
fn calibration() -> Result<Value> {
    let root = crate::home()?;
    let (chosen, bytes) = calibration_inputs(&root.join("frames"), 96 * 1024 * 1024)?;
    let mut stats = crate::business::Stats::totals();
    let message = if chosen.is_empty() {
        "未找到客户端录像，等待实时数据"
    } else {
        crate::replay::run_files(&chosen, &mut stats, &mut |_| true, None)?;
        "已核对本机录像"
    };
    let report = json!({"summary":checks(),"files":chosen.len(),"at":crate::now(),"bytes":bytes,"message":message,
        "evidence":{"frames":stats.frames,"rejected":stats.rejected}});
    if !chosen.is_empty() {
        crate::grind_cloud::write(&root.join("calibration.json"), &report)?;
    }
    Ok(report)
}
pub fn checks() -> Value {
    // Match grind_calibrate.summary(verified_profile()). Counters from one
    // recording neither invalidate verified fields nor prove damage taken.
    let mut rows = [
        "经验字段",
        "等级与职业",
        "当前经验",
        "击杀与怪物",
        "拾取归属",
        "怪物种类",
        "Buff",
    ]
    .map(|label| json!({"label":label,"state":"已确认"}))
    .to_vec();
    rows.push(json!({"label":"攻击、技能与受伤","state":"录制中，等待标定"}));
    Value::Array(rows)
}
#[test]
fn verified_profile_and_calibration_volume_selection() -> Result<()> {
    use std::fs;
    let profile = checks();
    assert_eq!(profile.as_array().unwrap().len(), 8);
    assert_eq!(profile[2]["label"], "当前经验");
    assert_eq!(profile[7]["state"], "录制中，等待标定");
    let dir = std::env::temp_dir().join(crate::account::random()?);
    fs::create_dir(&dir)?;
    for i in [2, 1, 3] {
        let path = dir.join(format!("frames_{i}.jsonl"));
        fs::write(&path, b"test")?;
        fs::File::options()
            .write(true)
            .open(path)?
            .set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(i + 1))?;
    }
    fs::write(dir.join("frames_3.jsonl.gz"), b"duplicate")?;
    fs::write(dir.join("other.jsonl"), b"unrelated")?;
    assert_eq!(
        calibration_inputs(&dir, 8)?,
        (
            vec![dir.join("frames_2.jsonl"), dir.join("frames_3.jsonl")],
            8
        )
    );
    assert_eq!(
        calibration_inputs(&dir, 3)?,
        (vec![dir.join("frames_3.jsonl")], 4)
    );
    fs::remove_dir_all(&dir)?;
    Ok(())
}
struct Task {
    id: u64,
    name: String,
    input: Value,
}
enum Reply {
    Encoded(Vec<u16>),
    Ui {
        id: u64,
        name: String,
        output: Result<Value>,
    },
}
struct Service {
    tx: SyncSender<Task>,
    rx: Receiver<Reply>,
}
thread_local! {static WORK:RefCell<Option<Service>>=const{RefCell::new(None)};}
// Retain only the projection needed for comparison and sharing. The UI
// gets the full local history, encoded off the COM thread with no Value clone.
#[derive(Default)]
struct HistoryCache(std::collections::HashMap<String, Vec<u8>>);
impl HistoryCache {
    fn prepare(&mut self, id: u64, runs: Value) -> Result<Vec<u16>> {
        #[derive(serde::Serialize)]
        struct Response<'a> {
            id: u64,
            data: &'a Value,
        }
        let data = serde_json::to_string(&Response { id, data: &runs })?;
        self.0.clear();
        for run in runs.as_array().ok_or("历史格式错误")? {
            if let Some(k) = run["id"].as_str() {
                let brief = summary(run, true, true);
                self.0.insert(k.into(), serde_json::to_vec(&brief)?);
            }
        }
        drop(runs);
        Ok(crate::wide(&data))
    }
    fn find(&self, id: &Value) -> Result<Value> {
        let bytes = id
            .as_str()
            .and_then(|k| self.0.get(k))
            .ok_or("请重新打开历史记录")?;
        Ok(serde_json::from_slice(bytes)?)
    }
}
fn execute(req: &Task, cache: &HistoryCache) -> Result<Value> {
    match req.name.as_str() {
        "run" => lookup(&req.input, false),
        "compare" => compare(&resolve(cache, &req.input)?),
        "share" => share(&resolve(cache, &req.input["id"])?, &req.input),
        "report_bug" => report(&req.input),
        "calibrate" if cfg!(feature = "internal-tools") => calibration(),
        _ => Err("未知操作".into()),
    }
}
impl Service {
    fn spawn() -> Result<Self> {
        let (tx, input) = mpsc::sync_channel::<Task>(5);
        let (output, rx) = mpsc::sync_channel(3);
        std::thread::Builder::new()
            .name("history".into())
            .spawn(move || {
                let mut cache = HistoryCache::default();
                while let Ok(req) = input.recv() {
                    let result = if req.name == "history" {
                        desktop::history()
                            .and_then(|runs| cache.prepare(req.id, runs))
                            .map(Reply::Encoded)
                    } else {
                        let output = execute(&req, &cache);
                        Ok(Reply::Ui {
                            id: req.id,
                            name: req.name.clone(),
                            output,
                        })
                    };
                    let reply = result.unwrap_or_else(|e| Reply::Ui {
                        id: req.id,
                        name: req.name,
                        output: Err(e),
                    });
                    if output.send(reply).is_err() {
                        break;
                    }
                }
            })?;
        Ok(Self { tx, rx })
    }
}
pub fn dispatch(id: u64, req: &Value) -> bool {
    let Some(name) = req["name"].as_str() else {
        return false;
    };
    if !matches!(
        (req["method"].as_str(), name),
        (
            Some("grind"),
            "history" | "run" | "compare" | "share" | "calibrate"
        ) | (Some("command"), "report_bug")
    ) {
        return false;
    }
    let r = WORK.with_borrow_mut(|slot| -> Result<()> {
        if slot.is_none() {
            *slot = Some(Service::spawn()?)
        }
        slot.as_ref()
            .unwrap()
            .tx
            .try_send(Task {
                id,
                name: name.into(),
                input: req["value"].clone(),
            })
            .map_err(|_| "后台正在处理其他请求".into())
    });
    if let Err(e) = r {
        web::post(false, json!({"id":id,"error":e.to_string()}))
    } else if name == "calibrate" {
        desktop::calibrating(true)
    }
    true
}
pub fn drain(h: HWND) {
    let batch = WORK.with_borrow(|slot| {
        slot.as_ref()
            .map(|service| service.rx.try_iter().take(3).collect::<Vec<_>>())
            .unwrap_or_default()
    });
    for reply in batch {
        match reply {
            Reply::Encoded(text) => web::post_encoded(false, text),
            Reply::Ui { id, name, output } => {
                if name == "calibrate" {
                    desktop::calibrating(false)
                }
                let mut msg = json!({"id":id});
                match output {
                    Ok(v) => msg["data"] = desktop::on_response(h, &name, v),
                    Err(e) => msg["error"] = e.to_string().into(),
                }
                web::post(false, msg)
            }
        }
    }
}
#[test]
fn local_history_has_full_rows_and_minimal_cache() -> Result<()> {
    let mut cache = HistoryCache::default();
    let rows = json!([{"id":"x","exp":7,"character":{"name":"测试","key":"internal"},"rate_history_private":[5]}]);
    let msg = cache.prepare(50, rows.clone())?;
    assert_eq!(msg.last(), Some(&0));
    let data: Value = serde_json::from_str(&String::from_utf16(&msg[..msg.len() - 1])?)?;
    assert_eq!(data, json!({"id":50,"data":rows}));
    let stored = cache.find(&json!("x"))?;
    assert_eq!(stored["exp"], 7);
    assert!(stored.get("rate_history_private").is_none());
    assert!(stored["character"].get("key").is_none());
    cache.prepare(51, json!([]))?;
    assert!(cache.find(&json!("x")).is_err());
    Ok(())
}
#[test]
fn restricted_fields() {
    let run = json!({"id":"test","character":{"name":"private","key":"secret"},"rebuilt":{"actor":2},"pets":[{}],"mesos":42,"timeline":{"net":[42]}});
    let v = summary(&run, false, false).to_string();
    for key in ["secret", "private", "pets", "rebuilt", "42"] {
        assert!(!v.contains(key))
    }
    assert!(summary(&run, true, true)["mesos"] == 42);
    let run = json!({"segments":[{"exp":5,"actor":"private"}],"timeline":{"times":[1,2],"net":[{"secret":1}]},"loot":[{"stats":[{"key":"STR","value":1,"author":"private"}],"item_id":4,"owner":"private"}],"mobs":[{"name":"a","attack_distribution":[{"kills":3,"name":"private"}]}]});
    let shared = summary(&run, false, true);
    assert_eq!(shared["timeline"], json!({"times":[1,2]}));
    assert_eq!(
        shared["loot"][0]["stats"][0],
        json!({"key":"STR","value":1})
    );
    assert!(!shared.to_string().contains("private"));
    assert_eq!(run_id(42., 1).len(), 32);
    assert!(!valid_code("../local"));
    assert!(valid_code("ABCD3456abcd789X"));
    assert!(report(&json!("YWJj")).is_err())
}
