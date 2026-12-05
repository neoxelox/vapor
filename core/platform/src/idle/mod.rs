//! User-idle notifier trait, the fakes, and the per-OS native source.
//!
//! See `docs/architecture/platform-abstractions.md` §`IdleNotifier`.
//! macOS reads the HID idle clock (`macos.rs`). Linux knows whether a
//! graphical session exists at all (`linux.rs`): a headless host is
//! idle, a desktop reports zero idle time until a display-server idle
//! query is wired. Windows is not a shipping surface yet; its
//! `NativeIdleNotifier` reports zero idle time, which keeps idle boost
//! off rather than running boosted ceilings on an unmeasured host.
//!
//! Where the host gives no input signal (a Mac with no window-server
//! session, every Linux host), the `userActivity` setting decides who
//! counts as a user at the device. The native notifier reads it from a
//! [`SharedUserActivity`], so a change applies at the next reading. The
//! Windows stub reads no input and no setting.

use std::sync::Mutex;
use std::sync::atomic::{AtomicU8, Ordering};
use std::time::Duration;

pub use vapor_shared::UserActivitySetting;
use vapor_shared::constants;

#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "macos")]
pub use macos::NativeIdleNotifier;

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "linux")]
pub use linux::NativeIdleNotifier;

#[cfg(target_os = "windows")]
mod windows;
#[cfg(target_os = "windows")]
pub use windows::NativeIdleNotifier;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum UserActivity {
    Active,
    Idle,
}

pub trait IdleNotifier: Send + Sync {
    /// How long the user has been idle. Returns `Duration::ZERO` when
    /// there is no signal available (or the user is currently active).
    fn idle_for(&self) -> Duration;

    /// Cheap derived view: `Active` when `idle_for` is below
    /// `idle_threshold`, otherwise `Idle`.
    fn user_activity(&self, idle_threshold: Duration) -> UserActivity {
        if self.idle_for() >= idle_threshold {
            UserActivity::Idle
        } else {
            UserActivity::Active
        }
    }
}

/// The `userActivity` setting as every idle source of one daemon reads
/// it. The daemon sets it at start and on each live change.
#[derive(Debug)]
pub struct SharedUserActivity {
    setting: AtomicU8,
    /// Whether a host source reads the setting, and if so whether the
    /// host gives an input signal of its own. `None` when the throttle
    /// inputs of the daemon are fixed and nothing reads it.
    host_input_signal: Option<bool>,
}

impl SharedUserActivity {
    /// The setting for the idle sources of this host.
    pub fn for_current_host(setting: UserActivitySetting) -> Self {
        Self::for_host(
            setting,
            NativeIdleNotifier::for_current_host().has_input_signal(),
        )
    }

    /// The setting for a host that gives an input signal or not.
    pub fn for_host(setting: UserActivitySetting, input_signal: bool) -> Self {
        Self {
            setting: AtomicU8::new(encode(setting)),
            host_input_signal: Some(input_signal),
        }
    }

    /// The setting of a daemon whose throttle inputs are fixed: no
    /// source of this host reads it.
    pub fn unread(setting: UserActivitySetting) -> Self {
        Self {
            setting: AtomicU8::new(encode(setting)),
            host_input_signal: None,
        }
    }

    pub fn get(&self) -> UserActivitySetting {
        decode(self.setting.load(Ordering::Relaxed))
    }

    pub fn set(&self, setting: UserActivitySetting) {
        self.setting.store(encode(setting), Ordering::Relaxed);
    }

    /// What the setting does where it is read, for the daemon log.
    pub fn effect(&self) -> &'static str {
        match (self.host_input_signal, self.get()) {
            (None, _) => "none: this daemon does not read the input of this host",
            (Some(true), _) => "none: this device reads its keyboard and pointer",
            (Some(false), UserActivitySetting::Auto) => {
                "this device gives no input signal: a host with no desktop counts nobody at \
                 the device, a Linux desktop counts a user"
            }
            (Some(false), UserActivitySetting::Always) => {
                "a user counts as present at all times: sync runs slower and idle boost stays off"
            }
            (Some(false), UserActivitySetting::Never) => {
                "nobody counts as present: idle boost may run"
            }
        }
    }
}

