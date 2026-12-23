//! Linux `ServiceInstaller`: a systemd user unit driven through
//! `systemctl --user`. The unit lives at
//! `$XDG_CONFIG_HOME/systemd/user/<label>.service` (default
//! `~/.config/systemd/user/`), which is the per-user equivalent of the
//! macOS LaunchAgent: it starts at login (`default.target`) and stops
//! at logout unless the user enables lingering. The daemon's unit is
//! never restarted by systemd itself (`Restart=no`); the crash-loop
//! guard owns restarts, and the headless supervisor's unit is the one
//! kept alive (`Restart=always`), the same split as launchd's
//! `KeepAlive`.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;

use super::{ServiceDescriptor, ServiceInstallError, ServiceInstaller, ServiceStatus};

#[derive(Debug)]
pub struct NativeServiceInstaller {
    descriptor: ServiceDescriptor,
    unit_path: PathBuf,
}

impl NativeServiceInstaller {
    /// Construct an installer for the user unit of `descriptor`.
    /// Refuses with [`ServiceInstallError::NotReached`] when `HOME` is
    /// not the home of the account: the user manager reads units only
    /// from there, and acts on the unit name of the real job whatever
    /// file a command wrote.
    pub fn for_current_user(descriptor: ServiceDescriptor) -> Result<Self, ServiceInstallError> {
        let home = super::account_home::reached_home(
            std::env::var_os("HOME").as_deref(),
            super::account_home::account_home(),
            "the systemd user manager reads units only under",
        )?;
        let unit_path = unit_path_of(
            std::env::var_os("XDG_CONFIG_HOME").as_deref(),
            &home,
            &descriptor.label,
        );
        Ok(Self {
            descriptor,
            unit_path,
        })
    }

    /// Construct with an explicit unit path (tests).
    pub fn with_unit_path(descriptor: ServiceDescriptor, unit_path: PathBuf) -> Self {
        Self {
            descriptor,
            unit_path,
        }
    }

    pub fn descriptor(&self) -> &ServiceDescriptor {
        &self.descriptor
    }

    /// The command that removes the job by hand, for a unit that the
    /// user manager holds with no unit file on disk.
    pub fn manual_removal(&self) -> String {
        format!(
            "systemctl --user stop {} && systemctl --user daemon-reload",
            self.unit_name()
        )
    }

    pub fn unit_path(&self) -> &Path {
        &self.unit_path
    }

    fn unit_name(&self) -> String {
        format!("{}.service", self.descriptor.label)
    }

    /// The unit file. Paths and arguments are quoted the systemd way
    /// (double quotes, backslash escapes) so a space in the runtime
    /// directory survives, and a `%` (and a `$` in an argument) is
    /// doubled, so systemd reads it as the character and not as a
    /// specifier or a variable.
    pub fn unit_contents(&self) -> String {
        // systemd replaces no variable in the path of the program, so a
        // `$` there stands for itself.
        let mut exec = quote(&self.descriptor.executable_path.display().to_string());
        for argument in &self.descriptor.arguments {
            exec.push(' ');
            exec.push_str(&quote_argument(argument));
        }
        let mut unit = String::new();
        unit.push_str("[Unit]\n");
        unit.push_str(&format!(
            "Description=Vapor sync ({})\n",
            self.descriptor.label
        ));
        unit.push_str("After=default.target\n\n");
        unit.push_str("[Service]\n");
        unit.push_str("Type=simple\n");
        unit.push_str(&format!("ExecStart={exec}\n"));
        unit.push_str(if self.descriptor.keep_alive {
            "Restart=always\nRestartSec=5\n"
        } else {
            "Restart=no\n"
        });
        unit.push_str("KillSignal=SIGTERM\n");
        unit.push_str("TimeoutStopSec=30\n");
        for (key, value) in &self.descriptor.environment {
            unit.push_str(&format!(
                "Environment={}\n",
                quote(&format!("{key}={value}"))
            ));
        }
        // The rest of the line is the path: it takes no quotes, and a
        // `%` in it is a specifier.
        for (key, path) in [
            ("StandardOutput", &self.descriptor.stdout_path),
            ("StandardError", &self.descriptor.stderr_path),
        ] {
            if let Some(path) = path {
                let path = path.display().to_string().replace('%', "%%");
                unit.push_str(&format!("{key}=append:{path}\n"));
            }
        }
        unit.push_str("\n[Install]\nWantedBy=default.target\n");
        unit
    }

