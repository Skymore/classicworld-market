//! Default 72-hour median, fallback to NPC prices. Unknowns stay visible.
use crate::{business::Stats, ledger::Segment, Result};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::Path,
};
type Pending = BTreeMap<(u32, bool), usize>;
const NPC: &[(u32, u64)] = include!(concat!(env!("OUT_DIR"), "/npc.rs"));
#[derive(Default, Serialize, Deserialize)]
struct Quote {
    #[serde(default)]
    at: f64,
    name: Option<String>,
    key_stats: Option<Vec<String>>,
    upgrades: Option<u8>,
    #[serde(default)]
    groups: Vec<Group>,
    typical: Option<f64>,
    npc_sell: Option<f64>,
    npc_shop: Option<f64>,
}
#[derive(Default, Serialize, Deserialize)]
pub struct Book {
    #[serde(skip, default = "crate::settings::current")]
    pub rules: std::sync::Arc<crate::settings::Settings>,
    #[serde(default)]
    pub maps: BTreeMap<u32, serde_json::Value>,
    #[serde(default)]
    pub mobs: BTreeMap<u32, serde_json::Value>,
    items: BTreeMap<u32, Quote>,
}
pub fn basic_drop(id: u32) -> bool {
    matches!(id / 10000, 200..=202 | 401 | 402) || matches!(id / 1000, 4000 | 4004)
}
// A historical row uses its own exclusion lists and today's price cache.
// Share the quote/maps tables and clone settings only when the lists differ.
pub(crate) struct RecordBook<'a> {
    source: &'a Book,
    pub(crate) rules: std::sync::Arc<crate::settings::Settings>,
}
impl std::ops::Deref for RecordBook<'_> {
    type Target = Book;
    fn deref(&self) -> &Book {
        self.source
    }
}
impl RecordBook<'_> {
    // Before 0.8.3 a drop had no slot field. Only a missing field may
    // inherit the site's full slot count. Explicit null stays unknown.
    pub fn legacy_slots(&self, id: u32, row: &serde_json::Value) -> Option<u8> {
        match row.get("remaining_upgrades") {
            Some(v) => u8::try_from(v.as_u64()?).ok(),
            None => self.items.get(&id)?.upgrades,
        }
    }
    pub fn legacy(
        &self,
        id: u32,
        row: &serde_json::Value,
        slots: u8,
    ) -> Option<(f64, &'static str)> {
        if self.rules.price_basis == "npc" || self.rules.override_for(id, false).is_some() {
            return self.quote(id, false);
        }
        let quote = self.items.get(&id)?;
        let stats = row["stats"]
            .as_array()?
            .iter()
            .map(|r| Some((r["key"].as_str()?.to_owned(), r["value"].as_i64()?)))
            .collect::<Option<Vec<_>>>()?;
        quote.estimate(stats, Some(slots), 0)
    }
    pub fn quote(&self, id: u32, used: bool) -> Option<(f64, &'static str)> {
        self.source.quote_with(id, used, &self.rules)
    }
    pub fn price(&self, id: u32, used: bool) -> Option<f64> {
        self.quote(id, used).map(|q| q.0)
    }
    pub fn gear(&self, p: &crate::gear::Piece) -> Option<(f64, &'static str)> {
        self.source.gear_with(p, &self.rules)
    }
}
impl Book {
    pub(crate) fn for_record(&self, s: &Segment) -> RecordBook<'_> {
        let mut rules = self.rules.clone();
        if let Some(ended) = &s.excluded {
            let enabled = !ended.loot.is_empty() || !ended.used.is_empty();
            if rules.exclude_enabled != enabled
                || (enabled
                    && (ended.loot != rules.exclude_loot || ended.used != rules.exclude_used))
            {
                let r = std::sync::Arc::make_mut(&mut rules);
                r.exclude_enabled = enabled;
                r.exclude_loot.clone_from(&ended.loot);
                r.exclude_used.clone_from(&ended.used);
            }
        }
        RecordBook {
            source: self,
            rules,
        }
    }
    // Only a positive server fact disqualifies a map. Unknown maps still arm.
    pub fn towns(&self) -> BTreeSet<u32> {
        self.maps
            .iter()
            .filter_map(|(&id, row)| (row["is_town"] == true).then_some(id))
            .collect()
    }

    // Tracker.ground_drop, drop_view and finds use market quotes, even
    // when loot is hidden from the user's income or valued at NPC prices.
    pub(crate) fn priced_finds(&self) -> BTreeMap<u32, f64> {
        self.items
            .keys()
            .filter_map(|&id| Some((id, self.ground_price(id, None)?)))
            .collect()
    }
    pub(crate) fn ground_price(&self, id: u32, gear: Option<&crate::gear::Piece>) -> Option<f64> {
        gear.and_then(|p| self.estimate_gear(p))
            .map(|v| v.0)
            .or_else(|| self.base_quote(id, false, false).map(|q| q.0))
    }
    pub(crate) fn default_sell(id: u32) -> Option<f64> {
        if id == 2020027 {
            return Some(750.);
        }
        NPC.binary_search_by_key(&id, |x| x.0)
            .ok()
            .map(|i| NPC[i].1 as f64)
    }

    pub fn map_name(&self, id: u32) -> Option<&str> {
        const NAMES: &[(u32, &str)] = include!(concat!(env!("OUT_DIR"), "/map_names.rs"));
        self.maps
            .get(&id)
            .and_then(|m| m["name"].as_str())
            .filter(|s| !s.is_empty())
            .or_else(|| {
                NAMES
                    .binary_search_by_key(&id, |v| v.0)
                    .ok()
                    .map(|i| NAMES[i].1)
            })
    }
    pub fn name(&self, id: u32) -> String {
        match id {
            4000156 => return "肋骨".into(),
            4000157 => return "骨盆".into(),
            _ => {}
        }
        self.items
            .get(&id)
            .and_then(|q| q.name.as_ref())
            .filter(|v| v.len() <= 120 && !v.chars().any(char::is_control))
            .cloned()
            .unwrap_or_else(|| crate::assist::name(-(id as i32)))
    }
    pub fn load() -> Self {
        crate::home()
            .ok()
            .and_then(|p| {
                let local = p.join("prices.json");
                if local.exists() {
                    crate::sync::read(&local).ok()
                } else {
                    crate::sync::read(
                        &p.with_file_name("ClassicWorldMarket")
                            .join("captures/grind/prices.json"),
                    )
                    .ok()
                }
            })
            .and_then(|v| serde_json::from_value(v).ok())
            .unwrap_or_else(|| Self {
                rules: crate::settings::current(),
                ..Self::default()
            })
    }
    pub fn price(&self, id: u32, cost: bool) -> Option<f64> {
        self.price_with(id, cost, &self.rules)
    }
    fn price_with(&self, id: u32, cost: bool, rules: &crate::settings::Settings) -> Option<f64> {
        self.quote_with(id, cost, rules).map(|q| q.0)
    }
    fn quote_with(
        &self,
        id: u32,
        cost: bool,
        rules: &crate::settings::Settings,
    ) -> Option<(f64, &'static str)> {
        if cost && matches!(id / 10000, 207 | 233) {
            return Some((0., "飞镖子弹不计"));
        }
        rules
            .override_for(id, cost)
            .or_else(|| self.base_quote(id, cost, rules.price_basis == "npc"))
    }
    fn base_quote(&self, id: u32, cost: bool, npc_only: bool) -> Option<(f64, &'static str)> {
        if id == 2020027 {
            return Some((750., "按回复量"));
        }
        let row = self.items.get(&id);
        let typical = row.and_then(|r| r.typical).filter(|p| *p > 0.);
        let known = row.map(|_| (0., "无价格"));
        if cost {
            return typical
                .map(|v| (v, "成交中位"))
                .or_else(|| row?.npc_shop.map(|v| (v, "商店价")))
                .or(known);
        }
        let npc = row
            .and_then(|r| r.npc_sell)
            .filter(|&n| n > 0.)
            .or_else(|| Self::default_sell(id));
        typical
            .filter(|p| !npc_only && (id / 10000 != 400 || npc.is_none_or(|sell| *p > sell * 1.3)))
            .map(|v| (v, "成交中位"))
            .or_else(|| npc.map(|v| (v, "NPC 回收价")))
            .or(known)
    }
    pub fn gear(&self, p: &crate::gear::Piece) -> Option<(f64, &'static str)> {
        self.gear_with(p, &self.rules)
    }
    fn gear_with(
        &self,
        p: &crate::gear::Piece,
        rules: &crate::settings::Settings,
    ) -> Option<(f64, &'static str)> {
        if let Some(v) = rules.override_for(p.id, false) {
            return Some(v);
        }
        if rules.price_basis == "npc" {
            return self.quote_with(p.id, false, rules);
        }
        self.estimate_gear(p)
    }
    fn estimate_gear(&self, p: &crate::gear::Piece) -> Option<(f64, &'static str)> {
        let quote = self.items.get(&p.id)?;
        let stats = p
            .stats()
            .filter(|(_, k, _)| !k.is_empty())
            .map(|(_, k, n)| (k.to_owned(), i64::from(n)))
            .collect();
        quote.estimate(stats, p.remaining_upgrades, (p.mask >> 8) & 1)
    }
    // The local ledger preserves fractional medians. Pending prices count
    // transactions, not units or distinct kinds. Runs reference their
    // segments, which own the pickup and use timestamps.
    pub fn value(&self, s: &Segment, stats: &Stats) -> (f64, f64, usize) {
        let (loot, cost, mut missing) = self.value_with(s, &self.for_record(s).rules);
        if !missing.is_empty() {
            let mut parts = s
                .indices
                .iter()
                .filter_map(|&i| stats.segments.get(i))
                .peekable();
            let fallback = parts.peek().is_none().then_some(s);
            for part in parts.chain(fallback) {
                for (id, qty) in part.track.item_events() {
                    if let Some(events) = missing.get_mut(&(id, qty < 0)) {
                        *events += 1;
                    }
                }
            }
        }
        // Old snapshots without individual events still report each
        // distinct unknown item and direction at least once.
        (loot, cost, missing.values().map(|&n| n.max(1)).sum())
    }
    // Only Tracker.queue_upload rounds the two totals, once per public
    // map segment, even when this account hides particular items.
    pub(crate) fn map_value(&self, s: &Segment) -> (u64, u64, usize) {
        let mut rules = self.rules.clone();
        if rules.exclude_enabled {
            std::sync::Arc::make_mut(&mut rules).exclude_enabled = false;
        }
        let (loot, cost, missing) = self.value_with(s, &rules);
        (
            loot.round_ties_even() as u64,
            cost.round_ties_even() as u64,
            missing.len(),
        )
    }
    fn value_with(&self, s: &Segment, rules: &crate::settings::Settings) -> (f64, f64, Pending) {
        let mut missing = BTreeMap::new();
        let mut remaining = s.loot.clone();
        let mut by_piece = 0.;
        for p in &s.gear {
            if let Some(n) = remaining.get_mut(&p.id).filter(|n| **n > 0) {
                if let Some((value, _)) = self.gear_with(p, rules) {
                    *n -= 1;
                    by_piece += value;
                }
            }
        }
        remaining.retain(|_, n| *n > 0);
        let mut total = |rows: &BTreeMap<u32, u64>, cost| {
            rows.iter()
                .map(|(&id, &n)| {
                    self.price_with(id, cost, rules)
                        .filter(|v| *v >= 0. && *v <= 1e13)
                        .unwrap_or_else(|| {
                            missing.insert((id, cost), 0);
                            0.
                        })
                        * n as f64
                })
                .sum::<f64>()
        };
        (
            by_piece + total(&remaining, false),
            total(&s.consumption, true),
            missing,
        )
    }
    pub fn basic(&self, seg: &Segment) -> f64 {
        let book = self.for_record(seg);
        seg.loot
            .iter()
            .filter(|&(&id, _)| basic_drop(id))
            .map(|(&id, &qty)| book.price(id, false).unwrap_or(0.) * qty as f64)
            .sum()
    }
    pub fn summary(&self, stats: &Stats) -> String {
        let (mut loot, mut cost, mut pending) = (0., 0., 0);
        for s in &stats.runs {
            let (l, c, m) = self.value(s, stats);
            loot += l;
            cost += c;
            pending += m;
        }
        let mut details = String::new();
        for p in stats.runs.iter().flat_map(|r| &r.gear).take(100) {
            let (n, label) = self.gear(p).unwrap_or_else(|| {
                self.price(p.id, false)
                    .map_or((0., "缺价"), |v| (v, "通用估值"))
            });
            details.push_str(&format!(
                "\r\n装备 {}    剩余升级 {}    {}    {}",
                p.id,
                crate::business::show(p.remaining_upgrades),
                label,
                n
            ));
        }
        if self.rules.performance.enabled {
            let basic = stats.runs.iter().map(|s| self.basic(s)).sum();
            let points = self.rules.performance.points(
                stats
                    .runs
                    .iter()
                    .map(Segment::net_exp)
                    .fold(0i64, i64::saturating_add),
                stats.mesos,
                loot,
                basic,
                cost,
                stats.runs.iter().map(|s| s.active).sum(),
            );
            details.insert_str(0, &format!("\r\n绩效积分 {points:.2}"));
        }
        // The capture-time setting already controls Event::Spent. A later
        // preference change cannot erase an existing ledger debit.
        let spent = stats.mesos_spent;
        format!(
            "拾取估值 {loot}    消耗成本 {cost}    估算净收益 {}    缺价 {pending} 项{details}",
            stats.mesos as f64 + loot - cost - spent as f64
        )
    }
    pub fn refresh(stats: &Stats, member: &Path) -> Result<String> {
        let ids = stats
            .loot
            .keys()
            .chain(stats.consumption.keys())
            .copied()
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect::<Vec<_>>();

        let maps = stats
            .segments
            .iter()
            .filter_map(|s| s.map)
            .chain(stats.map)
            .filter(|id| (1..1_000_000_000).contains(id))
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect::<Vec<_>>();
        let mobs = stats
            .segments
            .iter()
            .flat_map(|s| s.mobs.keys().copied())
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect::<Vec<_>>();
        Ok(Self::fetch(ids, maps, mobs, member)?.summary(stats))
    }
    fn fetch(ids: Vec<u32>, maps: Vec<u32>, mobs: Vec<u32>, member: &Path) -> Result<Book> {
        // Serialize cache updates without holding any capture or window lock.
        static WRITER: std::sync::Mutex<()> = std::sync::Mutex::new(());
        let _write = WRITER.lock().map_err(|_| "估价缓存写入失败")?;
        let token = crate::identity::load(member)?;
        let mut book = Book::load();
        let chunk =
            |list: &Vec<u32>, i: usize| list.iter().skip(i).take(100).copied().collect::<Vec<_>>();
        let ids_csv = |v: &[u32]| v.iter().map(u32::to_string).collect::<Vec<_>>().join(",");
        for i in (0..ids.len().max(maps.len()).max(mobs.len())).step_by(100) {
            let group = chunk(&ids, i);
            let world = chunk(&maps, i);
            let monsters = chunk(&mobs, i);
            let q = format!(
                "{}&maps={}&mobs={}",
                ids_csv(&group),
                ids_csv(&world),
                ids_csv(&monsters)
            );
            let data = crate::sync::request(
                "mxd.ruit.me",
                &format!("/api/v1/grind/prices?ids={q}"),
                Some(&token),
                &[],
                4 * 1024 * 1024,
            )?;
            let values: serde_json::Value = serde_json::from_slice(&data)?;
            let rows = values["prices"].as_object().ok_or("价格格式错误")?;
            for (kind, keys, dest) in [
                ("maps", &world, &mut book.maps),
                ("mobs", &monsters, &mut book.mobs),
            ] {
                for key in keys {
                    if let Some(row) = values[kind].get(key.to_string()).filter(|r| r.is_object()) {
                        dest.insert(*key, row.clone());
                    } else {
                        // An unknown catalog ID is not a transport failure. Do not
                        // request the same missing entry every five seconds.
                        dest.entry(*key).or_insert_with(|| serde_json::json!({}));
                    }
                }
            }
            for id in &group {
                let mut row: Quote = if let Some(v) = rows.get(&id.to_string()) {
                    serde_json::from_value(v.clone())?
                } else {
                    book.items.remove(id).unwrap_or_default()
                };
                row.at = crate::now();
                book.items.insert(*id, row);
            }
        }
        let dir = crate::home()?;
        fs::create_dir_all(&dir)?;
        let tmp = dir.join(format!(
            "prices-{}-{}.part",
            std::process::id(),
            crate::now()
        ));
        let mut f = fs::File::create_new(&tmp)?;
        let result = (|| -> Result<()> {
            serde_json::to_writer(&mut f, &book)?;
            f.sync_all()?;
            drop(f);
            fs::rename(&tmp, dir.join("prices.json"))?;
            Ok(())
        })();
        if result.is_err() {
            let _ = fs::remove_file(tmp);
        }
        result?;
        Ok(book)
    }
}
#[test]
fn fractional_prices_stay_exact_until_the_public_map_upload() {
    use crate::ledger::Event::*;
    let mut s = Stats::default();
    let mut book = Book::default();
    for (id, value) in [(4010000, 5.25), (2000000, 3.5)] {
        book.items.insert(
            id,
            Quote {
                typical: Some(value),
                ..Default::default()
            },
        );
    }
    for t in 1..=3 {
        s.account(Some(1), t as f64, Gain(10));
    }
    s.account(Some(1), 4., Item(4010000, 1));
    s.account(Some(1), 5., Item(4010000, 1));
    s.account(Some(1), 6., Used(2000000, 1, false));
    let run = s.current_run(61.).unwrap();
    let local = crate::details::row(&run, &s, &book, "active", None, 61.);
    assert_eq!(local["item_value"], 10.5);
    assert_eq!(local["consume_cost"], 3.5);
    assert_eq!(local["net"], 7.);
    assert_eq!(local["net_per_hour"], 7. * 3600. / run.active);
    assert_eq!(book.map_value(&run), (10, 4, 0));
    assert_eq!(local["loot"][0]["basis"], "成交中位");
}

