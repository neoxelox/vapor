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
//! Ceilings are hard caps: they only ever *lower* what the throttle
//! controller already allows. A `Suspended` decision always wins.

use std::time::{Duration, Instant};

use vapor_shared::config::{IdleBoostConfig, LimitRange, ResourceLimitsConfig, VaporConfig};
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
    /// Resolves the daemon-wide budget from the configuration: clamp
    /// every field into its range (`vapor_shared::config::LimitRange`)
    /// with a warning, MIN-lower profile overrides, clamp boost
    /// ceilings up to at least their base ceiling, and bound the
    /// down-ramp by the up-ramp. Runs when the configuration is read,
    /// at start and at a live change, so each warning is logged once
    /// for each read.
    pub fn resolve(config: &VaporConfig) -> Self {
        use constants::{config as keys, idle_boost as boost_keys, resource_limits as limit_keys};
        const TOP_LEVEL: &str = "top-level";
        let limit = |field: &str, value: u8, origin: &str| -> u8 {
            clamped_percent(keys::KEY_RESOURCE_LIMITS, field, value, origin)
        };
        let boost_field = |field: &str, value: u8, origin: &str| -> u8 {
            clamped_percent(keys::KEY_IDLE_BOOST, field, value, origin)
        };
        let boost_seconds = |field: &str, value: u64, origin: &str| -> u64 {
            clamped(keys::KEY_IDLE_BOOST, field, value, origin)
        };
        let top_limits = &config.resource_limits;
        let mut limits = ResourceLimitsConfig {
            cpu_percent: limit(
                limit_keys::KEY_CPU_PERCENT,
                top_limits.cpu_percent,
                TOP_LEVEL,
            ),
            memory_percent: limit(
                limit_keys::KEY_MEMORY_PERCENT,
                top_limits.memory_percent,
                TOP_LEVEL,
            ),
            bandwidth_percent: limit(
                limit_keys::KEY_BANDWIDTH_PERCENT,
                top_limits.bandwidth_percent,
                TOP_LEVEL,
            ),
            concurrent_transfers: top_limits.concurrent_transfers,
        };
        let mut concurrent_transfers =
            clamped_transfer_ceiling(top_limits.concurrent_transfers, TOP_LEVEL);
        let top_boost = &config.idle_boost;
        let mut boost = IdleBoostConfig {
            enabled: top_boost.enabled,
            min_idle_seconds: top_boost.min_idle_seconds,
            cpu_percent: boost_field(
                boost_keys::KEY_CPU_PERCENT,
                top_boost.cpu_percent,
                TOP_LEVEL,
            ),
            memory_percent: boost_field(
                boost_keys::KEY_MEMORY_PERCENT,
                top_boost.memory_percent,
                TOP_LEVEL,
            ),
            bandwidth_percent: boost_field(
                boost_keys::KEY_BANDWIDTH_PERCENT,
                top_boost.bandwidth_percent,
                TOP_LEVEL,
            ),
            headroom_cpu_percent: boost_field(
                boost_keys::KEY_HEADROOM_CPU_PERCENT,
                top_boost.headroom_cpu_percent,
                TOP_LEVEL,
            ),
            ramp_up_seconds: boost_seconds(
                boost_keys::KEY_RAMP_UP_SECONDS,
                top_boost.ramp_up_seconds,
                TOP_LEVEL,
            ),
            ramp_down_seconds: boost_seconds(
                boost_keys::KEY_RAMP_DOWN_SECONDS,
                top_boost.ramp_down_seconds,
                TOP_LEVEL,
            ),
        };
        let mut boost_enabled = boost.enabled;

        for profile in &config.profiles {
            if !profile.enabled.unwrap_or(true) {
                continue;
            }
            let origin = profile.id.as_str();
            // Only the values a profile names take part: a profile that
            // sets one ceiling must not drag the others down to defaults.
            if let Some(profile_limits) = &profile.resource_limits {
                if let Some(cpu) = profile_limits.cpu_percent {
                    limits.cpu_percent =
                        limits
                            .cpu_percent
                            .min(limit(limit_keys::KEY_CPU_PERCENT, cpu, origin));
                }
                if let Some(memory) = profile_limits.memory_percent {
                    limits.memory_percent = limits.memory_percent.min(limit(
                        limit_keys::KEY_MEMORY_PERCENT,
                        memory,
                        origin,
                    ));
                }
                if let Some(bandwidth) = profile_limits.bandwidth_percent {
                    limits.bandwidth_percent = limits.bandwidth_percent.min(limit(
                        limit_keys::KEY_BANDWIDTH_PERCENT,
                        bandwidth,
                        origin,
                    ));
                }
                if let Some(profile_ceiling) =
                    clamped_transfer_ceiling(profile_limits.concurrent_transfers, origin)
                {
                    // Ceilings are MIN-lowered like the percent limits: a
                    // profile can only tighten the daemon-wide value.
                    concurrent_transfers = Some(
                        concurrent_transfers
                            .map_or(profile_ceiling, |current| current.min(profile_ceiling)),
                    );
                }
            }
            // Each boost field merges toward caution: ceilings, headroom
            // and the down-ramp can only shrink; the idle requirement and
            // the up-ramp can only grow.
            if let Some(profile_boost) = &profile.idle_boost {
                if profile_boost.enabled == Some(false) {
                    boost_enabled = false;
                }
                if let Some(value) = profile_boost.cpu_percent {
                    boost.cpu_percent = boost.cpu_percent.min(boost_field(
                        boost_keys::KEY_CPU_PERCENT,
                        value,
                        origin,
                    ));
                }
                if let Some(value) = profile_boost.memory_percent {
                    boost.memory_percent = boost.memory_percent.min(boost_field(
                        boost_keys::KEY_MEMORY_PERCENT,
                        value,
                        origin,
                    ));
                }
                if let Some(value) = profile_boost.bandwidth_percent {
                    boost.bandwidth_percent = boost.bandwidth_percent.min(boost_field(
                        boost_keys::KEY_BANDWIDTH_PERCENT,
                        value,
                        origin,
                    ));
                }
                if let Some(value) = profile_boost.headroom_cpu_percent {
                    boost.headroom_cpu_percent = boost.headroom_cpu_percent.min(boost_field(
                        boost_keys::KEY_HEADROOM_CPU_PERCENT,
                        value,
                        origin,
                    ));
                }
                if let Some(value) = profile_boost.min_idle_seconds {
                    boost.min_idle_seconds = boost.min_idle_seconds.max(value);
                }
                if let Some(value) = profile_boost.ramp_up_seconds {
                    boost.ramp_up_seconds = boost.ramp_up_seconds.max(boost_seconds(
                        boost_keys::KEY_RAMP_UP_SECONDS,
                        value,
                        origin,
                    ));
                }
                if let Some(value) = profile_boost.ramp_down_seconds {
                    boost.ramp_down_seconds = boost.ramp_down_seconds.min(boost_seconds(
                        boost_keys::KEY_RAMP_DOWN_SECONDS,
                        value,
                        origin,
                    ));
                }
            }
        }

        // Boost ceilings below their base ceiling are contradictions:
        // clamp up with a warning at load time.
        let boost_cpu = ensure_boost_at_least(boost.cpu_percent, limits.cpu_percent, "cpu");
        let boost_memory =
            ensure_boost_at_least(boost.memory_percent, limits.memory_percent, "memory");
        let boost_bandwidth = ensure_boost_at_least(
            boost.bandwidth_percent,
            limits.bandwidth_percent,
            "bandwidth",
        );

        let ramp_up = Duration::from_secs(boost.ramp_up_seconds);
        let mut ramp_down = Duration::from_secs(boost.ramp_down_seconds);
        // A documented rule that every command accepts, so INFO: the
        // user has nothing to act on.
        if ramp_down > ramp_up {
            logging::info(
                "idleBoost.rampDownSeconds exceeds rampUpSeconds; using the up-ramp so a returning user never waits",
                &[
                    ("ramp_down_seconds", boost.ramp_down_seconds.to_string()),
                    ("ramp_up_seconds", boost.ramp_up_seconds.to_string()),
                ],
            );
            ramp_down = ramp_up;
        }

        Self {
            cpu_percent: limits.cpu_percent,
            memory_percent: limits.memory_percent,
            bandwidth_percent: limits.bandwidth_percent,
            concurrent_transfers,
            boost_enabled,
            min_idle: Duration::from_secs(boost.min_idle_seconds),
            boost_cpu_percent: boost_cpu,
            boost_memory_percent: boost_memory,
            boost_bandwidth_percent: boost_bandwidth,
            headroom_cpu_percent: boost.headroom_cpu_percent,
            ramp_up,
            ramp_down,
        }
    }
}

