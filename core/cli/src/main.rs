// `PathBuf`, `Instant`, `ServiceCommand`, and the `service` command module
// are only referenced by the service-install wiring below, which exists where a native service
// manager does (launchd, systemd); they are unused on the Windows build that
// CI compiles under `-D warnings`.
#[cfg(any(target_os = "macos", target_os = "linux"))]
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Duration;
#[cfg(any(target_os = "macos", target_os = "linux"))]
use std::time::Instant;

use clap::{Parser, Subcommand};
use vapor_cli::RunOptions;
#[cfg(any(target_os = "macos", target_os = "linux"))]
use vapor_cli::ServiceCommand;
#[cfg(any(target_os = "macos", target_os = "linux"))]
use vapor_cli::commands::service as service_cmd;
use vapor_cli::{
    commands::{
        auth as auth_cmd, check as check_cmd, cloud as cloud_cmd, config as config_cmd,
        decisions as decisions_cmd, doctor as doctor_cmd, folders as folders_cmd, init as init_cmd,
        ipc as ipc_cmd, link as link_cmd, profiles as profiles_cmd, providers as providers_cmd,
        refusal, run as run_cmd, stats as stats_cmd, trash as trash_cmd,
        uninstall as uninstall_cmd, values,
    },
    resolve_configuration_path,
};
use vapor_daemon::cloud_look::{CloudAnswer, CloudRefusal, CloudRequest, Spelling};

#[derive(Parser, Debug)]
#[command(
    name = "vapor",
    // Include the git commit so `vapor --version` matches `vapor version`
    // and `vapord --version` (clap prepends the binary name).
    version = vapor_daemon::build_info::VERSION_WITH_COMMIT,
    about = "Keep a folder on this device in sync with a folder in the cloud.",
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand, Debug)]
enum Command {
    /// Set Vapor up on this device: the sign-in, the folders to sync,
    /// and the background service. A terminal asks for each answer and
    /// then whether to start; with no terminal every answer is an
    /// option. Run it again at any time: it does only what is left.
    Init {
        /// The name to show (default: the id of the profile).
        #[arg(long, value_name = "NAME")]
        name: Option<String>,
        /// The cloud provider: `filesystem` or `gdrive`.
        #[arg(long, value_name = "PROVIDER")]
        provider: Option<String>,
        /// The folder on this device. Needed when no terminal can ask
        /// for it.
        #[arg(long, value_name = "PATH")]
        local: Option<String>,
        /// The folder in the cloud. Needed when no terminal can ask
        /// for it.
        #[arg(long, value_name = "PATH")]
        cloud: Option<String>,
        /// `two-way` (the default), `pull-only`, or `push-only`. A
        /// one-way mode overwrites and removes files on one side, and
        /// needs a confirmation before it runs.
        #[arg(long, value_name = "MODE")]
        mode: Option<String>,
        /// Read the sign-in token from stdin instead of opening the
        /// browser: `--token -`. A token is never taken from the
        /// command line.
        #[arg(long, value_name = "-")]
        token: Option<String>,
        /// Read the name, the provider, the folders, and the mode from
        /// stdin, as one JSON object with the names of the options.
        #[arg(long, conflicts_with = "token")]
        stdin: bool,
        /// Whether Vapor starts at login and runs in the background
        /// (`on` when left out with no terminal). `off` records the
        /// answer, removes the service when one is registered, and
        /// stops its daemon.
        #[arg(long, value_name = "on|off")]
        auto_launch: Option<Switch>,
        /// Lingering keeps the daemon running after the last logout.
        /// Vapor turns it on where no desktop keeps a session open;
        /// `off` leaves the setting alone, `on` sets it on a desktop too.
        #[cfg(target_os = "linux")]
        #[arg(long, value_name = "on|off")]
        linger: Option<Switch>,
        /// Print JSON. Never asks a question.
        #[arg(long)]
        json: bool,
    },
    /// Show what the daemon is doing and why.
    Status {
        /// Print JSON.
        #[arg(long)]
        json: bool,
    },
    /// Pause syncing. Changes are still recorded and sync on resume.
    Pause {
        /// Pause this profile only. Without it, every profile pauses.
        #[arg(long)]
        profile: Option<String>,
        /// Print JSON.
        #[arg(long)]
        json: bool,
    },
    /// Resume syncing.
    Resume {
        /// Resume this profile only. Without it, every profile resumes.
        #[arg(long)]
        profile: Option<String>,
        /// Print JSON.
        #[arg(long)]
        json: bool,
    },
    /// Compare both folders now and sync the differences, without
    /// waiting for the device to go idle.
    Reconcile {
        /// Compare the folders of this profile only. Without it, every
        /// profile compares its folders.
        #[arg(long)]
        profile: Option<String>,
        /// Print JSON.
        #[arg(long)]
        json: bool,
    },
    /// List and answer the questions Vapor asks: conflicts (a file
    /// changed in more than one place) and irreversible actions it will
    /// not take on its own. Works with or without a running daemon.
    Decisions {
        #[command(subcommand)]
        action: DecisionsAction,
    },
    /// The files Vapor removed from this device, kept for a while so
    /// they can be restored. Works with or without a running daemon.
    Trash {
        #[command(subcommand)]
        action: TrashAction,
    },
    /// Set up, list, and remove sync profiles. A profile is one folder
    /// on this device kept in sync with one folder in the cloud.
    Profiles {
        #[command(subcommand)]
        action: ProfilesAction,
    },
    /// Look at the folders of a cloud, to choose the cloud folder of a
    /// profile.
    Folders {
        #[command(subcommand)]
        action: FoldersAction,
    },
    /// List the files and folders that do not sync: those that the
    /// ignore rules keep out, each with its rule, and the folders on
    /// another disk inside a sync folder. Names each ignore file and
    /// folder that Vapor cannot read, where nothing syncs until it can.
    /// Works with or without a running daemon; a disk inside a cloud
    /// folder shows only while the daemon runs.
    Ignored {
        /// Only this profile (default: every profile).
        #[arg(long, value_name = "ID")]
        profile: Option<String>,
        /// Print JSON.
        #[arg(long)]
        json: bool,
    },
    /// List the files that cannot sync, each with the reason: those that
    /// Vapor tries again later, those that wait until Vapor can read the
    /// ignore rules of their folder, and those that failed and that Vapor
    /// stopped trying. A change of the file, or `vapor reconcile`, starts
    /// a new try. Names each profile whose sync waits as a whole too.
    /// Works with or without a running daemon; such a profile shows only
    /// while the daemon runs.
    Blocked {
        /// Only this profile (default: every enabled profile).
        #[arg(long, value_name = "ID")]
        profile: Option<String>,
        /// Print JSON.
        #[arg(long)]
        json: bool,
    },
    /// Read or change a setting in vapor.json.
    Config {
        #[command(subcommand)]
        action: ConfigAction,
    },
    /// Sign a profile in to its cloud provider, or out.
    Auth {
        #[command(subcommand)]
        action: AuthAction,
    },
    /// List the cloud providers, and whether this build can use each.
    Providers {
        /// Print JSON.
        #[arg(long)]
        json: bool,
    },
    /// Install, start, stop, and supervise the background daemon, as a
    /// service of this user.
    Service {
        #[command(subcommand)]
        action: ServiceAction,
    },
    /// Show recent daemon activity: what happened, and each file that
    /// synced.
    Timeline {
        /// Show only the files that synced.
        #[arg(long, conflicts_with = "events")]
        files: bool,
        /// Show only the other events.
        #[arg(long)]
        events: bool,
        /// Show only what came after an earlier answer: the `cursor` of its
        /// JSON. The new one says with `continues` whether it does.
        #[arg(long, value_name = "CURSOR")]
        after: Option<String>,
        /// Print JSON.
        #[arg(long)]
        json: bool,
    },
    /// Show how well Vapor works: how fast files sync, what it costs, and
    /// what slowed it down. Numbers only, with no name of a file or a folder.
    Stats {
        /// The time to look at.
        #[arg(long, value_enum, default_value = "today")]
        range: StatsRange,
        /// Count only the profile with this id.
        #[arg(long, value_name = "ID")]
        profile: Option<String>,
        /// Print JSON.
        #[arg(long)]
        json: bool,
        /// With --json, print the numbers behind the answers too.
        #[arg(long, requires = "json")]
        full: bool,
        /// Print a longer text to share when asking for help.
        #[arg(long, conflicts_with = "json")]
        text: bool,
        /// Write everything to a file to share (default: a new file in the
        /// current folder).
        #[arg(
            long,
            value_name = "FILE",
            num_args = 0..=1,
            conflicts_with_all = ["json", "text", "range", "profile"]
        )]
        export: Option<Option<std::path::PathBuf>>,
    },
    /// List queued and in-flight work, with the reason each item waits.
    Diagnostics {
        /// Print JSON.
        #[arg(long)]
        json: bool,
    },
    /// Print the daemon log.
    Logs {
        /// Print only the last N lines.
        #[arg(long, value_name = "N")]
        tail: Option<usize>,
    },
    /// Check that this device can run Vapor, and say what to fix.
    Doctor {
        /// Print JSON.
        #[arg(long)]
        json: bool,
    },
    /// Write a support report (settings, logs, and the daemon's live
    /// state) to share when asking for help.
    Report {
        /// Directory to write the report under (default
        /// `<vapor_dir>/reports`, which keeps the five newest).
        #[arg(long, value_name = "DIR")]
        output: Option<std::path::PathBuf>,
        /// Keep folder paths and file names as they are. Without this
        /// the report replaces each name by a code, so it can be shared.
        #[arg(long)]
        keep_paths: bool,
        /// Print JSON.
        #[arg(long)]
        json: bool,
    },
    /// Run the daemon in this terminal, for a server or for debugging.
    /// The service starts it on its own otherwise.
    Run {
        // Always foreground; hidden so it does not suggest a background
        // mode. Still parses (the e2e harness passes it).
        #[arg(long, hide = true)]
        foreground: bool,
    },
    /// Remove Vapor from this device: the background jobs, the
    /// sign-ins, the settings, the sync state, the logs, the app, and
    /// this command. Every synced folder stays with its files. The trash
    /// stays too, so nothing in it is lost. With `VAPOR_DIR` set to
    /// another runtime directory, only that directory goes, with its
    /// sign-ins and its jobs.
    Uninstall {
        /// Remove the trash of this device too. Its files cannot be
        /// restored after that. The trash that Vapor keeps in a cloud
        /// folder on a disk stays.
        #[arg(long)]
        empty_trash: bool,
        /// Show what would go and what would stay, and change nothing.
        #[arg(long)]
        dry_run: bool,
        /// Skip the confirmation question. The question for the
        /// administrator password stays.
        #[arg(long)]
        yes: bool,
        /// Ask for the administrator password in a dialog of macOS, for
        /// a caller with no terminal.
        #[cfg(target_os = "macos")]
        #[arg(long)]
        dialog: bool,
        /// Print JSON. Needs `--yes` or `--dry-run`.
        #[arg(long)]
        json: bool,
    },
    /// Print the version and the git commit.
    Version,
}

#[derive(Subcommand, Debug)]
enum DecisionsAction {
    /// List the open decisions of every profile.
    List {
        /// Include answered decisions.
        #[arg(long)]
        all: bool,
        /// Print JSON.
        #[arg(long)]
        json: bool,
    },
    /// Show one decision with its question, options, and evidence.
    Show {
        id: i64,
        /// The profile the id belongs to; needed only when several
        /// profiles have a decision with this id.
        #[arg(long, value_name = "ID")]
        profile: Option<String>,
        /// Print JSON.
        #[arg(long)]
        json: bool,
    },
    /// Answer a decision. A conflict is resolved at once; anything else
    /// is applied by the daemon on its next tick, or at its next start.
    Resolve {
        id: i64,
        /// One of the decision's option keys (`show` lists them). For a
        /// conflict, the file name of the version to keep.
        #[arg(long, value_name = "OPTION")]
        choose: String,
        /// The profile the id belongs to; needed only when several
        /// profiles have a decision with this id.
        #[arg(long, value_name = "ID")]
        profile: Option<String>,
        /// Answer only while the question is the one that `decisions
        /// list --json` or `decisions show --json` gave this mark.
        #[arg(long, value_name = "MARK")]
        mark: Option<String>,
        /// Print JSON.
        #[arg(long)]
        json: bool,
    },
}

