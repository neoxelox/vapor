//! The scenario model: what a scenario declares, and the context it
//! runs in. A scenario is one behavior, proven black-box, with its own
//! sandbox. The context owns every daemon the scenario starts and runs
//! the shared epilogue (clean shutdown, tree oracle, log hygiene,
//! failed-intent check) after the scenario body returns.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use vapor_shared::constants;

use crate::cli::Cli;
use crate::cloud::CloudSide;
use crate::daemon::{Daemon, DaemonKind, Signal};
use crate::db::StateDb;
use crate::drive::DriveRun;
use crate::host::{Host, Need};
use crate::logs;
use crate::oracle::{ListedFile, OracleOptions, TreeOracle};
use crate::sandbox::{Home, Sandbox};
use crate::wait;
use crate::{Failure, ensure};

/// How long a daemon gets to reach `Running` after spawn.
pub const STARTUP_TIMEOUT: Duration = Duration::from_secs(30);
/// How long a converge wait gets by default.
pub const CONVERGE_TIMEOUT: Duration = Duration::from_secs(30);
/// Grace period for a clean SIGTERM shutdown.
pub const SHUTDOWN_GRACE: Duration = Duration::from_secs(10);
/// How long the queue must stay empty with no new intent for `settle`
/// to call a home quiet. Longer than the code/text and document
/// debounce windows; scenarios that touch files of the "other" class
/// (no or unknown extension, 4 s window) pass a longer quiet window.
pub const SETTLE_QUIET: Duration = Duration::from_millis(3_000);
/// Concurrent transfers per direction a sandbox daemon gets.
pub const SANDBOX_CONCURRENT_TRANSFERS: usize = 2;
/// How long `vapor auth login --token -` may take. It stores one value
/// and makes no request; a call that takes longer waits on something
/// that nobody answers.
pub const SIGN_IN_LIMIT: Duration = Duration::from_secs(30);

/// Enqueue-counter snapshot; see `Ctx::mark`.
#[derive(Clone, Copy, Debug)]
pub struct Mark {
    pub high_water: i64,
}

/// What the scenario's verdict means for the run.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Expect {
    /// Must pass.
    Pass,
    /// Documents a known gap: the scenario asserts the behavior the
    /// product should have and is expected to fail until the named
    /// work lands. An unexpected pass is reported so the marker gets
    /// removed. The string names the tracked task.
    KnownGap(&'static str),
}

pub type ScenarioFn = fn(&mut Ctx) -> Result<(), Failure>;

#[derive(Clone, Copy, Debug)]
pub struct Scenario {
    /// Stable id (`S03`, `R02`) used by `--only` and in reports.
    pub id: &'static str,
    /// Kebab-case name.
    pub name: &'static str,
    /// One line stating the invariant a pass proves.
    pub proves: &'static str,
    pub needs: &'static [Need],
    pub expect: Expect,
    pub run: ScenarioFn,
}

/// Which trees the epilogue compares.
#[derive(Clone, Debug)]
pub enum OracleMode {
    /// Every home the scenario started a daemon for, local vs cloud.
    AllHomes,
    /// Only these homes (by label).
    Homes(Vec<String>),
    /// No comparison, with the reason a reader will see.
    Skip(String),
}

/// Paths and binaries the run provides to every scenario.
#[derive(Clone, Debug)]
pub struct RunPaths {
    pub repo_root: PathBuf,
    pub cli_bin: PathBuf,
    pub vapord_bin: PathBuf,
    /// The daemon flavour scenarios start by default.
    pub daemon_kind: DaemonKind,
    /// For a scenario that draws its steps. The same seed gives the same steps.
    pub seed: u64,
}

pub struct Ctx {
    pub host: Host,
    pub paths: RunPaths,
    pub sandbox: Sandbox,
    pub primary: Home,
    daemons: Vec<Daemon>,
    homes: BTreeMap<String, Home>,
    allowed_warnings: Vec<String>,
    allowed_errors: Vec<String>,
    /// Homes whose `failed_intents` may be non-zero at the end.
    tolerate_failed_intents: Vec<String>,
    oracle_mode: OracleMode,
    oracle_options: OracleOptions,
    pub notes: Vec<String>,
    /// Whether the scenario drew its steps with the seed of the run.
    has_read_the_seed: bool,
    /// Resources (disk images) that must outlive the daemons and are
    /// released after the epilogue.
    keep_alive: Vec<Box<dyn std::any::Any>>,
    /// The Google Drive side of the run, in a run with that provider.
    drive: Option<Arc<DriveRun>>,
    /// The other device of each home whose cloud folder is no directory
    /// on this machine, by the label of the home.
    cloud_sides: BTreeMap<String, Arc<CloudSide>>,
    /// The secret store of each home, by the label of the home. It
    /// lives in this process and ends with the scenario.
    secret_stores: BTreeMap<String, crate::secret_agent::SandboxSecrets>,
}

