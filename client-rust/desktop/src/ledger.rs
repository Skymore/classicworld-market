use crate::combat::{combine, Meter};
use std::collections::BTreeMap;
// Verified default rules. Staged gains are discarded if a run never starts.
use crate::business::Stats;
use serde::Serialize;
use std::collections::VecDeque;
#[derive(Clone, Copy)]
pub enum Event {
    Gain(u64),
    Loss(u64),
    Money(u64),
    Spent(u64),
    Item(u32, u64),
    Gear(crate::gear::Piece),
    Used(u32, u64, bool),
    Kill(u32),
    Action(u32, Meter),
    Map(u32, bool),
}
#[derive(Clone, Serialize, serde::Deserialize)]
struct Anchor {
    at: f64,
    map: u32,
    balance: Option<u64>,
    bags: BTreeMap<u32, u64>,
}
#[derive(Clone, Default, Serialize, serde::Deserialize)]
#[serde(default)]
pub struct Ledger {
    #[serde(skip)]
    pub(crate) carry: crate::business::effects::Carry,
    name: Option<String>,
    level: Option<u8>,
    job: Option<u16>,
    xp: Option<(f64, u8, u64)>,
    anchor: Option<Anchor>,
    map: Option<u32>,
    active: Option<usize>,
    last: f64,
    paused_at: Option<f64>,
    manual: bool,
    map_pause: bool,
    offline: bool,
    disconnect_pause: bool,
    parts: Vec<usize>,
    #[serde(skip)]
    staged: VecDeque<(f64, Event)>,
    #[serde(skip)]
    gains: VecDeque<f64>,
}
#[derive(Clone, Default, Serialize, serde::Deserialize, Debug)]
pub struct Exclusions {
    pub loot: std::collections::BTreeSet<u32>,
    pub used: std::collections::BTreeSet<u32>,
}
impl Exclusions {
    fn capture(rules: &crate::settings::Settings) -> Self {
        if rules.exclude_enabled {
            Self {
                loot: rules.exclude_loot.clone(),
                used: rules.exclude_used.clone(),
            }
        } else {
            Self::default()
        }
    }
}
#[derive(Clone, Default, Serialize, serde::Deserialize, Debug)]
#[serde(default)]
pub struct Segment {
    // None: still open or legacy file without an exclusion snapshot.
    // Some(empty): completed with the exclusion toggle disabled.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub excluded: Option<Exclusions>,
    #[serde(skip)]
    pub actor: Option<u32>,
    #[serde(skip)]
    pub(crate) temporary: Option<u64>,
    #[serde(skip)]
    pub(crate) name: Option<String>,
    pub kills_estimated: bool,
    pub combat: Meter,
    #[serde(skip)]
    pub team: crate::party::Team,
    pub gear: Vec<crate::gear::Piece>,
    pub loot: BTreeMap<u32, u64>,
    pub consumption: BTreeMap<u32, u64>,
    pub mobs: BTreeMap<u32, u64>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub distribution: BTreeMap<u32, BTreeMap<u32, u64>>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub finds: Vec<(f64, u32, Option<bool>)>,
    // Names are only used in the live overlay. Equipment properties may be
    // revalued in local history without keeping the identity of a teammate.
    #[serde(skip)]
    pub find_names: BTreeMap<usize, String>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub find_pieces: BTreeMap<usize, crate::gear::Piece>,
    pub skills: BTreeMap<u32, u64>,
    pub active: f64,
    pub track: crate::timeline::Track,
    pub lost: u64,
    pub deaths: u64,
    pub hp_drops: u64,
    pub max_hit: u32,
    pub mp_cost: u32,
    pub seen_kills: u64,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub seen_drops: BTreeMap<u32, u64>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub buffs: BTreeMap<i32, f64>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub buff_totals: BTreeMap<i32, f64>,
    pub bridged: u64,
    // Audit evidence. Do not sum these arrays into earnings or uploads.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub balance_bridges: Vec<u64>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub idle_coins: Vec<u64>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub manual_xp: Vec<u64>,
    pub pet_uses: u64,
    pub casts: BTreeMap<u32, u64>,
    pub indices: Vec<usize>,
    // Local identity of one continuous run, before splitting by map.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub chain: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub previous: Option<usize>,
    pub map: Option<u32>,
    pub start: f64,
    pub level: Option<u8>,
    pub job: Option<u16>,
    pub last: f64,
    pub exp: u64,
    pub mesos: u64,
    pub mesos_spent: u64,
    pub estimated_changes: u64,
    pub bag_gaps: u64,
    pub kills: u64,
    pub used: u64,
    pub items: u64,
}
impl std::fmt::Debug for Ledger {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str("Ledger")
    }
}
impl Segment {
    pub(crate) fn ledger_id(&self) -> Option<u64> {
        self.actor.map(u64::from).or(self.temporary)
    }
    pub fn net_exp(&self) -> i64 {
        (i128::from(self.exp) - i128::from(self.lost)).clamp(i64::MIN.into(), i64::MAX.into())
            as i64
    }
    pub fn duration(&self) -> f64 {
        (self.last - self.start).max(0.)
    }
    pub fn summary(&self) -> String {
        format!(
            "地图 {}    等级 {}    职业 {}    经验 {}    金币 {}    击杀 {}    拾取 {}    消耗 {}    伤害 {}    队友 {}    有效 {:.0} 秒",
            crate::business::show(self.map),
            crate::business::show(self.level),
            crate::business::show(self.job),
            self.exp,
            self.mesos,
            self.kills,
            self.items,
            self.used,self.combat.damage,self.combat.party_damage,self.active
        )
    }
}
#[derive(Default)]
struct Group {
    run: Segment,
    active: f64,
    current: Option<u32>,
    durations: BTreeMap<Option<u32>, f64>,
    order: Vec<Option<u32>>,
}
impl Group {
    fn qualifies(&self, min: u32) -> bool {
        self.active >= f64::from(min) && self.run.kills > 0
    }
    fn credit(&mut self, map: Option<u32>, dt: f64) {
        self.active += dt;
        if !self.durations.contains_key(&map) {
            self.order.push(map);
        }
        *self.durations.entry(map).or_default() += dt;
        let current = self
            .durations
            .get(&self.run.map)
            .copied()
            .unwrap_or_default();
        // Run.home resolves a tie in favour of the first visited map.
        if self.durations[&map] > current
            || (map != self.run.map
                && self.durations[&map] == current
                && self.order.iter().position(|x| *x == map)
                    < self.order.iter().position(|x| *x == self.run.map))
        {
            self.run.map = map;
        }
    }
    fn merge(&mut self, other: Self) {
        self.run.absorb(&other.run);
        self.current = other.current;
        for map in other.order {
            self.credit(map, other.durations[&map])
        }
    }
}
impl Ledger {
    pub(crate) fn prepare_restart(&mut self, parts: &mut [Segment], t: f64) {
        // Tracker.restore pauses only previously active runs. It does
        // not have a character's buff snapshot at the saved timestamp.
        if self.active.is_some() {
            self.last = t;
            self.pause(parts, t);
            self.disconnect_pause = true;
        }
    }
    pub(crate) fn pending_parts(&self) -> &[usize] {
        &self.parts
    }

