//! Match receipts against net changes, not individual slot writes. The client
//! request can precede or follow its server response by up to two seconds.
//! A transfer may consume evidence but must not be counted as a pickup or use.
use super::{Event, State, Stats};
use crate::{gear::Piece, inventory::Bag};
use std::collections::VecDeque;

const LIMIT: usize = 256;
fn push<T>(rows: &mut VecDeque<T>, row: T) {
    if rows.len() >= LIMIT {
        rows.pop_front();
    }
    rows.push_back(row);
}
fn recent(now: f64, at: f64) -> bool {
    (0.0..=2.0).contains(&(now - at))
}

struct Gain {
    at: f64,
    id: u32,
    left: u64,
    piece: Option<Piece>,
    eligible: bool,
}
struct Loss {
    at: f64,
    id: u32,
    left: u64,
    slots: Vec<(u16, u16)>,
    eligible: bool,
}
#[derive(Default)]
pub(super) struct Matches {
    receipts: VecDeque<(f64, u32, u64)>,
    requests: VecDeque<(f64, u16, u32, bool, bool)>,
    gains: VecDeque<Gain>,
    losses: VecDeque<Loss>,
}
impl Matches {
    pub(super) fn clear(&mut self) {
        self.receipts.clear();
        self.requests.clear();
        self.gains.clear();
        self.losses.clear();
    }
}

