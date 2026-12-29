//! What every [`KeepAwake`] that can hold a device keeps to. The fake and
//! the native one run this one body.

use super::KeepAwake;

/// `is_held` asks the system, and not the hold.
pub(super) fn run_contract(keep_awake: &dyn KeepAwake, is_held: &dyn Fn() -> bool) {
    assert!(!is_held(), "nobody asked for a hold yet");

    let first = keep_awake.hold().expect("a hold");
    assert!(is_held());
    let second = keep_awake.hold().expect("a second hold");
    drop(first);
    assert!(is_held(), "the second one still holds");
    drop(second);
    assert!(!is_held(), "a hold ends when it drops");

    let again = keep_awake.hold().expect("a hold after the end of one");
    assert!(is_held());
    // The thread that ends a hold can be another one.
    std::thread::spawn(move || drop(again))
        .join()
        .expect("the thread");
    assert!(!is_held());
}
