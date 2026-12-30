//! macOS `ServiceInstaller` implementation.
//!
//! Drives `launchctl` through `std::process::Command` per the policy in
//! `docs/operations/macos/launchagent-policy.md`. The plist is written
//! from a fixed XML template (the schema is fixed, so a hand-rolled
//! writer keeps the dependency set small).
//!
//! Consumed by `core/lifecycle::DaemonLifecycleManager`; the macOS app
//! reaches it through the bundled `vapor` CLI, so this is the single
//! writer of the LaunchAgent definition.

use std::fs;
use std::io::Write;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::process::Command;

use vapor_shared::constants;

use super::{ServiceDescriptor, ServiceInstallError, ServiceInstaller, ServiceStatus};

/// macOS-native `ServiceInstaller` driving `launchctl` against a
/// LaunchAgent plist. The plist policy is fixed per
/// `docs/operations/macos/launchagent-policy.md`: the daemon's job is
/// never kept alive by launchd (the crash-loop guard owns restarts),
/// and only the headless supervisor's job is.
#[derive(Debug)]
pub struct NativeServiceInstaller {
    descriptor: ServiceDescriptor,
    plist_path: PathBuf,
    user_id: u32,
}

impl NativeServiceInstaller {
    /// Construct an installer using the per-user LaunchAgent path
    /// `~/Library/LaunchAgents/<label>.plist`. Refuses with
    /// [`ServiceInstallError::NotReached`] when `HOME` is not the home of
    /// the account: launchd loads login jobs only from there, and acts
    /// on the label of the real job whatever plist a command wrote.
    pub fn for_current_user(descriptor: ServiceDescriptor) -> Result<Self, ServiceInstallError> {
        let home = super::account_home::reached_home(
            std::env::var_os("HOME").as_deref(),
            super::account_home::account_home(),
            "launchd reads login jobs only under",
        )?;
        let plist_path = home
            .join("Library/LaunchAgents")
            .join(format!("{}.plist", descriptor.label));
        let user_id = current_uid();
        Ok(Self {
            descriptor,
            plist_path,
            user_id,
        })
    }

    pub fn with_paths(descriptor: ServiceDescriptor, plist_path: PathBuf, user_id: u32) -> Self {
        Self {
            descriptor,
            plist_path,
            user_id,
        }
    }

    pub fn descriptor(&self) -> &ServiceDescriptor {
        &self.descriptor
    }

    /// The command that removes the job by hand, for a job that launchd
    /// holds with no definition on disk.
    pub fn manual_removal(&self) -> String {
        format!("launchctl bootout {}", self.service_target())
    }

    pub fn plist_path(&self) -> &Path {
        &self.plist_path
    }

    fn domain_target(&self) -> String {
        format!("gui/{}", self.user_id)
    }

    fn service_target(&self) -> String {
        format!("{}/{}", self.domain_target(), self.descriptor.label)
    }

    fn validate_executable(&self) -> Result<(), ServiceInstallError> {
        let path = &self.descriptor.executable_path;
        let metadata =
            fs::metadata(path).map_err(|error| ServiceInstallError::InvalidExecutable {
                path: path.clone(),
                reason: error.to_string(),
            })?;
        if !metadata.is_file() {
            return Err(ServiceInstallError::InvalidExecutable {
                path: path.clone(),
                reason: "not a regular file".to_string(),
            });
        }
        if metadata.mode() & 0o111 == 0 {
            return Err(ServiceInstallError::InvalidExecutable {
                path: path.clone(),
                reason: "not executable".to_string(),
            });
        }
        Ok(())
    }

