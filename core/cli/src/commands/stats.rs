//! `vapor stats`: how well Vapor works, in numbers.
//!
//! The daemon counts and writes ([`vapor_daemon::statistics`]). This command
//! adds what the daemon holds in memory to what the file has, and asks
//! [`vapor_shared::statistics`] what it says. With no daemon the file alone
//! answers.
//!
//! Nothing that leaves this command names a file, a folder, an account, or
//! the device of a person: a profile is a number here, and the types have no
//! field for a text.

use std::fmt::{self, Write as _};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::Serialize;
use vapor_daemon::profiles::ResolvedProfile;
use vapor_daemon::resource_budget::{EffectiveBudgetConfig, LimitsInEffect};
use vapor_daemon::statistics::{History, StatisticsError, read_history};
use vapor_ipc::StatsResponse;
use vapor_platform::PlatformMetricsSampler;
use vapor_shared::constants::{self, statistics as words};
use vapor_shared::statistics::{
    Answer, Counts, Detail, Now, Number, Open, PartValue, Period, Range, RequestsDetail, Row,
    Summary, TimesDetail,
};
use vapor_shared::{config, count_text, runtime_paths};

use super::ipc::{self, IpcCliError};

/// How often the file and the daemon are asked again when a write came in
/// between.
const TRIES: usize = 3;

const NO_ANSWER: &str = "The daemon gives no answer now";
const NOT_RUNNING: &str = "Vapor does not run now";

#[derive(Debug)]
pub enum StatsError {
    File(StatisticsError),
    /// No profile has this id, and none had it as far as the numbers go.
    NoProfile(String),
    Output(PathBuf, std::io::Error),
}

impl fmt::Display for StatsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::File(error) => write!(f, "cannot read the statistics: {error}"),
            Self::NoProfile(id) => write!(f, "no profile '{id}' (see `vapor profiles list`)"),
            Self::Output(path, error) => write!(f, "cannot write {}: {error}", path.display()),
        }
    }
}

impl std::error::Error for StatsError {}

/// Everything that the answers are made from.
pub struct Reading {
    rows: Vec<Row>,
    now: Now,
    /// Why the numbers are the ones of the file alone. `None` when a
    /// daemon answered.
    no_daemon: Option<&'static str>,
    limits: Limits,
    profiles: Vec<ResolvedProfile>,
    /// The profile that is asked for.
    profile: Option<String>,
}

#[derive(Clone, Copy, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct Limits {
    processor_percent: u8,
    memory_percent: u8,
    bandwidth_percent: u8,
    idle_boost: bool,
    boost_processor_percent: u8,
    boost_memory_percent: u8,
    boost_bandwidth_percent: u8,
    concurrent_transfers: Option<usize>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Device {
    system: &'static str,
    system_version: Option<String>,
    model: Option<String>,
    cores: u64,
    memory_bytes: Option<u64>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ExportedProfile {
    number: usize,
    provider: &'static str,
    sync_mode: &'static str,
    enabled: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ExportedRange {
    summary: Summary,
    detail: Detail,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ExportedRow<'a> {
    /// The number of the profile, 0 for the whole daemon, and `null` for a
    /// profile that is gone.
    profile: Option<usize>,
    span_seconds: u64,
    began: u64,
    counts: &'a Counts,
}

/// The file that `vapor stats --export` writes.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Export<'a> {
    schema_version: u32,
    made_at: u64,
    utc_offset_minutes: i64,
    vapor_version: &'static str,
    vapor_commit: &'static str,
    running: bool,
    device: Device,
    limits: Limits,
    profiles: Vec<ExportedProfile>,
    step_ends_millis: &'static [u64],
    ranges: Vec<ExportedRange>,
    rows: Vec<ExportedRow<'a>>,
}

/// Reads the statistics, for `profile` alone or for all.
pub fn read(profile: Option<String>) -> Result<Reading, StatsError> {
    let state_directory = runtime_paths::state_directory();
    let (history, live) = read_both(ipc::stats, || read_history(&state_directory))?;
    let mut rows = history.rows;
    let mut no_daemon = match live {
        Ok(live) => {
            rows.extend(live);
            None
        }
        Err(error) => Some(why_no_answer(&error)),
    };

    let load = config::load_from(&crate::resolve_configuration_path());
    let budget = EffectiveBudgetConfig::from(&LimitsInEffect::of(&load.config));
    let profiles = vapor_daemon::profiles::resolve_profiles(&load.config);
    if let Some(id) = &profile
        && !profiles.iter().any(|known| known.id == *id)
        && (id == words::WHOLE_DAEMON || !rows.iter().any(|row| row.profile == *id))
    {
        return Err(StatsError::NoProfile(id.clone()));
    }
    // A daemon that did not answer once is not asked a second time.
    let mut open = Open::default();
    if no_daemon.is_none() {
        match what_is_open(profile.as_deref()) {
            Ok(found) => open = found,
            Err(error) => no_daemon = Some(why_no_answer(&error)),
        }
    }
    let device_memory = vapor_platform::NativePlatformMetricsSampler::for_current_host()
        .sample()
        .device_memory_bytes;
    let now = SystemTime::now();
    Ok(Reading {
        rows,
        now: Now {
            now_ms: super::when::now_ms(),
            utc_offset_ms: vapor_platform::time::utc_offset_millis(now),
            // A daemon that is slow to answer runs.
            running: no_daemon != Some(NOT_RUNNING),
            open,
            cores: std::thread::available_parallelism().map_or(1, |cores| cores.get() as u64),
            processor_limit_percent: budget.cpu_percent,
            memory_limit_bytes: device_memory
                .map(|bytes| bytes / 100 * u64::from(budget.memory_percent)),
        },
        no_daemon,
        limits: Limits {
            processor_percent: budget.cpu_percent,
            memory_percent: budget.memory_percent,
            bandwidth_percent: budget.bandwidth_percent,
            idle_boost: budget.boost_enabled,
            boost_processor_percent: budget.boost_cpu_percent,
            boost_memory_percent: budget.boost_memory_percent,
            boost_bandwidth_percent: budget.boost_bandwidth_percent,
            concurrent_transfers: budget.concurrent_transfers,
        },
        profiles,
        profile,
    })
}

fn why_no_answer(error: &IpcCliError) -> &'static str {
    if error.is_no_daemon() {
        NOT_RUNNING
    } else {
        NO_ANSWER
    }
}

