//! Typed site payloads. Only paired departures carry a validated market name.
//! No raw frames, party, local paths or freeform URLs are allowed.
use crate::{
    business::{short, word, Stats},
    ledger::Segment,
    Result,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
pub const DEPARTURE: &str = "/api/v1/collector/player-departure";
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
fn identity(d: &[u8]) -> Option<(u32, &str)> {
    let p = if d.get(6..10)? == [0; 4] { 10 } else { 6 };
    d.get(p + 17)?;
    let who = word(d, p);
    if who == 0
        || (word(d, p + 4) != 0
            && (short(d, 0) != 0x22d || short(d, p + 6) != 0 || word(d, p + 8) == 0))
    {
        return None;
    }
    let n = short(d, p + 12) as usize;
    let name = d.get(p + 14..p + 14 + n)?;
    if n > 24 || !valid_name(name) {
        return None;
    }
    Some((who, std::str::from_utf8(name).ok()?))
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Departure {
    version: u8,
    world: String,
    parser: String,
    event_id: String,
    location: Place,
    character_id: u32,
    name: String,
    seen_at: f64,
    observed_at: f64,
}

struct Stall {
    x: i16,
    y: i16,
    permit: u32,
    title: String,
    look: Option<serde_json::Value>,
}
struct Player {
    name: String,
    seen_at: f64,
    stall: Option<Stall>,
}
#[derive(Default)]
pub struct Market {
    players: BTreeMap<u32, Player>,
}

// market_stall.py: use the last verified balloon, and the first standing
// position before it. Pets following the owner can have their own position.
fn balloon(d: &[u8], mut p: usize) -> Option<(usize, &str, u32)> {
    let mut found = None;
    while p + 14 <= d.len() {
        if word(d, p) != 3 || word(d, p + 8) != 2 {
            p += 1;
            continue;
        }
        let start = p;
        p += 14;
        let n = short(d, p - 2) as usize;
        if !(1..=120).contains(&n) || p + n + 4 > d.len() {
            continue;
        }
        let permit = word(d, p + n);
        if (5140000..=5149999).contains(&permit) {
            if let Ok(title) = std::str::from_utf8(&d[p..p + n]) {
                found = Some((start, title, permit));
            }
        }
    }
    found
}
fn outfits(d: &[u8], p: &mut usize) -> Option<BTreeMap<u8, u32>> {
    let mut items = BTreeMap::new();
    loop {
        let slot = *d.get(*p)?;
        *p += 1;
        if slot == 255 {
            return Some(items);
        }
        if !(1..=60).contains(&slot) || items.len() >= 40 || *p + 4 > d.len() {
            return None;
        }
        let item = word(d, *p);
        if !(1000000..=1999999).contains(&item) {
            return None;
        }
        items.insert(slot, item);
        *p += 4;
    }
}
fn look(d: &[u8]) -> Option<serde_json::Value> {
    for i in 14..d.len().saturating_sub(20) {
        if d[i] > 1 || d[i + 1] > 20 {
            continue;
        }
        let (face, job, hair) = (word(d, i + 2), word(d, i + 6), word(d, i + 11));
        if !(20000..=29999).contains(&face) || job > 3000 || !(30000..=69999).contains(&hair) {
            continue;
        }
        let mut p = i + 15;
        let Some(equips) = outfits(d, &mut p) else {
            continue;
        };
        if outfits(d, &mut p).is_none() || p + 4 > d.len() {
            continue;
        }
        let cash = word(d, p);
        let cash_weapon = if (1700000..=1799999).contains(&cash) {
            cash
        } else {
            0
        };
        return Some(
            serde_json::json!({"gender":d[i],"skin":d[i+1],"face":face,"hair":hair,"equips":equips,"cash_weapon":cash_weapon}),
        );
    }
    None
}
fn stall(d: &[u8]) -> Option<Stall> {
    let (end, title, permit) = balloon(d, 0)?;
    let pos = d[..end]
        .windows(17)
        .position(|w| w[..10] == [255, 255, 0, 0, 0, 0, 0, 0, 0, 0] && matches!(w[14], 4 | 5))?;
    let x = short(d, pos + 10) as i16;
    let y = short(d, pos + 12) as i16;
    if !(-4000..=4000).contains(&x) || !(-4000..=4000).contains(&y) {
        return None;
    }
    Some(Stall {
        x,
        y,
        permit,
        title: title.into(),
        look: look(&d[..pos]),
    })
}
impl Market {
    pub fn stall(&self, who: u32, title: &str) -> Option<serde_json::Value> {
        let s = self.players.get(&who)?.stall.as_ref()?;
        if s.title != title {
            return None;
        }
        let mut v = serde_json::json!({"x":s.x,"y":s.y,"permit":s.permit,"parser":market_core::protocol::STALL_PARSER});
        if let Some(look) = &s.look {
            v["look"] = look.clone();
        }
        Some(v)
    }
    pub fn observe(&mut self, d: &[u8], loc: Option<(u8, u32)>, t: f64) -> Option<Evidence> {
        if d.len() < 2 {
            return None;
        }
        match short(d, 0) {
            0x22a | 0x22d => {
                let (who, name) = identity(d)?;
                let position = stall(d);
                let in_room = loc.is_some_and(|(channel, map)| {
                    channel > 0 && (80002001..=80002022).contains(&map)
                });
                if !in_room && position.is_none() {
                    self.players.remove(&who);
                    return None;
                }
                if self.players.len() < 500 || self.players.contains_key(&who) {
                    self.players.insert(
                        who,
                        Player {
                            name: if in_room { name.into() } else { String::new() },
                            seen_at: t,
                            stall: position,
                        },
                    );
                }
            }
            0x23a | 0x23d if d.len() >= 24 => {
                let p = self.players.get_mut(&word(d, 2))?;
                if d[6..].iter().all(|&x| x == 0) {
                    p.stall = None;
                } else if let (Some(s), Some((6, title, permit))) = (&mut p.stall, balloon(d, 6)) {
                    s.title = title.into();
                    s.permit = permit;
                }
            }
            0x22b | 0x22e if d.len() == 6 => {
                let character_id = word(d, 2);
                let p = self.players.remove(&character_id)?;
                let (channel, map) = loc?;
                if p.name.is_empty() || channel == 0 || !(80002001..=80002022).contains(&map) {
                    return None;
                }
                let location = Place {
                    channel,
                    room: (map - 80002000) as u8,
                };
                return Some(Evidence::Departure(Departure {
                    event_id: id((&location, character_id, p.seen_at, t)),
                    version: 1,
                    world: "ClassicWorld".into(),
                    parser: "cw_player_departure_v1".into(),
                    location,
                    character_id,
                    name: p.name,
                    seen_at: p.seen_at,
                    observed_at: t,
                }));
            }
            _ => {}
        }
        None
    }
}

impl Observer {
    pub fn begin(&mut self, d: &[u8], ch: u8, map: u32, t: f64) {
        self.place = None;
        self.phase = 0;
        self.ids.clear();
        if d.len() >= 512 {
            let a = word(d, 158);
            self.me = (ch > 0
                && (80002000..=80002022).contains(&map)
                && a != 0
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
            self.ids.insert(identity(d)?.0);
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    seen_kills: Option<u64>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    seen_drops: Vec<DropRow>,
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
    Departure(Departure),
    Run(Grind),
}
impl Evidence {
    pub fn filename(&self) -> String {
        match self {
            Self::Departure(d) => format!("presence_{}", d.event_id),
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
            Self::Departure(d)
                if d.version == 1
                    && d.world == "ClassicWorld"
                    && d.parser == "cw_player_departure_v1"
                    && d.location.channel > 0
                    && (1..=22).contains(&d.location.room)
                    && d.character_id > 0
                    && d.name.len() <= 24
                    && valid_name(d.name.as_bytes())
                    && valid(&d.event_id, d.observed_at, d.observed_at)
                    && d.seen_at <= d.observed_at
                    && d.seen_at >= d.observed_at - 7. * 86400. =>
            {
                Ok((DEPARTURE, serde_json::to_vec(d)?))
            }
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
            && self.seen_kills.is_none_or(|n| n <= 1_000_000)
            && (self.seen_kills.is_some() || self.seen_drops.is_empty())
            && self.seen_drops.len() <= 200
            && counts(
                self.seen_drops
                    .iter()
                    .map(|d| (d.item_id, d.quantity))
                    .collect(),
            )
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
        let groups = Segment::map_sections(run.indices.iter().map(|&i| {
            let seg = &stats.segments[i];
            (seg, seg.duration())
        }));
        let rows: Vec<_> = groups
            .iter()
            .filter(|g| g.active >= 60.)
            .filter_map(|s| {
                let (loot, cost, _) = prices.map_value(s);
                Some(Row {
                    map_id: s.map?,
                    job: s.job,
                    level: s.level,
                    active_seconds: s.active.round_ties_even() as u32,
                    exp: s.exp,
                    kills: s.kills,
                    kills_estimated: run.kills_estimated,
                    mesos: s.mesos,
                    item_value: loot,
                    consume_cost: cost,
                    drops: top(&s.loot, 200)
                        .into_iter()
                        .map(|(item_id, quantity)| DropRow { item_id, quantity })
                        .collect(),
                    seen_kills: Some(s.seen_kills),
                    seen_drops: top(&s.seen_drops, 200)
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
    fn seller() -> Vec<u8> {
        // Same synthetic record as test_market_stall.py. No captured data.
        let mut d = vec![0x2d, 2, 0, 0, 0, 0, 7, 0, 0, 0];
        d.extend([0; 8]);
        d.extend(b"\x06\0Seller");
        d.extend([0; 40]);
        d.extend([1, 2]);
        d.extend(21001u32.to_le_bytes());
        d.extend(200u32.to_le_bytes());
        d.push(0);
        d.extend(31235u32.to_le_bytes());
        for (slot, item) in [(1, 1007136u32), (11, 1372002)] {
            d.push(slot);
            d.extend(item.to_le_bytes());
        }
        d.extend([255, 1]);
        d.extend(1002019u32.to_le_bytes());
        d.push(255);
        d.extend(1702028u32.to_le_bytes());
        d.extend([0; 20]);
        d.extend([255, 255]);
        d.extend([0; 8]);
        d.extend(52i16.to_le_bytes());
        d.extend((-206i16).to_le_bytes());
        d.extend([4, 10, 0, 1, 1, 0]);
        d.extend([0; 16]);
        d.extend([3, 0, 0, 0, 0xb2, 0x14, 0, 0, 2, 0, 0, 0, 2, 0, b'N', b'X']);
        d.extend(5140002u32.to_le_bytes());
        d.extend([0; 20]);
        d
    }
    #[test]
    fn validated_appearance_sign_and_paired_departure() {
        let mut market = Market::default();
        let loc = Some((2, 80002007));
        let player = seller();
        let leave = [0x2e, 2, 7, 0, 0, 0];
        assert!(market.observe(&leave, loc, 0.).is_none());
        market.observe(&player, loc, 1.);
        assert!(market.stall(7, "different").is_none());
        let v = market.stall(7, "NX").unwrap();
        assert_eq!(v["x"], 52);
        assert_eq!(v["y"], -206);
        assert_eq!(v["look"]["equips"]["1"], 1007136);
        assert_eq!(v["look"]["cash_weapon"], 1702028);
        let mut change = vec![
            0x3a, 2, 7, 0, 0, 0, 3, 0, 0, 0, 0xb2, 0x14, 0, 0, 2, 0, 0, 0, 2, 0, b'N', b'X',
        ];
        change.extend(5140003u32.to_le_bytes());
        market.observe(&change, loc, 2.);
        assert_eq!(market.stall(7, "NX").unwrap()["permit"], 5140003);
        let mut close = vec![0x3d, 2, 7, 0, 0, 0];
        close.extend([0; 18]);
        market.observe(&close, loc, 3.);
        market.observe(&change, loc, 4.);
        assert!(market.stall(7, "NX").is_none());
        assert!(market.observe(&leave[..5], loc, 5.).is_none());
        let departure = market.observe(&leave, loc, 6.).unwrap();
        let (endpoint, data) = departure.clean(7.).unwrap();
        assert_eq!(endpoint, DEPARTURE);
        let record: serde_json::Value = serde_json::from_slice(&data).unwrap();
        assert_eq!(record["seen_at"], 1.);
        assert_eq!(record["name"], "Seller");
        assert_eq!(record["location"]["room"], 7);
        assert!(market.observe(&leave, loc, 8.).is_none());
    }
    #[test]
    fn paired_shop_and_departure_never_cross_gaps_or_map_entries() {
        let mut s = crate::business::State::default();
        let mut stats = Stats::default();
        let mut open = vec![0x77, 5, 2, 0, 0, 0];
        open.extend([0; 8]);
        open.extend([19, 0, 0, 0, 2, 0, b'N', b'X', 1, 0, 0, 0]);
        for _ in 0..2 {
            open.extend([7, 0, 0, 0, 0, 0, 0, 0, 6, 0]);
            open.extend(b"Seller");
        }
        open.extend([0, 0]);
        let rows = [0x78, 5, 0, 0, 0, 0, 0, 0];
        for mode in 0..3 {
            s.location = Some((2, 80002007));
            s.server(&mut stats, "test", 0., &seller());
            s.server(&mut stats, "test", 1., &open);
            match mode {
                1 => s.server_gap(),
                2 => {
                    s.server(&mut stats, "test", 1.1, &[0xa6, 1]);
                }
                _ => {}
            }
            let payload = s.server(&mut stats, "test", 2., &rows);
            if mode == 0 {
                let payload = payload.unwrap();
                let upload = market_core::protocol::validate(&payload, 3.)
                    .unwrap()
                    .clean_json();
                assert_eq!(upload["stall"]["x"], 52);
                assert_eq!(upload["owner"]["character_id"], 7);
            } else {
                assert!(payload.is_none());
            }
            s.server(&mut stats, "test", 3., &[0x2e, 2, 7, 0, 0, 0]);
            assert_eq!(s.evidence.take().is_some(), mode == 0);
        }
    }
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
        let ending = std::sync::Arc::make_mut(&mut s.rules);
        ending.exclude_enabled = true;
        ending.exclude_loot.insert(2020027);
        s.control("end", 303.);
        let mut prices = crate::prices::Book::default();
        let rules = std::sync::Arc::make_mut(&mut prices.rules);
        rules.exclude_enabled = true;
        rules.exclude_loot.insert(2020027);
        assert_eq!(prices.value(&s.runs[0], &s).0, 0.);
        s.segments[0].seen_kills = 1;
        s.segments[0].seen_drops.insert(4000019, 1);
        let events = uploads(&s, &prices);
        assert_eq!(events.len(), 1);
        let (route, data) = events[0].clean(304.).unwrap();
        assert_eq!(route, GRIND);
        let v: serde_json::Value = serde_json::from_slice(&data).unwrap();
        assert_eq!(v["segments"][0]["item_value"], 1500);
        assert_eq!(v["segments"][0]["seen_kills"], 1);
        assert_eq!(v["segments"][0]["seen_drops"][0]["item_id"], 4000019);
        assert_eq!(v["segments"][0]["mobs"][0]["mob_id"], 88);
        assert!(v.get("combat").is_none());
        assert!(events[0].clean(4e6).is_err());
    }
}