    /// The LaunchAgent definition as XML.
    fn render_plist(&self) -> String {
        let mut buffer = String::new();
        buffer.push_str("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n");
        buffer.push_str(
            "<!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n",
        );
        buffer.push_str("<plist version=\"1.0\">\n<dict>\n");

        push_string_entry(&mut buffer, "Label", &self.descriptor.label);

        buffer.push_str("  <key>ProgramArguments</key>\n  <array>\n");
        push_string_array_item(
            &mut buffer,
            &self.descriptor.executable_path.display().to_string(),
        );
        for argument in &self.descriptor.arguments {
            push_string_array_item(&mut buffer, argument);
        }
        buffer.push_str("  </array>\n");

        push_bool_entry(&mut buffer, "RunAtLoad", true);
        push_bool_entry(&mut buffer, "KeepAlive", self.descriptor.keep_alive);
        push_string_entry(&mut buffer, "ProcessType", "Background");
        // Login Items in System Settings lists the job under the app
        // that this names, not under the developer.
        push_string_entry(
            &mut buffer,
            "AssociatedBundleIdentifiers",
            vapor_shared::constants::install::MACOS_BUNDLE_ID,
        );

        if !self.descriptor.environment.is_empty() {
            buffer.push_str("  <key>EnvironmentVariables</key>\n  <dict>\n");
            for (key, value) in &self.descriptor.environment {
                buffer.push_str("    <key>");
                buffer.push_str(&xml_escape(key));
                buffer.push_str("</key>\n    <string>");
                buffer.push_str(&xml_escape(value));
                buffer.push_str("</string>\n");
            }
            buffer.push_str("  </dict>\n");
        }

        if let Some(stdout_path) = &self.descriptor.stdout_path {
            push_string_entry(
                &mut buffer,
                "StandardOutPath",
                &stdout_path.display().to_string(),
            );
        }
        if let Some(stderr_path) = &self.descriptor.stderr_path {
            push_string_entry(
                &mut buffer,
                "StandardErrorPath",
                &stderr_path.display().to_string(),
            );
        }

        buffer.push_str("</dict>\n</plist>\n");
        buffer
    }

    fn write_plist(&self, contents: &str) -> Result<(), ServiceInstallError> {
        if let Some(parent) = self.plist_path.parent() {
            fs::create_dir_all(parent)
                .map_err(|error| ServiceInstallError::Backend(Box::new(error)))?;
        }
        let mut file = fs::File::create(&self.plist_path)
            .map_err(|error| ServiceInstallError::Backend(Box::new(error)))?;
        file.write_all(contents.as_bytes())
            .map_err(|error| ServiceInstallError::Backend(Box::new(error)))?;
        Ok(())
    }

    /// Whether launchd knows the job. A plist on disk is not enough: a
    /// job that was booted out, or whose bootstrap failed, has its file
    /// and is not loaded.
    fn is_loaded(&self) -> bool {
        Command::new("/bin/launchctl")
            .args(["print", &self.service_target()])
            .output()
            .is_ok_and(|output| output.status.success())
    }

    /// Whether launchd names a process for the job, or `None` when it does not say.
    fn job_has_a_process(&self) -> Option<bool> {
        let label = &self.descriptor.label;
        let output = Command::new("/bin/launchctl")
            .args(["list", label])
            .output()
            .ok()?;
        (output.status.success())
            .then(|| names_a_process(&String::from_utf8_lossy(&output.stdout), label))
            .flatten()
    }

    /// Loads the job from its file. The caller saw that launchd does not have
    /// the job. The supervisor and a command can load it at one moment, and
    /// launchd refuses the second one. The job that is there then is of this
    /// file too, because the file was there before either of them.
    fn load(&self) -> Result<(), ServiceInstallError> {
        let loaded = self.run_launchctl(&[
            "bootstrap",
            &self.domain_target(),
            &self.plist_path.display().to_string(),
        ]);
        if loaded.is_err() && self.is_loaded() {
            return Ok(());
        }
        loaded
    }

    /// Whether launchd let the job go within `wait`.
    fn is_gone_within(&self, wait: std::time::Duration) -> bool {
        let deadline = std::time::Instant::now() + wait;
        while self.is_loaded() {
            if std::time::Instant::now() >= deadline {
                return false;
            }
            std::thread::sleep(STOP_POLL);
        }
        true
    }

    /// Runs launchctl with captured stdio. Capturing matters twice
    /// over: best-effort invocations (bootout of a not-loaded service,
    /// kill of an already-stopped one) must not leak launchctl noise
    /// like `Could not find service …` onto the caller's terminal, and
    /// failed required invocations should carry launchctl's stderr in
    /// the returned error instead of only an exit code.
    fn run_launchctl(&self, args: &[&str]) -> Result<(), ServiceInstallError> {
        let output = Command::new("/bin/launchctl")
            .args(args)
            .output()
            .map_err(|error| ServiceInstallError::Backend(Box::new(error)))?;
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            let stderr = stderr.trim();
            let detail = if stderr.is_empty() {
                format!("launchctl {args:?} exited with {}", output.status)
            } else {
                format!("launchctl {args:?} exited with {}: {stderr}", output.status)
            };
            return Err(ServiceInstallError::Backend(Box::new(
                std::io::Error::other(detail),
            )));
        }
        Ok(())
    }
}

