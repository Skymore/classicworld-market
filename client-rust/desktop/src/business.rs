use crate::ledger::Event;
use crate::{
    inventory::Bag,
    profile::{FIX, VERSIONS},
};
use cw_transport::facts;
use serde::Serialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashMap, VecDeque};

pub fn short(d: &[u8], p: usize) -> u16 {
    u16::from_le_bytes([d[p], d[p + 1]])
}
pub fn word(d: &[u8], p: usize) -> u32 {
    u32::from_le_bytes(d[p..p + 4].try_into().unwrap())
}
pub fn normalize(mut code: u16, t: f64, mut marked: usize, client: bool) -> u16 {
    let version = VERSIONS.partition_point(|x| x.0 <= t);
    if marked == 2 && t >= FIX {
        marked = 3
    }
    if marked >= version {
        return code;
    }
    let blocks = |n: usize| {
        if client {
            VERSIONS[n - 1].2
        } else {
            VERSIONS[n - 1].1
        }
    };
    if marked > 0 {
        if code & 0xf000 == 0xf000 {
            code &= 0xfff
        } else if let Some(&(_, _, delta)) = blocks(marked)
            .iter()
            .find(|&&(a, b, _)| a <= code && code <= b)
        {
            code = code.wrapping_add_signed(delta)
        }
    }
    blocks(version)
        .iter()
        .rev()
        .find_map(|&(a, b, delta)| {
            let c = code.wrapping_add_signed(-delta);
            (a <= c && c <= b).then_some(c)
        })
        .unwrap_or(0xf000 | code)
}