impl Default for SharedUserActivity {
    fn default() -> Self {
        Self::unread(UserActivitySetting::default())
    }
}

fn encode(setting: UserActivitySetting) -> u8 {
    match setting {
        UserActivitySetting::Auto => 0,
        UserActivitySetting::Always => 1,
        UserActivitySetting::Never => 2,
    }
}

fn decode(value: u8) -> UserActivitySetting {
    match value {
        1 => UserActivitySetting::Always,
        2 => UserActivitySetting::Never,
        _ => UserActivitySetting::Auto,
    }
}

/// The idle time of a host that gives no input signal: `always` counts
/// a user at the device, `never` counts nobody, and `auto` keeps what
/// the host reads without a signal.
pub fn idle_without_signal(setting: UserActivitySetting, host_reading: Duration) -> Duration {
    match setting {
        UserActivitySetting::Auto => host_reading,
        UserActivitySetting::Always => Duration::ZERO,
        UserActivitySetting::Never => AlwaysIdleNotifier::IDLE_FOR,
    }
}

/// Whether an idle time means a user at the device, for the throttle:
/// input inside the last `USER_ACTIVE_INPUT_WINDOW_MILLIS`.
pub fn user_present(idle_for: Duration) -> bool {
    idle_for < Duration::from_millis(constants::engine::USER_ACTIVE_INPUT_WINDOW_MILLIS)
}

/// Reports the user as always-idle. Headless / CLI default.
#[derive(Debug, Default)]
pub struct AlwaysIdleNotifier;

impl AlwaysIdleNotifier {
    pub const IDLE_FOR: Duration = Duration::from_secs(86_400);
}

impl IdleNotifier for AlwaysIdleNotifier {
    fn idle_for(&self) -> Duration {
        Self::IDLE_FOR
    }
}

/// Test fake whose `idle_for` reading is set explicitly.
#[derive(Debug, Default)]
pub struct ManualIdleNotifier {
    inner: Mutex<Duration>,
}

impl ManualIdleNotifier {
    pub fn new(idle_for: Duration) -> Self {
        Self {
            inner: Mutex::new(idle_for),
        }
    }

    pub fn set(&self, idle_for: Duration) {
        *self
            .inner
            .lock()
            .expect("ManualIdleNotifier mutex poisoned") = idle_for;
    }
}

