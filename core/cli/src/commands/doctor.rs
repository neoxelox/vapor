//! `vapor doctor`: platform-aware sanity checks.
//!
//! Every row names what it probed and what it found, so the output reads
//! the same in a sandbox (`VAPOR_DIR` under `.vapor/e2e`) and on a real
//! host. Linux and Windows checks land alongside their platform support.
//! The current set:
//!
//! - `vapor-dir` exists, is writable, and (Unix) has private permissions.
//! - `ipc-socket` fits the Unix socket-address budget, with an
//!   explanation when it was relocated under the OS temp directory.
//! - `vapord-binary` is discoverable next to the CLI, inside the app
//!   bundle, or on `PATH` (one resolver shared with `vapor service`).
//! - `secret-store` reports whether provider tokens persist on this OS.
//! - `gdrive-oauth-client` names the Google Drive OAuth client a sign-in
//!   would use: built in, from the environment, or none.
//! - `throttle-inputs` reports where the daemon's throttle signals come
//!   from on this host.
//! - `profiles` says when no sync profile exists yet and which command
//!   sets one up, or what in `vapor.json` stops one from running.
//! - `profile:<id>`, one for each profile: its local root can be listed
//!   and written, its cloud root can be listed (filesystem provider),
//!   and it is signed in (a provider with an account). A refused macOS
//!   privacy permission is named with where to allow it.
//! - `auto-launch` (macOS, Linux): `autoLaunch` and the jobs of this
//!   install agree, and no job that is not this install's holds the
//!   labels.
//! - `launch-agent` (macOS): the LaunchAgent plist is present at the
//!   documented path.
//! - `systemd-unit` (Linux): the user unit of the daemon is present.
//! - `linger` (Linux): where the unit is installed and no desktop keeps
//!   a session open, whether the daemon keeps running after the last
//!   logout. The row is left out everywhere else.
//!
//! The report renders as text rows or, with `--json`, as
//! `{"checks": [...], "worstStatus": "..."}`.

use std::fs;
use std::path::Path;

use serde::Serialize;
use vapor_platform::fs_ops::Refusal;
use vapor_shared::constants;

use super::daemon_binary;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DoctorCheckStatus {
    Ok,
    Warning,
    Failure,
}

impl DoctorCheckStatus {
    pub fn wire_name(self) -> &'static str {
        match self {
            Self::Ok => constants::doctor::STATUS_OK,
            Self::Warning => constants::doctor::STATUS_WARNING,
            Self::Failure => constants::doctor::STATUS_FAILURE,
        }
    }
}

impl Serialize for DoctorCheckStatus {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.wire_name())
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct DoctorCheck {
    pub name: String,
    pub status: DoctorCheckStatus,
    pub detail: String,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct DoctorReport {
    pub checks: Vec<DoctorCheck>,
}

/// The `--json` shape: the rows plus the aggregate the exit code is
/// derived from, so scripts do not have to recompute it.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DoctorReportJson<'a> {
    pub checks: &'a [DoctorCheck],
    pub worst_status: DoctorCheckStatus,
}

impl DoctorReport {
    pub fn worst_status(&self) -> DoctorCheckStatus {
        let mut worst = DoctorCheckStatus::Ok;
        for check in &self.checks {
            if matches!(check.status, DoctorCheckStatus::Failure) {
                return DoctorCheckStatus::Failure;
            }
            if matches!(check.status, DoctorCheckStatus::Warning) {
                worst = DoctorCheckStatus::Warning;
            }
        }
        worst
    }

    pub fn render_json(&self) -> DoctorReportJson<'_> {
        DoctorReportJson {
            checks: &self.checks,
            worst_status: self.worst_status(),
        }
    }

    pub fn render_text(&self) -> String {
        let mut out = String::new();
        for check in &self.checks {
            let badge = match check.status {
                DoctorCheckStatus::Ok => "OK",
                DoctorCheckStatus::Warning => "WARN",
                DoctorCheckStatus::Failure => "FAIL",
            };
            out.push_str(&format!("[{badge}] {}: {}\n", check.name, check.detail));
        }
        out
    }
}

pub fn run() -> DoctorReport {
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    let service = super::service::native_service(
        daemon_binary::locate()
            .map(|daemon| daemon.path)
            .unwrap_or_default(),
    )
    .map_err(|error| error.to_string());
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    let reached = match service.as_ref().map(|service| &service.jobs) {
        Ok(Ok(_)) => Ok(()),
        Ok(Err(reason)) | Err(reason) => Err(reason.clone()),
    };
    let config = vapor_shared::config::load_default();
    let mut checks = vec![
        check_vapor_directory(&vapor_shared::runtime_paths::vapor_directory()),
        check_ipc_socket_path(&vapor_shared::runtime_paths::ipc_socket_location()),
        check_daemon_binary(daemon_binary::locate()),
        check_secret_store(
            vapor_platform::open_store(vapor_platform::SecretAccess::Interactive),
            // As an install writes it into the job: the program by its
            // full path.
            vapor_platform::CommandSecretStore::from_environment()
                .and(std::env::var(constants::env::VAPOR_SECRETS_COMMAND).ok())
                .map(|command| {
                    super::service::with_the_program_found(
                        &command,
                        std::env::var_os("PATH").as_deref(),
                        &std::env::current_dir().unwrap_or_default(),
                    )
                })
                .as_deref(),
            {
                #[cfg(any(target_os = "macos", target_os = "linux"))]
                {
                    installed_daemon_environment(&service)
                }
                #[cfg(not(any(target_os = "macos", target_os = "linux")))]
                {
                    None::<Vec<(String, String)>>
                }
            }
            .as_deref(),
        ),
        check_gdrive_oauth_client(vapor_providers::gdrive::oauth::client_credentials()),
        check_throttle_inputs(std::env::var(constants::env::VAPOR_THROTTLE_INPUTS).ok()),
    ];
    checks.extend(check_profiles(
        &config,
        vapor_platform::open_store(vapor_platform::SecretAccess::Interactive)
            .ok()
            .as_deref(),
    ));
    if let Ok(status) = super::ipc::status() {
        take_refusals_of_the_daemon(&mut checks, &status.profiles);
    }
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    checks.push(check_auto_launch(known_auto_launch(&config), &service));
    #[cfg(target_os = "macos")]
    checks.push(check_macos_launch_agent_plist(&reached));
    #[cfg(target_os = "linux")]
    {
        let unit = check_linux_systemd_unit(&reached);
        let installed = unit.status == DoctorCheckStatus::Ok;
        checks.push(unit);
        checks.extend(check_linger(
            installed,
            host_has_no_desktop(),
            &lingering_of_this_user,
        ));
    }
    DoctorReport { checks }
}