#[test]
fn pending_is_per_event_and_distinguishes_unknown_from_confirmed_unpriced() {
    use crate::ledger::Event::*;
    let mut s = Stats::default();
    let mut book = Book::default();
    let item = 2999999;
    for t in 1..=3 {
        s.account(Some(1), t as f64, Gain(10));
    }
    s.account(Some(1), 4., Item(item, 50));
    s.account(Some(1), 5., Item(item, 2));
    s.account(Some(1), 6., Used(item, 3, false));
    s.account(Some(1), 7., Used(item, 1, true));
    let run = s.current_run(10.).unwrap();
    assert_eq!(book.value(&run, &s), (0., 0., 4));
    let rules = std::sync::Arc::make_mut(&mut book.rules);
    rules.exclude_enabled = true;
    rules.exclude_used.insert(item);
    assert_eq!(book.value(&run, &s), (0., 0., 2));
    book.items.insert(item, Quote::default());
    assert_eq!(book.value(&run, &s), (0., 0., 0));
    assert_eq!(
        book.for_record(&run).quote(item, false),
        Some((0., "无价格"))
    );
}

#[test]
fn cutoff_and_cost() {
    let mut b = Book::default();
    b.items.insert(
        4000000,
        Quote {
            typical: Some(130.),
            npc_sell: Some(100.),
            npc_shop: Some(50.),
            ..Default::default()
        },
    );
    assert_eq!(b.price(4000000, false), Some(100.));
    assert_eq!(b.price(4000000, true), Some(130.));
    assert_eq!(b.price(2020027, true), Some(750.));
    assert_eq!(b.price(2070001, true), Some(0.));
}