    fn write_unit(&self) -> Result<(), ServiceInstallError> {
        let executable = &self.descriptor.executable_path;
        if !executable.is_file() {
            return Err(ServiceInstallError::InvalidExecutable {
                path: executable.clone(),
                reason: "not a file".to_string(),
            });
        }
        if let Some(parent) = self.unit_path.parent() {
            fs::create_dir_all(parent)
                .map_err(|error| ServiceInstallError::Backend(Box::new(error)))?;
        }
        for path in [&self.descriptor.stdout_path, &self.descriptor.stderr_path]
            .into_iter()
            .flatten()
        {
            if let Some(parent) = path.parent() {
                let _ = fs::create_dir_all(parent);
            }
        }
        let mut file = fs::File::create(&self.unit_path)
            .map_err(|error| ServiceInstallError::Backend(Box::new(error)))?;
        file.write_all(self.unit_contents().as_bytes())
            .map_err(|error| ServiceInstallError::Backend(Box::new(error)))?;
        Ok(())
    }

    fn systemctl(&self, args: &[&str]) -> Result<std::process::Output, ServiceInstallError> {
        Command::new("systemctl")
            .arg("--user")
            .args(args)
            .output()
            .map_err(|error| ServiceInstallError::Backend(Box::new(error)))
    }

    /// What systemd says about the unit, or `None` when the user manager
    /// does not answer.
    fn show_state(&self) -> Result<Option<String>, ServiceInstallError> {
        let output = self.systemctl(&[
            "show",
            "--property=LoadState,ActiveState",
            &self.unit_name(),
        ])?;
        Ok(output
            .status
            .success()
            .then(|| String::from_utf8_lossy(&output.stdout).into_owned()))
    }

    fn systemctl_ok(&self, args: &[&str]) -> Result<(), ServiceInstallError> {
        let output = self.systemctl(args)?;
        if output.status.success() {
            return Ok(());
        }
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        Err(ServiceInstallError::Backend(Box::new(
            std::io::Error::other(format!(
                "systemctl --user {args:?} exited with {}: {stderr}",
                output.status
            )),
        )))
    }
}

/// Where the user manager reads the unit `label`: under
/// `XDG_CONFIG_HOME` when it is set, else under the `.config` of `home`.
fn unit_path_of(config_home: Option<&std::ffi::OsStr>, home: &Path, label: &str) -> PathBuf {
    config_home
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join(".config"))
        .join("systemd/user")
        .join(format!("{label}.service"))
}

/// Lingering lets the services of a user run while the user has no
/// session. A host with no desktop needs it: without it systemd stops
/// the daemon when the last SSH session of the user ends. The default
/// policy of systemd lets a user set it for the own account; a host
/// whose policy refuses gets the error, with what `loginctl` said.
pub fn enable_linger() -> Result<(), ServiceInstallError> {
    let output = linger_command("enable-linger", &[])
        .output()
        .map_err(|error| ServiceInstallError::Backend(Box::new(error)))?;
    if output.status.success() {
        return Ok(());
    }
    let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
    Err(ServiceInstallError::Backend(Box::new(
        std::io::Error::other(format!(
            "loginctl enable-linger exited with {}: {stderr}",
            output.status
        )),
    )))
}