/// `value` of `group.field` inside its range, with a warning when the
/// file holds a value outside it. Only an edit by hand writes one: the
/// commands refuse it.
fn clamped(group: &str, field: &str, value: u64, origin: &str) -> u64 {
    let Some(range) = LimitRange::of(group, field) else {
        return value;
    };
    let effective = range.clamp(value);
    if effective != value {
        logging::warning(
            "A limit in vapor.json is outside its range; using the nearest value inside it",
            &[
                ("origin", origin.to_string()),
                ("key", format!("{group}.{field}")),
                ("configured", value.to_string()),
                ("effective", effective.to_string()),
            ],
        );
    }
    effective
}

fn clamped_percent(group: &str, field: &str, value: u8, origin: &str) -> u8 {
    u8::try_from(clamped(group, field, u64::from(value), origin)).unwrap_or(u8::MAX)
}

/// A configured transfer-concurrency ceiling inside its range; `None`
/// passes through (automatic).
fn clamped_transfer_ceiling(configured: Option<u8>, origin: &str) -> Option<usize> {
    let configured = u64::from(configured?);
    let effective = clamped(
        constants::config::KEY_RESOURCE_LIMITS,
        constants::resource_limits::KEY_CONCURRENT_TRANSFERS,
        configured,
        origin,
    );
    Some(usize::try_from(effective).unwrap_or(usize::MAX))
}

/// A boost ceiling below its base counts as the base: a documented rule
/// that every command accepts, so it is logged at INFO.
fn ensure_boost_at_least(boost: u8, base: u8, resource: &str) -> u8 {
    if boost < base {
        logging::info(
            "idleBoost ceiling below its resourceLimits base; using the base",
            &[
                ("resource", resource.to_string()),
                ("boost", boost.to_string()),
                ("base", base.to_string()),
            ],
        );
        base
    } else {
        boost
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
        }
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
