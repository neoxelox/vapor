#![forbid(unsafe_code)]

use std::time::Duration;

pub mod config;
pub mod conflict;
pub mod constants;
pub mod device_id;
pub mod logging;
pub mod new_name;
pub mod paths;
pub mod runtime_paths;
pub mod statistics;
pub mod waits;

/// The two largest units of a time, without a zero: `45 s`, `12 min 5 s`,
/// `2 h`. A part of a second counts as one, so a wait never says `0 s` too
/// early. The Mac app words a time by the same rules (`Amounts.swift`).
pub fn duration_text(duration: Duration) -> String {
    const UNITS: [(u128, &str); 6] = [
        (31_536_000, "yr"),
        (2_592_000, "mo"),
        (86_400, "d"),
        (3_600, "h"),
        (60, "min"),
        (1, "s"),
    ];
    let seconds = duration.as_millis().div_ceil(1_000);
    let largest = (UNITS.iter())
        .position(|(size, _)| seconds >= *size)
        .unwrap_or(UNITS.len() - 1);
    let (size, unit) = UNITS[largest];
    let mut text = format!("{} {unit}", seconds / size);
    if let Some((next_size, next_unit)) = UNITS.get(largest + 1) {
        let amount = seconds % size / next_size;
        if amount > 0 {
            text.push_str(&format!(" {amount} {next_unit}"));
        }
    }
    text
}

/// A count as a person reads it: `31,310`, and from 100 000 on `122k` or
/// `1.2M`. The Mac app has the same rules (`Amounts.swift`).
pub fn count_text(count: u64) -> String {
    if count < 100_000 {
        return match (count / 1_000, count % 1_000) {
            (0, rest) => rest.to_string(),
            (thousands, rest) => format!("{thousands},{rest:03}"),
        };
    }
    let mut amount = count as f64 / 1_000.0;
    let mut unit = "k";
    // 999 700 is a million, and not a thousand thousands.
    for next in ["M", "B"] {
        if amount.round() >= 1_000.0 {
            amount /= 1_000.0;
            unit = next;
        }
    }
    let tenths = (amount * 10.0).round() / 10.0;
    if tenths < 10.0 && tenths.fract() != 0.0 {
        format!("{tenths:.1}{unit}")
    } else {
        format!("{amount:.0}{unit}")
    }
}

/// A size in the unit a person would use: `512 B`, `3.0 MiB`.
pub fn size_text(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KiB", "MiB", "GiB", "TiB"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{bytes} B")
    } else {
        format!("{value:.1} {}", UNITS[unit])
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ThrottleState {
    Idle,
    Light,
    Throttled,
    Suspended,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RunState {
    Starting,
    Running,
    Paused,
    Error,
    /// No sync profile exists: the daemon is up, answers status, and
    /// syncs nothing until the user sets one up.
    Unconfigured,
}

impl ThrottleState {
    /// The name `vapor status` and every surface print.
    pub fn wire_name(self) -> &'static str {
        use constants::throttle_state as names;
        match self {
            Self::Idle => names::IDLE,
            Self::Light => names::LIGHT,
            Self::Throttled => names::THROTTLED,
            Self::Suspended => names::SUSPENDED,
        }
    }
}

impl RunState {
    /// The name `vapor status` and every surface print.
    pub fn wire_name(self) -> &'static str {
        use constants::run_state as names;
        match self {
            Self::Starting => names::STARTING,
            Self::Running => names::RUNNING,
            Self::Paused => names::PAUSED,
            Self::Error => names::ERROR,
            Self::Unconfigured => names::UNCONFIGURED,
        }
    }
}

/// Thermal pressure tiers reported by the platform metrics sampler and
/// consumed by the throttle controller. Lives in `vapor-shared` so the
/// platform layer and the engine speak one type instead of mirroring it.
#[derive(
    Clone,
    Copy,
    Debug,
    Default,
    Eq,
    PartialEq,
    Ord,
    PartialOrd,
    serde::Serialize,
    serde::Deserialize,
)]
#[serde(rename_all = "snake_case")]
pub enum ThermalPressure {
    #[default]
    Nominal,
    Fair,
    Serious,
    Critical,
}

impl ThermalPressure {
    pub fn label(self) -> &'static str {
        match self {
            Self::Nominal => "nominal",
            Self::Fair => "fair",
            Self::Serious => "serious",
            Self::Critical => "critical",
        }
    }
}

