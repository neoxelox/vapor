//! macOS `PlatformMetricsSampler`.
//!
//! One sample per throttle interval reads: system and process CPU from
//! `host_statistics64` and `getrusage`, power source from IOKit
//! (`IOPSGetTimeRemainingEstimate`), thermal state and Low Power Mode
//! from `NSProcessInfo`, resident and physical memory from
//! `proc_pidinfo` and `sysctl hw.memsize`, and user presence from the
//! HID idle clock. Calls inside the interval return the cached reading,
//! so several profile runtimes sharing one sampler cost one set of
//! syscalls per second. Every `unsafe` block states what it relies on.
#![allow(unsafe_code)]

use std::ffi::{c_char, c_void};
use std::mem::{self, MaybeUninit};
use std::ptr;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use vapor_shared::{ThermalPressure, ThrottleInputs, constants};

use super::{PlatformMetricsSampler, cpu_percentages};
use crate::idle::{IdleNotifier, NativeIdleNotifier, SharedUserActivity, user_present};

const HOST_CPU_LOAD_INFO: i32 = 3;
const HOST_CPU_LOAD_INFO_COUNT: u32 = 4;
const KERN_SUCCESS: i32 = 0;
/// `kIOPSTimeRemainingUnlimited`: on external power or no battery.
const TIME_REMAINING_UNLIMITED: f64 = -2.0;

unsafe extern "C" {
    fn mach_host_self() -> u32;
    fn host_statistics64(host: u32, flavor: i32, info: *mut i32, count: *mut u32) -> i32;
}

#[link(name = "IOKit", kind = "framework")]
unsafe extern "C" {
    fn IOPSGetTimeRemainingEstimate() -> f64;
}

#[link(name = "objc", kind = "dylib")]
unsafe extern "C" {
    fn objc_getClass(name: *const c_char) -> *mut c_void;
    fn sel_registerName(name: *const c_char) -> *mut c_void;
    fn objc_msgSend();
}

// `NSProcessInfo` lives in Foundation; linking it is what makes the
// class visible to `objc_getClass`.
#[link(name = "Foundation", kind = "framework")]
unsafe extern "C" {}

#[derive(Debug)]
pub struct NativePlatformMetricsSampler {
    host: u32,
    cpus: u32,
    device_memory_bytes: Option<u64>,
    idle: NativeIdleNotifier,
    state: Mutex<SampleState>,
}

#[derive(Debug)]
struct SampleState {
    sampled_at: Option<Instant>,
    cpu_ticks: Option<[u32; 4]>,
    process_cpu: Option<Duration>,
    inputs: ThrottleInputs,
}

impl NativePlatformMetricsSampler {
    pub fn for_current_host() -> Self {
        Self::for_current_host_with(Arc::default())
    }

    /// The sampler of this host, whose user presence follows the
    /// `userActivity` setting where the host gives no input signal.
    pub fn for_current_host_with(user_activity: Arc<SharedUserActivity>) -> Self {
        Self::with_idle(NativeIdleNotifier::for_current_host_with(user_activity))
    }

    fn with_idle(idle: NativeIdleNotifier) -> Self {
        // SAFETY: `mach_host_self` has no preconditions; the port it
        // returns is kept for the sampler's lifetime rather than
        // re-acquired (and leaked) every second.
        let host = unsafe { mach_host_self() };
        // SAFETY: `sysconf` with a valid name has no preconditions.
        let cpus = unsafe { libc::sysconf(libc::_SC_NPROCESSORS_ONLN) };
        Self {
            host,
            cpus: u32::try_from(cpus).unwrap_or(1).max(1),
            device_memory_bytes: device_memory_bytes(),
            idle,
            state: Mutex::new(SampleState {
                sampled_at: None,
                cpu_ticks: None,
                process_cpu: None,
                inputs: ThrottleInputs::default(),
            }),
        }
    }

    /// `true`: CPU, power, thermal, memory and user presence are read
    /// from the host on macOS.
    pub fn has_native_sampling() -> bool {
        true
    }