#[derive(Subcommand, Debug)]
enum TrashAction {
    /// List what is in the trash, newest first: the trash of this
    /// device, and the trash that Vapor keeps in each cloud folder on a
    /// disk.
    List {
        /// Only this place.
        #[arg(long, value_enum)]
        location: Option<trash_cmd::Location>,
        /// Print JSON.
        #[arg(long)]
        json: bool,
    },
    /// Put an item back where it was, or next to it when that path is
    /// taken again. In a `push-only` profile an item of the cloud folder
    /// comes back to the local folder, and syncs from there. A
    /// `pull-only` profile restores nothing: the cloud decides what this
    /// device has.
    Restore {
        id: String,
        /// The profile the id belongs to; needed only when several
        /// profiles have an item with this id.
        #[arg(long, value_name = "ID")]
        profile: Option<String>,
        /// The place of the item; needed only when the trash of this
        /// device and the trash of a cloud folder have an item with
        /// this id.
        #[arg(long, value_enum)]
        location: Option<trash_cmd::Location>,
        /// Print JSON.
        #[arg(long)]
        json: bool,
    },
    /// Delete everything in the trash, for good. Asks first on a
    /// terminal, once for each place; anywhere else it needs `--yes`.
    /// The trash of the cloud folder of a `pull-only` profile stays.
    Empty {
        /// Only this profile's trash (default: every profile).
        #[arg(long, value_name = "ID")]
        profile: Option<String>,
        /// Only this place (default: every place).
        #[arg(long, value_enum)]
        location: Option<trash_cmd::Location>,
        /// Do not ask for a confirmation.
        #[arg(long)]
        yes: bool,
        /// Remove only the set of items that had this mark in `vapor
        /// trash list --json`. When the place holds another set now,
        /// nothing is removed.
        #[arg(long, value_name = "MARK", requires_all = ["yes", "profile", "location"])]
        mark: Option<String>,
        /// Print JSON. Needs `--yes`.
        #[arg(long)]
        json: bool,
    },
}

#[derive(Subcommand, Debug)]
enum FoldersAction {
    /// List the folders in one folder. Files are left out, and nothing
    /// is written.
    List {
        /// The provider: `filesystem` or `gdrive` (default: the one of
        /// the profile). Another one than the profile has, with
        /// `--profile`, lists for the change of the provider.
        #[arg(long, value_name = "PROVIDER")]
        provider: Option<String>,
        /// The profile whose sign-in to use (default: the only
        /// profile). For a profile that does not exist yet, the id that
        /// it was signed in with.
        #[arg(long, value_name = "ID")]
        profile: Option<String>,
        /// The folder to list (default: the top of the cloud, or the
        /// home directory for the filesystem provider).
        #[arg(long, value_name = "PATH")]
        path: Option<String>,
        /// Read the options from stdin, as one JSON object with their
        /// names. A path keeps its accents as they are.
        #[arg(long)]
        stdin: bool,
        /// Print JSON.
        #[arg(long)]
        json: bool,
    },
}

#[derive(Subcommand, Debug)]
enum ProfilesAction {
    /// List the profiles, with what stops one from running.
    List {
        /// Print JSON.
        #[arg(long)]
        json: bool,
    },
    /// Add a profile. With no option on a terminal it asks for each
    /// value; an option that is left out takes the suggested value. The
    /// first profile needs no id.
    Add {
        /// A short name for the profile: lowercase letters, digits,
        /// `-` and `_`. Needed from the second profile on.
        #[arg(long, value_name = "ID")]
        id: Option<String>,
        /// The name the surfaces show (default: the id).
        #[arg(long, value_name = "NAME")]
        name: Option<String>,
        /// The cloud provider: `filesystem` or `gdrive`.
        #[arg(long, value_name = "PROVIDER")]
        provider: Option<String>,
        /// The folder on this device. Needed when no terminal can ask
        /// for it (there the suggestion is `~/Vapor`).
        #[arg(long, value_name = "PATH")]
        local: Option<String>,
        /// The folder in the cloud. Needed when no terminal can ask
        /// for it (there the suggestion is `/Vapor` on Google Drive,
        /// `~/cloud/Vapor` for the filesystem provider).
        #[arg(long, value_name = "PATH")]
        cloud: Option<String>,
        /// `two-way` (the default), `pull-only`, or `push-only`. A
        /// one-way mode overwrites and removes files on one side, and
        /// needs a confirmation before it runs.
        #[arg(long, value_name = "MODE")]
        mode: Option<String>,
        /// Read the options from stdin, as one JSON object with their
        /// names. A path keeps its accents as they are.
        #[arg(long)]
        stdin: bool,
        /// Print JSON. Never asks a question.
        #[arg(long)]
        json: bool,
    },
    /// Check the folders of a profile before it is added or changed:
    /// what is at each one, and what would stop the profile. Writes
    /// nothing. Ends with exit code 0 also when it finds a problem.
    Check {
        /// The id of the profile that has the folders or gets them
        /// (default: a new profile).
        #[arg(long, value_name = "ID")]
        id: Option<String>,
        /// The name of a new profile. With no `--id`, the answer gives
        /// the id that the profile gets.
        #[arg(long, value_name = "NAME")]
        name: Option<String>,
        /// The cloud provider: `filesystem` or `gdrive` (default: the
        /// one of the profile `--id`, else `filesystem`).
        #[arg(long, value_name = "PROVIDER")]
        provider: Option<String>,
        /// The folder on this device.
        #[arg(long, value_name = "PATH")]
        local: Option<String>,
        /// The folder in the cloud.
        #[arg(long, value_name = "PATH")]
        cloud: Option<String>,
        /// `two-way`, `pull-only`, or `push-only` (default: the one of
        /// the profile `--id`, else `two-way`).
        #[arg(long, value_name = "MODE")]
        mode: Option<String>,
        /// Read the options from stdin, as one JSON object with their
        /// names. A path keeps its accents as they are.
        #[arg(long)]
        stdin: bool,
        /// Print JSON.
        #[arg(long)]
        json: bool,
    },
    /// Start a profile that was disabled. A running daemon starts it
    /// within a few seconds.
    Enable {
        id: String,
        /// Print JSON.
        #[arg(long)]
        json: bool,
    },
    /// Stop syncing a profile and keep what Vapor knows about it: its
    /// sync state, its sign-in, and the files on both sides. `enable`
    /// starts it again. The other profiles go on.
    Disable {
        id: String,
        /// Print JSON.
        #[arg(long)]
        json: bool,
    },
    /// Print the web page of the cloud folder of a profile. A folder on a
    /// disk has none.
    Link {
        id: String,
        /// Print JSON.
        #[arg(long)]
        json: bool,
    },
    /// Give a profile another name. The name is what the surfaces
    /// show; the id stays.
    Rename {
        id: String,
        #[arg(required_unless_present = "stdin")]
        name: Option<String>,
        /// Read the name from stdin, as the JSON object `{"name": ...}`.
        /// The name keeps its accents as they are.
        #[arg(long)]
        stdin: bool,
        /// Print JSON.
        #[arg(long)]
        json: bool,
    },
    /// Change the folders, the provider, the mode, or the limits of a
    /// profile. What is not given stays. A running daemon takes the
    /// change within a few seconds: it starts the profile again for
    /// other folders, another provider, or another mode, and it applies
    /// new limits while the profile runs.
    ///
    /// A limit has one option for each field of `resourceLimits` and
    /// `idleBoost`, named as the key in kebab-case. The value `null`
    /// takes a limit away, and the profile follows the global value
    /// again. A profile can only make the limits of the daemon more
    /// cautious.
    Set {
        id: String,
        /// The cloud provider: `filesystem` or `gdrive`. Another one
        /// than the profile has needs `--cloud`, the folder there. One
        /// with a sign-in needs that first: `vapor auth login --profile
        /// <id> --provider <provider>`. The sign-in to the provider
        /// before is removed.
        #[arg(long, value_name = "PROVIDER")]
        provider: Option<String>,
        /// The folder on this device.
        #[arg(long, value_name = "PATH")]
        local: Option<String>,
        /// The folder in the cloud.
        #[arg(long, value_name = "PATH")]
        cloud: Option<String>,
        /// `two-way`, `pull-only`, or `push-only`. A one-way mode
        /// overwrites and removes files on one side, and needs a
        /// confirmation before it runs.
        #[arg(long, value_name = "MODE")]
        mode: Option<String>,
        /// Read `provider`, `local`, `cloud`, and `mode` from stdin, as
        /// one JSON object with their names. A path keeps its accents
        /// as they are.
        #[arg(long)]
        stdin: bool,
        /// Print JSON.
        #[arg(long)]
        json: bool,
        // Last, so that its help heading takes no other option. Boxed:
        // twelve options would make this the one large variant of the
        // command tree.
        #[command(flatten)]
        limits: Box<ProfileLimits>,
    },
    /// Remove a profile: Vapor stops syncing its folders and forgets
    /// its sync state and its sign-in. The files on both sides stay. A
    /// running daemon ends the profile, and the others sync on.
    Remove {
        id: String,
        /// Do not ask for a confirmation.
        #[arg(long)]
        yes: bool,
        /// Print JSON. Needs `--yes`.
        #[arg(long)]
        json: bool,
    },
}

/// The `resourceLimits` and `idleBoost` fields of one profile: one
/// option for each field, named as its key in `vapor.json` in
/// kebab-case (`resourceLimits.cpuPercent`).
///
/// Each option takes what was typed, a negative number too: the
/// command refuses a value with the range of the field, where `clap`
/// would read `-1` as an option that does not exist.
#[derive(clap::Args, Debug)]
#[command(next_help_heading = "Limits of this profile")]
struct ProfileLimits {
    /// CPU ceiling, as a share of the whole device: 1 to 100.
    #[arg(long, value_name = "PERCENT", allow_negative_numbers = true)]
    resource_limits_cpu_percent: Option<String>,
    /// Memory ceiling, as a share of physical memory: 1 to 100.
    #[arg(long, value_name = "PERCENT", allow_negative_numbers = true)]
    resource_limits_memory_percent: Option<String>,
    /// Network ceiling, as a share of what the link carries: 1 to 100.
    #[arg(long, value_name = "PERCENT", allow_negative_numbers = true)]
    resource_limits_bandwidth_percent: Option<String>,
    /// Parallel uploads and parallel downloads: 1 to 16.
    #[arg(long, value_name = "N", allow_negative_numbers = true)]
    resource_limits_concurrent_transfers: Option<String>,
    /// Raise the ceilings while the device is idle. `off` in one
    /// enabled profile turns the boost off for the whole daemon.
    #[arg(long, value_name = "on|off", allow_negative_numbers = true)]
    idle_boost_enabled: Option<String>,
    /// Seconds without input before the boost: 0 or more.
    #[arg(long, value_name = "SECONDS", allow_negative_numbers = true)]
    idle_boost_min_idle_seconds: Option<String>,
    /// CPU ceiling while boosted: 1 to 100.
    #[arg(long, value_name = "PERCENT", allow_negative_numbers = true)]
    idle_boost_cpu_percent: Option<String>,
    /// Memory ceiling while boosted: 1 to 100.
    #[arg(long, value_name = "PERCENT", allow_negative_numbers = true)]
    idle_boost_memory_percent: Option<String>,
    /// Network ceiling while boosted: 1 to 100.
    #[arg(long, value_name = "PERCENT", allow_negative_numbers = true)]
    idle_boost_bandwidth_percent: Option<String>,
    /// Boost only while other processes use at most this share of the
    /// CPU: 1 to 100.
    #[arg(long, value_name = "PERCENT", allow_negative_numbers = true)]
    idle_boost_headroom_cpu_percent: Option<String>,
    /// Seconds to climb to the boosted ceilings: 1 or more.
    #[arg(long, value_name = "SECONDS", allow_negative_numbers = true)]
    idle_boost_ramp_up_seconds: Option<String>,
    /// Seconds to drop back when you return: 1 or more.
    #[arg(long, value_name = "SECONDS", allow_negative_numbers = true)]
    idle_boost_ramp_down_seconds: Option<String>,
}

