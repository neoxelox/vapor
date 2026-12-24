//! macOS `AppInstall`: the app in `/Applications`, the link in
//! `/usr/local/bin`, the record of the package, and the preferences.
//!
//! The app, the link, and the record belong to root. One helper gets the
//! administrator rights: it asks for the password, says that it is
//! ready, and waits for a word on its input. So the password comes
//! before the first change, and one time. A helper whose input ends, or
//! that reads another word, removes nothing. That is also what happens
//! when this process dies.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::Shutdown;
use std::os::fd::AsRawFd;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command as Program, Stdio};
use std::time::{Duration, Instant};

use vapor_shared::constants::install as names;
use vapor_shared::constants::uninstall as words;

use super::{
    AppInstall, AppInstallError, AppProcess, AskAt, AuthorizedRemoval, Command, Look, current_uid,
};

/// What the helper says when it has the rights and changed nothing yet,
/// what lets it remove, and what it says when everything is removed.
const READY: &str = "ready";
const GO: &str = "go";
const DONE: &str = "done";

/// The helper starts with no variable of this process. `-p` must stay:
/// the dialog gives the effective uid 0 and keeps the real uid of the
/// user, and a shell that starts so without `-p` gives the 0 up. It is
/// `bash` by name: `/bin/sh` can be another shell on a Mac whose owner
/// chose one, and `dash` refuses `-p`.
pub(super) const HELPER: [&str; 5] = ["/usr/bin/env", "-i", "/bin/bash", "-p", "-c"];

/// Leaves the folder of the caller, which a removal as root must not
/// depend on. Then it ends a helper that has no rights before it says
/// that it is ready: the guard for a shell that did not keep them.
const IS_ROOT: &str = "cd / && [ \"$(/usr/bin/id -u)\" = 0 ] || exit 1";

/// How many lines of the helper a message holds. `rm` writes one for
/// each file that it cannot remove.
const REASON_LINES: usize = 4;

/// How long the app gets to end after SIGTERM, and after SIGKILL.
const END_WAIT: Duration = Duration::from_secs(10);
const KILL_WAIT: Duration = Duration::from_secs(5);
const END_POLL: Duration = Duration::from_millis(100);

/// How long the mode of the app that removes its login item gets.
const LOGIN_ITEM_WAIT: Duration = Duration::from_secs(30);

/// How long a helper gets to end after its input ends. One that is a
/// process of this one is then killed.
const HELPER_END_WAIT: Duration = Duration::from_secs(5);

#[derive(Debug)]
pub struct NativeAppInstall {
    home: PathBuf,
}

impl NativeAppInstall {
    /// Refuses with [`AppInstallError::NotReached`] when `HOME` is not
    /// the home of the account: the app and the preferences are the ones
    /// of the account, whatever a command with another `HOME` means.
    pub fn for_current_user() -> Result<Self, AppInstallError> {
        let home = crate::service::account_home::reached_home(
            std::env::var_os("HOME").as_deref(),
            crate::service::account_home::account_home(),
            "the app of this account belongs to",
        )
        .map_err(|error| AppInstallError::NotReached(error.to_string()))?;
        Ok(Self { home })
    }

    fn preferences_file(&self) -> PathBuf {
        self.home
            .join("Library/Preferences")
            .join(format!("{}.plist", names::MACOS_BUNDLE_ID))
    }

    fn has_preferences(&self) -> Result<bool, AppInstallError> {
        Ok(self.preferences_file().exists()
            || succeeds("/usr/bin/defaults", &["read", names::MACOS_BUNDLE_ID])?)
    }
}

impl AppInstall for NativeAppInstall {
    fn look(&self) -> Result<Look, AppInstallError> {
        let processes = processes()?;
        Ok(Look {
            app: is_there(Path::new(names::MACOS_APP_PATH)),
            command: command_at(Path::new(names::MACOS_COMMAND_PATH)),
            package_record: succeeds(
                "/usr/sbin/pkgutil",
                &["--pkg-info", names::MACOS_PACKAGE_ID],
            )?,
            preferences: self.has_preferences()?,
            app_process: app_process(&processes, current_uid(), std::process::id()),
            runs_for_another_account: runs_for_another_account(&processes, current_uid()),
            other_accounts: other_accounts(Path::new("/Users"), &self.home),
        })
    }

