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
    done: HashMap<Key, f64>,
    order: VecDeque<Key>,
}
struct Hint {
    place: Place,
    observed: f64,
    expires: f64,
    owner: String,
    key: Key,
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
    pub fn refresh(&mut self, live: bool, data: &Value, plan: &Value, now: f64) {
        let max_age = if plan["scan"]["mode"] == "recent" {
            plan["scan"]["recent_minutes"]
                .as_u64()
                .unwrap_or_default()
                .min(1440) as f64
                * 60.
        } else {
            AGE
        };
        let mut hints = Vec::new();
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
                || buyer::amount(plan, r, u64::MAX, 0).is_none()
            {
                continue;
            }
            let identity = json!([
                ch,
                room,
                owner,
                r["item_id"],
                r["slot"],
                r["bundle"],
                r["price"],
                r["stock"],
                r["equipment"]
            ]);
            hints.push(Hint {
                place: (ch as u8, room as u8),
                observed,
                expires: observed + max_age,
                owner: owner.into(),
                key: Sha256::digest(identity.to_string()).into(),
            });
        }
        hints.sort_unstable_by(|a, b| {
            b.observed
                .total_cmp(&a.observed)
                .then(a.place.cmp(&b.place))
        });
        self.sources[usize::from(live)] = hints;
    }
    fn next(&mut self, now: f64) -> Option<Place> {
        self.take_hint(now, false)
    }
    fn take_hint(&mut self, now: f64, live_only: bool) -> Option<Place> {
        while let Some(&k) = self.order.front() {
            if self.done[&k] >= now - AGE {
                break;
            }
            self.order.pop_front();
            self.done.remove(&k);
        }
        let eligible =
            |h: &&Hint| h.observed <= now && now <= h.expires && !self.done.contains_key(&h.key);
        let place = self.sources[usize::from(live_only)..]
            .iter()
            .rev()
            .flatten()
            .find(eligible)?
            .place;
        for h in self.sources.iter().flatten().filter(|h| h.place == place) {
            if self.done.contains_key(&h.key) {
                continue;
            }
            self.done.insert(h.key, now);
            self.order.push_back(h.key);
            if self.order.len() > 4096 {
                self.done.remove(&self.order.pop_front().unwrap());
            }
        }
        Some(place)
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
        let mut nav = Self {
            current: regular,
            resume: None,
            recent_done: false,
            recent_only: trade.is_some_and(|t| t.recent_only),
        };
        nav.select(trade);
        nav
    }
    fn select(&mut self, trade: Option<&buyer::Trade>) {
        if !self.recent_only && (self.current.complete || self.current.returning) {
            return;
        }
        let hint = trade.and_then(|t| t.targets.lock().unwrap().next(crate::now()));
        if self.recent_only {
            if let Some((ch, room)) = hint {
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
            || (ch, room) == (self.current.channel, self.current.room)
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
            || trade.plan["scan"]["mode"] != "priority"
            || !trade.valid()
        {
            return Ok(false);
        }
        let hint = trade.targets.lock().unwrap().take_hint(crate::now(), true);
        let Some(p) = hint else {
            return Ok(false);
        };
        self.current.checkpoint(size, visited)?;
        Ok(self.divert(p))
    }
    pub fn save(&self) -> Result<()> {
        if !self.recent_only && self.resume.is_none() {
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
    assert_eq!(t.take_hint(12., true), Some((2, 8)));
    assert_eq!(t.take_hint(12., true), None);
    assert_eq!(t.next(12.), Some((2, 4)));
    t.refresh(true, &json!({"listings":[row(8,10)]}), &plan, 13.);
    assert_eq!(t.next(14.), None);
    t.refresh(true, &json!({"listings":[row(8,9)]}), &plan, 15.);
    assert_eq!(t.next(16.), Some((2, 8)));
    assert_eq!(t.next(20. + AGE), None)
}
