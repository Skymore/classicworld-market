//! Candidate budgets from scanner/market_channel_cycle.py::run_room_channels.
//! Used only by the ordinary, non-purchasing room scanner. A candidate is
//! charged here once, after its selector's own bounded retries have ended.
use crate::{channels::Tour, Result};

const FAILED_LIMIT: u8 = 3;
const DEFERRED_LIMIT: u8 = 6;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Failure {
    /// All three UI attempts failed before the switch was submitted.
    UiExhausted,
    /// The original, live session positively refused the requested channel.
    /// On a deferred revisit only, all three attempts must already be spent.
    Refused,
}

#[derive(Default)]
pub(super) struct Budget {
    failed: u8,
    deferred_streak: u8,
    return_failed: u8,
}
impl Budget {
    /// A confirmed transition clears both streaks. Neither a retry nor a
    /// different type of failure cancels a previous unsuccessful candidate.
    pub(super) fn accepted(&mut self) {
        *self = Self::default();
    }

    /// Advance the in-memory plan only. The next successfully reached channel
    /// owns the checkpoint. Losing capture, stopping or seeing an unexpected
    /// map is not a candidate outcome and must never be routed here.
    pub(super) fn rejected(&mut self, tour: &mut Tour, why: Failure) -> Result<()> {
        if tour.complete {
            return Err("已完成的房间不能继续切换频道".into());
        }
        let defer = why == Failure::Refused && !tour.returning && !tour.deferred();
        if tour.returning {
            // Return has an independent limit. A refused low channel costs
            // one of the six possible exit channels, never a UI failure.
            if why == Failure::UiExhausted {
                self.return_failed = self.return_failed.saturating_add(1);
                if self.return_failed >= FAILED_LIMIT {
                    return Err("三个返程频道均未能切换，已保留进度".into());
                }
            }
        } else if defer {
            self.deferred_streak = self.deferred_streak.saturating_add(1);
            if self.deferred_streak >= DEFERRED_LIMIT {
                return Err("连续六个频道暂不可用，已保留进度".into());
            }
        } else {
            self.failed = self.failed.saturating_add(1);
            if self.failed >= FAILED_LIMIT {
                return Err("三个候选频道均未能切换，已保留进度".into());
            }
        }

        // Tour::advance's second flag queues a planned refused channel,
        // retries a deferred one or selects the next return channel. A failed
        // UI candidate and an exhausted deferred candidate must instead be
        // skipped exactly once. In every case reset the empty streak.
        let mut next = tour.clone();
        next.advance(false, tour.returning || defer)?;
        *tour = next;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::{Budget, Failure::*, Result, Tour};

    fn start(returning: bool) -> Result<Tour> {
        let mut tour = Tour::default();
        if returning {
            for _ in 0..6 {
                tour.advance(true, false)?;
            }
        }
        assert_eq!(tour.returning, returning);
        Ok(tour)
    }

    #[test]
    fn planned_and_return_candidates_have_distinct_refusal_and_ui_limits() -> Result<()> {
        for returning in [false, true] {
            for (reason, limit) in [(Refused, 6), (UiExhausted, 3)] {
                let mut tour = start(returning)?;
                let mut budget = Budget::default();
                for channel in 1..=limit {
                    assert_eq!(tour.channel, channel);
                    let original = tour.clone();
                    let result = budget.rejected(&mut tour, reason);
                    if channel == limit {
                        assert!(result.is_err());
                        assert_eq!(tour, original);
                    } else {
                        result?;
                    }
                }
            }
        }
        Ok(())
    }

    #[test]
    fn full_channel_is_deferred_then_exhausted_only_once() -> Result<()> {
        let mut tour = start(false)?;
        let mut budget = Budget::default();
        budget.rejected(&mut tour, Refused)?;
        let mut scanned = vec![];
        while !tour.deferred() {
            assert!(!tour.returning && scanned.len() < 40);
            scanned.push(tour.channel);
            budget.accepted();
            tour.advance(true, false)?;
        }
        assert_eq!(scanned, [2, 3, 4, 40, 39, 38]);
        assert_eq!(tour.channel, 1);
        // A deferred refusal is reported only after the selector has spent
        // its three attempts. Do not give the old Tour retry loop another 3.
        budget.rejected(&mut tour, Refused)?;
        assert!(tour.returning && !tour.deferred());
        assert_eq!(tour.channel, 1);
        budget.rejected(&mut tour, Refused)?;
        assert_eq!(tour.channel, 2);
        Ok(())
    }

    #[test]
    fn failed_ui_is_not_empty_not_deferred_and_does_not_count_as_a_visit() -> Result<()> {
        let mut tour = start(false)?;
        let mut budget = Budget::default();
        tour.advance(true, false)?;
        tour.advance(true, false)?;
        tour.checkpoint((1366, 768), &[(420, 430)])?;
        budget.rejected(&mut tour, UiExhausted)?;
        assert!(tour.visited((1366, 768)).is_empty());
        for ch in [4, 5, 6, 40, 39, 38] {
            assert_eq!(tour.channel, ch);
            budget.accepted();
            tour.advance(true, false)?;
        }
        assert!(tour.returning && !tour.deferred());
        Ok(())
    }

    #[test]
    fn mixed_failures_only_reset_after_a_confirmed_transition() -> Result<()> {
        let mut tour = start(false)?;
        let mut budget = Budget::default();
        for _ in 0..2 {
            budget.rejected(&mut tour, UiExhausted)?;
            budget.rejected(&mut tour, Refused)?;
        }
        budget.accepted();
        tour.advance(false, false)?;
        for _ in 0..2 {
            budget.rejected(&mut tour, Refused)?;
            budget.rejected(&mut tour, UiExhausted)?;
        }
        assert!(budget.rejected(&mut tour, UiExhausted).is_err());
        Ok(())
    }

    #[test]
    fn exhausted_menus_do_not_reset_the_six_refusal_limit() -> Result<()> {
        let mut tour = start(false)?;
        let mut budget = Budget::default();
        for reason in [
            Refused,
            Refused,
            UiExhausted,
            Refused,
            Refused,
            UiExhausted,
            Refused,
        ] {
            budget.rejected(&mut tour, reason)?;
        }
        assert_eq!(tour.channel, 8);
        assert!(budget.rejected(&mut tour, Refused).is_err());
        assert_eq!(tour.channel, 8);
        Ok(())
    }

    #[test]
    fn reverse_scan_skips_a_failed_selector_but_keeps_the_refused_channel() -> Result<()> {
        let mut tour = start(false)?;
        let mut budget = Budget::default();
        for _ in 0..3 {
            tour.advance(true, false)?;
        }
        assert_eq!(tour.channel, 40);
        budget.rejected(&mut tour, UiExhausted)?;
        budget.rejected(&mut tour, Refused)?;
        for channel in [38, 37, 36] {
            assert_eq!(tour.channel, channel);
            budget.accepted();
            tour.advance(true, false)?;
        }
        assert!(tour.deferred());
        assert_eq!(tour.channel, 39);
        budget.accepted();
        tour.advance(false, false)?;
        assert!(tour.returning);
        assert_eq!(tour.channel, 1);
        Ok(())
    }

    #[test]
    fn deferred_failures_use_the_failed_candidate_limit_and_preserve_pending_work() -> Result<()> {
        let mut tour = start(false)?;
        let mut budget = Budget::default();
        for _ in 0..3 {
            budget.rejected(&mut tour, Refused)?;
        }
        for _ in 0..6 {
            budget.accepted();
            tour.advance(true, false)?;
        }
        for (ch, why) in [(1, Refused), (2, UiExhausted)] {
            assert!(tour.deferred());
            assert_eq!(tour.channel, ch);
            budget.rejected(&mut tour, why)?;
        }
        let pending = tour.clone();
        assert!(budget.rejected(&mut tour, Refused).is_err());
        assert_eq!(tour, pending);
        assert_eq!(tour.channel, 3);
        assert!(tour.deferred());
        Ok(())
    }

    #[test]
    fn exit_failures_have_their_own_budget_ending_by_channel_six() -> Result<()> {
        let mut tour = start(false)?;
        let mut budget = Budget::default();
        tour.channel = 39;
        budget.rejected(&mut tour, UiExhausted)?;
        budget.rejected(&mut tour, UiExhausted)?;
        assert!(tour.returning);
        for why in [UiExhausted, Refused, UiExhausted, Refused] {
            budget.rejected(&mut tour, why)?;
        }
        assert_eq!(tour.channel, 5);
        assert!(budget.rejected(&mut tour, UiExhausted).is_err());
        assert_eq!(tour.channel, 5);
        Ok(())
    }
}