/// Whether lingering is on for this user, or `None` when `loginctl`
/// gives no answer.
pub fn linger_enabled() -> Option<bool> {
    let output = linger_command("show-user", &["--property=Linger", "--value"])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    match String::from_utf8_lossy(&output.stdout).trim() {
        "yes" => Some(true),
        "no" => Some(false),
        _ => None,
    }
}

/// `loginctl <verb> <uid> [options]`. The user is named because the
/// form with no user needs the caller to be inside a login session,
/// which a provisioning script is not.
fn linger_command(verb: &str, options: &[&str]) -> Command {
    let mut command = Command::new("loginctl");
    command
        .arg(verb)
        .arg(current_uid().to_string())
        .args(options);
    command
}

fn current_uid() -> u32 {
    // SAFETY: `getuid` never fails and has no side effects; it takes no
    // pointer and returns a plain integer.
    #[allow(unsafe_code)]
    unsafe {
        libc::getuid()
    }
}

/// A value of an `Environment=` line, or the path of the program, the
/// way systemd quotes: in double quotes, with `\\` and `"` escaped, and
/// with `%` doubled, which systemd reads as one `%` and never as a
/// specifier (`%h`, `%u`).
fn quote(value: &str) -> String {
    let mut out = String::with_capacity(value.len() + 2);
    out.push('"');
    for c in value.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '%' => out.push_str("%%"),
            other => out.push(other),
        }
    }
    out.push('"');
    out
}

/// An argument on the `ExecStart=` line: as [`quote`], and with `$`
/// doubled, which systemd reads as one `$` and never as a variable there.
fn quote_argument(value: &str) -> String {
    quote(value).replace('$', "$$")
}

/// The verb that starts the job after an install. A definition that
/// changed reaches a process that runs only by a restart, as launchd's
/// boot-out and boot-in do on macOS; the same definition keeps the
/// process that runs.
fn start_verb(before: Option<&str>, after: &str) -> &'static str {
    match before {
        Some(before) if before != after => "restart",
        _ => "start",
    }
}

/// The `Environment=` lines of a unit as [`NativeServiceInstaller`]
/// writes them: one quoted `KEY=value` on each.
fn unit_environment(text: &str) -> Vec<(String, String)> {
    text.lines()
        .filter_map(|line| line.strip_prefix("Environment="))
        .filter_map(unquote)
        .filter_map(|entry| {
            entry
                .split_once('=')
                .map(|(key, value)| (key.to_string(), value.to_string()))
        })
        .collect()
}

/// The reverse of [`quote`]: the text between the double quotes, with
/// its backslash escapes and its doubled `%` read.
fn unquote(quoted: &str) -> Option<String> {
    let inner = quoted.strip_prefix('"')?.strip_suffix('"')?;
    let mut out = String::with_capacity(inner.len());
    let mut chars = inner.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\\' => out.push(chars.next()?),
            '%' if chars.peek() == Some(&'%') => {
                chars.next();
                out.push('%');
            }
            other => out.push(other),
        }
    }
    Some(out)
}

/// The value of `key` in what `systemctl show` printed.
fn shown<'a>(show: &'a str, key: &str) -> Option<&'a str> {
    show.lines()
        .find_map(|line| line.strip_prefix(key)?.strip_prefix('='))
        .map(str::trim)
}

/// Whether `systemctl show` describes a unit that systemd holds: one
/// still loaded, or one whose process runs on after a `daemon-reload`
/// dropped its file (`LoadState=not-found`). A unit that ended stays
/// listed as `failed` until it is reset, and holds nothing.
fn unit_is_held(show: &str) -> bool {
    shown(show, "LoadState") == Some("loaded")
        || !matches!(
            shown(show, "ActiveState"),
            None | Some("inactive" | "failed")
        )
}

/// Whether `systemctl show` says that systemd finds no such unit and
/// that no process of it runs. An answer that leaves one of the two out
/// does not say it.
fn unit_is_not_there(show: &str) -> bool {
    shown(show, "LoadState") == Some("not-found")
        && matches!(shown(show, "ActiveState"), Some("inactive" | "failed"))
}

