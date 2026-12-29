//! Full daemon-process composition, shared by the `vapord` binary and
//! `vapor run`.
//!
//! One place owns the startup order so the two entry points can never
//! drift: shutdown signal handlers → singleton lock → configuration →
//! durable state DB → runtime (with the platform metrics sampler) →
//! IPC control channel → tick loop. The returned error type is coarse
//! by design: callers log it and exit non-zero.

use std::error::Error;
use std::fmt::{self, Display};
use std::sync::Arc;

use vapor_ipc::Service;
use vapor_platform::{
    AppMessages, NativeAppMessages, NativeProcessSupervisor, ProcessSupervisor, Topic,
};
use vapor_shared::config::{self, VaporConfigLoadResult};

use crate::clock::system_clock;
use crate::ipc_server;
use crate::ipc_service::{DaemonIpcService, DaemonStatusSnapshot};
use crate::logging;
use crate::metrics::NativePlatformMetricsSampler;
use crate::multi_runtime::MultiProfileRuntime;
use crate::path_filter::EventPathFilterOptions;
use crate::runtime::{self, DaemonRuntimeError};
use crate::runtime_control::RuntimeControl;
use crate::singleton::{SingletonLock, SingletonLockError};
use crate::state_db::StateDbError;

#[derive(Debug)]
pub enum BootstrapError {
    /// Another daemon already serves this `vapor_dir`, or a `vapor`
    /// command holds its lock for a moment.
    AlreadyRunning(SingletonLockError),
    Lock(SingletonLockError),
    StateDb(StateDbError),
    Runtime(DaemonRuntimeError),
}

impl Display for BootstrapError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::AlreadyRunning(error) => write!(
                f,
                "a daemon is already running, or a vapor command holds its lock for a moment: {error}"
            ),
            Self::Lock(error) => write!(f, "failed to acquire daemon lock: {error}"),
            Self::StateDb(error) => write!(f, "failed to open durable state DB: {error}"),
            Self::Runtime(error) => write!(f, "daemon runtime error: {error:?}"),
        }
    }
}

impl Error for BootstrapError {}

impl From<StateDbError> for BootstrapError {
    fn from(error: StateDbError) -> Self {
        Self::StateDb(error)
    }
}

impl From<DaemonRuntimeError> for BootstrapError {
    fn from(error: DaemonRuntimeError) -> Self {
        Self::Runtime(error)
    }
}

