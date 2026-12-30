//! What a run tells the outside: the status file it rewrites while it
//! runs and the report it writes at the end (or at the first
//! violation). Both are JSON; an agent reads them instead of the
//! daemon.

use std::path::Path;

use crate::Failure;
use crate::health::{HealthSample, HealthSummary, MemoryVerdict};
use crate::model::{CameBack, Violation};

#[derive(Clone, Copy, Debug, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum RunState {
    Starting,
    Running,
    /// The first violation froze the workload; the daemon is still up
    /// and the sandbox is preserved for investigation.
    Frozen,
    Finished,
    /// The driver itself could not continue (a setup failure).
    Failed,
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct FaultRecord {
    pub kind: String,
    pub phase: String,
    pub at_seconds: f64,
    pub detail: String,
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct PhaseRecord {
    pub index: usize,
    pub name: String,
    pub ops: usize,
    pub seconds: f64,
    pub converge_seconds: f64,
    pub violations: Vec<Violation>,
    /// What a known fault of the product explains. It makes no phase red.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub known: Vec<Violation>,
    /// Removed paths that came back by right, for triage.
    #[serde(default)]
    pub came_back: Vec<CameBack>,
    pub faults: Vec<String>,
    /// The memory and the threads of the daemon in the phase: the highest
    /// and the last reading. `None` when the phase took no reading.
    #[serde(default)]
    pub rss_max_bytes: Option<u64>,
    #[serde(default)]
    pub rss_end_bytes: Option<u64>,
    #[serde(default)]
    pub threads_end: Option<u64>,
    /// Daemon warnings the driver did not expect, unique, capped.
    pub unexpected_warnings: Vec<String>,
    /// On Google Drive, the requests that the phase sent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub drive_requests: Option<PhaseRequests>,
    /// On Google Drive, the quota units and the rate-limited answers of
    /// each minute of the phase.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub drive_minutes: Vec<crate::request_minutes::RequestMinute>,
}

/// The requests of one phase on Google Drive.
#[derive(Clone, Copy, Debug, serde::Serialize, serde::Deserialize)]
pub struct PhaseRequests {
    /// The driver's: the other device and the oracle of the phase.
    pub driver: u64,
    /// The daemon's, from its debug log.
    pub daemon: u64,
    /// Both together, in a minute of the phase.
    pub per_minute: f64,
}

/// One storm: a folder of files rewritten pass after pass, so that the
/// daemon takes the folder in as one scan while its transfers run.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct StormRecord {
    pub phase: usize,
    pub side: String,
    pub dir: String,
    /// The storm made the folder; otherwise it took a folder of the
    /// tree.
    pub fresh: bool,
    pub files: usize,
    /// The passes after the first one, each a rewrite of every file
    /// with its byte count.
    pub passes: u32,
    /// Of those passes, the ones that began or ended while the daemon
    /// had a transfer under the folder in work. A storm with none
    /// missed its window: it proves nothing about a rewrite during a
    /// transfer.
    pub passes_during_transfers: u32,
    /// The fault that stopped every transfer while the storm ran, so
    /// the driver waited for none.
    pub transfers_stopped_by: Option<String>,
    /// The fault that fired between two passes.
    pub fault: Option<String>,
}

/// The storms of a run, counted.
#[derive(Clone, Debug, Default, serde::Serialize, serde::Deserialize)]
pub struct StormSummary {
    pub storms: usize,
    /// Storms with a rewrite pass while a transfer under the folder ran.
    pub hit: usize,
    /// Storms where no rewrite pass met a transfer.
    pub missed: usize,
    /// Of the missed ones, those a fault stopped every transfer for.
    pub missed_with_transfers_stopped: usize,
}

