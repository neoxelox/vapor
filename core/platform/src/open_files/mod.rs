//! Which programs can still write into a file.
//!
//! A program that has a file open keeps it under each name: it writes on
//! after another program renamed the file, and also after a removal, when
//! nobody can reach those bytes any more. So a caller that removes a file
//! of the user gives it another name first, under which no program opens
//! it, and then asks here.
//!
//! macOS asks for the open files and the mapped files of each process
//! (`macos.rs`), Linux reads `/proc` (`linux.rs`). One pass answers for
//! any number of files. It names a file by the number that its volume
//! gives it. Nobody can be asked about a volume that is on another
//! machine, nor on Windows, which is not a shipping surface yet
//! (`windows.rs`).
//!
//! The system shows a user the processes of that user. One of root or of
//! another user that has the file open is not seen.

use std::path::Path;

#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "macos")]
pub use macos::NativeOpenFiles;

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "linux")]
pub use linux::NativeOpenFiles;

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
mod windows;
#[cfg(not(any(target_os = "macos", target_os = "linux")))]
pub use windows::NativeOpenFiles;

#[cfg(test)]
mod contract;

/// Whether a program can still write into a file.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Hold {
    /// No process that this one can see has the file open to write, or
    /// mapped so that a write reaches it. One that only reads does not
    /// count.
    Nobody,
    /// A process has it, with the name of its program when the system
    /// gives one.
    Program(Option<String>),
    /// This question got no answer, or there is no file at the path. A
    /// later one can get one.
    Unknown,
    /// No question gets an answer for this file: its volume is on another
    /// machine, or the system has no way to ask.
    CannotAsk,
}

pub trait OpenFiles: Send + Sync {
    /// One answer for each path, in the order of `files`. It asks for
    /// every process of the user, which costs about 0.1 s of CPU for one
    /// file and for a thousand, so it runs on a worker and takes all
    /// files at once.
    fn holds(&self, files: &[&Path]) -> Vec<Hold>;
}

/// The answer of a test for each path.
type Answer = Box<dyn Fn(&Path) -> Hold + Send + Sync>;

/// Programs that a test makes up. A file can have another name when the
/// question comes, so the test answers from the file that it finds.
pub struct InMemoryOpenFiles {
    answer: Answer,
}

impl InMemoryOpenFiles {
    pub fn answering(answer: impl Fn(&Path) -> Hold + Send + Sync + 'static) -> Self {
        Self {
            answer: Box::new(answer),
        }
    }

    /// No program has a file open.
    pub fn nobody() -> Self {
        Self::answering(|_| Hold::Nobody)
    }
}

impl std::fmt::Debug for InMemoryOpenFiles {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("InMemoryOpenFiles")
    }
}