impl Ctx {
    pub fn new(host: Host, paths: RunPaths, sandbox: Sandbox) -> Result<Self, Failure> {
        let primary = sandbox.home("primary")?;
        let mut ctx = Self {
            host,
            paths,
            sandbox,
            primary: primary.clone(),
            daemons: Vec::new(),
            homes: BTreeMap::new(),
            allowed_warnings: Vec::new(),
            allowed_errors: Vec::new(),
            tolerate_failed_intents: Vec::new(),
            oracle_mode: OracleMode::AllHomes,
            oracle_options: OracleOptions {
                extra_ignore_rules: Vec::new(),
                compare_mode: cfg!(unix),
            },
            notes: Vec::new(),
            has_read_the_seed: false,
            keep_alive: Vec::new(),
            drive: None,
            cloud_sides: BTreeMap::new(),
            secret_stores: BTreeMap::new(),
        };
        let primary = ctx.with_a_store(primary)?;
        ctx.homes.insert(primary.label.clone(), primary.clone());
        ctx.primary = primary;
        Ok(ctx)
    }

    /// `home` with a secret store of its own in this process, which the
    /// product reaches as an external program. So no process of a
    /// sandbox reaches a store of the person who runs the suite: not
    /// their login keychain, and not a program that their environment
    /// names. A host with no Unix sockets has no such store, and runs
    /// no scenario that needs one.
    fn with_a_store(&mut self, home: Home) -> Result<Home, Failure> {
        #[cfg(unix)]
        let home = {
            let mut home = home;
            let secrets = crate::secret_agent::SandboxSecrets::start()?;
            home.extra_env.insert(
                constants::env::VAPOR_SECRETS_COMMAND.to_string(),
                secrets.command()?,
            );
            self.secret_stores.insert(home.label.clone(), secrets);
            home
        };
        Ok(home)
    }

    /// Gives the scenario the Google Drive side of the run.
    pub fn with_drive(mut self, drive: Arc<DriveRun>) -> Self {
        self.drive = Some(drive);
        self
    }

    /// The Google Drive side of the run. A scenario that calls this
    /// declares [`Need::Gdrive`].
    pub fn drive(&self) -> Result<Arc<DriveRun>, Failure> {
        self.drive
            .clone()
            .ok_or_else(|| Failure::new("this scenario needs a run with --provider gdrive"))
    }

    /// Makes the cloud folder of `home` a folder in Google Drive: one
    /// of its own under the folder of the run. Returns the home with
    /// that folder as its cloud root, and the other device that acts on
    /// the folder. The folder is there when this returns, so the daemon
    /// finds it and makes none.
    pub fn drive_home(&mut self, home: &Home) -> Result<(Home, Arc<CloudSide>), Failure> {
        let drive = self.drive()?;
        let scenario = self
            .sandbox
            .root
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        let name = if home.label == "primary" {
            scenario
        } else {
            format!("{scenario}-{}", home.label)
        };
        let cloud_root = drive.scenario_root(&name);
        let side = Arc::new(
            drive.cloud_side(
                &cloud_root,
                &self
                    .sandbox
                    .root
                    .join(format!("{}-other-device", home.label)),
            )?,
        );
        // The sign-in of this home goes to the store that the home got
        // when it was made, in the memory of this process. No keychain
        // and no file.
        ensure!(
            self.secret_stores.contains_key(&home.label),
            "home '{}' has no secret store of the harness",
            home.label
        );
        let mut home = home.clone();
        home.cloud = PathBuf::from(&cloud_root);
        self.cloud_sides.insert(home.label.clone(), side.clone());
        self.register_home(home.clone());
        if home.label == self.primary.label {
            self.primary = home.clone();
        }
        Ok((home, side))
    }

    /// Makes `side` the other device of `home` from now on, for the
    /// oracle and the dump of a failure: the cloud folder of `home` is
    /// another folder at the same path now.
    pub fn replace_cloud_side(&mut self, home: &Home, side: Arc<CloudSide>) {
        self.cloud_sides.insert(home.label.clone(), side);
    }

    /// The sign-in that the store of `home` holds now, as the product
    /// wrote it. For a comparison only: a scenario never prints it.
    pub fn stored_sign_in(&self, home: &Home) -> Option<String> {
        self.secret_stores.get(&home.label)?.the_one_value()
    }

    /// The names of the secrets that the store of `home` holds now.
    pub fn stored_names(&self, home: &Home) -> Vec<String> {
        self.secret_stores
            .get(&home.label)
            .map(crate::secret_agent::SandboxSecrets::names)
            .unwrap_or_default()
    }

    /// Signs the profile of `home` in with `document`, the JSON that
    /// `vapor auth login --token -` reads. The document goes to the
    /// command on its standard input and nowhere else.
    pub fn drive_sign_in(&self, home: &Home, document: &str) -> Result<(), Failure> {
        self.drive_sign_in_as(home, None, document)
    }