/// Only a file that the user names is written over.
fn write_file(path: &Path, text: &str, is_named: bool) -> std::io::Result<()> {
    let mut file = std::fs::File::options()
        .write(true)
        .create(true)
        .truncate(true)
        .create_new(!is_named)
        .open(path)?;
    std::io::Write::write_all(&mut file, text.as_bytes())
}

/// What is not right at this moment, for `profile` alone or for all. The
/// status alone says what waits for the user, so an answer with no age of
/// the oldest wait is one too.
fn what_is_open(profile: Option<&str>) -> Result<Open, IpcCliError> {
    let is_asked = |id: &str| profile.is_none_or(|asked| asked == id);
    let status = ipc::status()?;
    let rows = || status.profiles.iter().filter(|row| is_asked(&row.id));
    let oldest_ms = ipc::diagnostics().ok().and_then(|waiting| {
        let asked = waiting
            .items
            .iter()
            .filter(|item| is_asked(&item.profile_id));
        asked.map(|item| item.elapsed_ms).max()
    });
    Ok(Open {
        failures: rows().map(|row| row.failed + row.blocked).sum(),
        held_profiles: rows()
            .filter(|row| {
                row.suspended
                    || row.sign_in_required
                    || row.run.state == constants::run_state::ERROR
            })
            .count() as u64,
        paused: rows().next().is_some()
            && rows().all(|row| row.run.state == constants::run_state::PAUSED),
        queued: rows().map(|row| row.queued).sum(),
        oldest_wait_seconds: oldest_ms.map(|elapsed| elapsed / 1_000),
    })
}

/// The rows of the file, and the ones that the daemon did not write yet, or
/// why it gave none. A write between the two reads would let some rows count
/// two times, so they are read again then.
fn read_both(
    mut ask: impl FnMut() -> Result<StatsResponse, IpcCliError>,
    mut read: impl FnMut() -> Result<History, StatisticsError>,
) -> Result<(History, Result<Vec<Row>, IpcCliError>), StatsError> {
    let mut tries = 1;
    loop {
        let live = ask();
        let history = read().map_err(StatsError::File)?;
        let live = match live {
            Ok(live) => live,
            Err(error) => return Ok((history, Err(error))),
        };
        if live.written.is_none() || live.written == history.writes || tries == TRIES {
            let rows = live
                .rows
                .into_iter()
                .map(|row| Row {
                    profile: row.profile_id,
                    span_seconds: row.span_seconds,
                    began_ms: row.began_ms,
                    counts: row.counts,
                })
                .collect();
            return Ok((history, Ok(rows)));
        }
        tries += 1;
    }
}

impl Reading {
    fn period(&self, range: Range) -> Period {
        Period::of(range, &self.rows, self.profile.as_deref(), self.now)
    }

    /// The answer of `--json`, with the numbers behind it for `full`.
    pub fn json(&self, range: Range, full: bool) -> serde_json::Result<String> {
        let period = self.period(range);
        if full {
            serde_json::to_string_pretty(&ExportedRange {
                summary: period.summary(),
                detail: period.detail(),
            })
        } else {
            serde_json::to_string_pretty(&period.summary())
        }
    }

    /// The number that stands for a profile outside this device.
    fn number_of(&self, id: &str) -> Option<usize> {
        if id == words::WHOLE_DAEMON {
            return Some(0);
        }
        let place = self.profiles.iter().position(|known| known.id == id)?;
        Some(place + 1)
    }