type Attrs = Vec<(String, i64)>;
#[derive(Default, Serialize, Deserialize)]
struct Group {
    key: String,
    #[serde(default)]
    recent: Vec<f64>,
    #[serde(default)]
    older: Vec<f64>,
    asks: Option<Vec<f64>>,
    median: Option<f64>,
    lowest_ask: Option<f64>,
}
fn usable(v: &f64) -> bool {
    v.is_finite() && (0.0..=1e13).contains(v)
}
fn median(mut v: Vec<f64>) -> f64 {
    v.sort_unstable_by(f64::total_cmp);
    (v[v.len() / 2] + v[(v.len() - 1) / 2]) / 2.
}
impl Quote {
    fn estimate(
        &self,
        mut mine: Attrs,
        slots: Option<u8>,
        unknown: u32,
    ) -> Option<(f64, &'static str)> {
        mine.retain(|(k, _)| {
            self.key_stats.as_ref().map_or_else(
                || {
                    !matches!(
                        k.as_str(),
                        "weapon_defense" | "magic_defense" | "pdd" | "mdd"
                    )
                },
                |keys| keys.contains(k),
            )
        });
        mine.sort();
        let key = serde_json::to_string(&(&mine, slots, unknown)).ok()?;
        let legacy = || {
            let mut same = self.groups.iter().filter(|g| g.key == key);
            same.clone()
                .find_map(|g| g.median.filter(usable).map(|p| (p, "同属性成交中位")))
                .or_else(|| {
                    same.find_map(|g| g.lowest_ask.filter(usable).map(|p| (p, "同属性最低挂单")))
                })
        };
        if self.groups.iter().any(|g| g.asks.is_none()) {
            return legacy();
        }
        let score = |pairs: &Attrs| {
            pairs
                .iter()
                .map(|(k, n)| {
                    i128::from(*n)
                        * if matches!(k.as_str(), "weapon_attack" | "magic_attack") {
                            3
                        } else {
                            1
                        }
                })
                .sum::<i128>()
        };
        let target = score(&mine);
        let (mut recent, mut pool, mut near) = (vec![], vec![], vec![]);
        for group in &self.groups {
            let Ok(v) = serde_json::from_str::<serde_json::Value>(&group.key) else {
                continue;
            };
            let Some(up) = v.get(1) else { continue };
            if up != &serde_json::json!(slots) {
                continue;
            }
            let Ok(mut attrs) = serde_json::from_value::<Attrs>(v[0].clone()) else {
                continue;
            };
            attrs.sort();
            let prices = group
                .older
                .iter()
                .chain(group.asks.iter().flatten())
                .copied()
                .filter(usable);
            if attrs == mine {
                recent.extend(group.recent.iter().copied().filter(usable));
                pool.extend(prices);
            }
            near.push(((score(&attrs) - target).abs(), group));
        }
        if recent.len() >= 3 {
            return Some((median(recent), "同属性成交中位"));
        }
        pool.extend(recent);
        if !pool.is_empty() {
            return Some((median(pool), "同属性成交加在售"));
        }
        near.sort_by_key(|r| r.0);
        let mut cut = None;
        for (gap, g) in near {
            if cut.is_some_and(|n| gap > n) {
                break;
            }
            pool.extend(
                g.recent
                    .iter()
                    .chain(&g.older)
                    .chain(g.asks.iter().flatten())
                    .copied()
                    .filter(usable),
            );
            if pool.len() >= 3 {
                cut = Some(gap)
            }
        }
        if !pool.is_empty() {
            Some((median(pool), "相近属性"))
        } else {
            legacy()
        }
    }
}
#[test]
fn exact_pool_near_ties_and_legacy() {
    let mut q = Quote::default();
    let row = |a, u, prices| Group {
        key: serde_json::json!([[["weapon_attack", a]], u, 0]).to_string(),
        recent: prices,
        asks: Some(vec![]),
        ..Default::default()
    };
    let price = |q: &Quote| {
        q.estimate(
            vec![("weapon_attack".into(), 10), ("pdd".into(), 55)],
            Some(7),
            0,
        )
    };
    q.groups = vec![
        row(9, 7, vec![1., 2., 3.]),
        row(11, 7, vec![7., 8., 9.]),
        row(10, 6, vec![99.]),
    ];
    assert_eq!(price(&q), Some((5., "相近属性")));
    let mut r = row(10, 7, vec![100.]);
    r.asks = Some(vec![250.]);
    q.groups.push(r);
    assert_eq!(price(&q), Some((175., "同属性成交加在售")));
    q.groups[3].recent.extend([50., 90.]);
    assert_eq!(price(&q), Some((90., "同属性成交中位")));
    q.groups[3].asks = None;
    q.groups[3].lowest_ask = Some(81.);
    assert_eq!(price(&q), Some((81., "同属性最低挂单")));
}