/// One sample of every signal the throttle controller evaluates. Produced
/// by `core/platform`'s `PlatformMetricsSampler` implementations and
/// consumed by `core/daemon`'s throttle controller: a single shared type
/// so the two layers can never drift structurally.
#[derive(Clone, Copy, Debug, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct ThrottleInputs {
    pub on_battery: bool,
    pub low_power_mode: bool,
    pub thermal_pressure: ThermalPressure,
    pub system_cpu_load_percent: u8,
    pub vapor_cpu_load_percent: u8,
    pub network_error_rate_percent: u8,
    /// The speed of the network link this device is on, as the OS
    /// reports it for the interface; `None` when the host has no reader
    /// for it or the interface does not say. It is an upper bound (a
    /// fast LAN can sit behind a slow uplink) and only the starting
    /// point of the daemon's own capacity estimate, which its transfers
    /// then measure.
    pub link_speed_kbps: Option<u32>,
    pub user_active: bool,
    /// Resident memory of this process; `None` when the host has no
    /// sampler for it. Drives the memory ceiling and the utilization
    /// figure in `vapor status`.
    pub vapor_memory_bytes: Option<u64>,
    /// Physical memory of the device; `None` when unmeasured.
    pub device_memory_bytes: Option<u64>,
    /// The processor time that this process used since its start. The
    /// percentage above is a whole number, which says nothing about an
    /// idle daemon; the statistics count this one. `None` when unmeasured.
    pub vapor_cpu_time_millis: Option<u64>,
}

impl Default for ThrottleInputs {
    fn default() -> Self {
        Self {
            on_battery: false,
            low_power_mode: false,
            thermal_pressure: ThermalPressure::Nominal,
            system_cpu_load_percent: 10,
            vapor_cpu_load_percent: 2,
            network_error_rate_percent: 0,
            link_speed_kbps: None,
            user_active: false,
            vapor_memory_bytes: None,
            device_memory_bytes: None,
            vapor_cpu_time_millis: None,
        }
    }
}

/// Failure taxonomy shared by the retry policy, the durable queue, and the
/// provider trait. Providers classify their own failures with this enum so
/// the engine's retry machinery never has to parse error strings.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RetryFailureKind {
    Transient,
    RateLimited { retry_after: Option<Duration> },
    Authentication,
    Permanent,
}

impl RetryFailureKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::Transient => "transient",
            Self::RateLimited { .. } => "rate_limited",
            Self::Authentication => "authentication",
            Self::Permanent => "permanent",
        }
    }
}

/// Provider-neutral error taxonomy. Every provider classifies its
/// failures with this enum; the engine maps it onto [`RetryFailureKind`]
/// for retry scheduling and keeps the richer classification for
/// diagnostics and race resolution (`NotFound` and `PreconditionFailed`
/// carry meaning the retry policy alone does not need).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ProviderErrorKind {
    /// Recoverable environment failure (network blip, EINTR, 5xx).
    Transient,
    /// The provider asked us to slow down (429; quota exhaustion).
    RateLimited { retry_after: Option<Duration> },
    /// Credentials are missing, expired beyond refresh, or revoked.
    Authentication,
    /// The secret store cannot be asked for the sign-in now (a locked
    /// keychain, a keyring service that is away). The sign-in may be
    /// there: nothing asks for a new one, and the call is tried again.
    StoreUnavailable,
    /// The remote object changed underneath the planned operation
    /// (etag/revision mismatch, concurrent writer). Retryable after
    /// re-planning against fresh remote state.
    PreconditionFailed,
    /// The remote object does not exist. Terminal for the operation as
    /// planned, but callers may treat it as convergence (deleting a
    /// file that is already gone is success, not failure).
    NotFound,
    /// The provider's cloud sync root itself is gone or unreachable
    /// (deleted out from under a running daemon, unmounted volume,
    /// remote folder removed). Self-healing: the engine blocks new work,
    /// re-ensures the root, and reconciles: individual intents must
    /// wait, not fail terminally.
    CloudRootUnavailable,
    /// The cloud has no room for the upload (the account's storage
    /// quota, a full disk behind the cloud folder). Nothing is wrong
    /// with the file: the upload waits and is tried again, and the
    /// user is told to free space. Downloads and deletions go on, and a
    /// deletion is what frees the room.
    StorageFull,
    /// This device has no room for a download: the volume of the local
    /// folder cannot hold its payload and still keep its reserve, or a
    /// write of the payload found no room. Nothing is wrong with the
    /// file: the download waits, with no try spent, and comes down when
    /// the volume has room. Uploads go on.
    DeviceFull,
    /// The file of a transfer changed while it was read, a program still
    /// writes it, or the file of an upload was gone when the upload
    /// opened it. Nothing is wrong with the transfer: it waits,
    /// with no try spent, and the event of the file when it stays the
    /// same starts it again.
    SourceChanged,
    /// The cloud has no folder at the path of the folder that the engine
    /// knows above an object it writes: it went, or it has another name
    /// or another place. Nothing is made and nothing is written: the
    /// write waits, with no try spent, for news of the folder.
    FolderGone,
    /// The cloud folder holds an entry whose name it cannot tell from
    /// the one that a write asks for (`Photos` for `photos`, on a disk
    /// that folds case), or a file has the name of a folder on the way.
    /// Nothing is written. It is not the name of the write that is wrong,
    /// and no retry helps while both names stay.
    NameTaken,
    /// Anything that will keep failing no matter how often we retry.
    Permanent,
}

