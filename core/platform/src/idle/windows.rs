//! Windows `IdleNotifier` stub. Reports zero idle time so idle boost never
//! engages on an unmeasured host; the GetLastInputInfo bridge lands with
//! the Windows surface. With no input signal, the `userActivity` setting
//! decides, and `auto` keeps the zero reading.

use std::sync::Arc;
use std::time::Duration;

use super::{IdleNotifier, SharedUserActivity, idle_without_signal};

#[derive(Debug, Default)]
pub struct NativeIdleNotifier {
    user_activity: Arc<SharedUserActivity>,
}

impl NativeIdleNotifier {
    pub fn for_current_host() -> Self {
        Self::default()
    }

    /// The notifier of this host, which reads `user_activity`.
    pub fn for_current_host_with(user_activity: Arc<SharedUserActivity>) -> Self {
        Self { user_activity }
    }

    pub fn has_gui_session(&self) -> bool {
        false
    }

    /// Whether the host reads keyboard and pointer input: not yet on
    /// Windows, so the `userActivity` setting decides.
    pub fn has_input_signal(&self) -> bool {
        false
    }
}

impl IdleNotifier for NativeIdleNotifier {
    fn idle_for(&self) -> Duration {
        idle_without_signal(self.user_activity.get(), Duration::ZERO)
    }
}
