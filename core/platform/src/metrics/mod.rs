//! `PlatformMetricsSampler` trait, the static fallback, and the per-OS
//! native sampler.
//!
//! See `docs/architecture/platform-abstractions.md` §`PlatformMetricsSampler`.
//! The sample type is `vapor_shared::ThrottleInputs`, one shared struct
//! consumed directly by the daemon's throttle controller, so the platform
//! layer and the engine can never drift structurally.
//!
//! macOS samples real host signals (`macos.rs`); Linux reads `/proc`
//! and `/sys` (`linux.rs`). Windows is not a shipping surface yet; its
//! `NativePlatformMetricsSampler` returns the static default inputs and
//! reports `has_native_sampling() == false` so the daemon can say so in
//! its log.

use std::sync::Mutex;

pub use vapor_shared::ThrottleInputs;

#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "macos")]
pub use macos::NativePlatformMetricsSampler;

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "linux")]
pub use linux::NativePlatformMetricsSampler;

#[cfg(target_os = "windows")]
mod windows;
#[cfg(target_os = "windows")]
pub use windows::NativePlatformMetricsSampler;

/// The time that the processor gave this thread so far. A clock also counts
/// the time in which other programs had the processor. `None` where the system
/// is not asked (Windows).
#[cfg(unix)]
#[allow(unsafe_code)]
pub fn processor_time_of_this_thread() -> Option<std::time::Duration> {
    let mut time = std::mem::MaybeUninit::<libc::timespec>::uninit();
    // SAFETY: `time` has room for one `timespec`, which the call fills when it
    // returns 0.
    if unsafe { libc::clock_gettime(libc::CLOCK_THREAD_CPUTIME_ID, time.as_mut_ptr()) } != 0 {
        return None;
    }
    // SAFETY: the call returned 0, so it wrote the whole struct.
    let time = unsafe { time.assume_init() };
    Some(std::time::Duration::new(
        time.tv_sec.try_into().ok()?,
        time.tv_nsec.try_into().ok()?,
    ))
}

#[cfg(not(unix))]
pub fn processor_time_of_this_thread() -> Option<std::time::Duration> {
    None
}

pub trait PlatformMetricsSampler: Send + Sync {
    fn sample(&self) -> ThrottleInputs;
}

/// Sampler that returns a fixed `ThrottleInputs` every tick. Used by the
/// CLI / headless paths, by tests, and as the native fallback on OSes
/// without a sampler yet.
#[derive(Debug)]
pub struct StaticPlatformMetricsSampler {
    snapshot: Mutex<ThrottleInputs>,
}

impl StaticPlatformMetricsSampler {
    pub fn new(snapshot: ThrottleInputs) -> Self {
        Self {
            snapshot: Mutex::new(snapshot),
        }
    }

    pub fn set(&self, snapshot: ThrottleInputs) {
        *self
            .snapshot
            .lock()
            .expect("StaticPlatformMetricsSampler mutex poisoned") = snapshot;
    }
}

impl Default for StaticPlatformMetricsSampler {
    fn default() -> Self {
        Self::new(ThrottleInputs::default())
    }
}

impl PlatformMetricsSampler for StaticPlatformMetricsSampler {
    fn sample(&self) -> ThrottleInputs {
        *self
            .snapshot
            .lock()
            .expect("StaticPlatformMetricsSampler mutex poisoned")
    }
}

/// In-memory fake. Equivalent to [`StaticPlatformMetricsSampler`] but
/// exposed under the `InMemory*` naming so the trait catalog is
/// uniform.
pub type InMemoryPlatformMetricsSampler = StaticPlatformMetricsSampler;

