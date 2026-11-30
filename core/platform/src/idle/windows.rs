//! Windows `IdleNotifier` stub. Reports zero idle time so idle boost never
//! engages on an unmeasured host; the GetLastInputInfo bridge lands with
//! the Windows surface. The sampler of this host reads no input either,
//! so the `userActivity` setting has nothing to change here yet.

use std::sync::Arc;
use std::time::Duration;

use super::{IdleNotifier, SharedUserActivity};

#[derive(Debug, Default)]
pub struct NativeIdleNotifier;

impl NativeIdleNotifier {
    pub fn for_current_host() -> Self {
        Self
    }

    /// The same stub: it reads no input, so it reads no setting.
    pub fn for_current_host_with(_user_activity: Arc<SharedUserActivity>) -> Self {
        Self
    }

    pub fn has_gui_session(&self) -> bool {
        false
    }

    /// Whether the host reads keyboard and pointer input: not yet on
    /// Windows.
    pub fn has_input_signal(&self) -> bool {
        false
    }

    /// Whether the daemon of the installed service reads keyboard and
    /// pointer input: not yet on Windows.
    pub fn installed_daemon_reads_input() -> bool {
        false
    }
}

impl IdleNotifier for NativeIdleNotifier {
    fn idle_for(&self) -> Duration {
        Duration::ZERO
    }
}
