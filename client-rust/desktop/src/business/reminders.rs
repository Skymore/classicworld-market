//! Read-only native fallback for desktop/buff-alerts.ts. The WebView is
//! preferred when up. Advance state on every poll so recovering a window
//! cannot replay the first warning or announce an already active proc.
use super::{State, Stats};
use std::collections::BTreeMap;

#[derive(Default)]
pub(super) struct Reminders {
    started: bool,
    procs: BTreeMap<i32, f64>,
    items: BTreeMap<i32, (f64, Option<f64>)>,
    skills: BTreeMap<i32, (f64, f64, bool)>,
}

impl State {
    pub fn fighting(&self, s: &Stats, t: f64) -> bool {
        let last = self
            .assist
            .combat
            .max(s.last_gain(self.ledger_id()).unwrap_or_default());
        last > 0. && (0.0..=10.).contains(&(t - last))
    }

    pub fn reminders(&mut self, s: &Stats, t: f64, seconds: u32) -> Vec<i32> {
        const AGAIN: f64 = 10.;
        let cutoff = self.buff_cutoff(s, t);
        self.buffs.retain(|_, x| x.0 >= cutoff);
        if self.retired(s) {
            return vec![];
        }
        let fighting = self.fighting(s, t);
        let state = &mut self.remind;
        let mut result = vec![];
        for (&id, &(end, _, total)) in &self.buffs {
            let left = end - t;
            if id < 0 {
                // A tonic can survive the nominal end. It leaves the
                // overlay on cancellation or after nine extra seconds.
                if left > -9. {
                    state.items.insert(id, (t, None));
                }
            } else if crate::details::proc(id as u32) {
                if left > 0. {
                    let on = self.buff_on.get(&id).copied().unwrap_or(end - total);
                    if state.procs.insert(id, on) != Some(on) && state.started && fighting {
                        result.push(id);
                    }
                }
            } else if left > 0. {
                if state
                    .skills
                    .get(&id)
                    .is_some_and(|r| (r.0 - end).abs() > 5.)
                {
                    state.skills.remove(&id);
                }
                if fighting && left <= f64::from(seconds) && !state.skills.contains_key(&id) {
                    state.skills.insert(id, (end, t, false));
                    result.push(id);
                }
            }
        }
        state.started = true;
        state.items.retain(|&id, (last, said)| {
            if t - *last > 41. {
                return false;
            }
            if fighting && t - *last >= 1. {
                if let Some(first) = *said {
                    if t - first >= AGAIN {
                        result.push(id);
                        return false;
                    }
                } else {
                    *said = Some(t);
                    result.push(id);
                }
            }
            true
        });
        state.skills.retain(|&id, (end, first, repeated)| {
            if t > (*end).max(*first + 40.) {
                return false;
            }
            if fighting && !*repeated && (AGAIN..=40.).contains(&(t - *first)) {
                *repeated = true;
                result.push(id);
            }
            true
        });
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const SKILL: i32 = 2001002;
    const TONIC: i32 = -2000001;
    const PROC: i32 = 1101000;

    #[test]
    fn fight_only_and_once_more_without_refresh() {
        let mut a = State::default();
        let s = Stats::default();
        a.buffs.insert(SKILL, (103., [0; 124], 30.));
        assert!(a.reminders(&s, 100., 3).is_empty());
        a.assist.combat = 101.;
        assert_eq!(a.reminders(&s, 101., 3), [SKILL]);
        assert!(a.reminders(&s, 102., 3).is_empty());
        assert_eq!(a.reminders(&s, 111., 3), [SKILL]);
        a.assist.combat = 120.;
        assert!(a.reminders(&s, 121., 3).is_empty());
        a.buffs.insert(SKILL, (124., [0; 124], 20.));
        assert_eq!(a.reminders(&s, 122., 3), [SKILL]);
        a.buffs.insert(SKILL, (143., [0; 124], 20.));
        a.assist.combat = 132.;
        assert!(a.reminders(&s, 132., 3).is_empty());
    }
    #[test]
    fn item_grace_and_proc_onset_are_independent_of_skill_warnings() {
        let mut a = State::default();
        let s = Stats::default();
        a.assist.combat = 99.;
        a.buffs.insert(PROC, (110., [0; 124], 30.));
        a.buff_on.insert(PROC, 80.);
        a.buffs.insert(TONIC, (100., [0; 124], 30.));
        assert!(a.reminders(&s, 100., 0).is_empty());
        a.buffs.insert(PROC, (151., [0; 124], 50.));
        assert!(a.reminders(&s, 101., 0).is_empty());
        a.buff_on.insert(PROC, 102.);
        assert_eq!(a.reminders(&s, 102., 0), [PROC]);
        assert!(a.reminders(&s, 108., 0).is_empty());
        assert_eq!(a.reminders(&s, 109., 0), [TONIC]);
        a.assist.combat = 119.;
        assert_eq!(a.reminders(&s, 119., 0), [TONIC]);
        assert!(a.reminders(&s, 120., 0).is_empty());
        a.buffs.insert(TONIC, (191., [0; 124], 70.));
        assert!(a.reminders(&s, 121., 0).is_empty());
        a.buffs.remove(&TONIC);
        assert!(a.reminders(&s, 121.5, 0).is_empty());
        assert_eq!(a.reminders(&s, 122., 0), [TONIC]);
    }
}
