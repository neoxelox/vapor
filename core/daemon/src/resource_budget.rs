//! User resource budgets + idle-boost state machine.
//!
//! Resolves the effective ceilings each tick per
//! `docs/architecture/data-flow.md §User resource budgets`:
//!
//! 1. MIN-lowering across the global `resourceLimits` and every enabled
//!    profile's override; any enabled profile with `idleBoost.enabled =
//!    false` disables boost daemon-wide.
//! 2. Idle-boost engages only in `Idle`, after `minIdleSeconds` of
//!    user idleness, with non-Vapor CPU at or below the headroom gate.
//!    Ceilings ramp linearly toward `boost*Percent` over
//!    `rampUpSeconds`; a gating break ramps back down over
//!    `rampDownSeconds`.
//! 3. Deterministic transition rules (§Ceiling transitions): a throttle
//!    exit from `Idle` snaps the cap to
//!    `min(current, resourceLimits.*)` in the same tick, no down-ramp;
//!    a return to `Idle` never auto-resumes, the gates re-evaluate
//!    from scratch.
//!
//! 4. A first sync at full speed gets the CPU and the bandwidth of the
//!    boost at once, with no idle user and no headroom, while the state of
//!    the host is `Idle`. The memory ceiling stays the base.
//!
//! Ceilings are hard caps: they only ever *lower* what the throttle
//! controller already allows. A `Suspended` decision always wins.

use std::collections::BTreeSet;
use std::time::{Duration, Instant};

use serde::Serialize;
use vapor_shared::config::{LimitRange, VaporConfig};
use vapor_shared::{ThrottleInputs, ThrottleState, constants};

use crate::logging;

/// Clamped, MIN-lowered budget configuration.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct EffectiveBudgetConfig {
    pub cpu_percent: u8,
    pub memory_percent: u8,
    pub bandwidth_percent: u8,
    /// Optional user ceiling on concurrent uploads / downloads (each
    /// direction). `None` = automatic (core-derived throttle tier).
    pub concurrent_transfers: Option<usize>,
    pub boost_enabled: bool,
    pub min_idle: Duration,
    pub boost_cpu_percent: u8,
    pub boost_memory_percent: u8,
    pub boost_bandwidth_percent: u8,
    pub headroom_cpu_percent: u8,
    pub ramp_up: Duration,
    pub ramp_down: Duration,
}

impl EffectiveBudgetConfig {
    /// Resolves the daemon-wide budget from the configuration
    /// ([`LimitsInEffect::of`]) and logs each value that the merge
    /// changed. Runs when the configuration is read, at start and at a
    /// live change, so each line is logged once for each read.
    pub fn resolve(config: &VaporConfig) -> Self {
        let limits = LimitsInEffect::of(config);
        for adjustment in &limits.adjustments {
            adjustment.log();
        }
        Self::from(&limits)
    }
}

impl From<&LimitsInEffect> for EffectiveBudgetConfig {
    fn from(limits: &LimitsInEffect) -> Self {
        let (base, boost) = (&limits.resource_limits, &limits.idle_boost);
        Self {
            cpu_percent: base.cpu_percent.value,
            memory_percent: base.memory_percent.value,
            bandwidth_percent: base.bandwidth_percent.value,
            concurrent_transfers: base.concurrent_transfers.value,
            boost_enabled: boost.enabled.value,
            min_idle: Duration::from_secs(boost.min_idle_seconds.value),
            boost_cpu_percent: boost.cpu_percent.value,
            boost_memory_percent: boost.memory_percent.value,
            boost_bandwidth_percent: boost.bandwidth_percent.value,
            headroom_cpu_percent: boost.headroom_cpu_percent.value,
            ramp_up: Duration::from_secs(boost.ramp_up_seconds.value),
            ramp_down: Duration::from_secs(boost.ramp_down_seconds.value),
        }
    }
}

/// One limit as the daemon applies it, and the id of the profile whose
/// entry gives it. `None` is the top-level group: the global value.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct InEffect<T> {
    pub value: T,
    pub profile: Option<String>,
}

impl<T: Copy + Ord> InEffect<T> {
    fn global(value: T) -> Self {
        Self {
            value,
            profile: None,
        }
    }

    /// Takes `value` of `profile` when it is lower. A tie keeps the
    /// source that came first: the global value, then the profiles in
    /// the order of the file.
    fn lower_to(&mut self, value: T, profile: &str) {
        if value < self.value {
            self.take(value, profile);
        }
    }

    fn raise_to(&mut self, value: T, profile: &str) {
        if value > self.value {
            self.take(value, profile);
        }
    }

    fn take(&mut self, value: T, profile: &str) {
        self.value = value;
        self.profile = Some(profile.to_string());
    }
}

/// `resourceLimits` in effect.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ResourceLimitsInEffect {
    pub cpu_percent: InEffect<u8>,
    pub memory_percent: InEffect<u8>,
    pub bandwidth_percent: InEffect<u8>,
    /// `None` is automatic: the throttle tier sets the ceiling.
    pub concurrent_transfers: InEffect<Option<usize>>,
}

/// `idleBoost` in effect.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct IdleBoostInEffect {
    pub enabled: InEffect<bool>,
    pub min_idle_seconds: InEffect<u64>,
    pub cpu_percent: InEffect<u8>,
    pub memory_percent: InEffect<u8>,
    pub bandwidth_percent: InEffect<u8>,
    pub headroom_cpu_percent: InEffect<u8>,
    pub ramp_up_seconds: InEffect<u64>,
    pub ramp_down_seconds: InEffect<u64>,
}

/// The limits that hold daemon-wide, field by field, and where each one
/// comes from:
///
/// - every value is inside its range (`LimitRange`);
/// - each value that an enabled profile names merges toward caution:
///   the ceilings, the headroom, and the down-ramp only go down, the
///   idle requirement and the up-ramp only go up, and one `enabled:
///   false` turns boost off daemon-wide. A profile that names one value
///   leaves the others alone. An entry that the daemon skips, for an id
///   it cannot use or one that an earlier entry has, names nothing;
/// - a boost ceiling never goes under its base ceiling, and the
///   down-ramp is never longer than the up-ramp. Such a value takes
///   the source of the value that set it.
///
/// Logs nothing: [`EffectiveBudgetConfig::resolve`] logs the
/// adjustments, and a command that only shows the limits reads this.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LimitsInEffect {
    pub resource_limits: ResourceLimitsInEffect,
    pub idle_boost: IdleBoostInEffect,
    /// What the merge changed in a value as the file holds it, in the
    /// order it met each one.
    #[serde(skip)]
    pub adjustments: Vec<Adjustment>,
}