    /// Signs `profile` of `home` in, or its only profile with `None`.
    /// Each profile of a home signs in one time.
    pub fn drive_sign_in_as(
        &self,
        home: &Home,
        profile: Option<&str>,
        document: &str,
    ) -> Result<(), Failure> {
        crate::secret_agent::ensure_in_use(&self.cli_for(home))?;
        let stored_before = self
            .secret_stores
            .get(&home.label)
            .map_or(0, |store| store.names().len());
        let mut command = std::process::Command::new(&self.paths.cli_bin);
        command.args(["auth", "login", "--token", "-"]);
        if let Some(profile) = profile {
            command.args(["--profile", profile]);
        }
        home.apply_env(&mut command);
        let finished = crate::process::run_bounded(
            command,
            Some(format!("{document}\n").as_bytes()),
            SIGN_IN_LIMIT,
            "vapor auth login --token -",
        )?;
        let said = format!("{}{}", finished.stdout, finished.stderr);
        ensure!(
            finished.status.success(),
            "vapor auth login --token - exited {}: {}",
            finished.status,
            said.trim()
        );
        // The sign-in is in the store of this sandbox and in no other
        // place: the product named the store that the harness gave it.
        // The only profile of a home can sign in again, in place of
        // its sign-in before.
        let stored = if profile.is_some() {
            stored_before + 1
        } else {
            1
        };
        ensure!(
            self.secret_stores
                .get(&home.label)
                .is_some_and(|store| store.names().len() == stored),
            "vapor auth login did not put the sign-in into the store of the sandbox"
        );
        Ok(())
    }

    // ----- homes and processes -----

    /// Provisions an additional home under this scenario's sandbox.
    pub fn new_home(&mut self, label: &str) -> Result<Home, Failure> {
        ensure!(
            !self.homes.contains_key(label),
            "home label {label:?} already used in this scenario"
        );
        let home = self.sandbox.home(label)?;
        let home = self.with_a_store(home)?;
        self.homes.insert(label.to_string(), home.clone());
        Ok(home)
    }

    /// Provisions the home whose `VAPOR_DIR` is deeper than the Unix
    /// socket-address budget ([`Sandbox::deep_home`]), with its store.
    pub fn new_deep_home(&mut self) -> Result<Home, Failure> {
        let home = self.sandbox.deep_home()?;
        ensure!(
            !self.homes.contains_key(&home.label),
            "home label {:?} already used in this scenario",
            home.label
        );
        let home = self.with_a_store(home)?;
        self.homes.insert(home.label.clone(), home.clone());
        Ok(home)
    }

    pub fn register_home(&mut self, home: Home) {
        self.homes.insert(home.label.clone(), home);
    }

    pub fn home(&self, label: &str) -> Option<&Home> {
        self.homes.get(label)
    }

    /// The CLI bound to the primary home.
    pub fn cli(&self) -> Cli {
        Cli::new(&self.paths.cli_bin, &self.primary)
    }

    pub fn cli_for(&self, home: &Home) -> Cli {
        Cli::new(&self.paths.cli_bin, home)
    }

    pub fn db(&self) -> StateDb {
        StateDb::at(&self.primary.state_db())
    }

    pub fn db_for(&self, home: &Home) -> StateDb {
        StateDb::at(&home.state_db())
    }

    /// Writes the sync scope for a home through `vapor config set`, the
    /// way a user would.
    pub fn configure_scope(&self, home: &Home) -> Result<(), Failure> {
        let cli = self.cli_for(home);
        if self.cloud_sides.contains_key(&home.label) {
            cli.config_set(constants::config::KEY_PROVIDER, constants::provider::GDRIVE)?;
        }
        cli.config_set("localRoot", &home.local.to_string_lossy())?;
        cli.config_set("cloudRoot", &home.cloud.to_string_lossy())?;
        // A sandbox is a small computer: two transfers at a time, so
        // the scenarios sharing the host do not each spin up a core's
        // worth of workers. The workgate's own scaling is Tier 1's.
        cli.config_set(
            "resourceLimits",
            &format!(
                "{{\"concurrentTransfers\": {}}}",
                SANDBOX_CONCURRENT_TRANSFERS
            ),
        )?;
        Ok(())
    }

    /// Starts the run's default daemon flavour for the primary home and
    /// waits for `Running`.
    pub fn start_daemon(&mut self) -> Result<usize, Failure> {
        let home = self.primary.clone();
        self.start_daemon_in(&home, self.paths.daemon_kind, true)
    }

