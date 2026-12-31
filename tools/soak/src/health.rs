//! Daemon process health: resident memory, CPU time, disk bytes,
//! threads, open descriptors. Read from the kernel's accounting of the
//! process and through `ps` and `lsof`, so the driver never links
//! against anything the daemon does not expose; the numbers feed the
//! SLO checks in the report.

use std::path::Path;
use std::process::Command;
use std::time::{Duration, Instant};

#[derive(Clone, Debug, Default, serde::Serialize, serde::Deserialize)]
pub struct HealthSample {
    pub at_seconds: f64,
    pub rss_bytes: u64,
    /// CPU utilisation over the interval since the previous sample.
    pub cpu_percent: f64,
    /// Bytes the process read from and wrote to storage in a second,
    /// over the same interval. `None` where the host does not account
    /// them for a process.
    #[serde(default)]
    pub disk_bytes_per_second: Option<f64>,
    /// How long that interval was. Zero for a reading with no rate.
    #[serde(default)]
    pub rated_seconds: f64,
    /// A reading with no rate, which counts in no average: the first
    /// reading of a process, or one taken less than a second after the
    /// reading that the next rate starts from.
    #[serde(default)]
    pub base: bool,
    pub threads: u64,
    pub open_files: Option<u64>,
}

#[derive(Clone, Debug, Default, serde::Serialize, serde::Deserialize)]
pub struct HealthSummary {
    pub samples: usize,
    /// The readings that carry a rate. With none, the CPU and disk
    /// figures are no reading, whatever they say.
    #[serde(default)]
    pub rated_samples: usize,
    pub rss_max_bytes: u64,
    pub rss_p95_bytes: u64,
    pub cpu_avg_percent: f64,
    pub cpu_p95_percent: f64,
    #[serde(default)]
    pub disk_p95_bytes_per_second: Option<f64>,
    /// All bytes of the rated readings over all of their time. A daemon
    /// that writes once in a minute shows here as what it costs, and not as
    /// the one second in which it wrote.
    #[serde(default)]
    pub disk_avg_bytes_per_second: Option<f64>,
    #[serde(default)]
    pub disk_max_bytes_per_second: Option<f64>,
    pub threads_max: u64,
    pub open_files_max: Option<u64>,
}

/// The highest memory of the daemon in two quarters of a run. The first
/// quarter is left out: a daemon fills its caches there. What it keeps for
/// each operation shows as more memory in the last quarter.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct MemoryTrend {
    pub second_quarter_max_bytes: u64,
    pub last_quarter_max_bytes: u64,
    /// The most that the last quarter may hold.
    pub limit_bytes: u64,
    /// The limit does not come from the second quarter: the run was too slow for that comparison.
    #[serde(default)]
    pub too_few_operations: bool,
}

/// What a run says about the memory of the daemon. The report always holds
/// one, so that nobody takes a run with no answer for a good one.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(tag = "verdict", rename_all = "kebab-case")]
pub enum MemoryVerdict {
    Settled(MemoryTrend),
    Grew(MemoryTrend),
    NotJudged { reason: String },
}

impl MemoryVerdict {
    fn not_judged(reason: impl Into<String>) -> Self {
        Self::NotJudged {
            reason: reason.into(),
        }
    }
}

/// Before the end of a run, and in a report from before this field.
impl Default for MemoryVerdict {
    fn default() -> Self {
        Self::not_judged("the run did not come to its end, or its report is older than this check")
    }
}

impl std::fmt::Display for MemoryVerdict {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let (word, trend) = match self {
            Self::NotJudged { reason } => return write!(f, "not judged, {reason}"),
            Self::Settled(trend) => ("settled", trend),
            Self::Grew(trend) => ("grew", trend),
        };
        write!(
            f,
            "{word}: the daemon held {} MiB at most in the last quarter of the run and {} MiB in \
             the second one; the limit is {} MiB{}",
            trend.last_quarter_max_bytes >> 20,
            trend.second_quarter_max_bytes >> 20,
            trend.limit_bytes >> 20,
            if trend.too_few_operations {
                ", because too few operations for a comparison came in the first half"
            } else {
                ""
            }
        )
    }
}