    fn exported_profiles(&self) -> Vec<ExportedProfile> {
        self.profiles
            .iter()
            .enumerate()
            .map(|(place, profile)| ExportedProfile {
                number: place + 1,
                provider: match profile.provider_kind.as_str() {
                    constants::provider::FILESYSTEM => constants::provider::FILESYSTEM,
                    constants::provider::GDRIVE => constants::provider::GDRIVE,
                    _ => "other",
                },
                sync_mode: profile.scope.sync_mode.as_config_value(),
                enabled: profile.enabled,
            })
            .collect()
    }

    fn device(&self) -> Device {
        Device {
            system: std::env::consts::OS,
            system_version: vapor_platform::device::system_version(),
            model: vapor_platform::device::model(),
            cores: self.now.cores,
            memory_bytes: self
                .now
                .memory_limit_bytes
                .map(|limit| limit / u64::from(self.limits.memory_percent.max(1)) * 100),
        }
    }

    /// The whole export: every range, and the rows behind them. The short
    /// rows are the ones of the last day, the hours the ones of a week.
    fn export(&self) -> serde_json::Result<String> {
        let since = |days: u64| self.now.now_ms.saturating_sub(days * 86_400_000);
        let rows = self
            .rows
            .iter()
            .filter(|row| match row.span_seconds {
                words::SHORT_SPAN_SECONDS => row.began_ms >= since(1),
                _ => row.began_ms >= since(7),
            })
            .map(|row| ExportedRow {
                profile: self.number_of(&row.profile),
                span_seconds: row.span_seconds,
                began: row.began_ms,
                counts: &row.counts,
            })
            .collect();
        serde_json::to_string(&Export {
            schema_version: words::SCHEMA_VERSION,
            made_at: self.now.now_ms,
            utc_offset_minutes: self.now.utc_offset_ms / 60_000,
            vapor_version: vapor_daemon::build_info::VERSION,
            vapor_commit: vapor_daemon::build_info::GIT_COMMIT_SHORT,
            running: self.now.running,
            device: self.device(),
            limits: self.limits,
            profiles: self.exported_profiles(),
            step_ends_millis: &words::STEP_ENDS_MILLIS,
            ranges: Range::ALL
                .into_iter()
                .map(|range| {
                    let period = self.period(range);
                    ExportedRange {
                        summary: period.summary(),
                        detail: period.detail(),
                    }
                })
                .collect(),
            rows,
        })
    }

    /// Writes the export to `file`, or to a new file in the current folder
    /// that is named after this moment. Returns where it is.
    pub fn write_export(&self, file: Option<PathBuf>) -> Result<PathBuf, StatsError> {
        let is_named = file.is_some();
        let path = file.unwrap_or_else(|| {
            let (date, time) = self.date_and_time(self.now.now_ms);
            PathBuf::from(format!(
                "vapor-statistics-{date}-{}.json",
                time.replace(':', "")
            ))
        });
        let text = self
            .export()
            .map_err(|error| StatsError::Output(path.clone(), error.into()))?;
        write_file(&path, &text, is_named)
            .map_err(|error| StatsError::Output(path.clone(), error))?;
        Ok(path)
    }

    /// `2026-12-25` and `22:10`, in the time of the device.
    fn date_and_time(&self, epoch_ms: u64) -> (String, String) {
        let local = epoch_ms.saturating_add_signed(self.now.utc_offset_ms);
        let time = vapor_platform::time::utc_time(UNIX_EPOCH + Duration::from_millis(local));
        (
            format!("{:04}-{:02}-{:02}", time.year, time.month, time.day),
            format!("{:02}:{:02}", time.hour, time.minute),
        )
    }

    /// What `vapor stats` prints: one look, in a few lines.
    pub fn glance(&self, range: Range) -> String {
        let period = self.period(range);
        let summary = period.summary();
        let mut out = format!("{}\n", summary.verdict.text);
        if let Some(action) = &summary.verdict.action {
            let _ = writeln!(out, "{}", action.text);
        }
        if let Some(why) = self.no_daemon {
            let _ = writeln!(out, "{why}. These are the numbers that it wrote last.");
        }
        out.push('\n');
        let _ = writeln!(out, "{:<16}{}", "Range", when(range));
        let _ = writeln!(
            out,
            "{:<16}{}",
            "Files synced",
            count_text(summary.files.value)
        );
        let detail = period.detail();
        for answer in &summary.answers {
            let (name, text) = told(answer, &detail);
            let _ = writeln!(out, "{name:<16}{text}");
        }
        out
    }