    fn end_app(&self) -> Result<(), AppInstallError> {
        let running = || -> Result<Vec<u32>, AppInstallError> {
            let processes = processes()?;
            Ok(apps_to_end(&processes, current_uid(), std::process::id()))
        };
        for (signal, wait) in [("-TERM", END_WAIT), ("-KILL", KILL_WAIT)] {
            let pids = running()?;
            if pids.is_empty() {
                return Ok(());
            }
            // A process that ended since the look is no failure: the
            // look below decides.
            let mut kill = Program::new("/bin/kill");
            kill.arg(signal).args(pids.iter().map(u32::to_string));
            output_of(&mut kill)?;
            let deadline = Instant::now() + wait;
            while Instant::now() < deadline {
                if running()?.is_empty() {
                    return Ok(());
                }
                std::thread::sleep(END_POLL);
            }
        }
        Err(AppInstallError::Failed(
            "the Vapor app runs and does not end".to_string(),
        ))
    }

    fn remove_login_item(&self) -> Result<bool, AppInstallError> {
        let mut app = Program::new(names::MACOS_APP_EXECUTABLE);
        app.arg(names::MACOS_REMOVE_LOGIN_ITEM_FLAG)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let child = app.spawn().map_err(|error| {
            AppInstallError::Failed(format!(
                "cannot start the app to remove its login item: {error}"
            ))
        })?;
        let output = output_within(child, LOGIN_ITEM_WAIT).map_err(|reason| {
            AppInstallError::Failed(format!("the app did not remove its login item: {reason}"))
        })?;
        let said = text_of(&output.stdout);
        match (output.status.success(), said.as_str()) {
            (true, words::STATE_REMOVED) => Ok(true),
            (true, words::STATE_ABSENT) => Ok(false),
            _ => Err(AppInstallError::Failed(format!(
                "the app did not remove its login item: it ended with {} and said \"{said}\" {}",
                output.status,
                text_of(&output.stderr)
            ))),
        }
    }

    fn remove_preferences(&self) -> Result<(), AppInstallError> {
        // The service that keeps the preferences holds a copy in memory,
        // so they go through it first. It then leaves an empty file.
        let deleted =
            output_of(Program::new("/usr/bin/defaults").args(["delete", names::MACOS_BUNDLE_ID]))?;
        let file = self.preferences_file();
        match std::fs::remove_file(&file) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => {
                return Err(AppInstallError::Failed(format!(
                    "cannot remove {}: {error}",
                    file.display()
                )));
            }
        }
        if self.has_preferences()? {
            return Err(AppInstallError::Failed(format!(
                "the preferences of the app stay: {}",
                text_of(&deleted.stderr)
            )));
        }
        Ok(())
    }

    fn authorize(&self, ask: AskAt) -> Result<Box<dyn AuthorizedRemoval>, AppInstallError> {
        let helper = match ask {
            AskAt::Terminal => Helper::of_sudo()?,
            AskAt::Dialog => super::macos_dialog::helper(&helper_text())?,
        };
        Ok(Box::new(helper))
    }
}

/// What the helper removes, and the program that keeps the records.
struct Places<'a> {
    pkgutil: &'a str,
    record: &'a str,
    link: &'a str,
    app: &'a str,
}

/// The text that the helper runs as root. Every path and name in it is
/// a constant of Vapor, and nothing of a user or of a file gets into it.
fn helper_text() -> String {
    format!(
        "{IS_ROOT}\n{}\n{}",
        waits_for_the_word(),
        removal(&Places {
            pkgutil: "/usr/sbin/pkgutil",
            record: names::MACOS_PACKAGE_ID,
            link: names::MACOS_COMMAND_PATH,
            app: names::MACOS_APP_PATH,
        })
    )
}