impl ProviderErrorKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::Transient => "transient",
            Self::RateLimited { .. } => "rate_limited",
            Self::Authentication => "authentication",
            Self::StoreUnavailable => "store_unavailable",
            Self::PreconditionFailed => "precondition_failed",
            Self::NotFound => "not_found",
            Self::CloudRootUnavailable => "cloud_root_unavailable",
            Self::StorageFull => "storage_full",
            Self::DeviceFull => "device_full",
            Self::SourceChanged => "source_changed",
            Self::FolderGone => "folder_gone",
            Self::NameTaken => "name_taken",
            Self::Permanent => "permanent",
        }
    }

    /// Collapses the provider taxonomy onto the retry taxonomy the durable
    /// queue schedules with. `PreconditionFailed` retries as transient
    /// (the re-lease re-plans against fresh remote state); `NotFound`
    /// finalizes as permanent unless the caller already resolved it as
    /// convergence.
    pub fn retry_classification(self) -> RetryFailureKind {
        match self {
            Self::Transient => RetryFailureKind::Transient,
            Self::RateLimited { retry_after } => RetryFailureKind::RateLimited { retry_after },
            Self::Authentication => RetryFailureKind::Authentication,
            Self::StoreUnavailable => RetryFailureKind::Transient,
            Self::PreconditionFailed => RetryFailureKind::Transient,
            // Self-healing condition: the runtime blocks admission and
            // re-ensures the root, so the intent retries once sync
            // resumes instead of finalizing into failed_intents.
            Self::CloudRootUnavailable => RetryFailureKind::Transient,
            // The executor waits on these kinds itself, with no attempt
            // spent; a caller that only has the retry class retries.
            Self::StorageFull | Self::DeviceFull => RetryFailureKind::Transient,
            Self::SourceChanged => RetryFailureKind::Transient,
            Self::FolderGone | Self::NameTaken => RetryFailureKind::Transient,
            Self::NotFound | Self::Permanent => RetryFailureKind::Permanent,
        }
    }
}

/// Direction selector for a sync scope. `TwoWay` is the default
/// and the historical behavior; the one-way modes are strict mirrors and
/// opt-in per profile. Full design: `docs/architecture/sync-modes.md`.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum SyncMode {
    #[default]
    TwoWay,
    PullOnly,
    PushOnly,
}

impl SyncMode {
    /// The wire/config value (`vapor.json` `syncMode` field).
    pub fn as_config_value(self) -> &'static str {
        match self {
            Self::TwoWay => crate::constants::sync_mode::TWO_WAY,
            Self::PullOnly => crate::constants::sync_mode::PULL_ONLY,
            Self::PushOnly => crate::constants::sync_mode::PUSH_ONLY,
        }
    }

    /// Parses a config value; `None` for unknown values so callers can
    /// surface an actionable error instead of silently defaulting a
    /// destructive mode selector.
    pub fn from_config_value(raw: &str) -> Option<Self> {
        match raw.trim() {
            v if v == crate::constants::sync_mode::TWO_WAY => Some(Self::TwoWay),
            v if v == crate::constants::sync_mode::PULL_ONLY => Some(Self::PullOnly),
            v if v == crate::constants::sync_mode::PUSH_ONLY => Some(Self::PushOnly),
            _ => None,
        }
    }

    /// Whether local changes may propagate to the cloud in this mode.
    pub fn allows_local_to_remote(self) -> bool {
        !matches!(self, Self::PullOnly)
    }

    /// Whether remote changes may propagate to local in this mode.
    pub fn allows_remote_to_local(self) -> bool {
        !matches!(self, Self::PushOnly)
    }

    /// One-way modes are strict mirrors: the subordinate side is driven to
    /// exactly match the source, permanently overwriting divergence.
    pub fn is_strict_mirror(self) -> bool {
        !matches!(self, Self::TwoWay)
    }
}