    /// The text of `--text`: short enough for a chat, with everything that
    /// tells a healthy daemon from one that is not.
    pub fn text(&self, range: Range) -> String {
        let period = self.period(range);
        let (summary, detail) = (period.summary(), period.detail());
        let device = self.device();
        let mut out = String::new();
        let mut line = |text: String| {
            out.push_str(text.trim_end());
            out.push('\n');
        };
        let (date, time) = self.date_and_time(self.now.now_ms);
        line(format!(
            "VAPOR STATISTICS  {date} {time}  range: {}  (numbers only, no names)",
            summary.range
        ));
        line(String::new());
        line(format!(
            "VERDICT  {}: {}",
            summary.verdict.state, summary.verdict.code
        ));
        line(format!("  {}", summary.verdict.text));
        line(String::new());
        line(format!(
            "Vapor {} ({}), {} {}, {}, {} cores{}",
            vapor_daemon::build_info::VERSION,
            vapor_daemon::build_info::GIT_COMMIT_SHORT,
            device.system,
            device.system_version.as_deref().unwrap_or("?"),
            device.model.as_deref().unwrap_or("unknown model"),
            device.cores,
            device
                .memory_bytes
                .map(|bytes| format!(", {}", vapor_shared::size_text(bytes)))
                .unwrap_or_default(),
        ));
        line(format!(
            "Limits: processor {}%, memory {}%, bandwidth {}%, idle boost {}",
            self.limits.processor_percent,
            self.limits.memory_percent,
            self.limits.bandwidth_percent,
            if self.limits.idle_boost { "on" } else { "off" },
        ));
        let profiles: Vec<String> = self
            .exported_profiles()
            .iter()
            .map(|profile| {
                format!(
                    "{} {} {}{}",
                    profile.number,
                    profile.provider,
                    profile.sync_mode,
                    if profile.enabled { "" } else { " (off)" }
                )
            })
            .collect();
        line(format!(
            "Ran {}. Starts: {}, after an end that nobody asked for: {}{}",
            time_text(summary.running_seconds as f64),
            detail.starts,
            detail.stops,
            self.no_daemon
                .map(|why| format!(". {why}"))
                .unwrap_or_default(),
        ));
        line(format!(
            "Profiles: {}{}",
            if profiles.is_empty() {
                "none".to_string()
            } else {
                profiles.join(", ")
            },
            self.profile
                .as_deref()
                .map(|id| match self.number_of(id) {
                    Some(number) => format!(". Only profile {number} is counted"),
                    None => ". Only a removed profile is counted".to_string(),
                })
                .unwrap_or_default(),
        ));
        line(String::new());

        line(format!(
            "SPEED  {} files synced, {} with a time, {} not seen live",
            count_text(detail.files_synced),
            count_text(detail.files_timed),
            count_text(detail.files_not_seen_live)
        ));
        for (name, times) in [
            ("save to cloud", &detail.device_to_cloud),
            ("cloud to here", &detail.cloud_to_device),
        ] {
            if times.files > 0 {
                line(format!("  {name}    {}", times_text(times)));
                line(format!("    for a file  {}", parts_text(&times.parts)));
            }
        }
        if detail.device_to_cloud.files > 0 {
            let sizes: Vec<String> = ["to 256 KB", "to 10 MB", "larger"]
                .into_iter()
                .zip(&detail.device_to_cloud_by_size)
                .filter_map(|(name, median)| {
                    median.map(|median| format!("{name} {}", time_text(median.as_f64())))
                })
                .collect();
            line(format!("    by size     {}", sizes.join("  ")));
        }
        line(String::new());

        let bytes_of = |id: &str| {
            summary
                .answers
                .iter()
                .filter_map(|answer| answer.parts.as_ref())
                .flatten()
                .find(|part| part.id == id)
                .map_or(0, |part| part.value.as_f64() as u64)
        };
        line(format!(
            "DATA  sent {}, received {}{}",
            vapor_shared::size_text(bytes_of(words::PART_SENT)),
            vapor_shared::size_text(bytes_of(words::PART_RECEIVED)),
            match (detail.moved_kbps, detail.allowed_kbps) {
                (Some(moved), Some(allowed)) => format!(
                    ". Moved at {} Mbit/s, the limit allows {}",
                    megabits(moved),
                    megabits(allowed)
                ),
                _ => String::new(),
            }
        ));
        let percent = |value: Option<Number>| {
            value.map_or("not measured".to_string(), |value| {
                format!("{}%", value.as_f64())
            })
        };
        line(format!(
            "COST  processor {} on average, {} while idle (limit {}%)",
            percent(detail.processor_percent),
            percent(detail.idle_processor_percent),
            self.limits.processor_percent
        ));
        if let (Some(average), Some(most)) = (detail.memory_average_bytes, detail.memory_most_bytes)
        {
            line(format!(
                "  memory {} on average, {} at most",
                vapor_shared::size_text(average.as_f64() as u64),
                vapor_shared::size_text(most)
            ));
        }
        line(format!("  these statistics: {} ms", detail.own_cost_millis));
        for answer in &summary.answers {
            if answer.id == words::ANSWER_SLOWED {
                line(format!("SLOWED  {}", told(answer, &detail).1));
            }
        }
        line(format!(
            "TROUBLES  {} tries failed, {} failed for good, {} conflicts, {} events lost",
            count_text(detail.failed_tries),
            count_text(detail.failed_for_good),
            count_text(detail.conflicts),
            count_text(detail.lost_events)
        ));
        if self.no_daemon.is_none() {
            line(format!(
                "NOW  {} files fail, {} in the queue{}, {} profiles wait for the user",
                count_text(detail.open_failures),
                count_text(detail.queued),
                detail
                    .oldest_wait_seconds
                    .map(|wait| format!(" (the oldest for {})", time_text(wait as f64)))
                    .unwrap_or_default(),
                detail.held_profiles
            ));
        }
        if !detail.requests.is_empty() {
            let (mut sent, mut refused, mut failed) = (0, 0, 0);
            let mut kinds = Vec::new();
            for kind in &detail.requests {
                sent += kind.sent;
                refused += kind.refused;
                failed += kind.failed;
                kinds.push(format!("{} {}", kind.kind, count_text(kind.sent)));
            }
            line(format!(
                "REQUESTS  {}, {} refused, {} failed: {}",
                count_text(sent),
                count_text(refused),
                count_text(failed),
                kinds.join(", ")
            ));
        }
        line(String::new());

        for row in self.table(&summary) {
            line(row);
        }
        let of = |hit: bool, proved: bool| {
            let rules: Vec<String> = detail
                .rules
                .iter()
                .filter(|rule| rule.proved == proved && (rule.hit == hit || !proved))
                .map(|rule| {
                    format!(
                        "{} ({} {}, limit {}{})",
                        rule.code,
                        rule.value,
                        rule.unit,
                        rule.limit,
                        if rule.enough { "" } else { ", too few to say" }
                    )
                })
                .collect();
            if rules.is_empty() {
                "none".to_string()
            } else {
                rules.join(", ")
            }
        };
        line(format!("RULES  hit: {}", of(true, true)));
        line(format!("  not proved yet: {}", of(false, false)));
        out
    }