impl MemoryTrend {
    /// The trend over `run`, from readings of the time and the memory.
    /// `None` with no reading in one of the quarters.
    fn over(
        run: Duration,
        operations_by_half: Option<u64>,
        readings: impl Iterator<Item = (f64, u64)> + Clone,
    ) -> Option<Self> {
        let quarter = run.as_secs_f64() / 4.0;
        let highest = |from: f64, to: f64| {
            readings
                .clone()
                .filter(|(at, _)| (from..to).contains(at))
                .map(|(_, bytes)| bytes)
                .max()
        };
        let second_quarter_max_bytes = highest(quarter, 2.0 * quarter)?;
        let too_few_operations =
            operations_by_half.is_some_and(|count| count < MEMORY_FILLS_FOR_OPERATIONS);
        Some(Self {
            second_quarter_max_bytes,
            last_quarter_max_bytes: highest(3.0 * quarter, f64::INFINITY)?,
            too_few_operations,
            limit_bytes: if too_few_operations {
                MEMORY_OF_A_SHORT_RUN_BYTES
            } else {
                second_quarter_max_bytes
                    + second_quarter_max_bytes / 100 * MEMORY_GROWTH_PERCENT
                    + MEMORY_GROWTH_FLOOR_BYTES
            },
        })
    }
}

/// The shortest run whose memory is judged.
const MEMORY_TREND_MIN_RUN: Duration = Duration::from_secs(40 * 60);
/// How much more than in the second quarter the daemon may hold in the
/// last one: a larger burst, and a step that a small daemon takes.
const MEMORY_GROWTH_PERCENT: u64 = 10;
const MEMORY_GROWTH_FLOOR_BYTES: u64 = 4 * 1024 * 1024;
/// The lists of the daemon fill with the operations and not with the time: fast for about so many,
/// then slowly. With fewer in the first half of a run, the second quarter is no measure for the
/// last one.
const MEMORY_FILLS_FOR_OPERATIONS: u64 = 17_000;
/// The most that such a run may hold at its end. A Mac of GitHub makes 7 000 to 11 000 operations
/// in the first half of 45 minutes, and then holds 40 MiB in the last quarter, as the mean of
/// seven runs. The same 10% and 4 MiB on top.
const MEMORY_OF_A_SHORT_RUN_BYTES: u64 = 48 * 1024 * 1024;

/// What a process has used since it started.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct ProcessUsage {
    pub cpu: Duration,
    /// Bytes read from and written to storage. `None` where the host
    /// does not account them for a process.
    pub disk_bytes: Option<u64>,
}

#[derive(Debug)]
pub struct HealthMonitor {
    started: Instant,
    /// The reading the next rate starts from, and its process.
    last: Option<(u32, Instant, ProcessUsage)>,
    pub samples: Vec<HealthSample>,
}

/// A rate over a shorter interval is mostly the step of the clock: one
/// tick of 10 ms in 50 ms reads as 20% of a core.
const MIN_RATE_SECONDS: f64 = 1.0;

impl HealthMonitor {
    pub fn new() -> Self {
        Self {
            started: Instant::now(),
            last: None,
            samples: Vec::new(),
        }
    }

    /// The daemon restarted, or a window of its own begins: the next
    /// reading is a base, and rates start again from it.
    pub fn reset_process(&mut self) {
        self.last = None;
    }

