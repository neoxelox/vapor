//! A message that tells an app that what it shows is old.
//!
//! An app reads the state of the daemon from the CLI. Without a message
//! it can only read on a timer, so a change is on the screen late, and a
//! shorter timer costs an idle device its battery. The daemon sends a
//! message when something changed, and the app reads then. A message
//! has a topic and no content: no path, no name of an account, and no
//! state leaves the daemon this way.
//!
//! A message can get lost, and several can arrive as one. So an app keeps
//! its timer, and a message is only the reason to read now.
//!
//! macOS sends it with `notify_post` (`macos.rs`). Linux and Windows have
//! no app yet, and their form sends nothing (`silent.rs`).

use std::io;
use std::sync::{Arc, Mutex};

#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "macos")]
pub use macos::NativeAppMessages;

#[cfg(not(target_os = "macos"))]
mod silent;
#[cfg(not(target_os = "macos"))]
pub use silent::NativeAppMessages;

#[cfg(test)]
mod contract;

/// What changed.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Topic {
    /// What an app shows also with no window open: the state of a
    /// profile, a question, a file that cannot sync.
    State,
    /// What only a person who looks sees: the files that synced, and the
    /// numbers of a sync that runs.
    Progress,
}

impl Topic {
    pub fn wire_name(self) -> &'static str {
        match self {
            Self::State => "state",
            Self::Progress => "progress",
        }
    }
}

/// The messages of one install.
pub trait AppMessages: Send + Sync {
    /// The name that an app listens to for `topic`, or `None` on a host
    /// where nothing is sent. Every process of the install gets the same
    /// one, and another install on the device has another one.
    fn name(&self, topic: Topic) -> Option<String>;

    /// Tells every app that listens. It waits for none of them, and with
    /// nobody there it does nothing.
    fn send(&self, topic: Topic) -> io::Result<()>;
}

/// Messages that stay in this process, for tests.
#[derive(Clone, Debug, Default)]
pub struct InMemoryAppMessages {
    install: String,
    /// The names that were sent, of every install that shares them.
    sent: Arc<Mutex<Vec<String>>>,
}

impl InMemoryAppMessages {
    pub fn for_install(install: &str) -> Self {
        Self {
            install: install.to_string(),
            sent: Arc::default(),
        }
    }

    /// Another install on the same device.
    pub fn next_to(&self, install: &str) -> Self {
        Self {
            install: install.to_string(),
            sent: self.sent.clone(),
        }
    }

    /// How many messages of `topic` this install sent.
    pub fn count(&self, topic: Topic) -> usize {
        let name = self.name(topic);
        self.lock()
            .iter()
            .filter(|sent| Some(*sent) == name.as_ref())
            .count()
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Vec<String>> {
        self.sent
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

impl AppMessages for InMemoryAppMessages {
    fn name(&self, topic: Topic) -> Option<String> {
        Some(format!("memory.{}.{}", topic.wire_name(), self.install))
    }

    fn send(&self, topic: Topic) -> io::Result<()> {
        let name = self.name(topic);
        self.lock().extend(name);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_messages_in_memory_satisfy_the_contract() {
        let messages = InMemoryAppMessages::for_install("one");
        let other = messages.next_to("two");
        contract::run_contract(&messages, &other, |name| {
            let sent = messages.sent.clone();
            let name = name.to_string();
            let mut read = sent.lock().expect("the names").len();
            Box::new(move |_| {
                let sent = sent.lock().expect("the names");
                let heard = sent[read..].contains(&name);
                read = sent.len();
                heard
            })
        });
    }

    /// An app never hears the daemon of a checkout or of a sandbox.
    #[cfg(target_os = "macos")]
    #[test]
    fn two_runtime_directories_have_no_message_in_common() {
        use std::path::Path;
        use vapor_shared::runtime_paths::install_tag_of;

        let default = Path::new("/Users/sam/.vapor");
        let names = |directory: &str| {
            let tag = install_tag_of(Path::new(directory), Some(default));
            assert!(!tag.contains("sam"), "no path is in a name: {tag}");
            let messages = NativeAppMessages::for_install(&tag);
            [Topic::State, Topic::Progress].map(|topic| messages.name(topic).expect("a name"))
        };
        let real = names("/Users/sam/.vapor");
        assert_eq!(real, names("/Users/sam/.vapor"));
        for other in ["/Users/sam/code/vapor/.vapor", "/Users/sam/.vapor2"] {
            for name in names(other) {
                assert!(!real.contains(&name), "{other}: {name}");
            }
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn the_native_messages_satisfy_the_contract() {
        let messages = NativeAppMessages::for_install(&format!("test-{}", std::process::id()));
        let other = NativeAppMessages::for_install(&format!("test-{}-b", std::process::id()));
        contract::run_contract(&messages, &other, macos::listen);
    }

    #[cfg(not(target_os = "macos"))]
    #[test]
    fn a_host_with_no_app_gives_no_name_and_sends_nothing() {
        let messages = NativeAppMessages::for_install("test");
        assert_eq!(messages.name(Topic::State), None);
        messages.send(Topic::State).expect("nothing to do");
    }
}
