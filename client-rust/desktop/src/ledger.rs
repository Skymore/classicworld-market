use crate::combat::{combine, Meter};
use std::collections::BTreeMap;
// Verified default rules. Staged gains are discarded if a run never starts.
use crate::business::Stats;
use serde::Serialize;
use std::collections::VecDeque;
#[derive(Clone, Copy)]
pub enum Event {
    Gain(u64),
    Money(u64),
    Item(u32, u64),
    Used(u32, u64, bool),
    Kill(u32),
    Action(u32, Meter),
    Map(u32, bool),
}
#[derive(Clone, Default)]
pub struct Ledger {
    xp: Option<(f64, u8, u64)>,
    map: Option<u32>,
    active: Option<usize>,
    last: f64,
    paused_at: Option<f64>,
    manual: bool,
    parts: Vec<usize>,
    staged: VecDeque<(f64, Event)>,
    gains: VecDeque<f64>,
}
#[derive(Clone, Default, Serialize, serde::Deserialize, Debug)]
#[serde(default)]
pub struct Segment {
    pub combat: Meter,
    pub loot: BTreeMap<u32, u64>,
    pub consumption: BTreeMap<u32, u64>,
    pub mobs: BTreeMap<u32, u64>,
    pub skills: BTreeMap<u32, u64>,
    pub active: f64,
    #[serde(skip)]
    pub indices: Vec<usize>,
    pub map: Option<u32>,
    pub start: f64,
    pub level: Option<u8>,
    pub job: Option<u16>,
    pub last: f64,
    pub exp: u64,
    pub mesos: u64,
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
    fn qualifies(&self) -> bool {
        self.active >= 60. && self.run.kills > 0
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
        }
    }
    fn finish(&mut self, parts: &[Segment], runs: &mut Vec<Segment>) {
        // An unqualified excursion belongs to the preceding record. At
        // the beginning of a chain it stays with the first qualifying map.
        let mut groups: Vec<Group> = Vec::new();
        for i in self.parts.drain(..) {
            let seg = &parts[i];
            if groups.len() > 1
                && groups
                    .last()
                    .is_some_and(|g| g.current != seg.map && !g.qualifies())
            {
                let short = groups.pop().unwrap();
                groups.last_mut().unwrap().merge(short);
            }
            if groups
                .last()
                .is_none_or(|g| g.current != seg.map && g.run.map != seg.map && g.qualifies())
            {
                groups.push(Group {
                    run: Segment {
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
        if groups.len() > 1 && !groups.last().unwrap().qualifies() {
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
        combine(&mut self.loot, &seg.loot);
        combine(&mut self.consumption, &seg.consumption);
        combine(&mut self.mobs, &seg.mobs);
        combine(&mut self.skills, &seg.skills);
        self.indices.extend_from_slice(&seg.indices);
        self.active += seg.active;
        self.last = seg.last;
        self.exp = self.exp.saturating_add(seg.exp);
        self.mesos = self.mesos.saturating_add(seg.mesos);
        self.kills += seg.kills;
        self.items += seg.items;
        self.used += seg.used;
    }
}
impl Stats {
    pub fn reading(&mut self, actor: Option<u32>, t: f64, level: u8, value: u64, new: bool) {
        let Some(actor) = actor else { return };
        let Some(l) = self.ledgers.get_mut(&actor) else {
            return;
        };
        let Some((at, old, previous)) = l.xp.replace((t, level, value)) else {
            return;
        };
        let Some(&n) = l.parts.last() else { return };
        if !new || old == 0 || level < old || !(0.0..=3600.).contains(&(t - at)) || l.manual {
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
        self.segments[n].exp = self.segments[n].exp.saturating_add(gap);
        self.exp = self.exp.saturating_add(gap);
        self.exp_bridged = self.exp_bridged.saturating_add(gap);
    }

    pub fn control(&mut self, action: &str, t: f64) {
        for l in self.ledgers.values_mut() {
            if l.parts.is_empty() {
                continue;
            }
            match action {
                "end" => {
                    l.pause(&mut self.segments, t);
                    l.finish(&self.segments, &mut self.runs)
                }
                "toggle" | "pause" if l.active.is_some() => {
                    l.pause(&mut self.segments, t);
                    l.manual = true;
                }
                "toggle" | "resume" if l.active.is_none() => {
                    l.manual = false;
                    l.paused_at = None;
                    l.last = t;
                    let n = self.segments.len();
                    self.segments.push(Segment {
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
        let l = self.ledgers.entry(actor).or_default();
        if t - l.last > 90. {
            l.pause(&mut self.segments, l.last + 10.);
        }
        if l.paused_at.is_some_and(|at| t - at > 600.) {
            l.finish(&self.segments, &mut self.runs)
        }
        if let Event::Map(map, new_session) = event {
            if new_session || l.map != Some(map) {
                l.pause(&mut self.segments, t)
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
        if matches!(event,Event::Action(_,m) if m.hp_lost>0) {
            return;
        }
        l.gains.retain(|at| t - at <= 60.);
        if matches!(event, Event::Gain(_)) {
            l.gains.push_back(t)
        }
        if !l.gains.is_empty() || matches!(event, Event::Kill(_) | Event::Action(..)) {
            while l.staged.front().is_some_and(|v| t - v.0 > 60.) || l.staged.len() >= 4096 {
                l.staged.pop_front();
            }
            l.staged.push_back((t, event))
        }
        if l.gains.len() >= 3 {
            let start = l.gains[0];
            let n = self.segments.len();
            self.segments.push(Segment {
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
        match e {
            Event::Map(..) => {}
            Event::Gain(g) => {
                self.exp = self.exp.saturating_add(g);
                seg.exp = seg.exp.saturating_add(g);
            }
            Event::Money(m) => {
                self.mesos = self.mesos.saturating_add(m);
                seg.mesos = seg.mesos.saturating_add(m);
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
                    self.pet_used += m
                }
            }
            Event::Action(skill, meter) => {
                seg.combat.merge(meter);
                self.combat.merge(meter);
                if meter.casts + meter.attacks > 0 {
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
