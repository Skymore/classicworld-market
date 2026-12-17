//! Ground sightings are independent of confirmed pickups. The map-rate
//! denominator is the number of witnessed kills, not the run's kill total.
use super::{word, State, Stats};
#[derive(Clone, Copy)]
pub(super) struct Death {
    t: f64,
    object: u32,
    teammate: Option<u32>,
    segment: Option<usize>,
}
impl State {
    pub(super) fn death(&mut self, s: &mut Stats, t: f64, object: u32, teammate: Option<u32>) {
        let segment = s.active_index(self.ledger_id());
        if let Some(i) = segment {
            s.segments[i].seen_kills += 1;
        }
        if self.deaths.len() >= 200 {
            self.deaths.drain(..100);
        }
        self.deaths.push_back(Death {
            t,
            object,
            teammate,
            segment,
        });
    }
    // The opcode branch checked the layout, item kind and freshness.
    pub(super) fn ground_drop(&mut self, s: &mut Stats, d: &[u8], t: f64) {
        let item = word(d, 21);
        let owner = word(d, 25);
        let source = word(d, 42);
        if owner == 0
            || (Some(owner) != self.actor && Some(owner) != self.party_id)
            || source == 0 && d[29] == 0 && d[62] == 1
        {
            return;
        }
        let death = self
            .deaths
            .iter()
            .rev()
            .find(|x| x.object == source && (0.0..=10.).contains(&(t - x.t)))
            .copied();
        // The original segment owns a delayed drop even if paused. A new
        // run cannot inherit a previous run's kill correlation.
        if let Some(i) = death
            .and_then(|e| e.segment)
            .filter(|&i| s.owns_segment(self.ledger_id(), i))
        {
            *s.segments[i].seen_drops.entry(item).or_default() += 1;
        }
        if self.assist.live {
            s.want_item(item);
        }
        let object = word(d, 4);
        let value = s
            .priced_finds
            .get(&item)
            .copied()
            .or_else(|| crate::prices::Book::default_sell(item));
        let tier = crate::alerts::tier(item, value, s.rules.drop_tiers);
        if tier == 0 || self.ground.iter().any(|x| x.object == object) {
            return;
        }
        let party = death.map(|x| x.teammate.is_some());
        let by_name = death
            .and_then(|x| x.teammate)
            .and_then(|who| self.battle.names.get(&who).cloned());
        let at = (t * 100.).round_ties_even() / 100.;
        if let Some(i) = s.active_index(self.ledger_id()) {
            let seg = &mut s.segments[i];
            if seg.finds.len() < 100 {
                if let Some(name) = by_name.as_ref() {
                    seg.find_names.insert(seg.finds.len(), name.clone());
                }
                seg.finds.push((at, item, party));
            }
        }
        if self.ground.len() >= 20 {
            self.ground.pop_front();
        }
        self.ground.push_back(crate::details::Drop {
            object,
            at,
            item,
            party,
            map: self.location.map(|v| v.1),
            tier: s.rules.drop_tiers.then_some(tier),
            listed: party != Some(true) || s.rules.drop_party,
            value,
            by_name,
            taker_name: None,
            gone: None,
        });
        if self.assist.live && s.alerts.len() < 64 {
            s.alerts.push_back((item, 0, party.unwrap_or(false)))
        }
    }
}