#[derive(Clone, Default, Serialize, serde::Deserialize, Debug)]
#[serde(default)]
pub struct Stats {
    #[serde(skip)]
    pub towns: std::collections::BTreeSet<u32>,
    // Totals-only consumers never render charts or individual party rates.
    #[serde(skip)]
    pub totals_only: bool,
    // Only old SQLite repairs use ReplayTracker’s five-second tick cadence.
    #[serde(skip)]
    pub saved_clock: bool,
    #[serde(skip, default = "crate::settings::current")]
    pub rules: std::sync::Arc<crate::settings::Settings>,
    #[serde(skip)]
    pub alerts: VecDeque<(u32, u32, bool)>,
    #[serde(skip)]
    pub notices: u64,
    #[serde(skip)]
    pub exp_updates: u64,
    #[serde(skip)]
    pub kill_updates: u64,
    pub exp_bridged: u64,
    pub positions: u64,
    pub rosters: u64,
    pub roster_members: u64,
    pub combat: crate::combat::Meter,
    pub hp: Option<[u32; 2]>,
    pub mp: Option<[u32; 2]>,
    pub frames: u64,
    pub invalid_uploads: u64,
    pub runs: Vec<crate::ledger::Segment>,
    pub client: u64,
    pub commands: u64,
    pub rejected: u64,
    pub level: Option<u8>,
    pub job: Option<u16>,
    pub map: Option<u32>,
    pub channel: Option<u8>,
    #[serde(skip)]
    pub(crate) ledgers: HashMap<u32, crate::ledger::Ledger>,
    pub segments: Vec<crate::ledger::Segment>,
    pub exp: u64,
    pub mesos: u64,
    pub mesos_spent: u64,
    pub estimated_changes: u64,
    pub bag_failures: BTreeMap<String, u64>,
    pub items: u64,
    pub equipment: u64,
    pub gear_snapshots: u64,
    pub bag_pieces: u64,
    pub worn_pieces: u64,
    pub gear_decoded: u64,
    pub cash_changes: u64,
    pub cash_moves: u64,
    pub pet_records: u64,
    pub matched_gear: u64,
    pub drops: u64,
    pub kills: u64,
    pub manual_requests: u64,
    pub pet_requests: u64,
    pub used: u64,
    pub pet_used: u64,
    pub bag_gaps: u64,
    pub buffs: u64,
    pub shop_failures: BTreeMap<String, u64>,
    pub shops: u64,
    pub owners: u64,
    pub rows: u64,
    pub price_sum: u64,
    pub stock_sum: u64,
    pub bundle_sum: u64,
    pub loot: BTreeMap<u32, u64>,
    pub consumption: BTreeMap<u32, u64>,
}
#[derive(Default)]
pub struct State {
    pub assist: crate::assist::Assist,
    party_id: Option<u32>,
    deaths: VecDeque<(f64, u32, bool)>,
    pub(crate) ground: VecDeque<crate::details::Drop>,
    pub(crate) name: Option<String>,
    pub(crate) job: Option<u16>,
    pub(crate) observed: f64,
    pub(crate) revision: u64,
    roster: crate::evidence::Observer,
    market: crate::evidence::Market,
    pub evidence: Option<crate::evidence::Evidence>,
    pub(crate) battle: crate::combat::Battle,
    pub(crate) hp: Option<[u32; 2]>,
    pub(crate) mp: Option<[u32; 2]>,
    opened: Option<Vec<u8>>,
    pub(crate) bag: Option<Bag>,
    gear_in: VecDeque<(f64, crate::gear::Piece)>,
    gear_pick: VecDeque<(f64, u32)>,
    pub(crate) pets: crate::pets::Pets,
    pending: VecDeque<(f64, u16, u32, bool)>,
    pub(crate) actor: Option<u32>,
    pub(crate) balance: Option<u64>,
    pub(crate) experience: Option<u64>,
    announced: u64,
    pub(crate) level: u8,
    mapped_at: Option<f64>,
    pub(crate) client_at: Option<f64>,
    changes: VecDeque<(f64, u16, u32, u16)>,
    hits: HashMap<u32, f64>,
    buffs: HashMap<i32, (f64, [u8; 124], f64)>,
    durations: HashMap<i32, f64>,
    pub location: Option<(u8, u32)>,
}
pub(crate) fn book_shift(d: &[u8]) -> Option<usize> {
    if d.len() < 512 || d[14..24] != [0, 0, 0, 0, 0, 1, 0, 0, 0, 0] || d[229] > 20 {
        return None;
    }
    let n = d[229] as usize;
    let mut books = 0u32;
    for p in (230..230 + 5 * n).step_by(5) {
        if d[p] > 19 || word(d, p + 1) > 65535 || books & (1 << d[p]) != 0 {
            return None;
        }
        books |= 1 << d[p]
    }
    Some(n * 5)
}
fn equipment(row: &[u8], id: u32) -> Value {
    let Some(piece) = row.get(21..).and_then(|v| crate::gear::Piece::parse(v, id)) else {
        return Value::Null;
    };
    let mut stats = vec![];
    let mut unknown = vec![];
    for (bit, key, value) in piece.stats() {
        if key.is_empty() {
            unknown.push(json!({"bit":bit,"value":value}))
        } else {
            stats.push(json!({"key":key,"value":value}))
        }
    }
    let (slots, plus, mask) = (piece.remaining_upgrades, piece.enhancements, piece.mask);
    json!({"status":"candidate","parser":"cw_equipment_v1","stats":stats,"unknown_fields":unknown,"remaining_upgrades":slots,"enhancements":plus,"mask":mask})
}
fn shop(
    open: &[u8],
    d: &[u8],
    session: &str,
    t: f64,
    loc: Option<(u8, u32)>,
    market: &crate::evidence::Market,
) -> Result<Value, &'static str> {
    if open.len() < 20 || open[2] != 2 || d.len() < 8 || d[2..6] != [0; 4] {
        return Err("header");
    }
    if short(open, 0).checked_add(1) != Some(short(d, 0)) {
        return Err("pair");
    }
    if !open.ends_with(&d[6..]) {
        return Err("tail");
    }
    let id = word(open, 14);
    let title = std::str::from_utf8(
        open.get(20..20 + short(open, 18) as usize)
            .ok_or("title_length")?,
    )
    .map_err(|_| "title_encoding")?;
    if title.trim().is_empty()
        || !title
            .bytes()
            .all(|x| (32..=126).contains(&x) || matches!(x, 10 | 13))
    {
        return Err("title");
    }
    let rows = facts::candidates(d);
    if rows.len() != usize::from(short(d, 6)) || rows.first().is_some_and(|x| x.offset != 8) {
        return Err("rows");
    }
    let mut items = Vec::new();
    for (i, r) in rows.iter().enumerate() {
        let end = rows.get(i + 1).map_or(d.len(), |x| x.offset);
        if end < r.offset + 26 {
            return Err("item_length");
        }
        items.push(json!({"slot":r.slot,"category":r.category,"item_id":r.item,"bundle":r.bundle,"stock":r.stock,"price":r.price,"equipment":equipment(&d[r.offset..end],r.item)}));
    }
    let owner=facts::shop_owner(open,Some(title),Some(id.into())).map(|(character_id,name)|json!({"parser":"cw_shop_owner_v1","character_id":character_id,"name":name}));
    let location = loc
        .filter(|x| (80002000..=80002022).contains(&x.1))
        .map(|(channel, map)| json!({"channel":channel,"room":map-80002000}));
    let observation = hex::encode(Sha256::digest(json!([session, t, id]).to_string()));
    let mut payload = json!({"version":1,"complete":true,"world":"ClassicWorld","observation_id":observation,"observed_at":t,"shop_id":id,
        "title":title.replace("\r\n"," ").replace(['\n','\r']," "),"owner":owner,"items":items,"location":location});
    if let Some(stall) = payload["owner"]["character_id"]
        .as_u64()
        .and_then(|who| market.stall(who as u32, title))
    {
        payload["stall"] = stall;
    }
    Ok(payload)
}
impl State {
    pub fn server_gap(&mut self) {
        // Never pair a partial shop, roster, departure or inventory update
        // across missing frames. The long-running grind ledger survives.
        self.roster = Default::default();
        self.market = Default::default();
        self.evidence = None;
        self.opened = None;
        self.bag = None;
        self.gear_in.clear();
        self.gear_pick.clear();
        self.pending.clear();
        self.changes.clear();
    }
    fn death(&mut self, t: f64, id: u32, party: bool) {
        if self.deaths.len() >= 256 {
            self.deaths.pop_front();
        }
        self.deaths.push_back((t, id, party));
    }
    pub fn desktop_buffs(&self, t: f64) -> impl Iterator<Item = Value> + '_ {
        // The overlay waits for an item cancellation before announcing it.
        // Keep the visual grace period separate from "active" and recast logic.
        self.buffs.iter().filter_map(move |(&id,&(end,_,total))|{
            let left=end-t;
            let ending=id<0 && left<=0. && left> -9.;
            if left<=0. && !ending {return None}
            Some(json!({"source":id,"seconds":left.max(0.),"total":total,"on":end-total,
                "ending":ending,"name":crate::assist::name(id),"item_id":(id<0).then(||id.unsigned_abs()),
                "pinned":self.assist.pinned.contains(&id),"proc":crate::details::proc(id as u32)}))
        }).chain(self.assist.pinned.iter().filter_map(move |&id|{
            if self.buffs.get(&id).is_some_and(|v|v.0>t) {return None}
            Some(json!({"source":id,"name":crate::assist::name(id),"seconds":0,
                "total":self.durations.get(&id).copied().unwrap_or_default(),"pinned":true,
                "item_id":null,"proc":crate::details::proc(id as u32)}))
        }))
    }
    pub fn active_buffs(&self, t: f64) -> impl Iterator<Item = i32> + '_ {
        self.buffs
            .iter()
            .filter_map(move |(&id, (end, _, _))| (*end > t).then_some(id))
    }
    pub fn help(&mut self, t: f64, s: &Stats) -> Option<(i32, u8)> {
        for &id in &self.assist.pinned {
            if let Some((at, _, _)) = self.buffs.get(&id) {
                self.assist.due.entry(id).or_insert(*at - 3.);
            }
        }
        self.assist.decide(
            t,
            &s.rules,
            [self.hp, self.mp],
            self.bag.as_ref(),
            s.phase(self.actor)?,
        )
    }
    pub fn reminders(&mut self, t: f64, seconds: u32) -> Vec<i32> {
        self.buffs
            .retain(|&id, x| x.0 > t || id < 0 && x.0 + 9. > t);
        self.buffs
            .iter()
            .filter_map(|(id, (end, _, _))| {
                (*id > 0
                    && *end > t
                    && *end - t <= f64::from(seconds)
                    && !crate::details::proc(*id as u32))
                .then_some(*id)
            })
            .collect()
    }
    pub fn client(&mut self, s: &mut Stats, t: f64, index: Option<u16>, data: &[u8]) {
        s.frames += 1;
        s.client += 1;
        self.client_at = Some(t);
        if index == Some(20) && crate::route::movement(data).is_some() {
            s.positions += 1;
        }
        if index.is_some() {
            self.mapped_at = Some(t)
        }
        let mut targets = crate::combat::Targets::default();
        if let Some((skill, meter)) =
            index.and_then(|i| crate::combat::action(i, data, &mut targets))
        {
            if meter.attacks > 0 && !s.totals_only {
                self.battle
                    .record(&targets, s.active_index(self.actor), true);
            }
            if self.assist.live {
                if meter.casts > 0 && self.assist.cast.len() < 1024 {
                    self.assist.cast.insert(skill as i32);
                }
                if meter.attacks > 0 {
                    self.assist.combat = t;
                }
            }
            s.account(self.actor, t, Event::Action(skill, meter));
        }
        let pet = index == Some(321);
        if !pet && index != Some(73) {
            return;
        }
        if let Some((slot, id)) = facts::consume(data, if pet { 7 } else { 6 }) {
            if pet {
                s.pet_requests += 1
            } else {
                s.manual_requests += 1
            }
            if self.pending.len() >= 128 {
                self.pending.pop_front();
            }
            if self.bag.as_ref().is_some_and(|b| b.uses(slot, id) > 0)
                || self
                    .changes
                    .iter()
                    .any(|&(when, sl, it, n)| sl == slot && it == id && n > 0 && t - when <= 2.)
            {
                self.pending.push_back((t, slot, id, pet));
                self.match_uses(s, t);
            }
        }
    }
    fn inventory(&mut self, s: &mut Stats, t: f64, d: &[u8]) {
        self.observed = t;
        self.revision = self.revision.saturating_add(1);
        let Some(before) = self.bag.take() else {
            return;
        };
        let mut after = before.clone();
        if after.update(d).is_none() {
            s.bag_gaps += 1;
            let kind = if d.len() >= 11 {
                format!("{}-{}-{}-{}", d[9], d[10], word(d, 4), d.len())
            } else {
                "short".into()
            };
            if s.bag_failures.len() < 64 {
                *s.bag_failures.entry(kind).or_default() += 1
            }
            self.pending.clear();
            return;
        }
        s.cash_changes += after.specials;
        s.cash_moves += after.cash_moves;
        for piece in after.added.drain(..) {
            if self.gear_in.len() >= 256 {
                self.gear_in.pop_front();
            }
            self.gear_in.push_back((t, piece))
        }
        self.match_gear(s, t);
        for (item, n) in before.losses(&after) {
            if matches!(item / 10000, 200..=202)
                && self.mapped_at.is_some_and(|when| t - when <= 10.)
            {
                let mut left = n;
                for (slot, count) in before.slot_losses(&after, item) {
                    let m = left.min(count.into());
                    if m > 0 {
                        if self.changes.len() >= 256 {
                            self.changes.pop_front();
                        }
                        self.changes.push_back((t, slot, item, m as u16));
                        left -= m;
                    }
                }
            } else {
                s.account(self.actor, t, Event::Used(item, n, false))
            }
        }
        self.match_uses(s, t);
        s.inventory_anchor(
            self.actor,
            t,
            self.location,
            self.balance,
            Some(&after),
            false,
        );
        self.bag = Some(after);
    }
    fn match_gear(&mut self, s: &mut Stats, t: f64) {
        self.gear_in.retain(|(at, _)| (t - *at).abs() <= 2.);
        self.gear_pick.retain(|(at, id)| {
            if (t - *at).abs() > 2. {
                return false;
            }
            if let Some(i) = self.gear_in.iter().position(|(_, p)| p.id == *id) {
                let (_, piece) = self.gear_in.remove(i).unwrap();
                s.account(self.actor, t, Event::Gear(piece));
                return false;
            }
            true
        });
    }
    pub fn hungry(&self, t: f64) -> usize {
        self.pets.hungry(t)
    }
    fn match_uses(&mut self, s: &mut Stats, t: f64) {
        self.changes.retain(|x| t - x.0 <= 2. && x.3 > 0);
        self.pending.retain(|&(when, slot, id, pet)| {
            if t - when > 2. {
                return false;
            }
            if let Some(row) = self
                .changes
                .iter_mut()
                .find(|x| x.1 == slot && x.2 == id && x.3 > 0)
            {
                row.3 -= 1;
                s.account(self.actor, row.0, Event::Used(id, 1, pet));
                return false;
            }
            true
        });
    }
    fn stat(&mut self, s: &mut Stats, t: f64, d: &[u8]) {
        if d.len() < 11 || d[2] > 1 || d[3] > 1 {
            return;
        }
        let mask = word(d, 5);
        let mut pos = 9;
        let mut vitals = [None, None];
        let mut xp = None;
        let mut money = None;
        for bit in 0..32 {
            if mask & (1 << bit) == 0 {
                continue;
            }
            match bit {
                10 | 12 if pos + 4 <= d.len() => {
                    vitals[(bit - 10) / 2] = Some(word(d, pos));
                    pos += 4
                }
                16 | 18 if pos + 8 <= d.len() => {
                    let value = u64::from_le_bytes(d[pos..pos + 8].try_into().unwrap());
                    pos += 8;
                    if bit == 16 {
                        xp = Some(value)
                    } else {
                        money = Some(value)
                    }
                }
                _ => {
                    if mask & (1 << 18) != 0 {
                        s.update_balance(self.actor, t, None);
                        self.balance = None
                    }
                    return;
                }
            }
        }
        if !matches!(d.get(pos..), Some([0, 0] | [1, _, 0])) {
            return;
        }
        if let (Some([old, max]), Some(hp)) = (self.hp, vitals[0]) {
            if hp <= 999999 {
                if hp < old {
                    s.account(
                        self.actor,
                        t,
                        Event::Action(
                            0,
                            crate::combat::Meter {
                                hp_lost: u64::from(old - hp),
                                deaths: u64::from(hp == 0),
                                ..Default::default()
                            },
                        ),
                    )
                }
                self.assist.vitals(0, old, hp, t);
                self.hp = Some([hp, max.max(hp)]);
                s.hp = self.hp;
            }
        }
        if let (Some([old, max]), Some(mp)) = (self.mp, vitals[1]) {
            if mp <= 999999 {
                self.assist.vitals(1, old, mp, t);
                self.mp = Some([mp, max.max(mp)]);
                s.mp = self.mp;
            }
        }
        if let Some(n) = money.filter(|n| *n <= 1_000_000_000_000) {
            self.observed = t;
            self.revision = self.revision.saturating_add(1);
            s.update_balance(self.actor, t, Some(n));
            if let Some(old) = self.balance.replace(n) {
                if n > old {
                    s.account(self.actor, t, Event::Money(n - old))
                } else if old > n {
                    s.account(self.actor, t, Event::Spent(old - n))
                }
            }
        }
        if let Some(n) = xp {
            s.exp_updates += 1;
            let announced = std::mem::take(&mut self.announced);
            if let Some(old) = self.experience.replace(n) {
                let gain = if n >= old {
                    n - old
                } else if announced > 0 {
                    let limit = crate::profile::EXP.get(self.level.wrapping_sub(1) as usize);
                    self.level = self.level.saturating_add(1);
                    s.level = Some(self.level);
                    limit
                        .filter(|&&v| v >= old)
                        .map_or(announced, |v| (v - old).saturating_add(n))
                } else {
                    s.account(self.actor, t, Event::Loss(old - n));
                    0
                };
                if gain > 0 {
                    self.assist.combat = t;
                    s.account(self.actor, t, Event::Gain(gain))
                }
            }
            s.reading(self.actor, t, self.level, n, false);
        }
    }
    pub fn server(&mut self, s: &mut Stats, session: &str, t: f64, d: &[u8]) -> Option<Value> {
        s.frames += 1;
        if d.len() < 2 {
            return None;
        }
        if matches!(short(d, 0), 0x1a6 | 0x1a9) {
            self.market = Default::default();
            self.roster.begin(d, 0, 0, t);
        } else if let Some(r) = self.roster.observe(d, t) {
            s.rosters += 1;
            s.roster_members += r.character_ids.len() as u64;
            self.evidence = Some(crate::evidence::Evidence::Room(r));
        }
        // Offline totals keep shop and roster counts but never upload live
        // departures or render a market map. Do not retain every historical
        // room's players, stall appearances and names across replay sessions.
        if !s.totals_only {
            if let Some(event) = self.market.observe(d, self.location, t) {
                self.evidence = Some(event);
            }
        }
        match short(d, 0) {
            0x1a6 | 0x1a9 => {
                self.deaths.clear();
                self.ground.clear();
                self.assist.new_map();
                self.gear_in.clear();
                self.gear_pick.clear();
                self.location = None;
                self.opened = None;
                let map = if let Some(n) = book_shift(d) {
                    let pair = |p| {
                        let (v, max) = (word(d, p), word(d, p + 4));
                        (v <= max && (1..=999999).contains(&max)).then_some([v, max])
                    };
                    self.hp = pair(211);
                    self.mp = pair(219);
                    s.hp = self.hp;
                    s.mp = self.mp;
                    self.battle = Default::default();
                    let actor = word(d, 158);
                    if self.actor != Some(actor) {
                        self.pets = Default::default();
                        self.buffs.clear();
                        self.party_id = None;
                    }
                    self.actor = Some(actor);
                    let name = d[170..183].split(|b| *b == 0).next().unwrap_or_default();
                    self.name =
                        (!name.is_empty()).then(|| String::from_utf8_lossy(name).into_owned());
                    self.job = Some(short(d, 201));
                    self.observed = t;
                    self.revision = self.revision.saturating_add(1);
                    s.level = Some(d[197]);
                    s.job = Some(short(d, 201));
                    self.level = d[197];
                    self.balance = Bag::balance(d, n);
                    self.experience =
                        Some(u64::from_le_bytes(d[230 + n..238 + n].try_into().ok()?));
                    if let Some(xp) = self.experience {
                        s.reading(self.actor, t, self.level, xp, true);
                    }
                    self.announced = 0;
                    self.changes.clear();
                    self.bag = Bag::snapshot(d, n);
                    if let Some((bag, worn, decoded)) =
                        self.bag.as_ref().and_then(|b| b.gear.counts())
                    {
                        s.gear_snapshots += 1;
                        s.bag_pieces += bag as u64;
                        s.worn_pieces += worn as u64;
                        s.gear_decoded += decoded as u64;
                    }
                    s.pet_records += self.pets.observe(d, true, t);
                    self.pending.clear();
                    self.hits.clear();
                    word(d, 242 + n)
                } else if d.len() == 103 && d[14..19] == [0; 5] && d[32..36] == [0; 4] {
                    word(d, 36)
                } else {
                    return None;
                };
                if word(d, 10) < 255 && map < 1_000_000_000 {
                    let ch = d[10] + 1;
                    s.account(self.actor, t, Event::Map(map, d.len() != 103));
                    self.hits.clear();
                    self.pending.clear();
                    self.changes.clear();
                    self.battle.reset_map();
                    self.roster.begin(d, ch, map, t);
                    self.location = Some((ch, map));
                    s.inventory_anchor(
                        self.actor,
                        t,
                        self.location,
                        self.balance,
                        self.bag.as_ref(),
                        d.len() != 103,
                    );
                    s.channel = Some(ch);
                    s.map = Some(map);
                }
            }
            0x7e => self.stat(s, t, d),
            0x72 => {
                s.pet_records += self.pets.observe(d, false, t);
                self.inventory(s, t, d)
            }
            0x7d if d.len() == 4 => {
                if let Some(bag) = &mut self.bag {
                    bag.grow(d[2], d[3])
                }
            }
            0x8b if d.len() >= 8 && d[2] == 3 => {
                if word(d, 4) > 0 {
                    s.notices += 1;
                }
                self.announced = self.announced.saturating_add(u64::from(word(d, 4)))
            }
            0x8b => {
                if let Some((value, Some(n))) = facts::pickup(d) {
                    if self.assist.live && s.alerts.len() < 64 {
                        s.alerts.push_back((value, n.into(), false));
                    }
                    s.account(self.actor, t, Event::Item(value, n.into()));
                    if value / 1_000_000 == 1 && n == 1 {
                        if self.gear_pick.len() >= 256 {
                            self.gear_pick.pop_front();
                        }
                        self.gear_pick.push_back((t, value));
                        self.match_gear(s, t)
                    }
                }
            }
            0x3c9 | 0x3d5 if d.len() >= 40 => self
                .battle
                .spawn(d, s.active_index(self.actor).filter(|_| !s.totals_only)),
            0xa7 => {
                match d.get(2) {
                    Some(13) if d.len() > 8 && d[3] == 1 => self.party_id = Some(word(d, 4)),
                    Some(19) if d.len() > 9 => {
                        let n = short(d, 3) as usize;
                        if (1..=13).contains(&n) && d.len() >= 9 + n {
                            self.party_id = Some(word(d, 5 + n))
                        }
                    }
                    Some(16) if d.len() >= 7 && Some(word(d, 3)) == self.actor => {
                        self.party_id = None
                    }
                    _ => (),
                }
                self.battle.update(d, self.actor)
            }
            0x2a8..=0x2aa if d.len() >= 6 && self.actor != Some(word(d, 2)) => {
                let mut targets = crate::combat::Targets::default();
                let mut m =
                    crate::combat::attack(d, false, &mut targets).unwrap_or(crate::combat::Meter {
                        partial: 1,
                        ..Default::default()
                    });
                self.battle.record(&targets, None, false);
                if self.battle.member(self.actor, word(d, 2)) {
                    m.source = Some((word(d, 2), 0));
                    s.account(self.actor, t, Event::Action(0, m));
                }
            }
            0x44d if d.len() >= 10 && self.actor != Some(word(d, 6)) => {
                if self.battle.credit.len() >= 4000 {
                    self.battle.credit.clear();
                }
                self.battle.samples.remove(&word(d, 2));
                self.battle.credit.insert(word(d, 2), (t, word(d, 6)));
                self.hits.remove(&word(d, 2));
            }
            0x44d if d.len() >= 10 && self.actor == Some(word(d, 6)) => {
                if self.hits.len() > 4096 {
                    self.hits.clear()
                }
                self.battle.credit.remove(&word(d, 2));
                self.hits.insert(word(d, 2), t);
            }
            0x3d4 if d.len() == 16 && d[6] == 1 => {
                let id = word(d, 2);
                let mob = self.battle.mobs.remove(&id).unwrap_or_default();
                let sample = self.battle.samples.remove(&id);
                if self.hits.remove(&id).is_some() {
                    s.kill_updates += 1;
                    if let Some((k, count)) = sample.filter(|(k, count)| {
                        *count > 0 && mob > 0 && Some(*k) == s.active_index(self.actor)
                    }) {
                        *s.segments[k]
                            .distribution
                            .entry(mob)
                            .or_default()
                            .entry(count)
                            .or_default() += 1;
                    }
                    self.assist.combat = t;
                    if self.assist.live {
                        self.death(t, id, false)
                    }
                    s.account(self.actor, t, Event::Kill(mob))
                } else if let Some((_, who)) =
                    self.battle.credit.remove(&id).filter(|&(at, who)| {
                        (0.0..=120.).contains(&(t - at)) && self.battle.member(self.actor, who)
                    })
                {
                    s.kill_updates += 1;
                    if self.assist.live {
                        self.death(t, id, true)
                    }
                    s.account(
                        self.actor,
                        t,
                        Event::Action(
                            0,
                            crate::combat::Meter {
                                party_kills: 1,
                                source: Some((who, mob)),
                                ..Default::default()
                            },
                        ),
                    )
                }
            }
            0x471
                if matches!(d.len(), 115 | 118 | 123 | 126 | 134)
                    && d[2] == 0
                    && d[3] == 1
                    && d[8] <= 1
                    && (d[8] == 1) == matches!(d.len(), 115 | 118)
                    && (d[8] == 1 || (1_000_000..10_000_000).contains(&word(d, 21))) =>
            {
                s.drops += 1;
                if self.assist.live && d[8] == 0 {
                    let owner = word(d, 25);
                    let source = word(d, 42);
                    let object = word(d, 4);
                    if owner != 0
                        && (Some(owner) == self.actor || Some(owner) == self.party_id)
                        && !(source == 0 && d[29] == 0 && d[62] == 1)
                        && !self.ground.iter().any(|g| g.object == object)
                    {
                        let party = self
                            .deaths
                            .iter()
                            .rev()
                            .find(|(when, id, _)| {
                                *id == source && (0.0..=10.).contains(&(t - when))
                            })
                            .map(|v| v.2);
                        if let Some(k) = s.active_index(self.actor) {
                            let finds = &mut s.segments[k].finds;
                            if finds.len() < 512 {
                                finds.push((t, word(d, 21), party));
                            }
                        }
                        if self.ground.len() >= 256 {
                            self.ground.pop_front();
                        }
                        self.ground.push_back(crate::details::Drop {
                            object,
                            at: t,
                            item: word(d, 21),
                            party,
                            gone: None,
                        });
                        if s.alerts.len() < 64 {
                            s.alerts.push_back((word(d, 21), 0, party.unwrap_or(false)))
                        }
                    }
                }
            }
            0x472 if self.assist.live => {
                if let Some((id, how, taker)) = facts::ground_leave(d) {
                    if let Some(row) = self
                        .ground
                        .iter_mut()
                        .find(|r| r.object == id && r.gone.is_none())
                    {
                        row.gone = Some((
                            t,
                            how,
                            taker.map(|who| {
                                if Some(who) == self.actor {
                                    "me"
                                } else if self.battle.member(self.actor, who) {
                                    "party"
                                } else {
                                    "other"
                                }
                            }),
                        ));
                    }
                }
            }
            0x7f => {
                if let Some((id, ms)) = facts::buff(d) {
                    s.buffs += 1;
                    if self.assist.live && self.assist.due.len() < 1024 {
                        self.assist.due.insert(
                            id,
                            t + f64::from(ms) / 1000. + if id < 0 { 10. } else { -3. },
                        );
                    }
                    if id > 0 && self.durations.len() < 1024 {
                        self.durations.insert(id, f64::from(ms) / 1000.);
                    }
                    if self.buffs.len() < 1024 {
                        self.buffs.insert(
                            id,
                            (
                                t + f64::from(ms) / 1000.,
                                d[2..126].try_into().ok()?,
                                f64::from(ms) / 1000.,
                            ),
                        );
                    }
                }
            }
            0x80 if d.len() >= 129 && d[2..4] == [1, 1] => self.buffs.retain(|id, (_, m, _)| {
                let keep = !m.iter().zip(&d[5..129]).any(|(a, b)| a & b != 0);
                if !keep && *id < 0 {
                    if let Some(at) = self.assist.due.get_mut(id) {
                        *at = t + 1.
                    }
                }
                keep
            }),
            0x577 | 0x57a => self.opened = (d.len() >= 20 && d[2] == 2).then(|| d.to_vec()),
            0x578 | 0x57b => {
                let opened = self.opened.take()?;
                let v = match shop(&opened, d, session, t, self.location, &self.market) {
                    Ok(v) => v,
                    Err(reason) => {
                        *s.shop_failures.entry(reason.to_owned()).or_default() += 1;
                        s.rejected += 1;
                        return None;
                    }
                };
                s.shops += 1;
                s.owners += u64::from(!v["owner"].is_null());
                for row in v["items"].as_array()? {
                    s.rows += 1;
                    s.price_sum = s.price_sum.saturating_add(row["price"].as_u64()?);
                    s.stock_sum += row["stock"].as_u64()?;
                    s.bundle_sum += row["bundle"].as_u64()?;
                }
                return Some(v);
            }
            _ => {}
        }
        None
    }
}