    /// The speed and the refused requests by the step of the range, with no
    /// steps before the first one that has a number.
    fn table(&self, summary: &Summary) -> Vec<String> {
        let series = |id: &str| summary.answers.iter().find(|answer| answer.id == id);
        let Some(speed) = series(words::ANSWER_SPEED) else {
            return Vec::new();
        };
        let refused = series(words::ANSWER_REQUESTS).and_then(|answer| answer.second.as_ref());
        let number = |point: Option<Option<Number>>| point.flatten().map(Number::as_f64);
        struct Column {
            at: u64,
            speed: Option<f64>,
            refused: Option<f64>,
        }
        let columns: Vec<Column> = speed
            .series
            .iter()
            .enumerate()
            .map(|(step, point)| Column {
                at: point.at,
                speed: number(Some(point.value)),
                refused: number(
                    refused
                        .and_then(|refused| refused.series.get(step))
                        .map(|point| point.value),
                ),
            })
            .skip_while(|column| column.speed.is_none() && column.refused.is_none())
            .collect();
        if columns.is_empty() {
            return Vec::new();
        }
        let by_the_hour = summary.range == words::RANGE_TODAY;
        let row = |name: &str, cell: &dyn Fn(&Column) -> String| {
            let cells: Vec<String> = columns
                .iter()
                .map(|column| format!("{:>5}", cell(column)))
                .collect();
            format!("{name:<11}{}", cells.join(""))
        };
        let round = |value: Option<f64>| {
            value.map_or("-".to_string(), |value| format!("{}", value.round()))
        };
        let mut rows = vec![
            row(if by_the_hour { "BY HOUR" } else { "BY DAY" }, &|column| {
                let (date, time) = self.date_and_time(column.at);
                if by_the_hour {
                    time[..2].to_string()
                } else {
                    // A week has four steps in a day, and names it one time.
                    if time == "00:00" || summary.range == words::RANGE_MONTH {
                        date[8..].to_string()
                    } else {
                        String::new()
                    }
                }
            }),
            row("speed s", &|column| round(column.speed)),
        ];
        if refused.is_some() {
            rows.push(row("refused %", &|column| round(column.refused)));
        }
        rows.push(String::new());
        rows
    }
}

fn when(range: Range) -> &'static str {
    match range {
        Range::Today => "today",
        Range::Week => "the last 7 days",
        Range::Month => "the last 30 days",
    }
}