fn check_vapor_directory(path: &Path) -> DoctorCheck {
    let name = constants::doctor::CHECK_VAPOR_DIR.to_string();
    if !path.exists() {
        return DoctorCheck {
            name,
            status: DoctorCheckStatus::Warning,
            detail: format!(
                "{} does not exist yet: `vapor run` will create it on first start",
                path.display()
            ),
        };
    }

    if !is_writable(path) {
        return DoctorCheck {
            name,
            status: DoctorCheckStatus::Failure,
            detail: format!("{} is not writable by the current user", path.display()),
        };
    }

    if let Some(reason) = private_mode_violation(path) {
        return DoctorCheck {
            name,
            status: DoctorCheckStatus::Warning,
            detail: format!(
                "{} is writable but has loose permissions: {reason}",
                path.display()
            ),
        };
    }

    DoctorCheck {
        name,
        status: DoctorCheckStatus::Ok,
        detail: format!("{} is writable and private", path.display()),
    }
}

/// Returns `Some(reason)` when the directory's mode is more permissive
/// than `PRIVATE_DIRECTORY_MODE` (`0o700`) on Unix. Returns `None` on
/// Windows because NTFS DACLs scope per-user inheritance handles the
/// private-directory invariant, and we have no `0o700` analogue.
#[cfg(unix)]
fn private_mode_violation(path: &Path) -> Option<String> {
    use std::os::unix::fs::PermissionsExt;
    let metadata = fs::metadata(path).ok()?;
    let mode = metadata.permissions().mode() & 0o777;
    if mode == constants::runtime::PRIVATE_DIRECTORY_MODE {
        return None;
    }
    Some(format!(
        "found mode {:#o}, expected {:#o} (group/other access leaks state to other users)",
        mode,
        constants::runtime::PRIVATE_DIRECTORY_MODE
    ))
}

#[cfg(not(unix))]
fn private_mode_violation(_path: &Path) -> Option<String> {
    None
}

/// Surfaces the socket relocation so it is never a silent surprise.
/// Warning, not Failure: the relocation works, but the user should
/// know that the socket is not at the canonical path.
fn check_ipc_socket_path(location: &vapor_shared::runtime_paths::IpcSocketLocation) -> DoctorCheck {
    let name = constants::doctor::CHECK_IPC_SOCKET.to_string();
    if location.path.as_os_str().len() > constants::ipc::MAX_SOCKET_PATH_BYTES {
        return DoctorCheck {
            name,
            status: DoctorCheckStatus::Failure,
            detail: format!(
                "{} exceeds the {}-byte Unix socket-address budget even after relocation; the daemon cannot serve IPC",
                location.path.display(),
                constants::ipc::MAX_SOCKET_PATH_BYTES
            ),
        };
    }
    match &location.relocated_from {
        None => DoctorCheck {
            name,
            status: DoctorCheckStatus::Ok,
            detail: format!("canonical at {}", location.path.display()),
        },
        Some(canonical) => DoctorCheck {
            name,
            status: DoctorCheckStatus::Warning,
            detail: format!(
                "{} exceeds the {}-byte Unix socket-address budget; daemon and CLI rendezvous at {} instead",
                canonical.display(),
                constants::ipc::MAX_SOCKET_PATH_BYTES,
                location.path.display()
            ),
        },
    }
}

fn check_daemon_binary(found: Option<daemon_binary::DaemonBinary>) -> DoctorCheck {
    let name = constants::doctor::CHECK_VAPORD_BINARY.to_string();
    match found {
        Some(daemon) => DoctorCheck {
            name,
            status: DoctorCheckStatus::Ok,
            detail: format!(
                "found at {} ({})",
                daemon.path.display(),
                daemon.source.label()
            ),
        },
        None => DoctorCheck {
            name,
            status: DoctorCheckStatus::Failure,
            detail: "vapord not found next to this CLI, inside the app bundle, or on PATH"
                .to_string(),
        },
    }
}

/// macOS gives each program its own answer for a folder. So this command can
/// read one that the daemon cannot, and the word of the daemon counts. What
/// this command found itself stays.
fn take_refusals_of_the_daemon(checks: &mut [DoctorCheck], profiles: &[vapor_ipc::ProfileStatus]) {
    let refused = profiles.iter().filter(|profile| {
        let folder = profile.refused_folder.as_ref();
        folder.is_some_and(|folder| folder.by == constants::refusal::BY_MACOS)
    });
    for profile in refused {
        let name = format!("{}{}", constants::doctor::CHECK_PROFILE_PREFIX, profile.id);
        let check = checks.iter_mut().find(|check| check.name == name);
        if let Some(check) = check
            && check.status != DoctorCheckStatus::Failure
        {
            check.status = DoctorCheckStatus::Failure;
            check.detail = format!("the daemon says: {}", profile.run.reason);
        }
    }
}

/// The profile set, then one row for each profile that can run.
fn check_profiles(
    load: &vapor_shared::config::VaporConfigLoadResult,
    secrets: Option<&dyn vapor_platform::SecretStore>,
) -> Vec<DoctorCheck> {
    let set = vapor_daemon::profiles::resolve_profile_set(load);
    let mut checks = Vec::new();
    if set.is_unconfigured() {
        checks.push(DoctorCheck {
            name: constants::doctor::CHECK_PROFILES.to_string(),
            status: DoctorCheckStatus::Warning,
            detail: "no sync profile yet; set Vapor up with `vapor init`".to_string(),
        });
        return checks;
    }
    if !set.problems.is_empty() {
        checks.push(DoctorCheck {
            name: constants::doctor::CHECK_PROFILES.to_string(),
            status: DoctorCheckStatus::Failure,
            detail: set.problems.join("; "),
        });
    }
    for profile in set.profiles.iter().filter(|profile| profile.enabled) {
        checks.push(check_profile(profile, secrets));
    }
    checks
}