/// A value that holds otherwise than the file writes it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Adjustment {
    /// A value outside its range: the nearest value inside it holds.
    /// Only an edit by hand writes one, because the commands refuse it.
    OutOfRange {
        profile: Option<String>,
        key: String,
        configured: u64,
        effective: u64,
    },
    /// A boost ceiling below its base ceiling counts as the base.
    BoostBelowBase {
        resource: &'static str,
        boost: u8,
        base: u8,
    },
    /// A down-ramp longer than the up-ramp counts as the up-ramp, so a
    /// returning user never waits.
    RampDownCut {
        ramp_down_seconds: u64,
        ramp_up_seconds: u64,
    },
}

impl Adjustment {
    fn log(&self) {
        match self {
            Self::OutOfRange {
                profile,
                key,
                configured,
                effective,
            } => logging::warning(
                "A limit in vapor.json is outside its range; using the nearest value inside it",
                &[
                    (
                        "origin",
                        profile.as_deref().unwrap_or("top-level").to_string(),
                    ),
                    ("key", key.clone()),
                    ("configured", configured.to_string()),
                    ("effective", effective.to_string()),
                ],
            ),
            // The two rules below are documented, and every command
            // accepts the values: INFO, the user has nothing to act on.
            Self::BoostBelowBase {
                resource,
                boost,
                base,
            } => logging::info(
                "idleBoost ceiling below its resourceLimits base; using the base",
                &[
                    ("resource", resource.to_string()),
                    ("boost", boost.to_string()),
                    ("base", base.to_string()),
                ],
            ),
            Self::RampDownCut {
                ramp_down_seconds,
                ramp_up_seconds,
            } => logging::info(
                "idleBoost.rampDownSeconds exceeds rampUpSeconds; using the up-ramp so a returning user never waits",
                &[
                    ("ramp_down_seconds", ramp_down_seconds.to_string()),
                    ("ramp_up_seconds", ramp_up_seconds.to_string()),
                ],
            ),
        }
    }
}

/// Reads the values of the file into their ranges and keeps what it
/// changed.
#[derive(Default)]
struct Reader {
    adjustments: Vec<Adjustment>,
}

impl Reader {
    fn within(&mut self, group: &str, field: &str, value: u64, profile: Option<&str>) -> u64 {
        let Some(range) = LimitRange::of(group, field) else {
            return value;
        };
        let effective = range.clamp(value);
        if effective != value {
            self.adjustments.push(Adjustment::OutOfRange {
                profile: profile.map(str::to_string),
                key: format!("{group}.{field}"),
                configured: value,
                effective,
            });
        }
        effective
    }

    fn percent(&mut self, group: &str, field: &str, value: u8, profile: Option<&str>) -> u8 {
        u8::try_from(self.within(group, field, u64::from(value), profile)).unwrap_or(u8::MAX)
    }

    /// A transfer-concurrency ceiling inside its range; `None` passes
    /// through (automatic).
    fn transfers(&mut self, configured: Option<u8>, profile: Option<&str>) -> Option<usize> {
        let effective = self.within(
            constants::config::KEY_RESOURCE_LIMITS,
            constants::resource_limits::KEY_CONCURRENT_TRANSFERS,
            u64::from(configured?),
            profile,
        );
        Some(usize::try_from(effective).unwrap_or(usize::MAX))
    }
}