/// An answer as a line for a person: its name, and what it says.
fn told(answer: &Answer, detail: &Detail) -> (&'static str, String) {
    let value = answer.value.map(Number::as_f64);
    let second = answer
        .second
        .as_ref()
        .and_then(|second| second.value)
        .map(Number::as_f64);
    let nothing = || "nothing measured yet".to_string();
    match answer.id {
        words::ANSWER_SPEED => (
            "Speed",
            match (value, second) {
                (None, None) => nothing(),
                (value, second) => {
                    let mut parts = Vec::new();
                    if let Some(value) = value {
                        parts.push(format!("{} from a save to the cloud", time_text(value)));
                    }
                    if let Some(second) = second {
                        parts.push(format!("{} from the cloud to here", time_text(second)));
                    }
                    parts.join(", ")
                }
            },
        ),
        words::ANSWER_DATA => (
            "Data",
            answer
                .parts
                .iter()
                .flatten()
                .map(|part| {
                    format!(
                        "{} {}",
                        vapor_shared::size_text(part.value.as_f64() as u64),
                        part.id
                    )
                })
                .collect::<Vec<_>>()
                .join(", "),
        ),
        words::ANSWER_IMPACT => (
            "Impact",
            match (value, second) {
                (Some(processor), memory) => format!(
                    "{processor}% of the processor{}",
                    memory
                        .map(|bytes| format!(
                            ", {} of memory",
                            vapor_shared::size_text(bytes as u64)
                        ))
                        .unwrap_or_default()
                ),
                (None, _) => nothing(),
            },
        ),
        words::ANSWER_SLOWED => (
            "Slowed",
            match value {
                Some(seconds) if seconds > 0.0 => format!(
                    "{}: {}",
                    time_text(seconds),
                    parts_text(answer.parts.as_deref().unwrap_or_default())
                ),
                _ => "never".to_string(),
            },
        ),
        words::ANSWER_TROUBLES => ("Troubles", {
            let count = |id: &str| {
                let parts = answer.parts.iter().flatten();
                let mut of = parts.filter(|part| part.id == id);
                of.next().map_or(0, |part| part.value.as_f64() as u64)
            };
            let told: Vec<String> = [
                (
                    count(words::PART_FAILED_TRIES),
                    "failed try",
                    "failed tries",
                ),
                (count(words::PART_OPEN), "file fails now", "files fail now"),
                (
                    count(words::PART_RESTARTS),
                    "restart that nobody asked for",
                    "restarts that nobody asked for",
                ),
            ]
            .into_iter()
            .filter(|(count, ..)| *count > 0)
            .map(|(count, one, many)| {
                let what = if count == 1 { one } else { many };
                format!("{} {what}", count_text(count))
            })
            .collect();
            if told.is_empty() {
                "none".to_string()
            } else {
                told.join(", ")
            }
        }),
        _ => (
            "Requests",
            match value {
                Some(sent) => {
                    let sum = |of: fn(&RequestsDetail) -> u64| -> u64 {
                        detail.requests.iter().map(of).sum()
                    };
                    format!(
                        "{}, {} refused, {} failed",
                        count_text(sent as u64),
                        count_text(sum(|kind| kind.refused)),
                        count_text(sum(|kind| kind.failed))
                    )
                }
                None => "none".to_string(),
            },
        ),
    }
}

fn times_text(times: &TimesDetail) -> String {
    let of =
        |value: Option<Number>| value.map_or("?".to_string(), |value| time_text(value.as_f64()));
    format!(
        "median {}   9 of 10 under {}   slowest {}   ({} files)",
        of(times.median),
        of(times.nine_of_ten),
        of(times.slowest),
        count_text(times.files)
    )
}

fn parts_text(parts: &[PartValue]) -> String {
    parts
        .iter()
        .filter(|part| part.value.as_f64() > 0.0)
        .map(|part| format!("{} {}", part.id, time_text(part.value.as_f64())))
        .collect::<Vec<_>>()
        .join(", ")
}

/// `4.1` for 4 100 kbit/s, and `348` for a fast link.
fn megabits(kbps: u64) -> String {
    let megabits = kbps as f64 / 1_000.0;
    if megabits < 10.0 {
        format!("{megabits:.1}")
    } else {
        format!("{megabits:.0}")
    }
}

/// `3.2 s`, `1 min 36 s`, `3 h 8 min`. A short time was measured to a part
/// of a second, and that part says something.
fn time_text(seconds: f64) -> String {
    if seconds < 10.0 {
        return format!("{seconds:.1} s");
    }
    vapor_shared::duration_text(Duration::from_secs(seconds.round() as u64))
}

#[cfg(test)]
mod tests {
    use super::*;
    use vapor_shared::statistics::Files;

    const NOON: u64 = 20_000 * 86_400_000 + 12 * 3_600_000;