/// Runs a complete daemon process in the current thread until a shutdown
/// signal arrives (or the runtime fails terminally).
pub fn run_daemon() -> Result<(), BootstrapError> {
    install_shutdown_signal_handlers();
    // No person is at the daemon to answer a secret program that waits.
    vapor_platform::secrets::limit_secret_commands();

    // Exactly one daemon per vapor_dir: a second instance would race the
    // first on the durable queue and steal its IPC socket.
    let _singleton_lock = match SingletonLock::acquire_for_current_vapor_dir() {
        Ok(lock) => lock,
        Err(error @ SingletonLockError::AlreadyRunning(_)) => {
            return Err(BootstrapError::AlreadyRunning(error));
        }
        Err(error) => return Err(BootstrapError::Lock(error)),
    };

    // Bound the service-manager stdout/stderr redirect files across
    // restarts (the structured log rotates itself as it grows).
    let logs_directory = vapor_shared::runtime_paths::logs_directory();
    for redirect in [
        vapor_shared::constants::runtime::DAEMON_STDOUT_LOG_FILE_NAME,
        vapor_shared::constants::runtime::DAEMON_STDERR_LOG_FILE_NAME,
    ] {
        vapor_shared::logging::trim_redirect_log_if_oversized(&logs_directory.join(redirect));
    }

    // A daemon that was killed left the copies that a person opened.
    let copies = crate::trash_copies::TrashCopies::in_the_runtime_directory();
    copies.remove_all();

    // Persisted configuration reaches the runtime here; no environment
    // variable overrides a key (README Configuration).
    let config_path = vapor_shared::runtime_paths::vapor_directory()
        .join(vapor_shared::constants::runtime::CONFIGURATION_FILE_NAME);
    // The stamp comes before the read, so a write in between costs one
    // more read at the first poll and is never taken for the loaded file.
    let loaded_stamp = crate::config_reload::file_stamp(&config_path);
    let load = config::load_from(&config_path);
    // The profiles come from what the file says. A file that cannot be
    // read, or that names no sync scope, gives none: the daemon stays
    // up, syncs nothing, creates no folder, and status says what to do.
    let profile_set = crate::profiles::resolve_profile_set(&load);
    let VaporConfigLoadResult {
        config,
        load_issue,
        unreadable,
        ..
    } = load;
    match (&load_issue, unreadable) {
        (Some(issue), true) => logging::error(
            "vapor.json cannot be read; no profile is composed until it is fixed",
            &[("issue", issue.clone())],
        ),
        (Some(issue), false) => logging::warning(
            "vapor.json has a problem; what Vapor can read of it applies",
            &[("issue", issue.clone())],
        ),
        (None, _) => {}
    }
    if profile_set.is_unconfigured() {
        logging::info(
            "No sync profile is set up yet; the daemon syncs nothing until `vapor init`",
            &[],
        );
    }
    for problem in &profile_set.problems {
        logging::error("Configuration problem", &[("problem", problem.clone())]);
    }

    // Where the sign-ins are kept: the store of the OS, or the program
    // that `VAPOR_SECRETS_COMMAND` names. Said at every start, so a
    // store that somebody set is never hidden. The line names the
    // store and nothing of what it holds.
    match vapor_platform::open_store(vapor_platform::SecretAccess::Background) {
        Ok(store) => logging::info(
            "Sign-ins are kept in this store",
            &[("store", store.describe())],
        ),
        Err(error) => logging::info(
            "This host has no store for a sign-in; a profile that needs one cannot keep it",
            &[("reason", error.to_string())],
        ),
    }

    // Stable device identifier: persisted at first run, never
    // silently regenerated. A write failure degrades to an ephemeral id
    // for this run rather than blocking the daemon.
    let (device_id, stored) = match vapor_shared::device_id::resolve_or_persist(&config_path) {
        Ok(device_id) => (device_id, true),
        Err(error) => {
            logging::warning(
                "Could not persist device id; using an ephemeral one for this run",
                &[("error", error.to_string())],
            );
            (vapor_shared::device_id::derive_device_id(), false)
        }
    };
    vapor_shared::device_id::use_for_process(&device_id, stored);

    // One runtime per enabled profile over a shared workgate and
    // deduplicated watchers. A configuration with roots at the top
    // level and no `profiles` array runs one profile, `main`.
    let crate::profiles::ProfileSet {
        profiles,
        problems: config_problems,
        ..
    } = profile_set;
    let filter_options = EventPathFilterOptions::from_config(&config);
    let inputs_source = throttle_inputs_source();
    let static_inputs = matches!(inputs_source, ThrottleInputsSource::Static);
    // Fixed inputs replace the idle source of the host, and a host with
    // no native sampling reads no input, so nothing reads the setting
    // then.
    let reads_host_inputs = matches!(inputs_source, ThrottleInputsSource::Host)
        && NativePlatformMetricsSampler::has_native_sampling();
    let user_activity = Arc::new(if reads_host_inputs {
        vapor_platform::SharedUserActivity::for_current_host(config.user_activity)
    } else {
        vapor_platform::SharedUserActivity::unread(config.user_activity)
    });
    let metrics_sampler: Arc<dyn crate::metrics::MetricsSampler> = if static_inputs {
        logging::info(
            "Throttle inputs are static by request: neutral defaults and zero idle time",
            &[(
                "env",
                vapor_shared::constants::env::VAPOR_THROTTLE_INPUTS.to_string(),
            )],
        );
        Arc::new(crate::metrics::StaticMetricsSampler::default())
    } else if let ThrottleInputsSource::File(path) = &inputs_source {
        logging::info(
            "Throttle inputs are read from a file on every sample",
            &[("path", path.display().to_string())],
        );
        Arc::new(crate::metrics::FileMetricsSampler::new(path.clone()))
    } else if NativePlatformMetricsSampler::has_native_sampling() {
        logging::info(
            "Throttle inputs come from the host",
            &[
                (
                    "inputs",
                    NativePlatformMetricsSampler::input_sources().to_string(),
                ),
                (
                    "user_activity",
                    config.user_activity.as_config_value().to_string(),
                ),
                ("user_activity_effect", user_activity.effect().to_string()),
            ],
        );
        Arc::new(NativePlatformMetricsSampler::for_current_host_with(
            user_activity.clone(),
        ))
    } else {
        logging::warning(
            "Throttle inputs are static placeholders on this OS: battery, thermal and CPU \
             pressure will not throttle the daemon, and idle boost stays off",
            &[],
        );
        Arc::new(NativePlatformMetricsSampler::for_current_host_with(
            user_activity.clone(),
        ))
    };

    let budget_config = crate::resource_budget::EffectiveBudgetConfig::resolve(&config);
    let mut runtime = MultiProfileRuntime::start(
        profiles,
        filter_options,
        metrics_sampler,
        system_clock(),
        vapor_shared::device_id::DeviceId {
            id: &device_id,
            stored,
        },
        true,
        budget_config,
    )?;
    // Production daemons run provider I/O on worker threads so network
    // RTT never stalls the tick loop; tests keep the inline mode for
    // deterministic single-threaded ticks.
    runtime.enable_transfer_workers();
    runtime.collect_statistics();
    runtime.set_config_problems(config_problems);
    runtime.watch_config(&config_path, config.clone(), loaded_stamp);
    runtime.share_user_activity(
        user_activity.clone(),
        Arc::new(vapor_platform::NativeIdleNotifier::for_current_host_with(
            user_activity,
        )),
    );
    runtime.keep_awake_for_files(Arc::new(vapor_platform::NativeKeepAwake), config.keep_awake);
    runtime.run_first_syncs_fast(config.fast_first_sync);
    match &inputs_source {
        ThrottleInputsSource::Static => {
            runtime.set_idle_notifier(Arc::new(vapor_platform::ManualIdleNotifier::new(
                std::time::Duration::ZERO,
            )));
            // Static inputs measure nothing, the link included: a
            // harness gets the same transfer rate on every host.
            runtime.pin_link_capacity_kbps(
                vapor_shared::constants::engine::STATIC_INPUTS_LINK_CAPACITY_KBPS,
            );
        }
        ThrottleInputsSource::File(path) => {
            runtime.set_idle_notifier(Arc::new(crate::metrics::FileIdleNotifier::new(
                path.clone(),
            )));
            // A link speed in the file is what the link carries: a cloud
            // folder on a disk would measure the disk.
            let link = crate::metrics::ThrottleInputsFile::read(path)
                .and_then(|document| document.inputs.link_speed_kbps);
            if let Some(kbps) = link {
                runtime.pin_link_capacity_kbps(kbps);
            }
        }
        ThrottleInputsSource::Host => {}
    }

    log_started(&runtime);

    // Spawn the IPC server so other Vapor surfaces (`vapor status`, the
    // macOS app) can query and control the running daemon. The handle is
    // kept alive for the duration of the runtime loop; its Drop removes
    // the socket file.
    let initial_snapshot = DaemonStatusSnapshot {
        run_state: vapor_shared::RunState::Starting.wire_name().to_string(),
        throttle_state: vapor_shared::ThrottleState::Light,
        provider: config.provider.clone(),
        throttle_reason: "starting up".to_string(),
        ..DaemonStatusSnapshot::default()
    };
    let runtime_control = Arc::new(RuntimeControl::new());
    runtime.attach_control(runtime_control.clone());
    runtime.set_timeline_limit(config.timeline_limit);
    runtime.configure_trash(crate::trash::TrashSettings::resolve(&config));
    let ipc_service = Arc::new(
        DaemonIpcService::with_timeline(initial_snapshot, runtime_control, runtime.timeline())
            .with_statistics(runtime.statistics()),
    );
    runtime.attach_status_publisher(ipc_service.clone());
    let ipc_handle = match ipc_server::spawn(ipc_service as Arc<dyn Service>) {
        Ok(handle) => Some(handle),
        Err(error) => {
            logging::warning(
                "Failed to start IPC server; daemon will run without status endpoint",
                &[("error", error.to_string())],
            );
            None
        }
    };
    if let Some(handle) = &ipc_handle {
        logging::info(
            "Started IPC server",
            &[("socket_path", handle.socket_path().display().to_string())],
        );
    }

    // After the server: an app that hears the first message can ask.
    let app_messages = Arc::new(NativeAppMessages::for_install(
        &vapor_shared::runtime_paths::install_tag(),
    ));
    runtime.attach_change_messages(app_messages.clone());

    let messages_at_the_limit = app_messages.clone();
    let result = runtime.run_forever();
    copies.remove_all();

    // The loop flushed what the watcher reported, and the queue is
    // durable. What is left is the end of the worker threads, and a
    // worker inside a call that never returns would hold the process
    // for good: it would keep its job, answer nobody, and sync nothing.
    // So the wait has a limit, and the process ends without the worker.
    let (workers_done, limit) = std::sync::mpsc::channel::<()>();
    let _ = std::thread::Builder::new()
        .name("vapor-shutdown-limit".to_string())
        .spawn(move || {
            let wait = std::time::Duration::from_secs(
                vapor_shared::constants::service::SHUTDOWN_JOIN_LIMIT_SECONDS,
            );
            if limit.recv_timeout(wait) == Err(std::sync::mpsc::RecvTimeoutError::Timeout) {
                logging::warning(
                    "The daemon did not end within the shutdown limit; exiting without what still runs",
                    &[
                        ("limit_seconds", wait.as_secs().to_string()),
                        ("still_runs", vapor_shared::waits::text()),
                    ],
                );
                let _ = messages_at_the_limit.send(Topic::State);
                std::process::exit(0);
            }
        });

    // Drop the IPC handle explicitly so the socket file is removed on
    // clean shutdown even if drop order is later modified.
    drop(ipc_handle);
    runtime.end();
    drop(workers_done);
    // The last act, so that an app that reads now finds no daemon. A
    // message that does not go out leaves the change to its timer.
    let _ = app_messages.send(Topic::State);

    result.map_err(BootstrapError::from)
}

