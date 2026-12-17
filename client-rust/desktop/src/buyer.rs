//! A lease is valid for one locally confirmed run. It is never restored from disk.
use crate::{account, Result};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::VecDeque,
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        Arc, Mutex,
    },
    time::{Duration, Instant},
};
pub const JOIN: &str = "/api/v1/device/sweep/join";
pub const BEAT: &str = "/api/v1/device/sweep/heartbeat";
pub const RESERVE: &str = "/api/v1/device/sweep/reserve";
pub const SETTLE: &str = "/api/v1/device/sweep/settle";
pub const LEAVE: &str = "/api/v1/device/sweep/leave";
type SendApi = fn(&str, Option<&str>, Option<Value>) -> Result<Value>;
pub struct Trade {
    pub run: String,
    // Retain the server plan separately from the one with local equipment bases.
    source: Value,
    initiator: String,
    ends_at: String,
    ends: Instant,
    pub plan: Value,
    pub targets: Mutex<crate::priority::Targets>,
    pub version: u64,
    pub checked: AtomicU64,
    stopped: AtomicBool,
    expires: Mutex<Instant>,
    lease: String,
    token: String,
    send: SendApi,
    device: String,
    pub budget: u64,
    remaining: AtomicU64,
    spent_here: AtomicU64,
    pub limits: crate::settings::SweepLimits,
    pub recent_only: bool,
    pub recent: Mutex<VecDeque<Value>>,
}
static CURRENT: Mutex<Option<Arc<Trade>>> = Mutex::new(None);
pub fn available() -> bool {
    !cfg!(test)
        && !crate::web::testing()
        && unsafe { windows_sys::Win32::UI::Shell::IsUserAnAdmin() != 0 }
}
pub fn current() -> Option<Arc<Trade>> {
    CURRENT.lock().unwrap().clone()
}
pub fn install(trade: Arc<Trade>) -> Result<()> {
    let mut slot = CURRENT.lock().unwrap();
    if slot.is_some() {
        return Err("本机扫货仍在结束".into());
    }
    *slot = Some(trade);
    Ok(())
}
pub fn cancel() {
    if let Some(t) = current() {
        t.stop()
    }
}
pub fn remove() {
    if let Some(t) = CURRENT.lock().unwrap().take() {
        t.stop()
    }
}
// The sweep API serializes chrono DateTime<Utc> with optional fractional
// seconds. Round down to a whole second and limit by monotonic time as well.
fn epoch_seconds(iso: &str) -> Option<u64> {
    use windows_sys::Win32::{
        Foundation::{FILETIME, SYSTEMTIME},
        System::Time::SystemTimeToFileTime,
    };
    let text = iso.strip_suffix('Z')?;
    let (v, fraction) = text
        .split_once('.')
        .map_or((text, None), |(t, f)| (t, Some(f)));
    if fraction
        .is_some_and(|f| !(1..=9).contains(&f.len()) || !f.bytes().all(|c| c.is_ascii_digit()))
        || v.len() != 19
        || !v.bytes().zip(b"0000-00-00T00:00:00").all(|(x, &t)| {
            if t == b'0' {
                x.is_ascii_digit()
            } else {
                x == t
            }
        })
    {
        return None;
    }
    let time = SYSTEMTIME {
        wYear: v[..4].parse().ok()?,
        wMonth: v[5..7].parse().ok()?,
        wDay: v[8..10].parse().ok()?,
        wHour: v[11..13].parse().ok()?,
        wMinute: v[14..16].parse().ok()?,
        wSecond: v[17..].parse().ok()?,
        wMilliseconds: 0,
        wDayOfWeek: 0,
    };
    let mut out = FILETIME {
        dwLowDateTime: 0,
        dwHighDateTime: 0,
    };
    // SAFETY: both fixed-size structures are initialized and live for this call.
    if unsafe { SystemTimeToFileTime(&time, &mut out) } == 0 {
        return None;
    }
    let ticks = (u64::from(out.dwHighDateTime) << 32) | u64::from(out.dwLowDateTime);
    (ticks / 10_000_000).checked_sub(11_644_473_600)
}
fn until(at: Instant, ttl: u64) -> Instant {
    at + Duration::from_secs(ttl.saturating_sub(10).min(15))
}
impl Trade {
    pub fn join(r: &Value, record: &account::Record, budget: u64, send: SendApi) -> Result<Self> {
        Self::join_from(r, record, budget, &record.device.id, send)
    }
    pub fn join_from(
        r: &Value,
        record: &account::Record,
        budget: u64,
        initiator: &str,
        send: SendApi,
    ) -> Result<Self> {
        let run = r["id"]
            .as_str()
            .filter(|s| account::identifier(s))
            .ok_or("无效轮次")?;
        let version = r["plan_version"].as_u64().ok_or("缺少规则版本")?;
        let limits = crate::settings::current().sweep.clone();
        if r["status"] != "running"
            || r["budget"] != budget
            || budget == 0
            || r["started_by"] != initiator
            || !account::identifier(initiator)
            || r["plan_stale"] != false
            || version == 0
            || r["participant"]["state"] != "invited"
            || !limits.allows(&r["plan"])
            || (initiator == record.device.id && r["plan"]["scan"]["mode"] != "priority")
            || !valid_plan(&r["plan"])
        {
            return Err("轮次或规则未通过本机校验".into());
        }
        let remaining = r["remaining"]
            .as_u64()
            .filter(|v| *v <= budget)
            .ok_or("云端剩余预算无效")?;
        let spent_here = device_spend(r, budget).ok_or("设备支出无效")?;
        let recent_only = r["plan"]["scan"]["mode"] == "recent";
        let ends_at = r["ends_at"]
            .as_str()
            .filter(|s| !s.is_empty())
            .ok_or("缺少结束时间")?;
        let duration = epoch_seconds(ends_at).ok_or("无效的扫货结束时间")? as f64 - crate::now();
        if duration <= 0. {
            return Err("扫货轮次已到期".into());
        }
        let ends = Instant::now()
            .checked_add(Duration::from_secs_f64(duration))
            .ok_or("扫货结束时间超出范围")?;
        let plan = enrich(&r["plan"], crate::watch::bases)?;
        let now = Instant::now();
        let answer = send(
            JOIN,
            Some(&record.token),
            Some(json!({"run":run,"plan_version":version})),
        )?;
        let lease = answer["lease"]
            .as_str()
            .filter(|s| (30..=512).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_graphic()))
            .ok_or("无效租约")?;
        let ttl = answer["expires_in"]
            .as_u64()
            .filter(|n| *n >= 20)
            .ok_or("租约时长无效")?;
        Ok(Self {
            send,
            source: r["plan"].clone(),
            initiator: initiator.into(),
            ends_at: ends_at.into(),
            ends,
            run: run.into(),
            plan,
            targets: Default::default(),
            version,
            lease: lease.into(),
            token: record.token.clone(),
            device: record.device.id.clone(),
            expires: Mutex::new(until(now, ttl)),
            stopped: AtomicBool::new(false),
            checked: AtomicU64::new(0),
            budget,
            remaining: AtomicU64::new(remaining),
            spent_here: AtomicU64::new(spent_here),
            limits,
            recent_only,
            recent: Mutex::new(VecDeque::new()),
        })
    }
    pub fn stop(&self) {
        self.stopped.store(true, Ordering::Release)
    }
    pub fn accepts(&self, r: &Value) -> bool {
        self.valid()
            && r["status"] == "running"
            && r["id"] == self.run
            && r["participant"]["state"] == "active"
            && r["plan_stale"] == false
            && r["plan_version"] == self.version
            && r["budget"] == self.budget
            && r["started_by"] == self.initiator
            && r["ends_at"] == self.ends_at
            && r["plan"] == self.source
    }
    pub fn valid(&self) -> bool {
        !self.stopped.load(Ordering::Acquire)
            && Instant::now() < self.ends
            && Instant::now() < *self.expires.lock().unwrap()
            && self.limits == crate::settings::current().sweep
    }
    pub fn funds(&self, spent: u64) -> u64 {
        self.limits
            .order(
                self.budget,
                spent.max(self.spent_here.load(Ordering::Acquire)),
            )
            .min(self.remaining.load(Ordering::Acquire))
    }
    // The run snapshot includes earlier participation by the same device.
    // Never add it to this process's overlapping local purchase counter.
    pub(crate) fn sync_funds(&self, r: &Value) -> bool {
        let Some(spent) = device_spend(r, self.budget) else {
            self.stop();
            return false;
        };
        let Some(left) = r["remaining"].as_u64().filter(|n| *n <= self.budget) else {
            self.stop();
            return false;
        };
        if !self.accepts(r) {
            return false;
        }
        self.spent_here.store(spent, Ordering::Release);
        self.remaining.store(left, Ordering::Release);
        true
    }
    pub fn beat(&self) -> Result<()> {
        if !self.valid() {
            return Err("本机购买授权已结束".into());
        }
        let now = Instant::now();
        let response = (self.send)(
            BEAT,
            Some(&self.token),
            Some(
                json!({"run":self.run,"lease":self.lease,"status":{"checked":self.checked.load(Ordering::Acquire),"message":"正在核对店铺"}}),
            ),
        )?;
        if response["plan_version"] != self.version || !self.valid() {
            self.stop();
            return Err("规则变化或授权失效".into());
        }
        let Some(left) = response["remaining"].as_u64().filter(|x| *x <= self.budget) else {
            self.stop();
            return Err("云端剩余预算无效".into());
        };
        self.remaining.store(left, Ordering::Release);
        *self.expires.lock().unwrap() = now + Duration::from_secs(10);
        Ok(())
    }
    pub fn leave(&self) {
        self.stop();
        let _ = (self.send)(
            LEAVE,
            Some(&self.token),
            Some(json!({"run":self.run,"lease":self.lease,"reason":"stopped"})),
        );
    }
    pub fn reserve(
        &self,
        packet: &Value,
        row: &Value,
        key: &str,
        qty: u64,
    ) -> Result<Option<Order>> {
        if !self.valid() {
            return Err("租约已结束".into());
        }
        let price = row["price"].as_u64().filter(|p| *p > 0).ok_or("缺少价格")?;
        let stock = row["stock"].as_u64().ok_or("缺少库存")?;
        // A device snapshot may have arrived since the visible row was
        // checked. Intersect the caller's local cap with the latest totals.
        let qty = qty.min(stock).min(self.funds(0) / price);
        if qty == 0 {
            return Ok(None);
        }
        if self::key(packet, row) != key {
            return Err("商品价格或标识已变化".into());
        }
        let body = json!({"run":self.run,"lease":self.lease,"plan_version":self.version,"listing":key,"item_id":row["item_id"],"price":row["price"],"bundle":row["bundle"],"stock":row["stock"],"quantity":qty,
     "location":{"room":packet["location"]["room"],"channel":packet["location"]["channel"],"shop_id":packet["shop_id"],"owner":packet["owner"]["name"],"category":row["category"],"slot":row["slot"]}});
        let start = Instant::now();
        let response = (self.send)(RESERVE, Some(&self.token), Some(body))?;
        let n = response["granted"].as_u64().ok_or("无效的预留响应")?;
        if n == 0 {
            return Ok(None);
        }
        if n > qty {
            return Err("预留超出本机限额".into());
        }
        let id = response["reservation"]
            .as_str()
            .filter(|s| account::identifier(s))
            .ok_or("预留编号无效")?;
        let bundle = row["bundle"].as_u64().ok_or("缺少数量")?;
        let deadline = start
            + Duration::from_secs(
                response["expires_in"]
                    .as_u64()
                    .unwrap_or_default()
                    .saturating_sub(5)
                    .min(10),
            );
        Ok(Some(Order {
            id: id.into(),
            qty: n,
            total: n.checked_mul(price).ok_or("金额超限")?,
            units: n.checked_mul(bundle).ok_or("数量超限")?,
            deadline,
        }))
    }
    pub fn prepare(&self, o: &Order) -> Result<crate::settlement::Pending> {
        crate::settlement::Pending::begin(&crate::home()?, &self.device, o)
            .inspect_err(|_| self.stop())
    }
    pub fn settle(
        &self,
        pending: crate::settlement::Pending,
        status: &str,
        reason: &str,
    ) -> Result<()> {
        let result = pending.finish(status, reason, |b| {
            (self.send)(SETTLE, Some(&self.token), Some(b))
        });
        if result.is_err() || status == "unknown" {
            self.stop();
        }
        result
    }
}
pub fn retry(dir: &std::path::Path, r: &account::Record, send: SendApi) -> Result<()> {
    crate::settlement::retry(dir, &r.device.id, |b| send(SETTLE, Some(&r.token), Some(b)))
}
pub struct Order {
    pub id: String,
    pub qty: u64,
    pub total: u64,
    pub units: u64,
    pub deadline: Instant,
}
fn rows(v: &Value) -> &[Value] {
    v.as_array().map(Vec::as_slice).unwrap_or_default()
}
fn device_spend(r: &Value, budget: u64) -> Option<u64> {
    match r.get("spent_here") {
        None => Some(0),
        Some(v) => v.as_u64().filter(|n| *n <= budget),
    }
}
fn valid_group(group: &Value) -> bool {
    if group["buy"] != true
        || group["unpriced"] == true
        || !group["cap"]
            .as_f64()
            .is_some_and(|x| (0.000001..=1e15).contains(&x))
    {
        return false;
    }
    let f = &group["reminder"];
    if f.is_null() {
        return true;
    }
    if !f.is_object()
        || f.get("percentile").is_some_and(|x| x != "all")
        || f.get("stock")
            .is_some_and(|x| !matches!(x.as_str(), Some("all" | "known" | "unknown")))
        || f.get("equipment")
            .is_some_and(|x| !matches!(x.as_str(), Some("all" | "captured" | "bonus")))
        || !f["minPrice"].is_null()
            && !f["minPrice"]
                .as_f64()
                .is_some_and(|x| (0.0..=1e15).contains(&x))
        || !f["minStock"].is_null()
            && !f["minStock"]
                .as_u64()
                .is_some_and(|x| (1..=1_000_000_000).contains(&x))
        || ["minUpgrades", "maxUpgrades"]
            .iter()
            .any(|k| !f[*k].is_null() && f[*k].as_u64().is_none_or(|n| n > 15))
        || f["minUpgrades"]
            .as_u64()
            .zip(f["maxUpgrades"].as_u64())
            .is_some_and(|(l, r)| l > r)
    {
        return false;
    }
    f.get("stats").is_none_or(|stats| {
        stats.as_array().is_some_and(|s| {
            s.len()
                <= crate::gear::KEYS
                    .iter()
                    .filter(|key| !key.is_empty())
                    .count()
                && s.iter().all(|d| {
                    d["stat"]
                        .as_str()
                        .is_some_and(|key| !key.is_empty() && crate::gear::KEYS.contains(&key))
                        && (d["min"].is_null() || d["min"].as_u64().is_some_and(|n| n <= 65535))
                })
        })
    })
}
pub(crate) fn valid_plan(v: &Value) -> bool {
    let mut ids = std::collections::HashSet::new();
    let w = rows(&v["watches"]);
    (1..=100).contains(&w.len())
        && w.iter().all(|r| {
            let groups = rows(&r["groups"]);
            r["item_id"]
                .as_u64()
                .is_some_and(|id| (1_000_000..=5_999_999).contains(&id) && ids.insert(id))
                && r["limit"].as_u64().is_some_and(|n| n <= 9999)
                && (1..=12).contains(&groups.len())
                && groups.iter().all(valid_group)
        })
}
fn enrich(plan: &Value, fetch: impl FnOnce(&str) -> Result<Value>) -> Result<Value> {
    let mut plan = plan.clone();
    let list = plan["watches"].as_array_mut().ok_or("缺少关注列表")?;
    let needs = |w: &Value| {
        rows(&w["groups"])
            .iter()
            .any(|g| g["buy"] == true && g["reminder"]["equipment"] == "bonus")
    };
    let ids = list
        .iter()
        .filter(|w| needs(w))
        .map(|w| w["item_id"].to_string())
        .collect::<Vec<_>>();
    if ids.is_empty() {
        return Ok(plan);
    }
    let reference = fetch(&ids.join(","))?;
    for w in list.iter_mut().filter(|w| needs(w)) {
        let table = &reference[w["item_id"].to_string()];
        let pairs = table
            .as_array()
            .filter(|v| !v.is_empty() && v.len() <= 32)
            .ok_or("缺少装备基础属性，已停止")?;
        let mut keys = std::collections::HashSet::new();
        let mut filtered = vec![];
        for pair in pairs {
            let tag = pair[0].as_str().ok_or("装备属性名称错误")?;
            if !crate::gear::KEYS.contains(&tag) || tag.is_empty() {
                continue;
            }
            if !keys.insert(tag) || pair[1].as_u64().is_none_or(|n| n > 65535) {
                return Err("装备属性值错误".into());
            }
            filtered.push(pair.clone())
        }
        if filtered.is_empty() {
            return Err("无法验证装备基础属性".into());
        }
        w["base_stats"] = Value::Array(filtered)
    }
    Ok(plan)
}
fn matches(g: &Value, row: &Value, base: &Value, stock: u64) -> Option<bool> {
    let f = &g["reminder"];
    if !f.is_null() && !f.is_object() {
        return None;
    }
    let eq = &row["equipment"];
    let known = eq["status"] == "candidate";
    let unit = row["price"].as_f64()? / row["bundle"].as_f64()?;
    if g["buy"] != true
        || g["unpriced"] == true
        || unit <= 0.
        || unit > g["cap"].as_f64()?
        || !matches!(f["percentile"].as_str(), None | Some("all"))
        || !matches!(f["stock"].as_str(), None | Some("all" | "known"))
    {
        return None;
    }
    if f.get("percentile").is_some_and(|v| v != "all")
        || ["equipment", "stock"]
            .iter()
            .any(|key| f.get(key).is_some_and(|v| !v.is_string()))
        || !f["minPrice"].is_null() && unit < f["minPrice"].as_f64()?
        || !f["minStock"].is_null() && stock < f["minStock"].as_u64()?
    {
        return None;
    }
    let stats = rows(&eq["stats"]);
    match f["equipment"].as_str().unwrap_or("all") {
        "all" => {}
        "captured" if known => {}
        "bonus"
            if known
                && !rows(base).is_empty()
                && stats.iter().any(|s| {
                    let key = &s["key"];
                    key.as_str()
                        .is_some_and(|k| !k.is_empty() && crate::gear::KEYS.contains(&k))
                        && !matches!(key.as_str(), Some("weapon_defense" | "magic_defense"))
                        && s["value"].as_u64()
                            > Some(
                                rows(base)
                                    .iter()
                                    .find(|x| x[0] == *key)
                                    .and_then(|x| x[1].as_u64())
                                    .unwrap_or_default(),
                            )
                }) => {}
        _ => return None,
    }
    if !f["stats"].is_null() && !f["stats"].is_array() {
        return None;
    }
    for demand in rows(&f["stats"]) {
        let n = if demand["min"].is_null() {
            1
        } else {
            demand["min"].as_u64()?
        };
        if !known
            || !stats
                .iter()
                .any(|s| s["key"] == demand["stat"] && s["value"].as_u64() >= Some(n))
        {
            return None;
        }
    }
    for k in ["minUpgrades", "maxUpgrades"] {
        if !f[k].is_null() {
            let left = eq["remaining_upgrades"].as_u64()?;
            if !known
                || left > 15
                || if k == "minUpgrades" {
                    left < f[k].as_u64()?
                } else {
                    left > f[k].as_u64()?
                }
            {
                return None;
            }
        }
    }
    Some(true)
}
pub fn amount(plan: &Value, row: &Value, funds: u64, units: u64) -> Option<u64> {
    quantity(plan, row, funds, units, row["stock"].as_u64()?)
}
// Only minimum-stock filters see the combined quantity. A reservation and
// the readback must stay within the selected slot's own stock.
pub fn in_shop(plan: &Value, items: &[Value], row: &Value, funds: u64, units: u64) -> Option<u64> {
    let slot = row["slot"].as_u64()?;
    let category = row["category"].as_u64()?;
    let mut matches = items
        .iter()
        .filter(|r| r["category"] == category && r["slot"] == slot);
    if matches.next()? != row || matches.next().is_some() {
        return None;
    }
    let stock = items
        .iter()
        .filter(|r| {
            ["item_id", "price", "bundle", "equipment"]
                .iter()
                .all(|&k| r[k] == row[k])
        })
        .try_fold(0u64, |sum, r| sum.checked_add(r["stock"].as_u64()?))?;
    quantity(plan, row, funds, units, stock)
}
fn quantity(plan: &Value, row: &Value, funds: u64, units: u64, stock: u64) -> Option<u64> {
    let id = row["item_id"].as_u64()?;
    let bundle = row["bundle"].as_u64().filter(|n| (1..=9999).contains(n))?;
    let price = row["price"].as_u64().filter(|n| *n > 0)?;
    if matches!(id / 10000, 207 | 233) || id / 1000000 == 1 && bundle != 1 {
        return None;
    }
    let w = rows(&plan["watches"]).iter().find(|w| w["item_id"] == id)?;
    if !rows(&w["groups"])
        .iter()
        .any(|g| matches(g, row, &w["base_stats"], stock) == Some(true))
    {
        return None;
    }
    let lim = w["limit"].as_u64()?;
    let cap = if lim > 0 {
        lim.saturating_sub(units)
    } else {
        9999
    };
    let mut n = row["stock"].as_u64()?.min(cap / bundle).min(funds / price);
    if id / 1000000 == 1 {
        n = n.min(1)
    }
    (n > 0).then_some(n)
}
// Python json.dumps(sort_keys=True) separator spacing is part of the
// cross-device listing identity. The equipment schema uses ASCII keys/values.
fn spaced(v: &Value) -> String {
    match v {
        Value::Array(list) => format!(
            "[{}]",
            list.iter().map(spaced).collect::<Vec<_>>().join(", ")
        ),
        Value::Object(o) => format!(
            "{{{}}}",
            o.iter()
                .map(|(k, x)| format!("{}: {}", json!(k), spaced(x)))
                .collect::<Vec<_>>()
                .join(", ")
        ),
        _ => v.to_string(),
    }
}
pub fn key(p: &Value, r: &Value) -> String {
    let a = json!([
        p["location"]["room"],
        p["location"]["channel"],
        p["owner"]["character_id"],
        r["category"],
        r["slot"],
        r["item_id"],
        r["price"],
        r["bundle"],
        r["equipment"]
    ]);
    hex::encode(Sha256::digest(spaced(&a)))
}