impl NativeServiceInstaller {
    /// Whether the daemon's process is gone within `wait`.
    fn wait_until_stopped(&self, wait: std::time::Duration) -> bool {
        let deadline = std::time::Instant::now() + wait;
        while std::time::Instant::now() < deadline {
            if !matches!(self.status(), Ok(ServiceStatus::Running)) {
                return true;
            }
            std::thread::sleep(STOP_POLL);
        }
        false
    }
}

impl ServiceInstaller for NativeServiceInstaller {
    fn installed_environment(&self) -> Result<Vec<(String, String)>, ServiceInstallError> {
        match fs::read_to_string(&self.plist_path) {
            Ok(text) => Ok(plist_environment(&text)),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
            Err(error) => Err(ServiceInstallError::Backend(Box::new(error))),
        }
    }

    fn held_without_definition(&self) -> Result<bool, ServiceInstallError> {
        Ok(!self.plist_path.exists() && self.is_loaded())
    }

    fn install_and_enable(&self) -> Result<(), ServiceInstallError> {
        self.validate_executable()?;
        let definition = self.render_plist();
        // The same definition, already loaded: nothing to install. The
        // boot-out and boot-in below would stop a healthy daemon and
        // let `RunAtLoad` start it again, at every app start.
        let before = fs::read_to_string(&self.plist_path).ok();
        if before.as_ref() == Some(&definition) && self.is_loaded() {
            return Ok(());
        }
        self.write_plist(&definition)?;
        // bootout is best-effort: the service may not be loaded yet.
        let _ = self.run_launchctl(&[
            "bootout",
            &self.domain_target(),
            &self.plist_path.display().to_string(),
        ]);
        // A job that still ends keeps its old definition. The file is as
        // before then, so the next install finds a change to make.
        if !self.is_gone_within(UNLOAD_WAIT) {
            if let Some(before) = before {
                self.write_plist(&before)?;
            }
            return Err(ServiceInstallError::Backend(Box::new(
                std::io::Error::other(format!(
                    "launchd still holds {} with its old definition after {} s; try again",
                    self.service_target(),
                    UNLOAD_WAIT.as_secs()
                )),
            )));
        }
        self.run_launchctl(&["enable", &self.service_target()])?;
        self.load()
    }

    fn disable_and_uninstall(&self) -> Result<(), ServiceInstallError> {
        let _ = self.run_launchctl(&["disable", &self.service_target()]);
        let _ = self.run_launchctl(&[
            "bootout",
            &self.domain_target(),
            &self.plist_path.display().to_string(),
        ]);
        if self.plist_path.exists() {
            fs::remove_file(&self.plist_path)
                .map_err(|error| ServiceInstallError::Backend(Box::new(error)))?;
        }
        Ok(())
    }

    fn start_daemon(&self) -> Result<(), ServiceInstallError> {
        // `kickstart` cannot start a job that launchd does not know.
        // Loading it starts it too (`RunAtLoad`).
        if !self.is_loaded() {
            return self.load();
        }
        // No `-k`: that flag stops a running instance first, so a start
        // of a daemon that runs would be a restart.
        self.run_launchctl(&["kickstart", &self.service_target()])
    }

    fn stop_daemon(&self) -> Result<(), ServiceInstallError> {
        // SIGTERM via launchctl. A kill failure is only benign if the
        // service is in fact no longer running (already stopped, never
        // loaded); if it still reports Running, or the state cannot be
        // confirmed: the failure is real and must surface rather than be
        // reported to the caller (and the user's Quit flow) as a stop.
        if let Err(kill_error) = self.run_launchctl(&["kill", "TERM", &self.service_target()]) {
            return match self.status() {
                Ok(ServiceStatus::Running) => Err(kill_error),
                Ok(_) => Ok(()),
                Err(_) => Err(kill_error),
            };
        }
        // The signal is sent; the daemon is stopped when its process is
        // gone. A start that follows at once (a restart) must not find
        // the old instance still there and take it for the new one.
        if self.wait_until_stopped(STOP_WAIT) {
            return Ok(());
        }
        // The daemon did not go: a worker of it sits in a call that
        // does not return. A process left like that holds the job,
        // answers nobody, and syncs nothing, and every later start
        // would take it for a daemon that runs. Its state is durable,
        // so it is ended here.
        self.kill_daemon()?;
        if self.wait_until_stopped(KILL_WAIT) {
            return Ok(());
        }
        Err(ServiceInstallError::Backend(Box::new(
            std::io::Error::other(format!(
                "the daemon did not stop within {} s of SIGTERM, and not within {} s of SIGKILL;                  sync is down until its process is gone (`launchctl print {}` shows it)",
                STOP_WAIT.as_secs(),
                KILL_WAIT.as_secs(),
                self.service_target()
            )),
        )))
    }