    fn segment(&self, owner: u64, start: f64) -> Segment {
        let actor = u32::try_from(owner).ok();
        Segment {
            actor,
            temporary: actor.is_none().then_some(owner),
            name: self.name.clone(),
            level: self.level,
            job: self.job,
            map: self.map,
            start,
            ..Default::default()
        }
    }
    fn pause(&mut self, parts: &mut [Segment], t: f64) {
        if let Some(i) = self.active.take() {
            self.carry.credit(&mut parts[i], self.last, t);
            parts[i].last = t;
            self.paused_at = Some(t);
            self.map_pause = false;
            self.disconnect_pause = false;
        }
    }
    fn end(
        &mut self,
        parts: &mut [Segment],
        runs: &mut Vec<Segment>,
        t: f64,
        rules: &crate::settings::Settings,
    ) {
        if self.parts.is_empty() {
            return;
        }
        // Tracker.end detaches the character before the final pause. The
        // trailing interval credits time but has no active buff snapshot.
        self.last = t;
        self.pause(parts, t);
        let end = self
            .paused_at
            .filter(|&at| t - at > f64::from(rules.end_after_seconds))
            .unwrap_or(t);
        self.finish(parts, runs, rules);
        if let Some(run) = runs.last_mut() {
            run.last = run.last.max(end);
        }
    }
    // Build live and finished records through the same map splitting rules.
    // While a new map is still in progress it gets its own provisional row.
    // Only merge a short tail after leaving the map or ending the run.
    fn groups(&self, parts: &[Segment], min: u32, live_until: Option<f64>) -> Vec<Group> {
        // An unqualified excursion belongs to the preceding record. At
        // the beginning of a chain it stays with the first qualifying map.
        let mut groups: Vec<Group> = Vec::new();
        let chain = self.parts.first().copied();
        for &i in &self.parts {
            let seg = &parts[i];
            if groups.len() > 1
                && groups
                    .last()
                    .is_some_and(|g| g.current != seg.map && !g.qualifies(min))
            {
                let short = groups.pop().unwrap();
                groups.last_mut().unwrap().merge(short);
            }
            if groups
                .last()
                .is_none_or(|g| g.current != seg.map && g.run.map != seg.map && g.qualifies(min))
            {
                groups.push(Group {
                    run: Segment {
                        chain,
                        actor: seg.actor,
                        temporary: seg.temporary,
                        name: seg.name.clone(),
                        start: seg.start,
                        level: seg.level,
                        job: seg.job,
                        map: seg.map,
                        ..Default::default()
                    },
                    ..Default::default()
                });
            }
            let g = groups.last_mut().unwrap();
            g.current = seg.map;
            g.run.absorb(seg);
            g.run.indices.push(i);
            let active = live_until
                .filter(|_| self.active == Some(i))
                .map_or_else(|| seg.duration(), |now| (now - seg.start).max(0.));
            g.credit(seg.map, active);
            g.run.active = g.active;
        }
        if live_until.is_none() && groups.len() > 1 && !groups.last().unwrap().qualifies(min) {
            let short = groups.pop().unwrap();
            groups.last_mut().unwrap().merge(short);
        }
        // A map split assigns the pause to the record before it. Segment
        // timestamps keep the shorter active duration for rates and upload.
        if groups.len() == 1 {
            groups[0].run.chain = None;
        }
        for i in 1..groups.len() {
            groups[i - 1].run.excluded = groups[i - 1]
                .run
                .indices
                .last()
                .and_then(|&n| parts[n].excluded.clone());
            groups[i - 1].run.last = groups[i].run.start;
            groups[i].run.previous = groups[i - 1].run.indices.first().copied();
        }
        groups
    }
    fn finish(
        &mut self,
        parts: &[Segment],
        runs: &mut Vec<Segment>,
        rules: &crate::settings::Settings,
    ) {
        let mut groups = self.groups(parts, rules.min_record_seconds, None);
        if let Some(last) = groups.last_mut() {
            last.run.excluded = Some(Exclusions::capture(rules));
        }
        runs.extend(groups.into_iter().map(|g| g.run));
        *self = Self {
            map: self.map,
            carry: std::mem::take(&mut self.carry),
            name: self.name.take(),
            level: self.level,
            job: self.job,
            ..Default::default()
        };
    }
}
impl Segment {
    // The original segment survives a pause on the same map. Keep the
    // individual intervals for the pause-free timeline, but combine them
    // before rounding buff durations or calculating map drop rates.
    pub(crate) fn map_sections<'a>(
        parts: impl IntoIterator<Item = (&'a Segment, f64)>,
    ) -> Vec<Segment> {
        let mut out = Vec::<Segment>::new();
        for (seg, seconds) in parts {
            if out.last().is_none_or(|v| v.map != seg.map) {
                out.push(Segment {
                    start: seg.start,
                    map: seg.map,
                    level: seg.level,
                    job: seg.job,
                    ..Default::default()
                });
            }
            let row = out.last_mut().unwrap();
            row.active += seconds;
            row.absorb_map(seg);
        }
        out
    }
    fn absorb_map(&mut self, seg: &Self) {
        self.kills_estimated |= seg.kills_estimated;
        self.max_hit = self.max_hit.max(seg.max_hit);
        self.mp_cost = self.mp_cost.max(seg.mp_cost);
        self.seen_kills += seg.seen_kills;
        combine(&mut self.seen_drops, &seg.seen_drops);
        for (&id, &dt) in &seg.buffs {
            *self.buffs.entry(id).or_default() += dt;
        }
        self.buff_totals.extend(&seg.buff_totals);
        self.gear.extend_from_slice(&seg.gear);
        combine(&mut self.loot, &seg.loot);
        combine(&mut self.consumption, &seg.consumption);
        combine(&mut self.mobs, &seg.mobs);
        self.exp = self.exp.saturating_add(seg.exp);
        self.mesos = self.mesos.saturating_add(seg.mesos);
        self.kills += seg.kills;
    }
    pub fn absorb(&mut self, seg: &Self) {
        self.absorb_map(seg);
        self.combat.merge(seg.combat);
        self.team.merge(&seg.team, self.active);
        self.lost = self.lost.saturating_add(seg.lost);
        self.deaths += seg.deaths;
        self.hp_drops += seg.hp_drops;
        self.bridged += seg.bridged;
        for (dst, src) in [
            (&mut self.balance_bridges, &seg.balance_bridges),
            (&mut self.idle_coins, &seg.idle_coins),
            (&mut self.manual_xp, &seg.manual_xp),
        ] {
            dst.extend(src.iter().take(64usize.saturating_sub(dst.len())).copied())
        }
        self.pet_uses += seg.pet_uses;
        combine(&mut self.casts, &seg.casts);
        for (mob, counts) in &seg.distribution {
            combine(self.distribution.entry(*mob).or_default(), counts)
        }
        let offset = self.finds.len();
        let count = seg.finds.len().min(512usize.saturating_sub(offset));
        self.finds.extend_from_slice(&seg.finds[..count]);
        self.find_names.extend(
            seg.find_names
                .range(..count)
                .map(|(i, name)| (i + offset, name.clone())),
        );
        self.find_pieces.extend(
            seg.find_pieces
                .range(..count)
                .map(|(i, &piece)| (i + offset, piece)),
        );
        combine(&mut self.skills, &seg.skills);
        self.indices.extend_from_slice(&seg.indices);
        self.active += seg.active;
        self.last = seg.last;
        self.mesos_spent += seg.mesos_spent;
        self.estimated_changes += seg.estimated_changes;
        self.bag_gaps += seg.bag_gaps;
        self.items += seg.items;
        self.used += seg.used;
    }
}
impl Stats {
    // Tracker.disconnect removes the character before pausing the run.
    // Its current interval has no active buff snapshot. EXP and inventory
    // anchors survive until a confirmed snapshot of the same character.
    pub(crate) fn disconnect(&mut self, st: &crate::business::State, t: f64) -> bool {
        if st.retired(self) {
            return false;
        }
        let Some(l) = st
            .ledger_id()
            .and_then(|owner| self.ledgers.get_mut(&owner))
        else {
            return false;
        };
        if l.offline {
            return false;
        }
        l.offline = true;
        l.gains.clear();
        l.staged.clear();
        if l.active.is_some() {
            l.last = t;
            l.pause(&mut self.segments, t);
            l.disconnect_pause = true;
        }
        true
    }