impl IdleNotifier for ManualIdleNotifier {
    fn idle_for(&self) -> Duration {
        *self
            .inner
            .lock()
            .expect("ManualIdleNotifier mutex poisoned")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What every implementation holds to: a reading comes back with
    /// no wait, and the derived view follows it at both ends. The
    /// reading itself is whatever the host says: a device that nobody
    /// touched for a weekend reads two days, and the contract holds
    /// there too.
    fn exercise_contract(notifier: &dyn IdleNotifier) {
        for _ in 0..2 {
            let _ = notifier.idle_for();
        }
        assert_eq!(notifier.user_activity(Duration::ZERO), UserActivity::Idle);
        assert_eq!(notifier.user_activity(Duration::MAX), UserActivity::Active);
    }

    #[test]
    fn the_fakes_satisfy_the_contract() {
        exercise_contract(&AlwaysIdleNotifier);
        exercise_contract(&ManualIdleNotifier::new(Duration::ZERO));
        exercise_contract(&ManualIdleNotifier::new(Duration::from_secs(90)));
    }

    #[test]
    fn the_native_notifier_satisfies_the_contract() {
        exercise_contract(&NativeIdleNotifier::for_current_host());
    }

    /// On a host with no input signal, `always` counts a user at the
    /// device at every reading, `never` counts nobody, and `auto` keeps
    /// what the host reads. A change applies at the next reading.
    #[test]
    fn the_setting_gives_the_reading_of_a_host_with_no_input_signal() {
        for host_reading in [Duration::ZERO, AlwaysIdleNotifier::IDLE_FOR] {
            assert_eq!(
                idle_without_signal(UserActivitySetting::Auto, host_reading),
                host_reading
            );
            let always = idle_without_signal(UserActivitySetting::Always, host_reading);
            assert!(user_present(always), "always: a user at the device");
            let never = idle_without_signal(UserActivitySetting::Never, host_reading);
            assert!(!user_present(never), "never: nobody at the device");
            assert_eq!(never, AlwaysIdleNotifier::IDLE_FOR);
        }
        assert!(!user_present(Duration::from_millis(
            constants::engine::USER_ACTIVE_INPUT_WINDOW_MILLIS
        )));

        let shared = SharedUserActivity::for_host(UserActivitySetting::Always, false);
        assert_eq!(shared.get(), UserActivitySetting::Always);
        assert!(shared.effect().starts_with("a user counts as present"));
        shared.set(UserActivitySetting::Never);
        assert_eq!(shared.get(), UserActivitySetting::Never);
        assert!(shared.effect().starts_with("nobody counts as present"));
        let with_signal = SharedUserActivity::for_host(UserActivitySetting::Never, true);
        assert_eq!(
            with_signal.effect(),
            "none: this device reads its keyboard and pointer"
        );
        assert!(
            SharedUserActivity::default()
                .effect()
                .contains("does not read the input of this host")
        );
    }

    /// The native notifier takes a change of the shared setting at its
    /// next reading, wherever the host gives no input signal.
    #[test]
    fn the_native_notifier_reads_the_shared_setting() {
        let shared = std::sync::Arc::new(SharedUserActivity::for_current_host(
            UserActivitySetting::Auto,
        ));
        let notifier = NativeIdleNotifier::for_current_host_with(shared.clone());
        if notifier.has_input_signal() {
            shared.set(UserActivitySetting::Never);
            assert_ne!(
                notifier.idle_for(),
                AlwaysIdleNotifier::IDLE_FOR,
                "a host that reads its input keeps its reading"
            );
            return;
        }
        if cfg!(target_os = "windows") {
            return;
        }
        shared.set(UserActivitySetting::Always);
        assert_eq!(notifier.idle_for(), Duration::ZERO);
        shared.set(UserActivitySetting::Never);
        assert_eq!(notifier.idle_for(), AlwaysIdleNotifier::IDLE_FOR);
    }

    #[test]
    fn always_idle_notifier_classifies_user_as_idle_against_threshold() {
        let notifier = AlwaysIdleNotifier;
        assert_eq!(
            notifier.user_activity(Duration::from_secs(60)),
            UserActivity::Idle
        );
    }

    #[test]
    fn manual_idle_notifier_set_changes_classification() {
        let notifier = ManualIdleNotifier::new(Duration::from_secs(0));
        assert_eq!(
            notifier.user_activity(Duration::from_secs(30)),
            UserActivity::Active
        );
        notifier.set(Duration::from_secs(120));
        assert_eq!(
            notifier.user_activity(Duration::from_secs(30)),
            UserActivity::Idle
        );
    }

    /// With a window-server session the HID clock answers; without one
    /// (SSH, CI agents) the notifier reports the headless always-idle
    /// reading. Either way the value is finite and never panics.
    #[cfg(target_os = "macos")]
    #[test]
    fn native_notifier_reports_a_reading_for_the_current_session() {
        let notifier = NativeIdleNotifier::for_current_host();
        let idle_for = notifier.idle_for();
        if notifier.has_gui_session() {
            assert!(idle_for < AlwaysIdleNotifier::IDLE_FOR);
        } else {
            assert_eq!(idle_for, AlwaysIdleNotifier::IDLE_FOR);
        }
    }
}