#[cfg(test)]
mod tests {
    use super::*;
    fn plan() -> Value {
        json!({"scan":{"mode":"priority"},"watches":[{"item_id":2000001,"limit":15,"groups":[{"id":"one","buy":true,"cap":50,"reminder":{"minStock":2}}]}]})
    }
    fn row() -> Value {
        json!({"category":2,"slot":3,"item_id":2000001,"bundle":2,"price":100,"stock":10,"equipment":null})
    }
    fn packet() -> Value {
        json!({"location":{"channel":1,"room":2},"owner":{"character_id":123,"name":"test"},"shop_id":4})
    }
    #[test]
    fn reject_invalid_filters_before_join_or_reservation() {
        let mut valid = plan();
        valid["watches"][0]["groups"][0]["reminder"] = json!({
            "equipment":"bonus","stock":"known","minPrice":0,"percentile":"all",
            "minUpgrades":0,"maxUpgrades":15,"minStock":1,"stats":[{"stat":"dex","min":1}]
        });
        assert!(valid_plan(&valid));
        for (field, bad) in [
            ("minUpgrades", json!(-1)),
            ("maxUpgrades", json!(16)),
            ("minPrice", json!(-1)),
            ("minStock", json!(0)),
            ("minStock", json!(1_000_000_001)),
            ("stock", json!("invalid")),
            ("percentile", json!("25")),
            ("equipment", json!("missing")),
            ("stats", json!([{"stat":"invalid"}])),
            ("stats", json!([{"stat":"dex","min":65536}])),
            ("stats", json!([{"stat":"","min":1}])),
            ("stats", Value::Null),
        ] {
            let mut bad_plan = valid.clone();
            bad_plan["watches"][0]["groups"][0]["reminder"][field] = bad;
            assert!(!valid_plan(&bad_plan), "{field}");
        }
        let g = &mut valid["watches"][0]["groups"][0];
        g["reminder"]["minUpgrades"] = 6.into();
        g["reminder"]["maxUpgrades"] = 5.into();
        assert!(!valid_plan(&valid));
        assert!(!valid_group(&json!({"cap":10,"buy":false})));
        assert!(!valid_group(&json!({"cap":0.0000001,"buy":true})));
    }
    #[test]
    fn listing_matches_old_client_and_caps() {
        let mut r = row();
        let mut p = plan();
        assert!(valid_plan(&p));
        assert_eq!(
            key(&packet(), &r),
            "4e309f11f052b3daf1c413efe7d6c340fab6feefa95065fe34efdb2df5cc0864"
        );
        assert_eq!(amount(&p, &r, 1000, 0), Some(7));
        assert_eq!(amount(&p, &r, 1000, 13), Some(1));
        assert_eq!(amount(&p, &r, 150, 0), Some(1));
        assert_eq!(amount(&p, &r, 99, 0), None);
        r["price"] = 101.into();
        assert_eq!(amount(&p, &r, 1000, 0), None);
        r["price"] = 100.into();
        p["watches"][0]["groups"][0]["reminder"]["stats"] = json!([{"stat":"dex","min":10}]);
        assert_eq!(amount(&p, &r, 1000, 0), None);
        p["watches"][0]["groups"][0]["buy"] = false.into();
        assert_eq!(amount(&p, &r, 1000, 0), None)
    }
    #[test]
    fn match_equal_stock_and_verify_equipment() -> Result<()> {
        let mut a = row();
        a["stock"] = 1.into();
        let mut b = a.clone();
        assert!(in_shop(&plan(), &[a.clone(), b.clone()], &a, 1000, 0).is_none());
        assert!(in_shop(&plan(), &[row()], &a, 1000, 0).is_none());
        b["slot"] = 7.into();
        assert_eq!(amount(&plan(), &a, 1000, 0), None);
        assert_eq!(
            in_shop(&plan(), &[a.clone(), b.clone()], &a, 1000, 0),
            Some(1)
        );
        b["price"] = 80.into();
        assert_eq!(in_shop(&plan(), &[a.clone(), b], &a, 1000, 0), None);
        let gear = json!({"watches":[{"item_id":1002000,"limit":1,"groups":[{"buy":true,"cap":100,"reminder":{"equipment":"bonus"}}]}]});
        let mut r = json!({"item_id":1002000,"price":92,"bundle":1,"stock":1,"equipment":{"status":"candidate","stats":[{"key":"dex","value":5}]}});
        assert!(enrich(&gear, |_| Ok(json!({}))).is_err());
        let checked = enrich(&gear, |ids| {
            assert_eq!(ids, "1002000");
            Ok(json!({"1002000":[["dex",5]]}))
        })?;
        assert_eq!(amount(&checked, &r, 1000, 0), None);
        r["equipment"]["stats"][0]["value"] = 6.into();
        assert_eq!(amount(&checked, &r, 1000, 0), Some(1));
        Ok(())
    }
    fn mock(path: &str, token: Option<&str>, b: Option<Value>) -> Result<Value> {
        assert!(token.is_some());
        let b = b.unwrap();
        assert!(crate::cloud::route(path, true));
        assert_eq!(b["run"], "run1");
        Ok(match path {
            JOIN => json!({"lease":"a".repeat(43),"expires_in":30}),
            BEAT => json!({"plan_version":1,"remaining":300}),
            RESERVE => {
                assert_eq!(b["quantity"], 3);
                assert_eq!(b["location"]["room"], 2);
                json!({"granted":2,"reservation":"r1","expires_in":30})
            }
            LEAVE => json!({"ok":true}),
            _ => panic!("unexpected endpoint"),
        })
    }
    #[test]
    fn clock_rejects_bad_and_expired_windows() {
        assert_eq!(epoch_seconds("1970-01-01T00:00:00.999999Z"), Some(0));
        assert_eq!(epoch_seconds("2024-02-29T00:00:00Z"), Some(1709164800));
        for v in [
            "2023-02-29T00:00:00Z",
            "2030-01-01T00:00:00.Z",
            "2030-01-01T12:00:60Z",
            "2030-01-01",
            "2030-01-01T00:00:00+01:00",
        ] {
            assert_eq!(epoch_seconds(v), None);
        }
    }
    #[test]
    fn lease_scope_and_partial_grant() -> Result<()> {
        let r = account::Record::parse(
            json!({"token":format!("cwd_{}","x".repeat(43)),"device":{"id":"local","name":"test"},"account":{"id":"abc","nickname":"test"}}),
        )?;
        let mut v = json!({"plan":plan(),"plan_version":1,"plan_stale":false,"id":"run1","participant":{"state":"invited"},"status":"running","started_by":"web","budget":300,"remaining":300,"ends_at":"2030-01-01T00:00:00Z"});
        assert!(Trade::join(&v, &r, 300, mock).is_err());
        v["started_by"] = "local".into();
        assert!(Trade::join(&v, &r, 400, mock).is_err());
        let mut expired = v.clone();
        expired["ends_at"] = "2000-01-01T00:00:00Z".into();
        assert!(Trade::join(&expired, &r, 300, |_, _, _| panic!("expired join")).is_err());
        let mut broken = Trade::join(&v, &r, 300, mock)?;
        broken.send = |_, _, _| Ok(json!({"plan_version":1,"remaining":301}));
        assert!(broken.beat().is_err() && !broken.valid());
        let mut t = Trade::join(&v, &r, 300, mock)?;
        v["participant"]["state"] = "active".into();
        assert!(t.accepts(&v));
        v["spent_here"] = 220.into();
        v["remaining"] = 80.into();
        assert!(t.sync_funds(&v));
        assert_eq!(t.funds(20), 80);
        assert_eq!(t.funds(240), 60);
        let mut other = v.clone();
        other["id"] = "other".into();
        other["spent_here"] = 1.into();
        assert!(!t.sync_funds(&other));
        assert_eq!(t.funds(20), 80);
        v["spent_here"] = 0.into();
        v["remaining"] = 300.into();
        assert!(t.sync_funds(&v));
        for (key, value) in [
            ("plan_stale", json!(true)),
            ("plan_stale", Value::Null),
            ("plan", json!({})),
            ("budget", json!(301)),
            ("ends_at", json!("later")),
            ("started_by", json!("other")),
            ("plan_version", json!(2)),
        ] {
            let mut changed = v.clone();
            changed[key] = value;
            assert!(!t.accepts(&changed));
        }
        t.remaining.store(99, Ordering::Release);
        assert!(t.funds(0) <= 99);
        assert!(t.reserve(&packet(), &row(), "test", 2)?.is_none());
        t.beat()?;
        let k = key(&packet(), &row());
        t.spent_here.store(220, Ordering::Release);
        assert!(t.reserve(&packet(), &row(), &k, 3)?.is_none());
        t.spent_here.store(0, Ordering::Release);
        let mut changed = row();
        changed["price"] = 99.into();
        assert!(t.reserve(&packet(), &changed, &k, 3).is_err());
        changed["stock"] = 0.into();
        assert!(t.reserve(&packet(), &changed, &k, 3)?.is_none());
        let o = t.reserve(&packet(), &row(), &k, 3)?.unwrap();
        assert_eq!((o.qty, o.total, o.units), (2, 200, 4));
        let home =
            std::env::temp_dir().join(format!("ob-settle-{}-{}", std::process::id(), crate::now()));
        t.send = |path, _, _| {
            assert_eq!(path, SETTLE);
            Err("offline".into())
        };
        let pending = crate::settlement::Pending::begin(&home, &t.device, &o)?;
        assert!(t.settle(pending, "bought", "").is_err());
        assert!(!t.valid());
        let dir = home.join("settlements").join("local");
        let path = dir.join("r1.json");
        assert!(!std::fs::read_to_string(&path)?.contains(&r.token));
        retry(&home, &r, |p, _, v| {
            assert_eq!(p, SETTLE);
            assert_eq!(
                v.unwrap(),
                json!({"reservation":"r1","status":"bought","quantity":2,"spent":200,"reason":""})
            );
            Ok(json!({"ok":true}))
        })?;
        retry(&home, &r, |_, _, _| panic!("second settlement"))?;
        assert!(!path.exists());
        std::fs::remove_file(dir.join("queue.lock"))?;
        std::fs::remove_dir(dir)?;
        std::fs::remove_dir(home.join("settlements"))?;
        std::fs::remove_dir(home)?;
        t.send = mock;
        t.leave();
        assert!(!t.valid());
        assert!(t.reserve(&packet(), &row(), &k, 3).is_err());
        Ok(())
    }
}