impl ProfileLimits {
    /// The options that were given, each with the field it sets.
    fn given(self) -> Vec<(profiles_cmd::LimitField, String)> {
        use profiles_cmd::LimitField as Field;
        [
            (Field::CpuPercent, self.resource_limits_cpu_percent),
            (Field::MemoryPercent, self.resource_limits_memory_percent),
            (
                Field::BandwidthPercent,
                self.resource_limits_bandwidth_percent,
            ),
            (
                Field::ConcurrentTransfers,
                self.resource_limits_concurrent_transfers,
            ),
            (Field::BoostEnabled, self.idle_boost_enabled),
            (Field::BoostMinIdleSeconds, self.idle_boost_min_idle_seconds),
            (Field::BoostCpuPercent, self.idle_boost_cpu_percent),
            (Field::BoostMemoryPercent, self.idle_boost_memory_percent),
            (
                Field::BoostBandwidthPercent,
                self.idle_boost_bandwidth_percent,
            ),
            (
                Field::BoostHeadroomCpuPercent,
                self.idle_boost_headroom_cpu_percent,
            ),
            (Field::BoostRampUpSeconds, self.idle_boost_ramp_up_seconds),
            (
                Field::BoostRampDownSeconds,
                self.idle_boost_ramp_down_seconds,
            ),
        ]
        .into_iter()
        .filter_map(|(field, value)| value.map(|value| (field, value)))
        .collect()
    }
}

#[derive(Subcommand, Debug)]
enum ConfigAction {
    /// Print a setting's value, or its default when unset.
    Get { key: String },
    /// Change one setting and keep the rest of the file as it is.
    Set { key: String, value: String },
}

#[derive(Subcommand, Debug)]
enum AuthAction {
    /// Sign a profile in to its provider. Google Drive opens the
    /// browser; on a host without one, pipe a token on stdin. With
    /// `--provider` the profile need not exist yet.
    ///
    /// To change the provider of a profile, sign it in to the new
    /// provider first: `vapor auth login --profile <id> --provider
    /// <provider>`. The sign-in waits, and the profile syncs on with
    /// its own provider, until `vapor profiles set <id> --provider
    /// <provider> --cloud <folder>` changes it.
    Login {
        /// The profile to sign in (default: the only profile). For a
        /// profile that does not exist yet, the id that it will have
        /// (default: the id of the first profile).
        #[arg(long, value_name = "ID")]
        profile: Option<String>,
        /// The provider to sign in to: `gdrive`. A profile that exists
        /// has its own; another one, with `--profile`, is for the
        /// change of the provider of that profile.
        #[arg(long, value_name = "PROVIDER")]
        provider: Option<String>,
        /// Read a token from stdin instead of signing in: `--token -`.
        /// A token is never taken from the command line, where the
        /// process list and the shell history would show it.
        #[arg(long, value_name = "-")]
        token: Option<String>,
        /// Open the browser even when stdin is not a terminal. The app's
        /// Sign in button uses it; without it a login with no terminal
        /// reads the token from stdin.
        #[arg(long, conflicts_with = "token")]
        browser: bool,
        /// Print JSON.
        #[arg(long)]
        json: bool,
    },
    /// Remove a profile's stored credentials, the sign-in that waits
    /// for the change of its provider too. A sign-in for a profile that
    /// does not exist yet is removed too.
    Logout {
        /// The profile to sign out (default: the only profile).
        #[arg(long, value_name = "ID")]
        profile: Option<String>,
        /// Only the sign-in to this provider (default: every sign-in of
        /// the profile).
        #[arg(long, value_name = "PROVIDER")]
        provider: Option<String>,
        /// Print JSON.
        #[arg(long)]
        json: bool,
    },
    /// Show which profiles are signed in. Never prints a token.
    Status {
        /// Only this profile (default: every profile).
        #[arg(long, value_name = "ID")]
        profile: Option<String>,
        /// Print JSON.
        #[arg(long)]
        json: bool,
    },
    /// Show whose account a profile is signed in to. Asks the provider.
    Account {
        /// The profile (default: the only profile, or the first one
        /// while it does not exist yet).
        #[arg(long, value_name = "ID")]
        profile: Option<String>,
        /// The account of this provider: one that a sign-in for the
        /// change of the provider of the profile holds (default: the
        /// provider of the profile).
        #[arg(long, value_name = "PROVIDER")]
        provider: Option<String>,
        /// Print JSON.
        #[arg(long)]
        json: bool,
    },
    /// Answers the browser on the address of a sign-in that timed out.
    /// `vapor auth login` starts it; it is not for a person to run.
    #[command(hide = true)]
    Expired {
        #[arg(long)]
        port: u16,
    },
}

#[derive(Subcommand, Debug)]
enum ServiceAction {
    /// Install and start the service when auto-launch is on; do
    /// nothing when it is off. What the app runs at startup.
    Bootstrap {
        /// Print JSON.
        #[arg(long)]
        json: bool,
    },
    /// Turn auto-launch on, install the service and the supervisor
    /// that restarts a crashed daemon, and start the daemon.
    Install {
        /// Lingering keeps the daemon running after the last logout.
        /// Vapor turns it on where no desktop keeps a session open;
        /// `off` leaves the setting alone, `on` sets it on a desktop too.
        #[cfg(target_os = "linux")]
        #[arg(long, value_name = "on|off")]
        linger: Option<Switch>,
        /// Print JSON.
        #[arg(long)]
        json: bool,
    },
    /// Turn auto-launch off, remove the service, and stop the daemon.
    Uninstall {
        /// Print JSON.
        #[arg(long)]
        json: bool,
    },
    /// Start the installed daemon.
    Start {
        /// Print JSON.
        #[arg(long)]
        json: bool,
    },
    /// Stop the daemon. The service stays installed.
    Stop {
        /// Print JSON.
        #[arg(long)]
        json: bool,
    },
    /// Restart the daemon, which is how a restart-required setting
    /// takes effect.
    Restart {
        /// Print JSON.
        #[arg(long)]
        json: bool,
    },
    /// Say whether the service is installed and running, or paused
    /// after repeated crashes.
    Status {
        /// Print JSON.
        #[arg(long)]
        json: bool,
    },
    /// Restart the daemon if it exited unexpectedly, within the
    /// crash-loop limits. The supervisor job runs this; `status` reads
    /// the same state and changes nothing.
    Check {
        /// Keep checking until stopped, printing only changes.
        #[arg(long = "loop")]
        keep_looping: bool,
        /// Seconds between checks with `--loop`.
        #[arg(long, value_name = "SECONDS")]
        interval: Option<u64>,
        /// Print JSON.
        #[arg(long)]
        json: bool,
    },
    /// Clear a crash-loop pause so the daemon may be restarted again.
    Acknowledge {
        /// Print JSON.
        #[arg(long)]
        json: bool,
    },
}

/// The ranges of `vapor stats`.
#[derive(Clone, Copy, Debug, Eq, PartialEq, clap::ValueEnum)]
enum StatsRange {
    /// Since midnight.
    Today,
    /// The last 7 days.
    Week,
    /// The last 30 days.
    Month,
}

impl From<StatsRange> for vapor_shared::statistics::Range {
    fn from(range: StatsRange) -> Self {
        match range {
            StatsRange::Today => Self::Today,
            StatsRange::Week => Self::Week,
            StatsRange::Month => Self::Month,
        }
    }
}

/// The answer to a yes-or-no option.
#[derive(Clone, Copy, Debug, Eq, PartialEq, clap::ValueEnum)]
enum Switch {
    On,
    Off,
}

impl Switch {
    fn is_on(self) -> bool {
        self == Self::On
    }
}

fn main() -> ExitCode {
    // Rust's runtime sets SIGPIPE to ignore, which turns writes to a
    // closed pipe (`vapor logs | head -1`) into stdout panics. Restore
    // the default die-on-SIGPIPE so the CLI behaves like standard Unix
    // tools in pipelines.
    #[cfg(unix)]
    unsafe {
        libc::signal(libc::SIGPIPE, libc::SIG_DFL);
    }
    let cli = Cli::parse();
    match dispatch(cli) {
        Ok(code) => code,
        Err(message) => {
            eprintln!("vapor: {message}");
            ExitCode::from(1)
        }
    }
}

fn dispatch(cli: Cli) -> Result<ExitCode, String> {
    match cli.command {
        Command::Version => {
            println!("{}", vapor_cli::version_string());
            Ok(ExitCode::SUCCESS)
        }
        Command::Run { foreground } => {
            run_cmd::run(RunOptions { foreground }).map_err(|e| e.to_string())?;
            Ok(ExitCode::SUCCESS)
        }
        Command::Config { action } => {
            let path = resolve_configuration_path();
            match action {
                ConfigAction::Get { key } => {
                    let value = config_cmd::get(&path, &key).map_err(|e| e.to_string())?;
                    match value {
                        Some(v) => println!("{v}"),
                        None => println!(),
                    }
                    if let Some(hint) = config_cmd::get_hint(&path, &key) {
                        eprintln!("vapor: {hint}");
                    }
                    Ok(ExitCode::SUCCESS)
                }
                ConfigAction::Set { key, value }
                    if key == vapor_shared::constants::config::KEY_AUTO_LAUNCH =>
                {
                    set_auto_launch_key(&path, &value)
                }
                ConfigAction::Set { key, value } => {
                    let old_device_id = vapor_shared::device_id::persisted(&path);
                    config_cmd::set(&path, &key, &value).map_err(|e| e.to_string())?;
                    println!("{}", config_cmd::set_hint(&path, &key, &value));
                    if let Some(hint) =
                        config_cmd::old_device_id_hint(&key, old_device_id.as_deref(), &value)
                    {
                        println!("{hint}");
                    }
                    Ok(ExitCode::SUCCESS)
                }
            }
        }
        Command::Doctor { json } => {
            let report = doctor_cmd::run();
            if json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&report.render_json())
                        .map_err(|e| e.to_string())?
                );
            } else {
                print!("{}", report.render_text());
            }
            match report.worst_status() {
                doctor_cmd::DoctorCheckStatus::Failure => Ok(ExitCode::from(1)),
                _ => Ok(ExitCode::SUCCESS),
            }
        }
        Command::Init {
            name,
            provider,
            local,
            cloud,
            mode,
            token,
            stdin,
            auto_launch,
            #[cfg(target_os = "linux")]
            linger,
            json,
        } => {
            #[cfg(not(target_os = "linux"))]
            let linger: Option<Switch> = None;
            let mut request = init_cmd::InitRequest {
                name,
                provider,
                local,
                spelling: spelling(cloud.is_some()),
                cloud,
                mode,
                auto_launch: auto_launch.map(Switch::is_on),
                linger: linger.map(Switch::is_on),
            };
            if stdin
                && let Err(refusal) = values::fill_from(
                    &mut std::io::stdin().lock(),
                    &mut [
                        ("name", &mut request.name),
                        ("provider", &mut request.provider),
                        ("local", &mut request.local),
                        ("cloud", &mut request.cloud),
                        ("mode", &mut request.mode),
                    ],
                )
            {
                return refuse(refusal, json);
            }
            dispatch_init(request, token, stdin, json)
        }
        Command::Service { action } => dispatch_service(action),
        Command::Status { json } => dispatch_status(json),
        Command::Pause { profile, json } => {
            dispatch_ack_json("pause", ipc_cmd::pause(profile.as_deref()), json)
        }
        Command::Resume { profile, json } => {
            dispatch_ack_json("resume", ipc_cmd::resume(profile.as_deref()), json)
        }
        Command::Reconcile { profile, json } => {
            dispatch_ack_json("reconcile", ipc_cmd::reconcile(profile.as_deref()), json)
        }
        Command::Timeline {
            files,
            events,
            after,
            json,
        } => dispatch_timeline(files, events, after.as_deref(), json),
        Command::Stats {
            range,
            profile,
            json,
            full,
            text,
            export,
        } => {
            let reading = stats_cmd::read(profile).map_err(|e| e.to_string())?;
            let range = range.into();
            if let Some(file) = export {
                let written = reading.write_export(file).map_err(|e| e.to_string())?;
                println!("Wrote {}", written.display());
            } else if json {
                println!("{}", reading.json(range, full).map_err(|e| e.to_string())?);
            } else if text {
                print!("{}", reading.text(range));
            } else {
                print!("{}", reading.glance(range));
            }
            Ok(ExitCode::SUCCESS)
        }
        Command::Diagnostics { json } => dispatch_diagnostics(json),
        Command::Logs { tail } => dispatch_logs(tail),
        Command::Auth { action } => dispatch_auth(action),
        Command::Providers { json } => {
            let report = providers_cmd::list();
            if json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&report).map_err(|e| e.to_string())?
                );
            } else {
                print!("{}", report.render_text());
            }
            Ok(ExitCode::SUCCESS)
        }
        Command::Report {
            output,
            keep_paths,
            json,
        } => dispatch_report(output, keep_paths, json),
        Command::Decisions { action } => dispatch_decisions(action),
        Command::Trash { action } => dispatch_trash(action),
        Command::Uninstall {
            empty_trash,
            dry_run,
            yes,
            #[cfg(target_os = "macos")]
            dialog,
            json,
        } => dispatch_uninstall(
            uninstall_cmd::Options {
                yes,
                dry_run,
                empty_trash,
                #[cfg(target_os = "macos")]
                dialog,
                #[cfg(not(target_os = "macos"))]
                dialog: false,
            },
            json,
        ),
        Command::Profiles { action } => dispatch_profiles(action),
        Command::Folders { action } => dispatch_folders(action),
        Command::Ignored { profile, json } => {
            use vapor_cli::commands::ignored;
            let loaded = vapor_shared::config::load_from(&resolve_configuration_path());
            if let Some(refusal) = refusal::unreadable_configuration(&loaded) {
                return refuse(refusal, json);
            }
            if let Some(issue) = loaded.load_issue {
                eprintln!("vapor: warning: {issue}");
            }
            // The daemon sees the disks inside a cloud folder; with no
            // answer the list says that it leaves them out.
            let daemon = status_if_it_answers();
            let report = ignored::list_ignored(
                &loaded.config,
                profile.as_deref(),
                ignored::LIST_LIMIT,
                daemon.as_ref(),
            )?;
            if json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&report).map_err(|e| e.to_string())?
                );
            } else {
                println!("{}", ignored::render(&report));
            }
            Ok(ExitCode::SUCCESS)
        }
        Command::Blocked { profile, json } => {
            use vapor_cli::commands::blocked;
            let loaded = vapor_shared::config::load_from(&resolve_configuration_path());
            if let Some(refusal) = refusal::unreadable_configuration(&loaded) {
                return refuse(refusal, json);
            }
            if let Some(issue) = loaded.load_issue {
                eprintln!("vapor: warning: {issue}");
            }
            let daemon = status_if_it_answers();
            let report = blocked::list_blocked(
                &loaded.config,
                profile.as_deref(),
                blocked::LIST_LIMIT,
                daemon.as_ref(),
            )?;
            if json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&report).map_err(|e| e.to_string())?
                );
            } else {
                println!("{}", blocked::render(&report));
            }
            Ok(ExitCode::SUCCESS)
        }
    }
}