/// The `userActivity` setting: who counts as a user at the device on a
/// host that gives no input signal. See `constants::user_activity`.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum UserActivitySetting {
    #[default]
    Auto,
    Always,
    Never,
}

impl UserActivitySetting {
    pub fn as_config_value(self) -> &'static str {
        match self {
            Self::Auto => crate::constants::user_activity::AUTO,
            Self::Always => crate::constants::user_activity::ALWAYS,
            Self::Never => crate::constants::user_activity::NEVER,
        }
    }

    pub fn from_config_value(raw: &str) -> Option<Self> {
        match raw.trim() {
            v if v == crate::constants::user_activity::AUTO => Some(Self::Auto),
            v if v == crate::constants::user_activity::ALWAYS => Some(Self::Always),
            v if v == crate::constants::user_activity::NEVER => Some(Self::Never),
            _ => None,
        }
    }
}

impl serde::Serialize for UserActivitySetting {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.as_config_value())
    }
}

impl<'de> serde::Deserialize<'de> for UserActivitySetting {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = String::deserialize(deserializer)?;
        Self::from_config_value(&raw).ok_or_else(|| {
            serde::de::Error::custom(format!(
                "expected one of [{}], got '{raw}'",
                crate::constants::user_activity::ALL.join(", ")
            ))
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StatusSnapshot {
    pub run_state: RunState,
    pub throttle_state: ThrottleState,
    /// Why the run state is what it is (what is watched, what blocks
    /// sync, which decision is waited on).
    pub reason: String,
    /// Why the throttle state is what it is.
    pub throttle_reason: String,
}

impl Default for StatusSnapshot {
    fn default() -> Self {
        Self {
            run_state: RunState::Starting,
            throttle_state: ThrottleState::Light,
            reason: "starting up".to_string(),
            throttle_reason: String::new(),
        }
    }
}

impl StatusSnapshot {
    pub fn with_reason(mut self, reason: impl Into<String>) -> Self {
        self.reason = reason.into();
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The same table as the one of `Amounts.swift`: a terminal and the app
    /// word a time the same way.
    #[test]
    fn a_time_has_its_two_largest_units_and_no_zero() {
        let (minute, hour, day) = (60, 3_600, 86_400);
        for (seconds, words) in [
            (0, "0 s"),
            (45, "45 s"),
            (60, "1 min"),
            (125, "2 min 5 s"),
            (59 * minute + 59, "59 min 59 s"),
            (2 * hour, "2 h"),
            (2 * hour + 5 * minute + 59, "2 h 5 min"),
            (day, "1 d"),
            (3 * day + 4 * hour, "3 d 4 h"),
            (3 * day + 59 * minute, "3 d"),
            (40 * day, "1 mo 10 d"),
            (800 * day, "2 yr 2 mo"),
        ] {
            assert_eq!(duration_text(Duration::from_secs(seconds)), words);
        }
        assert_eq!(duration_text(Duration::from_millis(1)), "1 s");
    }

    /// The same table as the one of `Amounts.swift`.
    #[test]
    fn a_long_count_is_short() {
        for (count, words) in [
            (0, "0"),
            (31_310, "31,310"),
            (99_999, "99,999"),
            (100_000, "100k"),
            (121_599, "122k"),
            (999_499, "999k"),
            (999_700, "1M"),
            // A tie goes up, on both sides.
            (1_050_000, "1.1M"),
            (1_250_000, "1.3M"),
            (1_234_567, "1.2M"),
            (9_960_000, "10M"),
            (12_345_678, "12M"),
            (2_500_000_000, "2.5B"),
        ] {
            assert_eq!(count_text(count), words);
        }
    }

    #[test]
    fn default_snapshot_starts_in_starting_state() {
        let snapshot = StatusSnapshot::default();
        assert_eq!(snapshot.run_state, RunState::Starting);
        assert_eq!(snapshot.throttle_state, ThrottleState::Light);
    }

    #[test]
    fn reason_builder_overrides_reason_text() {
        let snapshot = StatusSnapshot::default().with_reason("idle");
        assert_eq!(snapshot.reason, "idle");
    }

    #[test]
    fn pressure_labels_are_lowercase_identifiers() {
        assert_eq!(ThermalPressure::Critical.label(), "critical");
        assert_eq!(
            RetryFailureKind::RateLimited { retry_after: None }.label(),
            "rate_limited"
        );
    }
}