    fn reading() -> Reading {
        let mut counts = Counts {
            ran_ms: 3_600_000,
            up: Files {
                added: 2,
                changed: 1,
                bytes: 5_000,
                ..Files::default()
            },
            ..Counts::default()
        };
        for _ in 0..2 {
            counts
                .up
                .times
                .record([1_000, 0, 0, 0, 0, 500, 1_500], 0, Some(2_500));
        }
        counts.requests[0] = [40, 1, 0, 0].into();
        let daemon = Counts {
            ran_ms: 3_600_000,
            starts: 1,
            ..Counts::default()
        };
        let row = |profile: &str, counts| Row {
            profile: profile.to_string(),
            span_seconds: words::HOUR_SPAN_SECONDS,
            began_ms: NOON,
            counts,
        };
        Reading {
            rows: vec![row("marzipan", counts), row(words::WHOLE_DAEMON, daemon)],
            now: Now {
                now_ms: NOON + 1_800_000,
                running: true,
                cores: 8,
                processor_limit_percent: 15,
                memory_limit_bytes: Some(1_600_000_000),
                ..Now::default()
            },
            no_daemon: None,
            limits: Limits {
                processor_percent: 15,
                memory_percent: 10,
                bandwidth_percent: 25,
                idle_boost: true,
                boost_processor_percent: 50,
                boost_memory_percent: 20,
                boost_bandwidth_percent: 80,
                concurrent_transfers: None,
            },
            profiles: vec![ResolvedProfile {
                id: "marzipan".to_string(),
                name: "Marzipan at home".to_string(),
                provider_kind: constants::provider::GDRIVE.to_string(),
                scope: vapor_daemon::sync_directories::SyncScope {
                    local_root: Some(PathBuf::from("/Users/sam/marzipan")),
                    cloud_root: "/marzipan".to_string(),
                    sync_mode: vapor_shared::SyncMode::TwoWay,
                },
                enabled: true,
                invalid: None,
            }],
            profile: None,
        }
    }

    /// The shape that the Mac app reads.
    #[test]
    fn the_json_shape_is_stable() {
        let text = reading().json(Range::Today, false).expect("json");
        let value: serde_json::Value = serde_json::from_str(&text).expect("json");
        let keys = |value: &serde_json::Value| -> Vec<String> {
            value
                .as_object()
                .expect("an object")
                .keys()
                .cloned()
                .collect()
        };
        let sorted = |names: &[&str]| {
            let mut names: Vec<String> = names.iter().map(|name| name.to_string()).collect();
            names.sort();
            names
        };
        let sorted_keys = |value: &serde_json::Value| {
            let mut keys = keys(value);
            keys.sort();
            keys
        };
        assert_eq!(
            sorted_keys(&value),
            sorted(&[
                "schemaVersion",
                "range",
                "from",
                "to",
                "running",
                "runningSeconds",
                "files",
                "verdict",
                "answers"
            ])
        );
        assert_eq!(value["schemaVersion"], 1);
        assert_eq!(value["range"], "today");
        assert_eq!(value["from"], NOON - 12 * 3_600_000);
        assert_eq!(value["runningSeconds"], 3_600);
        assert_eq!(
            sorted_keys(&value["files"]),
            sorted(&[
                "value",
                "added",
                "changed",
                "removed",
                "stepSeconds",
                "series"
            ])
        );
        assert_eq!(value["files"]["series"][12]["value"], 3);
        assert_eq!(
            sorted_keys(&value["verdict"]),
            sorted(&[
                "state",
                "code",
                "answer",
                "values",
                "text",
                "action",
                "stepSeconds",
                "series"
            ])
        );
        assert_eq!(value["verdict"]["state"], "learning");
        assert_eq!(value["verdict"]["values"]["filesNeeded"], 20);
        assert_eq!(value["verdict"]["series"][11]["state"], "none");
        assert_eq!(value["verdict"]["series"][12]["state"], "good");
        let answers = value["answers"].as_array().expect("answers");
        let ids: Vec<&str> = answers
            .iter()
            .map(|answer| answer["id"].as_str().expect("id"))
            .collect();
        assert_eq!(
            ids,
            ["speed", "data", "impact", "slowed", "troubles", "requests"]
        );
        let speed = &answers[0];
        assert_eq!(
            sorted_keys(speed),
            sorted(&[
                "id",
                "state",
                "value",
                "unit",
                "stepSeconds",
                "series",
                "parts",
                "second",
                "slowest"
            ])
        );
        assert_eq!(speed["slowest"], 3.0);
        assert_eq!(speed["second"]["id"], "cloud-to-device");
        assert_eq!(speed["second"]["value"], serde_json::Value::Null);
        assert_eq!(answers[1]["value"], 5_000);
        assert_eq!(answers[2]["value"], serde_json::Value::Null);
        assert_eq!(answers[2]["limit"], 15);
        assert_eq!(answers[5]["second"]["value"], 2.5);
    }

    /// A profile, its name, and its folders carry a marked word. It is in
    /// nothing that a user can share.
    #[test]
    fn nothing_that_leaves_the_device_holds_a_name() {
        let mut reading = reading();
        reading.profile = Some("marzipan".to_string());
        for range in Range::ALL {
            for text in [
                reading.text(range),
                reading.glance(range),
                reading.json(range, true).expect("json"),
                reading.export().expect("json"),
            ] {
                assert!(!text.to_lowercase().contains("marzipan"), "{text}");
            }
        }
    }