/// The status, for a command that lists what it can with no daemon too.
fn status_if_it_answers() -> Option<vapor_ipc::StatusResponse> {
    match ipc_cmd::status() {
        Ok(status) => Some(status),
        Err(error) => {
            if !error.is_no_daemon() {
                eprintln!("vapor: warning: {error}");
            }
            None
        }
    }
}

/// The real device behind `vapor init`: the browser or stdin for a
/// sign-in, the daemon binary for a look into the account, and the
/// service manager.
struct NativeInitHost {
    interactive: bool,
    token_on_stdin: bool,
    config_path: std::path::PathBuf,
}

impl init_cmd::InitHost for NativeInitHost {
    fn can_sign_in(&self, provider: &str) -> bool {
        self.token_on_stdin
            || (self.interactive && provider == vapor_shared::constants::provider::GDRIVE)
    }

    fn sign_in(&mut self, _: &str) -> Result<auth_cmd::NewSignIn, refusal::Refusal> {
        if self.token_on_stdin {
            read_auth_token().map(auth_cmd::NewSignIn::from)
        } else {
            auth_cmd::run_gdrive_pkce_flow()
        }
    }

    fn sign_in_changed(&mut self, profile: &str) {
        ipc_cmd::sign_in_changed(profile);
    }

    fn look(&mut self, request: &CloudRequest) -> CloudAnswer {
        cloud_cmd::ask(request)
    }

    fn service(&mut self) -> init_cmd::ServiceState {
        use init_cmd::ServiceState;
        let auto_launch = config_cmd::get(
            &self.config_path,
            vapor_shared::constants::config::KEY_AUTO_LAUNCH,
        );
        if matches!(
            auto_launch.as_ref().map(|value| value.as_deref()),
            Ok(Some("false"))
        ) {
            return ServiceState::Off;
        }
        #[cfg(any(target_os = "macos", target_os = "linux"))]
        {
            // The service is in place with both jobs of this install:
            // the daemon's, and the supervisor's that restarts it. A
            // service manager that is not reached, or that gives no
            // answer, reads as not installed: the install is what then
            // says what is wrong.
            let installed = locate_daemon_binary()
                .and_then(|daemon| service_cmd::native_service(daemon).ok())
                .is_some_and(|service| {
                    service.jobs.as_ref().is_ok_and(|jobs| {
                        [&jobs.daemon, &jobs.supervisor].into_iter().all(|job| {
                            job.owner()
                                .is_ok_and(|owner| owner == vapor_lifecycle::JobOwner::ThisInstall)
                        })
                    })
                });
            if installed {
                ServiceState::Installed
            } else {
                ServiceState::NotInstalled
            }
        }
        #[cfg(not(any(target_os = "macos", target_os = "linux")))]
        {
            ServiceState::Unavailable(
                "Vapor has no background service on this platform yet; `vapor run` runs the daemon"
                    .to_string(),
            )
        }
    }

    fn install_service(&mut self, linger: Option<bool>) -> Result<Option<String>, String> {
        #[cfg(any(target_os = "macos", target_os = "linux"))]
        {
            let daemon = locate_daemon_binary()
                .ok_or_else(|| "vapord binary not found near the running CLI".to_string())?;
            let service = service_cmd::native_service(daemon).map_err(|e| e.to_string())?;
            let outcome = service_cmd::set_auto_launch(
                true,
                service_cmd::AutoLaunchDoor::Key,
                &service,
                running_daemon_build().as_deref(),
                Instant::now(),
            )
            .map_err(|e| e.to_string())?;
            let mut notes = outcome.notes;
            notes.extend(installed_notes(&service, linger));
            Ok((!notes.is_empty()).then(|| notes.join("; ")))
        }
        #[cfg(not(any(target_os = "macos", target_os = "linux")))]
        {
            let _ = linger;
            Err("Vapor has no background service on this platform yet".to_string())
        }
    }

    fn decline_service(&mut self) -> Result<Option<String>, String> {
        #[cfg(any(target_os = "macos", target_os = "linux"))]
        {
            // Nothing is installed with no daemon binary.
            let daemon = locate_daemon_binary().unwrap_or_default();
            let service = service_cmd::native_service(daemon).map_err(|e| e.to_string())?;
            let outcome = service_cmd::set_auto_launch(
                false,
                service_cmd::AutoLaunchDoor::Key,
                &service,
                None,
                Instant::now(),
            )
            .map_err(|e| e.to_string())?;
            Ok((!outcome.notes.is_empty()).then(|| outcome.notes.join("; ")))
        }
        #[cfg(not(any(target_os = "macos", target_os = "linux")))]
        {
            config_cmd::set(
                &self.config_path,
                vapor_shared::constants::config::KEY_AUTO_LAUNCH,
                "false",
            )
            .map_err(|e| e.to_string())?;
            Ok(None)
        }
    }

    fn note(&mut self, line: &str) {
        eprintln!("{line}");
    }
}

fn dispatch_init(
    request: init_cmd::InitRequest,
    token: Option<String>,
    stdin: bool,
    json: bool,
) -> Result<ExitCode, String> {
    use std::io::IsTerminal;
    if let Err(refusal) = refuse_a_token_argument("vapor init", token.as_deref()) {
        return refuse(refusal, json);
    }
    let path = resolve_configuration_path();
    // In text the refusal of the run says what to do next.
    if json
        && let Some(refusal) =
            refusal::unreadable_configuration(&vapor_shared::config::load_from(&path))
    {
        return refuse(refusal, json);
    }
    // A person at a terminal is asked; a script, `--stdin`, and
    // `--json` never are.
    let interactive =
        !json && !stdin && std::io::stdin().is_terminal() && std::io::stderr().is_terminal();
    let (store, fallback_reason) = auth_cmd::build_native_store();
    let mut prompter = profiles_cmd::TerminalPrompter;
    let mut host = NativeInitHost {
        interactive,
        token_on_stdin: token.is_some(),
        config_path: path.clone(),
    };
    let run = init_cmd::run(
        &path,
        &profiles_cmd::ProfileStorage::of_this_install(),
        &init_cmd::Secrets {
            store: store.as_ref(),
            problem: fallback_reason.as_deref(),
        },
        &request,
        interactive.then_some(&mut prompter as &mut dyn profiles_cmd::Prompter),
        &mut host,
        std::time::SystemTime::now(),
    );
    let mut report = match run {
        Ok(report) => report,
        Err(error) => return refuse(refusal::Refusal::from(error), json),
    };

    let step_state = |name: &str| {
        report
            .steps
            .iter()
            .find(|step| step.step == name)
            .map(|step| step.state)
    };
    use vapor_shared::constants::init as names;
    // A daemon that this run started needs a moment before it answers,
    // and a daemon that was up before the profile existed needs one to
    // read the configuration again. Until then it says that there is
    // no profile, which is not what this run leaves behind. With no
    // daemon to wait for (the service is off, or it did not start),
    // one look is enough.
    let has_profile = !report.profiles.is_empty();
    let started_here = step_state(names::STEP_SERVICE) == Some(names::STATE_DONE);
    let started = std::time::Instant::now();
    loop {
        let status = ipc_cmd::status().ok();
        let wait = match &status {
            None if started_here => Duration::from_secs(3),
            None => Duration::ZERO,
            Some(status)
                if has_profile
                    && status.run.state == vapor_shared::constants::run_state::UNCONFIGURED =>
            {
                Duration::from_secs(5)
            }
            Some(_) => Duration::ZERO,
        };
        if let Some(status) = status {
            report.daemon = Some(init_cmd::DaemonLine {
                state: status.run.state,
                reason: status.run.reason,
            });
        }
        if started.elapsed() >= wait {
            break;
        }
        std::thread::sleep(Duration::from_millis(200));
    }

    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(&report).map_err(|e| e.to_string())?
        );
    } else {
        print!("{}", report.render_text());
    }
    Ok(if report.initialized {
        ExitCode::SUCCESS
    } else {
        ExitCode::from(1)
    })
}