    fn kill_daemon(&self) -> Result<(), ServiceInstallError> {
        self.run_launchctl(&["kill", "KILL", &self.service_target()])
    }

    fn status(&self) -> Result<ServiceStatus, ServiceInstallError> {
        if !self.plist_path.exists() {
            return Ok(ServiceStatus::NotInstalled);
        }
        // Loaded: the exit status of `launchctl print`. The text that it
        // writes is for people, and Apple changes it between releases, so
        // nothing here reads it.
        if !self.is_loaded() {
            return Ok(ServiceStatus::Stopped);
        }
        // Running: launchd names a process for the job.
        if let Some(runs) = self.job_has_a_process() {
            return Ok(match runs {
                true => ServiceStatus::Running,
                false => ServiceStatus::Stopped,
            });
        }
        // Outside of the login session, as over SSH, `launchctl list` does not
        // know the job. There it is a process of launchd with the job's
        // executable, and a daemon that a person started and left looks the same.
        // The processes of this user only: launchd is the parent of the
        // jobs of every user, and another user of this Mac may run the
        // same app from the same path.
        let processes = Command::new("/bin/ps")
            .args([
                "-xww",
                "-U",
                &current_uid().to_string(),
                "-o",
                "ppid=,comm=",
            ])
            .output()
            .map_err(|error| ServiceInstallError::Backend(Box::new(error)))?;
        // The executable of the definition that is on disk: it is the
        // one launchd started, also when this binary now lives at
        // another path (an app that was moved or updated).
        let executable = fs::read_to_string(&self.plist_path)
            .ok()
            .and_then(|definition| registered_executable(&definition))
            .unwrap_or_else(|| {
                self.descriptor
                    .executable_path
                    .to_string_lossy()
                    .into_owned()
            });
        let listing = String::from_utf8_lossy(&processes.stdout);
        let runs = |program: &str| job_process_runs(&listing, program);
        if runs(&executable) || supervisor_next_to(&executable).is_some_and(|it| runs(&it)) {
            Ok(ServiceStatus::Running)
        } else {
            Ok(ServiceStatus::Stopped)
        }
    }
}

/// The executable of a service definition that this installer wrote:
/// the first string of its `ProgramArguments`.
fn registered_executable(definition: &str) -> Option<String> {
    let arguments = definition.split_once("<key>ProgramArguments</key>")?.1;
    let first = arguments.split_once("<string>")?.1;
    let escaped = first.split_once("</string>")?.0;
    Some(
        escaped
            .replace("&lt;", "<")
            .replace("&gt;", ">")
            .replace("&quot;", "\"")
            .replace("&apos;", "'")
            .replace("&amp;", "&"),
    )
}

/// The program that the CLI becomes when the job of the supervisor starts
/// it, for a job that names the CLI. The process stays the one of the job.
fn supervisor_next_to(executable: &str) -> Option<String> {
    let directory = executable.strip_suffix(constants::runtime::CLI_BINARY_NAME)?;
    directory
        .ends_with('/')
        .then(|| format!("{directory}{}", constants::runtime::SUPERVISOR_BINARY_NAME))
}

/// Whether the answer of `launchctl list <label>` has the number of a process. `None`
/// when it is not the description of the job.
fn names_a_process(answer: &str, label: &str) -> Option<bool> {
    let value = |key: &str| {
        let key = format!("\"{key}\" = ");
        (answer.lines())
            .find_map(|line| line.trim_start().strip_prefix(&key))
            .map(|value| value.trim_end_matches(';').trim_matches('"'))
    };
    (value("Label")? == label).then(|| value("PID").is_some_and(|pid| pid.parse::<u32>().is_ok()))
}