fn check_profile(
    profile: &vapor_daemon::profiles::ResolvedProfile,
    secrets: Option<&dyn vapor_platform::SecretStore>,
) -> DoctorCheck {
    let name = format!("{}{}", constants::doctor::CHECK_PROFILE_PREFIX, profile.id);
    let failure = |detail: String| DoctorCheck {
        name: name.clone(),
        status: DoctorCheckStatus::Failure,
        detail,
    };
    if let Some(reason) = &profile.invalid {
        return failure(format!("cannot run as configured: {reason}"));
    }
    let Some(local_root) = profile.scope.local_root.as_deref() else {
        return failure("the local root does not resolve to a folder".to_string());
    };
    let mut notes = Vec::new();
    if local_root.is_dir() {
        if let Err(problem) = folder_can_be_listed(local_root) {
            return failure(format!("local root {}: {problem}", local_root.display()));
        }
        if let Err(problem) = folder_can_be_written(local_root) {
            return failure(format!("local root {}: {problem}", local_root.display()));
        }
        notes.push(format!(
            "local root {} reads and writes",
            local_root.display()
        ));
    } else {
        notes.push(format!(
            "local root {} is not there (created at the first start; a root that synced before is waited for)",
            local_root.display()
        ));
    }
    if profile.provider_kind.trim() == constants::provider::FILESYSTEM {
        let cloud_root = Path::new(profile.scope.cloud_root.as_str());
        if cloud_root.is_dir() {
            if let Err(problem) = folder_can_be_listed(cloud_root) {
                return failure(format!("cloud root {}: {problem}", cloud_root.display()));
            }
            notes.push(format!("cloud root {} reads", cloud_root.display()));
        } else {
            notes.push(format!(
                "cloud root {} is not there yet",
                cloud_root.display()
            ));
        }
    } else if constants::provider::SIGN_IN_REQUIRED.contains(&profile.provider_kind.as_str()) {
        let provider = constants::provider::display_name(&profile.provider_kind);
        // Names only: a check must not read a secret, which could
        // open a keychain dialog.
        let token_name =
            vapor_daemon::profiles::secret_key(&profile.id, &profile.provider_kind, "token");
        let signed_in = match secrets.map(|store| store.list()) {
            Some(Ok(names)) => names.contains(&token_name),
            // A store that does not answer says nothing of the sign-in:
            // the profile waits for the store, and a new sign-in would
            // not help.
            Some(Err(error)) => {
                return DoctorCheck {
                    name,
                    status: DoctorCheckStatus::Warning,
                    detail: format!(
                        "cannot tell whether the profile is signed in to {provider}: {error}"
                    ),
                };
            }
            None => false,
        };
        if !signed_in {
            return DoctorCheck {
                name,
                status: DoctorCheckStatus::Warning,
                detail: format!(
                    "not signed in to {provider}; run `vapor auth login --profile {}`",
                    profile.id
                ),
            };
        }
        notes.push(format!("signed in to {provider}"));
    }
    DoctorCheck {
        name,
        status: DoctorCheckStatus::Ok,
        detail: notes.join("; "),
    }
}

/// `error`, or its refusal with what to do about it.
fn describe_access_error(error: &std::io::Error, refusal: Option<Refusal>) -> String {
    refusal.map_or_else(|| error.to_string(), Refusal::words)
}

fn folder_can_be_listed(folder: &Path) -> Result<(), String> {
    fs::read_dir(folder).map(|_| ()).map_err(|error| {
        let refusal = Refusal::of_a_read(&error);
        format!(
            "cannot be listed: {}",
            describe_access_error(&error, refusal)
        )
    })
}

/// Creates and removes one file under Vapor's own temp prefix, which
/// the watcher and the walk ignore.
fn folder_can_be_written(folder: &Path) -> Result<(), String> {
    let probe = folder.join(format!(
        "{}doctor-{}",
        constants::provider::TEMP_FILE_PREFIX,
        std::process::id()
    ));
    let written = fs::write(&probe, b"").map_err(|error| {
        let refusal = Refusal::of_a_change(&error, folder);
        format!(
            "cannot be written: {}",
            describe_access_error(&error, refusal)
        )
    });
    let _ = fs::remove_file(&probe);
    written
}

/// Which store keeps the sign-ins, and whether a sign-in outlives the
/// process: the store of the OS, or the program that
/// `VAPOR_SECRETS_COMMAND` names. The row names the store, so one that
/// somebody set is never hidden. Opening the store touches nothing, so
/// this never prompts.
fn check_secret_store(
    store: Result<Box<dyn vapor_platform::SecretStore>, vapor_platform::SecretStoreError>,
    this_command: Option<&str>,
    service: Option<&[(String, String)]>,
) -> DoctorCheck {
    let row = store_row(store);
    let Some(job) = service else {
        return row;
    };
    let job_command = super::service::installed_secret_command(job);
    if job_command == this_command {
        return row;
    }
    // The program by its file name only: an argument can name a
    // secret file.
    let here = match this_command {
        Some(command) => vapor_platform::SecretStore::describe(
            &vapor_platform::CommandSecretStore::with_command(command),
        ),
        None => "the store of the OS".to_string(),
    };
    let mut there = super::service::secret_store_of_the_job(job);
    if there == here {
        there.push_str(" with other arguments");
    }
    let fix = if this_command.is_some() {
        "run `vapor service install` in this shell".to_string()
    } else {
        format!(
            "export the same {var} here, or run `{var}= vapor service install` to give the \
             service the store of the OS",
            var = constants::env::VAPOR_SECRETS_COMMAND
        )
    };
    DoctorCheck {
        status: DoctorCheckStatus::Warning,
        detail: format!(
            "{}; the installed service keeps its sign-ins in {there}, so a sign-in made in this \
             shell does not reach the daemon: {fix}",
            row.detail
        ),
        ..row
    }
}

/// The environment of the installed daemon job, on a host with a
/// service manager, when the job serves the runtime directory of this
/// process: each directory has a scope of its own in a store, so the
/// job of another one (a real install, seen from a dev checkout) says
/// nothing of this one.
#[cfg(any(target_os = "macos", target_os = "linux"))]
fn installed_daemon_environment(
    service: &Result<super::service::Service, String>,
) -> Option<Vec<(String, String)>> {
    use vapor_platform::ServiceInstaller;
    let jobs = service.as_ref().ok()?.jobs.as_ref().ok()?;
    // The job of another install reads as no job.
    jobs.daemon
        .installed_environment()
        .ok()
        .filter(|environment| !environment.is_empty())
}

/// The key `autoLaunch`, `None` when the file or the key cannot be read:
/// its default says nothing about what the user chose.
#[cfg(any(target_os = "macos", target_os = "linux", test))]
fn known_auto_launch(load: &vapor_shared::config::VaporConfigLoadResult) -> Option<bool> {
    let key = constants::config::KEY_AUTO_LAUNCH;
    (!load.unreadable && !load.invalid_keys.contains(&key)).then_some(load.config.auto_launch)
}

/// Whether `autoLaunch` and the jobs of this install agree, from the
/// service of this install.
#[cfg(any(target_os = "macos", target_os = "linux"))]
fn check_auto_launch(
    auto_launch: Option<bool>,
    service: &Result<super::service::Service, String>,
) -> DoctorCheck {
    let jobs = match service.as_ref().map(|service| &service.jobs) {
        Ok(Ok(jobs)) => jobs,
        Ok(Err(reason)) | Err(reason) => {
            return DoctorCheck {
                name: constants::doctor::CHECK_AUTO_LAUNCH.to_string(),
                status: DoctorCheckStatus::Warning,
                detail: reason.clone(),
            };
        }
    };
    match (jobs.daemon.owner(), jobs.supervisor.owner()) {
        (Ok(daemon), Ok(supervisor)) => auto_launch_row(auto_launch, &daemon, &supervisor),
        (Err(error), _) | (_, Err(error)) => DoctorCheck {
            name: constants::doctor::CHECK_AUTO_LAUNCH.to_string(),
            status: DoctorCheckStatus::Warning,
            detail: format!("the service manager gave no answer: {error}"),
        },
    }
}

