//! Cross-thread control bits between the IPC server and the runtime
//! tick loop.
//!
//! IPC handler threads write into this struct via the
//! `set_*` methods. The runtime tick loop reads + clears them on each
//! tick via `take_*`. The pattern keeps the IPC layer decoupled from
//! the runtime: IPC never holds the runtime mutex, the runtime never
//! blocks on a channel.
//!
//! The first batch of control requests:
//!
//! - `pause` / `resume`: flip the run-state.
//! - `reconcile`: the user's on-demand sync: a whole-scope reconcile
//!   admitted under any throttle state but `Suspended`, plus a short
//!   boost that releases deferred work, so what the scan finds moves at
//!   once.
//! - `sign_in_changed`: the sign-in of a profile changed in the secret
//!   store, so the one in memory is not used again.
//!
//! A pause acts at once. The others start work, and a profile takes them
//! only while the settings that it runs with are the ones in `vapor.json`.

use std::sync::{Arc, Mutex};

use crate::runtime::TickWaker;

#[derive(Debug, Default)]
pub struct RuntimeControl {
    inner: Mutex<RuntimeControlInner>,
}

/// One of the control requests.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ControlRequest {
    Pause,
    Resume,
    Reconcile,
    SignInChanged,
}

#[derive(Debug, Default)]
struct RuntimeControlInner {
    /// `Some(true)` to flip the run-state to `Paused`; `Some(false)`
    /// to flip back to `Running`. `None` means no pending request.
    pause_request: Option<bool>,
    reconcile_pending: bool,
    sign_in_changed: bool,
    /// Requests for one profile each, in the order they came. Only the
    /// daemon's own control holds any: the multi-profile runtime hands
    /// each one to the control of the profile it names.
    for_profile: Vec<(String, ControlRequest)>,
    /// Set by `DaemonRuntime::attach_control` so control requests wake
    /// the tick loop immediately instead of waiting out the sleep.
    waker: Option<Arc<TickWaker>>,
}

/// What a profile took from its control for one tick.
#[derive(Debug, Default, Eq, PartialEq)]
pub(crate) struct TakenRequests {
    /// `Some(true)` for a pause, `Some(false)` for a resume.
    pub(crate) pause: Option<bool>,
    pub(crate) reconcile: bool,
    pub(crate) sign_in_changed: bool,
}

impl RuntimeControl {
    pub fn new() -> Self {
        Self::default()
    }

    /// Wires the runtime's tick waker in. Called by
    /// `DaemonRuntime::attach_control`.
    pub(crate) fn set_waker(&self, waker: Arc<TickWaker>) {
        self.with_inner(|inner| inner.waker = Some(waker));
    }

    fn notify_waker(&self) {
        let waker = self.with_inner(|inner| inner.waker.clone());
        if let Some(waker) = waker {
            waker.notify();
        }
    }

    /// Mark "pause requested". Idempotent.
    pub fn request_pause(&self) {
        self.request_pause_or_resume(true);
    }

    /// Mark "resume requested". Idempotent.
    pub fn request_resume(&self) {
        self.request_pause_or_resume(false);
    }

    /// A pause or a resume for every profile replaces what was asked
    /// of single profiles before it. The reader applies this request
    /// first and the ones that name a profile after it, so the ones
    /// that are still in the list are the ones that came later.
    fn request_pause_or_resume(&self, pause: bool) {
        self.with_inner(|inner| {
            inner.pause_request = Some(pause);
            inner.for_profile.retain(|(_, request)| {
                !matches!(request, ControlRequest::Pause | ControlRequest::Resume)
            });
        });
        self.notify_waker();
    }

    pub fn request_reconcile(&self) {
        self.with_inner(|inner| inner.reconcile_pending = true);
        self.notify_waker();
    }

    pub fn note_sign_in_change(&self) {
        self.with_inner(|inner| inner.sign_in_changed = true);
        self.notify_waker();
    }

    /// A request for the profile `profile` alone.
    pub fn request_for_profile(&self, profile: &str, request: ControlRequest) {
        self.with_inner(|inner| inner.for_profile.push((profile.to_string(), request)));
        self.notify_waker();
    }

    /// Returns + clears the requests that name a profile.
    pub fn take_profile_requests(&self) -> Vec<(String, ControlRequest)> {
        self.with_inner(|inner| std::mem::take(&mut inner.for_profile))
    }