    /// Starts a daemon for `home`. With `wait_running`, fails unless the
    /// daemon answers `Running` within [`STARTUP_TIMEOUT`]. Returns an
    /// index for later control.
    pub fn start_daemon_in(
        &mut self,
        home: &Home,
        kind: DaemonKind,
        wait_running: bool,
    ) -> Result<usize, Failure> {
        self.homes
            .entry(home.label.clone())
            .or_insert_with(|| home.clone());
        let daemon = Daemon::spawn(
            kind,
            &self.paths.cli_bin,
            &self.paths.vapord_bin,
            home,
            &self.sandbox.root,
        )?;
        self.daemons.push(daemon);
        let index = self.daemons.len() - 1;
        if wait_running {
            let cli = self.cli_for(home);
            if let Err(error) = cli.wait_run_state("running", STARTUP_TIMEOUT) {
                let alive = self.daemons[index].is_alive();
                return Err(Failure::new(format!(
                    "{error} (daemon alive: {alive}; see {})",
                    self.daemons[index].output_path.display()
                )));
            }
        }
        Ok(index)
    }

    /// Starts the primary daemon for a profile in a one-way mode and
    /// answers the confirmation the daemon asks for. A one-way profile
    /// holds, and syncs nothing, until the user says yes.
    pub fn start_daemon_confirming_one_way(&mut self) -> Result<usize, Failure> {
        let home = self.primary.clone();
        let index = self.start_daemon_in(&home, self.paths.daemon_kind, false)?;
        self.confirm_one_way(&home)?;
        self.cli_for(&home)
            .wait_run_state("running", STARTUP_TIMEOUT)?;
        Ok(index)
    }

    /// Answers `enable` to the one-way confirmation of `home`'s profile.
    pub fn confirm_one_way(&mut self, home: &Home) -> Result<(), Failure> {
        let (cli, asked) = self.one_way_question(home)?;
        cli.ok(&[
            "decisions",
            "resolve",
            &asked["id"].to_string(),
            "--choose",
            constants::decision::OPTION_ENABLE,
        ])
        .map(drop)
    }

    /// Answers `enable` for a mirror whose source holds nothing that syncs,
    /// while its question does not say so. That yes must be refused, and
    /// only opens the question that says it.
    pub fn confirm_one_way_too_early(&mut self, home: &Home) -> Result<(), Failure> {
        let (cli, asked) = self.one_way_question(home)?;
        let refused = cli.run(&[
            "decisions",
            "resolve",
            &asked["id"].to_string(),
            "--choose",
            constants::decision::OPTION_ENABLE,
        ])?;
        let (_, now) = self.one_way_question(home)?;
        let words = now["question"].as_str().unwrap_or_default();
        ensure!(
            !refused.success()
                && refused.combined().contains("has another text now")
                && now["id"] != asked["id"]
                && words.contains("has nothing to sync."),
            "a yes for an empty folder must only open the question that says so: {}; it is now: \
             {words}",
            refused.combined()
        );
        Ok(())
    }

    /// The open one-way question of `home`'s profile. The daemon says one
    /// time in its log that the profile waits for the answer.
    fn one_way_question(&mut self, home: &Home) -> Result<(Cli, serde_json::Value), Failure> {
        let cli = self.cli_for(home);
        let mut asked = None;
        wait::wait_until(
            STARTUP_TIMEOUT,
            "the daemon to ask for the one-way confirmation",
            || {
                asked = cli
                    .json(&["decisions", "list", "--json"])
                    .ok()
                    .and_then(|report| {
                        report["decisions"].as_array().and_then(|decisions| {
                            decisions
                                .iter()
                                .find(|decision| {
                                    decision["kind"] == constants::decision::KIND_ONE_WAY_MODE
                                        && decision["choice"].is_null()
                                })
                                .cloned()
                        })
                    });
                asked.is_some()
            },
        )?;
        self.allow_warning("A one-way mode needs the user's confirmation");
        Ok((cli, asked.unwrap_or_default()))
    }

    pub fn daemon(&mut self, index: usize) -> &mut Daemon {
        &mut self.daemons[index]
    }

    /// Clean SIGTERM shutdown; fails if the daemon did not exit within
    /// the grace period.
    pub fn stop_daemon(&mut self, index: usize) -> Result<(), Failure> {
        let status = self.daemons[index].terminate(SHUTDOWN_GRACE)?;
        ensure!(
            status.success(),
            "daemon {} exited {status} on SIGTERM instead of cleanly",
            self.daemons[index].label
        );
        Ok(())
    }

    /// Simulated crash.
    pub fn kill_daemon(&mut self, index: usize) -> Result<(), Failure> {
        self.daemons[index].kill().map(|_| ())
    }

    /// Holds each daemon that runs, so that a look sees one moment: a program that lists some
    /// files and then reads others would miss what comes in between.
    pub fn hold_daemons(&mut self) -> Result<(), Failure> {
        self.signal_all(Signal::Stop)
    }

    pub fn let_daemons_go(&mut self) -> Result<(), Failure> {
        self.signal_all(Signal::Cont)
    }