/// The `auto-launch` row for the key and the owners of the two jobs.
/// Jobs of another install on this device are worth a look whatever
/// the key says.
#[cfg(any(target_os = "macos", target_os = "linux", test))]
fn auto_launch_row(
    auto_launch: Option<bool>,
    daemon: &vapor_lifecycle::JobOwner,
    supervisor: &vapor_lifecycle::JobOwner,
) -> DoctorCheck {
    let name = constants::doctor::CHECK_AUTO_LAUNCH.to_string();
    if let Some(reason) = [daemon, supervisor]
        .into_iter()
        .find_map(vapor_lifecycle::JobOwner::refusal)
    {
        return DoctorCheck {
            name,
            status: DoctorCheckStatus::Warning,
            detail: reason,
        };
    }
    let Some(auto_launch) = auto_launch else {
        return DoctorCheck {
            name,
            status: DoctorCheckStatus::Warning,
            detail: "vapor.json does not say whether Vapor starts at login: \
                     `autoLaunch` cannot be read"
                .to_string(),
        };
    };
    if !super::service::auto_launch_agrees(auto_launch, daemon, supervisor) {
        return DoctorCheck {
            name,
            status: DoctorCheckStatus::Warning,
            detail: super::service::disagreement(auto_launch).to_string(),
        };
    }
    DoctorCheck {
        name,
        status: DoctorCheckStatus::Ok,
        detail: if auto_launch {
            "on: the login job and the supervisor job are registered"
        } else {
            "off: no job of this install is registered"
        }
        .to_string(),
    }
}

/// The store of this process, by its name.
fn store_row(
    store: Result<Box<dyn vapor_platform::SecretStore>, vapor_platform::SecretStoreError>,
) -> DoctorCheck {
    let name = constants::doctor::CHECK_SECRET_STORE.to_string();
    match store {
        Ok(store) if store.is_persistent() => DoctorCheck {
            name,
            status: DoctorCheckStatus::Ok,
            detail: format!("{}; tokens persist across restarts", store.describe()),
        },
        Ok(_) => DoctorCheck {
            name,
            status: DoctorCheckStatus::Warning,
            detail: "store is not persistent; tokens are lost when the process exits".to_string(),
        },
        Err(error) => DoctorCheck {
            name,
            status: DoctorCheckStatus::Warning,
            detail: format!(
                "no native secret store on this OS ({error}); `vapor auth login` keeps tokens in memory only"
            ),
        },
    }
}

/// Which OAuth client a Google Drive sign-in would present. Names the
/// client id (public by design) so a build can be checked against the
/// console; never the secret.
fn check_gdrive_oauth_client(
    client: Option<vapor_providers::gdrive::oauth::ClientCredentials>,
) -> DoctorCheck {
    use vapor_providers::gdrive::oauth::ClientSource;
    let name = constants::doctor::CHECK_GDRIVE_OAUTH_CLIENT.to_string();
    match client {
        Some(client) => {
            let source = match client.source {
                ClientSource::BuiltIn => "built into this build".to_string(),
                ClientSource::Environment => format!(
                    "from {} (overrides any built-in client)",
                    constants::env::VAPOR_GDRIVE_CLIENT_ID
                ),
            };
            DoctorCheck {
                name,
                status: DoctorCheckStatus::Ok,
                detail: format!(
                    "{source}: {}{}",
                    client.client_id,
                    if client.client_secret.is_some() {
                        " (with a client secret)"
                    } else {
                        ""
                    }
                ),
            }
        }
        None => DoctorCheck {
            name,
            status: DoctorCheckStatus::Warning,
            detail: format!(
                "none: this build has no Google Drive OAuth client and {} is not set, so Google Drive sign-in is unavailable",
                constants::env::VAPOR_GDRIVE_CLIENT_ID
            ),
        },
    }
}

/// Where the daemon's throttle inputs would come from if started here.
fn check_throttle_inputs(override_value: Option<String>) -> DoctorCheck {
    let name = constants::doctor::CHECK_THROTTLE_INPUTS.to_string();
    let requested_static = override_value
        .as_deref()
        .map(str::trim)
        .is_some_and(|value| value == constants::engine::THROTTLE_INPUTS_STATIC);
    if requested_static {
        return DoctorCheck {
            name,
            status: DoctorCheckStatus::Ok,
            detail: format!(
                "pinned to neutral inputs by {}; the throttle will not see load, battery or user presence",
                constants::env::VAPOR_THROTTLE_INPUTS
            ),
        };
    }
    let scripted_file = override_value
        .as_deref()
        .map(str::trim)
        .and_then(|value| value.strip_prefix(constants::engine::THROTTLE_INPUTS_FILE_PREFIX))
        .filter(|path| !path.is_empty());
    if let Some(path) = scripted_file {
        return DoctorCheck {
            name,
            status: DoctorCheckStatus::Ok,
            detail: format!(
                "scripted by {}: every sample re-reads {path}; a missing file samples as neutral inputs",
                constants::env::VAPOR_THROTTLE_INPUTS
            ),
        };
    }
    if vapor_platform::NativePlatformMetricsSampler::has_native_sampling() {
        DoctorCheck {
            name,
            status: DoctorCheckStatus::Ok,
            detail: format!(
                "host signals: {}",
                vapor_platform::NativePlatformMetricsSampler::input_sources()
            ),
        }
    } else {
        DoctorCheck {
            name,
            status: DoctorCheckStatus::Warning,
            detail: "static placeholders on this OS; load, battery and thermal pressure will not throttle the daemon"
                .to_string(),
        }
    }
}

#[cfg(target_os = "macos")]
fn check_macos_launch_agent_plist(reached: &Result<(), String>) -> DoctorCheck {
    use std::path::PathBuf;
    let name = constants::doctor::CHECK_LAUNCH_AGENT.to_string();
    if let Err(reason) = reached {
        return DoctorCheck {
            name,
            status: DoctorCheckStatus::Warning,
            detail: reason.clone(),
        };
    }
    let Some(home) = std::env::var_os("HOME") else {
        return DoctorCheck {
            name,
            status: DoctorCheckStatus::Warning,
            detail: "HOME is not set; cannot locate LaunchAgent plist".to_string(),
        };
    };
    let plist_path = PathBuf::from(home)
        .join("Library/LaunchAgents")
        .join(format!("{}.plist", constants::service::DAEMON_LABEL));
    if plist_path.exists() {
        DoctorCheck {
            name,
            status: DoctorCheckStatus::Ok,
            detail: format!("found at {}", plist_path.display()),
        }
    } else {
        DoctorCheck {
            name,
            status: DoctorCheckStatus::Warning,
            detail: format!(
                "{} not found; run `vapor service install` to create it",
                plist_path.display()
            ),
        }
    }
}

