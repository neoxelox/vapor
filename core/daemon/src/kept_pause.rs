//! The pause of the user, which lasts until they resume: also over an end of
//! the daemon and over a start of the device. `state/pause.json` holds it.
//!
//! A pause holds in memory at once, whatever the disk says. While the file
//! does not say the same, [`KeptPause::problem`] has the words for it, and the
//! daemon tries again.

use std::collections::BTreeSet;
use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use vapor_shared::constants;

/// What the user paused. A file that says anything else is one that cannot be
/// read.
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Paused {
    /// The whole daemon, with each profile that comes later.
    pub all: bool,
    /// The profiles that the user paused one by one.
    pub profiles: BTreeSet<String>,
}

/// The file, and what it holds. The default one has no file, for a runtime of
/// a test.
#[derive(Debug, Default)]
pub struct KeptPause {
    file: Option<PathBuf>,
    /// `None` while nobody knows what the file holds.
    written: Option<Paused>,
    /// Why the file does not hold what the user asked for.
    problem: Option<String>,
    next_try: Option<Instant>,
}

/// How long the daemon waits before it tries a write again.
const TRY_AGAIN: Duration = Duration::from_secs(30);

impl KeptPause {
    /// Reads the pause of before. A file that is there and cannot be read
    /// counts as a pause of everything: to sync against the word of the user
    /// cannot be undone, and a pause can.
    pub fn read(state_directory: &Path) -> (Self, Paused) {
        let file = state_directory.join(constants::runtime::PAUSE_FILE_NAME);
        let read = match std::fs::read(&file) {
            Ok(text) => {
                serde_json::from_slice(&text).map_err(|_| "its text is damaged".to_string())
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(Paused::default()),
            Err(error) => Err(error.to_string()),
        };
        let (written, problem) = match read {
            Ok(paused) => (Some(paused), None),
            Err(reason) => (
                None,
                Some(format!(
                    "{}, so every profile is paused until you resume: {} ({reason})",
                    constants::runtime::PAUSE_UNREAD,
                    file.display()
                )),
            ),
        };
        let paused = written.clone().unwrap_or(Paused {
            all: true,
            profiles: BTreeSet::new(),
        });
        let kept = Self {
            file: Some(file),
            written,
            problem,
            next_try: None,
        };
        (kept, paused)
    }

    pub fn problem(&self) -> Option<&str> {
        self.problem.as_deref()
    }

    /// Makes the file say `paused`, when it says something else. A file that
    /// could not be read stays as it is until the user resumes or pauses,
    /// which is what `is_asked` says.
    pub fn keep(&mut self, paused: &Paused, is_asked: bool, now: Instant) {
        let Some(file) = &self.file else {
            return;
        };
        if self.written.as_ref() == Some(paused) {
            (self.problem, self.next_try) = (None, None);
            return;
        }
        let waits = self.next_try.is_some_and(|next| now < next);
        let is_unread = self.written.is_none() && self.next_try.is_none();
        if !is_asked && (waits || is_unread) {
            return;
        }
        match write(file, paused) {
            Ok(()) => {
                self.written = Some(paused.clone());
                if self.problem.take().is_some() {
                    crate::logging::info("The pause is saved again", &[]);
                }
                self.next_try = None;
            }
            Err(error) => {
                // A file that cannot be read counts as a pause of everything.
                let is_covered = self.written.as_ref().is_none_or(|written| {
                    written.all || !paused.all && paused.profiles.is_subset(&written.profiles)
                });
                let problem = if is_covered {
                    constants::runtime::EARLIER_PAUSE_RETURNS
                } else {
                    constants::runtime::PAUSE_NOT_SAVED
                };
                let problem = format!("{problem}: {} ({error})", file.display());
                if self.problem.as_ref() != Some(&problem) {
                    crate::logging::warning(
                        "The pause is not saved; the daemon tries again",
                        &[("error", error.to_string())],
                    );
                }
                self.problem = Some(problem);
                self.next_try = Some(now + TRY_AGAIN);
            }
        }
    }
}

/// Takes a profile that is removed out of the file: one that gets its id later
/// is another one. Only a process that holds the lock of the daemon calls it. A
/// file that cannot be read stays.
pub fn forget(state_directory: &Path, profile_id: &str) -> io::Result<()> {
    let (kept, mut paused) = KeptPause::read(state_directory);
    match kept.file {
        Some(file) if kept.written.is_some() && paused.profiles.remove(profile_id) => {
            write(&file, &paused)
        }
        _ => Ok(()),
    }
}

/// With nothing paused there is no file.
fn write(file: &Path, paused: &Paused) -> io::Result<()> {
    if *paused != Paused::default() {
        return vapor_shared::runtime_paths::write_private_document(
            file,
            &serde_json::to_value(paused)?,
        );
    }
    match std::fs::remove_file(file) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
        _ => {
            vapor_shared::runtime_paths::sync_directory_of(file);
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn work() -> Paused {
        Paused {
            all: false,
            profiles: BTreeSet::from(["work".to_string()]),
        }
    }

    #[test]
    fn a_pause_is_there_after_a_restart_and_a_resume_leaves_no_file() {
        let temp = tempfile::TempDir::new().expect("temp");
        let now = Instant::now();
        let (mut kept, paused) = KeptPause::read(temp.path());
        assert_eq!((paused, kept.problem()), (Paused::default(), None));
        kept.keep(&work(), true, now);
        assert_eq!(KeptPause::read(temp.path()).1, work());
        assert_eq!(
            std::fs::read_to_string(temp.path().join("pause.json")).expect("the file"),
            "{\n  \"all\": false,\n  \"profiles\": [\n    \"work\"\n  ]\n}\n"
        );
        kept.keep(&Paused::default(), true, now);
        assert_eq!(std::fs::read_dir(temp.path()).expect("list").count(), 0);
    }

    #[test]
    fn a_file_that_cannot_be_read_pauses_everything_and_stays_until_the_user_says_something() {
        for text in ["{\"all\": fal", "{}", "{\"all\": false, \"until\": 7}"] {
            let temp = tempfile::TempDir::new().expect("temp");
            let file = temp.path().join("pause.json");
            std::fs::write(&file, text).expect("write");
            let now = Instant::now();
            let (mut kept, paused) = KeptPause::read(temp.path());
            assert!(paused.all, "{text}");
            assert!(
                kept.problem()
                    .is_some_and(|problem| problem.contains("until you resume"))
            );
            kept.keep(&paused, false, now + Duration::from_secs(3_600));
            forget(temp.path(), "work").expect("nothing to forget");
            assert!(kept.problem().is_some());
            assert_eq!(std::fs::read_to_string(&file).expect("read"), text);

            kept.keep(&Paused::default(), true, now);
            assert_eq!(kept.problem(), None);
            assert!(!file.exists());
        }
    }

    #[test]
    fn a_profile_that_is_removed_leaves_the_file() {
        let temp = tempfile::TempDir::new().expect("temp");
        forget(temp.path(), "work").expect("no file");
        let mut paused = work();
        paused.profiles.insert("home".to_string());
        KeptPause::read(temp.path())
            .0
            .keep(&paused, true, Instant::now());
        forget(temp.path(), "home").expect("forget");
        assert_eq!(KeptPause::read(temp.path()).1, work());
        forget(temp.path(), "work").expect("forget");
        assert_eq!(std::fs::read_dir(temp.path()).expect("list").count(), 0);
    }

    /// The next start takes the file: the words say what that one does.
    #[test]
    fn the_words_say_whether_it_pauses_or_syncs_after_the_next_start() {
        let all = Paused {
            all: true,
            profiles: BTreeSet::new(),
        };
        for (before, asked, words) in [
            (
                Paused::default(),
                work(),
                constants::runtime::PAUSE_NOT_SAVED,
            ),
            (work(), all.clone(), constants::runtime::PAUSE_NOT_SAVED),
            (all, work(), constants::runtime::EARLIER_PAUSE_RETURNS),
            (
                work(),
                Paused::default(),
                constants::runtime::EARLIER_PAUSE_RETURNS,
            ),
        ] {
            let temp = tempfile::TempDir::new().expect("temp");
            // A folder at the place of the file: no write can replace it.
            let file = temp.path().join("pause.json");
            std::fs::create_dir_all(file.join("in the way")).expect("folder");
            let mut kept = KeptPause {
                file: Some(file),
                written: Some(before),
                ..KeptPause::default()
            };
            kept.keep(&asked, true, Instant::now());
            assert!(kept.problem().is_some_and(|it| it.starts_with(words)));
        }
    }

    #[test]
    fn a_write_that_fails_says_so_and_is_tried_again() {
        let temp = tempfile::TempDir::new().expect("temp");
        // A file where the folder of the state has to be.
        let state = temp.path().join("state");
        let (mut kept, _) = KeptPause::read(&state);
        std::fs::write(&state, b"x").expect("write");
        let now = Instant::now();
        kept.keep(&work(), true, now);
        assert!(
            kept.problem()
                .is_some_and(|problem| problem.contains("syncs again"))
        );

        std::fs::remove_file(&state).expect("remove");
        kept.keep(&work(), false, now + Duration::from_secs(1));
        assert!(kept.problem().is_some(), "not on each tick");
        kept.keep(&work(), false, now + TRY_AGAIN);
        assert_eq!(kept.problem(), None);
        assert_eq!(KeptPause::read(&state).1, work());
    }

    #[test]
    fn a_write_that_nobody_needs_any_more_holds_no_later_one() {
        let temp = tempfile::TempDir::new().expect("temp");
        let state = temp.path().join("state");
        let (mut kept, before) = KeptPause::read(&state);
        std::fs::write(&state, b"x").expect("write");
        let now = Instant::now();
        kept.keep(&work(), true, now);
        assert!(kept.problem().is_some());
        // The user takes it back, and the file says that already.
        kept.keep(&before, true, now);
        assert_eq!(kept.problem(), None);

        std::fs::remove_file(&state).expect("remove");
        kept.keep(&work(), false, now);
        assert_eq!(KeptPause::read(&state).1, work());
    }
}