impl ServiceInstaller for NativeServiceInstaller {
    fn held_without_definition(&self) -> Result<bool, ServiceInstallError> {
        if self.unit_path.exists() {
            return Ok(false);
        }
        // A user manager that does not answer holds no unit.
        Ok(self.show_state()?.is_some_and(|state| unit_is_held(&state)))
    }

    fn installed_environment(&self) -> Result<Vec<(String, String)>, ServiceInstallError> {
        match fs::read_to_string(&self.unit_path) {
            Ok(text) => Ok(unit_environment(&text)),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
            Err(error) => Err(ServiceInstallError::Backend(Box::new(error))),
        }
    }

    fn install_and_enable(&self) -> Result<(), ServiceInstallError> {
        let before = fs::read_to_string(&self.unit_path).ok();
        self.write_unit()?;
        self.systemctl_ok(&["daemon-reload"])?;
        self.systemctl_ok(&["enable", &self.unit_name()])?;
        self.systemctl_ok(&[
            start_verb(before.as_deref(), &self.unit_contents()),
            &self.unit_name(),
        ])
    }

    fn disable_and_uninstall(&self) -> Result<(), ServiceInstallError> {
        let unit = self.unit_name();
        // Best effort on the way out: a unit that was never loaded
        // makes these fail, and the file removal is what matters.
        let _ = self.systemctl(&["stop", &unit]);
        let _ = self.systemctl(&["disable", &unit]);
        match fs::remove_file(&self.unit_path) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(ServiceInstallError::Backend(Box::new(error))),
        }
        let _ = self.systemctl(&["daemon-reload"]);
        Ok(())
    }

    fn start_daemon(&self) -> Result<(), ServiceInstallError> {
        self.systemctl_ok(&["start", &self.unit_name()])
    }

    fn stop_daemon(&self) -> Result<(), ServiceInstallError> {
        // systemd waits `TimeoutStopSec` for the process and then kills
        // it, so the stop ends with the process gone.
        let stopped = self.systemctl_ok(&["stop", &self.unit_name()]);
        // `systemctl stop` fails for a unit that is not there, and there
        // is nothing to stop then. Only the word of systemd says so: with
        // no answer, the failure stands.
        if stopped.is_err()
            && self
                .show_state()?
                .is_some_and(|state| unit_is_not_there(&state))
        {
            return Ok(());
        }
        stopped
    }

    fn kill_daemon(&self) -> Result<(), ServiceInstallError> {
        self.systemctl_ok(&["kill", "--signal=SIGKILL", &self.unit_name()])
    }

    fn status(&self) -> Result<ServiceStatus, ServiceInstallError> {
        if !self.unit_path.exists() {
            return Ok(ServiceStatus::NotInstalled);
        }
        let output = self.systemctl(&["is-active", &self.unit_name()])?;
        let state = String::from_utf8_lossy(&output.stdout).trim().to_string();
        Ok(match state.as_str() {
            "active" | "activating" | "reloading" => ServiceStatus::Running,
            _ => ServiceStatus::Stopped,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lingering_is_asked_for_this_user_by_number() {
        let command = linger_command("enable-linger", &[]);
        assert_eq!(command.get_program(), "loginctl");
        let args: Vec<String> = command
            .get_args()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect();
        assert_eq!(
            args,
            ["enable-linger".to_string(), current_uid().to_string()]
        );
    }

    #[test]
    fn a_unit_with_no_file_is_held_while_it_is_loaded_or_its_process_runs() {
        let held = |load: &str, active: &str| {
            unit_is_held(&format!("LoadState={load}\nActiveState={active}\n"))
        };
        assert!(held("loaded", "inactive"));
        assert!(held("not-found", "active"));
        assert!(held("not-found", "deactivating"));
        assert!(!held("not-found", "inactive"));
        assert!(!held("not-found", "failed"));
        assert!(!unit_is_held(""));
    }

    #[test]
    fn a_unit_is_not_there_only_when_systemd_says_both_halves_of_it() {
        assert!(unit_is_not_there(
            "LoadState=not-found\nActiveState=inactive\n"
        ));
        // A unit that a kill ended stays listed after its file left.
        assert!(unit_is_not_there(
            "LoadState=not-found\nActiveState=failed\n"
        ));
        for show in [
            "",
            "LoadState=not-found\n",
            "ActiveState=inactive\n",
            "LoadState=loaded\nActiveState=inactive\n",
            "LoadState=masked\nActiveState=inactive\n",
            "LoadState=not-found\nActiveState=active\n",
            "LoadState=not-found\nActiveState=deactivating\n",
        ] {
            assert!(!unit_is_not_there(show), "{show:?}");
        }
    }

    fn descriptor(keep_alive: bool) -> ServiceDescriptor {
        ServiceDescriptor {
            label: "sh.arn.vapor.daemon".to_string(),
            executable_path: PathBuf::from("/opt/vapor/bin/vapord"),
            arguments: vec!["--flag".to_string(), "a \"quoted\" value".to_string()],
            environment: vec![("VAPOR_DIR".to_string(), "/home/alex/my vapor".to_string())],
            stdout_path: Some(PathBuf::from("/home/alex/.vapor/logs/vapord.stdout.log")),
            stderr_path: Some(PathBuf::from("/home/alex/.vapor/logs/vapord.stderr.log")),
            keep_alive,
        }
    }

    /// What an install wrote, a later install reads back, with no
    /// systemd: a value that the unit has to quote comes back as it
    /// was, and a job that is not installed holds nothing.
    #[test]
    fn the_environment_of_the_unit_reads_back_as_it_was_written() {
        let temp = tempfile::TempDir::new().expect("temp dir");
        let unit_path = temp.path().join("sh.arn.vapor.daemon.service");
        let environment = vec![
            ("VAPOR_DIR".to_string(), "/home/alex/my vapor".to_string()),
            (
                "VAPOR_SECRETS_COMMAND".to_string(),
                "two words & <b> \"double\" 'single' 100% $HOME \\n é".to_string(),
            ),
            ("VAPOR_EMPTY".to_string(), String::new()),
        ];
        let installer = NativeServiceInstaller::with_unit_path(
            ServiceDescriptor {
                environment: environment.clone(),
                ..descriptor(false)
            },
            unit_path.clone(),
        );
        assert_eq!(
            installer.installed_environment().expect("no unit"),
            Vec::<(String, String)>::new()
        );
        std::fs::write(&unit_path, installer.unit_contents()).expect("write unit");
        assert_eq!(
            installer.installed_environment().expect("read back"),
            environment
        );

        // A `%` is doubled, so systemd reads no specifier in it.
        let specifiers = NativeServiceInstaller::with_unit_path(
            ServiceDescriptor {
                environment: vec![(
                    "VAPOR_SECRETS_COMMAND".to_string(),
                    "/usr/local/bin/vault-wrap --path kv/vapor%2Ftoken %h".to_string(),
                )],
                arguments: vec!["$HOME".to_string()],
                ..descriptor(false)
            },
            unit_path.clone(),
        );
        let unit = specifiers.unit_contents();
        assert!(
            unit.contains(
                "Environment=\"VAPOR_SECRETS_COMMAND=/usr/local/bin/vault-wrap --path \
                 kv/vapor%%2Ftoken %%h\"\n"
            ),
            "{unit}"
        );
        assert!(unit.contains(" \"$$HOME\"\n"), "{unit}");
        std::fs::write(&unit_path, unit).expect("write unit");
        assert_eq!(
            specifiers.installed_environment().expect("read back"),
            vec![(
                "VAPOR_SECRETS_COMMAND".to_string(),
                "/usr/local/bin/vault-wrap --path kv/vapor%2Ftoken %h".to_string()
            )]
        );
    }

    /// A changed definition restarts the job, so a process that runs
    /// gets it; the same definition keeps the process.
    #[test]
    fn an_install_restarts_the_job_only_when_its_definition_changed() {
        assert_eq!(start_verb(None, "unit"), "start");
        assert_eq!(start_verb(Some("unit"), "unit"), "start");
        assert_eq!(start_verb(Some("old unit"), "unit"), "restart");
    }

    #[test]
    fn the_unit_file_says_what_the_descriptor_says() {
        let installer = NativeServiceInstaller::with_unit_path(
            descriptor(false),
            PathBuf::from("/tmp/x.service"),
        );
        let unit = installer.unit_contents();
        assert!(unit.contains("[Unit]\nDescription=Vapor sync (sh.arn.vapor.daemon)\n"));
        assert!(unit.contains(
            "ExecStart=\"/opt/vapor/bin/vapord\" \"--flag\" \"a \\\"quoted\\\" value\"\n"
        ));
        assert!(unit.contains("Restart=no\n"));
        assert!(unit.contains("Environment=\"VAPOR_DIR=/home/alex/my vapor\"\n"));
        assert!(unit.contains("StandardOutput=append:/home/alex/.vapor/logs/vapord.stdout.log\n"));
        assert!(unit.contains("WantedBy=default.target\n"));
        assert!(!unit.contains("Restart=always"));
    }

    /// Each line of a unit has its own rule for `%` and `$`: a path that
    /// follows another one names a file that is not there.
    #[test]
    fn a_path_with_a_percent_or_a_dollar_sign_stays_the_path_that_it_is() {
        let installer = NativeServiceInstaller::with_unit_path(
            ServiceDescriptor {
                executable_path: PathBuf::from("/opt/100% $vapor/vapord"),
                stdout_path: Some(PathBuf::from("/home/alex/100% $sync/out.log")),
                stderr_path: Some(PathBuf::from("/home/alex/100% $sync/err.log")),
                ..descriptor(false)
            },
            PathBuf::from("/tmp/x.service"),
        );
        let unit = installer.unit_contents();
        for line in [
            "ExecStart=\"/opt/100%% $vapor/vapord\" ",
            "StandardOutput=append:/home/alex/100%% $sync/out.log\n",
            "StandardError=append:/home/alex/100%% $sync/err.log\n",
        ] {
            assert!(unit.contains(line), "{line:?} is not in {unit}");
        }
    }

    #[test]
    fn only_the_supervisor_is_kept_alive() {
        let installer = NativeServiceInstaller::with_unit_path(
            descriptor(true),
            PathBuf::from("/tmp/x.service"),
        );
        assert!(
            installer
                .unit_contents()
                .contains("Restart=always\nRestartSec=5\n")
        );
    }

    #[test]
    fn the_unit_path_follows_xdg_config_home_and_the_label() {
        let home = Path::new("/home/sam");
        assert_eq!(
            unit_path_of(None, home, "sh.arn.vapor.daemon"),
            PathBuf::from("/home/sam/.config/systemd/user/sh.arn.vapor.daemon.service")
        );
        assert_eq!(
            unit_path_of(Some(std::ffi::OsStr::new("")), home, "sh.arn.vapor.daemon"),
            PathBuf::from("/home/sam/.config/systemd/user/sh.arn.vapor.daemon.service")
        );
        assert_eq!(
            unit_path_of(
                Some(std::ffi::OsStr::new("/xdg")),
                home,
                "sh.arn.vapor.daemon"
            ),
            PathBuf::from("/xdg/systemd/user/sh.arn.vapor.daemon.service")
        );
    }

    #[test]
    fn status_is_not_installed_without_a_unit_file() {
        let temp = tempfile::TempDir::new().expect("temp");
        let installer = NativeServiceInstaller::with_unit_path(
            descriptor(false),
            temp.path().join("missing.service"),
        );
        assert_eq!(
            installer.status().expect("status"),
            ServiceStatus::NotInstalled
        );
    }
}