    pub(crate) fn set_role(&mut self, state: &crate::business::State) {
        let Some(owner) = state.ledger_id() else {
            return;
        };
        let l = self.ledgers.entry(owner).or_default();
        l.offline = false;
        l.name.clone_from(&state.name);
        l.level = (state.level > 0).then_some(state.level);
        l.job = state.job;
    }

    // A snapshot identifies only its own stream. Do not merge an anonymous
    // run into a different, already tracked connection for the same actor.
    pub(crate) fn identify_session(&mut self, temporary: u64, actor: u32, t: f64) {
        let Some(mut stream) = self.ledgers.remove(&temporary) else {
            return;
        };
        if stream.parts.is_empty() {
            return;
        }
        let owner = u64::from(actor);
        if self
            .ledgers
            .get(&owner)
            .is_some_and(|l| !l.parts.is_empty())
        {
            stream.pause(&mut self.segments, t);
            stream.finish(&self.segments, &mut self.runs, &self.rules);
            return;
        }
        for &i in &stream.parts {
            let seg = &mut self.segments[i];
            seg.actor = Some(actor);
            seg.temporary = None;
        }
        self.ledgers.insert(owner, stream);
    }
    pub(crate) fn loss_limit(&mut self, actor: Option<u64>, hp: bool, amount: u32) {
        let Some(i) = actor
            .and_then(|id| self.ledgers.get(&id))
            .and_then(|l| l.parts.last())
        else {
            return;
        };
        let seg = &mut self.segments[*i];
        let target = if hp {
            &mut seg.max_hit
        } else {
            &mut seg.mp_cost
        };
        *target = (*target).max(amount);
    }
    pub(crate) fn bag_gap(&mut self, owner: Option<u64>) {
        self.bag_gaps += 1;
        if let Some(&i) = owner
            .and_then(|id| self.ledgers.get(&id))
            .and_then(|l| l.parts.last())
        {
            self.segments[i].bag_gaps += 1;
        }
    }
    pub(crate) fn owns_segment(&self, actor: Option<u64>, index: usize) -> bool {
        actor
            .and_then(|id| self.ledgers.get(&id))
            .is_some_and(|l| l.parts.binary_search(&index).is_ok())
    }
    pub fn active_index(&self, actor: Option<u64>) -> Option<usize> {
        self.ledgers.get(&actor?)?.active
    }
    pub fn item_eligible(&self, actor: Option<u64>) -> bool {
        actor
            .and_then(|id| self.ledgers.get(&id))
            .is_some_and(|l| !l.manual && (l.active.is_some() || !l.gains.is_empty()))
    }
    pub(crate) fn last_gain(&self, actor: Option<u64>) -> Option<f64> {
        let l = self.ledgers.get(&actor?)?;
        (!l.parts.is_empty()).then_some(l.last)
    }
    pub fn phase(&self, actor: Option<u64>) -> Option<bool> {
        let l = self.ledgers.get(&actor?)?;
        (!l.parts.is_empty()).then_some(l.active.is_some())
    }
    pub fn pause_reason(&self, actor: Option<u64>) -> Option<&'static str> {
        let l = self.ledgers.get(&actor?)?;
        if l.active.is_some() || l.parts.is_empty() {
            return None;
        }
        Some(if l.manual {
            "manual"
        } else if l.disconnect_pause {
            "disconnect"
        } else if l.map_pause {
            "map"
        } else {
            "idle"
        })
    }
    pub fn current_run(&self, t: f64) -> Option<Segment> {
        self.live_runs(t).into_iter().next()
    }
    pub fn live_runs(&self, t: f64) -> Vec<Segment> {
        self.live_records(t).0
    }
    pub(crate) fn live_records(&self, t: f64) -> (Vec<Segment>, Vec<Segment>) {
        let mut runs = Vec::new();
        let mut prior = Vec::new();
        for ledger in self.ledgers.values().filter(|l| !l.parts.is_empty()) {
            let end = t.min(ledger.last + f64::from(self.rules.idle_seconds));
            let mut groups =
                ledger.groups(&self.segments, self.rules.min_record_seconds, Some(end));
            if let Some(mut current) = groups.pop() {
                current.run.name = ledger.name.clone();
                current.run.level = ledger.level;
                current.run.job = ledger.job;
                runs.push(current.run);
                prior.extend(groups.into_iter().map(|g| g.run));
            }
        }
        // Legacy UI follows the first run. An anonymous stream cannot
        // replace a known character, even when it has a newer gain.
        let rank = |r: &Segment| {
            (
                r.actor.is_none() && r.name.is_none(),
                self.phase(r.ledger_id()) != Some(true),
            )
        };
        runs.sort_by(|a, b| {
            rank(a)
                .cmp(&rank(b))
                .then_with(|| b.start.total_cmp(&a.start))
        });
        (runs, prior)
    }
    pub fn tick(&mut self, t: f64) {
        for l in self.ledgers.values_mut() {
            if t - l.last > f64::from(self.rules.idle_seconds) {
                l.pause(&mut self.segments, l.last + 10.)
            }
            if l.paused_at
                .is_some_and(|at| t - at > f64::from(self.rules.end_after_seconds))
            {
                l.finish(&self.segments, &mut self.runs, &self.rules)
            }
        }
    }
    pub fn reading(&mut self, actor: Option<u64>, t: f64, level: u8, value: u64, new: bool) {
        let Some(actor) = actor else { return };
        let Some(l) = self.ledgers.get_mut(&actor) else {
            return;
        };
        let Some((at, old, previous)) = l.xp.replace((t, level, value)) else {
            return;
        };
        let Some(&n) = l.parts.last() else { return };
        if !new || old == 0 || level < old || !(0.0..=3600.).contains(&(t - at)) {
            return;
        }
        let mut total = value;
        for i in old..level {
            let Some(limit) = crate::profile::EXP.get(i as usize - 1) else {
                return;
            };
            total = total.saturating_add(*limit);
        }
        let Some(gap) = total.checked_sub(previous).filter(|x| *x > 0) else {
            return;
        };
        let part = &mut self.segments[n];
        if l.manual {
            if part.manual_xp.len() < 64 {
                part.manual_xp.push(gap);
            }
            // Python bridge_exp compares snapshots across session changes
            // even on a manual pause. Reproduce this ONLY for read-only
            // historical comparisons, never in live earnings or new replays.
            if !self.saved_clock {
                return;
            }
        }
        part.exp = part.exp.saturating_add(gap);
        part.bridged = part.bridged.saturating_add(gap);
        if !self.totals_only || self.history_charts {
            // Tracker.bridge_exp timestamps the new reading, even while
            // disconnected. The clock removes the pause for chart time;
            // five-minute EXP and party rates still need its wall time.
            part.track.push(t, Event::Gain(gap));
            if self.history_charts {
                part.track.replay_bridges.push((t, gap));
            }
        }
        if !self.totals_only {
            part.team.push(t, Event::Gain(gap));
        }
        self.exp = self.exp.saturating_add(gap);
        self.exp_bridged = self.exp_bridged.saturating_add(gap);
    }

    // An existing snapshot remains known while the inventory stream is
    // intact. Do not rebuild the totals on each unchanged server message.
    pub(crate) fn confirm_inventory(&mut self, st: &crate::business::State, t: f64) {
        let (Some(owner), Some((_, map)), Some(bag)) =
            (st.ledger_id(), st.location, st.bag.as_ref())
        else {
            return;
        };
        let Some(l) = self.ledgers.get_mut(&owner) else {
            return;
        };
        if l.manual || l.map != Some(map) || l.active.is_none() && l.map_pause {
            return;
        }
        if let Some(a) = l.anchor.as_mut().filter(|a| a.map == map) {
            a.at = t;
        } else if l.active.is_some() {
            // The first gains can activate the run long after map entry.
            l.anchor = Some(Anchor {
                at: t,
                map,
                balance: st.balance,
                bags: bag.totals(),
            });
        }
    }

    // Only bridge ordinary bag totals after a fresh full snapshot on the
    // same map. Do not infer pets, gear, or any transfer across manual pauses.
    pub fn inventory_anchor(
        &mut self,
        actor: Option<u64>,
        t: f64,
        location: Option<(u8, u32)>,
        balance: Option<u64>,
        bag: Option<&crate::inventory::Bag>,
        snapshot: bool,
    ) {
        let (Some(actor), Some((_, map))) = (actor, location) else {
            return;
        };
        let Some(l) = self.ledgers.get_mut(&actor) else {
            return;
        };
        if l.manual
            || l.map != Some(map)
            || l.parts
                .last()
                .is_none_or(|&i| self.segments[i].map.is_some_and(|m| m != map))
        {
            l.anchor = None;
            return;
        }
        let Some(bag) = bag else {
            if let (Some(a), Some(value)) = (l.anchor.as_mut(), balance) {
                a.balance = Some(value);
            }
            return;
        };
        let fresh = Anchor {
            at: t,
            map,
            balance,
            bags: bag.totals(),
        };
        let old = if snapshot {
            l.anchor.replace(fresh.clone())
        } else {
            l.anchor = Some(fresh);
            return;
        };
        let Some(old) = old else { return };
        let Some(&idx) = l.parts.last() else { return };
        if old.map != map || !(0.0..=3600.).contains(&(t - old.at)) {
            return;
        }
        let mut changes = vec![];
        for (&id, &after) in &fresh.bags {
            let before = old.bags.get(&id).copied().unwrap_or_default();
            if after > before {
                changes.push(Event::Item(id, after - before))
            }
        }
        for (&id, &before) in &old.bags {
            let after = fresh.bags.get(&id).copied().unwrap_or_default();
            if before > after && id / 1000000 == 2 && !matches!(id / 10000, 207 | 233) {
                changes.push(Event::Used(id, before - after, false))
            }
        }
        if let (Some(a), Some(b)) = (old.balance, balance) {
            if b > a {
                let amounts = &mut self.segments[idx].balance_bridges;
                if amounts.len() < 64 {
                    amounts.push(b - a);
                }
                changes.push(Event::Money(b - a))
            }
            if a > b && self.rules.count_mesos_spent {
                changes.push(Event::Spent(a - b))
            }
        }
        for event in changes {
            // Tracker.record_blind attributes the discovery to now, without
            // extending the previous segment across a disconnected interval.
            self.record(idx, t, event);
            self.segments[idx].estimated_changes += 1;
            self.estimated_changes += 1;
        }
    }
    pub fn update_balance(&mut self, actor: Option<u64>, money: Option<u64>) {
        if let Some(anchor) = actor
            .and_then(|id| self.ledgers.get_mut(&id))
            .and_then(|l| l.anchor.as_mut())
        {
            // A stat update during a bag gap prevents double-counting
            // money but does not extend the original 3600-second limit.
            anchor.balance = money;
        }
    }
    // A fresh connection adopted into an active ReplayTracker run gets
    // a map pause before inventory(). An idle pause preserves the anchor.
    pub fn saved_reconnect(&mut self, actor: u32) {
        if self.saved_clock {
            if let Some(l) = self
                .ledgers
                .get_mut(&u64::from(actor))
                .filter(|l| l.active.is_some())
            {
                l.anchor = None;
            }
        }
    }
    pub fn end_saved(&mut self, actor: u32, start: f64, end: f64) {
        if let Some(l) = self.ledgers.get_mut(&u64::from(actor)) {
            if l.parts
                .iter()
                .any(|i| (self.segments[*i].start - start).abs() <= 5.)
            {
                // ReplayTracker.end closes the Run; recent combat staged on
                // the character while paused survives the saved boundary.
                // In a map split the attack can precede the first XP gain.
                let mut pending = std::mem::take(&mut l.staged);
                pending.retain(|(at, e)| {
                    (0.0..=2.).contains(&(end - at))
                        && matches!(e, Event::Action(..) | Event::Kill(_))
                });
                l.end(&mut self.segments, &mut self.runs, end, &self.rules);
                l.staged = pending;
            }
        }
    }
    pub fn control(&mut self, action: &str, t: f64) {
        for (&actor, l) in &mut self.ledgers {
            if l.parts.is_empty() {
                continue;
            }
            match action {
                "end" => {
                    let end = if l.offline {
                        l.paused_at.unwrap_or(t)
                    } else {
                        t
                    };
                    l.end(&mut self.segments, &mut self.runs, end, &self.rules)
                }
                _ if l.offline => continue,
                "toggle" | "pause" if l.active.is_some() => {
                    l.pause(&mut self.segments, t);
                    l.manual = true;
                    l.anchor = None;
                }
                "toggle" | "resume" if l.active.is_none() => {
                    l.manual = false;
                    l.paused_at = None;
                    l.last = t;
                    let n = self.segments.len();
                    self.segments.push(Segment {
                        last: t,
                        ..l.segment(actor, t)
                    });
                    l.parts.push(n);
                    l.active = Some(n);
                }
                _ => {}
            }
        }
    }

    pub fn account(&mut self, actor: Option<u64>, t: f64, event: Event) {
        let Some(actor) = actor else { return };
        if !self.rules.enabled || matches!(event, Event::Spent(_)) && !self.rules.count_mesos_spent
        {
            return;
        }
        let l = self.ledgers.entry(actor).or_default();
        if !self.saved_clock && t - l.last > f64::from(self.rules.idle_seconds) {
            l.pause(&mut self.segments, l.last + 10.);
        }
        if !self.saved_clock
            && l.paused_at
                .is_some_and(|at| t - at > f64::from(self.rules.end_after_seconds))
        {
            l.finish(&self.segments, &mut self.runs, &self.rules)
        }
        if let Event::Map(map, new_session) = event {
            if l.map != Some(map) {
                l.anchor = None
            }
            if new_session || l.map != Some(map) {
                l.pause(&mut self.segments, t);
                l.map_pause = true;
            }
            l.staged.clear();
            l.gains.clear();
            l.map = Some(map);
            return;
        }
        if l.manual {
            return;
        }
        if let Some(n) = l.active {
            if let Event::Gear(piece) = event {
                // Tracker.record_loot: the newest still-unmatched ground
                // sighting within this run gets the confirmed equipment roll.
                for &index in l.parts.iter().rev() {
                    let seg = &mut self.segments[index];
                    let matched = seg.finds.iter().enumerate().rev().find(|(i, (at, id, _))| {
                        piece.id == *id
                            && (0.0..=180.).contains(&(t - at))
                            && !seg.find_pieces.contains_key(i)
                    });
                    if let Some((i, _)) = matched {
                        seg.find_pieces.insert(i, piece);
                        break;
                    }
                }
            }
            if matches!(event, Event::Gain(_)) {
                l.carry.credit(&mut self.segments[n], l.last, t);
                l.last = t;
            }
            self.apply(n, t, event);
            return;
        }
        if matches!(event, Event::Loss(_)) || matches!(event,Event::Action(_,m) if m.hp_lost>0) {
            return;
        }
        // Match Tracker.gain: a town reward must not arm or resume a run.
        // The active-run path above still accounts gains already in progress.
        if matches!(event, Event::Gain(_)) && l.map.is_some_and(|id| self.towns.contains(&id)) {
            return;
        }
        // Legacy replay checked inactivity on five-second ticks. Record the
        // ambiguous boundary separately, without reviving an idle session.
        if let Event::Money(v) = event {
            let late = t - l.last - f64::from(self.rules.idle_seconds);
            if !l.map_pause
                && l.gains.is_empty()
                && l.paused_at.is_some()
                && late > 0.
                && late <= 5.
            {
                if let Some(&n) = l.parts.last() {
                    let coins = &mut self.segments[n].idle_coins;
                    if coins.len() < 64 {
                        coins.push(v);
                    }
                }
            }
        }
        l.gains
            .retain(|at| t - at <= f64::from(self.rules.start_window));
        if matches!(event, Event::Gain(_)) {
            l.gains.push_back(t)
        }
        if !l.gains.is_empty() || matches!(event, Event::Kill(_) | Event::Action(..)) {
            while l
                .staged
                .front()
                .is_some_and(|v| t - v.0 > f64::from(self.rules.start_window))
                || l.staged.len() >= 4096
            {
                l.staged.pop_front();
            }
            // Tracker.observe_client stages combat damage for the start
            // window, not the separate skill/cast counters. Those only
            // start with the first action observed while already active.
            let staged = match event {
                Event::Action(_, m) if m.casts > 0 => return,
                Event::Action(id, mut m) => {
                    m.attacks = 0;
                    Event::Action(id, m)
                }
                other => other,
            };
            l.staged.push_back((t, staged))
        }
        if l.gains.len() >= self.rules.start_events {
            let start = l.gains[0];
            if let Some(&index) = l.parts.last() {
                let previous = &mut self.segments[index];
                if previous.map != l.map {
                    previous.excluded = Some(Exclusions::capture(&self.rules));
                }
            }
            let n = self.segments.len();
            self.segments.push(l.segment(actor, start));
            l.carry.credit(&mut self.segments[n], start, t);
            l.parts.push(n);
            l.paused_at = None;
            l.active = Some(n);
            l.last = t;
            l.gains.clear();
            for (when, e) in std::mem::take(&mut l.staged) {
                if when >= start - 2. && (when >= start || !matches!(e, Event::Gain(_))) {
                    self.apply(n, when, e)
                }
            }
        }
    }
    fn apply(&mut self, n: usize, when: f64, e: Event) {
        self.segments[n].last = when;
        self.record(n, when, e);
    }
    fn record(&mut self, n: usize, when: f64, e: Event) {
        let seg = &mut self.segments[n];
        if !self.totals_only || self.history_charts {
            seg.track.push(when, e);
        }
        if !self.totals_only {
            seg.team.record(when, e, (when - seg.start).max(0.));
        }
        match e {
            Event::Loss(n) => {
                seg.lost = seg.lost.saturating_add(n);
                seg.deaths += 1;
            }
            Event::Map(..) => {}
            Event::Gain(g) => {
                self.exp = self.exp.saturating_add(g);
                seg.exp = seg.exp.saturating_add(g);
                // Tracker.kills_by_exp: no actor to match a server death
                // message yet. Count one estimate per actual XP update.
                if seg.temporary.is_some() {
                    self.kills += 1;
                    seg.kills += 1;
                    seg.kills_estimated = true;
                }
            }
            Event::Spent(m) => {
                seg.mesos_spent += m;
                self.mesos_spent += m;
            }
            Event::Money(m) => {
                self.mesos = self.mesos.saturating_add(m);
                seg.mesos = seg.mesos.saturating_add(m);
            }
            Event::Gear(piece) => {
                if seg.gear.iter().filter(|x| x.id == piece.id).count()
                    < seg.loot.get(&piece.id).copied().unwrap_or(0) as usize
                {
                    if let Some(entry) = seg
                        .track
                        .equipment
                        .last_mut()
                        .filter(|r| r.0 == when && r.1 == piece.id && r.2.is_none())
                    {
                        entry.2 = Some(seg.gear.len());
                    }
                    seg.gear.push(piece);
                    self.matched_gear += 1;
                }
            }
            Event::Item(id, m) => {
                *seg.loot.entry(id).or_default() += m;
                self.items += m;
                seg.items += m;
                *self.loot.entry(id).or_default() += m;
                if id / 1_000_000 == 1 {
                    self.equipment += m
                }
            }
            Event::Used(id, m, pet) => {
                *seg.consumption.entry(id).or_default() += m;
                self.used += m;
                seg.used += m;
                *self.consumption.entry(id).or_default() += m;
                if pet {
                    seg.pet_uses += m;
                    self.pet_used += m
                }
            }
            Event::Action(skill, meter) => {
                seg.combat.merge(meter);
                self.combat.merge(meter);
                if meter.hp_lost > 0 {
                    seg.hp_drops += 1;
                }
                if meter.casts > 0 {
                    *seg.casts.entry(skill).or_default() += meter.casts;
                }
                if meter.attacks > 0 {
                    *seg.skills.entry(skill).or_default() += 1;
                }
            }
            Event::Kill(mob) => {
                if mob > 0 {
                    *seg.mobs.entry(mob).or_default() += 1;
                }
                self.kills += 1;
                seg.kills += 1
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{Event::*, Stats};
    #[test]
    fn town_rewards_never_arm_but_unknown_maps_still_do() {
        let book: crate::prices::Book = serde_json::from_value(serde_json::json!({
            "items": {}, "maps": {"5":{"is_town":true},"7":{"is_town":false}}
        }))
        .unwrap();
        let mut s = Stats {
            towns: book.towns(),
            ..Default::default()
        };
        for (map, t) in [(5, 1.), (6, 5.), (5, 10.)] {
            s.account(Some(1), t, Map(map, false));
            for n in 1..=3 {
                s.account(Some(1), t + f64::from(n), Gain(map as u64));
            }
        }
        s.control("end", 14.);
        assert_eq!((s.runs.len(), s.exp, s.runs[0].map), (1, 18, Some(6)));
    }
    #[test]
    fn same_map_new_session_requires_rearming() {
        let mut s = Stats::default();
        for (t, e) in [
            (0., Map(1, true)),
            (1., Gain(2)),
            (2., Gain(3)),
            (3., Gain(4)),
            (4., Map(1, true)),
            (5., Gain(100)),
            (6., Money(50)),
            (7., Map(1, true)),
            (8., Gain(1)),
            (9., Gain(1)),
            (10., Gain(1)),
        ] {
            s.account(Some(1), t, e)
        }
        s.control("end", 11.);
        assert_eq!((s.runs.len(), s.exp, s.mesos), (1, 12, 0));
    }
    #[test]
    fn excursions_merge_back_before_next_map() {
        let mut s = Stats::default();
        for (map, t) in [(1, 0.), (2, 70.), (3, 101.), (4, 140.)] {
            s.account(Some(1), t, Map(map, false));
            s.account(Some(1), t, Kill(0));
            for n in 0..3 {
                s.account(Some(1), t + n as f64, Gain(map.into()))
            }
        }
        s.control("end", 220.);
        assert_eq!(s.runs[0].chain, Some(0));
        assert_eq!(s.runs[1].chain, s.runs[0].chain);
        assert_eq!(
            s.runs.iter().map(|g| (g.map, g.exp)).collect::<Vec<_>>(),
            [(Some(1), 18), (Some(4), 12)]
        );
    }
}

#[test]
fn reconnect_only_once() {
    let mut s = Stats::default();
    let actor = Some(7);
    for i in 0..3 {
        s.account(actor, i as f64, Event::Gain(5))
    }
    s.reading(actor, 2., 7, 300, false);
    s.reading(actor, 12., 7, 320, true);
    s.reading(actor, 13., 7, 320, true);
    s.reading(actor, 4000., 7, 400, true);
    assert_eq!((s.exp, s.exp_bridged), (35, 20))
}

#[test]
fn reconnect_accounts_once_and_never_across_maps() {
    let mut s = Stats::default();
    let a = Some(1);
    let b = crate::inventory::Bag::default();
    s.account(a, 0., Event::Map(1, true));
    for i in 1..4 {
        s.account(a, i as f64, Event::Gain(1))
    }
    let update = |s: &mut Stats, t, value| {
        s.inventory_anchor(a, t, Some((1, 1)), Some(value), Some(&b), true)
    };
    update(&mut s, 4., 10);
    update(&mut s, 5., 12);
    update(&mut s, 6., 12);
    update(&mut s, 7., 8);
    assert_eq!((s.mesos, s.mesos_spent, s.estimated_changes), (2, 4, 2));
    s.control("pause", 8.);
    assert_eq!(s.pause_reason(a), Some("manual"));
    update(&mut s, 9., 19);
    s.control("resume", 10.);
    assert_eq!(s.pause_reason(a), None);
    update(&mut s, 11., 30);
    update(&mut s, 3700., 60);
    s.account(a, 3701., Event::Map(2, true));
    s.inventory_anchor(a, 3701., Some((1, 2)), Some(88), Some(&b), true);
    assert_eq!((s.mesos, s.mesos_spent), (2, 4))
}

#[test]
fn custom_start_idle_and_spend() {
    let mut s = Stats::default();
    let rules = std::sync::Arc::make_mut(&mut s.rules);
    rules.start_events = 2;
    rules.idle_seconds = 20;
    rules.start_window = 5;
    rules.count_mesos_spent = false;
    for t in [0., 7., 8.] {
        s.account(Some(7), t, Event::Gain(1))
    }
    s.account(Some(7), 9., Event::Spent(55));
    s.account(Some(7), 29., Event::Gain(1));
    assert_eq!((s.exp, s.mesos_spent), (2, 0));
    assert_eq!(s.segments[0].last, 18.);
}

#[test]
fn legacy_anchor_only_survives_same_map_when_already_idle() {
    for (legacy, idle, same, expect) in [
        (true, false, true, false),
        (true, true, true, true),
        (true, true, false, false),
        (false, false, true, true),
    ] {
        let mut s = Stats {
            saved_clock: legacy,
            ..Default::default()
        };
        let a = Some(1);
        s.account(a, 0., Event::Map(1, true));
        for t in 1..=3 {
            s.account(a, f64::from(t), Event::Gain(1))
        }
        s.ledgers.get_mut(&1).unwrap().anchor = Some(Anchor {
            at: 3.,
            map: 1,
            balance: Some(55),
            bags: Default::default(),
        });
        let t = if idle { 100. } else { 40. };
        s.tick(t);
        s.saved_reconnect(1);
        s.account(a, t, Event::Map(if same { 1 } else { 2 }, true));
        assert_eq!(s.ledgers[&1].anchor.is_some(), expect)
    }
}
#[test]
fn legacy_repair_reproduces_snapshot_and_tick_rules() {
    let mut s = Stats {
        saved_clock: true,
        ..Default::default()
    };
    let a = Some(1);
    for t in 1..=3 {
        s.account(a, f64::from(t), Event::Gain(1))
    }
    s.reading(a, 3., 10, 10, false);
    s.control("pause", 4.);
    s.reading(a, 10., 10, 485, true);
    s.control("resume", 12.);
    s.account(a, 13., Event::Gain(1));
    let deadline = 13. + f64::from(s.rules.idle_seconds);
    s.tick(deadline);
    s.account(a, deadline + 2.84, Event::Money(23));
    s.tick(deadline + 5.);
    s.account(a, deadline + 6., Event::Money(42));
    s.control("end", deadline + 20.);
    assert_eq!(s.runs[0].manual_xp, [475]);
    assert_eq!(
        (s.runs[0].exp, s.runs[0].bridged, s.runs[0].mesos),
        (479, 475, 23)
    );
}
#[test]
fn pause_evidence_is_not_income() {
    let mut s = Stats::default();
    let a = Some(1);
    for t in 1..=3 {
        s.account(a, f64::from(t), Event::Gain(1))
    }
    s.reading(a, 3., 10, 10, false);
    s.control("pause", 4.);
    s.reading(a, 10., 10, 485, true);
    assert_eq!(s.segments[0].manual_xp, [475]);
    assert_eq!(s.exp, 3);
    s.control("resume", 12.);
    s.account(a, 13., Event::Gain(1));
    let deadline = 13. + f64::from(s.rules.idle_seconds);
    s.account(a, deadline + 2.84, Event::Money(23));
    s.account(a, deadline + 6., Event::Money(42));
    s.control("end", deadline + 20.);
    assert_eq!(s.runs[0].idle_coins, [23]);
    assert_eq!(s.runs[0].manual_xp, [475]);
    assert_eq!((s.runs[0].exp, s.runs[0].mesos), (4, 0));
}

#[test]
fn pending_map_records_use_the_same_chain_links_and_absorb_short_excursions() {
    use Event::*;
    let mut s = Stats::default();
    let visit = |s: &mut Stats, map: u32, t: f64| {
        s.account(Some(7), t, Map(map, false));
        s.account(Some(7), t, Kill(0));
        for n in 0..3 {
            s.account(Some(7), t + f64::from(n), Gain(map.into()));
        }
    };
    visit(&mut s, 1, 10.);
    visit(&mut s, 2, 80.);
    let (current, prior) = s.live_records(90.);
    assert_eq!((current.len(), prior.len()), (1, 1));
    assert_eq!(
        (current[0].exp, current[0].map, current[0].active),
        (6, Some(2), 10.)
    );
    assert_eq!(
        (prior[0].exp, prior[0].map, prior[0].last),
        (3, Some(1), 80.)
    );
    let show = |s: &Stats, r: &Segment| {
        crate::details::row(r, s, &Default::default(), "ended", None, r.last)
    };
    let first = show(&s, &prior[0]);
    let next = show(&s, &current[0]);
    assert_eq!(first["id"], next["chain"]);
    assert_eq!(first["id"], next["previous_id"]);
    assert_eq!(next["chain_started"], 10.);
    assert!(s.runs.is_empty());
    visit(&mut s, 1, 100.);
    let (current, prior) = s.live_records(105.);
    assert!(prior.is_empty());
    assert_eq!(current[0].exp, 12);
    assert!(current[0].chain.is_none());
    visit(&mut s, 3, 110.);
    s.control("end", 180.);
    assert_eq!(s.runs.len(), 2);
    let saved = serde_json::to_vec(&s.runs).unwrap();
    let restored: Vec<Segment> = serde_json::from_slice(&saved).unwrap();
    assert_eq!(
        show(&s, &restored[1])["previous_id"],
        show(&s, &restored[0])["id"]
    );
}

#[test]
fn same_map_pauses_are_combined_before_buff_rounding() {
    let mut a = Segment {
        map: Some(1),
        level: Some(14),
        start: 2.,
        ..Default::default()
    };
    a.buffs.insert(1000, 0.6);
    let mut next = a.clone();
    next.start = 80.;
    next.level = Some(15);
    let mut away = next.clone();
    away.map = Some(2);
    let parts = Segment::map_sections([(&a, 30.), (&next, 35.), (&away, 5.), (&a, 4.)]);
    assert_eq!(parts.len(), 3);
    assert_eq!(
        (parts[0].level, parts[0].active, parts[0].buffs[&1000]),
        (Some(14), 65., 1.2)
    );
    assert_eq!(parts[2].active, 4.);
}

#[test]
fn late_recovery_uses_wall_time_for_current_rates_without_extending_a_pause() {
    let mut s = Stats::default();
    let id = Some(7);
    s.account(id, 0., Event::Map(1, true));
    for n in 1..=3 {
        s.account(id, f64::from(n), Event::Gain(10));
    }
    s.reading(id, 3., 7, 300, false);
    let empty = crate::inventory::Bag::default();
    s.inventory_anchor(id, 3., Some((1, 1)), Some(100), Some(&empty), false);
    s.tick(100.);
    assert_eq!(s.segments[0].last, 13.);
    s.reading(id, 500., 7, 320, true);
    s.inventory_anchor(id, 500., Some((1, 1)), Some(145), Some(&empty), true);
    assert_eq!(s.segments[0].last, 13.);
    s.control("resume", 505.);
    s.account(id, 506., Event::Gain(1));
    let run = s.current_run(560.).unwrap();
    assert_eq!((run.active, run.exp, run.mesos), (67., 51, 45));
    let view = crate::details::row(&run, &s, &Default::default(), "active", None, 560.);
    assert_eq!(view["exp_per_hour_5m"], 21. * 3600. / 67.);
}
