//! Only information retained by Tracker.carry_buffs crosses a game
//! connection. Neither inventory nor outstanding client requests follow it.
use super::{State, Stats};
use crate::ledger::Segment;
use std::collections::HashMap;

type Active = HashMap<i32, (f64, [u8; 124], f64)>;

#[derive(Default, Clone)]
pub(crate) struct Carry {
    generation: u64,
    buffs: Active,
    on: HashMap<i32, f64>,
    durations: HashMap<i32, f64>,
    pets: crate::pets::Pets,
    potion: [u32; 2],
    combat: f64,
}
impl Carry {
    // Tracker.Run.credit only assigns the overlap known at a gain or
    // pause. A refresh replaces its previous timer, not its visual onset.
    pub fn credit(&self, seg: &mut Segment, since: f64, until: f64) {
        if until <= since {
            return;
        }
        for (&id, &(end, _, total)) in &self.buffs {
            let overlap = until.min(end) - since.max(end - total);
            if overlap > 0. {
                *seg.buffs.entry(id).or_default() += overlap;
                seg.buff_totals.insert(id, total);
            }
        }
    }
}
impl State {
    pub(crate) fn retired(&self, s: &Stats) -> bool {
        self.superseded
            || self.generation != 0
                && self
                    .ledger_id()
                    .and_then(|id| s.ledgers.get(&id))
                    .is_some_and(|l| l.carry.generation > self.generation)
    }

    // Called only after an encrypted live cursor has matched the owner and
    // the decoder has validated continuity. Never infer XP or money here:
    // the cursor adapter leaves them unknown if the first bytes were lost.
    pub(crate) fn resume_actor(&mut self, stats: &mut Stats, time: f64) {
        if self.actor.is_none() || self.generation != 0 {
            return;
        }
        // A fresh character snapshot takes precedence over a cursor whose
        // first readable server frame arrived later. Carry is never restored.
        if self
            .ledger_id()
            .and_then(|id| stats.ledgers.get(&id))
            .is_some_and(|l| l.carry.generation != 0)
        {
            *self = Self {
                superseded: true,
                ..Default::default()
            };
            return;
        }
        self.adopt(stats, time);
        stats.set_role(self);
        if let Some((_, map)) = self.location {
            stats.account(
                self.ledger_id(),
                time,
                crate::ledger::Event::Map(map, false),
            );
        }
        if let Some(xp) = self.experience {
            stats.reading(self.ledger_id(), time, self.level, xp, false);
        }
        if self.balance.is_some() {
            self.observed = time;
            self.bump_inventory();
        }
    }

    // An expired effect may still overlap the interval between the last
    // credited gain and a later channel-change pause. The overlay's grace
    // period is a display rule, not a cut-off for this unpaid interval.
    pub(super) fn buff_cutoff(&self, s: &Stats, t: f64) -> f64 {
        let mut cutoff = t - 20.;
        if s.phase(self.ledger_id()) == Some(true) {
            if let Some(start) = s.last_gain(self.ledger_id()) {
                cutoff = cutoff.min(start);
            }
        }
        cutoff
    }

    pub(super) fn adopt(&mut self, s: &mut Stats, t: f64) {
        let Some(actor) = self.actor else { return };
        s.next_generation += 1;
        self.generation = s.next_generation;
        let cutoff = self.buff_cutoff(s, t);
        let carry = &mut s.ledgers.entry(u64::from(actor)).or_default().carry;
        carry.generation = self.generation;
        carry.buffs.retain(|_, b| b.0 >= cutoff);
        // Tracker.carry_buffs: a refresh can arrive before the snapshot
        // that identifies a connection. Prefer the latest actual onset,
        // rather than the longest remaining duration.
        for (&id, &old) in &carry.buffs {
            let replace = self
                .buffs
                .get(&id)
                .map_or(self.buffs.len() < 1024, |new| old.0 - old.2 > new.0 - new.2);
            if replace {
                self.buffs.insert(id, old);
                if self.durations.len() < 1024 || self.durations.contains_key(&id) {
                    self.durations.insert(id, old.2);
                }
            }
        }
        for (&id, &at) in &carry.on {
            if self.buff_on.len() < 1024 || self.buff_on.contains_key(&id) {
                let on = self.buff_on.entry(id).or_insert(at);
                *on = on.max(at);
            }
        }
        for (&id, &total) in &carry.durations {
            if self.durations.len() < 1024 {
                self.durations.entry(id).or_insert(total);
            }
        }
        self.pets.carry_from(&carry.pets);
        for (current, previous) in self.assist.keys.potion.iter_mut().zip(carry.potion) {
            if *current == 0 {
                *current = previous;
            }
        }
        self.assist.combat = self.assist.combat.max(carry.combat);
        carry.buffs.clone_from(&self.buffs);
        carry.on.clone_from(&self.buff_on);
        carry.durations.clone_from(&self.durations);
        carry.pets.clone_from(&self.pets);
        carry.potion = self.assist.keys.potion;
        carry.combat = self.assist.combat;
    }

    pub(super) fn observe_pets(&mut self, s: &mut Stats, d: &[u8], snapshot: bool, t: f64) {
        let n = self.pets.observe(d, snapshot, t);
        s.pet_records += n;
        if n > 0 {
            if let Some(l) = self.ledger_id().and_then(|id| s.ledgers.get_mut(&id)) {
                l.carry.pets.clone_from(&self.pets);
            }
        }
    }

    pub(super) fn preserve(&self, s: &mut Stats, op: u16) {
        let Some(l) = self.ledger_id().and_then(|id| s.ledgers.get_mut(&id)) else {
            return;
        };
        let carry = &mut l.carry;
        match op {
            0x7f | 0x80 => {
                carry.buffs.clone_from(&self.buffs);
                carry.durations.clone_from(&self.durations);
                carry.on.clone_from(&self.buff_on);
            }
            0x5f6 | 0x5f7 => carry.potion = self.assist.keys.potion,
            _ => {}
        }
        carry.combat = carry.combat.max(self.assist.combat);
    }
}