/// Removes the record, the link, and the app. A part that cannot be
/// removed keeps none of the others, and the helper then says what the
/// programs said in place of its last word. It looks at the link itself,
/// right before it removes it: the look of the caller was earlier, and
/// not as root. It looks at the record again, because `pkgutil` ends
/// with 0 also when it could not remove one. The path of the app has no
/// slash at its end, so `rm` removes a link at that path and never what
/// it leads to.
fn removal(places: &Places<'_>) -> String {
    format!(
        "exec 2>&1
pkgutil='{pkgutil}'
record='{record}'
link='{link}'
app='{app}'
end={DONE}
if \"$pkgutil\" --pkg-info \"$record\" >/dev/null 2>&1; then
  \"$pkgutil\" --forget \"$record\" >/dev/null
  \"$pkgutil\" --pkg-info \"$record\" >/dev/null 2>&1 && end=
fi
if [ -L \"$link\" ]; then
  case \"$(/usr/bin/readlink \"$link\")\" in
    */{cli}) /bin/rm -f \"$link\" || end= ;;
  esac
fi
/bin/rm -rf \"$app\" || end=
echo \"$end\"",
        pkgutil = places.pkgutil,
        record = places.record,
        link = places.link,
        app = places.app,
        cli = names::MACOS_CLI_IN_AN_APP,
    )
}

/// The start of the helper: it says that it has the rights, and goes on
/// for one word only.
fn waits_for_the_word() -> String {
    format!("echo {READY}\nIFS= read -r word || exit 0\n[ \"$word\" = {GO} ] || exit 0")
}

/// The helper, on the other end of a socket.
pub(super) struct Helper {
    stream: BufReader<UnixStream>,
    /// `sudo`, when the helper is a process of this one. Nothing reads
    /// it: it is here for its drop. Fields drop in their order, so the
    /// stream is closed before the wait for the helper.
    _child: Option<Ending>,
}

/// A helper process of this one. Its drop waits a bounded time for it
/// to end, and then kills it.
struct Ending {
    child: Child,
    wait: Duration,
}

impl Helper {
    /// The helper under `sudo`, which asks on the terminal of this
    /// process and never reads the password from the socket.
    fn of_sudo() -> Result<Self, AppInstallError> {
        Self::of_program(
            Program::new("/usr/bin/sudo")
                .args(HELPER)
                .arg(helper_text()),
        )
    }

    fn of_program(program: &mut Program) -> Result<Self, AppInstallError> {
        let (ours, theirs) = UnixStream::pair().map_err(failed)?;
        // Before the start: a helper can end at once, and macOS refuses
        // the option on a socket whose other end is gone.
        no_signal_from(&ours).map_err(failed)?;
        let child = program
            .stdin(Stdio::from(std::os::fd::OwnedFd::from(
                theirs.try_clone().map_err(failed)?,
            )))
            .stdout(Stdio::from(std::os::fd::OwnedFd::from(theirs)))
            .spawn()
            .map_err(failed)?;
        // The builder holds the other end too, and a helper that ends
        // must end the reads here.
        program.stdin(Stdio::null()).stdout(Stdio::null());
        Self::started(ours, Some(child))
    }

    /// A helper that runs already, on the other end of `stream`. One
    /// that is gone can have said that it is ready, so what it said does
    /// not count, and it never gets the word.
    pub(super) fn that_runs(stream: UnixStream) -> Result<Self, AppInstallError> {
        no_signal_from(&stream).map_err(|error| match error.raw_os_error() {
            // What macOS says when the other end is gone.
            Some(libc::EINVAL) => AppInstallError::Failed(
                "the helper with administrator rights ended before the removal started".to_string(),
            ),
            _ => failed(error),
        })?;
        Self::started(stream, None)
    }

    /// Waits until the helper says that it has the rights. A write to
    /// `stream` gives no signal already.
    fn started(stream: UnixStream, child: Option<Child>) -> Result<Self, AppInstallError> {
        let mut helper = Self {
            stream: BufReader::new(stream),
            _child: child.map(|child| Ending {
                child,
                wait: HELPER_END_WAIT,
            }),
        };
        let mut line = String::new();
        helper.stream.read_line(&mut line).map_err(failed)?;
        if line.trim_end() == READY {
            return Ok(helper);
        }
        Err(AppInstallError::Refused(
            "the system gave no administrator rights".to_string(),
        ))
    }
}