    #[test]
    fn the_export_has_every_range_and_numbers_the_profiles() {
        let reading = reading();
        let temp = tempfile::TempDir::new().expect("temp dir");
        let file = temp.path().join("numbers.json");
        let written = reading.write_export(Some(file.clone())).expect("written");
        assert_eq!(written, file);
        let text = std::fs::read_to_string(&file).expect("the file");
        let value: serde_json::Value = serde_json::from_str(&text).expect("json");
        let ranges = value["ranges"].as_array().expect("ranges");
        assert_eq!(ranges.len(), 3);
        assert_eq!(ranges[1]["summary"]["range"], "week");
        assert_eq!(ranges[0]["detail"]["filesNotSeenLive"], 1);
        assert_eq!(value["profiles"][0]["number"], 1);
        assert_eq!(value["profiles"][0]["provider"], "gdrive");
        assert_eq!(value["rows"][0]["profile"], 1);
        assert_eq!(value["rows"][1]["profile"], 0);
        assert_eq!(value["device"]["memoryBytes"], 16_000_000_000u64);
    }

    /// The daemon wrote its rows after it answered and before the file was
    /// read, so the file has them too.
    #[test]
    fn a_write_between_the_two_reads_counts_nothing_two_times() {
        let row = |added| {
            let mut counts = Counts::default();
            counts.up.added = added;
            counts
        };
        let mut asked = 0;
        let ask = || {
            asked += 1;
            let rows = if asked == 1 { vec![row(5)] } else { Vec::new() };
            Ok(StatsResponse {
                schema_version: 6,
                written: Some(asked),
                rows: rows
                    .into_iter()
                    .map(|counts| vapor_ipc::StatsRow {
                        span_seconds: words::HOUR_SPAN_SECONDS,
                        counts,
                        ..vapor_ipc::StatsRow::default()
                    })
                    .collect(),
            })
        };
        let read = || {
            Ok(History {
                rows: vec![Row {
                    profile: String::new(),
                    span_seconds: words::HOUR_SPAN_SECONDS,
                    began_ms: 0,
                    counts: row(5),
                }],
                writes: Some(2),
            })
        };
        let (history, live) = read_both(ask, read).expect("both");
        assert_eq!(history.rows.len(), 1);
        assert!(live.expect("an answer").is_empty());
    }

    #[test]
    fn the_troubles_are_told_in_words() {
        let mut reading = reading();
        let told_of = |reading: &Reading| {
            let glance = reading.glance(Range::Today);
            let line = glance.lines().find(|line| line.starts_with("Troubles"));
            line.expect("the line")["Troubles".len()..]
                .trim()
                .to_string()
        };
        assert_eq!(told_of(&reading), "none");
        reading.rows[0].counts.failed_tries = 4;
        reading.rows[1].counts.stops = 1;
        reading.now.open.failures = 1;
        assert_eq!(
            told_of(&reading),
            "4 failed tries, 1 file fails now, 1 restart that nobody asked for"
        );
        reading.rows[0].counts.failed_tries = 41_200;
        assert!(told_of(&reading).starts_with("41,200 failed tries, "));
    }

    #[test]
    fn a_file_that_nobody_named_is_never_written_over() {
        let temp = tempfile::TempDir::new().expect("temp dir");
        let named = temp.path().join("numbers.json");
        std::fs::write(&named, "older").expect("an older file");
        assert!(write_file(&named, "newer", false).is_err());
        assert_eq!(std::fs::read_to_string(&named).expect("text"), "older");
        let reading = reading();
        reading
            .write_export(Some(named.clone()))
            .expect("the user named it");
        assert!(std::fs::read_to_string(&named).expect("text").len() > 1_000);
        let missing = temp.path().join("no folder").join("numbers.json");
        assert!(reading.write_export(Some(missing)).is_err());
    }

    #[test]
    fn the_text_says_what_was_not_seen_and_which_rules_are_not_proved() {
        let text = reading().text(Range::Today);
        // The verdict comes first: who reads one line reads that one.
        assert_eq!(text.lines().nth(2), Some("VERDICT  learning: too-little"));
        assert!(
            text.contains("3 files synced, 2 with a time, 1 not seen live"),
            "{text}"
        );
        assert!(
            text.contains("not proved yet: slower-than-needed"),
            "{text}"
        );
        assert!(text.contains("REQUESTS  40, 1 refused, 0 failed"), "{text}");
        assert!(text.lines().count() < 40, "{text}");
        assert!(text.lines().all(|line| line.len() < 200), "{text}");
    }

    #[test]
    fn a_large_count_is_short_in_each_text() {
        let mut reading = reading();
        reading.rows[0].counts.up.added = 122_479;
        let glance = reading.glance(Range::Today);
        assert!(glance.contains("\nFiles synced    122k\n"), "{glance}");
        let text = reading.text(Range::Today);
        assert!(text.contains("122k files synced"), "{text}");
    }

    #[test]
    fn a_time_is_said_as_a_person_would() {
        for (seconds, text) in [
            (3.2, "3.2 s"),
            (96.0, "1 min 36 s"),
            (240.0, "4 min"),
            (1_312.0, "21 min 52 s"),
            (11_280.0, "3 h 8 min"),
        ] {
            assert_eq!(time_text(seconds), text);
        }
    }
}