/// The systemd user unit `vapor service install` writes on Linux.
#[cfg(target_os = "linux")]
fn check_linux_systemd_unit(reached: &Result<(), String>) -> DoctorCheck {
    use std::path::PathBuf;
    let name = constants::doctor::CHECK_SYSTEMD_UNIT.to_string();
    if let Err(reason) = reached {
        return DoctorCheck {
            name,
            status: DoctorCheckStatus::Warning,
            detail: reason.clone(),
        };
    }
    let config_home = std::env::var_os("XDG_CONFIG_HOME")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".config")));
    let Some(config_home) = config_home else {
        return DoctorCheck {
            name,
            status: DoctorCheckStatus::Warning,
            detail: "neither XDG_CONFIG_HOME nor HOME is set; cannot locate the systemd user unit"
                .to_string(),
        };
    };
    let unit_path = config_home
        .join("systemd/user")
        .join(format!("{}.service", constants::service::DAEMON_LABEL));
    if unit_path.exists() {
        DoctorCheck {
            name,
            status: DoctorCheckStatus::Ok,
            detail: format!("found at {}", unit_path.display()),
        }
    } else {
        DoctorCheck {
            name,
            status: DoctorCheckStatus::Warning,
            detail: format!(
                "{} not found; run `vapor service install` to create it",
                unit_path.display()
            ),
        }
    }
}

/// Whether the daemon keeps running after the last logout. systemd
/// ends the services of a user who has no session left, unless
/// lingering is on for that user. A desktop keeps a session open, and
/// with no unit installed there is no service to keep, so both get no
/// row. `enabled` is asked only where the row shows. Only systemd has
/// lingering: no other platform has the row.
#[cfg(any(target_os = "linux", test))]
fn check_linger(
    service_installed: bool,
    no_desktop: bool,
    enabled: &dyn Fn() -> Option<bool>,
) -> Option<DoctorCheck> {
    if !service_installed || !no_desktop {
        return None;
    }
    let (status, detail) = match enabled() {
        Some(true) => (
            DoctorCheckStatus::Ok,
            "on: the daemon keeps running after you log out",
        ),
        Some(false) => (
            DoctorCheckStatus::Warning,
            "off, and no desktop keeps a session open on this host: the daemon stops when you \
             log out. Turn it on: loginctl enable-linger $USER (with sudo if the system refuses)",
        ),
        None => (
            DoctorCheckStatus::Warning,
            "loginctl gave no answer, so Vapor cannot tell whether the daemon keeps running \
             after you log out. Look with: loginctl show-user $USER --property=Linger",
        ),
    };
    Some(DoctorCheck {
        name: constants::doctor::CHECK_LINGER.to_string(),
        status,
        detail: detail.to_string(),
    })
}

/// The test an install uses to turn lingering on with no question.
#[cfg(target_os = "linux")]
fn host_has_no_desktop() -> bool {
    super::service::linger_wanted_here(None)
}

#[cfg(target_os = "linux")]
fn lingering_of_this_user() -> Option<bool> {
    vapor_platform::linger_enabled()
}

