//! Typed site payloads. No raw frame, persistent player name, party, local
//! paths, or freeform URL can be supplied by a queue file.
use crate::{
    business::{short, word, Stats},
    ledger::Segment,
    Result,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
pub const GRIND: &str = "/api/v1/collector/grind-session";
pub const ROSTER: &str = "/api/v1/collector/room-roster";
fn id(v: impl Serialize) -> String {
    hex::encode(&Sha256::digest(serde_json::to_vec(&v).expect("plain payload"))[..16])
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Place {
    channel: u8,
    room: u8,
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Roster {
    version: u8,
    world: String,
    parser: String,
    complete: bool,
    location: Place,
    started_at: f64,
    observed_at: f64,
    event_id: String,
    pub character_ids: Vec<u32>,
}
#[derive(Default)]
pub struct Observer {
    me: Option<u32>,
    place: Option<Place>,
    start: f64,
    phase: usize,
    ids: BTreeSet<u32>,
}
fn valid_name(b: &[u8]) -> bool {
    !b.is_empty() && b.iter().all(|x| x.is_ascii_alphanumeric() || *x == b'_')
}
fn player(d: &[u8]) -> Option<u32> {
    let p = if d.get(6..10)? == [0; 4] { 10 } else { 6 };
    d.get(p + 17)?;
    let who = word(d, p);
    if who == 0 || (word(d, p + 4) != 0 && (short(d, p + 6) != 0 || word(d, p + 8) == 0)) {
        return None;
    }
    let n = short(d, p + 12) as usize;
    (n <= 24 && valid_name(d.get(p + 14..p + 14 + n)?)).then_some(who)
}
impl Observer {
    pub fn begin(&mut self, d: &[u8], ch: u8, map: u32, t: f64) {
        self.place = None;
        self.phase = 0;
        self.ids.clear();
        if d.len() >= 512 {
            let a = word(d, 158);
            self.me = (a != 0
                && a == word(d, 162)
                && valid_name(d[170..183].split(|c| *c == 0).next().unwrap_or_default()))
            .then_some(a)
        }
        if let Some(me) = self.me {
            if (80002001..=80002022).contains(&map) && ch > 0 {
                self.start = t;
                self.place = Some(Place {
                    channel: ch,
                    room: (map - 80002000) as u8,
                });
                self.ids.insert(me);
            }
        }
    }
    pub fn observe(&mut self, d: &[u8], t: f64) -> Option<Roster> {
        let place = self.place.take()?;
        if !(0.0..=10.).contains(&(t - self.start)) || d.len() < 2 {
            return None;
        }
        let op = short(d, 0);
        if self.phase == 0 {
            if d == [0xfa, 1, 0] {
                self.phase = 1
            } else if matches!(op, 0x22a | 0x22b | 0x22d | 0x22e) {
                return None;
            }
        } else if self.phase == 1 && op == 0x22d {
            if self.ids.len() >= 500 {
                return None;
            }
            // Some channel entries repeat the observer. Keep the unique set.
            self.ids.insert(player(d)?);
        } else {
            let (expected, n) =
                [(0x209, 12), (0xae, 4), (0x82, 2), (0x20f, 7), (0x211, 6)][self.phase - 1];
            if op != expected || d.len() != n || (self.phase >= 3 && d[2..].iter().any(|x| *x != 0))
            {
                return None;
            }
            self.phase += 1;
            if self.phase == 6 {
                return Some(Roster {
                    version: 1,
                    world: "ClassicWorld".into(),
                    parser: "cw_room_roster_v1".into(),
                    complete: true,
                    event_id: id((&place, self.start, t, &self.ids)),
                    location: place,
                    started_at: self.start,
                    observed_at: t,
                    character_ids: self.ids.iter().copied().collect(),
                });
            }
        }
        self.place = Some(place);
        None
    }
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct DropRow {
    item_id: u32,
    quantity: u64,
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Mob {
    mob_id: u32,
    kills: u64,
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Row {
    map_id: u32,
    job: Option<u16>,
    level: Option<u8>,
    active_seconds: u32,
    exp: u64,
    kills: u64,
    kills_estimated: bool,
    mesos: u64,
    item_value: u64,
    consume_cost: u64,
    drops: Vec<DropRow>,
    mobs: Vec<Mob>,
}
fn top(src: &BTreeMap<u32, u64>, limit: usize) -> Vec<(u32, u64)> {
    let mut v: Vec<_> = src.iter().map(|(&k, &v)| (k, v)).collect();
    v.sort_by_key(|x| std::cmp::Reverse(x.1));
    v.truncate(limit);
    v
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Grind {
    event_id: String,
    started_at: f64,
    ended_at: f64,
    segments: Vec<Row>,
}
#[derive(Serialize, Deserialize)]
#[serde(tag = "kind", content = "record", deny_unknown_fields)]
pub enum Evidence {
    Room(Roster),
    Run(Grind),
}
impl Evidence {
    pub fn filename(&self) -> String {
        match self {
            Self::Room(r) => format!("roster_{}", r.event_id),
            Self::Run(r) => format!("grind_{}", r.event_id),
        }
    }
    pub fn clean(&self, now: f64) -> Result<(&'static str, Vec<u8>)> {
        let valid = |event: &str, start: f64, end: f64| {
            event.len() == 32
                && event.bytes().all(|x| x.is_ascii_hexdigit())
                && start >= now - 30. * 86400.
                && end <= now + 120.
                && start <= end
        };
        match self {
            Self::Room(r)
                if r.version == 1
                    && r.complete
                    && r.world == "ClassicWorld"
                    && r.parser == "cw_room_roster_v1"
                    && r.location.channel > 0
                    && (1..=22).contains(&r.location.room)
                    && valid(&r.event_id, r.started_at, r.observed_at)
                    && r.observed_at - r.started_at <= 10.
                    && (1..=500).contains(&r.character_ids.len())
                    && r.character_ids[0] > 0
                    && r.character_ids.windows(2).all(|a| a[0] < a[1]) =>
            {
                Ok((ROSTER, serde_json::to_vec(r)?))
            }
            Self::Run(r)
                if valid(&r.event_id, r.started_at, r.ended_at)
                    && (1..=50).contains(&r.segments.len())
                    && r.segments.iter().all(Row::valid)
                    && r.segments
                        .iter()
                        .map(|s| f64::from(s.active_seconds))
                        .sum::<f64>()
                        <= r.ended_at - r.started_at + 120. =>
            {
                Ok((GRIND, serde_json::to_vec(r)?))
            }
            _ => Err("无效或已过期的上传记录".into()),
        }
    }
}
impl Row {
    fn valid(&self) -> bool {
        let counts = |v: Vec<(u32, u64)>| {
            v.iter().map(|x| x.0).collect::<BTreeSet<_>>().len() == v.len()
                && v.iter()
                    .all(|(id, n)| (1..100_000_000).contains(id) && (1..=1_000_000).contains(n))
        };
        self.map_id < 1_000_000_000
            && self.job.is_none_or(|v| v < 10_000)
            && self.level.is_none_or(|v| (1..=250).contains(&v))
            && (60..=86400).contains(&self.active_seconds)
            && self.exp <= 10_000_000_000_000
            && self.mesos <= 1_000_000_000_000
            && self.kills <= 1_000_000
            && self.item_value <= 10_000_000_000_000
            && self.consume_cost <= 10_000_000_000_000
            && self.drops.len() <= 200
            && self.mobs.len() <= 50
            && counts(self.drops.iter().map(|d| (d.item_id, d.quantity)).collect())
            && counts(self.mobs.iter().map(|d| (d.mob_id, d.kills)).collect())
    }
}
pub fn uploads(stats: &Stats, prices: &crate::prices::Book) -> Vec<Evidence> {
    let mut out = vec![];
    for run in &stats.runs {
        if !stats.rules.upload || run.active < f64::from(stats.rules.min_upload_seconds) {
            continue;
        }
        let mut groups: Vec<Segment> = vec![];
        for &i in &run.indices {
            let seg = &stats.segments[i];
            if groups.last().is_none_or(|g| g.map != seg.map) {
                groups.push(Segment {
                    start: seg.start,
                    level: seg.level,
                    job: seg.job,
                    map: seg.map,
                    ..Default::default()
                })
            }
            let g = groups.last_mut().unwrap();
            g.absorb(seg);
            g.active += seg.duration();
        }
        let rows: Vec<_> = groups
            .iter()
            .filter(|g| g.active >= 60.)
            .filter_map(|s| {
                let (loot, cost, _) = prices.value(s);
                Some(Row {
                    map_id: s.map?,
                    job: s.job,
                    level: s.level,
                    active_seconds: s.active.round_ties_even() as u32,
                    exp: s.exp,
                    kills: s.kills,
                    kills_estimated: false,
                    mesos: s.mesos,
                    item_value: loot,
                    consume_cost: cost,
                    drops: top(&s.loot, 200)
                        .into_iter()
                        .map(|(item_id, quantity)| DropRow { item_id, quantity })
                        .collect(),
                    mobs: top(&s.mobs, 50)
                        .into_iter()
                        .map(|(mob_id, kills)| Mob { mob_id, kills })
                        .collect(),
                })
            })
            .collect();
        if !rows.is_empty() {
            out.push(Evidence::Run(Grind {
                event_id: id((run.start, run.last, run.exp, run.kills, run.map)),
                started_at: run.start,
                ended_at: run.last,
                segments: rows,
            }))
        }
    }
    out
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn exact_roster_suffix_only() {
        let mut b = Observer::default();
        let mut entry = vec![0; 512];
        entry[158] = 1;
        entry[162] = 1;
        entry[170] = b'A';
        for bad in [true, false] {
            b.begin(&entry, 6, 80002005, 0.);
            b.observe(&[250, 1, 0], 1.);
            let mut player = vec![0; 28];
            player[0] = 45;
            player[1] = 2;
            player[6] = 2;
            player[18] = 1;
            player[20] = b'B';
            b.observe(&player, 2.);
            b.observe(&player, 2.1);
            let mut value = None;
            for (op, n) in [(0x209u16, 12), (0xae, 4), (0x82, 2), (0x20f, 7), (0x211, 6)] {
                let mut v = vec![0; n];
                v[..2].copy_from_slice(&op.to_le_bytes());
                if bad && n == 7 {
                    v[5] = 1
                }
                value = b.observe(&v, 3.);
            }
            assert_eq!(value.is_some(), !bad);
            if let Some(r) = value {
                assert_eq!(r.character_ids, [1, 2]);
                let (route, data) = Evidence::Room(r).clean(4.).unwrap();
                assert_eq!(route, ROSTER);
                assert!(!String::from_utf8_lossy(&data).contains("name"));
            }
        }
    }
    #[test]
    fn run_threshold_and_whitelist() {
        use crate::ledger::Event::*;
        let mut s = Stats::default();
        s.account(Some(12345678), 0., Map(42, true));
        for i in 0..=10 {
            s.account(Some(12345678), i as f64 * 30., Gain(1))
        }
        s.account(Some(12345678), 301., Kill(88));
        s.account(Some(12345678), 302., Item(2020027, 2));
        s.control("end", 303.);
        let events = uploads(&s, &Default::default());
        assert_eq!(events.len(), 1);
        let (route, data) = events[0].clean(304.).unwrap();
        assert_eq!(route, GRIND);
        let v: serde_json::Value = serde_json::from_slice(&data).unwrap();
        assert_eq!(v["segments"][0]["item_value"], 1500);
        assert_eq!(v["segments"][0]["mobs"][0]["mob_id"], 88);
        assert!(v.get("combat").is_none());
        assert!(events[0].clean(4e6).is_err());
    }
}