    pub fn sample(&mut self, pid: u32, with_open_files: bool) -> Option<HealthSample> {
        let output = Command::new("ps")
            .args(["-p", &pid.to_string(), "-o", "rss=,cputime="])
            .output()
            .ok()?;
        let text = String::from_utf8_lossy(&output.stdout);
        let mut parts = text.split_whitespace();
        let rss_kib: u64 = parts.next()?.parse().ok()?;
        // `ps` counts CPU time in hundredths of a second, which is one
        // percent of a reading a second apart. The kernel's own figure
        // is exact; `ps` stands in where there is none.
        let from_ps = parse_cputime(parts.next()?)?;
        let usage = process_usage(pid).unwrap_or(ProcessUsage {
            cpu: from_ps,
            disk_bytes: None,
        });
        let now = Instant::now();
        // A rate needs a reading of the same process before it.
        let previous = self
            .last
            .filter(|(last_pid, _, previous)| *last_pid == pid && usage.cpu >= previous.cpu)
            .map(|(_, then, previous)| {
                (now.saturating_duration_since(then).as_secs_f64(), previous)
            });
        let too_close = previous.is_some_and(|(wall, _)| wall < MIN_RATE_SECONDS);
        let rated = previous.filter(|_| !too_close);
        let cpu_percent = rated.map_or(0.0, |(wall, previous)| {
            (usage.cpu - previous.cpu).as_secs_f64() / wall * 100.0
        });
        let disk_bytes_per_second = rated.and_then(|(wall, previous)| {
            let bytes = usage.disk_bytes?.checked_sub(previous.disk_bytes?)?;
            Some(bytes as f64 / wall)
        });
        // A reading too close to the last one leaves it in place, so the
        // next rate spans the whole interval.
        if !too_close {
            self.last = Some((pid, now, usage));
        }
        let threads = thread_count(pid);
        let open_files = if with_open_files {
            Command::new("lsof")
                .args(["-p", &pid.to_string()])
                .output()
                .ok()
                .map(|output| {
                    String::from_utf8_lossy(&output.stdout)
                        .lines()
                        .count()
                        .saturating_sub(1) as u64
                })
        } else {
            None
        };
        let sample = HealthSample {
            at_seconds: now.saturating_duration_since(self.started).as_secs_f64(),
            rss_bytes: rss_kib * 1024,
            cpu_percent,
            disk_bytes_per_second,
            rated_seconds: rated.map_or(0.0, |(wall, _)| wall),
            base: rated.is_none(),
            threads,
            open_files,
        };
        self.samples.push(sample.clone());
        Some(sample)
    }

    /// How the memory went over a run of length `run`, in which faults
    /// killed the daemon `crashes` times, and it ended `by_itself` as often.
    /// With `operations_by_half`, a run that had too few of them in its first
    /// half has a fixed limit. `None` for a run for which nobody measured one.
    pub fn memory_verdict(
        &self,
        run: Duration,
        operations_by_half: Option<u64>,
        crashes: u32,
        by_itself: u32,
    ) -> MemoryVerdict {
        // Each end starts a new process with fresh memory, and many short
        // ones say nothing about a daemon that runs for long.
        if by_itself > 0 {
            return MemoryVerdict::not_judged(format!(
                "the daemon ended by itself ({by_itself} time(s))"
            ));
        }
        if crashes > 0 {
            return MemoryVerdict::not_judged(format!(
                "a fault ended the daemon ({crashes} time(s))"
            ));
        }
        // In a short run the caches fill until the end.
        if run < MEMORY_TREND_MIN_RUN {
            return MemoryVerdict::not_judged(format!(
                "the run was shorter than {} minutes",
                MEMORY_TREND_MIN_RUN.as_secs() / 60
            ));
        }
        let readings = self
            .samples
            .iter()
            .map(|sample| (sample.at_seconds, sample.rss_bytes));
        match MemoryTrend::over(run, operations_by_half, readings) {
            None => MemoryVerdict::not_judged("a quarter of the run has no reading"),
            Some(trend) if trend.last_quarter_max_bytes > trend.limit_bytes => {
                MemoryVerdict::Grew(trend)
            }
            Some(trend) => MemoryVerdict::Settled(trend),
        }
    }