impl LimitsInEffect {
    pub fn of(config: &VaporConfig) -> Self {
        use constants::config::{KEY_IDLE_BOOST as BOOST, KEY_RESOURCE_LIMITS as LIMITS};
        use constants::{idle_boost as boost_keys, resource_limits as limit_keys};
        let mut read = Reader::default();
        let top = &config.resource_limits;
        let mut limits = ResourceLimitsInEffect {
            cpu_percent: InEffect::global(read.percent(
                LIMITS,
                limit_keys::KEY_CPU_PERCENT,
                top.cpu_percent,
                None,
            )),
            memory_percent: InEffect::global(read.percent(
                LIMITS,
                limit_keys::KEY_MEMORY_PERCENT,
                top.memory_percent,
                None,
            )),
            bandwidth_percent: InEffect::global(read.percent(
                LIMITS,
                limit_keys::KEY_BANDWIDTH_PERCENT,
                top.bandwidth_percent,
                None,
            )),
            concurrent_transfers: InEffect {
                value: read.transfers(top.concurrent_transfers, None),
                profile: None,
            },
        };
        let top = &config.idle_boost;
        let mut boost = IdleBoostInEffect {
            enabled: InEffect::global(top.enabled),
            min_idle_seconds: InEffect::global(top.min_idle_seconds),
            cpu_percent: InEffect::global(read.percent(
                BOOST,
                boost_keys::KEY_CPU_PERCENT,
                top.cpu_percent,
                None,
            )),
            memory_percent: InEffect::global(read.percent(
                BOOST,
                boost_keys::KEY_MEMORY_PERCENT,
                top.memory_percent,
                None,
            )),
            bandwidth_percent: InEffect::global(read.percent(
                BOOST,
                boost_keys::KEY_BANDWIDTH_PERCENT,
                top.bandwidth_percent,
                None,
            )),
            headroom_cpu_percent: InEffect::global(read.percent(
                BOOST,
                boost_keys::KEY_HEADROOM_CPU_PERCENT,
                top.headroom_cpu_percent,
                None,
            )),
            ramp_up_seconds: InEffect::global(read.within(
                BOOST,
                boost_keys::KEY_RAMP_UP_SECONDS,
                top.ramp_up_seconds,
                None,
            )),
            ramp_down_seconds: InEffect::global(read.within(
                BOOST,
                boost_keys::KEY_RAMP_DOWN_SECONDS,
                top.ramp_down_seconds,
                None,
            )),
        };

        let mut seen_ids = BTreeSet::new();
        for profile in &config.profiles {
            let id = profile.id.trim();
            if crate::profiles::profile_id_problem(id).is_some() || !seen_ids.insert(id) {
                continue;
            }
            if !profile.enabled.unwrap_or(true) {
                continue;
            }
            let origin = Some(id);
            if let Some(own) = &profile.resource_limits {
                if let Some(value) = own.cpu_percent {
                    let value = read.percent(LIMITS, limit_keys::KEY_CPU_PERCENT, value, origin);
                    limits.cpu_percent.lower_to(value, id);
                }
                if let Some(value) = own.memory_percent {
                    let value = read.percent(LIMITS, limit_keys::KEY_MEMORY_PERCENT, value, origin);
                    limits.memory_percent.lower_to(value, id);
                }
                if let Some(value) = own.bandwidth_percent {
                    let value =
                        read.percent(LIMITS, limit_keys::KEY_BANDWIDTH_PERCENT, value, origin);
                    limits.bandwidth_percent.lower_to(value, id);
                }
                // An automatic ceiling counts as no ceiling, so any
                // number of a profile is lower.
                if let Some(value) = read.transfers(own.concurrent_transfers, origin)
                    && limits
                        .concurrent_transfers
                        .value
                        .is_none_or(|current| value < current)
                {
                    limits.concurrent_transfers = InEffect {
                        value: Some(value),
                        profile: Some(id.to_string()),
                    };
                }
            }
            if let Some(own) = &profile.idle_boost {
                if let Some(value) = own.enabled {
                    boost.enabled.lower_to(value, id);
                }
                if let Some(value) = own.cpu_percent {
                    let value = read.percent(BOOST, boost_keys::KEY_CPU_PERCENT, value, origin);
                    boost.cpu_percent.lower_to(value, id);
                }
                if let Some(value) = own.memory_percent {
                    let value = read.percent(BOOST, boost_keys::KEY_MEMORY_PERCENT, value, origin);
                    boost.memory_percent.lower_to(value, id);
                }
                if let Some(value) = own.bandwidth_percent {
                    let value =
                        read.percent(BOOST, boost_keys::KEY_BANDWIDTH_PERCENT, value, origin);
                    boost.bandwidth_percent.lower_to(value, id);
                }
                if let Some(value) = own.headroom_cpu_percent {
                    let value =
                        read.percent(BOOST, boost_keys::KEY_HEADROOM_CPU_PERCENT, value, origin);
                    boost.headroom_cpu_percent.lower_to(value, id);
                }
                if let Some(value) = own.min_idle_seconds {
                    boost.min_idle_seconds.raise_to(value, id);
                }
                if let Some(value) = own.ramp_up_seconds {
                    let value = read.within(BOOST, boost_keys::KEY_RAMP_UP_SECONDS, value, origin);
                    boost.ramp_up_seconds.raise_to(value, id);
                }
                if let Some(value) = own.ramp_down_seconds {
                    let value =
                        read.within(BOOST, boost_keys::KEY_RAMP_DOWN_SECONDS, value, origin);
                    boost.ramp_down_seconds.lower_to(value, id);
                }
            }
        }

        let adjustments = &mut read.adjustments;
        at_least_base(
            adjustments,
            "cpu",
            &mut boost.cpu_percent,
            &limits.cpu_percent,
        );
        at_least_base(
            adjustments,
            "memory",
            &mut boost.memory_percent,
            &limits.memory_percent,
        );
        at_least_base(
            adjustments,
            "bandwidth",
            &mut boost.bandwidth_percent,
            &limits.bandwidth_percent,
        );
        if boost.ramp_down_seconds.value > boost.ramp_up_seconds.value {
            adjustments.push(Adjustment::RampDownCut {
                ramp_down_seconds: boost.ramp_down_seconds.value,
                ramp_up_seconds: boost.ramp_up_seconds.value,
            });
            boost.ramp_down_seconds = boost.ramp_up_seconds.clone();
        }

        Self {
            resource_limits: limits,
            idle_boost: boost,
            adjustments: read.adjustments,
        }
    }
}