    /// The inputs this host feeds the throttle, for logs and doctor.
    pub fn input_sources() -> &'static str {
        "CPU load, power source, thermal state, Low Power Mode, memory, and keyboard/pointer \
         presence"
    }

    fn refresh(&self, state: &mut SampleState, now: Instant) {
        let mut inputs = state.inputs;

        let ticks = cpu_ticks(self.host);
        let process_cpu = process_cpu_time();
        if let (Some(prev_ticks), Some(prev_cpu), Some(prev_at), Some(ticks), Some(process_cpu)) = (
            state.cpu_ticks,
            state.process_cpu,
            state.sampled_at,
            ticks,
            process_cpu,
        ) {
            let (system, vapor) = cpu_percentages(
                (&prev_ticks, &ticks),
                (prev_cpu, process_cpu),
                now.saturating_duration_since(prev_at),
                self.cpus,
            );
            inputs.system_cpu_load_percent = system;
            inputs.vapor_cpu_load_percent = vapor;
        }
        if ticks.is_some() {
            state.cpu_ticks = ticks;
        }
        if let Some(process_cpu) = process_cpu {
            state.process_cpu = Some(process_cpu);
            inputs.vapor_cpu_time_millis = u64::try_from(process_cpu.as_millis()).ok();
        }

        inputs.on_battery = on_battery();
        if let Some((thermal, low_power)) = process_info_state() {
            inputs.thermal_pressure = thermal;
            inputs.low_power_mode = low_power;
        }
        inputs.vapor_memory_bytes = resident_bytes();
        inputs.device_memory_bytes = self.device_memory_bytes;
        inputs.link_speed_kbps = link_speed_kbps();
        inputs.user_active = user_present(self.idle.idle_for());

        state.inputs = inputs;
        state.sampled_at = Some(now);
    }
}

impl NativePlatformMetricsSampler {
    /// The reading at `now`: a new one when the sample interval has
    /// passed since the last, the cached one otherwise.
    pub(super) fn sample_at(&self, now: Instant) -> ThrottleInputs {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let interval = Duration::from_millis(constants::engine::THROTTLE_SAMPLE_INTERVAL_MILLIS);
        let due = state
            .sampled_at
            .is_none_or(|last| now.saturating_duration_since(last) >= interval);
        if due {
            self.refresh(&mut state, now);
        }
        state.inputs
    }
}

impl PlatformMetricsSampler for NativePlatformMetricsSampler {
    fn sample(&self) -> ThrottleInputs {
        self.sample_at(Instant::now())
    }
}

fn cpu_ticks(host: u32) -> Option<[u32; 4]> {
    let mut info = [0u32; HOST_CPU_LOAD_INFO_COUNT as usize];
    let mut count = HOST_CPU_LOAD_INFO_COUNT;
    // SAFETY: `info` has room for `count` 32-bit words and both pointers
    // stay valid for the call; the kernel writes at most `count` words.
    let rc = unsafe {
        host_statistics64(
            host,
            HOST_CPU_LOAD_INFO,
            info.as_mut_ptr().cast(),
            &mut count,
        )
    };
    (rc == KERN_SUCCESS).then_some(info)
}

fn process_cpu_time() -> Option<Duration> {
    let mut usage = MaybeUninit::<libc::rusage>::uninit();
    // SAFETY: `usage` is a valid out-pointer for one `rusage` and
    // `RUSAGE_SELF` never fails for the calling process.
    let rc = unsafe { libc::getrusage(libc::RUSAGE_SELF, usage.as_mut_ptr()) };
    if rc != 0 {
        return None;
    }
    // SAFETY: `getrusage` returned 0, so the struct is initialised.
    let usage = unsafe { usage.assume_init() };
    Some(timeval(usage.ru_utime) + timeval(usage.ru_stime))
}

fn timeval(value: libc::timeval) -> Duration {
    let secs = u64::try_from(value.tv_sec).unwrap_or(0);
    let micros = u64::try_from(value.tv_usec).unwrap_or(0);
    Duration::from_secs(secs) + Duration::from_micros(micros)
}