fn dispatch_profiles(action: ProfilesAction) -> Result<ExitCode, String> {
    use std::io::IsTerminal;
    let path = resolve_configuration_path();
    let print_json = |value: serde_json::Value| -> Result<(), String> {
        println!(
            "{}",
            serde_json::to_string_pretty(&value).map_err(|e| e.to_string())?
        );
        Ok(())
    };
    match action {
        ProfilesAction::List { json } => {
            let storage = profiles_cmd::ProfileStorage::of_this_install();
            let report = profiles_cmd::list(&path, &storage);
            if json {
                print_json(serde_json::to_value(&report).map_err(|e| e.to_string())?)?;
            } else {
                print!("{}", report.render_text());
            }
            Ok(ExitCode::SUCCESS)
        }
        ProfilesAction::Add {
            id,
            name,
            provider,
            local,
            cloud,
            mode,
            stdin,
            json,
        } => {
            let mut request = profiles_cmd::AddRequest {
                id,
                name,
                provider,
                local,
                cloud,
                mode,
            };
            // `--stdin` refuses a value that is an option too.
            let typed = request.cloud.is_some();
            if stdin
                && let Err(refusal) = values::fill_from(
                    &mut std::io::stdin().lock(),
                    &mut [
                        ("id", &mut request.id),
                        ("name", &mut request.name),
                        ("provider", &mut request.provider),
                        ("local", &mut request.local),
                        ("cloud", &mut request.cloud),
                        ("mode", &mut request.mode),
                    ],
                )
            {
                return refuse(refusal, json);
            }
            // A person at a terminal is asked; a script, the app, and
            // `--json` never are.
            let interactive = !json
                && !stdin
                && std::io::stdin().is_terminal()
                && std::io::stderr().is_terminal();
            let mut prompter = profiles_cmd::TerminalPrompter;
            let storage = profiles_cmd::ProfileStorage::of_this_install();
            let checked = profiles_cmd::check_add(
                &path,
                request,
                spelling(typed),
                &profiles_cmd::removal_ids(&path, &storage),
                interactive.then_some(&mut prompter as &mut dyn profiles_cmd::Prompter),
                &mut cloud_cmd::ask,
            );
            let request = match checked {
                Ok(checked) => {
                    if let Some(note) = checked.note.filter(|_| !json) {
                        eprintln!("vapor: note: {note}");
                    }
                    checked.request
                }
                Err(error) => return refuse(refusal::Refusal::from(error), json),
            };
            let added = profiles_cmd::add(
                &path,
                &storage,
                &request,
                profiles_cmd::Asks {
                    prompter: interactive
                        .then_some(&mut prompter as &mut dyn profiles_cmd::Prompter),
                    look: &mut cloud_cmd::ask,
                },
                std::time::SystemTime::now(),
            );
            let outcome = match added {
                Ok(outcome) => outcome,
                Err(error) => return refuse(refusal::Refusal::from(error), json),
            };
            if let Some(note) = &outcome.note {
                eprintln!("vapor: note: {note}");
            }
            let (store, _) = auth_cmd::build_native_store();
            if let Some(left) = auth_cmd::forget_other_providers(
                store.as_ref(),
                &outcome.profile.id,
                &outcome.profile.provider,
            ) {
                eprintln!("vapor: note: {left}");
            }
            if json {
                print_json(serde_json::to_value(&outcome).map_err(|e| e.to_string())?)?;
            } else {
                print!("{}", outcome.render_text());
            }
            Ok(ExitCode::SUCCESS)
        }
        ProfilesAction::Check {
            id,
            name,
            provider,
            local,
            cloud,
            mode,
            stdin,
            json,
        } => {
            let mut request = check_cmd::CheckRequest {
                id,
                name,
                provider,
                local,
                spelling: spelling(cloud.is_some()),
                cloud,
                mode,
                removals: Vec::new(),
            };
            if stdin
                && let Err(refusal) = values::fill_from(
                    &mut std::io::stdin().lock(),
                    &mut [
                        ("id", &mut request.id),
                        ("name", &mut request.name),
                        ("provider", &mut request.provider),
                        ("local", &mut request.local),
                        ("cloud", &mut request.cloud),
                        ("mode", &mut request.mode),
                    ],
                )
            {
                return refuse(refusal, json);
            }
            let loaded = vapor_shared::config::load_from(&path);
            if let Some(refusal) = refusal::unreadable_configuration(&loaded) {
                return refuse(refusal, json);
            }
            request.removals =
                profiles_cmd::removal_ids(&path, &profiles_cmd::ProfileStorage::of_this_install());
            let report = match check_cmd::check(&loaded.config, &request, &mut cloud_cmd::ask) {
                Ok(report) => report,
                Err(error) => return refuse(refusal::Refusal::from(error), json),
            };
            if json {
                print_json(serde_json::to_value(&report).map_err(|e| e.to_string())?)?;
            } else {
                print!("{}", report.render_text());
            }
            Ok(ExitCode::SUCCESS)
        }
        ProfilesAction::Enable { id, json } => {
            change_profile(&path, &id, profiles_cmd::Change::Enable, json)
        }
        ProfilesAction::Disable { id, json } => {
            change_profile(&path, &id, profiles_cmd::Change::Disable, json)
        }
        ProfilesAction::Link { id, json } => {
            let storage = profiles_cmd::ProfileStorage::of_this_install();
            match link_cmd::link(&path, &storage, &id) {
                Ok(link) if json => {
                    print_json(serde_json::to_value(&link).map_err(|e| e.to_string())?)?;
                    Ok(ExitCode::SUCCESS)
                }
                Ok(link) => {
                    println!("{}", link.link);
                    Ok(ExitCode::SUCCESS)
                }
                Err(refusal) => refuse(refusal, json),
            }
        }
        ProfilesAction::Rename {
            id,
            mut name,
            stdin,
            json,
        } => {
            if stdin
                && let Err(refusal) =
                    values::fill_from(&mut std::io::stdin().lock(), &mut [("name", &mut name)])
            {
                return refuse(refusal, json);
            }
            let Some(name) = name else {
                return refuse(
                    refusal::Refusal {
                        code: vapor_shared::constants::auth::REFUSAL_INVALID_REQUEST,
                        message: "--stdin gave no `name`".to_string(),
                    },
                    json,
                );
            };
            change_profile(&path, &id, profiles_cmd::Change::Rename(name), json)
        }
        ProfilesAction::Set {
            id,
            mut provider,
            mut local,
            mut cloud,
            mut mode,
            stdin,
            json,
            limits,
        } => {
            // A cloud folder on stdin has the letters that it is to
            // have. One that was typed takes those of the cloud.
            let typed = cloud.is_some();
            if stdin
                && let Err(refusal) = values::fill_from(
                    &mut std::io::stdin().lock(),
                    &mut [
                        ("provider", &mut provider),
                        ("local", &mut local),
                        ("cloud", &mut cloud),
                        ("mode", &mut mode),
                    ],
                )
            {
                return refuse(refusal, json);
            }
            let config = vapor_shared::config::load_from(&path).config;
            // Another provider that has a sign-in needs it before the
            // profile takes the provider: nothing is written without it.
            if let (Some(new), Ok(profile)) =
                (&provider, auth_cmd::select_profile(&config, Some(&id)))
                && let Ok(new) = profiles_cmd::known_provider(new)
                && new != profile.provider_kind.trim()
            {
                let (store, no_store) = auth_cmd::build_native_store();
                if let Err(refusal) =
                    auth_cmd::require_switch_sign_in(store.as_ref(), no_store.as_deref(), &id, &new)
                {
                    return refuse(refusal, json);
                }
            }
            let cloud = match (cloud, auth_cmd::select_profile(&config, Some(&id))) {
                (Some(given), Ok(profile)) if typed => {
                    let account = auth_cmd::Account {
                        profile_id: id.clone(),
                        provider: provider.clone().unwrap_or(profile.provider_kind),
                    };
                    match stored_cloud(&account, given, json) {
                        Ok(cloud) => Some(cloud),
                        Err(refusal) => return refuse(refusal, json),
                    }
                }
                // The command refuses an id that no profile has.
                (cloud, _) => cloud,
            };
            change_profile(
                &path,
                &id,
                profiles_cmd::Change::Set(profiles_cmd::Settings {
                    provider,
                    local,
                    cloud,
                    mode,
                    limits: limits.given(),
                }),
                json,
            )
        }
        ProfilesAction::Remove { id, yes, json } => {
            let interactive = !json && std::io::stdin().is_terminal();
            if !yes && !interactive {
                return refuse(
                    refusal::Refusal {
                        code: vapor_shared::constants::profile::REFUSED_UNCONFIRMED,
                        message: "removing a profile needs a confirmation; pass --yes to give it"
                            .to_string(),
                    },
                    json,
                );
            }
            // Names the folder of this install in the trash of a cloud
            // folder, for a removal that no daemon carries out.
            if let Some(device_id) = vapor_shared::device_id::persisted(&path) {
                vapor_shared::device_id::use_for_process(&device_id, true);
            }
            let storage = profiles_cmd::ProfileStorage::of_this_install();
            let outcome = profiles_cmd::remove(
                &path,
                &storage,
                &id,
                profiles_cmd::RemovalHost {
                    confirm: &mut |question| {
                        if yes {
                            return Ok(true);
                        }
                        profiles_cmd::Prompter::confirm(
                            &mut profiles_cmd::TerminalPrompter,
                            question,
                        )
                    },
                    keep_the_daemon_out:
                        &vapor_daemon::singleton::SingletonLock::acquire_for_current_vapor_dir,
                    open_secrets: std::sync::Arc::new(|| {
                        vapor_platform::open_store(vapor_platform::SecretAccess::Interactive)
                            .map(std::sync::Arc::from)
                    }),
                    now: &std::time::Instant::now,
                    wait: &mut std::thread::sleep,
                },
            );
            let outcome = match outcome {
                Ok(outcome) => outcome,
                Err(error) => return refuse(refusal::Refusal::from(error), json),
            };
            if json {
                print_json(serde_json::to_value(&outcome).map_err(|e| e.to_string())?)?;
            } else {
                print!("{}", outcome.render_text(&storage.trash));
            }
            Ok(ExitCode::SUCCESS)
        }
    }
}

/// The letters of a path on the command line can have an accent in
/// another form than the cloud has. On stdin, and from a list, they are
/// exact.
fn spelling(on_the_command_line: bool) -> Spelling {
    if on_the_command_line {
        Spelling::Typed
    } else {
        Spelling::Exact
    }
}

/// A cloud folder from the command line, with the letters of the
/// folders that the cloud has.
fn stored_cloud(
    account: &auth_cmd::Account,
    typed: String,
    json: bool,
) -> Result<String, CloudRefusal> {
    let (cloud, unchecked) = folders_cmd::as_stored(account, typed, &mut cloud_cmd::ask)?;
    if let Some(refusal) = unchecked.filter(|_| !json) {
        eprintln!(
            "vapor: note: {cloud} was not looked up, so its accents stay as they were typed: {}",
            refusal.message
        );
    }
    Ok(cloud)
}

fn dispatch_folders(action: FoldersAction) -> Result<ExitCode, String> {
    let FoldersAction::List {
        mut provider,
        mut profile,
        mut path,
        stdin,
        json,
    } = action;
    // `--stdin` refuses a value that is an option too.
    let typed = path.is_some();
    if stdin
        && let Err(refusal) = values::fill_from(
            &mut std::io::stdin().lock(),
            &mut [
                ("provider", &mut provider),
                ("profile", &mut profile),
                ("path", &mut path),
            ],
        )
    {
        return refuse(refusal, json);
    }
    let loaded = vapor_shared::config::load_from(&resolve_configuration_path());
    if let Some(refusal) = refusal::unreadable_configuration(&loaded) {
        return refuse(refusal, json);
    }
    let place = path.map(|path| folders_cmd::Place {
        path,
        spelling: spelling(typed),
    });
    let listed = folders_cmd::whose(&loaded.config, profile.as_deref(), provider.as_deref())
        .map_err(CloudRefusal::from)
        .and_then(|account| folders_cmd::list(account, place, &mut cloud_cmd::ask));
    let report = match listed {
        Ok(report) => report,
        Err(refusal) => return refuse(refusal, json),
    };
    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(&report).map_err(|e| e.to_string())?
        );
    } else {
        print!("{}", report.render_text());
    }
    Ok(ExitCode::SUCCESS)
}

fn change_profile(
    config_path: &std::path::Path,
    id: &str,
    change: profiles_cmd::Change,
    json: bool,
) -> Result<ExitCode, String> {
    let mut outcome = match profiles_cmd::change(config_path, id, &change) {
        Ok(outcome) => outcome,
        Err(error) => return refuse(refusal::Refusal::from(error), json),
    };
    if let Some(before) = outcome.provider_before() {
        let (store, no_store) = auth_cmd::build_native_store();
        if let Some(left) = auth_cmd::forget_the_provider_before(
            store.as_ref(),
            no_store.as_deref(),
            &vapor_shared::config::load_from(config_path).config,
            id,
            before,
        ) {
            eprintln!("vapor: note: {left}");
        }
    }
    // A surface shows the warning of a one-way mode right after the
    // change that makes the profile wait for it.
    let starts = matches!(
        change,
        profiles_cmd::Change::Enable | profiles_cmd::Change::Set(_)
    );
    if json && starts {
        match profiles_cmd::open_question(
            config_path,
            &profiles_cmd::ProfileStorage::of_this_install(),
            id,
            &mut cloud_cmd::ask,
            std::time::SystemTime::now(),
        ) {
            Ok(question) => outcome.question = question,
            Err(refusal) => eprintln!(
                "vapor: note: the question about profile {id} cannot be written now, and the \
                 daemon asks it when it starts: {}",
                refusal.message
            ),
        }
    }
    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(&outcome).map_err(|e| e.to_string())?
        );
    } else {
        print!("{}", outcome.render_text());
    }
    Ok(ExitCode::SUCCESS)
}