fn is_writable(path: &Path) -> bool {
    let probe = path.join(".vapor-doctor-probe");
    match fs::write(&probe, b"vapor doctor write probe") {
        Ok(_) => {
            let _ = fs::remove_file(probe);
            true
        }
        Err(_) => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use tempfile::TempDir;

    fn load(contents: serde_json::Value) -> (TempDir, vapor_shared::config::VaporConfigLoadResult) {
        let temp = TempDir::new().expect("temp");
        let path = temp.path().join("vapor.json");
        fs::write(&path, contents.to_string()).expect("seed config");
        let load = vapor_shared::config::load_from(&path);
        (temp, load)
    }

    #[test]
    fn an_install_with_no_profile_is_told_which_command_sets_one_up() {
        let (_temp, load) = load(serde_json::json!({}));
        let checks = check_profiles(&load, None);
        assert_eq!(checks.len(), 1);
        assert_eq!(checks[0].name, "profiles");
        assert_eq!(checks[0].status, DoctorCheckStatus::Warning);
        assert!(checks[0].detail.contains("vapor init"));
    }

    #[test]
    fn each_profile_gets_a_check_of_its_roots_and_its_sign_in() {
        let temp = TempDir::new().expect("temp");
        let local = temp.path().join("local");
        let cloud = temp.path().join("cloud");
        fs::create_dir_all(&local).expect("local");
        fs::create_dir_all(&cloud).expect("cloud");
        let (_config, load) = load(serde_json::json!({
            "profiles": [
                { "id": "files", "localRoot": local, "cloudRoot": cloud },
                { "id": "drive", "provider": "gdrive", "localRoot": temp.path().join("d"),
                  "cloudRoot": "/Vapor" },
                { "id": "typo", "localRoot": local, "cloudRoot": cloud, "syncMode": "mirror" },
            ]
        }));
        let store = vapor_platform::InMemorySecretStore::new();
        let checks = check_profiles(&load, Some(&store));
        let by_name = |name: &str| {
            checks
                .iter()
                .find(|check| check.name == name)
                .unwrap_or_else(|| panic!("{name} in {checks:?}"))
        };
        let files = by_name("profile:files");
        assert_eq!(files.status, DoctorCheckStatus::Ok, "{}", files.detail);
        assert!(files.detail.contains("reads and writes"));
        assert!(
            fs::read_dir(&local).expect("list").next().is_none(),
            "the write probe leaves nothing behind"
        );
        let drive = by_name("profile:drive");
        assert_eq!(drive.status, DoctorCheckStatus::Warning);
        assert!(drive.detail.contains("vapor auth login --profile drive"));
        let typo = by_name("profile:typo");
        assert_eq!(typo.status, DoctorCheckStatus::Failure);
        assert!(typo.detail.contains("\"mirror\""), "{}", typo.detail);

        // A store that does not answer is not a profile that is signed
        // out: a new sign-in would not help.
        let unanswering = vapor_platform::CommandSecretStore::with_command("/nonexistent/keeper");
        let checks = check_profiles(&load, Some(&unanswering));
        let drive = checks
            .iter()
            .find(|check| check.name == "profile:drive")
            .expect("profile:drive");
        assert_eq!(drive.status, DoctorCheckStatus::Warning);
        assert!(
            drive
                .detail
                .starts_with("cannot tell whether the profile is signed in to Google Drive: "),
            "{}",
            drive.detail
        );
        assert!(
            !drive.detail.contains("vapor auth login"),
            "{}",
            drive.detail
        );
    }

    #[test]
    fn a_folder_that_macos_keeps_from_the_daemon_fails_the_check_of_its_profile() {
        let check = |id: &str, status, detail: &str| DoctorCheck {
            name: format!("profile:{id}"),
            status,
            detail: detail.to_string(),
        };
        let profile = |id: &str, by: Option<&str>| vapor_ipc::ProfileStatus {
            id: id.to_string(),
            run: vapor_ipc::StateReason {
                state: "error".to_string(),
                reason: "cannot read /Users/sam/Documents/Vapor: why".to_string(),
            },
            refused_folder: by.map(|by| vapor_ipc::RefusedFolder {
                path: "/Users/sam/Documents/Vapor".to_string(),
                by: by.to_string(),
            }),
            ..vapor_ipc::ProfileStatus::default()
        };
        let (ok, failure) = (DoctorCheckStatus::Ok, DoctorCheckStatus::Failure);
        let mut checks = [
            check("home", ok, "reads"),
            check("work", ok, "reads"),
            check("old", failure, "cannot run as configured"),
        ];
        take_refusals_of_the_daemon(
            &mut checks,
            &[
                profile("home", None),
                profile("work", Some("macos")),
                profile("old", Some("macos")),
                profile("gone", Some("macos")),
            ],
        );
        assert_eq!(checks[0], check("home", ok, "reads"));
        let says = "the daemon says: cannot read /Users/sam/Documents/Vapor: why";
        assert_eq!(checks[1], check("work", failure, says));
        assert_eq!(checks[2], check("old", failure, "cannot run as configured"));
    }

    #[cfg(unix)]
    #[test]
    fn a_root_that_cannot_be_read_names_what_to_change() {
        use std::os::unix::fs::PermissionsExt;
        let temp = TempDir::new().expect("temp");
        let local = temp.path().join("local");
        let cloud = temp.path().join("cloud");
        fs::create_dir_all(&local).expect("local");
        fs::create_dir_all(&cloud).expect("cloud");
        let (_config, load) = load(serde_json::json!({ "localRoot": local, "cloudRoot": cloud }));
        fs::set_permissions(&local, fs::Permissions::from_mode(0o000)).expect("lock");
        let readable_anyway = fs::read_dir(&local).is_ok();
        let checks = check_profiles(&load, None);
        fs::set_permissions(&local, fs::Permissions::from_mode(0o755)).expect("unlock");
        if readable_anyway {
            return;
        }
        let check = &checks[0];
        assert_eq!(
            check.name,
            format!("profile:{}", constants::profile::DEFAULT_PROFILE_ID)
        );
        assert_eq!(check.status, DoctorCheckStatus::Failure);
        assert!(
            check
                .detail
                .contains("permission denied; change the permissions of the folder"),
            "{}",
            check.detail
        );
    }

    #[test]
    fn vapor_dir_check_warns_when_missing() {
        let temp = TempDir::new().expect("temp");
        let missing = temp.path().join("missing");
        let check = check_vapor_directory(&missing);
        assert_eq!(check.status, DoctorCheckStatus::Warning);
    }

    #[test]
    fn vapor_dir_check_succeeds_when_writable_and_private() {
        let temp = TempDir::new().expect("temp");
        // tempfile sets a non-0o700 mode by default; tighten it so the
        // private-mode probe is happy on Unix. On non-Unix the helper
        // skips the probe.
        let private = temp.path().join("private");
        vapor_shared::runtime_paths::ensure_private_directory(&private)
            .expect("ensure private dir");
        let check = check_vapor_directory(&private);
        assert_eq!(check.status, DoctorCheckStatus::Ok);
    }

    #[cfg(unix)]
    #[test]
    fn vapor_dir_check_warns_when_permissions_are_loose() {
        use std::os::unix::fs::PermissionsExt;
        let temp = TempDir::new().expect("temp");
        let dir = temp.path().join("loose");
        fs::create_dir(&dir).expect("create dir");
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o755)).expect("set permissions");
        let check = check_vapor_directory(&dir);
        assert_eq!(check.status, DoctorCheckStatus::Warning);
        assert!(check.detail.contains("loose permissions"));
    }

    #[test]
    fn ipc_socket_check_is_ok_for_a_canonical_location() {
        let location = vapor_shared::runtime_paths::IpcSocketLocation {
            path: PathBuf::from("/Users/alex/.vapor/vapord.sock"),
            relocated_from: None,
        };
        let check = check_ipc_socket_path(&location);
        assert_eq!(check.status, DoctorCheckStatus::Ok);
        assert!(check.detail.contains("canonical"));
    }

    #[test]
    fn ipc_socket_check_warns_and_names_both_paths_when_relocated() {
        let location = vapor_shared::runtime_paths::IpcSocketLocation {
            path: PathBuf::from("/tmp/vapor-0123456789abcdef/vapord.sock"),
            relocated_from: Some(PathBuf::from("/very/deep/vapor/dir/vapord.sock")),
        };
        let check = check_ipc_socket_path(&location);
        assert_eq!(check.status, DoctorCheckStatus::Warning);
        assert!(
            check.detail.contains("/very/deep/vapor/dir/vapord.sock")
                && check
                    .detail
                    .contains("/tmp/vapor-0123456789abcdef/vapord.sock"),
            "detail must explain the rendezvous: {}",
            check.detail
        );
    }

    #[test]
    fn ipc_socket_check_fails_when_even_the_relocated_path_is_too_long() {
        let too_long = format!("/{}/vapord.sock", "t".repeat(120));
        let location = vapor_shared::runtime_paths::IpcSocketLocation {
            path: PathBuf::from(too_long),
            relocated_from: Some(PathBuf::from("/also/too/deep/vapord.sock")),
        };
        let check = check_ipc_socket_path(&location);
        assert_eq!(check.status, DoctorCheckStatus::Failure);
    }

    #[test]
    fn daemon_binary_check_names_the_source_or_fails() {
        let found = check_daemon_binary(Some(daemon_binary::DaemonBinary {
            path: PathBuf::from("/Applications/Vapor.app/Contents/MacOS/vapord"),
            source: daemon_binary::DaemonBinarySource::Bundled,
        }));
        assert_eq!(found.status, DoctorCheckStatus::Ok);
        assert!(found.detail.contains("bundled in the app"));
        let missing = check_daemon_binary(None);
        assert_eq!(missing.status, DoctorCheckStatus::Failure);
    }

    #[test]
    fn throttle_inputs_check_reports_the_static_override() {
        let pinned = check_throttle_inputs(Some(" static ".to_string()));
        assert_eq!(pinned.status, DoctorCheckStatus::Ok);
        assert!(pinned.detail.contains("pinned"));
        let host = check_throttle_inputs(None);
        assert!(!host.detail.contains("pinned"));
        let scripted = check_throttle_inputs(Some("file:/tmp/inputs.json".to_string()));
        assert_eq!(scripted.status, DoctorCheckStatus::Ok);
        assert!(scripted.detail.contains("/tmp/inputs.json"));
    }

    #[test]
    fn gdrive_client_check_names_the_source_and_never_the_secret() {
        use vapor_providers::gdrive::oauth::{ClientCredentials, ClientSource};
        let built_in = check_gdrive_oauth_client(Some(ClientCredentials {
            client_id: "123.apps.googleusercontent.com".to_string(),
            client_secret: Some("GOCSPX-hidden".to_string()),
            source: ClientSource::BuiltIn,
        }));
        assert_eq!(built_in.status, DoctorCheckStatus::Ok);
        assert!(built_in.detail.contains("built into this build"));
        assert!(built_in.detail.contains("123.apps.googleusercontent.com"));
        assert!(!built_in.detail.contains("GOCSPX-hidden"));

        let missing = check_gdrive_oauth_client(None);
        assert_eq!(missing.status, DoctorCheckStatus::Warning);
        assert!(
            missing
                .detail
                .contains(constants::env::VAPOR_GDRIVE_CLIENT_ID)
        );
    }

    #[test]
    fn lingering_is_named_only_where_the_daemon_would_stop_at_the_last_logout() {
        let never_asked = || -> Option<bool> { panic!("no row, so loginctl is not asked") };
        assert_eq!(
            check_linger(true, false, &never_asked),
            None,
            "a desktop keeps a session open"
        );
        assert_eq!(
            check_linger(false, true, &never_asked),
            None,
            "no service is installed, so there is nothing to keep running"
        );

        let on = check_linger(true, true, &|| Some(true)).expect("a row");
        assert_eq!(on.name, "linger");
        assert_eq!(on.status, DoctorCheckStatus::Ok);

        let off = check_linger(true, true, &|| Some(false)).expect("a row");
        assert_eq!(off.status, DoctorCheckStatus::Warning);
        assert!(
            off.detail.contains("stops when you log out")
                && off.detail.contains("loginctl enable-linger $USER"),
            "the row says what happens and what to do: {}",
            off.detail
        );

        let unknown = check_linger(true, true, &|| None).expect("a row");
        assert_eq!(unknown.status, DoctorCheckStatus::Warning);
        assert!(
            unknown.detail.contains("loginctl show-user"),
            "{}",
            unknown.detail
        );
    }

    #[test]
    fn the_lingering_row_has_the_shape_of_every_row() {
        let report = DoctorReport {
            checks: check_linger(true, true, &|| Some(false))
                .into_iter()
                .collect(),
        };
        assert_eq!(
            serde_json::to_value(report.render_json()).expect("serialize"),
            serde_json::json!({
                "checks": [{
                    "name": "linger",
                    "status": "warning",
                    "detail": "off, and no desktop keeps a session open on this host: the \
                               daemon stops when you log out. Turn it on: loginctl enable-linger \
                               $USER (with sudo if the system refuses)",
                }],
                "worstStatus": "warning",
            })
        );
        assert!(
            report
                .render_text()
                .starts_with("[WARN] linger: off, and no desktop")
        );
    }

    #[test]
    fn the_secret_store_row_names_the_store_in_use() {
        // The store of the OS, by the name it gives itself.
        let row = check_secret_store(Ok(Box::new(Persistent("login keychain"))), None, None);
        assert_eq!(row.name, "secret-store");
        assert_eq!(row.status, DoctorCheckStatus::Ok);
        assert_eq!(row.detail, "login keychain; tokens persist across restarts");

        // A program that the user named: its file name and the variable,
        // never its arguments.
        let command = vapor_platform::CommandSecretStore::with_command(
            "/opt/tools/vault-wrapper --token hvs.fixture",
        );
        let row = check_secret_store(Ok(Box::new(command)), None, None);
        assert_eq!(row.status, DoctorCheckStatus::Ok);
        assert_eq!(
            row.detail,
            "external command `vault-wrapper` (VAPOR_SECRETS_COMMAND); tokens persist across \
             restarts"
        );
        let rendered = serde_json::to_value(&row).expect("serialize");
        assert_eq!(rendered["name"], "secret-store");
        assert_eq!(rendered["status"], "ok");
        assert_eq!(rendered["detail"], row.detail);
        assert!(!rendered.to_string().contains("hvs.fixture"));

        // A store that keeps nothing past the process, and no store.
        let memory = check_secret_store(
            Ok(Box::new(vapor_platform::InMemorySecretStore::new())),
            None,
            None,
        );
        assert_eq!(memory.status, DoctorCheckStatus::Warning);
        let none = check_secret_store(
            Err(vapor_platform::SecretStoreError::Unsupported(
                "no store on this host",
            )),
            None,
            None,
        );
        assert_eq!(none.status, DoctorCheckStatus::Warning);
        assert!(none.detail.contains("no store on this host"));
    }

    /// The store of this shell against the store of the installed
    /// service: the row warns when they differ and names the fix, and
    /// it names a program by its file name only.
    #[test]
    fn the_secret_store_row_warns_when_the_service_keeps_another_store() {
        let shell = "/opt/tools/vault-wrapper --token-file /Users/sam/secret.txt";
        let store = || -> Result<Box<dyn vapor_platform::SecretStore>, _> {
            Ok(Box::new(vapor_platform::CommandSecretStore::with_command(
                shell,
            )))
        };
        let job = |command: Option<&str>| {
            let mut environment = vec![("VAPOR_DIR".to_string(), "/Users/sam/.vapor".to_string())];
            if let Some(command) = command {
                environment.push(("VAPOR_SECRETS_COMMAND".to_string(), command.to_string()));
            }
            environment
        };

        // The same store, or no service: nothing to say.
        let same = check_secret_store(store(), Some(shell), Some(&job(Some(shell))));
        assert_eq!(same.status, DoctorCheckStatus::Ok, "{}", same.detail);
        assert_eq!(
            check_secret_store(store(), Some(shell), None).status,
            DoctorCheckStatus::Ok
        );

        // A service with the store of the OS.
        let row = check_secret_store(store(), Some(shell), Some(&job(None)));
        assert_eq!(row.status, DoctorCheckStatus::Warning);
        assert!(
            row.detail
                .contains("the installed service keeps its sign-ins in the store of the OS"),
            "{}",
            row.detail
        );
        assert!(
            row.detail
                .contains("run `vapor service install` in this shell")
        );

        // A shell with the store of the OS, and a service with a program.
        let row = check_secret_store(
            Ok(Box::new(Persistent("login keychain"))),
            None,
            Some(&job(Some(shell))),
        );
        assert_eq!(row.status, DoctorCheckStatus::Warning);
        assert!(
            row.detail.contains("external command `vault-wrapper`"),
            "{}",
            row.detail
        );
        assert!(
            row.detail
                .contains("VAPOR_SECRETS_COMMAND= vapor service install")
        );

        // The same program with other arguments.
        let row = check_secret_store(
            store(),
            Some(shell),
            Some(&job(Some("/opt/tools/vault-wrapper --other"))),
        );
        assert!(
            row.detail.contains("with other arguments"),
            "{}",
            row.detail
        );

        // No argument of either command line is shown.
        for row in [
            check_secret_store(store(), Some(shell), Some(&job(None))),
            check_secret_store(
                store(),
                Some(shell),
                Some(&job(Some("/opt/tools/vault-wrapper --other"))),
            ),
        ] {
            assert!(!row.detail.contains("secret.txt"), "{}", row.detail);
            assert!(!row.detail.contains("--other"), "{}", row.detail);
        }
    }

    /// A store that only says what it is.
    struct Persistent(&'static str);

    impl vapor_platform::SecretStore for Persistent {
        fn get(&self, name: &str) -> Result<String, vapor_platform::SecretStoreError> {
            Err(vapor_platform::SecretStoreError::NotFound(name.to_string()))
        }
        fn set(&self, _name: &str, _value: &str) -> Result<(), vapor_platform::SecretStoreError> {
            Ok(())
        }
        fn delete(&self, _name: &str) -> Result<(), vapor_platform::SecretStoreError> {
            Ok(())
        }
        fn list(&self) -> Result<Vec<String>, vapor_platform::SecretStoreError> {
            Ok(Vec::new())
        }
        fn is_persistent(&self) -> bool {
            true
        }
        fn describe(&self) -> String {
            self.0.to_string()
        }
    }

    #[test]
    fn json_shape_carries_rows_and_the_aggregate_status() {
        let report = DoctorReport {
            checks: vec![
                DoctorCheck {
                    name: "a".to_string(),
                    status: DoctorCheckStatus::Ok,
                    detail: "fine".to_string(),
                },
                DoctorCheck {
                    name: "b".to_string(),
                    status: DoctorCheckStatus::Warning,
                    detail: "hmm".to_string(),
                },
            ],
        };
        let json = serde_json::to_value(report.render_json()).expect("serialize");
        assert_eq!(json["worstStatus"], "warning");
        assert_eq!(json["checks"][0]["name"], "a");
        assert_eq!(json["checks"][0]["status"], "ok");
        assert_eq!(json["checks"][1]["detail"], "hmm");
        assert_eq!(
            json.as_object().expect("object").keys().collect::<Vec<_>>(),
            vec!["checks", "worstStatus"]
        );
        assert!(report.render_text().contains("[WARN] b: hmm"));
    }

    #[test]
    fn report_worst_status_picks_failure_over_warning() {
        let report = DoctorReport {
            checks: vec![
                DoctorCheck {
                    name: "ok".to_string(),
                    status: DoctorCheckStatus::Ok,
                    detail: String::new(),
                },
                DoctorCheck {
                    name: "warn".to_string(),
                    status: DoctorCheckStatus::Warning,
                    detail: String::new(),
                },
                DoctorCheck {
                    name: "fail".to_string(),
                    status: DoctorCheckStatus::Failure,
                    detail: String::new(),
                },
            ],
        };
        assert_eq!(report.worst_status(), DoctorCheckStatus::Failure);
    }

    #[test]
    fn report_worst_status_warns_when_only_warnings_present() {
        let report = DoctorReport {
            checks: vec![
                DoctorCheck {
                    name: "ok".to_string(),
                    status: DoctorCheckStatus::Ok,
                    detail: String::new(),
                },
                DoctorCheck {
                    name: "warn".to_string(),
                    status: DoctorCheckStatus::Warning,
                    detail: String::new(),
                },
            ],
        };
        assert_eq!(report.worst_status(), DoctorCheckStatus::Warning);
    }

    #[test]
    fn report_worst_status_ok_when_all_pass() {
        let report = DoctorReport {
            checks: vec![DoctorCheck {
                name: "ok".to_string(),
                status: DoctorCheckStatus::Ok,
                detail: String::new(),
            }],
        };
        assert_eq!(report.worst_status(), DoctorCheckStatus::Ok);
    }

    #[test]
    fn the_auto_launch_row_says_whether_the_key_and_the_jobs_agree() {
        use vapor_lifecycle::JobOwner;
        let (this, nobody) = (JobOwner::ThisInstall, JobOwner::Nobody);
        let row = |key, daemon: &JobOwner, supervisor: &JobOwner| {
            let row = auto_launch_row(Some(key), daemon, supervisor);
            assert_eq!(row.name, "auto-launch");
            (row.status, row.detail)
        };
        assert_eq!(row(true, &this, &this).0, DoctorCheckStatus::Ok);
        assert_eq!(row(false, &nobody, &nobody).0, DoctorCheckStatus::Ok);
        let (status, detail) = row(true, &this, &nobody);
        assert_eq!(status, DoctorCheckStatus::Warning);
        assert!(detail.contains("`vapor service install`"), "{detail}");
        let (status, detail) = row(false, &this, &this);
        assert_eq!(status, DoctorCheckStatus::Warning);
        assert!(
            detail.contains("`vapor config set autoLaunch false`"),
            "{detail}"
        );
        // The jobs of another install, whatever the key.
        let other = JobOwner::OtherInstall(PathBuf::from("/home/ada/.vapor"));
        let (status, detail) = row(false, &other, &other);
        assert_eq!(status, DoctorCheckStatus::Warning);
        assert!(
            detail.contains("the install at /home/ada/.vapor"),
            "{detail}"
        );
    }

    /// The default of a key that nobody can read is no reason to tell the
    /// user to install the jobs.
    #[test]
    fn the_auto_launch_row_guesses_nothing_about_a_key_it_cannot_read() {
        use vapor_lifecycle::JobOwner;
        let temp = tempfile::TempDir::new().expect("temp");
        let path = temp.path().join("vapor.json");
        for (text, known) in [
            ("{ \"autoLaunch\": fal", None),
            ("{ \"autoLaunch\": \"no\" }", None),
            (
                "{ \"autoLaunch\": false, \"useGitignore\": \"no\" }",
                Some(false),
            ),
            ("{}", Some(true)),
        ] {
            std::fs::write(&path, text).expect("write");
            let load = vapor_shared::config::load_from(&path);
            assert_eq!(known_auto_launch(&load), known, "{text}");
        }
        let row = auto_launch_row(None, &JobOwner::Nobody, &JobOwner::Nobody);
        assert_eq!(row.status, DoctorCheckStatus::Warning);
        assert!(row.detail.contains("cannot be read"), "{}", row.detail);
        assert!(!row.detail.contains("vapor service install"));
    }
}