    pub fn summary(&self) -> HealthSummary {
        if self.samples.is_empty() {
            return HealthSummary::default();
        }
        let mut rss: Vec<u64> = self.samples.iter().map(|s| s.rss_bytes).collect();
        rss.sort_unstable();
        // A base reading has no rate; it counts in no average.
        let rated = || self.samples.iter().filter(|sample| !sample.base);
        let cpu: Vec<f64> = rated().map(|s| s.cpu_percent).collect();
        let mut cpu_sorted = cpu.clone();
        cpu_sorted.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
        let mut disk: Vec<f64> = rated().filter_map(|s| s.disk_bytes_per_second).collect();
        disk.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
        let (bytes, seconds) = rated()
            .filter_map(|s| Some((s.disk_bytes_per_second? * s.rated_seconds, s.rated_seconds)))
            .fold((0.0, 0.0), |sum, one| (sum.0 + one.0, sum.1 + one.1));
        let p95 =
            |sorted_len: usize| ((sorted_len as f64 * 0.95).ceil() as usize).saturating_sub(1);
        HealthSummary {
            samples: self.samples.len(),
            rated_samples: cpu.len(),
            rss_max_bytes: *rss.last().unwrap_or(&0),
            rss_p95_bytes: rss.get(p95(rss.len())).copied().unwrap_or(0),
            cpu_avg_percent: if cpu.is_empty() {
                0.0
            } else {
                cpu.iter().sum::<f64>() / cpu.len() as f64
            },
            cpu_p95_percent: cpu_sorted
                .get(p95(cpu_sorted.len()))
                .copied()
                .unwrap_or(0.0),
            disk_p95_bytes_per_second: disk.get(p95(disk.len())).copied(),
            disk_avg_bytes_per_second: (seconds > 0.0).then(|| bytes / seconds),
            disk_max_bytes_per_second: disk.last().copied(),
            threads_max: self.samples.iter().map(|s| s.threads).max().unwrap_or(0),
            open_files_max: self.samples.iter().filter_map(|s| s.open_files).max(),
        }
    }
}

impl Default for HealthMonitor {
    fn default() -> Self {
        Self::new()
    }
}

/// CPU time and disk bytes of `pid` as the kernel accounts them, or
/// `None` on a host with no such figure for another process.
#[cfg(target_os = "macos")]
pub fn process_usage(pid: u32) -> Option<ProcessUsage> {
    let mut info = std::mem::MaybeUninit::<libc::rusage_info_v2>::zeroed();
    // SAFETY: `proc_pid_rusage` with `RUSAGE_INFO_V2` writes one
    // `rusage_info_v2` into the buffer, which is one and outlives the
    // call. The kernel checks the pid.
    let status = unsafe {
        libc::proc_pid_rusage(
            libc::c_int::try_from(pid).ok()?,
            libc::RUSAGE_INFO_V2,
            info.as_mut_ptr().cast(),
        )
    };
    if status != 0 {
        return None;
    }
    // SAFETY: the call returned success, so it filled the struct; the
    // buffer was zeroed before, and every field is a plain integer.
    let info = unsafe { info.assume_init() };
    // The times are in ticks of the Mach clock, which are not
    // nanoseconds on Apple silicon.
    let ticks = u128::from(info.ri_user_time) + u128::from(info.ri_system_time);
    let nanos = ticks * 1_000_000_000 / u128::from(mach_ticks_per_second()?);
    Some(ProcessUsage {
        cpu: Duration::from_nanos(u64::try_from(nanos).ok()?),
        disk_bytes: Some(
            info.ri_diskio_bytesread
                .saturating_add(info.ri_diskio_byteswritten),
        ),
    })
}

/// How many ticks the Mach clock counts in a second.
#[cfg(target_os = "macos")]
fn mach_ticks_per_second() -> Option<u64> {
    static TICKS: std::sync::OnceLock<Option<u64>> = std::sync::OnceLock::new();
    *TICKS.get_or_init(|| {
        let mut ticks = 0u64;
        let mut size = std::mem::size_of::<u64>();
        // SAFETY: `sysctlbyname` writes at most `size` bytes into the
        // integer it is given, and the name ends with a NUL.
        let status = unsafe {
            libc::sysctlbyname(
                c"hw.tbfrequency".as_ptr(),
                std::ptr::from_mut(&mut ticks).cast(),
                &mut size,
                std::ptr::null_mut(),
                0,
            )
        };
        (status == 0 && ticks > 0).then_some(ticks)
    })
}