/// Whether `listing` (one `ppid command` line for each process) holds
/// a process that launchd started from `executable`. launchd is the
/// parent of every job it runs, and it starts a job by the path in the
/// job's definition, so the two together name the job's process. A
/// copy of the binary that a person started from a shell has the shell
/// as its parent.
fn job_process_runs(listing: &str, executable: &str) -> bool {
    listing.lines().any(|line| {
        let line = line.trim_start();
        let (parent, command) = line.split_once(char::is_whitespace).unwrap_or((line, ""));
        parent == "1" && command.trim_start() == executable
    })
}

/// How long a stop waits for the daemon's process to go, and how often
/// it looks. The daemon's own shutdown takes well under a second. It
/// waits a bounded time for the deletions in the cloud that still run
/// and for its workers, and the two limits together stay under this
/// wait (`constants.rs` asserts it).
const STOP_WAIT: std::time::Duration =
    std::time::Duration::from_secs(vapor_shared::constants::service::STOP_KILL_AFTER_SECONDS);
/// How long launchd may take to let a job go. The daemon ends within
/// [`STOP_WAIT`]. One that hangs is killed by launchd after 20 seconds, and the
/// next try of the user finds it gone.
const UNLOAD_WAIT: std::time::Duration = std::time::Duration::from_secs(15);
/// How long a kill waits for the process to go.
const KILL_WAIT: std::time::Duration = std::time::Duration::from_secs(5);
const STOP_POLL: std::time::Duration = std::time::Duration::from_millis(100);

fn current_uid() -> u32 {
    // SAFETY: `getuid` is documented as never failing and has no side
    // effects. The libc binding mirrors the POSIX signature one-to-one;
    // we are not forwarding any pointer / lifetime arguments. The trade-
    // off vs. shelling out to `id -u` is one fewer process spawn.
    #[allow(unsafe_code)]
    unsafe {
        libc::getuid()
    }
}

/// The `EnvironmentVariables` of a plist as [`NativeServiceInstaller`]
/// writes it: `<key>` and `<string>` pairs in one `<dict>`.
fn plist_environment(text: &str) -> Vec<(String, String)> {
    fn between<'a>(text: &'a str, open: &str, close: &str) -> Option<(&'a str, &'a str)> {
        let start = text.find(open)? + open.len();
        let end = start + text[start..].find(close)?;
        Some((&text[start..end], &text[end + close.len()..]))
    }
    let Some((_, after)) = text.split_once("<key>EnvironmentVariables</key>") else {
        return Vec::new();
    };
    let Some((mut entries, _)) = between(after, "<dict>", "</dict>") else {
        return Vec::new();
    };
    let mut environment = Vec::new();
    while let Some((key, rest)) = between(entries, "<key>", "</key>") {
        let Some((value, rest)) = between(rest, "<string>", "</string>") else {
            break;
        };
        environment.push((xml_unescape(key), xml_unescape(value)));
        entries = rest;
    }
    environment
}

/// The reverse of [`xml_escape`]. `&amp;` goes last, so `&amp;lt;`
/// reads as `&lt;`.
fn xml_unescape(value: &str) -> String {
    value
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
        .replace("&amp;", "&")
}