    fn signal_all(&mut self, signal: Signal) -> Result<(), Failure> {
        let mut running = self.daemons.iter_mut().filter_map(|daemon| {
            let runs = daemon.is_alive();
            runs.then_some(daemon)
        });
        running.try_for_each(|daemon| daemon.signal(signal))
    }

    /// Kills each daemon that runs, held or not, so that nothing changes what a look found.
    pub fn kill_daemons(&mut self) -> Result<(), Failure> {
        for daemon in &mut self.daemons {
            if daemon.is_alive() {
                daemon.kill()?;
            }
        }
        Ok(())
    }

    /// The seed for a scenario that draws its steps. When it fails, the run says the seed.
    pub fn seed(&mut self) -> u64 {
        self.has_read_the_seed = true;
        self.paths.seed
    }

    pub fn seed_that_was_read(&self) -> Option<u64> {
        self.has_read_the_seed.then_some(self.paths.seed)
    }

    // ----- waiting -----

    pub fn wait_until(
        &self,
        timeout: Duration,
        description: &str,
        probe: impl FnMut() -> bool,
    ) -> Result<(), Failure> {
        wait::wait_until(timeout, description, probe)
    }

    /// Snapshot of the primary home's enqueue counter, taken before the
    /// scenario makes changes, so `converge_from` can wait for the
    /// intents those changes produce.
    pub fn mark(&self) -> Mark {
        self.mark_home(&self.primary)
    }

    pub fn mark_home(&self, home: &Home) -> Mark {
        Mark {
            high_water: self.db_for(home).enqueue_high_water().unwrap_or(0),
        }
    }

    /// Waits until at least `expected` intents were enqueued since
    /// `mark`, then hints a drain and waits for the queue to empty.
    /// The first wait matters: a queue that is empty because the
    /// debounce window has not elapsed is not a converged queue.
    pub fn converge_from(
        &self,
        mark: &Mark,
        expected: i64,
        timeout: Duration,
    ) -> Result<(), Failure> {
        let home = self.primary.clone();
        self.converge_home_from(&home, mark, expected, timeout)
    }

    pub fn converge_home_from(
        &self,
        home: &Home,
        mark: &Mark,
        expected: i64,
        timeout: Duration,
    ) -> Result<(), Failure> {
        let db = self.db_for(home);
        let baseline = mark.high_water;
        wait::wait_until(
            timeout,
            &format!(
                "{expected} durable intent(s) to be captured on home '{}'",
                home.label
            ),
            || {
                db.enqueue_high_water()
                    .is_some_and(|current| current - baseline >= expected)
            },
        )?;
        self.drain_home(home, timeout)
    }

    /// Waits for the queue to empty. Only meaningful once the intents are
    /// known to be enqueued (see `converge_from` and `settle`).
    pub fn drain_home(&self, home: &Home, timeout: Duration) -> Result<(), Failure> {
        let db = self.db_for(home);
        wait::wait_until(
            timeout,
            &format!(
                "durable queue of home '{}' to drain to zero pending intents",
                home.label
            ),
            || db.queue_drained(),
        )
    }

    /// Waits until the primary home is quiet: no intent enqueued and
    /// the queue empty for `SETTLE_QUIET`, within `timeout`. Use when
    /// the number of intents a change produces is not predictable
    /// (renames, directory operations, reconciles).
    pub fn settle(&self, timeout: Duration) -> Result<(), Failure> {
        let home = self.primary.clone();
        self.settle_home(&home, SETTLE_QUIET, timeout)
    }

    pub fn settle_home(
        &self,
        home: &Home,
        quiet: Duration,
        timeout: Duration,
    ) -> Result<(), Failure> {
        let whose = format!("home '{}'", home.label);
        settle_queue(&self.db_for(home), &whose, quiet, timeout)
    }

    /// [`Self::settle`] for the profile `id` of the primary home, where
    /// `vapor.json` has a `profiles` list.
    pub fn settle_profile(&self, id: &str, timeout: Duration) -> Result<(), Failure> {
        let db = StateDb::at(&self.primary.profile_state_db(id));
        settle_queue(&db, &format!("profile '{id}'"), SETTLE_QUIET, timeout)
    }

    /// The same for a profile of another home.
    pub fn settle_home_profile(
        &self,
        home: &Home,
        id: &str,
        timeout: Duration,
    ) -> Result<(), Failure> {
        let db = StateDb::at(&home.profile_state_db(id));
        let whose = format!("profile '{id}' of home '{}'", home.label);
        settle_queue(&db, &whose, SETTLE_QUIET, timeout)
    }

    /// Waits until the file exists (any kind).
    pub fn wait_exists(&self, path: &Path, timeout: Duration) -> Result<(), Failure> {
        wait::wait_until(timeout, &format!("{} to exist", path.display()), || {
            path.exists()
        })
    }

    pub fn wait_absent(&self, path: &Path, timeout: Duration) -> Result<(), Failure> {
        wait::wait_until(
            timeout,
            &format!("{} to be removed", path.display()),
            || !path.exists(),
        )
    }