#[test]
fn basis_and_manual_prices() {
    let mut b = Book::default();
    let p = crate::gear::Piece {
        id: 1000001,
        ..Default::default()
    };
    b.items.insert(
        p.id,
        Quote {
            typical: Some(99.),
            npc_sell: Some(12.),
            ..Default::default()
        },
    );
    std::sync::Arc::make_mut(&mut b.rules).price_basis = "npc".into();
    assert_eq!(b.gear(&p).unwrap().0, 12.);
    let r = std::sync::Arc::make_mut(&mut b.rules);
    r.loot_prices.insert(p.id, 54.);
    r.use_prices.insert(2000001, 17.);
    assert_eq!(b.gear(&p).unwrap().0, 54.);
    assert_eq!(b.price(2000001, true), Some(17.));
    std::sync::Arc::make_mut(&mut b.rules).price_basis = "none".into();
    assert_eq!(b.price(p.id, false), Some(0.));
    assert_eq!(b.price(2000001, true), Some(17.));
}

// The display reads a single immutable cache while a background task updates
// the next one. Never access the network from replay or the packet callback.
#[derive(Default)]
pub struct Refresh {
    next: f64,
    loader: Option<std::thread::JoinHandle<Result<Book>>>,
}
fn wanted(s: &Stats, book: &Book, t: f64) -> (Vec<u32>, Vec<u32>, Vec<u32>) {
    let valid = |id: &u32| (1..1_000_000_000).contains(id);
    let ids = s
        .loot
        .keys()
        .chain(s.consumption.keys())
        .chain(&s.wanted_items)
        .copied()
        .filter(valid)
        .filter(|id| {
            book.items
                .get(id)
                .is_none_or(|row| !(0.0..=1800.).contains(&(t - row.at)))
        })
        .take(100)
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    let maps = s
        .map
        .into_iter()
        .chain(s.segments.iter().rev().filter_map(|v| v.map))
        .filter(valid)
        .filter(|id| !book.maps.contains_key(id))
        .take(100)
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    let mobs = s
        .segments
        .iter()
        .rev()
        .flat_map(|v| v.mobs.keys().copied())
        .filter(valid)
        .filter(|id| !book.mobs.contains_key(id))
        .take(100)
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    (ids, maps, mobs)
}
impl Refresh {
    pub fn poll(&mut self, s: &mut Stats, book: &mut Book, t: f64) {
        if self.loader.as_ref().is_some_and(|w| !w.is_finished()) {
            return;
        }
        if let Some(worker) = self.loader.take() {
            match worker.join() {
                Ok(Ok(mut next)) => {
                    s.towns = next.towns();
                    next.rules = s.rules.clone();
                    s.priced_finds = next.priced_finds();
                    *book = next;
                }
                _ => self.next = t + 60.,
            }
        }
        if cfg!(test) || !s.rules.enabled || !s.rules.upload || t < self.next {
            return;
        }
        self.next = t + 5.;
        s.wanted_items.retain(|id| {
            book.items
                .get(id)
                .is_none_or(|q| !(0.0..=1800.).contains(&(t - q.at)))
        });
        let (ids, maps, mobs) = wanted(s, book, t);
        if ids.is_empty() && maps.is_empty() && mobs.is_empty() {
            return;
        }
        self.loader = std::thread::Builder::new()
            .name("grind-prices".into())
            .spawn(move || Book::fetch(ids, maps, mobs, &crate::home()?.join("member.json")))
            .ok();
    }
}
#[test]
fn cached_prices_expire_and_map_names_fall_back() {
    let mut book = Book::default();
    assert_eq!(book.map_name(1), Some("蘑菇镇 - 西入口"));
    let mut s = Stats {
        map: Some(1),
        ..Default::default()
    };
    s.loot.insert(2000001, 1);
    s.consumption.insert(2000001, 1);
    assert_eq!(wanted(&s, &book, 3000.), (vec![2000001], vec![1], vec![]));
    book.maps
        .insert(1, serde_json::json!({"name":"更新后","is_town":true}));
    book.items.insert(
        2000001,
        Quote {
            at: 1200.,
            ..Default::default()
        },
    );
    assert_eq!(book.map_name(1), Some("更新后"));
    assert_eq!(wanted(&s, &book, 3000.), (vec![], vec![], vec![]));
    assert_eq!(wanted(&s, &book, 3001.).0, vec![2000001]);
}