impl Stats {
    pub fn protocol_warning(&self) -> bool {
        self.notices >= 30
            && (self.exp_updates.saturating_mul(2) < self.notices || self.kill_updates == 0)
    }
    pub fn totals() -> Self {
        Self {
            totals_only: true,
            ..Self::configured()
        }
    }
    pub fn configured() -> Self {
        Self {
            towns: crate::prices::Book::load().towns(),
            rules: crate::settings::current(),
            ..Self::default()
        }
    }
    pub fn summary(&self) -> String {
        format!("帧数 {}    客户端 {}    未识别 {}\r\n等级 {}    职业 {}    地图 {}    频道 {}\r\n经验 {}    金币 {}    击杀 {}    地面掉落 {}\r\n拾取 {}    装备 {}    消耗 {}    宠物确认 {}    Buff {}\r\n商店 {}    店主 {}    商品 {}    库存 {}\r\n伤害 {}    命中行 {}    队友伤害 {}    队友击杀 {}    未解攻击 {}\r\nHP {}    MP {}    死亡 {}\r\n装备属性匹配 {}    特殊栏变更 {}    宠物记录 {}    估算变动 {}    金币支出 {}",
        self.frames,self.client,self.rejected,show(self.level),show(self.job),show(self.map),show(self.channel),self.exp,self.mesos,self.kills,self.drops,self.items,self.equipment,self.used,self.pet_used,self.buffs,self.shops,self.owners,self.rows,self.stock_sum,self.combat.damage,self.combat.hits,self.combat.party_damage,self.combat.party_kills,self.combat.partial,crate::scanner::vitals(self.hp),crate::scanner::vitals(self.mp),self.combat.deaths,self.matched_gear,self.cash_changes,self.pet_records,self.estimated_changes,self.mesos_spent)
    }
}
#[test]
fn display_health_and_expiry_are_not_input() {
    let mut s = Stats {
        notices: 29,
        ..Default::default()
    };
    assert!(!s.protocol_warning());
    s.notices = 30;
    s.exp_updates = 15;
    assert!(s.protocol_warning());
    s.kill_updates = 1;
    assert!(!s.protocol_warning());
    s.exp_updates = 14;
    assert!(s.protocol_warning());
    let mut actor = State::default();
    actor.assist.pinned.insert(123);
    actor.buffs.insert(123, (121., [0; 124], 100.));
    actor.buffs.insert(-2000001, (120., [0; 124], 40.));
    assert_eq!(actor.reminders(120., 3), vec![123]);
    assert_eq!(actor.active_buffs(120.).count(), 1);
    let rows: Vec<_> = actor.desktop_buffs(122.).collect();
    assert!(rows.iter().any(|b| b["ending"] == true && b["on"] == 80.));
    assert!(rows
        .iter()
        .any(|b| b["pinned"] == true && b["seconds"] == 0));
    assert!(actor.reminders(129., 3).is_empty());
    assert_eq!(actor.desktop_buffs(129.).count(), 1);
}

pub fn show<T: std::fmt::Display>(x: Option<T>) -> String {
    x.map(|v| v.to_string()).unwrap_or_else(|| "—".into())
}