    /// Waits until both files exist and hold identical bytes.
    pub fn wait_same_content(&self, a: &Path, b: &Path, timeout: Duration) -> Result<(), Failure> {
        wait::wait_until(
            timeout,
            &format!("{} and {} to hold the same bytes", a.display(), b.display()),
            || match (fs::read(a), fs::read(b)) {
                (Ok(left), Ok(right)) => left == right,
                _ => false,
            },
        )
    }

    // ----- epilogue configuration -----

    /// Declares a warning substring this scenario expects in a daemon
    /// log (a keep-both resolution, a restart-required key).
    pub fn allow_warning(&mut self, pattern: &str) {
        self.allowed_warnings.push(pattern.to_string());
    }

    pub fn allow_error(&mut self, pattern: &str) {
        self.allowed_errors.push(pattern.to_string());
    }

    pub fn tolerate_failed_intents(&mut self, home_label: &str) {
        self.tolerate_failed_intents.push(home_label.to_string());
    }

    pub fn set_oracle(&mut self, mode: OracleMode) {
        self.oracle_mode = mode;
    }

    pub fn skip_oracle(&mut self, reason: &str) {
        self.oracle_mode = OracleMode::Skip(reason.to_string());
    }

    pub fn oracle_ignore(&mut self, rule: &str) {
        self.oracle_options
            .extra_ignore_rules
            .push(rule.to_string());
    }

    pub fn note(&mut self, text: impl Into<String>) {
        self.notes.push(text.into());
    }

    /// Holds a resource until after the epilogue has stopped every
    /// daemon (a mounted disk image the daemon's roots live on).
    pub fn keep_alive(&mut self, resource: Box<dyn std::any::Any>) {
        self.keep_alive.push(resource);
    }

    /// Releases held resources; called by the runner after diagnostics.
    pub fn release(&mut self) {
        self.daemons.clear();
        self.keep_alive.clear();
        // After the daemons: the sign-ins of the scenario end here.
        self.secret_stores.clear();
    }

    // ----- epilogue -----

