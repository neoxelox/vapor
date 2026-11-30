//! Linux `IdleNotifier`.
//!
//! Idle time on a Linux desktop lives with the display server, and
//! reading it means an X11 screensaver query or a Wayland idle-notify
//! protocol, each a client library of its own. Neither is wired yet.
//! What this notifier knows is whether a graphical session exists at
//! all (`DISPLAY` or `WAYLAND_DISPLAY`): without one, a server or a
//! container, the host is idle by definition and idle boost may run;
//! with one, the reading is zero, so idle boost stays off rather than
//! running boosted ceilings while someone may be typing. Neither reading
//! is an input signal, so the `userActivity` setting decides on every
//! Linux host, and `auto` keeps the two readings above.

use std::sync::Arc;
use std::time::Duration;

use super::{AlwaysIdleNotifier, IdleNotifier, SharedUserActivity, idle_without_signal};

#[derive(Debug)]
pub struct NativeIdleNotifier {
    gui_session: bool,
    user_activity: Arc<SharedUserActivity>,
}

impl Default for NativeIdleNotifier {
    fn default() -> Self {
        Self::for_current_host()
    }
}

impl NativeIdleNotifier {
    pub fn for_current_host() -> Self {
        Self::for_current_host_with(Arc::default())
    }

    /// The notifier of this host, which reads `user_activity`.
    pub fn for_current_host_with(user_activity: Arc<SharedUserActivity>) -> Self {
        let gui_session = ["DISPLAY", "WAYLAND_DISPLAY"]
            .iter()
            .any(|name| std::env::var_os(name).is_some_and(|value| !value.is_empty()));
        Self {
            gui_session,
            user_activity,
        }
    }

    /// Whether a display server session exists, which is what would
    /// make a user-idle reading meaningful.
    pub fn has_gui_session(&self) -> bool {
        self.gui_session
    }

    /// Whether the host reads keyboard and pointer input: not yet on
    /// Linux, so the `userActivity` setting decides.
    pub fn has_input_signal(&self) -> bool {
        false
    }

    /// Whether the daemon of the installed service reads keyboard and
    /// pointer input: not yet on Linux.
    pub fn installed_daemon_reads_input() -> bool {
        false
    }

    /// A notifier with or without a graphical session, whatever this
    /// process has.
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
        let reading = if self.gui_session {
            Duration::ZERO
        } else {
            AlwaysIdleNotifier::IDLE_FOR
        };
        idle_without_signal(self.user_activity.get(), reading)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use crate::idle::UserActivitySetting;

    fn notifier(gui_session: bool, setting: UserActivitySetting) -> NativeIdleNotifier {
        NativeIdleNotifier::with_session(
            gui_session,
            Arc::new(SharedUserActivity::for_host(setting, false)),
        )
    }

    #[test]
    fn a_headless_host_is_always_idle_and_a_desktop_is_never_boosted() {
        let headless = notifier(false, UserActivitySetting::Auto);
        assert_eq!(headless.idle_for(), AlwaysIdleNotifier::IDLE_FOR);
        let desktop = notifier(true, UserActivitySetting::Auto);
        assert_eq!(desktop.idle_for(), Duration::ZERO);
        assert!(desktop.has_gui_session());
    }

    #[test]
    fn the_setting_decides_on_a_headless_host_and_on_a_desktop() {
        for gui_session in [false, true] {
            let host = notifier(gui_session, UserActivitySetting::Always);
            assert_eq!(host.idle_for(), Duration::ZERO, "gui {gui_session}");
            host.user_activity.set(UserActivitySetting::Never);
            assert_eq!(
                host.idle_for(),
                AlwaysIdleNotifier::IDLE_FOR,
                "gui {gui_session}"
            );
        }
    }
}
