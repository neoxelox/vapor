//! Windows `PlatformMetricsSampler` stub: static default inputs until
//! the GetSystemTimes / power-status bridge lands with the Windows surface.

use std::sync::Arc;

use super::{PlatformMetricsSampler, StaticPlatformMetricsSampler, ThrottleInputs};
use crate::idle::SharedUserActivity;

#[derive(Debug, Default)]
pub struct NativePlatformMetricsSampler {
    fallback: StaticPlatformMetricsSampler,
}

impl NativePlatformMetricsSampler {
    pub fn for_current_host() -> Self {
        Self::default()
    }

    /// The same placeholder sampler: user presence is not one of its
    /// inputs yet, so it reads no `userActivity` setting.
    pub fn for_current_host_with(_user_activity: Arc<SharedUserActivity>) -> Self {
        Self::default()
    }

    /// `false`: every input is a placeholder on this OS.
    pub fn has_native_sampling() -> bool {
        false
    }

    /// The inputs this host feeds the throttle, for logs and doctor.
    pub fn input_sources() -> &'static str {
        "none; every input is a placeholder on Windows"
    }
}

impl PlatformMetricsSampler for NativePlatformMetricsSampler {
    fn sample(&self) -> ThrottleInputs {
        self.fallback.sample()
    }
}
