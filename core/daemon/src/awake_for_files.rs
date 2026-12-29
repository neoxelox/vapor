//! Keeps the device awake while files move.
//!
//! A long first sync would stand still for the night, because a device
//! that nobody uses goes to sleep. One hold serves every profile. On
//! battery there is none, nor for a sync that is short or gets no further
//! (`SyncRound::is_worth_staying_awake`).

use std::io;
use std::sync::Arc;
use std::time::{Duration, Instant};

use vapor_platform::{AwakeHold, KeepAwake};

use crate::logging;

/// How long after a refusal the system is asked again.
const ASKS_AGAIN_AFTER: Duration = Duration::from_secs(60);

pub struct AwakeForFiles {
    keep_awake: Arc<dyn KeepAwake>,
    /// The `keepAwake` setting.
    is_on: bool,
    state: State,
}

enum State {
    Free,
    Held {
        _until_it_drops: AwakeHold,
    },
    /// The system gave no hold.
    Refused {
        at: Instant,
    },
}

impl AwakeForFiles {
    pub fn new(keep_awake: Arc<dyn KeepAwake>, is_on: bool) -> Self {
        Self {
            keep_awake,
            is_on,
            state: State::Free,
        }
    }

    /// The next [`Self::update`] applies it.
    pub fn set_on(&mut self, is_on: bool) {
        self.is_on = is_on;
    }

    pub fn is_held(&self) -> bool {
        matches!(self.state, State::Held { .. })
    }

    /// Takes or ends the hold, and says whether that changed. `on_battery`
    /// is asked only while a hold is wanted.
    pub fn update(
        &mut self,
        wanted: bool,
        now: Instant,
        on_battery: impl FnOnce() -> bool,
    ) -> bool {
        let was_held = self.is_held();
        if !(self.is_on && wanted && !on_battery()) {
            self.state = State::Free;
            return was_held;
        }
        let refused_before = match self.state {
            State::Held { .. } => return false,
            State::Refused { at } if now.saturating_duration_since(at) < ASKS_AGAIN_AFTER => {
                return false;
            }
            State::Refused { .. } => true,
            State::Free => false,
        };
        self.state = match self.keep_awake.hold() {
            Ok(hold) => State::Held {
                _until_it_drops: hold,
            },
            Err(error) => {
                if !refused_before && error.kind() != io::ErrorKind::Unsupported {
                    logging::info(
                        "The system did not let Vapor keep the device awake while files move",
                        &[("error", error.to_string())],
                    );
                }
                State::Refused { at: now }
            }
        };
        self.is_held()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use vapor_platform::InMemoryKeepAwake;

    #[test]
    fn the_device_is_held_while_files_move_on_the_charger_and_the_setting_is_on() {
        let now = Instant::now();
        let device = InMemoryKeepAwake::default();
        let mut awake = AwakeForFiles::new(Arc::new(device.clone()), true);
        assert!(!awake.update(false, now, || panic!("nobody asks at rest")));
        assert!(awake.update(true, now, || false));
        assert!(device.is_held() && awake.is_held());
        assert!(!awake.update(true, now, || false), "it goes on");
        assert_eq!(device.taken(), 1);

        assert!(awake.update(true, now, || true));
        assert!(!device.is_held(), "on battery");
        assert!(awake.update(true, now, || false));
        assert!(device.is_held(), "plugged in again");

        awake.set_on(false);
        assert!(awake.update(true, now, || false));
        assert!(!device.is_held(), "the setting is off");
        awake.set_on(true);
        awake.update(true, now, || false);
        assert!(awake.update(false, now, || false));
        assert!(!device.is_held(), "no file moves");

        awake.update(true, now, || false);
        drop(awake);
        assert!(!device.is_held(), "the daemon ended");
    }

    #[test]
    fn a_system_that_refuses_is_asked_again_each_minute_and_when_files_move_the_next_time() {
        #[derive(Default)]
        struct Refuses {
            asked: AtomicUsize,
            gives: AtomicBool,
        }
        impl KeepAwake for Refuses {
            fn hold(&self) -> io::Result<AwakeHold> {
                self.asked.fetch_add(1, Ordering::SeqCst);
                match self.gives.load(Ordering::SeqCst) {
                    true => Ok(Box::new(())),
                    false => Err(io::Error::other("not now")),
                }
            }
        }
        let system = Arc::new(Refuses::default());
        let asked = || system.asked.load(Ordering::SeqCst);
        let mut awake = AwakeForFiles::new(system.clone(), true);
        let begin = Instant::now();
        let after = |seconds| begin + Duration::from_secs(seconds);
        for second in 0..=59 {
            assert!(!awake.update(true, after(second), || false) && !awake.is_held());
        }
        assert_eq!(asked(), 1);
        assert!(!awake.update(true, after(60), || false));
        assert_eq!(asked(), 2);
        awake.update(false, after(61), || false);
        assert!(!awake.update(true, after(62), || false));
        assert_eq!(asked(), 3);

        system.gives.store(true, Ordering::SeqCst);
        assert!(!awake.update(true, after(121), || false));
        assert!(awake.update(true, after(122), || false) && awake.is_held());
        assert_eq!(asked(), 4);
    }
}
