use std::sync::Arc;
use std::time::{Duration, Instant};

use vapor_shared::{ThrottleState, constants};

use crate::clock::{Clock, SystemClock};

// The sample types are shared contracts: `core/platform`'s metrics
// sampler produces them and the controller below consumes them.
// Re-exported here so existing `crate::throttle::…` paths keep working.
pub use vapor_shared::{ThermalPressure, ThrottleInputs};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ThrottleCause {
    IdleReady,
    OnBattery,
    LowPowerMode,
    ThermalPressure,
    SystemCpuLoad,
    VaporCpuLoad,
    NetworkErrors,
    NetworkThroughput,
    UserActivity,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ThrottleCaps {
    pub planner_workers: usize,
    pub hash_workers: usize,
    pub read_tokens: usize,
    pub upload_concurrency: usize,
    pub download_concurrency: usize,
    pub allow_reconcile: bool,
    pub allow_hashing: bool,
    pub allow_uploads: bool,
    pub allow_downloads: bool,
}

/// The Idle concurrency tier, derived once from the machine's
/// available parallelism: half the cores, clamped into
/// `[IDLE_CONCURRENCY_MIN, IDLE_CONCURRENCY_MAX]`. A
/// 16-core desktop drains at 8-wide while a small laptop keeps the
/// classic 4: the throttle ladder still collapses this whenever the
/// user is active, and `resourceLimits.concurrentTransfers` caps it
/// explicitly. A unit test takes the smallest tier, so the order of work in it
/// is the same on each machine.
pub fn idle_concurrency() -> usize {
    if cfg!(test) {
        return constants::engine::IDLE_CONCURRENCY_MIN;
    }
    static TIER: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    *TIER.get_or_init(|| {
        let cores = std::thread::available_parallelism()
            .map(|cores| cores.get())
            .unwrap_or(constants::engine::IDLE_CONCURRENCY_MIN);
        (cores / 2).clamp(
            constants::engine::IDLE_CONCURRENCY_MIN,
            constants::engine::IDLE_CONCURRENCY_MAX,
        )
    })
}

/// Read tokens scale at half the tier (floor at the classic 2): they
/// bound concurrent disk reads (hashing + reconcile), which saturate
/// well before the transfer tier does.
pub(crate) fn idle_read_tokens() -> usize {
    (idle_concurrency() / 2).max(constants::engine::IDLE_READ_TOKENS)
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ThrottleDecision {
    pub state: ThrottleState,
    /// The state of the host's conditions: every input except the
    /// daemon's own CPU, through the same dwell. Idle boost reads it,
    /// because boost is what lets that CPU go higher.
    pub host_state: ThrottleState,
    pub cause: ThrottleCause,
    /// The dwell holds `state` after its cause went: `reason` says
    /// why it held until a moment ago.
    pub held: bool,
    pub reason: String,
    pub caps: ThrottleCaps,
}

/// A state held through its minimum dwell. Dwell stops oscillating
/// samples from relaxing caps too eagerly, so only a relaxation waits:
/// the first state is always honoured, so boot settles to the right
/// tier at once, and an escalation (a more conservative state) applies
/// at once, because a thermally critical or low-power machine must
/// not wait out a dwell window at full caps.
#[derive(Clone, Copy, Debug, Default)]
struct DwellHold {
    state: Option<ThrottleState>,
    changed_at: Option<Instant>,
}

impl DwellHold {
    fn next(&mut self, selected: ThrottleState, now: Instant) -> ThrottleState {
        let next = match (self.state, self.changed_at) {
            (Some(prev), Some(changed_at)) => {
                let dwell = ThrottleController::min_dwell_for(prev);
                let within_dwell = now.saturating_duration_since(changed_at) < dwell;
                let is_relaxation = throttle_state_rank(selected) < throttle_state_rank(prev);
                if within_dwell && is_relaxation {
                    prev
                } else {
                    selected
                }
            }
            _ => selected,
        };
        if self.state != Some(next) {
            self.changed_at = Some(now);
        }
        self.state = Some(next);
        next
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct ThrottleCandidate {
    state: ThrottleState,
    cause: ThrottleCause,
    priority: u8,
}

/// Keeps the daemon's own CPU under its ceiling by measurement. A
/// sample above the ceiling cuts the widest concurrency cap in
/// proportion to the excess, and takes one worker at least; each
/// sample clearly below gives one back. The ceiling is then a limit
/// the daemon holds itself to, not only a scale for the caps.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct CpuRegulator {
    steps_down: usize,
}

impl CpuRegulator {
    /// Feeds one sample of the daemon's CPU share. `widest_cap` is the
    /// largest concurrency cap before regulation; one worker of each
    /// kind always stays.
    pub fn observe(&mut self, own_cpu_percent: u8, ceiling_percent: u8, widest_cap: usize) {
        if own_cpu_percent > ceiling_percent {
            if !self.exhausted(widest_cap) {
                // The CPU of the sample came from the cap that held:
                // keep the share of it that the ceiling allows. One
                // worker a sample would leave a wide cap above the
                // ceiling for as many seconds as it has workers.
                let current = widest_cap - self.steps_down;
                let allowed = current * usize::from(ceiling_percent) / usize::from(own_cpu_percent);
                self.steps_down = widest_cap - allowed.clamp(1, current - 1);
            }
        } else if u16::from(own_cpu_percent) * 4 <= u16::from(ceiling_percent) * 3 {
            // Below three quarters of the ceiling: room to give back.
            // The band in between holds, so the caps do not flap.
            self.steps_down = self.steps_down.saturating_sub(1);
        }
        // The steps stay when a throttle state narrows the caps, so the
        // state that relaxes gets back no more than the regulator left.
    }

    /// The cap after regulation. A zero stays zero.
    pub fn apply(&self, cap: usize) -> usize {
        if cap == 0 {
            0
        } else {
            cap.saturating_sub(self.steps_down).max(1)
        }
    }

    pub fn steps_down(&self) -> usize {
        self.steps_down
    }

    /// No worker is left to take: every cap is at one.
    pub fn exhausted(&self, widest_cap: usize) -> bool {
        self.steps_down >= widest_cap.saturating_sub(1)
    }
}

#[derive(Clone, Debug)]
pub struct ThrottleController {
    sample_interval: Duration,
    clock: Arc<dyn Clock>,
    published: DwellHold,
    host: DwellHold,
    /// Why the published state holds: the cause of the last sample
    /// that chose that state, and its reason in the past tense. A state
    /// that the dwell holds gives this reason, never the reason of the
    /// state that comes next.
    standing: Option<(ThrottleCause, String)>,
    /// The ceiling the daemon's own CPU is above although every
    /// concurrency cap is already at one; `None` while regulation
    /// keeps it under.
    vapor_cpu_ceiling_exceeded: Option<u8>,
    /// What the link carries in its slower direction; `None` while
    /// nothing is known about it.
    link_capacity_kbps: Option<u32>,
    /// A first sync runs at full speed, so a user at the device slows
    /// nothing down.
    first_sync_runs: bool,
}

impl Default for ThrottleController {
    fn default() -> Self {
        Self::new()
    }
}

impl ThrottleController {
    pub fn new() -> Self {
        Self::with_clock(Arc::new(SystemClock))
    }

    pub fn with_clock(clock: Arc<dyn Clock>) -> Self {
        Self {
            sample_interval: Duration::from_millis(
                constants::engine::THROTTLE_SAMPLE_INTERVAL_MILLIS,
            ),
            clock,
            published: DwellHold::default(),
            host: DwellHold::default(),
            standing: None,
            vapor_cpu_ceiling_exceeded: None,
            link_capacity_kbps: None,
            first_sync_runs: false,
        }
    }

    /// Whether a first sync runs at full speed. Everything but the user at
    /// the device slows it down as any other sync.
    pub fn set_first_sync_runs(&mut self, runs: bool) {
        self.first_sync_runs = runs;
    }

    pub fn first_sync_runs(&self) -> bool {
        self.first_sync_runs
    }

    /// The capacity of the link in its slower direction, from the
    /// daemon's own estimate.
    pub fn set_link_capacity_kbps(&mut self, kbps: Option<u32>) {
        self.link_capacity_kbps = kbps;
    }

    /// Tells the controller that the daemon's own CPU is above its
    /// ceiling with nothing left to regulate (`Some(ceiling)`), or back
    /// under it (`None`).
    pub fn set_vapor_cpu_ceiling_exceeded(&mut self, ceiling_percent: Option<u8>) {
        self.vapor_cpu_ceiling_exceeded = ceiling_percent;
    }

    pub fn sample_interval(&self) -> Duration {
        self.sample_interval
    }

    /// Returns the minimum dwell time the controller will hold the given
    /// state before allowing a transition.
    pub fn min_dwell_for(state: ThrottleState) -> Duration {
        match state {
            ThrottleState::Idle => Duration::ZERO,
            ThrottleState::Light => Duration::from_secs(constants::engine::MIN_DWELL_LIGHT_SECONDS),
            ThrottleState::Throttled => {
                Duration::from_secs(constants::engine::MIN_DWELL_THROTTLED_SECONDS)
            }
            ThrottleState::Suspended => {
                Duration::from_secs(constants::engine::MIN_DWELL_SUSPENDED_SECONDS)
            }
        }
    }

    pub fn evaluate(&mut self, inputs: ThrottleInputs) -> ThrottleDecision {
        let mut host = ThrottleCandidate {
            state: ThrottleState::Idle,
            cause: ThrottleCause::IdleReady,
            priority: 0,
        };

        self.consider(&mut host, self.low_power_candidate(inputs));
        self.consider(&mut host, self.thermal_candidate(inputs));
        self.consider(&mut host, self.system_cpu_candidate(inputs));
        self.consider(&mut host, self.user_activity_candidate(inputs));
        self.consider(&mut host, self.network_error_candidate(inputs));
        self.consider(&mut host, self.link_capacity_candidate());
        self.consider(&mut host, self.battery_candidate(inputs));

        let mut selected = host;
        self.consider(&mut selected, self.vapor_cpu_candidate());

        // The published state and the host state each hold through
        // the minimum dwell on their own, so a sample that oscillates
        // flips neither more than once per dwell window.
        let now_inst = self.clock.now();
        let next_state = self.published.next(selected.state, now_inst);
        let host_state = self.host.next(host.state, now_inst);

        // A reason belongs to the state it comes with. A state that the
        // dwell holds was chosen for a cause that is gone, so it gives
        // that cause in the past tense and says that it holds a moment
        // longer.
        let held = next_state != selected.state;
        let (cause, reason) = if !held {
            self.standing = Some((
                selected.cause,
                self.describe_reason(selected.cause, inputs, Tense::Past),
            ));
            (
                selected.cause,
                self.describe_reason(selected.cause, inputs, Tense::Present),
            )
        } else {
            let (cause, past) = self.standing.clone().unwrap_or_else(|| {
                (
                    selected.cause,
                    self.describe_reason(selected.cause, inputs, Tense::Past),
                )
            });
            (cause, format!("{past}; held for a few more seconds"))
        };

        let caps = self.caps_for(next_state);
        ThrottleDecision {
            state: next_state,
            host_state,
            cause,
            held,
            reason,
            caps,
        }
    }

    pub fn caps_for(&self, state: ThrottleState) -> ThrottleCaps {
        match state {
            ThrottleState::Idle => ThrottleCaps {
                planner_workers: idle_concurrency(),
                hash_workers: idle_concurrency(),
                read_tokens: idle_read_tokens(),
                upload_concurrency: idle_concurrency(),
                download_concurrency: idle_concurrency(),
                allow_reconcile: true,
                allow_hashing: true,
                allow_uploads: true,
                allow_downloads: true,
            },
            ThrottleState::Light => ThrottleCaps {
                planner_workers: constants::engine::LIGHT_PLANNER_WORKERS,
                hash_workers: constants::engine::LIGHT_HASH_WORKERS,
                read_tokens: constants::engine::LIGHT_READ_TOKENS,
                upload_concurrency: constants::engine::LIGHT_UPLOAD_CONCURRENCY,
                download_concurrency: constants::engine::LIGHT_DOWNLOAD_CONCURRENCY,
                allow_reconcile: true,
                allow_hashing: true,
                allow_uploads: true,
                allow_downloads: true,
            },
            ThrottleState::Throttled => ThrottleCaps {
                planner_workers: constants::engine::THROTTLED_PLANNER_WORKERS,
                hash_workers: constants::engine::THROTTLED_HASH_WORKERS,
                read_tokens: constants::engine::THROTTLED_READ_TOKENS,
                upload_concurrency: constants::engine::THROTTLED_UPLOAD_CONCURRENCY,
                download_concurrency: constants::engine::THROTTLED_DOWNLOAD_CONCURRENCY,
                allow_reconcile: true,
                allow_hashing: true,
                allow_uploads: true,
                allow_downloads: true,
            },
            ThrottleState::Suspended => ThrottleCaps {
                planner_workers: 0,
                hash_workers: 0,
                read_tokens: 0,
                upload_concurrency: 0,
                download_concurrency: 0,
                allow_reconcile: false,
                allow_hashing: false,
                allow_uploads: false,
                allow_downloads: false,
            },
        }
    }

    fn consider(&self, current: &mut ThrottleCandidate, candidate: Option<ThrottleCandidate>) {
        let Some(candidate) = candidate else {
            return;
        };

        if throttle_state_rank(candidate.state) > throttle_state_rank(current.state)
            || (candidate.state == current.state && candidate.priority > current.priority)
        {
            *current = candidate;
        }
    }

    /// A user can leave Low Power Mode on for good, so it slows sync
    /// down and never stops it.
    fn low_power_candidate(&self, inputs: ThrottleInputs) -> Option<ThrottleCandidate> {
        inputs.low_power_mode.then_some(ThrottleCandidate {
            state: ThrottleState::Throttled,
            cause: ThrottleCause::LowPowerMode,
            priority: 100,
        })
    }

    fn thermal_candidate(&self, inputs: ThrottleInputs) -> Option<ThrottleCandidate> {
        let state = match inputs.thermal_pressure {
            ThermalPressure::Nominal => return None,
            ThermalPressure::Fair => ThrottleState::Light,
            ThermalPressure::Serious => ThrottleState::Throttled,
            ThermalPressure::Critical => ThrottleState::Suspended,
        };

        Some(ThrottleCandidate {
            state,
            cause: ThrottleCause::ThermalPressure,
            priority: 95,
        })
    }

    /// How busy the device is: the load of the rest of the device. The
    /// daemon's own CPU has its own measured ceiling; counted here too,
    /// it would throttle the daemon for the load that its ceiling
    /// allows.
    fn system_cpu_candidate(&self, inputs: ThrottleInputs) -> Option<ThrottleCandidate> {
        let other_cpu = other_cpu_percent(inputs);
        let state = if other_cpu >= constants::engine::THROTTLED_SYSTEM_CPU_PERCENT {
            ThrottleState::Throttled
        } else if other_cpu >= constants::engine::LIGHT_SYSTEM_CPU_PERCENT {
            ThrottleState::Light
        } else {
            return None;
        };

        Some(ThrottleCandidate {
            state,
            cause: ThrottleCause::SystemCpuLoad,
            priority: 90,
        })
    }

    /// The measured ceiling normally holds the daemon's CPU by taking
    /// workers away. When none is left to take and the CPU is still
    /// above the ceiling, the state itself steps down.
    fn vapor_cpu_candidate(&self) -> Option<ThrottleCandidate> {
        self.vapor_cpu_ceiling_exceeded.map(|_| ThrottleCandidate {
            state: ThrottleState::Throttled,
            cause: ThrottleCause::VaporCpuLoad,
            priority: 85,
        })
    }

    fn user_activity_candidate(&self, inputs: ThrottleInputs) -> Option<ThrottleCandidate> {
        (inputs.user_active && !self.first_sync_runs).then_some(ThrottleCandidate {
            state: ThrottleState::Throttled,
            cause: ThrottleCause::UserActivity,
            priority: 70,
        })
    }

    fn network_error_candidate(&self, inputs: ThrottleInputs) -> Option<ThrottleCandidate> {
        let state = if inputs.network_error_rate_percent
            >= constants::engine::THROTTLED_NETWORK_ERROR_RATE_PERCENT
        {
            ThrottleState::Throttled
        } else if inputs.network_error_rate_percent
            >= constants::engine::LIGHT_NETWORK_ERROR_RATE_PERCENT
        {
            ThrottleState::Light
        } else {
            return None;
        };

        Some(ThrottleCandidate {
            state,
            cause: ThrottleCause::NetworkErrors,
            priority: 60,
        })
    }

    fn link_capacity_candidate(&self) -> Option<ThrottleCandidate> {
        let capacity = self.link_capacity_kbps?;
        let state = if capacity <= constants::engine::THROTTLED_LINK_CAPACITY_KBPS {
            ThrottleState::Throttled
        } else if capacity <= constants::engine::LIGHT_LINK_CAPACITY_KBPS {
            ThrottleState::Light
        } else {
            return None;
        };

        Some(ThrottleCandidate {
            state,
            cause: ThrottleCause::NetworkThroughput,
            priority: 50,
        })
    }

    fn battery_candidate(&self, inputs: ThrottleInputs) -> Option<ThrottleCandidate> {
        inputs.on_battery.then_some(ThrottleCandidate {
            state: ThrottleState::Light,
            cause: ThrottleCause::OnBattery,
            priority: 40,
        })
    }

    fn describe_reason(
        &self,
        cause: ThrottleCause,
        inputs: ThrottleInputs,
        tense: Tense,
    ) -> String {
        let (is, carries) = match tense {
            Tense::Present => ("is", "carries"),
            Tense::Past => ("was", "carried"),
        };
        match cause {
            ThrottleCause::IdleReady if self.first_sync_runs => match tense {
                Tense::Present => "the first sync runs at full speed".to_string(),
                Tense::Past => "the first sync ran at full speed".to_string(),
            },
            ThrottleCause::IdleReady => match tense {
                Tense::Present => "idle, plugged in, and cool".to_string(),
                Tense::Past => "the device was idle, plugged in, and cool".to_string(),
            },
            ThrottleCause::OnBattery => match tense {
                Tense::Present => "running on battery power".to_string(),
                Tense::Past => "the device was on battery power".to_string(),
            },
            ThrottleCause::LowPowerMode => format!("low power mode {is} enabled"),
            ThrottleCause::ThermalPressure => {
                format!("thermal pressure {is} {}", inputs.thermal_pressure.label())
            }
            ThrottleCause::SystemCpuLoad => {
                let other_cpu = other_cpu_percent(inputs);
                let threshold = if other_cpu >= constants::engine::THROTTLED_SYSTEM_CPU_PERCENT {
                    constants::engine::THROTTLED_SYSTEM_CPU_PERCENT
                } else {
                    constants::engine::LIGHT_SYSTEM_CPU_PERCENT
                };
                format!("the CPU load outside Vapor {is} {other_cpu}%, at or above {threshold}%")
            }
            ThrottleCause::VaporCpuLoad => match self.vapor_cpu_ceiling_exceeded {
                Some(ceiling) => format!(
                    "Vapor CPU load {is} {}%, above its ceiling of {ceiling}%",
                    inputs.vapor_cpu_load_percent
                ),
                None => format!("Vapor CPU load {is} {}%", inputs.vapor_cpu_load_percent),
            },
            ThrottleCause::NetworkErrors => {
                format!(
                    "network error rate {is} {}%",
                    inputs.network_error_rate_percent
                )
            }
            ThrottleCause::NetworkThroughput => format!(
                "the network link {carries} {} kbit/s",
                self.link_capacity_kbps.unwrap_or_default()
            ),
            ThrottleCause::UserActivity => format!("user activity {is} active"),
        }
    }
}

/// A reason says why a state holds now, or, for a state that the dwell
/// holds, why it held until a moment ago.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Tense {
    Present,
    Past,
}

fn throttle_state_rank(state: ThrottleState) -> u8 {
    match state {
        ThrottleState::Idle => 0,
        ThrottleState::Light => 1,
        ThrottleState::Throttled => 2,
        ThrottleState::Suspended => 3,
    }
}

/// The CPU load of everything on the device but the daemon. The two
/// figures are not read at the same instant, so the daemon's own can be
/// above the system's.
fn other_cpu_percent(inputs: ThrottleInputs) -> u8 {
    inputs
        .system_cpu_load_percent
        .saturating_sub(inputs.vapor_cpu_load_percent)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_first_sync_at_full_speed_is_slowed_by_everything_but_the_user() {
        let typing = ThrottleInputs {
            user_active: true,
            ..ThrottleInputs::default()
        };
        let mut controller = ThrottleController::default();
        let before = controller.evaluate(typing);
        assert_eq!(before.cause, ThrottleCause::UserActivity);
        let judged = |change: fn(&mut ThrottleInputs)| {
            let mut controller = ThrottleController::default();
            controller.set_first_sync_runs(true);
            let mut inputs = typing;
            change(&mut inputs);
            let decision = controller.evaluate(inputs);
            (decision.state, decision.cause, decision.reason)
        };
        let (state, _, reason) = judged(|_| {});
        assert_eq!(state, ThrottleState::Idle);
        assert_eq!(reason, "the first sync runs at full speed");
        let slowed: [(fn(&mut ThrottleInputs), _, _); 6] = [
            (
                |i| i.on_battery = true,
                ThrottleState::Light,
                ThrottleCause::OnBattery,
            ),
            (
                |i| i.low_power_mode = true,
                ThrottleState::Throttled,
                ThrottleCause::LowPowerMode,
            ),
            (
                |i| i.thermal_pressure = ThermalPressure::Serious,
                ThrottleState::Throttled,
                ThrottleCause::ThermalPressure,
            ),
            (
                |i| i.thermal_pressure = ThermalPressure::Critical,
                ThrottleState::Suspended,
                ThrottleCause::ThermalPressure,
            ),
            (
                |i| i.system_cpu_load_percent = 70,
                ThrottleState::Throttled,
                ThrottleCause::SystemCpuLoad,
            ),
            (
                |i| i.network_error_rate_percent = 50,
                ThrottleState::Throttled,
                ThrottleCause::NetworkErrors,
            ),
        ];
        for (change, state, cause) in slowed {
            let judged = judged(change);
            assert_eq!((judged.0, judged.1), (state, cause), "{}", judged.2);
        }
    }

    #[test]
    fn controller_samples_on_one_second_cadence() {
        let controller = ThrottleController::default();
        assert_eq!(controller.sample_interval(), Duration::from_secs(1));
    }

    #[test]
    fn idle_plugged_cool_inputs_enter_idle_with_full_caps() {
        let mut controller = ThrottleController::default();

        let decision = controller.evaluate(ThrottleInputs::default());

        assert_eq!(decision.state, ThrottleState::Idle);
        assert_eq!(decision.cause, ThrottleCause::IdleReady);
        assert_eq!(decision.reason, "idle, plugged in, and cool");
        let tier = idle_concurrency();
        assert!(
            (constants::engine::IDLE_CONCURRENCY_MIN..=constants::engine::IDLE_CONCURRENCY_MAX)
                .contains(&tier),
            "the derived tier must respect its bounds, got {tier}"
        );
        assert_eq!(decision.caps.planner_workers, tier);
        assert_eq!(decision.caps.hash_workers, tier);
        assert_eq!(decision.caps.read_tokens, idle_read_tokens());
        assert_eq!(decision.caps.upload_concurrency, tier);
        assert_eq!(decision.caps.download_concurrency, tier);
        assert!(decision.caps.allow_reconcile);
        assert!(decision.caps.allow_hashing);
        assert!(decision.caps.allow_uploads);
    }

    #[test]
    fn battery_power_prevents_idle() {
        let mut controller = ThrottleController::default();
        let decision = controller.evaluate(ThrottleInputs {
            on_battery: true,
            ..ThrottleInputs::default()
        });

        assert_eq!(decision.state, ThrottleState::Light);
        assert_eq!(decision.cause, ThrottleCause::OnBattery);
        assert_eq!(decision.reason, "running on battery power");
        assert_eq!(decision.caps.upload_concurrency, 2);
        assert!(
            decision.caps.allow_reconcile,
            "battery power slows a scan down and does not hold it"
        );
    }

    #[test]
    fn active_user_inputs_downshift_to_throttled() {
        let mut controller = ThrottleController::default();
        let decision = controller.evaluate(ThrottleInputs {
            user_active: true,
            ..ThrottleInputs::default()
        });

        assert_eq!(decision.state, ThrottleState::Throttled);
        assert_eq!(decision.cause, ThrottleCause::UserActivity);
        assert_eq!(decision.reason, "user activity is active");
        assert_eq!(decision.caps.planner_workers, 1);
        assert_eq!(decision.caps.upload_concurrency, 1);
    }

    #[test]
    fn fair_thermal_pressure_enters_light_state() {
        let mut controller = ThrottleController::default();
        let decision = controller.evaluate(ThrottleInputs {
            thermal_pressure: ThermalPressure::Fair,
            ..ThrottleInputs::default()
        });

        assert_eq!(decision.state, ThrottleState::Light);
        assert_eq!(decision.cause, ThrottleCause::ThermalPressure);
        assert_eq!(decision.reason, "thermal pressure is fair");
    }

    #[test]
    fn serious_thermal_pressure_beats_battery_light_signal() {
        let mut controller = ThrottleController::default();
        let decision = controller.evaluate(ThrottleInputs {
            on_battery: true,
            thermal_pressure: ThermalPressure::Serious,
            ..ThrottleInputs::default()
        });

        assert_eq!(decision.state, ThrottleState::Throttled);
        assert_eq!(decision.cause, ThrottleCause::ThermalPressure);
        assert_eq!(decision.reason, "thermal pressure is serious");
    }

    #[test]
    fn low_power_mode_slows_sync_down_and_does_not_stop_it() {
        let mut controller = ThrottleController::default();
        let decision = controller.evaluate(ThrottleInputs {
            low_power_mode: true,
            on_battery: true,
            ..ThrottleInputs::default()
        });

        assert_eq!(decision.state, ThrottleState::Throttled);
        assert_eq!(decision.cause, ThrottleCause::LowPowerMode);
        assert_eq!(decision.reason, "low power mode is enabled");
        assert!(decision.caps.allow_hashing);
        assert!(decision.caps.allow_uploads);
        assert!(decision.caps.allow_downloads);
        assert!(decision.caps.allow_reconcile);
        assert_eq!(decision.caps.upload_concurrency, 1);
    }

    #[test]
    fn only_critical_thermal_pressure_suspends() {
        // Every other input, at its worst and all at once, slows sync
        // down. A device that is about to overheat is the one case
        // where the daemon stops.
        let mut controller = ThrottleController::default();
        let worst_without_heat = ThrottleInputs {
            on_battery: true,
            low_power_mode: true,
            thermal_pressure: ThermalPressure::Serious,
            system_cpu_load_percent: 100,
            vapor_cpu_load_percent: 100,
            network_error_rate_percent: 100,
            user_active: true,
            ..ThrottleInputs::default()
        };
        controller.set_vapor_cpu_ceiling_exceeded(Some(15));
        controller.set_link_capacity_kbps(Some(1));
        let decision = controller.evaluate(worst_without_heat);
        assert_eq!(decision.state, ThrottleState::Throttled);
        assert!(decision.caps.allow_uploads);
        assert!(decision.caps.allow_reconcile);

        let decision = controller.evaluate(ThrottleInputs {
            thermal_pressure: ThermalPressure::Critical,
            ..ThrottleInputs::default()
        });
        assert_eq!(decision.state, ThrottleState::Suspended);
        assert_eq!(decision.cause, ThrottleCause::ThermalPressure);
        assert!(!decision.caps.allow_hashing);
        assert!(!decision.caps.allow_uploads);
        assert!(!decision.caps.allow_reconcile);
        assert_eq!(decision.caps.planner_workers, 0);
        assert_eq!(decision.caps.upload_concurrency, 0);
    }

    #[test]
    fn system_cpu_at_its_highest_gives_throttled() {
        let mut controller = ThrottleController::default();
        let decision = controller.evaluate(ThrottleInputs {
            system_cpu_load_percent: 90,
            vapor_cpu_load_percent: 0,
            ..ThrottleInputs::default()
        });

        assert_eq!(decision.state, ThrottleState::Throttled);
        assert_eq!(decision.cause, ThrottleCause::SystemCpuLoad);
        assert_eq!(
            decision.reason,
            "the CPU load outside Vapor is 90%, at or above 60%"
        );
    }

    #[test]
    fn the_cpu_thresholds_read_the_load_outside_vapor() {
        let state_for = |system_cpu_load_percent, vapor_cpu_load_percent| {
            ThrottleController::default().evaluate(ThrottleInputs {
                system_cpu_load_percent,
                vapor_cpu_load_percent,
                ..ThrottleInputs::default()
            })
        };

        // Vapor's own load is held by its ceiling, not by these.
        let boosted = state_for(45, 40);
        assert_eq!(boosted.state, ThrottleState::Idle);
        assert_eq!(boosted.host_state, ThrottleState::Idle);

        let busy = state_for(45, 5);
        assert_eq!(busy.state, ThrottleState::Light);
        assert_eq!(busy.host_state, ThrottleState::Light);
        assert_eq!(
            busy.reason,
            "the CPU load outside Vapor is 40%, at or above 35%"
        );

        let busier = state_for(70, 5);
        assert_eq!(busier.state, ThrottleState::Throttled);
        assert_eq!(
            busier.reason,
            "the CPU load outside Vapor is 65%, at or above 60%"
        );

        // The two figures are read at different instants: the daemon's
        // own can be above the system's, and that is no load at all.
        let skewed = state_for(10, 30);
        assert_eq!(skewed.state, ThrottleState::Idle);
        assert_eq!(skewed.host_state, ThrottleState::Idle);
    }

    #[test]
    fn own_cpu_beyond_regulation_gives_throttled_and_names_the_ceiling() {
        let mut controller = ThrottleController::default();
        let busy = ThrottleInputs {
            vapor_cpu_load_percent: 40,
            ..ThrottleInputs::default()
        };
        // Regulation still has workers to take: the state stays.
        assert_eq!(controller.evaluate(busy).state, ThrottleState::Idle);

        controller.set_vapor_cpu_ceiling_exceeded(Some(15));
        let decision = controller.evaluate(busy);
        assert_eq!(decision.state, ThrottleState::Throttled);
        assert_eq!(decision.cause, ThrottleCause::VaporCpuLoad);
        assert_eq!(
            decision.reason,
            "Vapor CPU load is 40%, above its ceiling of 15%"
        );
    }

    #[test]
    fn the_host_state_leaves_out_the_daemons_own_cpu_and_keeps_every_other_input() {
        let mut controller = ThrottleController::default();
        controller.set_vapor_cpu_ceiling_exceeded(Some(15));
        let busy = ThrottleInputs {
            vapor_cpu_load_percent: 40,
            ..ThrottleInputs::default()
        };

        let decision = controller.evaluate(busy);
        assert_eq!(decision.state, ThrottleState::Throttled);
        assert_eq!(decision.host_state, ThrottleState::Idle);

        // Each input but the own CPU, alone: the host state of a daemon
        // over its ceiling is the state that a daemon under it gets.
        type Setup = fn(&mut ThrottleController, &mut ThrottleInputs);
        let cases: [(&str, Setup, ThrottleState); 13] = [
            (
                "low power",
                |_, i| i.low_power_mode = true,
                ThrottleState::Throttled,
            ),
            (
                "fair heat",
                |_, i| i.thermal_pressure = ThermalPressure::Fair,
                ThrottleState::Light,
            ),
            (
                "serious heat",
                |_, i| i.thermal_pressure = ThermalPressure::Serious,
                ThrottleState::Throttled,
            ),
            (
                "critical heat",
                |_, i| i.thermal_pressure = ThermalPressure::Critical,
                ThrottleState::Suspended,
            ),
            (
                "other CPU at 35%",
                |_, i| i.system_cpu_load_percent = 75,
                ThrottleState::Light,
            ),
            (
                "other CPU at 60%",
                |_, i| i.system_cpu_load_percent = 100,
                ThrottleState::Throttled,
            ),
            (
                "some network errors",
                |_, i| {
                    i.network_error_rate_percent =
                        constants::engine::LIGHT_NETWORK_ERROR_RATE_PERCENT
                },
                ThrottleState::Light,
            ),
            (
                "many network errors",
                |_, i| {
                    i.network_error_rate_percent =
                        constants::engine::THROTTLED_NETWORK_ERROR_RATE_PERCENT
                },
                ThrottleState::Throttled,
            ),
            (
                "slow link",
                |c, _| c.set_link_capacity_kbps(Some(constants::engine::LIGHT_LINK_CAPACITY_KBPS)),
                ThrottleState::Light,
            ),
            (
                "very slow link",
                |c, _| {
                    c.set_link_capacity_kbps(Some(constants::engine::THROTTLED_LINK_CAPACITY_KBPS))
                },
                ThrottleState::Throttled,
            ),
            ("battery", |_, i| i.on_battery = true, ThrottleState::Light),
            (
                "user",
                |_, i| i.user_active = true,
                ThrottleState::Throttled,
            ),
            ("nothing", |_, _| {}, ThrottleState::Idle),
        ];
        for (name, setup, expected) in cases {
            let mut over = ThrottleController::default();
            over.set_vapor_cpu_ceiling_exceeded(Some(15));
            let mut under = ThrottleController::default();
            let mut inputs = busy;
            setup(&mut over, &mut inputs);
            setup(&mut under, &mut inputs);

            let over = over.evaluate(inputs);
            let under = under.evaluate(inputs);
            assert_eq!(
                under.state, expected,
                "{name}: the state with the own CPU under its ceiling"
            );
            assert_eq!(
                over.host_state, expected,
                "{name}: the host state with the own CPU over its ceiling"
            );
            let published = if expected == ThrottleState::Suspended {
                ThrottleState::Suspended
            } else {
                ThrottleState::Throttled
            };
            assert_eq!(over.state, published, "{name}: the published state");
        }

        let user_active = controller.evaluate(ThrottleInputs {
            user_active: true,
            ..busy
        });
        assert_eq!(user_active.host_state, ThrottleState::Throttled);
        assert_eq!(
            user_active.cause,
            ThrottleCause::VaporCpuLoad,
            "the cause names the own CPU, and the host state still sees the user"
        );
    }

    #[test]
    fn the_host_state_holds_through_its_own_dwell() {
        use crate::clock::ManualClock;

        let clock = Arc::new(ManualClock::at_now());
        let mut controller = ThrottleController::with_clock(clock.clone());
        controller.set_vapor_cpu_ceiling_exceeded(Some(15));
        let busy = ThrottleInputs {
            vapor_cpu_load_percent: 40,
            ..ThrottleInputs::default()
        };

        let typing = controller.evaluate(ThrottleInputs {
            user_active: true,
            ..busy
        });
        assert_eq!(typing.host_state, ThrottleState::Throttled);

        // The user stops; the own CPU holds the published state.
        clock.advance(Duration::from_secs(1));
        let held = controller.evaluate(busy);
        assert_eq!(held.state, ThrottleState::Throttled);
        assert_eq!(
            held.host_state,
            ThrottleState::Throttled,
            "a relaxation of the host waits out the dwell"
        );

        clock.advance(Duration::from_secs(
            constants::engine::MIN_DWELL_THROTTLED_SECONDS,
        ));
        let relaxed = controller.evaluate(busy);
        assert_eq!(relaxed.state, ThrottleState::Throttled);
        assert_eq!(relaxed.host_state, ThrottleState::Idle);

        // An escalation of the host passes at once.
        clock.advance(Duration::from_millis(500));
        let hot = controller.evaluate(ThrottleInputs {
            thermal_pressure: ThermalPressure::Serious,
            ..busy
        });
        assert_eq!(hot.host_state, ThrottleState::Throttled);
    }

    #[test]
    fn the_cpu_regulator_cuts_to_the_share_of_the_ceiling_and_gives_back_one_a_sample() {
        let mut regulator = CpuRegulator::default();
        assert_eq!(regulator.apply(8), 8);

        // Twice the ceiling: half the workers go in one sample.
        regulator.observe(30, 15, 8);
        assert_eq!(regulator.apply(8), 4);
        assert_eq!(regulator.apply(0), 0, "a suspended zero stays zero");
        assert_eq!(regulator.apply(1), 1);

        // Just above the ceiling: one worker still goes.
        regulator.observe(16, 15, 8);
        assert_eq!(regulator.apply(8), 3);

        // Between three quarters of the ceiling and the ceiling: hold.
        regulator.observe(13, 15, 8);
        assert_eq!(regulator.apply(8), 3);

        // Clearly below: one worker back a sample, up to the full cap.
        for expected in [4, 5, 6, 7, 8, 8] {
            regulator.observe(5, 15, 8);
            assert_eq!(regulator.apply(8), expected);
        }
        assert!(!regulator.exhausted(8));

        // A throttle state narrows the caps: the steps stay, and the
        // wider state comes back with the same workers less.
        regulator.observe(30, 15, 8);
        regulator.observe(50, 15, 1);
        assert_eq!(regulator.steps_down(), 4);
        regulator.observe(2, 15, 1);
        assert_eq!(regulator.apply(8), 5);
    }

    #[test]
    fn a_sample_over_the_ceiling_takes_a_worker_or_more_and_never_the_last() {
        for ceiling in [5u8, 15, 50, 90] {
            for widest in 1..=32usize {
                for steps_down in 0..widest {
                    for own in ceiling.saturating_add(1)..=100 {
                        let mut regulator = CpuRegulator { steps_down };
                        let before = regulator.apply(widest);
                        regulator.observe(own, ceiling, widest);
                        let after = regulator.apply(widest);
                        assert!(
                            after >= 1 && (after < before || before == 1),
                            "{own}% over {ceiling}% at {before} of {widest}: {after}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn from_the_widest_cap_at_twice_the_ceiling_one_sample_leaves_half_or_less() {
        for ceiling in [5u8, 15, 50] {
            for widest in 2..=32usize {
                let mut regulator = CpuRegulator::default();
                regulator.observe(ceiling * 2, ceiling, widest);
                let left = regulator.apply(widest);
                assert!(left * 2 <= widest, "{left} of {widest} at {ceiling}%");
            }
        }
    }

    #[test]
    fn one_worker_stays_at_ten_times_the_ceiling() {
        for (own, ceiling) in [(50u8, 5u8), (100, 10)] {
            for widest in 1..=32usize {
                let mut regulator = CpuRegulator::default();
                for _ in 0..widest {
                    regulator.observe(own, ceiling, widest);
                    assert!(regulator.apply(widest) >= 1, "{widest}");
                }
                assert_eq!(regulator.apply(widest), 1, "{widest}");
                assert!(regulator.exhausted(widest), "{widest}");
            }
        }
    }

    /// How many samples a model daemon spends above its ceiling with
    /// workers left to take, from the widest cap. Its CPU follows its
    /// workers, at `cost` percent each, up to the whole device.
    fn samples_over(widest: usize, ceiling: u8, cost: f64) -> usize {
        let mut regulator = CpuRegulator::default();
        let mut over = 0;
        loop {
            let cap = regulator.apply(widest);
            let own = (cap as f64 * cost).round().min(100.0) as u8;
            if own <= ceiling || cap == 1 {
                return over;
            }
            over += 1;
            regulator.observe(own, ceiling, widest);
        }
    }

    #[test]
    fn when_the_cpu_follows_the_workers_the_excess_lasts_two_samples_at_most() {
        for ceiling in [15u8, 50] {
            for widest in 2..=32usize {
                for twentieths in 1..=2_000u32 {
                    let cost = f64::from(twentieths) / 20.0;
                    let load = widest as f64 * cost;
                    if load <= f64::from(ceiling) || load > 100.0 {
                        continue;
                    }
                    let over = samples_over(widest, ceiling, cost);
                    assert!(
                        over <= 2,
                        "{over} samples at {cost}% a worker, {widest} wide, over {ceiling}%"
                    );
                }
            }
        }
    }

    #[test]
    fn a_saturated_cpu_at_least_halves_a_wide_cap_each_sample() {
        // The device is full, so the reading hides how far over the
        // ceiling the work is: one worker alone takes 60% here. The
        // boosted tier of a 4-wide host is 12 workers, of an 8-wide
        // host 26.
        assert_eq!(samples_over(12, 50, 60.0), 3);
        assert_eq!(samples_over(26, 50, 60.0), 4);
        // Two workers over the ceiling, one under it.
        assert_eq!(samples_over(12, 50, 30.0), 3);
        assert_eq!(samples_over(26, 50, 30.0), 4);
    }

    #[test]
    fn a_steady_load_that_needs_half_the_workers_settles_in_a_band_of_one() {
        for ceiling in [15u8, 50] {
            for widest in [4usize, 8, 12, 26] {
                let half = widest / 2;
                // Half the workers hold the ceiling.
                let cost = f64::from(ceiling) / half as f64;
                let mut regulator = CpuRegulator::default();
                let mut caps = Vec::new();
                for sample in 0..60 {
                    let cap = regulator.apply(widest);
                    if sample >= 5 {
                        caps.push(cap);
                    }
                    let own = (cap as f64 * cost).round().min(100.0) as u8;
                    regulator.observe(own, ceiling, widest);
                }
                let low = *caps.iter().min().unwrap();
                let high = *caps.iter().max().unwrap();
                assert!(high - low <= 1, "{low}..={high} of {widest} at {ceiling}%");
                assert!(
                    (half - 1..=half).contains(&low),
                    "{low} of {widest} at {ceiling}%"
                );
            }
        }
    }

    #[test]
    fn network_errors_downshift_without_forcing_suspension() {
        let mut controller = ThrottleController::default();
        let decision = controller.evaluate(ThrottleInputs {
            network_error_rate_percent: 30,
            ..ThrottleInputs::default()
        });

        assert_eq!(decision.state, ThrottleState::Throttled);
        assert_eq!(decision.cause, ThrottleCause::NetworkErrors);
        assert_eq!(decision.reason, "network error rate is 30%");
    }

    #[test]
    fn a_slow_link_affects_the_state_only_when_its_capacity_is_known() {
        let mut controller = ThrottleController::default();
        let unknown = controller.evaluate(ThrottleInputs::default());
        controller.set_link_capacity_kbps(Some(100));
        let constrained = controller.evaluate(ThrottleInputs::default());

        assert_eq!(unknown.state, ThrottleState::Idle);
        assert_eq!(constrained.state, ThrottleState::Throttled);
        assert_eq!(constrained.cause, ThrottleCause::NetworkThroughput);
        assert_eq!(constrained.reason, "the network link carries 100 kbit/s");
    }

    #[test]
    fn min_dwell_durations_match_constants() {
        // Sanity guard so the dwell-window helper stays in sync with the
        // shared constants. Future tweaks must update both sides.
        assert_eq!(
            ThrottleController::min_dwell_for(ThrottleState::Idle),
            Duration::ZERO
        );
        assert_eq!(
            ThrottleController::min_dwell_for(ThrottleState::Light),
            Duration::from_secs(constants::engine::MIN_DWELL_LIGHT_SECONDS)
        );
        assert_eq!(
            ThrottleController::min_dwell_for(ThrottleState::Throttled),
            Duration::from_secs(constants::engine::MIN_DWELL_THROTTLED_SECONDS)
        );
        assert_eq!(
            ThrottleController::min_dwell_for(ThrottleState::Suspended),
            Duration::from_secs(constants::engine::MIN_DWELL_SUSPENDED_SECONDS)
        );
    }

    #[test]
    fn oscillating_cpu_samples_do_not_flip_state_more_than_once_per_min_dwell() {
        // Invariant: CPU samples that oscillate just above and below
        // the Light/Throttled thresholds must not flip the throttle
        // state on every sample. We drive the controller through 6 quick
        // samples (well under the 5 s dwell window for `Throttled`) that
        // alternate around the boundary; the recorded transitions must be
        // capped at one within the window.
        use crate::clock::ManualClock;

        let clock = Arc::new(ManualClock::at_now());
        let mut controller = ThrottleController::with_clock(clock.clone());

        // First evaluate puts us in Throttled (CPU ≥ 60).
        let throttled = controller.evaluate(ThrottleInputs {
            system_cpu_load_percent: 65,
            ..ThrottleInputs::default()
        });
        assert_eq!(throttled.state, ThrottleState::Throttled);

        // Oscillate: each subsequent sample alternates "back to idle" /
        // "still throttled" at sub-second cadence. The dwell window
        // (`MIN_DWELL_THROTTLED_SECONDS = 5 s`) means the controller must
        // hold `Throttled` for the entire burst.
        for step in 1..=6 {
            clock.advance(Duration::from_millis(500));
            let cpu_load = if step % 2 == 0 { 5 } else { 65 };
            let decision = controller.evaluate(ThrottleInputs {
                system_cpu_load_percent: cpu_load,
                ..ThrottleInputs::default()
            });
            assert_eq!(
                decision.state,
                ThrottleState::Throttled,
                "step {step}: throttle state must stay pinned during dwell window"
            );
        }

        // After the dwell elapses, the next "all clear" sample is allowed
        // to transition back to Idle.
        clock.advance(Duration::from_secs(3));
        let recovered = controller.evaluate(ThrottleInputs {
            system_cpu_load_percent: 5,
            ..ThrottleInputs::default()
        });
        assert_eq!(recovered.state, ThrottleState::Idle);
    }

    #[test]
    fn a_held_state_gives_the_reason_it_holds_for_and_never_the_next_ones() {
        use crate::clock::ManualClock;

        let clock = Arc::new(ManualClock::at_now());
        let mut controller = ThrottleController::with_clock(clock.clone());
        let typing = controller.evaluate(ThrottleInputs {
            user_active: true,
            ..ThrottleInputs::default()
        });
        assert_eq!(typing.state, ThrottleState::Throttled);
        assert_eq!(typing.reason, "user activity is active");

        // The user stops: the state waits out its dwell, and its reason
        // is still the one it was chosen for.
        clock.advance(Duration::from_secs(1));
        let held = controller.evaluate(ThrottleInputs::default());
        assert_eq!(held.state, ThrottleState::Throttled);
        assert_eq!(
            held.reason,
            "user activity was active; held for a few more seconds"
        );
        assert_eq!(held.cause, ThrottleCause::UserActivity);

        // A cause of the same state that comes during the hold is the
        // reason from then on, in the present tense while it lasts.
        clock.advance(Duration::from_secs(1));
        let busy = controller.evaluate(ThrottleInputs {
            system_cpu_load_percent: 85,
            ..ThrottleInputs::default()
        });
        assert_eq!(busy.state, ThrottleState::Throttled);
        assert_eq!(
            busy.reason,
            "the CPU load outside Vapor is 83%, at or above 60%"
        );
        clock.advance(Duration::from_secs(1));
        let calm = controller.evaluate(ThrottleInputs::default());
        assert_eq!(
            calm.reason,
            "the CPU load outside Vapor was 83%, at or above 60%; held for a few more seconds"
        );

        // Light, held on its way to Idle, keeps the reason of Light.
        clock.advance(Duration::from_secs(
            constants::engine::MIN_DWELL_THROTTLED_SECONDS,
        ));
        let battery = controller.evaluate(ThrottleInputs {
            on_battery: true,
            ..ThrottleInputs::default()
        });
        assert_eq!(battery.state, ThrottleState::Light);
        assert_eq!(battery.reason, "running on battery power");
        clock.advance(Duration::from_secs(1));
        let plugged = controller.evaluate(ThrottleInputs::default());
        assert_eq!(plugged.state, ThrottleState::Light);
        assert_eq!(
            plugged.reason,
            "the device was on battery power; held for a few more seconds"
        );

        clock.advance(Duration::from_secs(
            constants::engine::MIN_DWELL_LIGHT_SECONDS,
        ));
        let idle = controller.evaluate(ThrottleInputs::default());
        assert_eq!(idle.state, ThrottleState::Idle);
        assert_eq!(idle.reason, "idle, plugged in, and cool");
    }

    #[test]
    fn escalation_to_more_conservative_state_bypasses_the_dwell_window() {
        // Safety invariant: dwell only delays *relaxations*. A machine
        // that reaches critical thermal pressure (Suspended) one second after
        // landing in Light must suspend immediately, not keep hashing
        // and uploading for the remainder of the 5 s dwell.
        use crate::clock::ManualClock;

        let clock = Arc::new(ManualClock::at_now());
        let mut controller = ThrottleController::with_clock(clock.clone());

        let light = controller.evaluate(ThrottleInputs {
            on_battery: true,
            ..ThrottleInputs::default()
        });
        assert_eq!(light.state, ThrottleState::Light);

        clock.advance(Duration::from_secs(1));
        let suspended = controller.evaluate(ThrottleInputs {
            on_battery: true,
            thermal_pressure: ThermalPressure::Critical,
            ..ThrottleInputs::default()
        });
        assert_eq!(
            suspended.state,
            ThrottleState::Suspended,
            "escalation must not wait out the Light dwell window"
        );

        // And the subsequent relaxation honors the Suspended dwell (1 s).
        let held = controller.evaluate(ThrottleInputs::default());
        assert_eq!(
            held.state,
            ThrottleState::Suspended,
            "relaxation out of Suspended still dwells"
        );
        clock.advance(Duration::from_secs(2));
        let recovered = controller.evaluate(ThrottleInputs::default());
        assert_eq!(recovered.state, ThrottleState::Idle);
    }

    #[test]
    fn first_evaluation_after_construction_skips_dwell_so_boot_settles_quickly() {
        // The dwell only kicks in after we have a recorded prior state.
        // On boot, the very first decision must reflect the inputs
        // immediately so the engine starts in the right tier.
        use crate::clock::ManualClock;

        let clock = Arc::new(ManualClock::at_now());
        let mut controller = ThrottleController::with_clock(clock);
        let decision = controller.evaluate(ThrottleInputs {
            thermal_pressure: ThermalPressure::Critical,
            ..ThrottleInputs::default()
        });
        assert_eq!(decision.state, ThrottleState::Suspended);
    }
}
