//! The width of the lanes of small work of a provider whose requests
//! count against a rate limit of its account
//! (`ProviderCapabilities::paced_small_lanes`). A lane starts at the
//! slots of the throttle state, so a profile starts as it would with no
//! lane, and widens while the account gets no rate-limit answer. A moment
//! with such answers halves it, one time for all jobs that were under
//! way. It then grows so slowly that it stays near the width that the cloud
//! took, and still finds out when the cloud takes more. The cloud's limit
//! can be shared with other devices of the same user, which the daemon
//! cannot see, so the width follows the answers and never a figure.
//!
//! The width is bounded by the lane that a provider whose transfers
//! share a commit has in the same state: the slots and five places for
//! each slot.

use vapor_shared::constants::engine::SMALL_TRANSFERS_PER_SLOT;

/// The rounds of transfers, each as many as the lane is wide, that widen it by
/// one place after the first rate-limit answer. With one round, the lane is
/// back at the width that was refused too soon: by a model of the limit of
/// Google Drive, two times as many requests are refused, and no more files go.
const ROUNDS_FOR_A_PLACE: usize = 4;

/// What the lanes of small work did since the last observation.
#[derive(Clone, Copy, Debug, Default)]
pub struct LaneWork {
    /// The jobs that sent requests, were not refused, and ended, with no probe
    /// among them.
    pub ended: usize,
    /// The probes that sent requests and ended. A cloud can take these and
    /// refuse transfers, so after the first rate-limit answer they widen
    /// nothing.
    pub probes: usize,
    /// The places beyond the slots that small transfers hold now.
    pub held: usize,
}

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
    /// The count of moments with a rate-limit answer at the last
    /// observation; `None` before the first.
    moments_seen: Option<u64>,
    /// The account had a rate-limit answer since the daemon started.
    /// The lane then grows by one place for some rounds of its width,
    /// and not for each job.
    answered: bool,
    /// The transfers that ended since the lane had its width.
    ended: usize,
    /// The last moment with a rate-limit answer found places beyond the
    /// slots in use, and took of them.
    gave_way: bool,
}

impl LanePace {
    /// Takes what happened since the last observation. `slots` is the
    /// slots of the throttle state now. `moments` is the count of moments
    /// with a rate-limit answer of the account
    /// ([`vapor_providers::Provider::rate_limit_moments`]), which never goes
    /// down while one provider runs. Gives the width after a halving that
    /// narrowed a lane in use, for the log: at the floor an answer narrows
    /// nothing.
    pub fn observe(&mut self, slots: usize, moments: u64, work: LaneWork) -> Option<LaneWidth> {
        self.slots = slots;
        // A lower state cuts the lane to what that state allows at once.
        self.extra = self.extra.min(self.extra_cap());
        let new_moment = match self.moments_seen.replace(moments) {
            Some(seen) => moments > seen,
            // The answers that the account had before this profile
            // watched it are no signal to halve, and they say that its
            // limit was reached in this run.
            None => {
                self.answered = moments > 0;
                false
            }
        };
        if new_moment {
            self.answered = true;
            self.ended = 0;
            self.gave_way = self.extra > 0 && work.held > 0;
            self.extra = ((self.slots + self.extra) / 2).saturating_sub(self.slots);
            return self.gave_way.then(|| self.width());
        }
        if self.answered {
            self.ended += work.ended;
            while self.extra < self.extra_cap() && self.ended >= self.transfers_for_a_place() {
                self.ended -= self.transfers_for_a_place();
                self.extra += 1;
            }
            if self.extra == self.extra_cap() {
                self.ended = 0;
            }
        } else {
            self.extra = (self.extra + work.ended + work.probes).min(self.extra_cap());
        }
        None
    }

    /// Whether the last moment with a rate-limit answer made a lane narrower
    /// that was in use. When not, no lane has something to give (they are at
    /// the slots, closed, or the work is large files), and only a slowdown
    /// sends fewer requests.
    pub fn gave_way(&self) -> bool {
        self.gave_way
    }