/// A boost ceiling below its base contradicts it: the base holds, with
/// its source.
fn at_least_base(
    adjustments: &mut Vec<Adjustment>,
    resource: &'static str,
    boost: &mut InEffect<u8>,
    base: &InEffect<u8>,
) {
    if boost.value < base.value {
        adjustments.push(Adjustment::BoostBelowBase {
            resource,
            boost: boost.value,
            base: base.value,
        });
        *boost = base.clone();
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum BoostState {
    Off,
    RampingUp { started: Instant },
    Active,
    RampingDown { started: Instant, from_cpu: u8 },
}

/// Effective ceilings published each tick.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct EffectiveCeilings {
    pub cpu_percent: u8,
    pub memory_percent: u8,
    pub bandwidth_percent: u8,
    /// `off` / `ramping-up` / `active` / `ramping-down`.
    pub boost_state: &'static str,
    /// Human-readable reason for the current boost state.
    pub reason: String,
}

pub struct ResourceBudget {
    config: EffectiveBudgetConfig,
    state: BoostState,
    /// CPU ceiling actually in force (the ramping value).
    current_cpu: u8,
    current_memory: u8,
    current_bandwidth: u8,
    last_reason: String,
    /// A first sync of some profile runs at full speed.
    first_sync_runs: bool,
}

impl ResourceBudget {
    pub fn new(config: EffectiveBudgetConfig) -> Self {
        let (cpu, memory, bandwidth) = (
            config.cpu_percent,
            config.memory_percent,
            config.bandwidth_percent,
        );
        Self {
            config,
            state: BoostState::Off,
            current_cpu: cpu,
            current_memory: memory,
            current_bandwidth: bandwidth,
            last_reason: "base ceilings in force".to_string(),
            first_sync_runs: false,
        }
    }

    /// The next [`Self::tick`] applies it.
    pub fn set_first_sync_runs(&mut self, runs: bool) {
        self.first_sync_runs = runs;
    }

    pub fn first_sync_runs(&self) -> bool {
        self.first_sync_runs
    }

    pub fn config(&self) -> &EffectiveBudgetConfig {
        &self.config
    }

    /// Adopts a reloaded budget without restarting the boost state
    /// machine (`data-flow.md` §Ceiling transitions, rule 4): with boost
    /// off or disabled the ceilings snap to the new base; mid-ramp or
    /// active, the ramped values are clamped into the new base/boost
    /// bounds, so a lowered base takes effect at once and a raised base
    /// never lifts an in-progress ramp above its target.
    pub fn replace_config(&mut self, config: EffectiveBudgetConfig) {
        self.config = config;
        if !self.config.boost_enabled || matches!(self.state, BoostState::Off) {
            self.snap_to_base("configuration reloaded; base ceilings in force");
            return;
        }
        self.current_cpu = self
            .current_cpu
            .clamp(self.config.cpu_percent, self.config.boost_cpu_percent);
        self.current_memory = self
            .current_memory
            .clamp(self.config.memory_percent, self.config.boost_memory_percent);
        self.current_bandwidth = self.current_bandwidth.clamp(
            self.config.bandwidth_percent,
            self.config.boost_bandwidth_percent,
        );
        self.last_reason = "configuration reloaded; boost bounds updated".to_string();
    }

    /// One evaluation on the 1s throttle cadence.
    pub fn tick(
        &mut self,
        throttle_state: ThrottleState,
        inputs: &ThrottleInputs,
        idle_for: Duration,
        now_inst: Instant,
    ) -> EffectiveCeilings {
        if self.first_sync_runs && throttle_state == ThrottleState::Idle {
            self.snap_to_base("the first sync runs at full speed");
            return EffectiveCeilings {
                cpu_percent: self.config.boost_cpu_percent,
                memory_percent: self.config.memory_percent,
                bandwidth_percent: self.config.boost_bandwidth_percent,
                boost_state: constants::idle_boost_state::OFF,
                reason: self.last_reason.clone(),
            };
        }
        let gates_pass = self.gates_pass(throttle_state, inputs, idle_for);

        match self.state {
            BoostState::Off => {
                if gates_pass {
                    self.state = BoostState::RampingUp { started: now_inst };
                    self.last_reason = "idle-boost gates passed; ramping up".to_string();
                } else {
                    self.last_reason = self.gate_failure_reason(throttle_state, inputs, idle_for);
                }
            }
            BoostState::RampingUp { started } => {
                if throttle_state != ThrottleState::Idle {
                    // §Ceiling transitions rule 1: snap, no down-ramp.
                    self.snap_to_base("the host left idle; snapped to base ceilings");
                } else if !gates_pass {
                    self.state = BoostState::RampingDown {
                        started: now_inst,
                        from_cpu: self.current_cpu,
                    };
                    self.last_reason =
                        "idle-boost gate broke mid-ramp; ramping back down".to_string();
                } else {
                    let progress = ramp_progress(started, now_inst, self.config.ramp_up);
                    self.apply_ramp(progress);
                    if progress >= 1.0 {
                        self.state = BoostState::Active;
                        self.last_reason = "idle boost active at full headroom".to_string();
                    } else {
                        self.last_reason =
                            format!("idle boost ramping up ({}%)", (progress * 100.0) as u32);
                    }
                }
            }
            BoostState::Active => {
                if throttle_state != ThrottleState::Idle {
                    self.snap_to_base("the host left idle; snapped to base ceilings");
                } else if !gates_pass {
                    self.state = BoostState::RampingDown {
                        started: now_inst,
                        from_cpu: self.current_cpu,
                    };
                    self.last_reason = self.gate_failure_reason(throttle_state, inputs, idle_for);
                }
            }
            BoostState::RampingDown { started, from_cpu } => {
                if throttle_state != ThrottleState::Idle {
                    self.snap_to_base("the host left idle; snapped to base ceilings");
                } else if gates_pass {
                    // Headroom recovered mid-descent (e.g. a 1s background
                    // CPU blip). Re-checking the gate here, instead of
                    // riding the full down-ramp and then a fresh up-ramp:
                    // avoids ~40s of reduced ceilings for a momentary blip.
                    // Resume climbing from the *current* level by
                    // back-dating the up-ramp start to the matching
                    // progress, so we neither drop to base nor snap up.
                    let span =
                        self.config
                            .boost_cpu_percent
                            .saturating_sub(self.config.cpu_percent) as f64;
                    let fraction = if span > 0.0 {
                        (self.current_cpu.saturating_sub(self.config.cpu_percent) as f64 / span)
                            .clamp(0.0, 1.0)
                    } else {
                        1.0
                    };
                    // A ramp of many years has no instant this far back;
                    // the climb then starts again from now.
                    let elapsed_equiv =
                        Duration::try_from_secs_f64(self.config.ramp_up.as_secs_f64() * fraction)
                            .unwrap_or(self.config.ramp_up);
                    self.state = BoostState::RampingUp {
                        started: now_inst.checked_sub(elapsed_equiv).unwrap_or(now_inst),
                    };
                    self.last_reason =
                        "idle-boost headroom recovered mid-ramp-down; resuming ramp up".to_string();
                } else {
                    let progress = ramp_progress(started, now_inst, self.config.ramp_down);
                    let span = from_cpu.saturating_sub(self.config.cpu_percent) as f64;
                    self.current_cpu =
                        self.config.cpu_percent + ((1.0 - progress) * span).round() as u8;
                    // Memory / bandwidth ramp proportionally to CPU.
                    self.current_memory = ramp_between(
                        self.config.memory_percent,
                        self.config.boost_memory_percent,
                        boosted_fraction(
                            self.current_cpu,
                            self.config.cpu_percent,
                            self.config.boost_cpu_percent,
                        ),
                    );
                    self.current_bandwidth = ramp_between(
                        self.config.bandwidth_percent,
                        self.config.boost_bandwidth_percent,
                        boosted_fraction(
                            self.current_cpu,
                            self.config.cpu_percent,
                            self.config.boost_cpu_percent,
                        ),
                    );
                    if progress >= 1.0 {
                        self.snap_to_base("idle boost ramped down to base ceilings");
                    } else {
                        self.last_reason =
                            format!("idle boost ramping down ({}%)", (progress * 100.0) as u32);
                    }
                }
            }
        }

        EffectiveCeilings {
            cpu_percent: self.current_cpu,
            memory_percent: self.current_memory,
            bandwidth_percent: self.current_bandwidth,
            boost_state: match self.state {
                BoostState::Off => constants::idle_boost_state::OFF,
                BoostState::RampingUp { .. } => constants::idle_boost_state::RAMPING_UP,
                BoostState::Active => constants::idle_boost_state::ACTIVE,
                BoostState::RampingDown { .. } => constants::idle_boost_state::RAMPING_DOWN,
            },
            reason: self.last_reason.clone(),
        }
    }

    fn gates_pass(
        &self,
        throttle_state: ThrottleState,
        inputs: &ThrottleInputs,
        idle_for: Duration,
    ) -> bool {
        self.config.boost_enabled
            && throttle_state == ThrottleState::Idle
            && idle_for >= self.config.min_idle
            && non_vapor_cpu(inputs) <= self.config.headroom_cpu_percent
    }

    fn gate_failure_reason(
        &self,
        throttle_state: ThrottleState,
        inputs: &ThrottleInputs,
        idle_for: Duration,
    ) -> String {
        if !self.config.boost_enabled {
            "idle boost disabled by configuration".to_string()
        } else if throttle_state != ThrottleState::Idle {
            format!(
                "the host state is {}; boost requires idle",
                throttle_state.wire_name()
            )
        } else if idle_for < self.config.min_idle {
            format!(
                "user idle for {}s of the required {}s",
                idle_for.as_secs(),
                self.config.min_idle.as_secs()
            )
        } else if non_vapor_cpu(inputs) > self.config.headroom_cpu_percent {
            format!(
                "non-Vapor CPU at {}% exceeds the {}% headroom gate",
                non_vapor_cpu(inputs),
                self.config.headroom_cpu_percent
            )
        } else {
            "base ceilings in force".to_string()
        }
    }

    fn apply_ramp(&mut self, progress: f64) {
        self.current_cpu = ramp_between(
            self.config.cpu_percent,
            self.config.boost_cpu_percent,
            progress,
        );
        self.current_memory = ramp_between(
            self.config.memory_percent,
            self.config.boost_memory_percent,
            progress,
        );
        self.current_bandwidth = ramp_between(
            self.config.bandwidth_percent,
            self.config.boost_bandwidth_percent,
            progress,
        );
    }

    fn snap_to_base(&mut self, reason: &str) {
        // §Ceiling transitions rule 1: min(current, base); the ramped
        // value can only ever exceed the base, so this is the base.
        self.current_cpu = self.config.cpu_percent;
        self.current_memory = self.config.memory_percent;
        self.current_bandwidth = self.config.bandwidth_percent;
        self.state = BoostState::Off;
        self.last_reason = reason.to_string();
    }
}

/// System CPU attributable to everything except Vapor.
fn non_vapor_cpu(inputs: &ThrottleInputs) -> u8 {
    inputs
        .system_cpu_load_percent
        .saturating_sub(inputs.vapor_cpu_load_percent)
}

fn ramp_progress(started: Instant, now: Instant, span: Duration) -> f64 {
    let elapsed = now.saturating_duration_since(started);
    (elapsed.as_secs_f64() / span.as_secs_f64()).min(1.0)
}

fn ramp_between(base: u8, boost: u8, fraction: f64) -> u8 {
    let span = boost.saturating_sub(base) as f64;
    base + (span * fraction.clamp(0.0, 1.0)).round() as u8
}

fn boosted_fraction(current: u8, base: u8, boost: u8) -> f64 {
    let span = boost.saturating_sub(base);
    if span == 0 {
        0.0
    } else {
        current.saturating_sub(base) as f64 / span as f64
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use vapor_shared::config::ProfileConfig;

    fn config_with(boost_enabled: bool) -> EffectiveBudgetConfig {
        let mut config = VaporConfig::default();
        config.idle_boost.enabled = boost_enabled;
        EffectiveBudgetConfig::resolve(&config)
    }

    fn idle_inputs() -> ThrottleInputs {
        ThrottleInputs::default()
    }

    fn long_idle() -> Duration {
        Duration::from_secs(3_600)
    }

    #[test]
    fn defaults_resolve_to_the_documented_ceilings() {
        let resolved = config_with(true);
        assert_eq!(resolved.cpu_percent, 15);
        assert_eq!(resolved.memory_percent, 10);
        assert_eq!(resolved.bandwidth_percent, 25);
        assert!(resolved.boost_enabled);
        assert_eq!(resolved.boost_cpu_percent, 50);
    }

    #[test]
    fn out_of_range_values_are_clamped() {
        let mut config = VaporConfig::default();
        config.resource_limits.cpu_percent = 0;
        config.resource_limits.bandwidth_percent = 200;
        let resolved = EffectiveBudgetConfig::resolve(&config);
        assert_eq!(resolved.cpu_percent, 1);
        assert_eq!(resolved.bandwidth_percent, 100);
    }

    /// A hand edit can write a value outside the range that the commands
    /// refuse; the daemon takes the nearest value inside the same range,
    /// for every limit, at the top level and in a profile.
    #[test]
    fn every_limit_outside_its_range_is_clamped_by_the_shared_table() {
        let mut config = VaporConfig::default();
        config.resource_limits.concurrent_transfers = Some(40);
        config.idle_boost.cpu_percent = 200;
        config.idle_boost.headroom_cpu_percent = 0;
        config.idle_boost.ramp_up_seconds = 0;
        config.idle_boost.ramp_down_seconds = 0;
        let resolved = EffectiveBudgetConfig::resolve(&config);
        assert_eq!(resolved.concurrent_transfers, Some(16));
        assert_eq!(resolved.boost_cpu_percent, 100);
        assert_eq!(resolved.headroom_cpu_percent, 1);
        assert_eq!(resolved.ramp_up, Duration::from_secs(1));
        assert_eq!(resolved.ramp_down, Duration::from_secs(1));

        config.profiles = vec![ProfileConfig {
            id: "work".to_string(),
            resource_limits: Some(vapor_shared::config::ResourceLimitsOverride {
                cpu_percent: Some(0),
                concurrent_transfers: Some(0),
                ..Default::default()
            }),
            idle_boost: Some(vapor_shared::config::IdleBoostOverride {
                memory_percent: Some(0),
                ..Default::default()
            }),
            ..ProfileConfig::default()
        }];
        let resolved = EffectiveBudgetConfig::resolve(&config);
        assert_eq!(resolved.cpu_percent, 1);
        assert_eq!(resolved.concurrent_transfers, Some(1));
        assert_eq!(
            resolved.boost_memory_percent, resolved.memory_percent,
            "a boost ceiling below its base counts as the base"
        );
    }

    /// The longest ramp that a command takes is `u64::MAX` seconds. A
    /// boost that resumes its climb on such a ramp keeps the daemon up.
    #[test]
    fn the_longest_ramp_resumes_its_climb_without_a_panic() {
        let mut config = VaporConfig::default();
        config.resource_limits.cpu_percent = 50;
        config.idle_boost.cpu_percent = 50;
        config.idle_boost.ramp_up_seconds = u64::MAX;
        let mut budget = ResourceBudget::new(EffectiveBudgetConfig::resolve(&config));
        let busy = ThrottleInputs {
            system_cpu_load_percent: 95,
            ..idle_inputs()
        };
        let t0 = Instant::now();
        budget.tick(ThrottleState::Idle, &idle_inputs(), long_idle(), t0);
        budget.tick(
            ThrottleState::Idle,
            &busy,
            long_idle(),
            t0 + Duration::from_secs(1),
        );
        let ceilings = budget.tick(
            ThrottleState::Idle,
            &idle_inputs(),
            long_idle(),
            t0 + Duration::from_secs(2),
        );
        assert_eq!(ceilings.boost_state, "ramping-up");
    }

    #[test]
    fn profile_overrides_min_lower_and_boost_disable_wins_daemon_wide() {
        // Overrides can only tighten; one enabled profile with
        // boost off disables boost for everyone.
        let mut config = VaporConfig::default();
        config.profiles = vec![
            ProfileConfig {
                id: "tight".to_string(),
                resource_limits: Some(vapor_shared::config::ResourceLimitsOverride {
                    cpu_percent: Some(5),
                    memory_percent: Some(50),
                    bandwidth_percent: Some(10),
                    concurrent_transfers: None,
                }),
                ..ProfileConfig::default()
            },
            ProfileConfig {
                id: "no-boost".to_string(),
                idle_boost: Some(vapor_shared::config::IdleBoostOverride {
                    enabled: Some(false),
                    ..vapor_shared::config::IdleBoostOverride::default()
                }),
                ..ProfileConfig::default()
            },
        ];
        let resolved = EffectiveBudgetConfig::resolve(&config);
        assert_eq!(resolved.cpu_percent, 5, "MIN-lowered");
        assert_eq!(resolved.memory_percent, 10, "profile cannot raise");
        assert_eq!(resolved.bandwidth_percent, 10);
        assert!(!resolved.boost_enabled, "one disable wins daemon-wide");
    }

    #[test]
    fn disabled_profiles_do_not_lower_ceilings() {
        let mut config = VaporConfig::default();
        config.profiles = vec![ProfileConfig {
            id: "disabled".to_string(),
            enabled: Some(false),
            resource_limits: Some(vapor_shared::config::ResourceLimitsOverride {
                cpu_percent: Some(1),
                memory_percent: Some(1),
                bandwidth_percent: Some(1),
                concurrent_transfers: None,
            }),
            ..ProfileConfig::default()
        }];
        let resolved = EffectiveBudgetConfig::resolve(&config);
        assert_eq!(resolved.cpu_percent, 15);
    }

    /// Each value in effect names where it comes from: the global value
    /// until an enabled profile names a more cautious one, the first of
    /// them on a tie, and for a value that a rule sets, the source of
    /// the value that set it.
    #[test]
    fn each_limit_in_effect_names_the_profile_it_comes_from() {
        use vapor_shared::config::{IdleBoostOverride, ResourceLimitsOverride};
        let mut config = VaporConfig::default();
        config.resource_limits.memory_percent = 20;
        config.idle_boost.ramp_up_seconds = 30;
        config.idle_boost.ramp_down_seconds = 120;
        let profile = |id: &str, enabled, limits, boost| ProfileConfig {
            id: id.to_string(),
            enabled,
            resource_limits: Some(limits),
            idle_boost: Some(boost),
            ..ProfileConfig::default()
        };
        config.profiles = vec![
            // The daemon reads the id without the spaces around it.
            profile(
                " home ",
                None,
                ResourceLimitsOverride {
                    cpu_percent: Some(5),
                    memory_percent: Some(20),
                    concurrent_transfers: Some(4),
                    ..Default::default()
                },
                IdleBoostOverride {
                    enabled: Some(true),
                    cpu_percent: Some(3),
                    ramp_up_seconds: Some(60),
                    ..Default::default()
                },
            ),
            profile(
                "work",
                Some(true),
                ResourceLimitsOverride {
                    cpu_percent: Some(5),
                    concurrent_transfers: Some(2),
                    ..Default::default()
                },
                IdleBoostOverride {
                    enabled: Some(false),
                    ..Default::default()
                },
            ),
            // A disabled profile counts for nothing, and neither does an
            // entry that the daemon skips: an id that it cannot use, or
            // one that an earlier entry has.
            profile(
                "old",
                Some(false),
                ResourceLimitsOverride {
                    cpu_percent: Some(1),
                    bandwidth_percent: Some(1),
                    ..Default::default()
                },
                IdleBoostOverride::default(),
            ),
            profile(
                "Not An Id",
                None,
                ResourceLimitsOverride {
                    cpu_percent: Some(1),
                    bandwidth_percent: Some(1),
                    ..Default::default()
                },
                IdleBoostOverride::default(),
            ),
            profile(
                "work",
                None,
                ResourceLimitsOverride {
                    cpu_percent: Some(1),
                    bandwidth_percent: Some(1),
                    ..Default::default()
                },
                IdleBoostOverride::default(),
            ),
        ];
        let limits = LimitsInEffect::of(&config);
        let from = |value: &InEffect<u8>| (value.value, value.profile.clone());
        let home = Some("home".to_string());
        let base = &limits.resource_limits;
        assert_eq!(
            from(&base.cpu_percent),
            (5, home.clone()),
            "the first on a tie"
        );
        assert_eq!(
            from(&base.memory_percent),
            (20, None),
            "a tie with the global value"
        );
        assert_eq!(
            from(&base.bandwidth_percent),
            (constants::resource_limits::DEFAULT_BANDWIDTH_PERCENT, None)
        );
        assert_eq!(
            base.concurrent_transfers,
            InEffect {
                value: Some(2),
                profile: Some("work".to_string())
            }
        );
        let boost = &limits.idle_boost;
        assert_eq!(
            boost.enabled,
            InEffect {
                value: false,
                profile: Some("work".to_string())
            }
        );
        assert_eq!(
            from(&boost.cpu_percent),
            (5, home.clone()),
            "a boost ceiling under its base is the base, from where the base comes"
        );
        assert_eq!(boost.ramp_up_seconds.value, 60);
        assert_eq!(
            boost.ramp_down_seconds, boost.ramp_up_seconds,
            "the down-ramp is cut to the up-ramp, with its source"
        );
        assert_eq!(
            limits.adjustments,
            [
                Adjustment::BoostBelowBase {
                    resource: "cpu",
                    boost: 3,
                    base: 5
                },
                Adjustment::RampDownCut {
                    ramp_down_seconds: 120,
                    ramp_up_seconds: 60
                }
            ],
            "a value of the file inside its range needs no line"
        );
        assert_eq!(
            EffectiveBudgetConfig::from(&limits),
            EffectiveBudgetConfig::resolve(&config),
            "the daemon applies what the limits in effect say"
        );

        // With no profile, automatic stays automatic.
        let alone = LimitsInEffect::of(&VaporConfig::default());
        assert_eq!(
            alone.resource_limits.concurrent_transfers,
            InEffect {
                value: None,
                profile: None
            }
        );
    }

    #[test]
    fn partial_profile_overrides_touch_only_the_fields_they_name() {
        // A raised top-level memory ceiling must survive a profile that
        // only tightens CPU, and every idle-boost field merges toward
        // caution in its own direction.
        let mut config = VaporConfig::default();
        config.resource_limits.memory_percent = 40;
        config.idle_boost.headroom_cpu_percent = 50;
        config.idle_boost.min_idle_seconds = 120;
        config.idle_boost.ramp_up_seconds = 30;
        config.idle_boost.ramp_down_seconds = 10;
        config.profiles = vec![ProfileConfig {
            id: "partial".to_string(),
            resource_limits: Some(vapor_shared::config::ResourceLimitsOverride {
                cpu_percent: Some(5),
                ..Default::default()
            }),
            idle_boost: Some(vapor_shared::config::IdleBoostOverride {
                headroom_cpu_percent: Some(20),
                min_idle_seconds: Some(600),
                ramp_up_seconds: Some(60),
                ramp_down_seconds: Some(5),
                ..Default::default()
            }),
            ..ProfileConfig::default()
        }];
        let resolved = EffectiveBudgetConfig::resolve(&config);
        assert_eq!(resolved.cpu_percent, 5);
        assert_eq!(
            resolved.memory_percent, 40,
            "unnamed field keeps the top-level value"
        );
        assert!(
            resolved.boost_enabled,
            "an unnamed `enabled` does not disable boost"
        );
        assert_eq!(resolved.headroom_cpu_percent, 20);
        assert_eq!(resolved.min_idle, Duration::from_secs(600));
        assert_eq!(resolved.ramp_up, Duration::from_secs(60));
        assert_eq!(resolved.ramp_down, Duration::from_secs(5));
    }

    #[test]
    fn boost_below_base_is_clamped_up() {
        let mut config = VaporConfig::default();
        config.idle_boost.cpu_percent = 5; // below the 15% base
        let resolved = EffectiveBudgetConfig::resolve(&config);
        assert_eq!(resolved.boost_cpu_percent, 15);
    }

    #[test]
    fn ramp_down_never_exceeds_ramp_up() {
        let mut config = VaporConfig::default();
        config.idle_boost.ramp_up_seconds = 10;
        config.idle_boost.ramp_down_seconds = 60;
        let resolved = EffectiveBudgetConfig::resolve(&config);
        assert_eq!(resolved.ramp_down, resolved.ramp_up);
    }

    #[test]
    fn boost_ramps_up_only_when_every_gate_passes() {
        let mut budget = ResourceBudget::new(config_with(true));
        let t0 = Instant::now();

        // Not idle long enough: stays at base.
        let ceilings = budget.tick(
            ThrottleState::Idle,
            &idle_inputs(),
            Duration::from_secs(10),
            t0,
        );
        assert_eq!(ceilings.boost_state, "off");
        assert_eq!(ceilings.cpu_percent, 15);
        assert!(ceilings.reason.contains("idle for 10s"));

        // All gates pass: ramp starts and progresses linearly.
        let ceilings = budget.tick(ThrottleState::Idle, &idle_inputs(), long_idle(), t0);
        assert_eq!(ceilings.boost_state, "ramping-up");
        let mid = budget.tick(
            ThrottleState::Idle,
            &idle_inputs(),
            long_idle(),
            t0 + Duration::from_secs(15),
        );
        assert!(
            mid.cpu_percent > 15 && mid.cpu_percent < 50,
            "mid-ramp ceiling must sit between base and boost: {}",
            mid.cpu_percent
        );
        let full = budget.tick(
            ThrottleState::Idle,
            &idle_inputs(),
            long_idle(),
            t0 + Duration::from_secs(31),
        );
        assert_eq!(full.boost_state, "active");
        assert_eq!(full.cpu_percent, 50);
    }

    #[test]
    fn throttle_exit_snaps_to_base_in_the_same_tick() {
        // §Ceiling transitions rule 1.
        let mut budget = ResourceBudget::new(config_with(true));
        let t0 = Instant::now();
        budget.tick(ThrottleState::Idle, &idle_inputs(), long_idle(), t0);
        let boosted = budget.tick(
            ThrottleState::Idle,
            &idle_inputs(),
            long_idle(),
            t0 + Duration::from_secs(31),
        );
        assert_eq!(boosted.cpu_percent, 50);

        let snapped = budget.tick(
            ThrottleState::Throttled,
            &idle_inputs(),
            long_idle(),
            t0 + Duration::from_secs(32),
        );
        assert_eq!(snapped.boost_state, "off");
        assert_eq!(
            snapped.cpu_percent, 15,
            "post-Idle states never run against boosted caps"
        );
    }

    #[test]
    fn a_first_sync_gets_the_boost_at_once_but_for_the_memory_and_only_on_a_calm_host() {
        // The boost is off, and somebody types.
        let mut budget = ResourceBudget::new(config_with(false));
        let now = Instant::now();
        let at = |budget: &mut ResourceBudget, state| {
            let ceilings = budget.tick(state, &idle_inputs(), Duration::ZERO, now);
            (
                ceilings.cpu_percent,
                ceilings.memory_percent,
                ceilings.bandwidth_percent,
            )
        };
        let base = (15, 10, 25);
        assert_eq!(at(&mut budget, ThrottleState::Idle), base);
        budget.set_first_sync_runs(true);
        assert_eq!(at(&mut budget, ThrottleState::Idle), (50, 10, 80));
        for state in [
            ThrottleState::Light,
            ThrottleState::Throttled,
            ThrottleState::Suspended,
        ] {
            assert_eq!(at(&mut budget, state), base, "{state:?}");
        }
        assert_eq!(at(&mut budget, ThrottleState::Idle), (50, 10, 80));
        budget.set_first_sync_runs(false);
        assert_eq!(at(&mut budget, ThrottleState::Idle), base, "no ramp down");
    }

    #[test]
    fn return_to_idle_does_not_auto_resume() {
        // §Ceiling transitions rule 2: gates re-evaluate from scratch.
        let mut budget = ResourceBudget::new(config_with(true));
        let t0 = Instant::now();
        budget.tick(ThrottleState::Idle, &idle_inputs(), long_idle(), t0);
        budget.tick(
            ThrottleState::Idle,
            &idle_inputs(),
            long_idle(),
            t0 + Duration::from_secs(31),
        );
        budget.tick(
            ThrottleState::Throttled,
            &idle_inputs(),
            long_idle(),
            t0 + Duration::from_secs(32),
        );

        // Back to Idle but the user is no longer idle: no resume.
        let ceilings = budget.tick(
            ThrottleState::Idle,
            &idle_inputs(),
            Duration::from_secs(5),
            t0 + Duration::from_secs(33),
        );
        assert_eq!(ceilings.boost_state, "off");
        assert_eq!(ceilings.cpu_percent, 15);

        // Idle again: a FRESH ramp starts from base.
        let ceilings = budget.tick(
            ThrottleState::Idle,
            &idle_inputs(),
            long_idle(),
            t0 + Duration::from_secs(34),
        );
        assert_eq!(ceilings.boost_state, "ramping-up");
        assert!(ceilings.cpu_percent <= 16, "fresh ramp starts at base");
    }

    #[test]
    fn gating_break_ramps_down_gracefully() {
        // §Ceiling transitions rule 3.
        let mut budget = ResourceBudget::new(config_with(true));
        let t0 = Instant::now();
        budget.tick(ThrottleState::Idle, &idle_inputs(), long_idle(), t0);
        budget.tick(
            ThrottleState::Idle,
            &idle_inputs(),
            long_idle(),
            t0 + Duration::from_secs(31),
        );

        // User HID input breaks the idle gate while throttle stays
        // Idle: linear ramp-down, not a snap.
        let down_start = t0 + Duration::from_secs(32);
        let first = budget.tick(
            ThrottleState::Idle,
            &idle_inputs(),
            Duration::from_secs(0),
            down_start,
        );
        assert_eq!(first.boost_state, "ramping-down");
        let mid = budget.tick(
            ThrottleState::Idle,
            &idle_inputs(),
            Duration::from_secs(1),
            down_start + Duration::from_secs(5),
        );
        assert!(
            mid.cpu_percent > 15 && mid.cpu_percent < 50,
            "mid-down-ramp must sit between: {}",
            mid.cpu_percent
        );
        let done = budget.tick(
            ThrottleState::Idle,
            &idle_inputs(),
            Duration::from_secs(2),
            down_start + Duration::from_secs(11),
        );
        assert_eq!(done.boost_state, "off");
        assert_eq!(done.cpu_percent, 15);
    }

    #[test]
    fn recovered_headroom_mid_ramp_down_resumes_ramping_up() {
        // A momentary gate break (e.g. a 1s CPU blip) must not cost the
        // full down-ramp + a fresh up-ramp; the moment headroom returns,
        // the budget resumes climbing from its current level.
        let mut budget = ResourceBudget::new(config_with(true));
        let t0 = Instant::now();
        budget.tick(ThrottleState::Idle, &idle_inputs(), long_idle(), t0);
        budget.tick(
            ThrottleState::Idle,
            &idle_inputs(),
            long_idle(),
            t0 + Duration::from_secs(31),
        );

        // Break the idle gate: start ramping down.
        let down_start = t0 + Duration::from_secs(32);
        assert_eq!(
            budget
                .tick(
                    ThrottleState::Idle,
                    &idle_inputs(),
                    Duration::from_secs(0),
                    down_start,
                )
                .boost_state,
            "ramping-down"
        );
        let mid = budget.tick(
            ThrottleState::Idle,
            &idle_inputs(),
            Duration::from_secs(0),
            down_start + Duration::from_secs(4),
        );
        assert_eq!(mid.boost_state, "ramping-down");

        // Headroom recovers (idle again): resume ramping up, holding the
        // current level this tick rather than continuing to descend.
        let recovered = budget.tick(
            ThrottleState::Idle,
            &idle_inputs(),
            long_idle(),
            down_start + Duration::from_secs(5),
        );
        assert_eq!(recovered.boost_state, "ramping-up");
        assert!(
            recovered.cpu_percent >= mid.cpu_percent,
            "must not drop below the current level on recovery: {} vs {}",
            recovered.cpu_percent,
            mid.cpu_percent
        );
        // The next tick climbs back toward boost, not down to base.
        let climbing = budget.tick(
            ThrottleState::Idle,
            &idle_inputs(),
            long_idle(),
            down_start + Duration::from_secs(6),
        );
        assert!(
            climbing.cpu_percent >= recovered.cpu_percent,
            "must climb from the recovered level: {} vs {}",
            climbing.cpu_percent,
            recovered.cpu_percent
        );
    }

    #[test]
    fn headroom_gate_blocks_boost_under_foreign_load() {
        let mut budget = ResourceBudget::new(config_with(true));
        let busy = ThrottleInputs {
            system_cpu_load_percent: 34,
            vapor_cpu_load_percent: 2,
            ..ThrottleInputs::default()
        };
        let ceilings = budget.tick(ThrottleState::Idle, &busy, long_idle(), Instant::now());
        assert_eq!(ceilings.boost_state, "off");
        assert!(ceilings.reason.contains("headroom"));
    }

    #[test]
    fn disabled_boost_never_engages() {
        let mut budget = ResourceBudget::new(config_with(false));
        let ceilings = budget.tick(
            ThrottleState::Idle,
            &idle_inputs(),
            long_idle(),
            Instant::now(),
        );
        assert_eq!(ceilings.boost_state, "off");
        assert!(ceilings.reason.contains("disabled"));
    }
}
