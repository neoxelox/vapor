//! The width of the lanes of small work of a provider whose requests
//! count against a rate limit of its account
//! (`ProviderCapabilities::paced_small_lanes`). A lane starts at the
//! slots of the throttle state, so a profile starts as it would with no
//! lane, and widens while the account gets no rate-limit answer. An
//! answer halves it. The cloud's limit can be shared with other devices
//! of the same user, which the daemon cannot see, so the width follows
//! the answers and never a figure.
//!
//! The width is bounded by the lane that a provider whose transfers
//! share a commit has in the same state: the slots and five places for
//! each slot.

use std::time::{Duration, Instant};

use vapor_shared::constants::engine::SMALL_TRANSFERS_PER_SLOT;

/// The answers of one moment are one signal: a halving waits this long
/// after the one before it.
pub const HALVING_GAP: Duration = Duration::from_secs(1);

/// The width of a lane in effect, in places: the slots of its stage and
/// the places of the lane beyond them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LaneWidth {
    pub width: usize,
    /// The slots: the width with no lane.
    pub floor: usize,
    /// The slots and the whole lane that they allow.
    pub cap: usize,
}

#[derive(Debug, Default)]
pub struct LanePace {
    /// The slots of the throttle state at the last observation.
    slots: usize,
    /// The places of the lane beyond the slots.
    extra: usize,
    /// The count of rate-limit answers at the last observation; `None`
    /// before the first.
    answers_seen: Option<u64>,
    /// The account had a rate-limit answer since the daemon started.
    /// The lane then grows by one place for each round of its width,
    /// and not for each job.
    answered: bool,
    /// The jobs that ended in the round that is under way.
    round: usize,
    last_halving: Option<Instant>,
}

impl LanePace {
    /// Takes what happened since the last observation. `slots` is the
    /// slots of the throttle state now. `answers` is the count of
    /// rate-limit answers of the account, which never goes down while
    /// one provider runs. `ended` is the jobs that sent requests and
    /// ended since the last observation, with no rate-limit answer
    /// among them when `answers` did not change. Gives the width after
    /// a halving that narrowed the lane, for the log: at the floor an
    /// answer narrows nothing.
    pub fn observe(
        &mut self,
        now: Instant,
        slots: usize,
        answers: u64,
        ended: usize,
    ) -> Option<LaneWidth> {
        self.slots = slots;
        // A lower state cuts the lane to what that state allows at once.
        self.extra = self.extra.min(self.extra_cap());
        let new_answer = match self.answers_seen.replace(answers) {
            Some(seen) => answers > seen,
            // The answers that the account had before this profile
            // watched it are no signal to halve, and they say that its
            // limit was reached in this run.
            None => {
                self.answered = answers > 0;
                false
            }
        };
        if new_answer {
            self.answered = true;
            self.round = 0;
            let halved_lately = self
                .last_halving
                .is_some_and(|at| now.saturating_duration_since(at) < HALVING_GAP);
            if halved_lately || self.extra == 0 {
                return None;
            }
            self.last_halving = Some(now);
            self.extra = ((self.slots + self.extra) / 2).saturating_sub(self.slots);
            return Some(self.width());
        }
        if self.answered {
            self.round += ended;
            while self.extra < self.extra_cap() && self.round >= self.slots + self.extra {
                self.round -= self.slots + self.extra;
                self.extra += 1;
            }
            if self.extra == self.extra_cap() {
                self.round = 0;
            }
        } else {
            self.extra = (self.extra + ended).min(self.extra_cap());
        }
        None
    }

    /// The places of the lane beyond the slots that a stage with
    /// `slots` places may use now.
    pub fn extra_places(&self, slots: usize) -> usize {
        self.extra.min(slots * SMALL_TRANSFERS_PER_SLOT)
    }

    pub fn width(&self) -> LaneWidth {
        LaneWidth {
            width: self.slots + self.extra,
            floor: self.slots,
            cap: self.slots + self.extra_cap(),
        }
    }

