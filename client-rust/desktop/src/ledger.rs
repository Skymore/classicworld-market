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
#[derive(Clone)]
struct Anchor {
    at: f64,
    map: u32,
    balance: Option<u64>,
    bags: BTreeMap<u32, u64>,
}
#[derive(Clone, Default)]
pub struct Ledger {
    xp: Option<(f64, u8, u64)>,
    anchor: Option<Anchor>,
    map: Option<u32>,
    active: Option<usize>,
    last: f64,
    paused_at: Option<f64>,
    manual: bool,
    map_pause: bool,
    parts: Vec<usize>,
    staged: VecDeque<(f64, Event)>,
    gains: VecDeque<f64>,
}
#[derive(Clone, Default, Serialize, serde::Deserialize, Debug)]
#[serde(default)]
pub struct Segment {
    #[serde(skip)]
    pub actor: Option<u32>,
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
    pub skills: BTreeMap<u32, u64>,
    pub active: f64,
    pub track: crate::timeline::Track,
    pub lost: u64,
    pub deaths: u64,
    pub hp_drops: u64,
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
    #[serde(skip)]
    pub chain: Option<usize>,
    pub map: Option<u32>,
    pub start: f64,
    pub level: Option<u8>,
    pub job: Option<u16>,
    pub last: f64,
    pub exp: u64,
    pub mesos: u64,
    pub mesos_spent: u64,
    pub estimated_changes: u64,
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
    durations: std::collections::BTreeMap<Option<u32>, f64>,
}
impl Group {
    fn qualifies(&self, min: u32) -> bool {
        self.active >= f64::from(min) && self.run.kills > 0
    }
    fn credit(&mut self, map: Option<u32>, dt: f64) {
        self.active += dt;
        *self.durations.entry(map).or_default() += dt;
        if self.durations[&map]
            > self
                .durations
                .get(&self.run.map)
                .copied()
                .unwrap_or_default()
        {
            self.run.map = map;
        }
    }
    fn merge(&mut self, other: Self) {
        self.run.absorb(&other.run);
        self.current = other.current;
        for (map, d) in other.durations {
            self.credit(map, d)
        }
    }
}
impl Ledger {
    fn pause(&mut self, parts: &mut [Segment], t: f64) {
        if let Some(i) = self.active.take() {
            parts[i].last = t;
            self.paused_at = Some(t);
            self.map_pause = false;
        }
    }
    fn finish(&mut self, parts: &[Segment], runs: &mut Vec<Segment>, min: u32) {
        // An unqualified excursion belongs to the preceding record. At
        // the beginning of a chain it stays with the first qualifying map.
        let mut groups: Vec<Group> = Vec::new();
        let chain = self.parts.first().copied();
        for i in self.parts.drain(..) {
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
            g.run.active += seg.duration();
            g.credit(seg.map, seg.duration());
        }
        if groups.len() > 1 && !groups.last().unwrap().qualifies(min) {
            let short = groups.pop().unwrap();
            groups.last_mut().unwrap().merge(short);
        }
        runs.extend(groups.into_iter().map(|g| g.run));
        *self = Self {
            map: self.map,
            ..Default::default()
        };
    }
}
impl Segment {
    pub fn absorb(&mut self, seg: &Self) {
        self.combat.merge(seg.combat);
        self.team.merge(&seg.team);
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
        self.gear.extend_from_slice(&seg.gear);
        combine(&mut self.loot, &seg.loot);
        combine(&mut self.consumption, &seg.consumption);
        combine(&mut self.mobs, &seg.mobs);
        for (mob, counts) in &seg.distribution {
            combine(self.distribution.entry(*mob).or_default(), counts)
        }
        self.finds.extend(
            seg.finds
                .iter()
                .take(512usize.saturating_sub(self.finds.len()))
                .copied(),
        );
        combine(&mut self.skills, &seg.skills);
        self.indices.extend_from_slice(&seg.indices);
        self.active += seg.active;
        self.last = seg.last;
        self.exp = self.exp.saturating_add(seg.exp);
        self.mesos = self.mesos.saturating_add(seg.mesos);
        self.mesos_spent += seg.mesos_spent;
        self.estimated_changes += seg.estimated_changes;
        self.kills += seg.kills;
        self.items += seg.items;
        self.used += seg.used;
    }
}
impl Stats {
    pub fn active_index(&self, actor: Option<u32>) -> Option<usize> {
        self.ledgers.get(&actor?)?.active
    }
    pub fn phase(&self, actor: Option<u32>) -> Option<bool> {
        let l = self.ledgers.get(&actor?)?;
        (!l.parts.is_empty()).then_some(l.active.is_some())
    }
    pub fn pause_reason(&self, actor: Option<u32>) -> Option<&'static str> {
        let l = self.ledgers.get(&actor?)?;
        if l.active.is_some() || l.parts.is_empty() {
            return None;
        }
        Some(if l.manual {
            "manual"
        } else if l.map_pause {
            "map"
        } else {
            "idle"
        })
    }
    pub fn current_run(&self, t: f64) -> Option<Segment> {
        let l = self
            .ledgers
            .values()
            .filter(|l| !l.parts.is_empty())
            .max_by(|a, b| a.last.total_cmp(&b.last))?;
        self.assemble(l, t)
    }
    pub fn live_runs(&self, t: f64) -> Vec<Segment> {
        let mut runs = self
            .ledgers
            .values()
            .filter(|l| !l.parts.is_empty())
            .filter_map(|l| self.assemble(l, t))
            .collect::<Vec<_>>();
        runs.sort_by(|a, b| b.last.total_cmp(&a.last));
        runs
    }
    fn assemble(&self, l: &Ledger, t: f64) -> Option<Segment> {
        let mut run = Segment {
            level: self.level,
            job: self.job,
            ..Default::default()
        };
        for &i in &l.parts {
            let seg = &self.segments[i];
            if run.actor.is_none() {
                run.actor = seg.actor;
                run.start = seg.start;
            }
            run.map = seg.map;
            run.indices.push(i);
            run.absorb(seg);
            run.active += if l.active == Some(i) {
                (t.min(l.last + f64::from(self.rules.idle_seconds)) - seg.start).max(0.)
            } else {
                seg.duration()
            };
        }
        Some(run)
    }
    pub fn tick(&mut self, t: f64) {
        for l in self.ledgers.values_mut() {
            if t - l.last > f64::from(self.rules.idle_seconds) {
                l.pause(&mut self.segments, l.last + 10.)
            }
            if l.paused_at
                .is_some_and(|at| t - at > f64::from(self.rules.end_after_seconds))
            {
                l.finish(
                    &self.segments,
                    &mut self.runs,
                    self.rules.min_record_seconds,
                )
            }
        }
    }
    pub fn reading(&mut self, actor: Option<u32>, t: f64, level: u8, value: u64, new: bool) {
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
        if !self.totals_only {
            part.track.push(part.last, Event::Gain(gap));
            part.team.push(part.last, Event::Gain(gap));
        }
        self.exp = self.exp.saturating_add(gap);
        self.exp_bridged = self.exp_bridged.saturating_add(gap);
    }

    // Only bridge ordinary bag totals after a fresh full snapshot on the
    // same map. Do not infer pets, gear, or any transfer across manual pauses.
    pub fn inventory_anchor(
        &mut self,
        actor: Option<u32>,
        t: f64,
        location: Option<(u8, u32)>,
        balance: Option<u64>,
        bag: Option<&crate::inventory::Bag>,
        reconnect: bool,
    ) {
        let (Some(actor), Some((_, map))) = (actor, location) else {
            return;
        };
        let Some(l) = self.ledgers.get_mut(&actor) else {
            return;
        };
        if l.manual || l.map != Some(map) {
            l.anchor = None;
            return;
        }
        let Some(bag) = bag else {
            if let Some(a) = l.anchor.as_mut() {
                a.balance = balance
            }
            return;
        };
        let fresh = Anchor {
            at: t,
            map,
            balance,
            bags: bag.totals(),
        };
        let old = if reconnect {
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
        let end = self.segments[idx].last;
        for event in changes {
            self.apply(idx, end, event);
            self.segments[idx].estimated_changes += 1;
            self.estimated_changes += 1;
        }
    }
    pub fn update_balance(&mut self, actor: Option<u32>, t: f64, money: Option<u64>) {
        if let Some(anchor) = actor
            .and_then(|id| self.ledgers.get_mut(&id))
            .and_then(|l| l.anchor.as_mut())
        {
            anchor.balance = money;
            anchor.at = t;
        }
    }
    // A fresh connection adopted into an active ReplayTracker run gets
    // a map pause before inventory(). An idle pause preserves the anchor.
    pub fn saved_reconnect(&mut self, actor: u32) {
        if self.saved_clock {
            if let Some(l) = self.ledgers.get_mut(&actor).filter(|l| l.active.is_some()) {
                l.anchor = None;
            }
        }
    }
    pub fn end_saved(&mut self, actor: u32, start: f64, end: f64) {
        if let Some(l) = self.ledgers.get_mut(&actor) {
            if l.parts
                .iter()
                .any(|i| (self.segments[*i].start - start).abs() <= 5.)
            {
                l.pause(&mut self.segments, end);
                l.finish(
                    &self.segments,
                    &mut self.runs,
                    self.rules.min_record_seconds,
                )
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
                    l.pause(&mut self.segments, t);
                    l.finish(
                        &self.segments,
                        &mut self.runs,
                        self.rules.min_record_seconds,
                    )
                }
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
                        actor: Some(actor),
                        map: l.map,
                        start: t,
                        level: self.level,
                        job: self.job,
                        last: t,
                        ..Default::default()
                    });
                    l.parts.push(n);
                    l.active = Some(n);
                }
                _ => {}
            }
        }
    }

    pub fn account(&mut self, actor: Option<u32>, t: f64, event: Event) {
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
            l.finish(
                &self.segments,
                &mut self.runs,
                self.rules.min_record_seconds,
            )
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
            if matches!(event, Event::Gain(_)) {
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
            l.staged.push_back((t, event))
        }
        if l.gains.len() >= self.rules.start_events {
            let start = l.gains[0];
            let n = self.segments.len();
            self.segments.push(Segment {
                actor: Some(actor),
                start,
                level: self.level,
                job: self.job,
                map: l.map,
                ..Default::default()
            });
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
        let seg = &mut self.segments[n];
        seg.last = when;
        if !self.totals_only {
            seg.track.push(when, e);
            seg.team.push(when, e);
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