fn install_shutdown_signal_handlers() {
    // Shutdown signals route through `core/platform`'s
    // `ProcessSupervisor`. The macOS / Linux native impl uses
    // `signal-hook` to translate `SIGTERM` / `SIGINT` into a flag-flip
    // on `runtime::SHUTDOWN_REQUESTED`; the Windows native impl
    // returns `Unsupported` until its bridge lands.
    let supervisor = NativeProcessSupervisor::new();
    if let Err(error) = supervisor.register_shutdown_handler(runtime::request_shutdown) {
        logging::warning(
            "Failed to register process supervisor shutdown handler",
            &[("error", error.to_string())],
        );
    }
}

fn log_started(runtime: &MultiProfileRuntime) {
    let profile_summary = runtime
        .profile_summaries()
        .iter()
        .map(|profile| {
            format!(
                "{}({}, {})",
                profile.id,
                profile.provider_kind,
                profile.sync_mode.as_config_value()
            )
        })
        .collect::<Vec<_>>()
        .join(", ");
    logging::info(
        "vapord started",
        &[
            ("version", crate::build_info::VERSION.to_string()),
            (
                "git_commit",
                crate::build_info::GIT_COMMIT_SHORT.to_string(),
            ),
            ("profile_count", runtime.profile_count().to_string()),
            ("profiles", profile_summary),
        ],
    );
}