/// Converts two cumulative CPU readings into whole-device percentages.
///
/// `system_ticks` are the kernel's per-state tick counters (user,
/// system, idle, nice) before and after the window; `process_cpu` is the
/// process's accumulated CPU time before and after; `wall` is the window
/// length and `cpus` the online core count, so the process figure is a
/// share of the whole machine like the system figure. Shared by every
/// native sampler so the arithmetic is tested once.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(crate) fn cpu_percentages(
    system_ticks: (&[u32; 4], &[u32; 4]),
    process_cpu: (std::time::Duration, std::time::Duration),
    wall: std::time::Duration,
    cpus: u32,
) -> (u8, u8) {
    let (before, after) = system_ticks;
    let deltas: Vec<u64> = before
        .iter()
        .zip(after.iter())
        .map(|(b, a)| u64::from(a.wrapping_sub(*b)))
        .collect();
    let total: u64 = deltas.iter().sum();
    let idle = deltas[2];
    let system_percent = if total == 0 {
        0
    } else {
        ((total - idle) * 100).div_ceil(total).min(100) as u8
    };

    let (before, after) = process_cpu;
    let used = after.saturating_sub(before);
    let capacity = wall.as_secs_f64() * f64::from(cpus.max(1));
    let vapor_percent = if capacity <= 0.0 {
        0
    } else {
        (used.as_secs_f64() / capacity * 100.0)
            .ceil()
            .clamp(0.0, 100.0) as u8
    };
    (system_percent, vapor_percent)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    /// What every implementation holds to: a sample comes back with no
    /// wait, a share of the device is never over 100, and Vapor never
    /// uses more memory than the device has.
    fn exercise_contract(sampler: &dyn PlatformMetricsSampler) {
        for _ in 0..2 {
            let sample = sampler.sample();
            assert!(sample.system_cpu_load_percent <= 100, "{sample:?}");
            assert!(sample.vapor_cpu_load_percent <= 100, "{sample:?}");
            assert!(sample.network_error_rate_percent <= 100, "{sample:?}");
            if let (Some(vapor), Some(device)) =
                (sample.vapor_memory_bytes, sample.device_memory_bytes)
            {
                assert!(vapor <= device, "{sample:?}");
            }
        }
    }

    #[test]
    fn the_fake_samplers_satisfy_the_contract() {
        exercise_contract(&StaticPlatformMetricsSampler::default());
        exercise_contract(&StaticPlatformMetricsSampler::new(ThrottleInputs {
            on_battery: true,
            system_cpu_load_percent: 100,
            vapor_memory_bytes: Some(64 << 20),
            device_memory_bytes: Some(8 << 30),
            ..Default::default()
        }));
    }

    #[test]
    fn the_native_sampler_satisfies_the_contract() {
        exercise_contract(&NativePlatformMetricsSampler::for_current_host());
    }

    #[test]
    fn static_sampler_returns_seeded_snapshot() {
        let sampler = StaticPlatformMetricsSampler::new(ThrottleInputs {
            on_battery: true,
            ..Default::default()
        });
        assert!(sampler.sample().on_battery);
    }

    #[test]
    fn static_sampler_set_overrides_subsequent_samples() {
        let sampler = StaticPlatformMetricsSampler::default();
        assert!(!sampler.sample().on_battery);
        sampler.set(ThrottleInputs {
            on_battery: true,
            ..Default::default()
        });
        assert!(sampler.sample().on_battery);
    }

    #[test]
    fn cpu_percentages_report_busy_share_and_process_share_of_whole_device() {
        // 1000 ticks elapsed, 250 idle: 75% busy. The process used 1s of
        // CPU over a 2s window on 4 cores: 12.5% of the machine, rounded up.
        let before = [0, 0, 0, 0];
        let after = [500, 250, 250, 0];
        let (system, vapor) = cpu_percentages(
            (&before, &after),
            (Duration::ZERO, Duration::from_secs(1)),
            Duration::from_secs(2),
            4,
        );
        assert_eq!(system, 75);
        assert_eq!(vapor, 13);
    }

    #[test]
    fn cpu_percentages_survive_counter_wrap_and_empty_windows() {
        let before = [u32::MAX - 5, 0, u32::MAX - 5, 0];
        let after = [5, 0, 5, 0];
        let (system, _) = cpu_percentages(
            (&before, &after),
            (Duration::ZERO, Duration::ZERO),
            Duration::from_secs(1),
            8,
        );
        assert_eq!(system, 50);
        let (system, vapor) = cpu_percentages(
            (&[1, 1, 1, 1], &[1, 1, 1, 1]),
            (Duration::from_secs(3), Duration::from_secs(1)),
            Duration::ZERO,
            0,
        );
        assert_eq!((system, vapor), (0, 0));
    }

    #[test]
    fn cpu_percentages_never_exceed_one_hundred() {
        let (system, vapor) = cpu_percentages(
            (&[0, 0, 0, 0], &[10, 10, 0, 10]),
            (Duration::ZERO, Duration::from_secs(60)),
            Duration::from_secs(1),
            1,
        );
        assert_eq!((system, vapor), (100, 100));
    }

    /// The native sampler must return well-formed inputs on the host
    /// that runs the suite; the values themselves depend on the machine.
    #[cfg(target_os = "macos")]
    #[test]
    fn native_sampler_reports_real_host_signals() {
        let sampler = NativePlatformMetricsSampler::for_current_host();
        assert!(NativePlatformMetricsSampler::has_native_sampling());
        let start = std::time::Instant::now();
        let first = sampler.sample_at(start);
        assert!(first.system_cpu_load_percent <= 100);
        assert!(first.vapor_cpu_load_percent <= 100);
        assert!(first.device_memory_bytes.is_some_and(|bytes| bytes > 0));
        assert!(first.vapor_memory_bytes.is_some_and(|bytes| bytes > 0));
        // A second call inside the sample interval returns the same
        // reading. The instants are given, so the test does not depend
        // on how long the host takes between the two calls.
        assert_eq!(sampler.sample_at(start + Duration::from_millis(10)), first);
    }
}