fn dispatch_decisions(action: DecisionsAction) -> Result<ExitCode, String> {
    let loaded = vapor_shared::config::load_from(&resolve_configuration_path());
    let (DecisionsAction::List { json, .. }
    | DecisionsAction::Show { json, .. }
    | DecisionsAction::Resolve { json, .. }) = action;
    // The questions are those of the profiles: with no file that names
    // them, "no question" is not known.
    if let Some(refusal) = refusal::unreadable_configuration(&loaded) {
        return refuse(refusal, json);
    }
    // With `--json`, stderr is for an error that is no answer.
    if let Some(issue) = &loaded.load_issue
        && !json
    {
        eprintln!("vapor: warning: {issue}");
    }
    match action {
        DecisionsAction::List { json, all } => {
            let report = decisions_cmd::list_decisions(&loaded, all);
            if json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&report).map_err(|e| e.to_string())?
                );
            } else {
                println!("{}", decisions_cmd::render_list(&report));
            }
            Ok(ExitCode::SUCCESS)
        }
        DecisionsAction::Show { id, profile, json } => {
            let decision = decisions_cmd::show_decision(&loaded, id, profile.as_deref())?;
            if json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&decision).map_err(|e| e.to_string())?
                );
            } else {
                println!("{}", decisions_cmd::render_show(&decision));
            }
            Ok(ExitCode::SUCCESS)
        }
        DecisionsAction::Resolve {
            id,
            choose,
            profile,
            mark,
            json,
        } => {
            let decision = match decisions_cmd::resolve_decision(
                &loaded,
                id,
                profile.as_deref(),
                decisions_cmd::Answer {
                    choice: &choose,
                    mark: mark.as_deref(),
                    look: &mut cloud_cmd::ask,
                },
            ) {
                Ok(decision) => decision,
                Err(refusal) => return refuse(refusal, json),
            };
            if json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&decision).map_err(|e| e.to_string())?
                );
            } else if decision.applied_at_ms.is_some() {
                println!("Applied {choose} for decision #{id}.");
            } else {
                println!(
                    "Recorded {choose} for decision #{id}; the daemon applies it on its next tick (or at its next start)."
                );
            }
            Ok(ExitCode::SUCCESS)
        }
    }
}

/// The end of a command that was refused. With `--json` the refusal is
/// an answer, as the one of `pause --json` is: it goes to stdout, and
/// stderr stays empty. The exit code is 1 in both forms.
fn refuse(refusal: impl Into<CloudRefusal>, json: bool) -> Result<ExitCode, String> {
    let refusal = refusal.into();
    if !json {
        return Err(refusal.message);
    }
    println!(
        "{}",
        serde_json::to_string_pretty(&refusal).map_err(|e| e.to_string())?
    );
    Ok(ExitCode::from(1))
}

fn dispatch_trash(action: TrashAction) -> Result<ExitCode, String> {
    let config_path = resolve_configuration_path();
    let loaded = vapor_shared::config::load_from(&config_path);
    let problems = refusal::configuration_problems(&loaded);
    let (TrashAction::List { json, .. }
    | TrashAction::Restore { json, .. }
    | TrashAction::Empty { json, .. }) = action;
    // The list names its problems itself, and with `--json` stderr is
    // for an error that is no answer.
    if let Some(issue) = &loaded.load_issue
        && !json
        && (problems.is_empty() || !matches!(action, TrashAction::List { .. }))
    {
        eprintln!("vapor: warning: {issue}");
    }
    // Names the folder of this install in the trash of a volume. With
    // none, the daemon never ran and discarded nothing there.
    let device_id = vapor_shared::device_id::persisted(&config_path).unwrap_or_default();
    let trash_root = vapor_shared::runtime_paths::trash_directory();
    let state_directory = vapor_shared::runtime_paths::state_directory();
    match action {
        TrashAction::List { location, json } => {
            let mut report = trash_cmd::list_trash(
                &loaded.config,
                problems.is_empty(),
                &trash_root,
                &device_id,
                &state_directory,
                location,
            );
            report.problems = problems;
            if json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&report).map_err(|e| e.to_string())?
                );
            } else {
                println!("{}", trash_cmd::render_list(&report));
            }
            Ok(ExitCode::SUCCESS)
        }
        TrashAction::Restore {
            id,
            profile,
            location,
            json,
        } => {
            let report = trash_cmd::restore(
                &loaded.config,
                problems.is_empty(),
                &trash_root,
                &device_id,
                &state_directory,
                &id,
                profile.as_deref(),
                location,
            );
            let report = match report {
                Ok(report) => report,
                Err(refusal) => return refuse(refusal, json),
            };
            if json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&report).map_err(|e| e.to_string())?
                );
            } else {
                println!("Restored {} to {}", report.id, report.restored_to.display());
            }
            Ok(ExitCode::SUCCESS)
        }
        TrashAction::Empty {
            profile,
            location,
            yes,
            mark,
            json,
        } => {
            // The trash can be the last copy of a file. Emptying it is
            // the one command here that cannot be undone, so it never
            // runs on a guess: a person confirms each place, or the
            // caller says yes.
            if !yes {
                use std::io::IsTerminal;
                if json || !std::io::stdin().is_terminal() {
                    return Err(
                        "emptying the trash deletes its files for good; pass --yes to confirm"
                            .to_string(),
                    );
                }
            }
            let to_empty = trash_cmd::empty_places(
                &loaded.config,
                problems.is_empty(),
                &trash_root,
                &device_id,
                &state_directory,
                profile.as_deref(),
                location,
            );
            if let Some(refusal) = to_empty.refusal(location) {
                return refuse(refusal, json);
            }
            let trash_cmd::ToEmpty {
                places,
                passed_over,
                ..
            } = to_empty;
            if let (Some(mark), Some(profile), Some(location)) = (&mark, &profile, location)
                && let Err(refusal) =
                    trash_cmd::refuse_another_set(&places, profile, location, mark)
            {
                return refuse(refusal, json);
            }
            if !json {
                for place in &passed_over {
                    println!("Passed over: {}", place.reason);
                }
            }
            if places.is_empty() && !json {
                println!(
                    "{}",
                    if passed_over.is_empty() {
                        "The trash is empty."
                    } else {
                        "Nothing was removed."
                    }
                );
                return Ok(ExitCode::SUCCESS);
            }
            let mut confirmed = Vec::new();
            for place in places {
                if yes
                    || profiles_cmd::Prompter::confirm(
                        &mut profiles_cmd::TerminalPrompter,
                        &place.question(),
                    )
                    .map_err(|e| e.to_string())?
                {
                    confirmed.push(place);
                }
            }
            if confirmed.is_empty() && !yes {
                println!("Nothing was removed.");
                return Ok(ExitCode::SUCCESS);
            }
            let mut report = trash_cmd::empty(confirmed);
            report.passed_over = passed_over;
            if json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&report).map_err(|e| e.to_string())?
                );
            } else {
                println!("Removed {} item(s) from the trash.", report.removed);
            }
            Ok(ExitCode::SUCCESS)
        }
    }
}

fn dispatch_uninstall(options: uninstall_cmd::Options, json: bool) -> Result<ExitCode, String> {
    use std::io::IsTerminal;

    #[cfg(any(target_os = "macos", target_os = "linux"))]
    let open_service = || {
        // No daemon binary: nothing is registered here.
        service_cmd::native_service(PathBuf::new())
            .map(Some)
            .map_err(|e| e.to_string())
    };
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    let open_service = || Ok(None);
    let report = match uninstall_cmd::Target::of_this_process(open_service) {
        Ok(target) => {
            let mut terminal = profiles_cmd::TerminalPrompter;
            let prompter = (!json && std::io::stdin().is_terminal())
                .then_some(&mut terminal as &mut dyn profiles_cmd::Prompter);
            uninstall_cmd::run(&target, &options, prompter, std::time::Instant::now())
        }
        Err(refusal) => {
            uninstall_cmd::Report::refused(vapor_shared::runtime_paths::vapor_directory(), refusal)
        }
    };
    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(&report).map_err(|e| e.to_string())?
        );
    } else if let Some(message) = report.message {
        return Err(message);
    } else {
        println!("{}", uninstall_cmd::render_text(&report, &options));
    }
    Ok(if report.code.is_none() {
        ExitCode::SUCCESS
    } else {
        ExitCode::from(1)
    })
}

fn dispatch_report(
    output: Option<std::path::PathBuf>,
    keep_paths: bool,
    json: bool,
) -> Result<ExitCode, String> {
    use vapor_cli::commands::report as support;

    // Live captures are best-effort and independent: a daemon that
    // answers one endpoint but fails another still contributes what it
    // could, and the failures are recorded rather than discarding the
    // successful captures.
    let mut capture_errors = Vec::new();
    let capture =
        |result: Result<String, String>, endpoint: &str, errors: &mut Vec<String>| match result {
            Ok(value) => Some(value),
            Err(error) => {
                errors.push(format!("{endpoint}: {error}"));
                None
            }
        };
    let status_json = capture(
        ipc_cmd::status()
            .map_err(|e| e.to_string())
            .and_then(|s| serde_json::to_string_pretty(&s).map_err(|e| e.to_string())),
        "status",
        &mut capture_errors,
    );
    let diagnostics_json = capture(
        ipc_cmd::diagnostics()
            .map_err(|e| e.to_string())
            .and_then(|d| serde_json::to_string_pretty(&d).map_err(|e| e.to_string())),
        "diagnostics",
        &mut capture_errors,
    );
    let timeline_json = capture(
        ipc_cmd::timeline(None)
            .map_err(|e| e.to_string())
            .and_then(|t| serde_json::to_string_pretty(&t).map_err(|e| e.to_string())),
        "timeline",
        &mut capture_errors,
    );
    let live = Some(support::LiveCaptures {
        status_json,
        diagnostics_json,
        timeline_json,
        capture_errors,
    });

    let vapor_dir = vapor_shared::runtime_paths::vapor_directory();
    let default_root = vapor_dir.join(vapor_shared::constants::runtime::REPORTS_DIRECTORY_NAME);
    let output_root = output.unwrap_or_else(|| default_root.clone());
    let timestamp_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis() as u64)
        .map_err(|_| "system clock is before the Unix epoch".to_string())?;
    let paths = if keep_paths {
        support::Paths::Keep
    } else {
        support::Paths::Redact
    };
    let report = support::write_support_report(&vapor_dir, &output_root, live, timestamp_ms, paths)
        .map_err(|e| format!("cannot write the support report: {e}"))?;
    // Only the directory Vapor owns is pruned; one the user named is
    // theirs to keep in order.
    if output_root == default_root {
        support::prune_old_reports(&default_root);
    }

    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(&report).map_err(|e| e.to_string())?
        );
    } else {
        print!("{}", support::render_report(&report));
    }
    Ok(ExitCode::SUCCESS)
}

fn dispatch_status(json: bool) -> Result<ExitCode, String> {
    let status = ipc_cmd::status().map_err(|e| e.to_string())?;
    if json {
        let serialized = serde_json::to_string_pretty(&status).map_err(|e| e.to_string())?;
        println!("{serialized}");
    } else {
        println!("{}", ipc_cmd::render_status(&status));
    }
    Ok(ExitCode::SUCCESS)
}

/// `dispatch_ack` with a `--json` form for the app shim: the ack as the
/// daemon sent it, exit 0 when accepted and 1 otherwise, like the text
/// form.
fn dispatch_ack_json(
    command: &str,
    result: Result<vapor_ipc::AckResponse, ipc_cmd::IpcCliError>,
    json: bool,
) -> Result<ExitCode, String> {
    if !json {
        return dispatch_ack(command, result);
    }
    let ack = result.map_err(|e| e.to_string())?;
    let serialized = serde_json::to_string_pretty(&ack).map_err(|e| e.to_string())?;
    println!("{serialized}");
    Ok(if ack.accepted {
        ExitCode::SUCCESS
    } else {
        ExitCode::from(1)
    })
}