impl OpenFiles for InMemoryOpenFiles {
    fn holds(&self, files: &[&Path]) -> Vec<Hold> {
        files
            .iter()
            .map(|path| {
                if path.symlink_metadata().is_ok_and(|file| file.is_file()) {
                    (self.answer)(path)
                } else {
                    Hold::Unknown
                }
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;
    use std::sync::{Arc, Mutex};

    #[test]
    fn the_in_memory_programs_satisfy_the_contract() {
        let folder = tempfile::TempDir::new().expect("temp dir");
        // The files are told apart by their content.
        let held: Arc<Mutex<BTreeSet<Vec<u8>>>> = Arc::default();
        let programs = InMemoryOpenFiles::answering({
            let held = held.clone();
            move |path| {
                let body = std::fs::read(path).expect("the file");
                match held.lock().expect("held").contains(&body) {
                    true => Hold::Program(Some("an editor".to_string())),
                    false => Hold::Nobody,
                }
            }
        });
        contract::run_contract(&programs, folder.path(), &|path| {
            let body = std::fs::read(path).expect("the file");
            held.lock().expect("held").insert(body.clone());
            let held = held.clone();
            Box::new(contract::LetGo(Some(Box::new(move || {
                held.lock().expect("held").remove(&body);
            }))))
        });
    }

    /// A program that another test starts has the open files of this process
    /// until it is that program. So a test that opens a file itself, and then asks
    /// who has it, runs where no other test does.
    #[cfg(unix)]
    fn passes_in_a_process_of_its_own(test: &str) {
        let output = std::process::Command::new(std::env::current_exe().expect("this binary"))
            .args([
                "--ignored",
                "--exact",
                &format!("open_files::tests::{test}"),
            ])
            .output()
            .expect("the test runs");
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(
            output.status.success() && stdout.contains("1 passed"),
            "{stdout}{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    #[cfg(unix)]
    #[test]
    fn the_native_answer_satisfies_the_contract() {
        passes_in_a_process_of_its_own("the_native_contract_alone");
    }

    #[cfg(unix)]
    #[test]
    #[ignore = "another test runs it, in a process of its own"]
    fn the_native_contract_alone() {
        let folder = tempfile::TempDir::new().expect("temp dir");
        contract::run_contract(&NativeOpenFiles, folder.path(), &|path| {
            Box::new(
                std::fs::File::options()
                    .append(true)
                    .open(path)
                    .expect("open to write"),
            )
        });
    }

    #[cfg(unix)]
    #[test]
    fn the_program_of_another_process_has_a_name() {
        use std::io::{BufRead as _, BufReader};
        use std::process::{Command, Stdio};
        let folder = tempfile::TempDir::new().expect("temp dir");
        let file = folder.path().join("notes.txt");
        std::fs::write(&file, b"notes").expect("a file");
        let mut shell = Command::new("/bin/sh")
            .args(["-c", "exec 3>>\"$1\"; echo open; read -r line", "sh"])
            .arg(&file)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .expect("a shell");
        let mut line = String::new();
        BufReader::new(shell.stdout.take().expect("its output"))
            .read_line(&mut line)
            .expect("it has the file open");
        assert_eq!(line, "open\n");

        let answers = NativeOpenFiles.holds(&[&file]);

        drop(shell.stdin.take());
        shell.wait().expect("the shell ends");
        assert!(
            matches!(&answers[..], [Hold::Program(Some(name))] if !name.is_empty()),
            "{answers:?}"
        );
        assert_eq!(NativeOpenFiles.holds(&[&file]), [Hold::Nobody]);
    }

    #[cfg(unix)]
    #[test]
    fn a_mapping_counts_when_a_write_reaches_the_file() {
        passes_in_a_process_of_its_own("a_mapping_alone");
    }

    /// A program can map a file and close it: a write still reaches it.
    #[cfg(unix)]
    #[test]
    #[ignore = "another test runs it, in a process of its own"]
    fn a_mapping_alone() {
        use contract::Mapping;
        let folder = tempfile::TempDir::new().expect("temp dir");
        let file = folder.path().join("data.bin");
        std::fs::write(&file, vec![0_u8; 65_536]).expect("a file");

        let shared = Mapping::of(&file, true);
        assert!(
            matches!(NativeOpenFiles.holds(&[&file])[..], [Hold::Program(_)]),
            "a shared mapping to write"
        );
        drop(shared);
        assert_eq!(NativeOpenFiles.holds(&[&file]), [Hold::Nobody]);

        // A write into this one stays in the memory of the program.
        let private = Mapping::of(&file, false);
        assert_eq!(NativeOpenFiles.holds(&[&file]), [Hold::Nobody]);
        drop(private);
    }

    /// The end of a mapping sets the change time of the file, also when
    /// the mapping is older than the last look at the file. The
    /// modification time says nothing of such a write.
    #[cfg(target_os = "macos")]
    #[test]
    fn a_write_through_a_mapping_that_ended_shows_in_the_change_time() {
        use contract::Mapping;
        let folder = tempfile::TempDir::new().expect("temp dir");
        let file = folder.path().join("data.bin");
        std::fs::write(&file, vec![0_u8; 65_536]).expect("a file");
        let mut mapping = Mapping::of(&file, true);
        let renamed = folder.path().join("renamed.bin");
        std::fs::rename(&file, &renamed).expect("another name");
        let before = std::fs::symlink_metadata(&renamed).expect("a look");

        mapping.write_a_byte();
        drop(mapping);

        let after = std::fs::symlink_metadata(&renamed).expect("a look");
        assert_eq!(std::fs::read(&renamed).expect("the file")[0], 1);
        assert_ne!(
            crate::fs_ops::change_time(&after),
            crate::fs_ops::change_time(&before)
        );
    }

    #[cfg(not(unix))]
    #[test]
    fn the_stub_cannot_ask() {
        let folder = tempfile::TempDir::new().expect("temp dir");
        let file = folder.path().join("notes.txt");
        std::fs::write(&file, b"notes").expect("a file");
        assert_eq!(NativeOpenFiles.holds(&[&file]), [Hold::CannotAsk]);
    }
}