#[cfg(target_os = "linux")]
pub fn process_usage(pid: u32) -> Option<ProcessUsage> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    // The command name may hold spaces and brackets; the fields after
    // its closing bracket are plain. `utime` and `stime` are the 14th
    // and 15th of the line.
    let fields: Vec<&str> = stat.rsplit_once(')')?.1.split_whitespace().collect();
    let ticks: u64 = fields.get(11)?.parse::<u64>().ok()? + fields.get(12)?.parse::<u64>().ok()?;
    // SAFETY: `sysconf` reads a constant of the system and touches no
    // memory of this process.
    let per_second = unsafe { libc::sysconf(libc::_SC_CLK_TCK) };
    let per_second = u64::try_from(per_second).ok().filter(|ticks| *ticks > 0)?;
    // The file is readable for a process of the same user only; where
    // it is not, the CPU time alone is reported.
    let disk_bytes = std::fs::read_to_string(format!("/proc/{pid}/io"))
        .ok()
        .and_then(|io| {
            let field = |name: &str| {
                io.lines()
                    .find_map(|line| line.strip_prefix(name))
                    .and_then(|value| value.trim().parse::<u64>().ok())
            };
            Some(field("read_bytes:")?.saturating_add(field("write_bytes:")?))
        });
    Some(ProcessUsage {
        cpu: Duration::from_secs_f64(ticks as f64 / per_second as f64),
        disk_bytes,
    })
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
pub fn process_usage(_pid: u32) -> Option<ProcessUsage> {
    None
}

/// `ps` prints cumulative CPU time as `[[dd-]hh:]mm:ss[.cc]`.
fn parse_cputime(text: &str) -> Option<Duration> {
    let (days, rest) = match text.split_once('-') {
        Some((days, rest)) => (days.parse::<u64>().ok()?, rest),
        None => (0, text),
    };
    let parts: Vec<&str> = rest.split(':').collect();
    let (hours, minutes, seconds) = match parts.as_slice() {
        [h, m, s] => (
            h.parse::<u64>().ok()?,
            m.parse::<u64>().ok()?,
            s.parse::<f64>().ok()?,
        ),
        [m, s] => (0, m.parse::<u64>().ok()?, s.parse::<f64>().ok()?),
        _ => return None,
    };
    Some(Duration::from_secs_f64(
        (days * 86_400 + hours * 3_600 + minutes * 60) as f64 + seconds,
    ))
}

/// Writes what each thread of the process does now to `file`. On Linux that
/// is its name, its state, its processor time, and the call of the kernel
/// that it waits in; on macOS its stack, from `sample`.
pub fn save_threads(pid: u32, file: &Path) -> Result<(), crate::Failure> {
    if cfg!(target_os = "macos") {
        let mut sample = Command::new("/usr/bin/sample");
        sample.args([&pid.to_string(), "1", "-file"]).arg(file);
        let limit = Duration::from_secs(30);
        let ended = vapor_e2e::process::run_bounded(sample, None, limit, "sample")?;
        if !ended.status.success() {
            return Err(crate::Failure::new(format!("sample: {}", ended.status)));
        }
        return Ok(());
    }
    let mut lines = String::new();
    for thread in std::fs::read_dir(format!("/proc/{pid}/task"))? {
        let thread = thread?.path();
        // One that ends meanwhile gives nothing.
        let read = |name: &str| std::fs::read_to_string(thread.join(name)).unwrap_or_default();
        lines += &format!("{} wchan={}\n", read("stat").trim(), read("wchan").trim());
    }
    Ok(std::fs::write(file, lines)?)
}

