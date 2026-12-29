//! What every [`AppMessages`] that sends holds to. The fake and the
//! native one run this one body.

use std::time::Duration;

use super::{AppMessages, Topic};

/// Whether a listener heard a message since it was asked last. It waits
/// for one as long as it is told.
pub(super) type Listener = Box<dyn FnMut(Duration) -> bool>;

const SOON: Duration = Duration::from_secs(10);

/// `other` belongs to another install on the same device. `listen` makes
/// a listener of a name.
pub(super) fn run_contract(
    messages: &dyn AppMessages,
    other: &dyn AppMessages,
    listen: impl Fn(&str) -> Listener,
) {
    let name = |of: &dyn AppMessages, topic| of.name(topic).expect("a name");
    assert_eq!(
        name(messages, Topic::State),
        name(messages, Topic::State),
        "every process gets the same name"
    );

    messages.send(Topic::State).expect("with nobody there");

    let mut state = listen(&name(messages, Topic::State));
    let mut progress = listen(&name(messages, Topic::Progress));
    let mut state_of_the_other = listen(&name(other, Topic::State));
    assert!(!state(Duration::ZERO), "an old message is not heard");

    messages.send(Topic::State).expect("send");
    assert!(state(SOON), "the listener of the topic hears it");
    messages.send(Topic::Progress).expect("send");
    assert!(progress(SOON), "the other topic has a message of its own");
    assert!(!state(Duration::ZERO), "which the first one does not hear");
    assert!(
        !state_of_the_other(Duration::ZERO),
        "another install hears nothing"
    );

    // Two can arrive as one, and the last one never gets lost.
    for _ in 0..20 {
        messages.send(Topic::State).expect("send");
    }
    assert!(state(SOON), "a burst is heard");
}