    fn transfers_for_a_place(&self) -> usize {
        (self.slots + self.extra) * ROUNDS_FOR_A_PLACE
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

    /// So many transfers ended, and a place of the lane is in use.
    fn ended(ended: usize) -> LaneWork {
        LaneWork {
            ended,
            probes: 0,
            held: 1,
        }
    }

    /// A lane with all its places: 24, of which 4 are the slots.
    fn a_wide_lane() -> LanePace {
        let mut pace = LanePace::default();
        pace.observe(SLOTS, 0, ended(0));
        pace.observe(SLOTS, 0, ended(20));
        assert_eq!(pace.width().width, 24);
        pace
    }

    #[test]
    fn a_lane_starts_at_the_slots_and_grows_one_place_for_each_job_until_the_first_answer() {
        let mut pace = LanePace::default();
        assert_eq!(pace.observe(SLOTS, 0, ended(0)), None);
        assert_eq!(pace.width().width, SLOTS, "the start is the floor");
        pace.observe(SLOTS, 0, ended(3));
        assert_eq!(pace.width().width, SLOTS + 3);
        pace.observe(SLOTS, 0, ended(1_000));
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
    fn a_moment_halves_the_width_and_the_lane_then_grows_one_place_in_four_rounds() {
        let mut pace = a_wide_lane();
        let halved = pace.observe(SLOTS, 1, ended(5)).expect("a halving");
        assert_eq!(halved.width, 12, "the jobs of that moment add nothing");

        pace.observe(SLOTS, 1, ended(4 * 12 - 1));
        assert_eq!(pace.width().width, 12);
        pace.observe(SLOTS, 1, ended(1));
        assert_eq!(pace.width().width, 13);
        pace.observe(SLOTS, 1, ended(4 * (13 + 14)));
        assert_eq!(pace.width().width, 15);
    }

    #[test]
    fn each_moment_halves_the_width_and_at_the_slots_nothing_gives_way() {
        let mut pace = a_wide_lane();
        let widths =
            [1, 2, 3].map(|moment| pace.observe(SLOTS, moment, ended(0)).map(|lane| lane.width));
        assert_eq!(widths, [Some(12), Some(6), Some(SLOTS)]);
        assert!(pace.gave_way());
        assert_eq!(pace.observe(SLOTS, 3, ended(0)), None, "no new moment");
        assert!(pace.gave_way());

        assert_eq!(pace.observe(SLOTS, 4, ended(0)), None);
        assert_eq!(pace.width().width, SLOTS, "never below the slots");
        assert!(!pace.gave_way());
    }

    #[test]
    fn a_moment_that_finds_no_lane_in_use_makes_nothing_give_way() {
        let mut pace = a_wide_lane();
        assert_eq!(pace.observe(SLOTS, 1, LaneWork::default()), None);
        assert_eq!(pace.width().width, 12);
        assert!(!pace.gave_way());
        assert!(pace.observe(SLOTS, 2, ended(0)).is_some());
        assert!(pace.gave_way());
    }

    #[test]
    fn a_probe_widens_the_lane_only_until_the_first_answer() {
        let probes = LaneWork {
            probes: 1_000,
            ..LaneWork::default()
        };
        let mut pace = LanePace::default();
        pace.observe(
            SLOTS,
            0,
            LaneWork {
                probes: 3,
                ..probes
            },
        );
        assert_eq!(pace.width().width, SLOTS + 3);
        pace.observe(SLOTS, 1, ended(0));
        pace.observe(SLOTS, 1, probes);
        assert_eq!(pace.width().width, SLOTS);
    }

    #[test]
    fn a_lower_throttle_state_cuts_the_lane_at_once_and_a_higher_one_keeps_it() {
        let mut pace = a_wide_lane();
        // Light has two slots: a lane of ten places at most.
        pace.observe(2, 0, ended(0));
        assert_eq!(
            pace.width(),
            LaneWidth {
                width: 12,
                floor: 2,
                cap: 12
            }
        );
        pace.observe(SLOTS, 0, ended(0));
        assert_eq!(pace.width().width, SLOTS + 10, "Idle keeps the places");
        // Suspended has none.
        pace.observe(0, 0, ended(0));
        assert_eq!(pace.width().width, 0);
        pace.observe(SLOTS, 0, ended(0));
        assert_eq!(pace.width().width, SLOTS, "the lane grows again from there");
    }

    #[test]
    fn answers_before_the_first_look_halve_nothing_and_slow_the_growth() {
        let mut pace = LanePace::default();
        assert_eq!(pace.observe(SLOTS, 5, ended(0)), None);
        pace.observe(SLOTS, 5, ended(4 * SLOTS - 1));
        assert_eq!(
            pace.width().width,
            SLOTS,
            "four rounds of four are not over"
        );
        pace.observe(SLOTS, 5, ended(1));
        assert_eq!(pace.width().width, SLOTS + 1);
    }

    #[test]
    fn a_stage_with_fewer_slots_gets_the_lane_that_its_slots_allow() {
        let pace = a_wide_lane();
        assert_eq!(pace.extra_places(SLOTS), 20);
        assert_eq!(pace.extra_places(1), SMALL_TRANSFERS_PER_SLOT);
        assert_eq!(pace.extra_places(0), 0);
    }
}
