//! macOS `IdleNotifier` on the HID idle clock.
//!
//! `CGEventSourceSecondsSinceLastEventType` reports the time since the
//! last keyboard, pointer, or tablet event system-wide. It needs a
//! window-server session; a daemon started over SSH or by a CI agent has
//! none, so the notifier checks once at construction. With no session
//! the host gives no input signal, and the `userActivity` setting gives
//! the reading: the headless always-idle one with `auto`.
#![allow(unsafe_code)]

use std::sync::Arc;
use std::time::Duration;

use core_foundation::base::{CFType, CFTypeRef, TCFType};
use core_foundation::dictionary::CFDictionaryRef;

use super::{AlwaysIdleNotifier, IdleNotifier, SharedUserActivity, idle_without_signal};

/// `kCGEventSourceStateHIDSystemState`.
const HID_SYSTEM_STATE: u32 = 1;
/// `kCGAnyInputEventType`.
const ANY_INPUT_EVENT: u32 = u32::MAX;

#[link(name = "CoreGraphics", kind = "framework")]
unsafe extern "C" {
    fn CGEventSourceSecondsSinceLastEventType(state: u32, event_type: u32) -> f64;
    fn CGSessionCopyCurrentDictionary() -> CFDictionaryRef;
}

#[derive(Debug)]
pub struct NativeIdleNotifier {
    gui_session: bool,
    user_activity: Arc<SharedUserActivity>,
}

impl NativeIdleNotifier {
    pub fn for_current_host() -> Self {
        Self::for_current_host_with(Arc::default())
    }

    /// The notifier of this host, which reads `user_activity` when the
    /// host gives no input signal.
    pub fn for_current_host_with(user_activity: Arc<SharedUserActivity>) -> Self {
        Self {
            gui_session: gui_session_available(),
            user_activity,
        }
    }

    /// Whether the process runs inside a window-server session, which
    /// is what makes the HID idle clock meaningful.
    pub fn has_gui_session(&self) -> bool {
        self.gui_session
    }

    /// Whether the host reads keyboard and pointer input. Where it does
    /// not, the `userActivity` setting decides.
    pub fn has_input_signal(&self) -> bool {
        self.gui_session
    }

    /// Whether the daemon of the installed service reads keyboard and
    /// pointer input. Its LaunchAgent runs in the login session of the
    /// user (`gui/<uid>`), where the HID clock answers, whatever session
    /// the asking process has (a shell over SSH has none).
    pub fn installed_daemon_reads_input() -> bool {
        true
    }

    /// A notifier with or without a window-server session, whatever
    /// this process has.
    #[cfg(test)]
    pub(crate) fn with_session(gui_session: bool, user_activity: Arc<SharedUserActivity>) -> Self {
        Self {
            gui_session,
            user_activity,
        }
    }
}

impl IdleNotifier for NativeIdleNotifier {
    fn idle_for(&self) -> Duration {
        if !self.gui_session {
            return idle_without_signal(self.user_activity.get(), AlwaysIdleNotifier::IDLE_FOR);
        }
        // SAFETY: plain value-returning call with constant arguments.
        let seconds =
            unsafe { CGEventSourceSecondsSinceLastEventType(HID_SYSTEM_STATE, ANY_INPUT_EVENT) };
        if !seconds.is_finite() || seconds < 0.0 {
            return Duration::ZERO;
        }
        Duration::from_secs_f64(seconds)
    }
}

fn gui_session_available() -> bool {
    // SAFETY: no arguments; returns NULL outside a login session,
    // otherwise a +1 dictionary we release immediately.
    let session = unsafe { CGSessionCopyCurrentDictionary() };
    if session.is_null() {
        return false;
    }
    // SAFETY: non-null, owned by us (create rule).
    drop(unsafe { CFType::wrap_under_create_rule(session as CFTypeRef) });
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::idle::UserActivitySetting;

    /// With no window-server session the setting gives the reading; with
    /// one, the HID clock does, whatever the setting says.
    #[test]
    fn the_setting_decides_only_without_a_window_server_session() {
        let shared = Arc::new(SharedUserActivity::for_host(
            UserActivitySetting::Always,
            false,
        ));
        let headless = NativeIdleNotifier::with_session(false, shared.clone());
        assert!(!headless.has_input_signal());
        assert_eq!(headless.idle_for(), Duration::ZERO);
        shared.set(UserActivitySetting::Never);
        assert_eq!(headless.idle_for(), AlwaysIdleNotifier::IDLE_FOR);
        shared.set(UserActivitySetting::Auto);
        assert_eq!(headless.idle_for(), AlwaysIdleNotifier::IDLE_FOR);

        if !gui_session_available() {
            return;
        }
        let desktop = NativeIdleNotifier::with_session(
            true,
            Arc::new(SharedUserActivity::for_host(
                UserActivitySetting::Never,
                true,
            )),
        );
        assert!(desktop.has_input_signal());
        // The HID clock gives fractions of a second, never the exact
        // reading that `never` gives; any other length is a real one,
        // a weekend with no input included.
        assert_ne!(
            desktop.idle_for(),
            AlwaysIdleNotifier::IDLE_FOR,
            "`never` does not replace the HID clock"
        );
    }
}