/// The speed of the fastest network interface that is up and has an
/// address, in kbit/s, from the interface statistics the kernel keeps
/// (`if_data.ifi_baudrate`). Tunnels, bridges, and peer-to-peer
/// interfaces are skipped: their figure is nominal. `None` when no
/// interface reports one.
fn link_speed_kbps() -> Option<u32> {
    use std::collections::{BTreeMap, BTreeSet};
    use std::ffi::CStr;

    let mut list: *mut libc::ifaddrs = ptr::null_mut();
    // SAFETY: `list` is a valid out-pointer; on success the kernel
    // hands back a list that stays valid until `freeifaddrs`.
    if unsafe { libc::getifaddrs(&mut list) } != 0 {
        return None;
    }
    let mut addressed: BTreeSet<String> = BTreeSet::new();
    let mut baud: BTreeMap<String, u64> = BTreeMap::new();
    let mut cursor = list;
    while !cursor.is_null() {
        // SAFETY: `cursor` is a non-null node of the list `getifaddrs`
        // returned, which is not freed until after the loop.
        let entry = unsafe { &*cursor };
        cursor = entry.ifa_next;
        let up = libc::IFF_UP as u32 | libc::IFF_RUNNING as u32;
        if entry.ifa_flags & up != up
            || entry.ifa_flags & libc::IFF_LOOPBACK as u32 != 0
            || entry.ifa_flags & libc::IFF_POINTOPOINT as u32 != 0
            || entry.ifa_addr.is_null()
            || entry.ifa_name.is_null()
        {
            continue;
        }
        // SAFETY: `ifa_name` is a NUL-terminated string owned by the
        // list, checked non-null above.
        let name = unsafe { CStr::from_ptr(entry.ifa_name) }
            .to_string_lossy()
            .into_owned();
        if !name.starts_with("en") {
            continue;
        }
        // SAFETY: `ifa_addr` is non-null and points at a `sockaddr`
        // whose family field is always readable.
        let family = i32::from(unsafe { (*entry.ifa_addr).sa_family });
        if family == libc::AF_INET || family == libc::AF_INET6 {
            addressed.insert(name);
        } else if family == libc::AF_LINK && !entry.ifa_data.is_null() {
            // SAFETY: for an `AF_LINK` entry the kernel points
            // `ifa_data` at this interface's `if_data`.
            let data = unsafe { &*(entry.ifa_data as *const libc::if_data) };
            baud.insert(name, u64::from(data.ifi_baudrate));
        }
    }
    // SAFETY: `list` came from a successful `getifaddrs` and no
    // reference into it outlives this call.
    unsafe { libc::freeifaddrs(list) };

    baud.into_iter()
        .filter(|(name, bits_per_second)| addressed.contains(name) && *bits_per_second > 0)
        .map(|(_, bits_per_second)| u32::try_from(bits_per_second / 1_000).unwrap_or(u32::MAX))
        .max()
}

fn resident_bytes() -> Option<u64> {
    let mut info = MaybeUninit::<libc::proc_taskinfo>::uninit();
    let size = i32::try_from(mem::size_of::<libc::proc_taskinfo>()).ok()?;
    // SAFETY: the buffer is exactly `size` bytes of `proc_taskinfo`
    // storage and the call writes at most that many.
    let written = unsafe {
        libc::proc_pidinfo(
            libc::getpid(),
            libc::PROC_PIDTASKINFO,
            0,
            info.as_mut_ptr().cast(),
            size,
        )
    };
    if written != size {
        return None;
    }
    // SAFETY: the kernel filled the whole struct.
    Some(unsafe { info.assume_init() }.pti_resident_size)
}

fn device_memory_bytes() -> Option<u64> {
    let mut value: u64 = 0;
    let mut len = mem::size_of::<u64>();
    // SAFETY: the name is a NUL-terminated literal and `value` / `len`
    // describe an 8-byte buffer, which is the documented type of
    // `hw.memsize`.
    let rc = unsafe {
        libc::sysctlbyname(
            c"hw.memsize".as_ptr(),
            ptr::addr_of_mut!(value).cast(),
            &mut len,
            ptr::null_mut(),
            0,
        )
    };
    (rc == 0 && len == mem::size_of::<u64>() && value > 0).then_some(value)
}