/// Threads of `pid`. Linux `ps` reports the count as a column
/// (`nlwp`); the BSD `ps` on macOS lists one line per thread under
/// `-M`, where `-M` on Linux would mean something else entirely.
fn thread_count(pid: u32) -> u64 {
    let pid = pid.to_string();
    let output = if cfg!(target_os = "linux") {
        Command::new("ps")
            .args(["-o", "nlwp=", "-p", &pid])
            .output()
    } else {
        Command::new("ps").args(["-M", "-p", &pid]).output()
    };
    let Ok(output) = output else {
        return 0;
    };
    let text = String::from_utf8_lossy(&output.stdout);
    if cfg!(target_os = "linux") {
        text.trim().parse().unwrap_or(0)
    } else {
        text.lines().count().saturating_sub(1) as u64
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_os = "linux")]
    #[test]
    fn the_threads_of_a_process_are_saved_by_their_names() {
        let dir = tempfile::TempDir::new().expect("temp dir");
        let file = dir.path().join("threads.txt");
        let (end, until) = std::sync::mpsc::channel::<()>();
        let (named, started) = std::sync::mpsc::channel();
        let waiting = std::thread::Builder::new()
            .name("a-waiting-one".to_string())
            .spawn(move || {
                named.send(()).expect("started");
                let _ = until.recv();
            })
            .expect("thread");
        started.recv().expect("started");
        save_threads(std::process::id(), &file).expect("saved");
        drop(end);
        waiting.join().expect("ended");
        let saved = std::fs::read_to_string(&file).expect("saved");
        assert!(saved.contains("(a-waiting-one) "), "{saved}");
    }

    #[test]
    fn the_memory_of_a_run_is_settled_unless_the_last_quarter_holds_more() {
        const MIB: u64 = 1024 * 1024;
        const HOUR: u64 = 60;
        // One reading a minute.
        let verdict = |minutes: u64, crashes: u32, mib_at: fn(u64) -> u64| {
            let mut health = HealthMonitor::new();
            health.samples = (0..minutes)
                .map(|at| HealthSample {
                    at_seconds: at as f64 * 60.0,
                    rss_bytes: mib_at(at) * MIB,
                    cpu_percent: 0.0,
                    disk_bytes_per_second: None,
                    rated_seconds: 0.0,
                    base: false,
                    threads: 1,
                    open_files: None,
                })
                .collect();
            health.memory_verdict(Duration::from_secs(minutes * 60), None, crashes, 0)
        };
        let is_settled = |mib_at| matches!(verdict(HOUR, 0, mib_at), MemoryVerdict::Settled(_));
        // The caches fill in the first quarter.
        assert!(is_settled(|at| 20 + at.min(14)));
        // A burst in the second half that is over, and a small one at the end.
        assert!(is_settled(|at| if at == 40 { 90 } else { 34 }));
        assert!(is_settled(|at| if at == 50 { 40 } else { 34 }));
        assert!(!is_settled(|at| 34 + at));
        assert!(!is_settled(|at| if at < 55 { 34 } else { 60 }));
        assert_eq!(
            verdict(HOUR, 0, |at| at),
            MemoryVerdict::Grew(MemoryTrend {
                second_quarter_max_bytes: 29 * MIB,
                last_quarter_max_bytes: 59 * MIB,
                limit_bytes: 29 * MIB + 29 * MIB / 100 * 10 + 4 * MIB,
                too_few_operations: false,
            })
        );

        // A run that cannot say it says why, in the report too.
        assert_eq!(
            verdict(HOUR, 3, |_| 34).to_string(),
            "not judged, a fault ended the daemon (3 time(s))"
        );
        assert_eq!(
            HealthMonitor::new()
                .memory_verdict(Duration::from_secs(3_600), None, 3, 1)
                .to_string(),
            "not judged, the daemon ended by itself (1 time(s))"
        );
        assert_eq!(
            verdict(30, 0, |_| 34).to_string(),
            "not judged, the run was shorter than 40 minutes"
        );
        assert_eq!(
            serde_json::to_value(verdict(HOUR, 3, |_| 34)).expect("json"),
            serde_json::json!({
                "verdict": "not-judged",
                "reason": "a fault ended the daemon (3 time(s))",
            })
        );
        assert_eq!(
            serde_json::to_value(verdict(HOUR, 0, |_| 34)).expect("json")["verdict"],
            "settled"
        );
    }

    #[test]
    fn a_leak_shows_on_a_slow_host_as_well_as_on_a_fast_one() {
        // Runs of 45 minutes on machines of GitHub: the operations in the first half, and the
        // highest memory in the second and in the last quarter, in tenths of a MiB.
        const MAC: [(u64, u64, u64); 7] = [
            (10_537, 312, 381),
            (10_218, 364, 406),
            (9_970, 344, 421),
            (7_206, 321, 389),
            (10_613, 348, 401),
            (10_612, 328, 415),
            (10_613, 349, 397),
        ];
        const LINUX: [(u64, u64, u64); 5] = [
            (22_923, 338, 372),
            (25_924, 354, 379),
            (23_680, 362, 386),
            (23_212, 355, 386),
            (23_476, 362, 391),
        ];
        // A leak of so many tenths of a MiB in an hour, on top of a run.
        let verdict = |(operations, second, last): (u64, u64, u64), leak: u64| {
            let mut health = HealthMonitor::new();
            for minute in 0..45 {
                let held = if minute < 23 { second } else { last };
                let tenths = held + leak * minute / 60;
                health.samples.push(HealthSample {
                    at_seconds: minute as f64 * 60.0,
                    rss_bytes: tenths * 1024 * 1024 / 10,
                    ..HealthSample::default()
                });
            }
            health.memory_verdict(Duration::from_secs(45 * 60), Some(operations), 0, 0)
        };
        for run in MAC.into_iter().chain(LINUX) {
            let as_it_was = verdict(run, 0);
            assert!(
                matches!(as_it_was, MemoryVerdict::Settled(_)),
                "{run:?}: {as_it_was}"
            );
            let leaks = verdict(run, 160);
            assert!(matches!(leaks, MemoryVerdict::Grew(_)), "{run:?}: {leaks}");
        }
        // A fast host has no ceiling: its second quarter is the measure.
        assert!(matches!(
            verdict((17_000, 500, 540), 0),
            MemoryVerdict::Settled(_)
        ));
        let slow = verdict((16_999, 500, 540), 0);
        assert!(matches!(slow, MemoryVerdict::Grew(_)));
        assert!(slow.to_string().contains("too few operations"), "{slow}");
    }

    #[test]
    fn cputime_formats_parse() {
        assert_eq!(
            parse_cputime("0:01.23"),
            Some(Duration::from_secs_f64(1.23))
        );
        assert_eq!(parse_cputime("1:02:03"), Some(Duration::from_secs(3723)));
        assert_eq!(
            parse_cputime("2-00:00:10"),
            Some(Duration::from_secs(172_810))
        );
        assert_eq!(parse_cputime("junk"), None);
    }

    #[test]
    fn summary_reports_max_and_p95() {
        let mut monitor = HealthMonitor::new();
        for index in 1..=20u64 {
            monitor.samples.push(HealthSample {
                at_seconds: index as f64,
                rss_bytes: index * 1000,
                cpu_percent: index as f64,
                disk_bytes_per_second: Some(index as f64 * 10.0),
                rated_seconds: 1.0,
                base: false,
                threads: index,
                open_files: Some(index),
            });
        }
        let summary = monitor.summary();
        assert_eq!(summary.rss_max_bytes, 20_000);
        assert_eq!(summary.rss_p95_bytes, 19_000);
        assert_eq!(summary.threads_max, 20);
        assert_eq!(summary.open_files_max, Some(20));
        assert_eq!(summary.cpu_avg_percent, 10.5);
        assert_eq!(summary.cpu_p95_percent, 19.0);
        assert_eq!(summary.disk_p95_bytes_per_second, Some(190.0));
        assert_eq!(summary.disk_avg_bytes_per_second, Some(105.0));
        assert_eq!(summary.disk_max_bytes_per_second, Some(200.0));
    }

    #[test]
    fn the_average_of_the_disk_counts_each_reading_for_its_time() {
        let mut monitor = HealthMonitor::new();
        for (bytes, seconds) in [(0.0, 3.0), (48_000.0, 1.0)] {
            monitor.samples.push(HealthSample {
                disk_bytes_per_second: Some(bytes / seconds),
                rated_seconds: seconds,
                ..HealthSample::default()
            });
        }
        // The first reading of a process has no rate, and its time is no time.
        monitor.samples.push(HealthSample {
            base: true,
            ..HealthSample::default()
        });
        let summary = monitor.summary();
        assert_eq!(summary.disk_avg_bytes_per_second, Some(12_000.0));
        assert_eq!(summary.disk_max_bytes_per_second, Some(48_000.0));
        assert_eq!(
            HealthMonitor::new().summary().disk_avg_bytes_per_second,
            None
        );
    }

    // A reading needs `ps`, which the hosts of the soak have.
    #[cfg(unix)]
    #[test]
    fn a_reading_under_a_second_after_the_last_carries_no_rate() {
        let pid = std::process::id();
        let mut monitor = HealthMonitor::new();
        let first = monitor.sample(pid, false).expect("a reading");
        let second = monitor.sample(pid, false).expect("a reading");
        assert!(first.base, "the first reading of a process has no rate");
        assert!(second.base, "a reading milliseconds later has no rate");
        // An interval of a second or more gives a rate again, from the
        // first reading: the second one did not move the start.
        let (_, then, usage) = monitor.last.expect("a start of the next rate");
        monitor.last = Some((pid, then - Duration::from_secs(2), usage));
        assert!(!monitor.sample(pid, false).expect("a reading").base);
        assert_eq!(monitor.summary().rated_samples, 1);
    }

    #[cfg(unix)]
    #[test]
    fn a_reading_of_another_process_carries_no_rate() {
        let mut monitor = HealthMonitor::new();
        monitor
            .sample(std::process::id(), false)
            .expect("a reading");
        let (pid, then, usage) = monitor.last.expect("a start of the next rate");
        monitor.last = Some((pid, then - Duration::from_secs(2), usage));
        let other = std::os::unix::process::parent_id();
        let reading = monitor.sample(other, false).expect("a reading");
        assert!(reading.base, "counters of two processes give no rate");
    }

    #[test]
    fn a_monitor_with_only_base_readings_has_no_rated_sample() {
        let mut monitor = HealthMonitor::new();
        monitor.samples = vec![HealthSample {
            base: true,
            rss_bytes: 1024,
            ..HealthSample::default()
        }];
        let summary = monitor.summary();
        assert_eq!(summary.samples, 1);
        assert_eq!(summary.rated_samples, 0);
    }

    #[test]
    fn a_base_reading_counts_in_no_average() {
        let mut monitor = HealthMonitor::new();
        let sample = |cpu_percent: f64, base: bool| HealthSample {
            cpu_percent,
            base,
            ..HealthSample::default()
        };
        // A daemon that restarted: its first reading has no rate, and a
        // zero there would pull the average of a busy daemon down.
        monitor.samples = vec![
            sample(0.0, true),
            sample(8.0, false),
            sample(0.0, true),
            sample(4.0, false),
        ];
        assert_eq!(monitor.summary().cpu_avg_percent, 6.0);
    }

    /// The kernel's figure for this process against `getrusage`, whose
    /// unit is known. A wrong unit of the Mach clock is a factor of
    /// about forty on Apple silicon.
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    #[test]
    fn process_usage_counts_cpu_time_in_the_unit_of_getrusage() {
        let own_cpu = || {
            let mut usage = std::mem::MaybeUninit::<libc::rusage>::zeroed();
            // SAFETY: `getrusage` fills the struct it is given.
            let status = unsafe { libc::getrusage(libc::RUSAGE_SELF, usage.as_mut_ptr()) };
            assert_eq!(status, 0);
            // SAFETY: the call succeeded, so the struct is filled.
            let usage = unsafe { usage.assume_init() };
            let seconds = |time: libc::timeval| time.tv_sec as f64 + time.tv_usec as f64 / 1e6;
            seconds(usage.ru_utime) + seconds(usage.ru_stime)
        };
        let started = own_cpu();
        let mut spin = 0u64;
        while own_cpu() - started < 0.3 {
            spin = std::hint::black_box(spin.wrapping_add(1));
        }
        let reference = own_cpu();
        let usage = process_usage(std::process::id()).expect("usage of this process");
        let ratio = usage.cpu.as_secs_f64() / reference;
        assert!(
            (0.8..1.25).contains(&ratio),
            "the kernel says {:?} of CPU time and getrusage says {reference:.3}s",
            usage.cpu
        );
    }
}
