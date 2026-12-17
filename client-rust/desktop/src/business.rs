#[cfg(test)]
mod compatibility;
mod drops;
pub(crate) mod effects;
mod items;
mod reminders;
use crate::ledger::Event;
use crate::{
    inventory::Bag,
    profile::{FIX, VERSIONS},
};
use cw_transport::facts;
use serde::Serialize;
use serde_json::{json, Value};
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
    #[serde(skip)]
    pub(crate) priced_finds: BTreeMap<u32, f64>,
    #[serde(skip)]
    pub(crate) wanted_items: std::collections::BTreeSet<u32>,
    // Omit live party/market details on aggregate-only replays.
    #[serde(skip)]
    pub totals_only: bool,
    // SQLite repair additionally needs just the anonymous transaction track.
    #[serde(skip)]
    pub(crate) history_charts: bool,
    // Read-only r5 comparison. Only matched inventory receipts get counted.
    #[serde(skip)]
    pub(crate) unmarked_pet_request: bool,
    #[serde(skip)]
    pub(crate) unmarked_pet_uses: BTreeMap<usize, BTreeMap<u32, u64>>,
    // Offline A/B test only. No shipped configuration can turn off a
    // verified equipment layout or silently revert a live inventory.
    #[cfg(test)]
    #[serde(skip)]
    pub(crate) legacy_single_equipment: bool,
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
    pub(crate) ledgers: HashMap<u64, crate::ledger::Ledger>,
    #[serde(skip)]
    pub(crate) next_generation: u64,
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
    remind: reminders::Reminders,
    party_id: Option<u32>,
    deaths: VecDeque<drops::Death>,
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
    readings: [Option<u32>; 2],
    pub(crate) mp: Option<[u32; 2]>,
    opened: Option<Vec<u8>>,
    pub(crate) bag: Option<Bag>,
    items: items::Matches,
    pub(crate) pets: crate::pets::Pets,
    pub(crate) actor: Option<u32>,
    // An unlabelled stream owns a local ledger only. Never use this ID as
    // evidence of character ownership, party membership or a server ID.
    temporary: Option<u64>,
    pub(crate) generation: u64,
    superseded: bool,
    pub(crate) seen_at: Option<f64>,
    pub(crate) balance: Option<u64>,
    pub(crate) experience: Option<u64>,
    announced: u64,
    pub(crate) level: u8,
    mapped_at: Option<f64>,
    recorded_table: Option<HashMap<u16, u16>>,
    pub(crate) client_at: Option<f64>,
    hits: HashMap<u32, f64>,
    buffs: HashMap<i32, (f64, [u8; 124], f64)>,
    pub(crate) durations: HashMap<i32, f64>,
    buff_on: HashMap<i32, f64>,
    pub location: Option<(u8, u32)>,
}
pub(crate) mod market;
pub(crate) fn book_shift(d: &[u8]) -> Option<usize> {
    market::book_shift(d)
}
impl State {
    pub(crate) fn ledger_id(&self) -> Option<u64> {
        self.actor.map(u64::from).or(self.temporary)
    }
    fn begin_unknown(&mut self, s: &mut Stats, t: f64) {
        if self.ledger_id().is_some() || !s.rules.enabled {
            return;
        }
        s.next_generation += 1;
        self.temporary = Some(u64::from(u32::MAX) + s.next_generation);
        if let Some((_, map)) = self.location {
            s.account(self.temporary, t, Event::Map(map, false));
        }
    }
    pub(crate) fn replay_table(&mut self, d: &[u8], t: f64) {
        self.recorded_table = crate::wire::table(d);
        self.mapped_at = self.recorded_table.as_ref().map(|_| t);
    }
    pub(crate) fn replay_action(&self, d: &[u8], saved: Option<u16>) -> Option<u16> {
        // ReplayTracker.renumber_client is false: recorded indices have
        // already been normalized. Missing ones use the original table.
        saved.or_else(|| {
            d.get(1)?;
            self.recorded_table.as_ref()?.get(&short(d, 0)).copied()
        })
    }
    pub fn server_gap(&mut self) {
        self.recorded_table = None;
        self.mapped_at = None;
        // Never pair a partial shop, roster, departure or inventory update
        // across missing frames. The long-running grind ledger survives.
        self.roster = Default::default();
        self.market = Default::default();
        self.evidence = None;
        self.opened = None;
        if self.bag.is_some() || self.balance.is_some() {
            self.bump_inventory();
        }
        self.balance = None;
        self.observed = 0.;
        self.bag = None;
        self.items.clear();
    }
    pub fn desktop_buffs(&self, t: f64) -> impl Iterator<Item = Value> + '_ {
        // The overlay waits for an item cancellation before announcing it.
        // Keep the visual grace period separate from "active" and recast logic.
        self.buffs.iter().filter_map(move |(&id,&(end,_,total))|{
            let left=end-t;
            let ending=id<0 && left<=0. && left> -9.;
            if left<=0. && !ending {return None}
            let on=self.buff_on.get(&id).copied().unwrap_or(end-total);
            Some(json!({"source":id,"seconds":(left.max(0.)*10.).round_ties_even()/10.,"total":total,"on":on,
                "ending":ending,"name":crate::assist::name(id),"item_id":(id<0).then(||id.unsigned_abs()),
                "pinned":self.assist.pinned.contains(&id),"proc":crate::details::proc(id as u32)}))
        }).chain(self.assist.pinned.iter().filter_map(move |&id|{
            if self.buffs.get(&id).is_some_and(|v|v.0>t || id<0 && v.0+9.>t) {return None}
            Some(json!({"source":id,"name":crate::assist::name(id),"seconds":0,
                "total":self.durations.get(&id).or_else(||self.assist.pin_totals.get(&id)).copied().unwrap_or_default(),"pinned":true,
                "item_id":(id<0).then(||id.unsigned_abs()),"proc":crate::details::proc(id as u32)}))
        }))
    }
    #[cfg(test)]
    pub fn active_buffs(&self, t: f64) -> impl Iterator<Item = i32> + '_ {
        self.buffs
            .iter()
            .filter_map(move |(&id, (end, _, _))| (*end > t).then_some(id))
    }
    pub fn client(&mut self, s: &mut Stats, t: f64, index: Option<u16>, data: &[u8]) {
        s.frames += 1;
        s.client += 1;
        if self.retired(s) {
            return;
        }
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
                    .record(&targets, s.active_index(self.ledger_id()), true);
            }
            if meter.attacks > 0 {
                self.assist.combat = t;
                self.preserve(s, 0);
            }
            s.account(self.ledger_id(), t, Event::Action(skill, meter));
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
            self.request(s, t, slot, id, pet);
        }
    }
    fn bump_inventory(&mut self) {
        self.revision = self.revision.saturating_add(1);
    }
    fn forget_balance(&mut self, s: &mut Stats) {
        if self.balance.take().is_some() {
            self.bump_inventory();
        }
        s.update_balance(self.ledger_id(), None);
    }
    fn inventory(&mut self, s: &mut Stats, t: f64, d: &[u8]) {
        let Some(before) = self.bag.take() else {
            return;
        };
        let mut after = before.clone();
        #[cfg(test)]
        if s.legacy_single_equipment && d.get(9..11) == Some(&[0, 1]) && word(d, 4) > 1 {
            // market_inventory.py in the previous desktop: equipment
            // additions were only accepted in the final record.
            s.bag_gap(self.ledger_id());
            self.items.clear();
            return;
        }
        if after.update(d).is_none() {
            self.bump_inventory();
            s.bag_gap(self.ledger_id());
            let kind = if d.len() >= 11 {
                format!("{}-{}-{}-{}", d[9], d[10], word(d, 4), d.len())
            } else {
                "short".into()
            };
            if s.bag_failures.len() < 64 {
                *s.bag_failures.entry(kind).or_default() += 1
            }
            self.items.clear();
            return;
        }
        self.observed = t;
        if !before.same_positions(&after) {
            self.bump_inventory();
        }
        s.cash_changes += after.specials;
        s.cash_moves += after.cash_moves;
        self.bag_changed(s, t, &before, &after);
        s.inventory_anchor(
            self.ledger_id(),
            t,
            self.location,
            self.balance,
            Some(&after),
            false,
        );
        self.bag = Some(after);
    }
    pub fn hungry(&self, t: f64) -> usize {
        self.pets.hungry(t)
    }
    fn stat(&mut self, s: &mut Stats, t: f64, d: &[u8]) {
        if d.len() < 11 || d[2] > 1 || d[3] > 1 {
            self.forget_balance(s);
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
                        self.forget_balance(s);
                    }
                    return;
                }
            }
        }
        if !matches!(d.get(pos..), Some([0, 0] | [1, _, 0])) {
            if money.is_some() {
                self.forget_balance(s);
            }
            return;
        }
        // A stat update establishes a current reading even if no valid
        // maxima were captured. Do not invent a maximum for HP warnings.
        for (kind, reading) in vitals.into_iter().enumerate() {
            let Some(value) = reading.filter(|&v| v <= 999_999) else {
                continue;
            };
            let old = self.readings[kind].replace(value);
            if let Some(old) = old {
                if old > value {
                    s.loss_limit(self.ledger_id(), kind == 0, old - value);
                    if kind == 0 {
                        s.account(
                            self.ledger_id(),
                            t,
                            Event::Action(
                                0,
                                crate::combat::Meter {
                                    hp_lost: u64::from(old - value),
                                    deaths: u64::from(value == 0),
                                    ..Default::default()
                                },
                            ),
                        );
                    }
                }
                self.assist.vitals(kind, old, value, t);
            }
            let (current, summary) = if kind == 0 {
                (&mut self.hp, &mut s.hp)
            } else {
                (&mut self.mp, &mut s.mp)
            };
            if let Some([_, max]) = *current {
                *current = Some([value, max.max(value)]);
                *summary = *current;
            }
        }
        if money.is_some_and(|n| n > 1_000_000_000_000) {
            self.forget_balance(s);
        } else if let Some(n) = money {
            self.observed = t;
            if self.balance != Some(n) {
                self.bump_inventory();
            }
            s.update_balance(self.ledger_id(), Some(n));
            if let Some(old) = self.balance.replace(n) {
                if n > old {
                    s.account(self.ledger_id(), t, Event::Money(n - old))
                } else if old > n {
                    s.account(self.ledger_id(), t, Event::Spent(old - n))
                }
            }
        }
        if let Some(n) = xp {
            s.exp_updates += 1;
            self.begin_unknown(s, t);
            let announced = std::mem::take(&mut self.announced);
            if let Some(old) = self.experience.replace(n) {
                let gain = if n >= old {
                    n - old
                } else if announced > 0 {
                    let limit = crate::profile::EXP.get(self.level.wrapping_sub(1) as usize);
                    // Without a character snapshot we know the gain from
                    // its notification, but not which level was reached.
                    if self.level != 0 {
                        self.level = self.level.saturating_add(1);
                        s.level = Some(self.level);
                        s.set_role(self);
                    }
                    limit
                        .filter(|&&v| v >= old)
                        .map_or(announced, |v| (v - old).saturating_add(n))
                } else {
                    s.account(self.ledger_id(), t, Event::Loss(old - n));
                    0
                };
                if gain > 0 {
                    self.assist.combat = t;
                    s.account(self.ledger_id(), t, Event::Gain(gain))
                }
            }
            s.reading(self.ledger_id(), t, self.level, n, false);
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
        let op = short(d, 0);
        // Old TCP connections can still deliver a few frames after the
        // replacement snapshot. Keep market traffic separate from this guard.
        if self.retired(s) && !matches!(op, 0x577 | 0x578 | 0x57a | 0x57b) {
            return None;
        }
        self.seen_at = Some(t);
        match op {
            0x1a6 | 0x1a9 => {
                self.deaths.clear();
                self.assist.new_map();
                self.items.clear();
                self.location = None;
                self.opened = None;
                let entry = market::Entry::parse(d, d.len())?;
                let previous_actor = self.actor;
                if let market::Entry::Channel(n) = entry {
                    let pair = |p| {
                        let (v, max) = (word(d, p), word(d, p + 4));
                        (v <= max && (1..=999999).contains(&max)).then_some([v, max])
                    };
                    let actor = word(d, 158);
                    let new_connection = self.actor != Some(actor);
                    if let (Some(hp), Some(mp)) = (pair(211), pair(219)) {
                        self.hp = Some(hp);
                        self.mp = Some(mp);
                        self.readings = [Some(hp[0]), Some(mp[0])];
                    } else if new_connection {
                        self.hp = None;
                        self.mp = None;
                        self.readings = [None; 2];
                    }
                    s.hp = self.hp;
                    s.mp = self.mp;
                    self.battle = Default::default();
                    if let Some(temporary) = self.temporary.take() {
                        s.identify_session(temporary, actor, t);
                    }
                    // A first snapshot identifies this stream. Buffs and
                    // pets seen on it already are valid for that same role.
                    // A genuine role change must not inherit the old state.
                    if new_connection && previous_actor.is_some() {
                        self.ground.clear();
                        self.pets = Default::default();
                        self.buffs.clear();
                        self.remind = Default::default();
                        self.buff_on.clear();
                        self.durations.clear();
                        self.assist.combat = 0.;
                        self.assist.keys = Default::default();
                        if self.assist.live {
                            self.assist.keys.server(d);
                        }
                        self.party_id = None;
                    }
                    self.actor = Some(actor);
                    let name = d[170..183].split(|b| *b == 0).next().unwrap_or_default();
                    self.name =
                        (!name.is_empty()).then(|| String::from_utf8_lossy(name).into_owned());
                    self.job = Some(short(d, 201));
                    self.observed = t;
                    self.bump_inventory();
                    s.level = Some(d[197]);
                    s.job = Some(short(d, 201));
                    self.level = d[197];
                    if new_connection {
                        self.adopt(s, t);
                    }
                    s.set_role(self);
                    self.balance = Bag::balance(d, n);
                    self.experience =
                        Some(u64::from_le_bytes(d[230 + n..238 + n].try_into().ok()?));
                    if let Some(xp) = self.experience {
                        s.reading(self.ledger_id(), t, self.level, xp, new_connection);
                    }
                    self.announced = 0;
                    self.bag = Bag::snapshot(d, n);
                    if let Some((bag, worn, decoded)) =
                        self.bag.as_ref().and_then(|b| b.gear.counts())
                    {
                        s.gear_snapshots += 1;
                        s.bag_pieces += bag as u64;
                        s.worn_pieces += worn as u64;
                        s.gear_decoded += decoded as u64;
                    }
                    self.observe_pets(s, d, true, t);
                    self.hits.clear();
                }
                if let Some((ch, map)) = entry.context(d) {
                    s.account(
                        self.ledger_id(),
                        t,
                        Event::Map(map, self.actor != previous_actor),
                    );
                    self.hits.clear();
                    self.battle.reset_map();
                    self.roster.begin(d, ch, map, t);
                    self.location = Some((ch, map));
                    s.inventory_anchor(
                        self.ledger_id(),
                        t,
                        self.location,
                        self.balance,
                        self.bag.as_ref(),
                        // Every full snapshot replaces the ordinary bag,
                        // even on the same socket after a stream gap.
                        matches!(entry, market::Entry::Channel(_)),
                    );
                    s.channel = Some(ch);
                    s.map = Some(map);
                }
            }
            0x7e => self.stat(s, t, d),
            0x72 => {
                self.observe_pets(s, d, false, t);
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
                    self.pickup(s, t, value, n);
                }
            }
            0x3c9 | 0x3d5 if d.len() >= 40 => self.battle.spawn(
                d,
                s.active_index(self.ledger_id()).filter(|_| !s.totals_only),
            ),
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
                    s.account(self.ledger_id(), t, Event::Action(0, m));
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
                        *count > 0 && mob > 0 && Some(*k) == s.active_index(self.ledger_id())
                    }) {
                        *s.segments[k]
                            .distribution
                            .entry(mob)
                            .or_default()
                            .entry(count)
                            .or_default() += 1;
                    }
                    self.assist.combat = t;
                    self.death(s, t, id, None);
                    s.account(self.ledger_id(), t, Event::Kill(mob))
                } else if let Some((_, who)) =
                    self.battle.credit.remove(&id).filter(|&(at, who)| {
                        (0.0..=120.).contains(&(t - at)) && self.battle.member(self.actor, who)
                    })
                {
                    s.kill_updates += 1;
                    self.death(s, t, id, Some(who));
                    s.account(
                        self.ledger_id(),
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
                if d[8] == 0 {
                    self.ground_drop(s, d, t)
                }
            }
            0x472 if self.assist.live => {
                if let Some((id, how, taker)) = facts::ground_leave(d) {
                    if let Some(row) = self
                        .ground
                        .iter_mut()
                        .find(|r| r.object == id && r.gone.is_none())
                    {
                        row.taker_name = taker.and_then(|who| {
                            if Some(who) == self.actor {
                                self.name.clone()
                            } else {
                                self.battle.names.get(&who).cloned()
                            }
                        });
                        row.gone = Some((
                            (t * 100.).round_ties_even() / 100.,
                            how,
                            taker.map(|who| {
                                if Some(who) == self.actor {
                                    "me"
                                } else if self.battle.names.contains_key(&who) {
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
                    if id < 0 && self.assist.live {
                        s.want_item(id.unsigned_abs());
                    }
                    if self.durations.len() < 1024 || self.durations.contains_key(&id) {
                        self.durations.insert(id, f64::from(ms) / 1000.);
                    }
                    if self.buffs.get(&id).is_none_or(|held| held.0 <= t)
                        && (self.buff_on.len() < 1024 || self.buff_on.contains_key(&id))
                    {
                        self.buff_on.insert(id, t);
                    }
                    if self.buffs.len() < 1024 || self.buffs.contains_key(&id) {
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
            0x80 if d.len() >= 129 && d[2..4] == [1, 1] => {
                self.buffs.retain(|_, (_, m, _)| {
                    // Tracker.other requires all of the source's nonempty
                    // mask. One shared flag must not cancel a paired buff.
                    m.iter().all(|&v| v == 0) || m.iter().zip(&d[5..129]).any(|(a, b)| a & b != *a)
                });
            }
            0x577 | 0x57a => self.opened = (d.len() >= 20 && d[2] == 2).then(|| d.to_vec()),
            0x578 | 0x57b => {
                let opened = self.opened.take()?;
                let v = match market::shop(&opened, d, session, t, self.location, &self.market) {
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
        // Tracker.observe also confirms the unchanged bag on ordinary
        // server messages. This never renews an unreadable bag.
        if !matches!(op, 0x32 | 0x72 | 0x1a6 | 0x1a9) && self.bag.is_some() {
            s.confirm_inventory(self, t);
        }
        if matches!(op, 0x7e | 0x7f | 0x80 | 0x3d4 | 0x5f6 | 0x5f7) {
            self.preserve(s, op);
        }
        None
    }
}

impl Stats {
    // Tracker.prices.want includes buff consumables and uncollected drops.
    // Queue item IDs only, never dispatch I/O on the packet thread.
    fn want_item(&mut self, item: u32) {
        if self.wanted_items.len() < 1024 && (1..1_000_000_000).contains(&item) {
            self.wanted_items.insert(item);
        }
    }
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
        let book = crate::prices::Book::load();
        Self {
            towns: book.towns(),
            priced_finds: book.priced_finds(),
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
    actor.assist.combat = 118.;
    assert_eq!(actor.reminders(&s, 120., 3), vec![123]);
    assert_eq!(actor.active_buffs(120.).count(), 1);
    let rows: Vec<_> = actor.desktop_buffs(122.).collect();
    assert!(rows.iter().any(|b| b["ending"] == true && b["on"] == 80.));
    assert!(rows
        .iter()
        .any(|b| b["pinned"] == true && b["seconds"] == 0));
    assert!(actor.reminders(&s, 129., 3).is_empty());
    assert_eq!(actor.desktop_buffs(129.).count(), 1);
}

pub fn show<T: std::fmt::Display>(x: Option<T>) -> String {
    x.map(|v| v.to_string()).unwrap_or_else(|| "—".into())
}