enum ThrottleInputsSource {
    Host,
    Static,
    File(std::path::PathBuf),
}

/// `VAPOR_THROTTLE_INPUTS=static` pins the throttle to neutral inputs;
/// `file:<path>` re-reads a JSON document every sample. Any other value
/// (or none) reads the host. An unknown value is logged and treated as
/// `host` so a typo never silently disables sampling.
fn throttle_inputs_source() -> ThrottleInputsSource {
    use vapor_shared::constants::{engine, env};
    let Ok(value) = std::env::var(env::VAPOR_THROTTLE_INPUTS) else {
        return ThrottleInputsSource::Host;
    };
    let trimmed = value.trim();
    if trimmed == engine::THROTTLE_INPUTS_STATIC {
        return ThrottleInputsSource::Static;
    }
    if trimmed.is_empty() || trimmed == engine::THROTTLE_INPUTS_HOST {
        return ThrottleInputsSource::Host;
    }
    if let Some(path) = trimmed.strip_prefix(engine::THROTTLE_INPUTS_FILE_PREFIX)
        && !path.is_empty()
    {
        return ThrottleInputsSource::File(std::path::PathBuf::from(path));
    }
    logging::warning(
        "Unknown throttle-input source; reading the host instead",
        &[
            ("env", env::VAPOR_THROTTLE_INPUTS.to_string()),
            ("value", value),
        ],
    );
    ThrottleInputsSource::Host
}