fn dispatch_ack(
    command: &str,
    result: Result<vapor_ipc::AckResponse, ipc_cmd::IpcCliError>,
) -> Result<ExitCode, String> {
    let ack = result.map_err(|e| e.to_string())?;
    if ack.accepted {
        println!("{command}: ok ({})", ack.note);
        Ok(ExitCode::SUCCESS)
    } else {
        eprintln!("{command}: not accepted; {}", ack.note);
        Ok(ExitCode::from(1))
    }
}

fn dispatch_timeline(
    files: bool,
    events: bool,
    after: Option<&str>,
    json: bool,
) -> Result<ExitCode, String> {
    let mut timeline = ipc_cmd::timeline(after).map_err(|e| e.to_string())?;
    if files || events {
        timeline
            .entries
            .retain(|entry| ipc_cmd::is_synced_file(entry) == files);
    }
    if json {
        let serialized = serde_json::to_string_pretty(&timeline).map_err(|e| e.to_string())?;
        println!("{serialized}");
    } else {
        println!("{}", ipc_cmd::render_timeline(&timeline));
    }
    Ok(ExitCode::SUCCESS)
}

fn dispatch_diagnostics(json: bool) -> Result<ExitCode, String> {
    let diagnostics = ipc_cmd::diagnostics().map_err(|e| e.to_string())?;
    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(&diagnostics).map_err(|e| e.to_string())?
        );
    } else {
        println!("{}", ipc_cmd::render_diagnostics(&diagnostics));
    }
    Ok(ExitCode::SUCCESS)
}

fn dispatch_logs(tail: Option<usize>) -> Result<ExitCode, String> {
    match tail {
        // Bounded: the backward chunk-scan returns at most `n` lines.
        Some(line_count) => {
            let contents = ipc_cmd::tail_logs(Some(line_count)).map_err(|e| e.to_string())?;
            if contents.is_empty() {
                println!("(no log lines yet)");
            } else {
                println!("{contents}");
            }
        }
        // Stream the whole file so `vapor logs` on a large log does not
        // spike CLI memory by the full file size.
        None => {
            use std::io::Write;
            let stdout = std::io::stdout();
            let mut lock = stdout.lock();
            let wrote = ipc_cmd::stream_full_log(&mut lock).map_err(|e| e.to_string())?;
            if wrote {
                let _ = lock.flush();
            } else {
                let _ = writeln!(lock, "(no log lines yet)");
            }
        }
    }
    Ok(ExitCode::SUCCESS)
}

fn serve_expired_sign_in_page(port: u16) -> Result<ExitCode, String> {
    let until = std::time::Instant::now()
        + std::time::Duration::from_secs(
            vapor_shared::constants::provider::EXPIRED_SIGN_IN_PAGE_SECONDS,
        );
    auth_cmd::serve_expired_page(port, until)?;
    Ok(ExitCode::SUCCESS)
}

fn dispatch_auth(action: AuthAction) -> Result<ExitCode, String> {
    // Needs no configuration and no secret store, and opens neither.
    if let AuthAction::Expired { port } = action {
        return serve_expired_sign_in_page(port);
    }
    let loaded = vapor_shared::config::load_from(&resolve_configuration_path());
    let json = match &action {
        AuthAction::Login { json, .. }
        | AuthAction::Status { json, .. }
        | AuthAction::Account { json, .. }
        | AuthAction::Logout { json, .. } => *json,
        AuthAction::Expired { .. } => false,
    };
    // With no file that names the profiles, each sign-in would read as
    // one that is for no profile.
    if let Some(refusal) = refusal::unreadable_configuration(&loaded) {
        return refuse(refusal, json);
    }
    if let Some(issue) = &loaded.load_issue
        && !json
    {
        eprintln!("vapor: warning: {issue}");
    }
    if let AuthAction::Account {
        profile, provider, ..
    } = action
    {
        return dispatch_account(&loaded, profile.as_deref(), provider.as_deref(), json);
    }
    match run_auth(action, &loaded) {
        Ok(said) => {
            println!("{said}");
            Ok(ExitCode::SUCCESS)
        }
        Err(refusal) => refuse(refusal, json),
    }
}

/// Runs a command of `vapor auth` and gives what it says on stdout.
fn run_auth(
    action: AuthAction,
    loaded: &vapor_shared::config::VaporConfigLoadResult,
) -> Result<String, refusal::Refusal> {
    let config = &loaded.config;
    let print_json = |value: serde_json::Result<String>| {
        value.map_err(|error| refusal::Refusal {
            code: vapor_shared::constants::auth::REFUSAL_SIGN_IN_FAILED,
            message: error.to_string(),
        })
    };
    let (store, no_store) = auth_cmd::build_native_store();
    match action {
        AuthAction::Login {
            profile,
            provider,
            token,
            browser,
            json,
        } => {
            let watch = |profile_id: &str, is_of_a_profile| {
                vapor_daemon::profile_removal::SignInWatch::begin(
                    &vapor_shared::runtime_paths::state_directory(),
                    &resolve_configuration_path(),
                    profile_id,
                    is_of_a_profile,
                )
                .map_err(auth_cmd::AuthError::from)
            };
            // Asked before the profile is looked up: an id whose removal
            // is not over is no id that nobody knows.
            if let Some(profile_id) = &profile {
                watch(profile_id, false)?;
            }
            let account = auth_cmd::login_target(config, profile.as_deref(), provider.as_deref())?;
            let watch = watch(
                &account.profile_id,
                vapor_daemon::profile_removal::is_in_the_configuration(config, &account.profile_id),
            )?;
            // A token on the command line is refused before the store is
            // asked.
            refuse_a_token_argument("vapor auth login", token.as_deref())?;
            // A sign-in that is gone when this command ends is none.
            if let Some(reason) = no_store {
                return Err(refusal::Refusal {
                    code: vapor_shared::constants::auth::REFUSAL_STORE_UNAVAILABLE,
                    message: format!("this host keeps no sign-in: {reason}"),
                });
            }
            // Google Drive without `--token -` runs the full
            // OAuth-PKCE browser flow, but only interactively. When stdin
            // is not a TTY (`echo "$TOKEN" | vapor auth login`, CI,
            // automation) fall back to the documented stdin read instead of
            // binding a loopback listener and blocking forever on a browser
            // redirect that will never come. `--browser` is the caller
            // saying a person is at the browser (the app's Sign in button).
            use std::io::IsTerminal;
            let interactive_gdrive = account.provider == vapor_shared::constants::provider::GDRIVE
                && token.is_none()
                && (browser || std::io::stdin().is_terminal());
            auth_cmd::login_with(store.as_ref(), &account, &watch, || {
                if interactive_gdrive {
                    auth_cmd::run_gdrive_pkce_flow()
                } else {
                    if token.is_none() && !json {
                        eprintln!("vapor: reading token from stdin (end with newline / EOF)");
                    }
                    read_auth_token().map(auth_cmd::NewSignIn::from)
                }
            })?;
            ipc_cmd::sign_in_changed(&account.profile_id);
            let said = auth_cmd::render_login(config, &account);
            let signed_in = auth_cmd::AuthStatusEntry {
                profile_id: account.profile_id,
                provider: account.provider,
                state: vapor_shared::constants::auth::STATE_SIGNED_IN,
            };
            if json {
                print_json(serde_json::to_string_pretty(&signed_in))
            } else {
                Ok(said)
            }
        }
        AuthAction::Logout {
            profile,
            provider,
            json,
        } => {
            // The stand-in store holds nothing: a sign-out from it would
            // say that there was none to remove.
            if let Some(reason) = no_store {
                return Err(refusal::Refusal {
                    code: vapor_shared::constants::auth::REFUSAL_STORE_UNAVAILABLE,
                    message: format!("this host keeps no sign-in: {reason}"),
                });
            }
            let provider = provider
                .as_deref()
                .map(profiles_cmd::known_provider)
                .transpose()
                .map_err(|error| auth_cmd::AuthError::Invalid(error.to_string()))?;
            let profile = auth_cmd::logout_target(store.as_ref(), config, profile.as_deref())?;
            let removed = auth_cmd::logout_from(store.as_ref(), &profile, provider.as_deref())?;
            if removed
                && ipc_cmd::sign_in_changed(&profile)
                && auth_cmd::is_the_sign_in_in_use(config, &profile, provider.as_deref())
            {
                ipc_cmd::wait_for_the_sign_out(&profile);
            }
            if json {
                print_json(serde_json::to_string_pretty(&auth_cmd::SignedOut {
                    profile_id: profile,
                    removed,
                }))
            } else {
                Ok(auth_cmd::render_logout(
                    &profile,
                    provider.as_deref(),
                    removed,
                ))
            }
        }
        AuthAction::Status { profile, json } => {
            let report = auth_cmd::AuthStatusReport {
                problem: no_store.map(|reason| format!("this host keeps no sign-in: {reason}")),
                ..auth_cmd::status_from(
                    store.as_ref(),
                    config,
                    &vapor_daemon::profile_removal::open_removals(
                        &vapor_shared::runtime_paths::state_directory(),
                        loaded,
                    ),
                    profile.as_deref(),
                )?
            };
            if json {
                print_json(serde_json::to_string_pretty(&report))
            } else {
                if let Some(problem) = &report.problem {
                    eprintln!("vapor: note: {problem}");
                }
                Ok(auth_cmd::render_status(&report))
            }
        }
        // Answered before this.
        AuthAction::Account { .. } | AuthAction::Expired { .. } => Ok(String::new()),
    }
}

fn dispatch_account(
    loaded: &vapor_shared::config::VaporConfigLoadResult,
    profile: Option<&str>,
    provider: Option<&str>,
    json: bool,
) -> Result<ExitCode, String> {
    let (store, no_store) = auth_cmd::build_native_store();
    let removals = vapor_daemon::profile_removal::open_removals(
        &vapor_shared::runtime_paths::state_directory(),
        loaded,
    );
    let report = auth_cmd::account_target(
        store.as_ref(),
        no_store.as_deref(),
        &loaded.config,
        &removals,
        profile,
        provider,
    )
    .map_err(|error| CloudRefusal::from(refusal::Refusal::from(error)))
    .and_then(|account| auth_cmd::account_report(account, &mut cloud_cmd::ask));
    let report = match report {
        Ok(report) => report,
        Err(refusal) => return refuse(refusal, json),
    };
    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(&report).map_err(|e| e.to_string())?
        );
    } else {
        println!("{}", report.render_text());
    }
    Ok(ExitCode::SUCCESS)
}

/// Reads the login token from stdin: one line.
fn read_auth_token() -> Result<String, refusal::Refusal> {
    use std::io::BufRead;
    let mut line = String::new();
    std::io::stdin()
        .lock()
        .read_line(&mut line)
        .map_err(|error| refusal::Refusal {
            code: vapor_shared::constants::auth::REFUSAL_SIGN_IN_FAILED,
            message: format!("failed to read token from stdin: {error}"),
        })?;
    let token = line.trim();
    if token.is_empty() {
        return Err(refusal::Refusal {
            code: vapor_shared::constants::auth::REFUSAL_INVALID_REQUEST,
            message: "no token provided on stdin".to_string(),
        });
    }
    Ok(token.to_string())
}

/// Refuses a token given to `--token` as a value. Only `-`, a read of
/// stdin, is taken: an argument is visible in the process list and
/// stays in the shell history.
fn refuse_a_token_argument(command: &str, token: Option<&str>) -> Result<(), refusal::Refusal> {
    if token.is_some_and(|value| value != "-") {
        return Err(refusal::Refusal {
            code: vapor_shared::constants::auth::REFUSAL_INVALID_REQUEST,
            message: format!(
                "a token on the command line is visible in the process list and the shell \
                 history; pipe it on stdin instead: `<command that prints the token> | {command} \
                 --token -`"
            ),
        });
    }
    Ok(())
}