fn on_battery() -> bool {
    // SAFETY: no arguments, no preconditions; the value is a plain
    // double.
    let remaining = unsafe { IOPSGetTimeRemainingEstimate() };
    remaining != TIME_REMAINING_UNLIMITED
}

/// `(thermal state, Low Power Mode)` from `NSProcessInfo`, or `None` if
/// the Objective-C runtime cannot resolve the class.
fn process_info_state() -> Option<(ThermalPressure, bool)> {
    type SendObject = unsafe extern "C" fn(*mut c_void, *mut c_void) -> *mut c_void;
    type SendInteger = unsafe extern "C" fn(*mut c_void, *mut c_void) -> isize;
    type SendBool = unsafe extern "C" fn(*mut c_void, *mut c_void) -> i8;

    // SAFETY: `objc_msgSend` is a trampoline whose real signature is the
    // one of the method it dispatches to; each cast below matches the
    // Objective-C declaration (`+processInfo` returns an object,
    // `-thermalState` an NSInteger, `-isLowPowerModeEnabled` a BOOL).
    // Selectors and class names are NUL-terminated literals.
    unsafe {
        let class = objc_getClass(c"NSProcessInfo".as_ptr());
        if class.is_null() {
            return None;
        }
        let send_object: SendObject =
            mem::transmute::<unsafe extern "C" fn(), SendObject>(objc_msgSend);
        let info = send_object(class, sel_registerName(c"processInfo".as_ptr()));
        if info.is_null() {
            return None;
        }
        let send_integer: SendInteger =
            mem::transmute::<unsafe extern "C" fn(), SendInteger>(objc_msgSend);
        let thermal = send_integer(info, sel_registerName(c"thermalState".as_ptr()));
        let send_bool: SendBool = mem::transmute::<unsafe extern "C" fn(), SendBool>(objc_msgSend);
        let low_power = send_bool(info, sel_registerName(c"isLowPowerModeEnabled".as_ptr())) != 0;
        Some((thermal_pressure(thermal), low_power))
    }
}

/// `NSProcessInfoThermalState` raw values, nominal through critical.
fn thermal_pressure(raw: isize) -> ThermalPressure {
    match raw {
        0 => ThermalPressure::Nominal,
        1 => ThermalPressure::Fair,
        2 => ThermalPressure::Serious,
        _ => ThermalPressure::Critical,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// With no window-server session, user presence follows the shared
    /// setting from one sample to the next.
    #[test]
    fn with_no_input_signal_user_presence_follows_the_setting() {
        use crate::idle::UserActivitySetting;
        let shared = Arc::new(SharedUserActivity::for_host(
            UserActivitySetting::Always,
            false,
        ));
        let sampler = NativePlatformMetricsSampler::with_idle(NativeIdleNotifier::with_session(
            false,
            shared.clone(),
        ));
        let start = Instant::now();
        assert!(sampler.sample_at(start).user_active);
        shared.set(UserActivitySetting::Never);
        let interval = Duration::from_millis(constants::engine::THROTTLE_SAMPLE_INTERVAL_MILLIS);
        assert!(!sampler.sample_at(start + interval).user_active);
        shared.set(UserActivitySetting::Auto);
        assert!(
            !sampler.sample_at(start + interval * 2).user_active,
            "a Mac with no session counts nobody at the device"
        );
    }

    #[test]
    fn the_link_speed_is_absent_or_a_plausible_figure() {
        // A host with no network, a virtual machine, or an interface
        // that reports nothing gives `None`; that is a valid answer.
        if let Some(kbps) = link_speed_kbps() {
            eprintln!("link speed reported by the OS: {kbps} kbit/s");
            assert!(kbps >= 100, "at least 100 kbit/s, got {kbps}");
        } else {
            eprintln!("the OS reports no link speed");
        }
    }
}