impl State {
    pub(super) fn pickup(&mut self, s: &mut Stats, t: f64, id: u32, n: u16) {
        push(&mut self.items.receipts, (t, id, n.into()));
        self.match_loot(s, t);
    }
    pub(super) fn request(&mut self, s: &mut Stats, t: f64, slot: u16, id: u32, pet: bool) {
        let Some(bag) = self.bag.as_ref() else {
            return;
        };
        if bag.uses(slot, id) == 0
            && !self.items.losses.iter().any(|loss| {
                loss.id == id
                    && recent(t, loss.at)
                    && loss.slots.iter().any(|&(sl, n)| sl == slot && n > 0)
            })
        {
            return;
        }
        push(
            &mut self.items.requests,
            (t, slot, id, pet, pet && s.unmarked_pet_request),
        );
        self.match_uses(s, t);
    }
    pub(super) fn bag_changed(&mut self, s: &mut Stats, t: f64, before: &Bag, after: &Bag) {
        let eligible = s.item_eligible(self.ledger_id());
        let mapped = self.mapped_at.is_some()
            && self
                .client_at
                .is_some_and(|at| (0.0..=10.).contains(&(t - at)));
        for (id, delta) in before.changes(after) {
            if delta > 0 {
                push(
                    &mut self.items.gains,
                    Gain {
                        at: t,
                        id,
                        left: delta as u64,
                        piece: None,
                        eligible,
                    },
                );
            } else if id / 1_000_000 == 2 && !matches!(id / 10_000, 207 | 233) {
                let left = delta.unsigned_abs();
                if mapped && matches!(id / 10_000, 200..=202) {
                    let slots = before.slot_losses(after, id);
                    push(
                        &mut self.items.losses,
                        Loss {
                            at: t,
                            id,
                            left,
                            slots,
                            eligible,
                        },
                    );
                } else if eligible {
                    s.account(self.ledger_id(), t, Event::Used(id, left, false));
                }
            }
        }
        for (id, piece) in before.gear.gains(&after.gear) {
            push(
                &mut self.items.gains,
                Gain {
                    at: t,
                    id,
                    left: 1,
                    piece,
                    eligible,
                },
            );
        }
        self.match_loot(s, t);
        self.match_uses(s, t);
    }
    fn match_loot(&mut self, s: &mut Stats, t: f64) {
        let owner = self.ledger_id();
        let m = &mut self.items;
        m.receipts.retain(|&(at, _, n)| n > 0 && recent(t, at));
        m.gains.retain_mut(|row| {
            if !recent(t, row.at) {
                return false;
            }
            let prev = row.left;
            for (_, id, n) in &mut m.receipts {
                if *id != row.id {
                    continue;
                }
                let take = row.left.min(*n);
                row.left -= take;
                *n -= take;
                if row.left == 0 {
                    break;
                }
            }
            let count = prev - row.left;
            if count > 0 && row.eligible && s.item_eligible(owner) {
                s.account(owner, row.at, Event::Item(row.id, count));
                if let Some(piece) = row.piece {
                    s.account(owner, row.at, Event::Gear(piece));
                }
                if self.assist.live && s.alerts.len() < 64 {
                    s.alerts.push_back((row.id, count as u32, false));
                }
            }
            row.left > 0
        });
    }
    fn match_uses(&mut self, s: &mut Stats, t: f64) {
        let owner = self.ledger_id();
        let m = &mut self.items;
        m.requests.retain(|&(at, ..)| recent(t, at));
        m.losses.retain_mut(|loss| {
            if !recent(t, loss.at) {
                return false;
            }
            // Net loss caps the sum, but do not preassign the budget to a
            // particular slot. A simultaneous split can reduce several stacks.
            m.requests.retain(|&(_, slot, id, pet, unmarked)| {
                if id != loss.id || loss.left == 0 {
                    return true;
                }
                let Some((_, n)) = loss.slots.iter_mut().find(|(sl, n)| *sl == slot && *n > 0)
                else {
                    return true;
                };
                *n -= 1;
                loss.left -= 1;
                if loss.eligible && s.item_eligible(owner) {
                    let before = s.pet_used;
                    s.account(owner, loss.at, Event::Used(id, 1, pet));
                    if unmarked && s.pet_used > before {
                        if let Some(index) = s.active_index(owner) {
                            *s.unmarked_pet_uses
                                .entry(index)
                                .or_default()
                                .entry(id)
                                .or_default() += 1;
                        }
                    }
                }
                false
            });
            loss.left > 0
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const POT: u32 = 2_000_001;
    fn start() -> (State, Stats) {
        let st = State {
            actor: Some(7),
            location: Some((1, 5)),
            bag: Some(Bag::fixture(&[
                (2, POT, 100),
                (5, POT, 90),
                (7, POT + 2, 1),
            ])),
            ..Default::default()
        };
        let mut s = Stats::default();
        s.account(st.ledger_id(), 1., Event::Map(5, true));
        for t in [2., 3., 4.] {
            s.account(st.ledger_id(), t, Event::Gain(10));
        }
        assert!(s.item_eligible(st.ledger_id()));
        (st, s)
    }
    fn update(st: &mut State, s: &mut Stats, t: f64, rows: &[(u16, u16)]) {
        let mut data = vec![0x72, 0, 1, 0, rows.len() as u8, 0, 0, 0, 0];
        for &(slot, n) in rows {
            data.extend([if n > 0 { 1 } else { 3 }, 2]);
            data.extend(slot.to_le_bytes());
            if n > 0 {
                data.extend(n.to_le_bytes());
            }
        }
        st.server(s, "offline", t, &data);
    }
    fn pickup(st: &mut State, s: &mut Stats, t: f64, n: u16) {
        let mut data = vec![0x8b, 0, 0, 1, 0];
        data.extend(POT.to_le_bytes());
        data.extend(n.to_le_bytes());
        data.extend([0; 3]);
        st.server(s, "offline", t, &data);
    }
    fn drink(st: &mut State, s: &mut Stats, t: f64, slot: u16, item: u32, pet: bool) {
        let i: u16 = if pet { 321 } else { 73 };
        let mut data = i.to_le_bytes().to_vec();
        if pet {
            data.push(0);
        }
        data.extend(12345u32.to_le_bytes());
        data.extend(slot.to_le_bytes());
        data.extend(item.to_le_bytes());
        data.extend(1u32.to_le_bytes());
        st.client(s, t, Some(i), &data);
    }
    #[test]
    fn inventory_and_receipt_in_either_order_consume_only_shared_quantity() {
        let (mut st, mut s) = start();
        pickup(&mut st, &mut s, 5., 4);
        assert_eq!(s.items, 0);
        update(&mut st, &mut s, 5.1, &[(2, 102)]);
        update(&mut st, &mut s, 5.2, &[(5, 95)]);
        assert_eq!(s.items, 4);
        pickup(&mut st, &mut s, 5.3, 3);
        assert_eq!(s.loot[&POT], 7);
        update(&mut st, &mut s, 5.4, &[(2, 108)]);
        pickup(&mut st, &mut s, 7.5, 7);
        assert_eq!(s.items, 7);
    }
    #[test]
    fn paused_inventory_and_unreadable_updates_do_not_leak_matches() {
        let (mut st, mut s) = start();
        s.control("pause", 5.);
        update(&mut st, &mut s, 5.1, &[(2, 102)]);
        s.control("resume", 5.2);
        pickup(&mut st, &mut s, 5.3, 2);
        update(&mut st, &mut s, 5.4, &[(2, 104)]);
        assert_eq!(s.items, 0);
        st.server(&mut s, "offline", 5.5, &[0x72, 0, 0xff]);
        pickup(&mut st, &mut s, 5.6, 2);
        assert_eq!((s.items, s.bag_gaps), (0, 1));
        assert!(st.bag.is_none());
    }
    #[test]
    fn unversioned_pet_then_manual_same_slot_consume_distinct_receipts() {
        let (mut st, mut s) = start();
        // Before the recorder stamped the table version, pet use appeared
        // as 319. Losing it lets the manual request spend the first loss.
        let code = crate::business::normalize(319, crate::profile::VERSIONS[0].0 + 60., 0, true);
        assert_eq!(code, 321);
        let mut packet = vec![0u8; 17];
        packet[..2].copy_from_slice(&319u16.to_le_bytes());
        packet[7..9].copy_from_slice(&2u16.to_le_bytes());
        packet[9..13].copy_from_slice(&POT.to_le_bytes());
        packet[13..].copy_from_slice(&1u32.to_le_bytes());
        st.client(&mut s, 5., Some(code), &packet);
        update(&mut st, &mut s, 5.12, &[(2, 99)]);
        assert_eq!((s.used, s.pet_used), (1, 1));
        drink(&mut st, &mut s, 6.2, 2, POT, false);
        assert_eq!(s.used, 1);
        update(&mut st, &mut s, 6.3, &[(2, 98)]);
        assert_eq!((s.used, s.pet_used), (2, 1));
        assert_eq!((s.manual_requests, s.pet_requests), (1, 1));
    }
    #[test]
    fn legacy_comparison_tracks_only_accepted_unmarked_requests_in_either_order() {
        let (mut st, mut s) = start();
        s.unmarked_pet_request = true;
        drink(&mut st, &mut s, 5., 2, POT, true);
        s.unmarked_pet_request = false;
        update(&mut st, &mut s, 5.1, &[(5, 89)]);
        assert!(s.unmarked_pet_uses.is_empty());
        update(&mut st, &mut s, 5.2, &[(2, 99)]);
        update(&mut st, &mut s, 8., &[(2, 98)]);
        s.unmarked_pet_request = true;
        drink(&mut st, &mut s, 8.1, 2, POT, true);
        s.unmarked_pet_request = false;
        drink(&mut st, &mut s, 9., 2, POT, true);
        update(&mut st, &mut s, 9.2, &[(2, 97)]);
        assert_eq!(s.unmarked_pet_uses[&0][&POT], 2);
        assert_eq!((s.pet_used, s.used), (3, 3));
    }
    #[test]
    fn pet_and_manual_require_exact_slot_and_support_server_first() {
        let (mut st, mut s) = start();
        drink(&mut st, &mut s, 5., 2, POT, false);
        update(&mut st, &mut s, 5.1, &[(5, 89)]);
        assert_eq!(s.used, 0);
        update(&mut st, &mut s, 5.2, &[(2, 99)]);
        update(&mut st, &mut s, 5.3, &[(7, 0)]);
        drink(&mut st, &mut s, 5.4, 7, POT + 2, true);
        assert_eq!((s.used, s.pet_used), (2, 1));
        drink(&mut st, &mut s, 5.5, 2, POT, true);
        update(&mut st, &mut s, 7.6, &[(2, 90)]);
        assert_eq!((s.used, s.pet_used), (2, 1));
    }
    #[test]
    fn a_split_stack_does_not_take_another_slots_consumption_budget() {
        let (mut st, mut s) = start();
        st.bag = Some(Bag::fixture(&[(2, POT, 100), (5, POT, 90), (6, POT, 10)]));
        drink(&mut st, &mut s, 5., 5, POT, true);
        update(&mut st, &mut s, 5.1, &[(2, 90), (5, 89), (6, 20)]);
        drink(&mut st, &mut s, 5.2, 2, POT, false);
        assert_eq!((s.used, s.pet_used), (1, 1));
        assert_eq!(s.items, 0);
    }
    #[test]
    fn client_absent_and_stale_use_total_bag_estimate_not_slot_moves() {
        let (mut st, mut s) = start();
        update(&mut st, &mut s, 5., &[(2, 93), (5, 97)]);
        assert_eq!(s.used, 0);
        update(&mut st, &mut s, 5.1, &[(5, 95)]);
        st.client(&mut s, 6., Some(20), &[]);
        update(&mut st, &mut s, 6.2, &[(5, 90)]);
        update(&mut st, &mut s, 16.1, &[(5, 87)]);
        assert_eq!((s.used, s.pet_used), (5, 0));
    }
}
