//! Navigation hints only. No remote quote can be passed to the local purchaser.
use crate::{buyer, channels::Tour, Result};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, VecDeque};
type Place = (u8, u8);
type Key = [u8; 32];
const AGE: f64 = 12. * 3600.;
#[derive(Default)]
pub struct Targets {
    sources: [Vec<Hint>; 2],
    done: HashMap<Key, (Key, f64)>,
    order: VecDeque<Key>,
    pending: Option<(Place, Vec<(Key, Key)>)>,
    recent_only: bool,
}
struct Hint {
    place: Place,
    observed: f64,
    expires: f64,
    owner: String,
    key: Key,
    identity: Key,
}
#[derive(Default)]
struct Shop {
    observed: f64,
    offers: Vec<Key>,
}
impl Targets {
    pub fn includes(&self, packet: &Value, now: f64) -> bool {
        self.sources[0].iter().any(|h| {
            h.observed <= now
                && now <= h.expires
                && packet["owner"]["name"] == h.owner
                && packet["location"]["channel"] == h.place.0
                && packet["location"]["room"] == h.place.1
        })
    }
    pub fn has_recent(&self, now: f64) -> bool {
        self.sources[0]
            .iter()
            .any(|h| h.observed <= now && now <= h.expires)
    }
    pub fn refresh_recent(
        &mut self,
        reply: Option<&Value>,
        run: &str,
        version: u64,
        plan: &Value,
        now: f64,
    ) {
        let scoped = reply.filter(|v| {
            plan["scan"]["mode"] == "recent"
                && v["run"] == run
                && v["plan_version"] == version
                && v["live"] == false
        });
        self.refresh(false, scoped.unwrap_or(&Value::Null), plan, now);
    }
    pub fn refresh(&mut self, live: bool, data: &Value, plan: &Value, now: f64) {
        self.recent_only = plan["scan"]["mode"] == "recent";
        let max_age = if self.recent_only {
            plan["scan"]["recent_minutes"]
                .as_u64()
                .unwrap_or_default()
                .min(1440) as f64
                * 60.
        } else {
            AGE
        };
        // sweep_routes.targets groups minimum stock within one owner,
        // location, price, bundle and equipment identity. Aggregate hints
        // here only. No remote quantity is forwarded to the buyer.
        let mut rows = Vec::new();
        let mut totals = HashMap::<Key, Option<u64>>::new();
        for r in data["listings"].as_array().into_iter().flatten().take(8192) {
            let loc = &r["location"];
            let (Some(ch @ 1..=40), Some(room @ 1..=20), Some(owner), Some(observed)) = (
                loc["channel"].as_u64(),
                loc["room"].as_u64(),
                r["owner_name"].as_str(),
                r["observed"].as_f64(),
            ) else {
                continue;
            };
            if r["source"] != "packet"
                || owner.is_empty()
                || !(0.0..=max_age).contains(&(now - observed))
                || ["item_id", "price", "stock", "bundle"]
                    .iter()
                    .any(|&k| r[k].as_u64().is_none_or(|n| n == 0))
            {
                continue;
            }
            let group: Key = Sha256::digest(
                json!([
                    ch,
                    room,
                    owner,
                    r["item_id"],
                    r["price"],
                    r["bundle"],
                    r["equipment"]
                ])
                .to_string(),
            )
            .into();
            let total = totals.entry(group).or_insert(Some(0));
            *total = total.and_then(|n| n.checked_add(r["stock"].as_u64()?));
            rows.push(((ch as u8, room as u8), owner, observed, group, r));
        }
        let mut shops = HashMap::<(Place, &str), Shop>::new();
        for (place, owner, observed, group, row) in rows {
            let Some(stock) = totals[&group] else {
                continue;
            };
            let mut candidate = row.clone();
            candidate["stock"] = stock.into();
            if buyer::amount(plan, &candidate, u64::MAX, 0).is_none() {
                continue;
            }
            let shop = shops.entry((place, owner)).or_default();
            shop.observed = shop.observed.max(observed);
            shop.offers.push(
                Sha256::digest(
                    json!([
                        row["item_id"],
                        row["slot"],
                        row["price"],
                        row["bundle"],
                        row["stock"],
                        row["equipment"]
                    ])
                    .to_string(),
                )
                .into(),
            );
        }
        let mut hints = Vec::with_capacity(shops.len());
        for ((place, owner), mut shop) in shops {
            // Slot order and timestamps are irrelevant. A removed offer,
            // changed stock or price must allow a fresh navigation hint.
            shop.offers.sort_unstable();
            let mut hash = Sha256::new();
            hash.update(json!([place, owner]).to_string());
            let identity: Key = hash.clone().finalize().into();
            for offer in shop.offers {
                hash.update(offer);
            }
            let key: Key = hash.finalize().into();
            hints.push(Hint {
                place,
                owner: owner.into(),
                observed: shop.observed,
                expires: shop.observed + max_age,
                key,
                // run_recent remembers only the last offers per owner.
                // Live priority deliberately remembers every completed
                // fingerprint over the full 12-hour window.
                identity: if self.recent_only { identity } else { key },
            });
        }
        hints.sort_unstable_by(|a, b| {
            b.observed
                .total_cmp(&a.observed)
                .then(a.place.1.cmp(&b.place.1))
                .then(a.place.0.cmp(&b.place.0))
                .then(a.owner.cmp(&b.owner))
        });
        self.sources[usize::from(live)] = hints;
    }
    fn next(&mut self, now: f64) -> Option<Place> {
        self.take_hint(now, false)
    }
    fn at_checkpoint(&mut self, now: f64) -> Option<Place> {
        // A late initial response can arrive after the ordinary route has
        // started. Accept it at a safe boundary without outranking live hits.
        self.take_hint(now, true).or_else(|| self.next(now))
    }
    fn take_hint(&mut self, now: f64, live_only: bool) -> Option<Place> {
        if self.pending.is_some() {
            return None;
        }
        let cooldown = if self.recent_only { 300. } else { AGE };
        while let Some(&k) = self.order.front() {
            if self.done[&k].1 > now - cooldown {
                break;
            }
            self.order.pop_front();
            self.done.remove(&k);
        }
        let eligible = |h: &&Hint| {
            h.observed <= now
                && now <= h.expires
                && self
                    .done
                    .get(&h.identity)
                    .is_none_or(|(key, _)| *key != h.key)
        };
        let place = self.sources[usize::from(live_only)..]
            .iter()
            .flatten()
            .find(eligible)?
            .place;
        let keys = self
            .sources
            .iter()
            .flatten()
            .filter(eligible)
            .filter(|h| h.place == place)
            .map(|h| (h.identity, h.key))
            .collect();
        self.pending = Some((place, keys));
        Some(place)
    }
    fn finished(&mut self, place: Place, now: f64) {
        // Only a completed scan can consume this snapshot. A refresh
        // arriving while running must not complete newly changed offers.
        let Some((expected, keys)) = self.pending.take() else {
            return;
        };
        if expected != place {
            return;
        }
        for (identity, key) in keys {
            if let Some((previous, _)) = self.done.get(&identity) {
                if *previous == key {
                    continue;
                }
                self.order.retain(|k| *k != identity);
            }
            self.done.insert(identity, (key, now));
            self.order.push_back(identity);
            if self.order.len() > 4096 {
                self.done.remove(&self.order.pop_front().unwrap());
            }
        }
    }
}
/// A live handoff is also allowed at a verified, closed-shop checkpoint.
/// A temporary destination never replaces the regular on-disk checkpoint.
pub struct Navigation {
    pub current: Tour,
    resume: Option<Tour>,
    pub recent_done: bool,
    recent_only: bool,
}
impl Navigation {
    pub fn new(regular: Tour, trade: Option<&buyer::Trade>) -> Self {
        if let Some(t) = trade {
            t.targets.lock().unwrap().pending = None;
        }
        let mut nav = Self {
            current: regular,
            resume: None,
            recent_done: false,
            recent_only: trade.is_some_and(|t| t.recent_only),
        };
        nav.select(trade);
        nav
    }
    pub fn regular(&self) -> bool {
        !self.recent_only && self.resume.is_none()
    }
    pub fn poll_recent(&mut self, trade: &buyer::Trade) -> bool {
        if self.recent_only && self.recent_done && trade.valid() {
            self.select(Some(trade));
        }
        !self.recent_done
    }
    fn select(&mut self, trade: Option<&buyer::Trade>) {
        if !self.recent_only && (self.current.complete || self.current.returning) {
            return;
        }
        let hint = trade.and_then(|t| t.targets.lock().unwrap().next(crate::now()));
        if self.recent_only {
            if let Some((ch, room)) = hint {
                self.recent_done = false;
                self.current = Tour::default();
                self.current.channel = ch;
                self.current.room = room;
            } else {
                self.recent_done = true;
            }
            return;
        }
        if let Some(p) = hint {
            self.divert(p);
        }
    }
    fn divert(&mut self, (ch, room): Place) -> bool {
        if self.recent_only
            || self.resume.is_some()
            || self.current.complete
            || self.current.returning
        {
            return false;
        }
        let mut temp = Tour::default();
        temp.channel = ch;
        temp.room = room;
        self.resume = Some(std::mem::replace(&mut self.current, temp));
        true
    }
    pub fn checkpoint(
        &mut self,
        trade: &buyer::Trade,
        size: (i32, i32),
        visited: &[(i32, i32)],
    ) -> Result<bool> {
        if self.recent_only
            || self.resume.is_some()
            || self.current.complete
            || self.current.returning
            || !trade.valid()
        {
            return Ok(false);
        }
        // Called only at a verified closed-shop checkpoint. Do not write
        // for every frame, or in the middle of a same-shop purchase chain.
        if self.current.visited(size) != visited {
            self.current.checkpoint(size, visited)?;
            self.current.save()?;
        }
        // Full-market runs also yield to an authenticated live hit. The
        // one-shot historical pass is only populated for priority runs.
        if !matches!(
            trade.plan["scan"]["mode"].as_str(),
            Some("priority" | "market")
        ) {
            return Ok(false);
        }
        let hint = trade.targets.lock().unwrap().at_checkpoint(crate::now());
        let Some(p) = hint else {
            return Ok(false);
        };
        if p == (self.current.channel, self.current.room) {
            return Ok(false);
        }
        Ok(self.divert(p))
    }
    pub fn save(&self) -> Result<()> {
        if self.regular() {
            self.current.save()?
        }
        Ok(())
    }
    pub fn advance(
        &mut self,
        empty: bool,
        refused: bool,
        trade: Option<&buyer::Trade>,
    ) -> Result<()> {
        if let Some(t) = trade {
            let mut targets = t.targets.lock().unwrap();
            if refused {
                targets.pending = None;
                if !self.regular() {
                    return Err("优先店铺所在频道暂不可用，已保留普通扫描进度".into());
                }
            } else {
                targets.finished((self.current.channel, self.current.room), crate::now());
            }
        }
        if self.recent_only {
            self.select(trade);
            return Ok(());
        }
        if let Some(saved) = self.resume.take() {
            self.current = saved
        } else {
            self.current.advance(empty, refused)?;
            self.current.save()?;
        }
        if !refused {
            self.select(trade)
        }
        Ok(())
    }
}
#[test]
fn live_handoff_is_non_nested_and_restores_regular_visits() -> Result<()> {
    let mut n = Navigation::new(Tour::default(), None);
    let size = (1920, 1080);
    n.current.checkpoint(size, &[(300, 445)])?;
    assert!(n.divert((7, 8)));
    assert!(!n.divert((1, 3)));
    assert!(n.current.visited(size).is_empty());
    n.advance(false, false, None)?;
    assert_eq!((n.current.channel, n.current.room), (1, 1));
    assert_eq!(n.current.visited(size), &[(300, 445)]);
    Ok(())
}
#[test]
fn recent_targets_never_expand_to_neighbours_or_full_tour() -> Result<()> {
    let mut t = Targets::default();
    let plan = json!({"scan":{"mode":"recent","recent_minutes":10},"watches":[{"item_id":2000001,"limit":0,"groups":[{"cap":90,"buy":true}]}]});
    let mut listing = json!({"owner_name":"test","location":{"channel":3,"room":4},"observed":1000,"item_id":2000001,"stock":2,"source":"packet","price":50,"bundle":1});
    t.refresh(false, &json!({"listings":[listing]}), &plan, 1100.);
    let mut p = json!({"owner":{"name":"test"},"location":listing["location"]});
    assert!(t.includes(&p, 1599.));
    assert!(!t.includes(&p, 1601.));
    p["owner"]["name"] = "another".into();
    assert!(!t.includes(&p, 1250.));
    listing["observed"] = 400.into();
    t.refresh(false, &json!({"listings":[listing]}), &plan, 1100.);
    assert!(!t.has_recent(1100.));
    let mut nav = Navigation {
        current: Tour::default(),
        resume: None,
        recent_only: true,
        recent_done: false,
    };
    nav.advance(false, false, None)?;
    assert!(nav.recent_done);
    Ok(())
}
#[test]
fn stock_is_per_owner_and_completion_binds_only_the_selected_snapshot() {
    let mut t = Targets::default();
    let plan = json!({"scan":{"mode":"priority"},"watches":[{"item_id":2000001,"limit":0,"groups":[{"cap":90,"buy":true,"reminder":{"minStock":4}}]}]});
    let row = |owner: &str, slot: u64, stock: u64| json!({"slot":slot,"owner_name":owner,"location":{"channel":2,"room":7},"observed":10,"item_id":2000001,"stock":stock,"source":"packet","price":50,"bundle":1});
    let refresh =
        |t: &mut Targets, values: Value| t.refresh(true, &json!({"listings":values}), &plan, 11.);
    refresh(&mut t, json!([row("A", 1, 2), row("B", 2, 2)]));
    assert_eq!(t.next(11.), None);
    refresh(&mut t, json!([row("A", 1, 2), row("A", 2, 2)]));
    assert_eq!(t.next(11.), Some((2, 7)));
    assert!(t.done.is_empty());
    refresh(&mut t, json!([row("A", 1, 4), row("A", 2, 2)]));
    t.finished((2, 7), 12.);
    assert_eq!(t.next(13.), Some((2, 7)));
    t.finished((2, 7), 14.);
    refresh(&mut t, json!([row("A", 2, 2), row("A", 1, 4)]));
    assert_eq!(t.next(15.), None);
    refresh(&mut t, json!([row("A", 1, 4)]));
    assert_eq!(t.next(16.), Some((2, 7)));
}
#[test]
fn invitation_refresh_cannot_keep_an_old_run_version_or_live_scope() {
    let mut t = Targets::default();
    let plan = json!({"scan":{"mode":"recent","recent_minutes":10},"watches":[{"item_id":2000001,"limit":0,"groups":[{"cap":90,"buy":true}]}]});
    let payload = json!({"run":"one","plan_version":7,"live":false,"listings":[{"owner_name":"A","location":{"channel":2,"room":7},"observed":10,"item_id":2000001,"stock":1,"source":"packet","price":50,"bundle":1}]});
    for (k, value) in [
        ("run", json!("two")),
        ("plan_version", json!(8)),
        ("live", json!(true)),
        ("live", Value::Null),
    ] {
        t.refresh_recent(Some(&payload), "one", 7, &plan, 11.);
        assert!(t.has_recent(11.));
        let mut wrong = payload.clone();
        wrong[k] = value;
        t.refresh_recent(Some(&wrong), "one", 7, &plan, 12.);
        assert!(!t.has_recent(12.));
    }
    t.refresh_recent(Some(&payload), "one", 7, &plan, 11.);
    t.refresh_recent(None, "one", 7, &plan, 12.);
    assert!(!t.has_recent(12.));
}
#[test]
fn recent_price_reversal_is_new_but_live_priority_keeps_both_fingerprints() {
    for mode in ["recent", "priority"] {
        let mut t = Targets::default();
        let plan = json!({"scan":{"mode":mode,"recent_minutes":10},"watches":[{"item_id":2000001,"limit":0,"groups":[{"cap":90,"buy":true}]}]});
        let update = |t: &mut Targets, price: u64, at: f64| {
            t.refresh(mode=="priority",&json!({"listings":[{
                "owner_name":"test","location":{"channel":2,"room":7},
                "observed":at,"item_id":2000001,"stock":2,"source":"packet","price":price,"bundle":1
            }]}),&plan,at);
        };
        for (price, at) in [(20, 11.), (21, 12.)] {
            update(&mut t, price, at);
            assert_eq!(t.next(at), Some((2, 7)));
            t.finished((2, 7), at);
            assert_eq!(t.next(at), None);
        }
        update(&mut t, 20, 13.);
        assert_eq!(t.next(13.), (mode == "recent").then_some((2, 7)));
        assert_eq!(t.done.len(), if mode == "recent" { 1 } else { 2 });
        assert_eq!(t.order.len(), t.done.len());
    }
}
#[test]
fn recent_only_revisits_unchanged_offers_after_five_minutes() {
    let mut t = Targets::default();
    let plan = json!({"scan":{"mode":"recent","recent_minutes":10},"watches":[{"item_id":2000001,"limit":0,"groups":[{"cap":90,"buy":true}]}]});
    let listings = json!({"listings":[{"owner_name":"A","location":{"channel":2,"room":7},"observed":10,"item_id":2000001,"stock":1,"source":"packet","price":50,"bundle":1}]});
    t.refresh(false, &listings, &plan, 11.);
    assert_eq!(t.next(11.), Some((2, 7)));
    t.finished((2, 7), 20.);
    t.refresh(false, &listings, &plan, 319.);
    assert_eq!(t.next(319.), None);
    assert_eq!(t.next(320.), Some((2, 7)));
    t.finished((2, 7), 321.);
    t.refresh(false, &Value::Null, &plan, 330.);
    assert!(!t.has_recent(330.));
    assert_eq!(t.next(700.), None);
}
#[test]
fn hints_are_fresh_scoped_and_deduplicated() {
    let mut t = Targets::default();
    let plan = json!({"watches":[{"item_id":2000001,"limit":0,"groups":[{"cap":90,"buy":true}]}]});
    let row = |room: u8, price: u64| json!({"owner_name":"test","location":{"channel":2,"room":room},"observed":10,"item_id":2000001,"stock":2,"source":"packet","price":price,"bundle":1});
    t.refresh(
        false,
        &json!({"listings":[row(1,91),row(4,88),row(21,1)]}),
        &plan,
        10.,
    );
    t.refresh(true, &json!({"listings":[row(8,10)]}), &plan, 11.);
    assert_eq!(t.at_checkpoint(12.), Some((2, 8)));
    assert_eq!(t.at_checkpoint(12.), None);
    t.finished((2, 8), 12.);
    assert_eq!(t.at_checkpoint(12.), Some((2, 4)));
    t.finished((2, 4), 12.);
    t.refresh(true, &json!({"listings":[row(8,10)]}), &plan, 13.);
    assert_eq!(t.next(14.), None);
    t.refresh(true, &json!({"listings":[row(8,9)]}), &plan, 15.);
    assert_eq!(t.next(16.), Some((2, 8)));
    t.finished((2, 8), 16.);
    assert_eq!(t.next(20. + AGE), None)
}