impl AuthorizedRemoval for Helper {
    fn remove(mut self: Box<Self>) -> Result<(), AppInstallError> {
        self.stream
            .get_mut()
            .write_all(format!("{GO}\n").as_bytes())
            .map_err(failed)?;
        let mut said = String::new();
        self.stream.read_to_string(&mut said).map_err(failed)?;
        if said.lines().last() == Some(DONE) {
            return Ok(());
        }
        let lines: Vec<&str> = said.trim().lines().collect();
        Err(AppInstallError::Failed(match lines.len() {
            0 => "the removal with administrator rights stopped before its end".to_string(),
            all => {
                let mut reason = lines[..all.min(REASON_LINES)].join("; ");
                if all > REASON_LINES {
                    reason.push_str(&format!("; and {} more lines", all - REASON_LINES));
                }
                reason
            }
        }))
    }
}

impl Drop for Helper {
    fn drop(&mut self) {
        // The end of its input ends a helper that still waits. A
        // shutdown ends it also when another process holds a copy of
        // this end. macOS loses one now and then that comes just after
        // a line of the helper; the close of the stream, when the
        // fields drop, ends the input then.
        let _ = self.stream.get_ref().shutdown(Shutdown::Both);
    }
}

impl Drop for Ending {
    fn drop(&mut self) {
        if let Ok(false) = ended_within(&mut self.child, self.wait) {
            // The kill of `sudo`, which runs as root, can fail. The
            // helper stays then, and with its input closed for good it
            // never gets the word to remove.
            if self.child.kill().is_ok() {
                let _ = ended_within(&mut self.child, KILL_WAIT);
            }
        }
    }
}

/// Makes a write to a helper that is gone an error. `vapor` dies on
/// SIGPIPE, as a program in a pipeline does, and here it would die in
/// the middle of a removal with no word about it.
fn no_signal_from(stream: &UnixStream) -> std::io::Result<()> {
    let on: libc::c_int = 1;
    // SAFETY: the descriptor is the one of `stream`, which is open for
    // the whole call, and the value is a `c_int` with its own size.
    #[allow(unsafe_code)]
    let status = unsafe {
        libc::setsockopt(
            stream.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_NOSIGPIPE,
            (&raw const on).cast(),
            size_of::<libc::c_int>() as libc::socklen_t,
        )
    };
    if status == 0 {
        Ok(())
    } else {
        Err(std::io::Error::last_os_error())
    }
}

// -- The look ---------------------------------------------------------

fn is_there(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok()
}