    /// Stops every daemon still running (clean SIGTERM; a daemon that
    /// ignores it fails the scenario), then compares the trees and scans
    /// the logs. Returns every finding so a scenario that passed its own
    /// assertions can still fail on the shared invariants.
    pub fn epilogue(&mut self) -> Vec<Failure> {
        let mut findings = Vec::new();
        for index in 0..self.daemons.len() {
            if self.daemons[index].is_alive()
                && let Err(error) = self.daemons[index].terminate(SHUTDOWN_GRACE)
            {
                findings.push(Failure::new(format!("epilogue: {error}")));
            }
        }

        #[cfg(unix)]
        findings.extend(self.stores_of_the_daemons());

        let started_labels: Vec<String> = self
            .daemons
            .iter()
            .map(|daemon| daemon.label.clone())
            .collect();

        match self.oracle_mode.clone() {
            OracleMode::Skip(reason) => self.notes.push(format!("oracle skipped: {reason}")),
            OracleMode::AllHomes | OracleMode::Homes(_) => {
                let labels: Vec<String> = match &self.oracle_mode {
                    OracleMode::Homes(labels) => labels.clone(),
                    _ => started_labels.clone(),
                };
                match TreeOracle::new(&self.oracle_options) {
                    Err(error) => findings.push(error),
                    Ok(oracle) => {
                        let mut seen = std::collections::BTreeSet::new();
                        for label in labels {
                            if !seen.insert(label.clone()) {
                                continue;
                            }
                            let Some(home) = self.homes.get(&label).cloned() else {
                                continue;
                            };
                            let compared = match self.cloud_sides.get(&label) {
                                None => oracle.compare(&home.local, &home.cloud),
                                Some(side) => compare_with_the_cloud(&oracle, &home.local, side),
                            };
                            match compared {
                                Err(error) => findings.push(Failure::new(format!(
                                    "oracle on home '{label}': {error}"
                                ))),
                                Ok(report) => {
                                    if !report.is_clean() {
                                        findings.push(Failure::new(format!(
                                            "oracle on home '{label}': {}",
                                            report.summary(10)
                                        )));
                                    } else {
                                        self.notes.push(format!(
                                            "oracle '{label}': {}",
                                            report.summary(0)
                                        ));
                                    }
                                    for skipped in report.skipped {
                                        self.notes.push(format!(
                                            "oracle '{label}' skipped special file {skipped}"
                                        ));
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }

        for (label, home) in self.homes.clone() {
            let log_path = home.daemon_log();
            if log_path.exists() {
                let report = logs::scan(&log_path, &self.allowed_warnings, &self.allowed_errors);
                for line in &report.errors {
                    findings.push(Failure::new(format!(
                        "log hygiene on home '{label}': ERROR line: {line}"
                    )));
                }
                for line in &report.unexpected_warnings {
                    findings.push(Failure::new(format!(
                        "log hygiene on home '{label}': unexpected WARNING: {line}"
                    )));
                }
            }
            if !self.tolerate_failed_intents.contains(&label) {
                let db = StateDb::at(&home.state_db());
                if db.exists() {
                    match db.failed_intents() {
                        Some(0) | None => {}
                        Some(count) => findings.push(Failure::new(format!(
                            "home '{label}' ended with {count} failed intent(s): {}",
                            db.rows("SELECT path_text, kind, last_error FROM failed_intents;")
                                .join("; ")
                        ))),
                    }
                }
            }
        }
        findings
    }

    /// Each start of a daemon names its store. A daemon with a home of
    /// the sandbox keeps its sign-ins in the store of the harness and
    /// nowhere else, and one that started and named no store hides
    /// which one it used. The log of every home and of every daemon
    /// that ran is read, with the parts that rotated out of it.
    #[cfg(unix)]
    fn stores_of_the_daemons(&self) -> Vec<Failure> {
        use crate::secret_agent::{DAEMON_STARTED_LINE, DAEMON_STORE_LINES, harness_store};
        let harness = harness_store();
        let mut findings = Vec::new();
        let mut read = std::collections::BTreeSet::new();
        let homes = self
            .daemons
            .iter()
            .map(|daemon| &daemon.home)
            .chain(self.homes.values());
        for home in homes {
            let log_path = home.daemon_log();
            if home.user_home.is_none() || !read.insert(log_path.clone()) {
                continue;
            }
            let mut log = String::new();
            for generation in (1..=9).rev() {
                let rotated = PathBuf::from(format!("{}.{generation}", log_path.display()));
                log.push_str(&std::fs::read_to_string(rotated).unwrap_or_default());
            }
            log.push_str(&std::fs::read_to_string(&log_path).unwrap_or_default());
            let named: Vec<&str> = log
                .lines()
                .filter(|line| DAEMON_STORE_LINES.iter().any(|said| line.contains(said)))
                .collect();
            for line in &named {
                if !line.contains(&harness) {
                    findings.push(Failure::new(format!(
                        "home '{}': a daemon kept its sign-ins in a store that is not the \
                         store of the harness: {line}",
                        home.label
                    )));
                }
            }
            if named.is_empty() && log.lines().any(|line| line.contains(DAEMON_STARTED_LINE)) {
                findings.push(Failure::new(format!(
                    "home '{}': a daemon started and named no secret store",
                    home.label
                )));
            }
        }
        findings
    }

    /// Everything a reader needs to debug a failure: status and
    /// diagnostics of every live daemon, queue rows, log tails.
    pub fn diagnostics(&mut self) -> String {
        let mut out = Vec::new();
        out.push(format!("sandbox: {}", self.sandbox.root.display()));
        for (label, home) in self.homes.clone() {
            out.push(format!("---- home '{label}' ({})", home.dir.display()));
            let daemon_alive = self
                .daemons
                .iter_mut()
                .any(|daemon| daemon.label == label && daemon.is_alive());
            if daemon_alive {
                let cli = self.cli_for(&home);
                for args in [["status", "--json"], ["diagnostics", "--json"]] {
                    if let Ok(output) = cli.run(&args) {
                        out.push(format!("vapor {}:", args.join(" ")));
                        out.extend(output.combined().lines().map(|line| format!("  {line}")));
                    }
                }
            }
            let db = StateDb::at(&home.state_db());
            if db.exists() {
                let rows = db.rows(
                    "SELECT id, path_text, kind, state, attempt_count, wait_count,
                            (available_at_ms - CAST(strftime('%s', 'now') AS INTEGER) * 1000) / 1000,
                            last_error
                     FROM queue_intents;",
                );
                out.push(format!(
                    "queue_intents ({} rows; id | path | kind | state | tries | waits | due in seconds | last error):",
                    rows.len()
                ));
                out.extend(rows.into_iter().map(|row| format!("  {row}")));
                let failed = db.rows("SELECT path_text, kind, last_error FROM failed_intents;");
                if !failed.is_empty() {
                    out.push(format!("failed_intents ({} rows):", failed.len()));
                    out.extend(failed.into_iter().map(|row| format!("  {row}")));
                }
            }
            if let Some(side) = self.cloud_sides.get(&label) {
                match side.listing() {
                    Ok(listing) => {
                        out.push(format!(
                            "cloud folder {} ({} files):",
                            home.cloud.display(),
                            listing.files.len()
                        ));
                        out.extend(
                            listing
                                .files
                                .iter()
                                .take(40)
                                .map(|(path, file)| format!("  {path} ({} bytes)", file.size)),
                        );
                        out.extend(
                            listing
                                .unsyncable
                                .iter()
                                .map(|name| format!("  cannot sync: {name}")),
                        );
                    }
                    Err(error) => out.push(format!("cloud folder: {error}")),
                }
            }
            let log_path = home.daemon_log();
            if log_path.exists() {
                out.push("last 60 daemon log lines (polling chatter left out):".to_string());
                out.extend(
                    logs::tail_of_interest(&log_path, 60)
                        .into_iter()
                        .map(|line| format!("  {line}")),
                );
            }
            let output_path = self.sandbox.root.join(format!("{label}-daemon.out"));
            let tail = logs::tail(&output_path, 20);
            if !tail.is_empty() {
                out.push("daemon stdout/stderr tail:".to_string());
                out.extend(tail.into_iter().map(|line| format!("  {line}")));
            }
        }
        out.join("\n")
    }
}

/// The tree oracle for a cloud folder that only a provider reaches:
/// the local root against a listing of the cloud. A name that the
/// provider reports as not syncable (two files with one name in one
/// folder) is a difference too.
fn compare_with_the_cloud(
    oracle: &TreeOracle,
    local: &Path,
    side: &CloudSide,
) -> Result<crate::oracle::OracleReport, Failure> {
    let listing = side.listing()?;
    let cloud: BTreeMap<String, ListedFile> = listing
        .files
        .into_iter()
        .map(|(path, file)| {
            (
                path,
                ListedFile {
                    size: file.size,
                    hash: file.hash,
                },
            )
        })
        .collect();
    let algorithm = side.hash_algorithm();
    let mut report = oracle.compare_with_listing(local, &cloud, &|path| {
        vapor_providers::filesystem::hash_hex_of_file_with(path, algorithm)
            .map_err(|error| Failure::new(format!("cannot hash {}: {error}", path.display())))
    })?;
    report
        .differences
        .extend(
            listing
                .unsyncable
                .into_iter()
                .map(|name| crate::oracle::Difference {
                    relative: name,
                    detail: "the cloud holds a name that cannot sync".to_string(),
                }),
        );
    Ok(report)
}

/// Waits until the queue of `db`, which is of `whose`, is empty and stays
/// empty for `quiet`.
fn settle_queue(
    db: &StateDb,
    whose: &str,
    quiet: Duration,
    timeout: Duration,
) -> Result<(), Failure> {
    let timeout = timeout.mul_f64(f64::from(wait::deadline_scale_percent()) / 100.0);
    let deadline = std::time::Instant::now() + timeout;
    loop {
        ensure!(
            std::time::Instant::now() < deadline,
            "{whose} did not settle within {}s (queue {:?}, enqueued {:?})",
            timeout.as_secs(),
            db.pending_intents(),
            db.enqueue_high_water()
        );
        wait::wait_until_moment(
            deadline,
            &format!("durable queue of {whose} to drain"),
            || db.queue_drained(),
        )?;
        let high_water = db.enqueue_high_water();
        let quiet_deadline = std::time::Instant::now() + quiet;
        let mut still_quiet = true;
        while std::time::Instant::now() < quiet_deadline {
            std::thread::sleep(wait::POLL_INTERVAL);
            if db.enqueue_high_water() != high_water || !db.queue_drained() {
                still_quiet = false;
                break;
            }
        }
        if still_quiet {
            return Ok(());
        }
    }
}

/// Writes `bytes` to `path`, creating parent directories.
pub fn write_file(path: &Path, bytes: impl AsRef<[u8]>) -> Result<(), Failure> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(path, bytes)?;
    Ok(())
}

/// Reads a file as a string, or fails with the path.
pub fn read_string(path: &Path) -> Result<String, Failure> {
    fs::read_to_string(path)
        .map_err(|error| Failure::new(format!("cannot read {}: {error}", path.display())))
}

/// `true` when some file under `root` whose name starts with
/// `<stem>~conflict-` exists.
pub fn conflict_copy_exists(root: &Path, stem: &str) -> bool {
    conflict_copies(root, stem).next().is_some()
}

pub fn conflict_copies(root: &Path, stem: &str) -> impl Iterator<Item = PathBuf> {
    let prefix = format!("{stem}~conflict-");
    fs::read_dir(root)
        .into_iter()
        .flatten()
        .flatten()
        .filter(move |entry| entry.file_name().to_string_lossy().starts_with(&prefix))
        .map(|entry| entry.path())
}

/// `true` when `haystack_root` (recursively) contains a file whose
/// contents equal `needle`.
pub fn tree_contains_content(root: &Path, needle: &[u8]) -> bool {
    let mut pending = vec![root.to_path_buf()];
    while let Some(directory) = pending.pop() {
        let Ok(entries) = fs::read_dir(&directory) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let Ok(metadata) = fs::symlink_metadata(&path) else {
                continue;
            };
            if metadata.is_dir() {
                pending.push(path);
            } else if metadata.is_file() && fs::read(&path).is_ok_and(|bytes| bytes == needle) {
                return true;
            }
        }
    }
    false
}