impl StormSummary {
    pub fn of(storms: &[StormRecord]) -> Self {
        let hit = storms
            .iter()
            .filter(|storm| storm.passes_during_transfers > 0)
            .count();
        Self {
            storms: storms.len(),
            hit,
            missed: storms.len() - hit,
            missed_with_transfers_stopped: storms
                .iter()
                .filter(|storm| {
                    storm.passes_during_transfers == 0 && storm.transfers_stopped_by.is_some()
                })
                .count(),
        }
    }
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct Status {
    pub schema_version: u32,
    pub run_id: String,
    pub state: RunState,
    pub message: String,
    pub seed: u64,
    pub mode: String,
    pub load: String,
    pub faults: Vec<String>,
    pub throttle: String,
    /// `filesystem`, or `gdrive` for a cloud folder in the test account
    /// of Google Drive.
    #[serde(default)]
    pub provider: String,
    pub sandbox: String,
    pub daemon: String,
    pub daemon_pid: Option<u32>,
    pub started_at_unix: u64,
    pub updated_at_unix: u64,
    pub elapsed_seconds: f64,
    pub planned_seconds: f64,
    pub phase_index: usize,
    pub phase_name: String,
    pub phases_done: usize,
    /// Every cycle of churn phases that ran to its end.
    #[serde(default)]
    pub cycles_done: usize,
    pub ops_done: u64,
    pub files_live: usize,
    pub crashes: u32,
    pub faults_injected: usize,
    pub violations_total: usize,
    #[serde(default)]
    pub storms: StormSummary,
    pub last_verdict: Option<String>,
    pub health_latest: Option<HealthSample>,
    pub health: HealthSummary,
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct SloChecks {
    /// SLO-3: daemon RSS p95 stays under the budget.
    pub rss_p95_within_budget: bool,
    pub rss_budget_bytes: u64,
    /// SLO-2: average CPU under load stays under the budget.
    pub cpu_avg_within_budget: bool,
    pub cpu_budget_percent: f64,
    /// Whether the memory grew over the run, or why the run cannot say it.
    #[serde(default)]
    pub memory: MemoryVerdict,
    /// SLO-5: every injected crash was followed by a converged phase
    /// with no loss.
    pub crashes_recovered_without_loss: bool,
    /// Every phase converged inside its deadline.
    pub every_phase_converged: bool,
    /// SLO-4: after each cut of the network, the failed-attempt rate of
    /// the daemon was below 5 % in the tenth minute. `None` when no cut
    /// reached its tenth minute in the run.
    #[serde(default)]
    pub failed_attempts_recovered: Option<bool>,
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct Report {
    pub status: Status,
    pub phases: Vec<PhaseRecord>,
    pub faults: Vec<FaultRecord>,
    /// The `config-reload` faults whose two changes the daemon applied.
    /// With such faults and a count of 0 the run tested no reload.
    #[serde(default)]
    pub config_reloads_applied: u64,
    pub violations: Vec<Violation>,
    /// The health of the `quiet` phases alone.
    #[serde(default)]
    pub quiet_health: HealthSummary,
    pub slo: SloChecks,
    pub daemon_errors: Vec<String>,
    /// The operations that applied, by side and kind, such as
    /// `cloud rename-dir`. A storm counts one time as `storm`, and each
    /// of its writes counts as its own kind.
    #[serde(default)]
    pub op_counts: std::collections::BTreeMap<String, u64>,
    /// Every storm of the run; the summary is in the status.
    #[serde(default)]
    pub storms: Vec<StormRecord>,
    /// Every round of a `person` run.
    #[serde(default)]
    pub rounds: Vec<crate::driver::RoundRecord>,
    /// What a run against Google Drive cost the test account.
    #[serde(default)]
    pub drive: Option<DriveRecord>,
}

/// The requests of a run against Google Drive.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct DriveRecord {
    /// The run folder in the test account.
    pub folder: String,
    /// The requests that the driver sent: the other device, the
    /// listings of the oracle, and its looks at the trash.
    pub driver_requests: u64,
    pub driver_requests_per_minute: f64,
    /// The requests that the daemon sent to the Drive API, counted in
    /// its debug log; refreshes of the access token are not in it.
    pub daemon_requests: u64,
    pub daemon_requests_per_minute: f64,
    /// False when rotation of the daemon log may have dropped lines:
    /// then the count is a lower bound.
    pub daemon_requests_complete: bool,
    /// The pauses of 60 s after an operation that Google refused as
    /// busy at every try.
    pub busy_pauses: u32,
    /// Each cut of the route between the daemon and Google Drive.
    #[serde(default)]
    pub network_cuts: Vec<NetworkCutRecord>,
}

/// One cut of the route between the daemon and Google Drive, and the
/// attempts of the daemon during it and after it.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct NetworkCutRecord {
    pub phase: usize,
    /// How long the route was cut.
    pub seconds: f64,
    /// The tunnels to Google that the proxy refused during the cut.
    pub refused_tunnels: u64,
    /// The attempts of the daemon while the route was cut, read when
    /// the phase of the cut ends.
    pub during: Option<Attempts>,
    /// The attempts of each minute after the route came back, up to the
    /// tenth, read when the tenth minute has passed.
    pub minutes_after: Vec<Attempts>,
    /// The failed-attempt rate of the tenth minute was below 5 %.
    pub recovered: Option<bool>,
}

/// The requests of the daemon to the Drive API in a span of time.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Attempts {
    pub attempts: u64,
    /// The attempts that failed: no answer, a rate limit, or an error
    /// of the server.
    pub failed: u64,
    /// Of the failed attempts, those that got no answer.
    pub unreachable: u64,
}

impl Attempts {
    /// The failed attempts are less than `share` of the attempts. A
    /// span with no attempt has no failed one either.
    pub fn failed_below(&self, share: f64) -> bool {
        (self.failed as f64) < share * self.attempts.max(1) as f64
    }
}

pub fn unix_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

pub fn write_json<T: serde::Serialize>(path: &Path, value: &T) -> Result<(), Failure> {
    write_text(path, &serde_json::to_string_pretty(value)?)
}

/// Writes `text` to `path` in one step: a reader sees the old file or
/// the new one.
pub fn write_text(path: &Path, text: &str) -> Result<(), Failure> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let temp = path.with_extension("json.tmp");
    std::fs::write(&temp, text)?;
    std::fs::rename(&temp, path)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_share_of_failed_attempts_counts_only_below_its_bound() {
        let attempts = |attempts, failed| Attempts {
            attempts,
            failed,
            unreachable: 0,
        };
        assert!(attempts(0, 0).failed_below(0.05), "no attempt, no failure");
        assert!(attempts(21, 1).failed_below(0.05));
        assert!(!attempts(20, 1).failed_below(0.05), "5 % is not below 5 %");
        assert!(!attempts(0, 1).failed_below(0.05));
    }
}