/// What a `vapor service` subcommand asks for.
#[cfg(any(target_os = "macos", target_os = "linux"))]
enum ServiceRequest {
    Command(ServiceCommand),
    /// `install` and `uninstall`: doors that set `autoLaunch`.
    AutoLaunch {
        wanted: bool,
    },
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn dispatch_service(action: ServiceAction) -> Result<ExitCode, String> {
    let _ = action;
    Err(
        "`vapor service` needs a native service manager; Windows lands with that surface"
            .to_string(),
    )
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
fn dispatch_service(action: ServiceAction) -> Result<ExitCode, String> {
    let mut check_loop: Option<Duration> = None;
    #[cfg(target_os = "linux")]
    let mut linger_choice: Option<bool> = None;
    let (request, json) = match action {
        ServiceAction::Bootstrap { json } => {
            (ServiceRequest::Command(ServiceCommand::Bootstrap), json)
        }
        ServiceAction::Install {
            json,
            #[cfg(target_os = "linux")]
            linger,
        } => {
            #[cfg(target_os = "linux")]
            {
                linger_choice = linger.map(Switch::is_on);
            }
            (ServiceRequest::AutoLaunch { wanted: true }, json)
        }
        ServiceAction::Uninstall { json } => (ServiceRequest::AutoLaunch { wanted: false }, json),
        ServiceAction::Start { json } => (ServiceRequest::Command(ServiceCommand::Start), json),
        ServiceAction::Stop { json } => (ServiceRequest::Command(ServiceCommand::Stop), json),
        ServiceAction::Restart { json } => (ServiceRequest::Command(ServiceCommand::Restart), json),
        ServiceAction::Status { json } => (ServiceRequest::Command(ServiceCommand::Status), json),
        ServiceAction::Check {
            json,
            keep_looping,
            interval,
        } => {
            if keep_looping {
                check_loop = Some(Duration::from_secs(interval.unwrap_or(
                    vapor_shared::constants::service::HEALTH_TICK_INTERVAL_SECONDS,
                )));
            } else if interval.is_some() {
                return Err("--interval only means something with --loop".to_string());
            }
            (ServiceRequest::Command(ServiceCommand::Check), json)
        }
        ServiceAction::Acknowledge { json } => {
            (ServiceRequest::Command(ServiceCommand::Acknowledge), json)
        }
    };

    {
        let daemon_binary = locate_daemon_binary().ok_or_else(|| {
            "vapord binary not found near the running CLI; install via the macOS app or set PATH"
                .to_string()
        })?;
        let service = service_cmd::native_service(daemon_binary).map_err(|e| e.to_string())?;
        if let Some(interval) = check_loop {
            // A supervisor that the service manager started always
            // reaches it; one run by hand with another HOME has nothing
            // to supervise.
            let jobs = match &service.jobs {
                Ok(jobs) => jobs,
                Err(reason) => {
                    eprintln!("vapor: {reason}");
                    return Ok(ExitCode::SUCCESS);
                }
            };
            let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
            let flag = stop.clone();
            vapor_platform::ProcessSupervisor::register_shutdown_handler(
                &vapor_platform::NativeProcessSupervisor::new(),
                move || flag.store(true, std::sync::atomic::Ordering::SeqCst),
            )
            .map_err(|e| e.to_string())?;
            // A supervisor that starts after an update is the new
            // build: a daemon of the old one still runs, and is replaced
            // here. The supervisor of the old build ended itself when
            // it saw its binary replaced, which is what started this one.
            // An error here (a daemon slow to exit) does not end the
            // supervisor: the replacement left the daemon meant to run,
            // and the ticks below start it.
            if let Err(error) = service_cmd::replace_daemon_of_another_build(
                &service.manager,
                jobs.daemon.as_ref(),
                running_daemon_build().as_deref(),
                Instant::now(),
            ) {
                eprintln!("vapor: warning: replacing the daemon of another build: {error}");
            }
            let binary = vapor_cli::commands::daemon_binary::cli_path();
            let started_as = binary.as_deref().map(service_cmd::BinaryStamp::of);
            let updated = || match (&binary, &started_as) {
                (Some(path), Some(stamp)) => stamp.replaced_by(&service_cmd::BinaryStamp::of(path)),
                _ => false,
            };
            service_cmd::check_loop(
                &service.manager,
                jobs.daemon.as_ref(),
                service_cmd::SupervisorWatch::every(interval),
                json,
                &stop,
                &updated,
                &|| ipc_cmd::daemon_answers(),
            )
            .map_err(|e| e.to_string())?;
            return Ok(ExitCode::SUCCESS);
        }
        let now = Instant::now();
        let outcome = match request {
            ServiceRequest::AutoLaunch { wanted } => {
                let running_build = if wanted { running_daemon_build() } else { None };
                let result = service_cmd::set_auto_launch(
                    wanted,
                    service_cmd::AutoLaunchDoor::Service,
                    &service,
                    running_build.as_deref(),
                    now,
                )
                .map_err(|e| e.to_string())?;
                // On stderr: stdout carries the answer a surface parses.
                for note in &result.notes {
                    eprintln!("vapor: {note}");
                }
                if wanted {
                    #[cfg(target_os = "linux")]
                    let linger = linger_choice;
                    #[cfg(not(target_os = "linux"))]
                    let linger = None;
                    for note in installed_notes(&service, linger) {
                        eprintln!("vapor: {note}");
                    }
                }
                service_cmd::ServiceCommandOutcome::Action(result.action)
            }
            ServiceRequest::Command(ServiceCommand::Status) => match &service.jobs {
                Ok(jobs) => {
                    let mut outcome = service_cmd::dispatch(
                        ServiceCommand::Status,
                        &service.manager,
                        jobs.daemon.as_ref(),
                        now,
                    )
                    .map_err(|e| e.to_string())?;
                    if let service_cmd::ServiceCommandOutcome::Status(report) = &mut outcome {
                        service_cmd::complete_status(report, jobs).map_err(|e| e.to_string())?;
                        if report.status == vapor_platform::ServiceStatus::Running {
                            report.answers = Some(ipc_cmd::daemon_answers());
                        }
                    }
                    outcome
                }
                Err(reason) => service_cmd::ServiceCommandOutcome::Status(
                    service_cmd::not_reached_status(&service.manager, reason, now),
                ),
            },
            ServiceRequest::Command(ServiceCommand::Bootstrap) => {
                let jobs = service.reached().map_err(|e| e.to_string())?;
                service_cmd::bootstrap_with_supervisor(
                    &service.manager,
                    jobs.daemon.as_ref(),
                    jobs.supervisor.as_ref(),
                    &vapor_shared::config::load_from(&resolve_configuration_path()),
                    running_daemon_build().as_deref(),
                    now,
                )
                .map_err(|e| e.to_string())?
            }
            ServiceRequest::Command(command) => {
                let jobs = service.reached().map_err(|e| e.to_string())?;
                let outcome =
                    service_cmd::dispatch(command, &service.manager, jobs.daemon.as_ref(), now)
                        .map_err(|e| e.to_string())?;
                if let service_cmd::ServiceCommandOutcome::Action(result) = &outcome {
                    service_cmd::confirm_started(command, result, &daemon_answers_within)?;
                }
                if let Some(note) =
                    service_cmd::start_that_does_not_follow(&outcome, &service.manager, now)
                {
                    eprintln!("vapor: {note}");
                }
                outcome
            }
        };
        if json {
            let serialized = serde_json::to_string_pretty(&service_cmd::render_json(&outcome))
                .map_err(|e| e.to_string())?;
            println!("{serialized}");
        } else {
            println!("{}", service_cmd::render_text(&outcome));
        }
        Ok(ExitCode::SUCCESS)
    }
}

/// The lines after a door registered the jobs: the secret store that
/// the daemon job kept, and, on Linux, lingering.
#[cfg(any(target_os = "macos", target_os = "linux"))]
fn installed_notes(service: &service_cmd::Service, linger: Option<bool>) -> Vec<String> {
    let mut notes = Vec::new();
    if let Ok(jobs) = &service.jobs
        && let Some(note) = service_cmd::kept_secret_command_note(
            std::env::var(vapor_shared::constants::env::VAPOR_SECRETS_COMMAND)
                .ok()
                .as_deref(),
            &vapor_platform::ServiceInstaller::installed_environment(jobs.daemon.as_ref())
                .unwrap_or_default(),
        )
    {
        notes.push(note);
    }
    #[cfg(target_os = "linux")]
    notes.extend(linger_note(&service_cmd::apply_linger(linger)));
    #[cfg(not(target_os = "linux"))]
    let _ = linger;
    notes
}

/// `vapor config set autoLaunch`: the key, and the service to match.
fn set_auto_launch_key(path: &std::path::Path, value: &str) -> Result<ExitCode, String> {
    let wanted = config_cmd::parse_switch(vapor_shared::constants::config::KEY_AUTO_LAUNCH, value)
        .map_err(|e| e.to_string())?;
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    {
        let _ = path;
        let daemon = match locate_daemon_binary() {
            Some(daemon) => daemon,
            None if wanted => {
                return Err(
                    "autoLaunch keeps its value: vapord binary not found near the running CLI"
                        .to_string(),
                );
            }
            // Nothing is installed.
            None => PathBuf::new(),
        };
        let service = service_cmd::native_service(daemon).map_err(|e| e.to_string())?;
        let running_build = if wanted { running_daemon_build() } else { None };
        let outcome = service_cmd::set_auto_launch(
            wanted,
            service_cmd::AutoLaunchDoor::Key,
            &service,
            running_build.as_deref(),
            Instant::now(),
        )
        .map_err(|e| e.to_string())?;
        println!("autoLaunch is {wanted}");
        let mut notes = outcome.notes;
        if wanted {
            notes.extend(installed_notes(&service, None));
        }
        for note in notes {
            eprintln!("vapor: {note}");
        }
        Ok(ExitCode::SUCCESS)
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        // No service here: the key is all there is.
        let _ = wanted;
        config_cmd::set(
            path,
            vapor_shared::constants::config::KEY_AUTO_LAUNCH,
            value,
        )
        .map_err(|e| e.to_string())?;
        println!(
            "{}",
            config_cmd::set_hint(
                path,
                vapor_shared::constants::config::KEY_AUTO_LAUNCH,
                value
            )
        );
        Ok(ExitCode::SUCCESS)
    }
}

/// Whether a daemon answers on the socket within `wait`: a daemon that
/// was just started needs a moment to open it.
#[cfg(any(target_os = "macos", target_os = "linux"))]
fn daemon_answers_within(wait: Duration) -> bool {
    let deadline = Instant::now() + wait;
    loop {
        if ipc_cmd::daemon_answers() {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// The build of the daemon that answers on the socket, or `None` when
/// none answers. A daemon that refuses the handshake speaks another IPC
/// version, so it is another build too.
#[cfg(any(target_os = "macos", target_os = "linux"))]
fn running_daemon_build() -> Option<String> {
    match ipc_cmd::status() {
        Ok(status) => Some(status.daemon),
        Err(vapor_cli::commands::IpcCliError::Client(
            vapor_ipc::ClientError::IncompatibleVersion(_),
        )) => Some("another IPC version".to_string()),
        Err(_) => None,
    }
}

/// What to tell the user about lingering after an install, when there
/// is something to tell.
#[cfg(target_os = "linux")]
fn linger_note(outcome: &service_cmd::LingerOutcome) -> Option<String> {
    match outcome {
        service_cmd::LingerOutcome::On => {
            Some("lingering is on, so the daemon keeps running after you log out".to_string())
        }
        service_cmd::LingerOutcome::Off => None,
        service_cmd::LingerOutcome::Refused(reason) => Some(format!(
            "warning: the system did not turn lingering on ({reason}); the daemon stops when \
             you log out. An administrator can turn it on: sudo loginctl enable-linger $USER"
        )),
    }
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
fn locate_daemon_binary() -> Option<PathBuf> {
    use vapor_cli::commands::daemon_binary::{self, DaemonBinarySource};
    let daemon = daemon_binary::locate()?;
    if daemon.source == DaemonBinarySource::SearchPath {
        eprintln!(
            "vapor: warning: using vapord from PATH ({}) instead of a sibling of this \
             binary; the service definition will pin this path.",
            daemon.path.display()
        );
    }
    Some(daemon.path)
}