fn xml_escape(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for c in value.chars() {
        match c {
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '&' => out.push_str("&amp;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            other => out.push(other),
        }
    }
    out
}

fn push_string_entry(buf: &mut String, key: &str, value: &str) {
    buf.push_str("  <key>");
    buf.push_str(&xml_escape(key));
    buf.push_str("</key>\n  <string>");
    buf.push_str(&xml_escape(value));
    buf.push_str("</string>\n");
}

fn push_bool_entry(buf: &mut String, key: &str, value: bool) {
    buf.push_str("  <key>");
    buf.push_str(&xml_escape(key));
    buf.push_str("</key>\n  ");
    buf.push_str(if value { "<true/>\n" } else { "<false/>\n" });
}

fn push_string_array_item(buf: &mut String, value: &str) {
    buf.push_str("    <string>");
    buf.push_str(&xml_escape(value));
    buf.push_str("</string>\n");
}

#[cfg(test)]
mod tests {

    #[test]
    fn launchd_names_a_process_only_for_a_job_that_runs() {
        let answer = |process: &str| {
            format!(
                "{{\n\t\"LimitLoadToSessionType\" = \"Aqua\";\n\t\"Label\" = \"sh.arn.vapor.daemon\";\n\t\"OnDemand\" = true;\n\t\"LastExitStatus\" = 9;\n{process}\t\"Program\" = \"/Apps/vapord\";\n}};\n"
            )
        };
        let label = "sh.arn.vapor.daemon";
        let runs = answer("\t\"PID\" = 635;\n");
        assert_eq!(names_a_process(&runs, label), Some(true));
        assert_eq!(names_a_process(&answer(""), label), Some(false));
        // An answer in another form, or of another job, says nothing.
        assert_eq!(names_a_process("pid 635 running", label), None);
        assert_eq!(names_a_process(&runs, "sh.arn.vapor.supervisor"), None);
    }

    #[test]
    fn the_job_runs_when_launchd_has_a_process_of_its_executable() {
        let executable = "/Applications/Vapor.app/Contents/MacOS/vapord";
        let listing =
            "    1 /usr/sbin/cfprefsd\n  812 /Applications/Vapor.app/Contents/MacOS/vapord\n";
        assert!(
            !job_process_runs(listing, executable),
            "a copy that a shell started is not the job"
        );
        let listing = format!("{listing}    1 {executable}\n");
        assert!(job_process_runs(&listing, executable));
        // The definition on disk names the executable that runs.
        let definition = "<key>ProgramArguments</key>\n  <array>\n    \
                          <string>/Apps/R&amp;D/vapord</string>\n    <string>run</string>";
        assert_eq!(
            registered_executable(definition).as_deref(),
            Some("/Apps/R&D/vapord")
        );
        // A path with a space in it is one command.
        let spaced = "/Users/sam/My Apps/Vapor.app/Contents/MacOS/vapord";
        assert!(job_process_runs(&format!("    1 {spaced}\n"), spaced));
        assert!(!job_process_runs(
            &format!("    1 {spaced} extra\n"),
            spaced
        ));
    }

    #[test]
    fn only_a_job_that_names_the_cli_can_run_as_the_supervisor_next_to_it() {
        let helpers = "/Applications/Vapor.app/Contents/Helpers";
        assert_eq!(
            supervisor_next_to(&format!("{helpers}/vapor")),
            Some(format!("{helpers}/vapors"))
        );
        for other in [
            "/Applications/Vapor.app/Contents/MacOS/vapord",
            "/opt/myvapor",
        ] {
            assert_eq!(supervisor_next_to(other), None, "{other}");
        }
    }
    use super::*;
    use tempfile::TempDir;

    fn make_executable(temp: &TempDir, name: &str) -> PathBuf {
        let path = temp.path().join(name);
        fs::write(&path, b"#!/bin/sh\nexit 0\n").expect("write executable");
        let mut permissions = fs::metadata(&path).expect("metadata").permissions();
        use std::os::unix::fs::PermissionsExt;
        permissions.set_mode(0o755);
        fs::set_permissions(&path, permissions).expect("set executable bit");
        path
    }

    /// What an install wrote, a later install reads back, with no
    /// launchd: a value that the plist has to escape comes back as it
    /// was, and a job that is not installed holds nothing.
    #[test]
    fn the_environment_of_the_plist_reads_back_as_it_was_written() {
        let temp = TempDir::new().expect("temp dir");
        let executable = make_executable(&temp, "vapord");
        let plist_path = temp.path().join("sh.arn.vapor.daemon.plist");
        let environment = vec![
            ("VAPOR_DIR".to_string(), "/Users/sam/my vapor".to_string()),
            (
                "VAPOR_SECRETS_COMMAND".to_string(),
                TRICKY_VALUE.to_string(),
            ),
            ("VAPOR_EMPTY".to_string(), String::new()),
        ];
        let installer = NativeServiceInstaller::with_paths(
            ServiceDescriptor {
                label: "sh.arn.vapor.daemon".to_string(),
                executable_path: executable,
                arguments: vec![],
                environment: environment.clone(),
                stdout_path: None,
                stderr_path: None,
                keep_alive: false,
            },
            plist_path,
            501,
        );
        assert_eq!(
            installer.installed_environment().expect("no plist"),
            Vec::<(String, String)>::new()
        );
        installer
            .write_plist(&installer.render_plist())
            .expect("write plist");
        assert_eq!(
            installer.installed_environment().expect("read back"),
            environment
        );
    }

    const TRICKY_VALUE: &str = "two words & <b> \"double\" 'single' 100% $HOME \\n é";

    #[test]
    fn the_supervisor_job_is_the_only_one_launchd_keeps_alive() {
        let temp = TempDir::new().expect("temp dir");
        let executable = make_executable(&temp, "vapor");
        let plist_path = temp.path().join("sh.arn.vapor.supervisor.plist");
        let installer = NativeServiceInstaller::with_paths(
            ServiceDescriptor {
                label: "sh.arn.vapor.supervisor".to_string(),
                executable_path: executable,
                arguments: vec!["service".into(), "check".into(), "--loop".into()],
                environment: vec![],
                stdout_path: None,
                stderr_path: None,
                keep_alive: true,
            },
            plist_path.clone(),
            501,
        );
        installer
            .write_plist(&installer.render_plist())
            .expect("write plist");
        let contents = fs::read_to_string(&plist_path).expect("read plist");
        assert!(contents.contains("<key>KeepAlive</key>\n  <true/>"));
        assert!(contents.contains("<string>--loop</string>"));
        assert!(contents.contains(ASSOCIATED_WITH_THE_APP));
    }

    const ASSOCIATED_WITH_THE_APP: &str =
        "<key>AssociatedBundleIdentifiers</key>\n  <string>sh.arn.vapor</string>";

    #[test]
    fn write_plist_emits_policy_approved_keys_with_correct_values() {
        let temp = TempDir::new().expect("temp dir");
        let executable = make_executable(&temp, "vapord");
        let plist_path = temp.path().join("sh.arn.vapor.daemon.plist");
        let installer = NativeServiceInstaller::with_paths(
            ServiceDescriptor {
                label: "sh.arn.vapor.daemon".to_string(),
                executable_path: executable.clone(),
                arguments: vec![],
                environment: vec![("VAPOR_DIR".to_string(), "/tmp/.vapor".to_string())],
                stdout_path: Some(temp.path().join("vapord.stdout.log")),
                stderr_path: Some(temp.path().join("vapord.stderr.log")),
                keep_alive: false,
            },
            plist_path.clone(),
            501,
        );

        installer
            .write_plist(&installer.render_plist())
            .expect("write plist");
        let contents = fs::read_to_string(&plist_path).expect("read plist");

        assert!(contents.contains("<key>Label</key>"));
        assert!(contents.contains("<string>sh.arn.vapor.daemon</string>"));
        assert!(contents.contains("<key>ProgramArguments</key>"));
        assert!(contents.contains(&format!("<string>{}</string>", executable.display())));
        assert!(contents.contains("<key>RunAtLoad</key>\n  <true/>"));
        assert!(contents.contains("<key>KeepAlive</key>\n  <false/>"));
        assert!(contents.contains("<key>ProcessType</key>\n  <string>Background</string>"));
        assert!(contents.contains(ASSOCIATED_WITH_THE_APP));
        assert!(contents.contains("<key>EnvironmentVariables</key>"));
        assert!(contents.contains("<key>VAPOR_DIR</key>"));
        assert!(contents.contains("<key>StandardOutPath</key>"));
        assert!(contents.contains("<key>StandardErrorPath</key>"));
    }

    #[test]
    fn validate_executable_rejects_missing_binary() {
        let temp = TempDir::new().expect("temp dir");
        let installer = NativeServiceInstaller::with_paths(
            ServiceDescriptor {
                label: "sh.arn.vapor.daemon".to_string(),
                executable_path: temp.path().join("missing"),
                arguments: vec![],
                environment: vec![],
                stdout_path: None,
                stderr_path: None,
                keep_alive: false,
            },
            temp.path().join("plist"),
            501,
        );

        let error = installer.validate_executable().expect_err("missing binary");
        assert!(matches!(
            error,
            ServiceInstallError::InvalidExecutable { reason, .. } if reason.contains("No such")
                || reason.contains("not a regular")
        ));
    }

    #[test]
    fn validate_executable_rejects_non_executable_file() {
        let temp = TempDir::new().expect("temp dir");
        let path = temp.path().join("plain");
        fs::write(&path, b"x").expect("write file");

        let installer = NativeServiceInstaller::with_paths(
            ServiceDescriptor {
                label: "sh.arn.vapor.daemon".to_string(),
                executable_path: path,
                arguments: vec![],
                environment: vec![],
                stdout_path: None,
                stderr_path: None,
                keep_alive: false,
            },
            temp.path().join("plist"),
            501,
        );

        let error = installer.validate_executable().expect_err("not executable");
        assert!(matches!(
            error,
            ServiceInstallError::InvalidExecutable { reason, .. } if reason == "not executable"
        ));
    }
}