    /// Returns + clears the requests that can act now. A pause always
    /// can. The others start work, and stay here for a later tick while
    /// `settings_are_current` says no. It is asked after the requests are
    /// seen, so a change of the settings that came before one of them
    /// never escapes it, and only when there is such a request.
    pub(crate) fn take_requests(
        &self,
        settings_are_current: impl FnOnce() -> bool,
    ) -> TakenRequests {
        self.with_inner(|inner| {
            let starts_work = inner.pause_request == Some(false)
                || inner.reconcile_pending
                || inner.sign_in_changed;
            if starts_work && !settings_are_current() {
                return TakenRequests {
                    pause: inner.pause_request.take_if(|pause| *pause),
                    ..TakenRequests::default()
                };
            }
            TakenRequests {
                pause: inner.pause_request.take(),
                reconcile: std::mem::take(&mut inner.reconcile_pending),
                sign_in_changed: std::mem::take(&mut inner.sign_in_changed),
            }
        })
    }

    /// Returns + clears any pending pause/resume request.
    pub fn take_pause_request(&self) -> Option<bool> {
        self.with_inner(|inner| inner.pause_request.take())
    }

    /// Returns + clears any pending reconcile request.
    pub fn take_reconcile_request(&self) -> bool {
        self.with_inner(|inner| std::mem::take(&mut inner.reconcile_pending))
    }

    /// Returns + clears the news of a changed sign-in.
    pub fn take_sign_in_change(&self) -> bool {
        self.with_inner(|inner| std::mem::take(&mut inner.sign_in_changed))
    }

    fn with_inner<R>(&self, body: impl FnOnce(&mut RuntimeControlInner) -> R) -> R {
        let mut guard = self.inner.lock().expect("RuntimeControl mutex poisoned");
        body(&mut guard)
    }
}

#[cfg(test)]
mod order_tests {
    use super::*;

    #[test]
    fn a_request_for_every_profile_replaces_the_earlier_ones_for_one_profile() {
        let control = RuntimeControl::new();
        control.request_for_profile("work", ControlRequest::Pause);
        control.request_for_profile("work", ControlRequest::Reconcile);
        control.request_for_profile("work", ControlRequest::SignInChanged);
        control.request_resume();
        control.request_for_profile("home", ControlRequest::Pause);

        assert_eq!(control.take_pause_request(), Some(false));
        assert_eq!(
            control.take_profile_requests(),
            vec![
                ("work".to_string(), ControlRequest::Reconcile),
                ("work".to_string(), ControlRequest::SignInChanged),
                ("home".to_string(), ControlRequest::Pause),
            ],
            "the pause of work came before the resume of everything, and is gone"
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pause_request_round_trips_once_and_clears_after_take() {
        let control = RuntimeControl::new();
        assert_eq!(control.take_pause_request(), None);
        control.request_pause();
        assert_eq!(control.take_pause_request(), Some(true));
        assert_eq!(control.take_pause_request(), None);
    }

    #[test]
    fn resume_overwrites_pause_request() {
        let control = RuntimeControl::new();
        control.request_pause();
        control.request_resume();
        assert_eq!(control.take_pause_request(), Some(false));
    }

    #[test]
    fn requests_for_a_profile_keep_their_order_and_clear_after_take() {
        let control = RuntimeControl::new();
        control.request_for_profile("work", ControlRequest::Pause);
        control.request_for_profile("home", ControlRequest::Reconcile);
        control.request_for_profile("work", ControlRequest::Resume);
        assert_eq!(
            control.take_profile_requests(),
            vec![
                ("work".to_string(), ControlRequest::Pause),
                ("home".to_string(), ControlRequest::Reconcile),
                ("work".to_string(), ControlRequest::Resume),
            ]
        );
        assert!(control.take_profile_requests().is_empty());
        // A request for one profile is not a request for all of them.
        assert_eq!(control.take_pause_request(), None);
        assert!(!control.take_reconcile_request());
    }

    #[test]
    fn reconcile_request_clears_after_take() {
        let control = RuntimeControl::new();
        control.request_reconcile();
        assert!(control.take_reconcile_request());
        assert!(!control.take_reconcile_request());
    }

    #[test]
    fn what_starts_work_waits_for_the_settings_and_a_pause_does_not() {
        let control = RuntimeControl::new();
        assert_eq!(
            control.take_requests(|| unreachable!("no request, no look at the file")),
            TakenRequests::default()
        );

        control.request_resume();
        control.request_reconcile();
        control.note_sign_in_change();
        assert_eq!(control.take_requests(|| false), TakenRequests::default());

        // A pause that comes later takes the place of the resume that
        // waits, and acts now.
        control.request_pause();
        assert_eq!(
            control.take_requests(|| false),
            TakenRequests {
                pause: Some(true),
                ..TakenRequests::default()
            }
        );

        control.request_resume();
        assert_eq!(
            control.take_requests(|| true),
            TakenRequests {
                pause: Some(false),
                reconcile: true,
                sign_in_changed: true,
            },
            "nothing that waited is lost"
        );
        assert_eq!(control.take_requests(|| true), TakenRequests::default());
    }
}