/// What is at the path of the command. The link of the installer leads
/// to the CLI inside `Vapor.app`, wherever that app is.
fn command_at(path: &Path) -> Command {
    match std::fs::read_link(path) {
        Ok(target) if target.ends_with(names::MACOS_CLI_IN_AN_APP) => Command::OfTheApp,
        Ok(_) => Command::OfAnotherProgram,
        Err(_) if is_there(path) => Command::OfAnotherProgram,
        Err(_) => Command::Absent,
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct Process {
    pid: u32,
    parent: u32,
    uid: u32,
    executable: String,
}

/// Every process of this Mac with the full path of its executable.
fn processes() -> Result<Vec<Process>, AppInstallError> {
    let listing =
        output_of(Program::new("/bin/ps").args(["-axww", "-o", "pid=,ppid=,uid=,comm="]))?;
    if !listing.status.success() {
        return Err(AppInstallError::Failed(format!(
            "cannot list the processes: {}",
            text_of(&listing.stderr)
        )));
    }
    Ok(parse_processes(&String::from_utf8_lossy(&listing.stdout)))
}

fn parse_processes(listing: &str) -> Vec<Process> {
    listing
        .lines()
        .filter_map(|line| {
            let mut rest = line.trim_start();
            let mut number = || {
                let (value, after) = rest.split_once(char::is_whitespace)?;
                rest = after.trim_start();
                value.parse().ok()
            };
            let (pid, parent, uid) = (number()?, number()?, number()?);
            Some(Process {
                pid,
                parent,
                uid,
                executable: rest.to_string(),
            })
        })
        .collect()
}

/// The processes of the installed app that run for the account `uid`.
fn apps(processes: &[Process], uid: u32) -> impl Iterator<Item = &Process> {
    processes.iter().filter(move |process| {
        process.uid == uid && process.executable == names::MACOS_APP_EXECUTABLE
    })
}

/// Whether the process `ancestor` started `pid`, or started a process
/// that did.
fn started(processes: &[Process], ancestor: u32, pid: u32) -> bool {
    let mut at = pid;
    // Each step goes to another process, so the count ends a circle
    // that a number used again could make.
    for _ in 0..processes.len() {
        let Some(process) = processes.iter().find(|process| process.pid == at) else {
            return false;
        };
        if process.parent == ancestor {
            return true;
        }
        at = process.parent;
    }
    false
}

fn app_process(processes: &[Process], uid: u32, this: u32) -> AppProcess {
    let mut found = AppProcess::None;
    for app in apps(processes, uid) {
        if started(processes, app.pid, this) {
            return AppProcess::StartedThis;
        }
        found = AppProcess::Runs;
    }
    found
}

fn apps_to_end(processes: &[Process], uid: u32, this: u32) -> Vec<u32> {
    apps(processes, uid)
        .filter(|app| !started(processes, app.pid, this))
        .map(|app| app.pid)
        .collect()
}

fn runs_for_another_account(processes: &[Process], uid: u32) -> bool {
    processes.iter().any(|process| {
        process.uid != uid && Path::new(&process.executable).starts_with(names::MACOS_APP_PATH)
    })
}

/// Whether `users`, the folder of the home folders, holds one that is
/// not `home`.
fn other_accounts(users: &Path, home: &Path) -> bool {
    std::fs::read_dir(users)
        .into_iter()
        .flatten()
        .flatten()
        .any(|entry| {
            let name = entry.file_name();
            let name = name.to_string_lossy();
            !name.starts_with('.')
                && name != "Shared"
                && name != "Guest"
                && entry.file_type().is_ok_and(|kind| kind.is_dir())
                && !vapor_shared::runtime_paths::same_directory(&entry.path(), home)
        })
}

// -- Programs ---------------------------------------------------------

fn output_of(program: &mut Program) -> Result<std::process::Output, AppInstallError> {
    program.stdin(Stdio::null()).output().map_err(|error| {
        AppInstallError::Failed(format!(
            "cannot run {}: {error}",
            program.get_program().to_string_lossy()
        ))
    })
}

/// The output of `child`, which gets `limit` to end. One that does not
/// end in time is killed.
fn output_within(mut child: Child, limit: Duration) -> Result<std::process::Output, String> {
    match ended_within(&mut child, limit) {
        Ok(true) => child.wait_with_output().map_err(|error| error.to_string()),
        ended => {
            // A kill of a child that ended since the look fails, and
            // the wait below collects it either way.
            let _ = child.kill();
            let _ = child.wait();
            Err(match ended {
                Err(error) => error.to_string(),
                _ => format!("it did not end in {} seconds", limit.as_secs()),
            })
        }
    }
}

/// Whether `child` ends within `limit`.
fn ended_within(child: &mut Child, limit: Duration) -> std::io::Result<bool> {
    let deadline = Instant::now() + limit;
    loop {
        if child.try_wait()?.is_some() {
            return Ok(true);
        }
        if Instant::now() >= deadline {
            return Ok(false);
        }
        std::thread::sleep(END_POLL);
    }
}

fn succeeds(program: &str, arguments: &[&str]) -> Result<bool, AppInstallError> {
    Ok(output_of(Program::new(program).args(arguments))?
        .status
        .success())
}

fn text_of(output: &[u8]) -> String {
    String::from_utf8_lossy(output).trim().to_string()
}

fn failed(error: std::io::Error) -> AppInstallError {
    AppInstallError::Failed(format!(
        "the helper with administrator rights did not work: {error}"
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    const APP: &str = names::MACOS_APP_EXECUTABLE;

    fn listed(lines: &str) -> Vec<Process> {
        parse_processes(lines)
    }

    #[test]
    fn the_app_of_this_account_is_found_and_never_the_one_that_started_this_process() {
        let daemon = "/Applications/Vapor.app/Contents/MacOS/vapord";
        let processes = listed(&format!(
            "    1     0     0 /sbin/launchd\n  \
             700     1   501 {APP}\n  \
             701     1   501 {daemon}\n  \
             810   700   501 /Applications/Vapor.app/Contents/Helpers/vapor\n  \
             900     1   501 /Applications/My Apps/Vapor.app/Contents/MacOS/Vapor\n\
             a line that is no process\n"
        ));
        assert_eq!(processes.len(), 5);
        // A CLI from a terminal, and the CLI that the app started.
        assert_eq!(app_process(&processes, 501, 4000), AppProcess::Runs);
        assert_eq!(apps_to_end(&processes, 501, 4000), vec![700]);
        assert_eq!(app_process(&processes, 501, 810), AppProcess::StartedThis);
        assert_eq!(apps_to_end(&processes, 501, 810), Vec::<u32>::new());
        // Another account sees an app that is not its own.
        assert_eq!(app_process(&processes, 502, 4000), AppProcess::None);
        assert!(runs_for_another_account(&processes, 502));
        assert!(!runs_for_another_account(&processes, 501));
    }

    #[test]
    fn the_command_is_of_the_app_only_when_it_leads_into_one() {
        let temp = tempfile::TempDir::new().expect("temp");
        let at = |name: &str| temp.path().join(name);
        assert_eq!(command_at(&at("absent")), Command::Absent);
        std::fs::write(at("file"), b"#!/bin/sh\n").expect("file");
        assert_eq!(command_at(&at("file")), Command::OfAnotherProgram);
        for (name, target, expected) in [
            (
                "installed",
                names::MACOS_INSTALLED_CLI_PATH,
                Command::OfTheApp,
            ),
            (
                "moved",
                "/Volumes/Apps/Vapor.app/Contents/Helpers/vapor",
                Command::OfTheApp,
            ),
            ("other", "/opt/tools/vapor", Command::OfAnotherProgram),
            (
                "alike",
                "/Applications/NotVapor.app/Contents/Helpers/vapor",
                Command::OfAnotherProgram,
            ),
        ] {
            // The target of none of them is read, so none has to exist.
            std::os::unix::fs::symlink(target, at(name)).expect("link");
            assert_eq!(command_at(&at(name)), expected, "{target}");
        }
    }

    #[test]
    fn a_home_folder_next_to_this_one_is_another_account() {
        let temp = tempfile::TempDir::new().expect("temp");
        let users = temp.path();
        for name in ["sam", "Shared", "Guest", ".localized"] {
            std::fs::create_dir(users.join(name)).expect("folder");
        }
        assert!(!other_accounts(users, &users.join("sam")));
        std::fs::create_dir(users.join("kim")).expect("folder");
        assert!(other_accounts(users, &users.join("sam")));
        assert!(!other_accounts(&users.join("absent"), &users.join("sam")));
    }

    /// The start of the helper, with no rights and with a harmless
    /// command in the place of the removal. The removal itself runs in
    /// a virtual machine only.
    fn harmless_helper(after_the_word: &str) -> Helper {
        let text = format!("{}\n{after_the_word}", waits_for_the_word());
        Helper::of_program(Program::new(HELPER[0]).args(&HELPER[1..]).arg(text))
            .expect("the helper is ready")
    }

    #[test]
    fn the_helper_goes_on_for_its_word_only() {
        let temp = tempfile::TempDir::new().expect("temp");
        let acted = temp.path().join("acted");
        let act = format!("/usr/bin/touch '{}'\necho {DONE}", acted.display());

        drop(harmless_helper(&act));
        assert!(!acted.exists(), "the end of the input lets it remove");

        let mut helper = harmless_helper(&act);
        helper
            .stream
            .get_mut()
            .write_all(b"gone\n")
            .expect("another word");
        let mut said = String::new();
        helper.stream.read_to_string(&mut said).expect("its end");
        assert_eq!(said, "");
        assert!(!acted.exists(), "another word lets it remove");

        Box::new(harmless_helper(&act)).remove().expect("removed");
        assert!(acted.exists());

        let stopped = Box::new(harmless_helper("exit 1")).remove();
        assert!(matches!(stopped, Err(AppInstallError::Failed(_))));
        let said = Box::new(harmless_helper("exec 2>&1\necho no room >&2\necho")).remove();
        assert_eq!(said, Err(AppInstallError::Failed("no room".to_string())));
        let said = Box::new(harmless_helper("printf '%s\\n' a b c d e f")).remove();
        assert_eq!(
            said,
            Err(AppInstallError::Failed(
                "a; b; c; d; and 2 more lines".to_string()
            ))
        );
    }

    /// A helper that stays after its input ends must not hold the drop
    /// for ever: it gets its time, and is then killed.
    #[test]
    fn a_helper_that_stays_after_its_input_ends_is_killed() {
        let text = format!("echo {READY}\nexec /bin/sleep 60");
        let mut helper = Helper::of_program(Program::new(HELPER[0]).args(&HELPER[1..]).arg(text))
            .expect("the helper is ready");
        let ending = helper._child.as_mut().expect("a process of this one");
        ending.wait = Duration::from_millis(100);
        let pid = ending.child.id().to_string();
        let (dropped, done) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            drop(helper);
            let _ = dropped.send(());
        });
        assert!(
            done.recv_timeout(Duration::from_secs(20)).is_ok(),
            "the drop waits for a helper that does not end"
        );
        assert!(
            !succeeds("/bin/ps", &["-p", &pid]).expect("ps runs"),
            "the helper is gone"
        );
    }

    /// The app mode that removes the login item gets its time, and no
    /// more.
    #[test]
    fn a_child_gets_its_time_and_is_then_killed() {
        let spawn = |program: &str, argument: &str| {
            Program::new(program)
                .arg(argument)
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .expect("the child starts")
        };
        let said = output_within(spawn("/bin/echo", "removed"), Duration::from_secs(10))
            .expect("echo ends in time");
        assert_eq!(text_of(&said.stdout), "removed");

        let child = spawn("/bin/sleep", "60");
        let pid = child.id().to_string();
        let started = Instant::now();
        let error = output_within(child, Duration::from_millis(100))
            .expect_err("sleep 60 does not end in time");
        assert!(error.contains("did not end"), "{error}");
        assert!(
            started.elapsed() < Duration::from_secs(10),
            "it waited past its time"
        );
        assert!(
            !succeeds("/bin/ps", &["-p", &pid]).expect("ps runs"),
            "the child still runs"
        );
    }

    #[test]
    fn a_helper_that_never_gets_the_rights_is_a_refusal() {
        let refused = Helper::of_program(&mut Program::new("/usr/bin/false"));
        assert!(matches!(refused, Err(AppInstallError::Refused(_))));
    }

    /// `sudo` can end before this process looks at its socket.
    #[test]
    fn a_helper_that_ended_with_no_word_is_a_refusal() {
        let (ours, theirs) = UnixStream::pair().expect("a pair");
        drop(theirs);
        let refused = Helper::started(ours, None).map(|_| ());
        assert!(
            matches!(refused, Err(AppInstallError::Refused(_))),
            "{refused:?}"
        );
    }

    /// The dialog gives a helper that runs already. The word to one that
    /// is gone would end `vapor` with SIGPIPE.
    #[test]
    fn a_running_helper_that_is_gone_after_it_was_ready_is_a_failure() {
        let (ours, mut theirs) = UnixStream::pair().expect("a pair");
        theirs
            .write_all(format!("{READY}\n").as_bytes())
            .expect("it says that it is ready");
        drop(theirs);
        let gone = Helper::that_runs(ours).map(|_| ());
        let Err(AppInstallError::Failed(reason)) = gone else {
            panic!("{gone:?}");
        };
        assert!(reason.contains("ended before the removal"), "{reason}");
    }

    /// `vapor` dies on SIGPIPE, and a test binary ignores it, so the
    /// child below sets it as `vapor` does.
    #[test]
    fn a_helper_that_is_gone_at_the_word_is_a_failure_and_no_signal() {
        let child = "the_child_gives_the_word_to_a_helper_that_is_gone";
        let module = module_path!().split_once("::").expect("a crate").1;
        let output = Program::new(std::env::current_exe().expect("this test binary"))
            .args(["--ignored", "--exact", &format!("{module}::{child}")])
            .output()
            .expect("the child runs");
        let said = String::from_utf8_lossy(&output.stdout);
        assert!(
            output.status.success() && said.contains("1 passed"),
            "{}: {said}",
            output.status
        );
    }

    #[test]
    #[ignore = "a child of the test above"]
    fn the_child_gives_the_word_to_a_helper_that_is_gone() {
        // SAFETY: this process runs this one test, and the default of a
        // signal needs no handler.
        #[allow(unsafe_code)]
        unsafe {
            libc::signal(libc::SIGPIPE, libc::SIG_DFL);
        }
        let mut helper =
            Helper::of_program(Program::new("/bin/echo").arg(READY)).expect("it says that it is");
        let mut ending = helper._child.take().expect("its process");
        ending.child.wait().expect("its end");
        assert!(matches!(
            Box::new(helper).remove(),
            Err(AppInstallError::Failed(_))
        ));
    }

    /// A dialog that gave fewer rights than it said must stop the
    /// command before its first change.
    #[test]
    fn a_helper_with_no_rights_never_says_that_it_is_ready() {
        let text = format!("{IS_ROOT}\n{}", waits_for_the_word());
        let refused = Helper::of_program(Program::new(HELPER[0]).args(&HELPER[1..]).arg(text));
        assert!(matches!(refused, Err(AppInstallError::Refused(_))));
    }

    /// Nothing of a user can reach the text that runs as root, and it
    /// follows no link at the path of the app.
    #[test]
    fn the_text_that_runs_as_root_is_fixed_and_names_the_app_with_no_slash() {
        let text = helper_text();
        assert!(text.starts_with(&format!(
            "{IS_ROOT}\necho ready\nIFS= read -r word || exit 0\n"
        )));
        assert!(text.contains("\napp='/Applications/Vapor.app'\n"));
        assert!(text.contains("\nlink='/usr/local/bin/vapor'\n"));
        assert!(text.contains("\npkgutil='/usr/sbin/pkgutil'\n"));
        assert_eq!(text.matches("/bin/rm").count(), 2);
    }

    /// The removal itself, with no rights, on an install in a temporary
    /// folder and with a stand-in for the program of the records.
    #[test]
    fn a_part_that_cannot_be_removed_keeps_none_of_the_others() {
        let temp = tempfile::TempDir::new().expect("temp");
        let at = |name: &str| temp.path().join(name).display().to_string();
        let (pkgutil, link, app) = (at("pkgutil"), at("vapor"), at("Vapor.app"));
        let stand_in = |forgets: bool| {
            let forget = if forgets {
                format!("/bin/rm '{}'", at("record"))
            } else {
                "echo 'Permission denied' >&2".to_string()
            };
            // It ends with 0 in each case, as the real one does.
            let script = format!(
                "#!/bin/sh\ncase $1 in\n  --pkg-info) [ -e '{}' ] ;;\n  --forget) {forget}; \
                 echo forgot ;;\nesac\n",
                at("record")
            );
            std::fs::write(&pkgutil, script).expect("stand-in");
            std::fs::set_permissions(
                &pkgutil,
                std::os::unix::fs::PermissionsExt::from_mode(0o700),
            )
            .expect("mode");
        };
        let install = |target: &str| {
            std::fs::write(at("record"), b"").expect("record");
            let _ = std::fs::remove_file(&link);
            std::os::unix::fs::symlink(target, &link).expect("link");
            std::fs::create_dir_all(Path::new(&app).join("Contents/Helpers")).expect("app");
            std::fs::write(Path::new(&app).join("Contents/Helpers/vapor"), b"").expect("cli");
        };
        let remove = || {
            Box::new(harmless_helper(&removal(&Places {
                pkgutil: &pkgutil,
                record: "sh.arn.vapor.test",
                link: &link,
                app: &app,
            })))
            .remove()
        };
        let there =
            || [at("record"), link.clone(), app.clone()].map(|path| is_there(Path::new(&path)));

        stand_in(true);
        install(names::MACOS_INSTALLED_CLI_PATH);
        assert_eq!(remove(), Ok(()));
        assert_eq!(there(), [false, false, false]);
        assert_eq!(remove(), Ok(()), "with nothing there");

        stand_in(false);
        install(names::MACOS_INSTALLED_CLI_PATH);
        assert_eq!(
            remove(),
            Err(AppInstallError::Failed("Permission denied".to_string()))
        );
        assert_eq!(there(), [true, false, false]);

        stand_in(true);
        install("/opt/tools/vapor");
        assert_eq!(remove(), Ok(()));
        assert_eq!(there(), [false, true, false]);
    }
}