    fn extra_cap(&self) -> usize {
        self.slots * SMALL_TRANSFERS_PER_SLOT
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SLOTS: usize = 4;

    fn at(start: Instant, millis: u64) -> Instant {
        start + Duration::from_millis(millis)
    }

    #[test]
    fn a_lane_starts_at_the_slots_and_grows_one_place_for_each_job_until_the_first_answer() {
        let start = Instant::now();
        let mut pace = LanePace::default();
        assert_eq!(pace.observe(start, SLOTS, 0, 0), None);
        assert_eq!(pace.width().width, SLOTS, "the start is the floor");
        pace.observe(at(start, 100), SLOTS, 0, 3);
        assert_eq!(pace.width().width, SLOTS + 3);
        pace.observe(at(start, 200), SLOTS, 0, 1_000);
        assert_eq!(
            pace.width(),
            LaneWidth {
                width: SLOTS * (1 + SMALL_TRANSFERS_PER_SLOT),
                floor: SLOTS,
                cap: SLOTS * (1 + SMALL_TRANSFERS_PER_SLOT),
            },
            "the cap bounds it"
        );
    }

    #[test]
    fn an_answer_halves_the_width_and_the_lane_then_grows_one_place_a_round() {
        let start = Instant::now();
        let mut pace = LanePace::default();
        pace.observe(start, SLOTS, 0, 0);
        pace.observe(at(start, 10), SLOTS, 0, 20);
        assert_eq!(pace.width().width, 24);

        let halved = pace.observe(at(start, 20), SLOTS, 1, 5).expect("a halving");
        assert_eq!(halved.width, 12, "the jobs of that moment add nothing");

        // One place for each round of the width.
        pace.observe(at(start, 30), SLOTS, 1, 11);
        assert_eq!(pace.width().width, 12);
        pace.observe(at(start, 40), SLOTS, 1, 1);
        assert_eq!(pace.width().width, 13);
        pace.observe(at(start, 50), SLOTS, 1, 13 + 14);
        assert_eq!(pace.width().width, 15);
    }

    #[test]
    fn the_answers_of_one_second_halve_the_width_one_time() {
        let start = Instant::now();
        let mut pace = LanePace::default();
        pace.observe(start, SLOTS, 0, 0);
        pace.observe(at(start, 10), SLOTS, 0, 20);
        assert!(pace.observe(at(start, 20), SLOTS, 3, 0).is_some());
        assert_eq!(pace.observe(at(start, 900), SLOTS, 7, 0), None);
        assert_eq!(pace.width().width, 12);
        let again = pace
            .observe(at(start, 1_020), SLOTS, 8, 0)
            .expect("a second later");
        assert_eq!(again.width, 6);
        let floor = pace
            .observe(at(start, 2_100), SLOTS, 9, 0)
            .expect("a second later");
        assert_eq!(floor.width, SLOTS, "never below the slots");
        assert_eq!(
            pace.observe(at(start, 3_200), SLOTS, 10, 0),
            None,
            "at the floor an answer narrows nothing"
        );
        assert_eq!(pace.width().width, SLOTS);
    }

    #[test]
    fn a_lower_throttle_state_cuts_the_lane_at_once_and_a_higher_one_keeps_it() {
        let start = Instant::now();
        let mut pace = LanePace::default();
        pace.observe(start, SLOTS, 0, 0);
        pace.observe(at(start, 10), SLOTS, 0, 20);
        // Light has two slots: a lane of ten places at most.
        pace.observe(at(start, 20), 2, 0, 0);
        assert_eq!(
            pace.width(),
            LaneWidth {
                width: 12,
                floor: 2,
                cap: 12
            }
        );
        pace.observe(at(start, 30), SLOTS, 0, 0);
        assert_eq!(pace.width().width, SLOTS + 10, "Idle keeps the places");
        // Suspended has none.
        pace.observe(at(start, 40), 0, 0, 0);
        assert_eq!(pace.width().width, 0);
        pace.observe(at(start, 50), SLOTS, 0, 0);
        assert_eq!(pace.width().width, SLOTS, "the lane grows again from there");
    }

    #[test]
    fn answers_before_the_first_look_halve_nothing_and_slow_the_growth() {
        let start = Instant::now();
        let mut pace = LanePace::default();
        assert_eq!(pace.observe(start, SLOTS, 5, 0), None);
        pace.observe(at(start, 10), SLOTS, 5, 3);
        assert_eq!(pace.width().width, SLOTS, "a round of four is not over");
        pace.observe(at(start, 20), SLOTS, 5, 1);
        assert_eq!(pace.width().width, SLOTS + 1);
    }

    #[test]
    fn a_stage_with_fewer_slots_gets_the_lane_that_its_slots_allow() {
        let start = Instant::now();
        let mut pace = LanePace::default();
        pace.observe(start, SLOTS, 0, 0);
        pace.observe(at(start, 10), SLOTS, 0, 20);
        assert_eq!(pace.extra_places(SLOTS), 20);
        assert_eq!(pace.extra_places(1), SMALL_TRANSFERS_PER_SLOT);
        assert_eq!(pace.extra_places(0), 0);
    }
}
