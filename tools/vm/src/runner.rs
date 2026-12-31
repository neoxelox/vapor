//! A run: check the host, stage the build, give every scenario the
//! guest it needs, keep the evidence, and leave no VM behind.
//!
//! Scenarios of the installed app share a guest and run in turn;
//! scenarios of the install each get a fresh clone. Two macOS guests
//! may run at a time, so the two groups run side by side when both
//! places are free. After the last fresh clone, a second shared guest
//! takes scenarios of the installed app from the same list as the
//! first one. Who gets a place is in `places.rs`.

use std::cell::{Cell, RefCell};
use std::collections::{BTreeSet, VecDeque};
use std::fs;
use std::panic::{self, AssertUnwindSafe};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::Serialize;
use sha2::{Digest, Sha256};
use vapor_e2e::report::Verdict;
use vapor_e2e::wait::{stop_requested, wait_until};
use vapor_e2e::{Failure, ensure};

use crate::account::TestAccount;
use crate::e2e;
use crate::guest::{Guest, Session, guest_results, guest_stage};
use crate::here::{self, Here};
use crate::host::Load;
use crate::places::{self, Claim, Files, Place, Places, Processes, Ps};
use crate::published::{self, Published};
use crate::scenario::{
    APP_PATH, Build, CLI_PATH, Copy, Ctx, GuestKind, INSTALLER, PREVIOUS_INSTALLER, SCREEN_TRACE,
    SETUP_CANCEL, SETUP_WINDOW, Scenario, Start,
};
use crate::scenarios;
use crate::service_contract;
use crate::tart::{self, MAX_MACOS_GUESTS, MIN_TART_VERSION, Store, Tart, VM_PREFIX, Vm};
use crate::ui::{self, DRIVER};

/// How long a start waits before its one more try when another program
/// had the disk image of its guest open. A `tart list` has an image open
/// for less than a second.
const START_AGAIN_AFTER: Duration = Duration::from_secs(2);

/// The places for guests, in Tart's store on this Mac.
type TartPlaces = Places<Tart, Ps>;
type TartClaim<'a> = Claim<'a, Tart, Ps>;

/// The tag of a checkout in the names of its guests: Tart's store is
/// shared by every checkout of the repository on a machine, and a
/// checkout only ever stops or deletes the guests that carry its tag.
/// `scripts/clean.sh` computes the same tag from the same path.
pub fn checkout_tag(repo_root: &Path) -> Result<String, Failure> {
    let physical = vapor_shared::paths::canonicalize(repo_root).map_err(|error| {
        Failure::new(format!("cannot resolve {}: {error}", repo_root.display()))
    })?;
    let digest = Sha256::digest(physical.to_string_lossy().as_bytes());
    Ok(digest
        .iter()
        .take(4)
        .map(|byte| format!("{byte:02x}"))
        .collect())
}

/// Where the tier keeps what it stages and what a run produces.
#[derive(Clone, Debug)]
pub struct Paths {
    pub repo_root: PathBuf,
    /// See [`checkout_tag`].
    pub checkout: String,
    /// `<repo>/.vapor/vm`, removed by `./scripts/clean.sh`.
    pub vm_root: PathBuf,
    /// The directory every guest sees read-only: the installer, the
    /// driver, and the contract program, or for a run of Tier E2E its
    /// binaries.
    pub stage: PathBuf,
}

impl Paths {
    pub fn new(repo_root: &Path) -> Result<Self, Failure> {
        let vm_root = repo_root.join(".vapor").join("vm");
        Ok(Self {
            repo_root: repo_root.to_path_buf(),
            checkout: checkout_tag(repo_root)?,
            stage: vm_root.join("stage"),
            vm_root,
        })
    }

    /// The name of a guest of this checkout: `vapor-vm-<tag>-<rest>`.
    pub(crate) fn guest_name(&self, rest: &str) -> String {
        format!("{VM_PREFIX}{}-{rest}", self.checkout)
    }

    pub(crate) fn target_debug(&self) -> PathBuf {
        std::env::var_os("CARGO_TARGET_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| self.repo_root.join("target"))
            .join("debug")
    }
}

pub struct RunOptions {
    pub repo_root: PathBuf,
    /// Scenario ids or names; empty means all.
    pub only: Vec<String>,
    /// Keep the guest of a failed scenario, stopped, for a look.
    pub keep: bool,
    /// Record a video of each scenario, for a change that moves on
    /// the screen.
    pub video: bool,
    pub json: Option<PathBuf>,
    /// How long a guest waits for its place behind a guest that no
    /// run owns.
    pub wait: Duration,
    /// The installer of an older build for the scenarios of
    /// [`GuestKind::Update`], in place of the last published one.
    pub previous: Option<PathBuf>,
    /// Run the scenarios against Google Drive, and no other.
    pub drive: bool,
    /// For the scenarios that draw their steps.
    pub seed: u64,
    /// Run on this machine in place of a guest. See [`crate::here`].
    pub here: bool,
}

/// Reads the value of `--previous`: an installer file on this Mac. The
/// harness copies it into the stage and never opens it on the host.
pub fn previous_installer(value: &str) -> Result<PathBuf, String> {
    let path = PathBuf::from(value);
    if !path.is_file() {
        return Err(format!("`{value}` is not a file"));
    }
    if path.extension().and_then(|extension| extension.to_str()) != Some("pkg") {
        return Err(format!(
            "`{value}` is not an installer: its name does not end with .pkg"
        ));
    }
    Ok(path)
}

/// A scenario of a run, with the published version that it starts from.
#[derive(Clone, Debug)]
struct Job {
    scenario: Scenario,
    from: Option<Published>,
}

impl Job {
    fn of(scenario: Scenario) -> Self {
        Self {
            scenario,
            from: None,
        }
    }

    fn name(&self) -> String {
        match &self.from {
            Some(from) => format!("{}-from-{}", self.scenario.name, from.version),
            None => self.scenario.name.to_string(),
        }
    }

    /// The name of the directory with the evidence.
    fn slug(&self) -> String {
        format!("{}-{}", self.scenario.id, self.name())
    }
}

impl std::ops::Deref for Job {
    type Target = Scenario;

    fn deref(&self) -> &Scenario {
        &self.scenario
    }
}

/// The older builds that the scenarios of a run can start from.
#[derive(Debug, Default)]
struct OlderBuilds {
    /// For [`GuestKind::Update`].
    previous: Option<PathBuf>,
    /// Every published version, for the scenario that records one.
    published: Vec<Published>,
    /// The version of this build. The supervisor leaves a daemon of its own
    /// version alone, so nothing updates from there.
    version: String,
    /// Why no scenario updates from a published version.
    reason: String,
}

impl OlderBuilds {
    /// Without one of the installers a run is not whole, so it takes none.
    fn of(previous: Option<&Path>, version: &str, vm_root: &Path) -> Self {
        let all = published::all();
        let missing = all.iter().find_map(|one| one.checked(vm_root).err());
        let mut older = Self {
            previous: previous.map(Path::to_path_buf),
            published: if missing.is_none() { all } else { Vec::new() },
            version: version.to_string(),
            reason: missing.map_or(String::new(), |failure| failure.message),
        };
        if older.reason.is_empty() {
            let last = older.before_this_build().last();
            let last = last.map(|published| published.installer(vm_root));
            if last.is_none() {
                older.reason = format!(
                    "this build has the version of the only release, {version}, so its install updates no daemon. Give it the next version (docs/development/vm-verification.md)"
                );
            }
            older.previous = older.previous.or(last);
        }
        older
    }

    fn before_this_build(&self) -> impl DoubleEndedIterator<Item = &Published> {
        self.published
            .iter()
            .filter(|published| published.version != self.version)
    }

    /// The published version that a run leaves out although it could look as
    /// if it tested it.
    fn not_tested(&self) -> Option<&Published> {
        self.published
            .iter()
            .find(|published| published.version == self.version)
    }

    /// The jobs of a scenario: one from each published version, or the
    /// scenario itself. `None` when this run cannot give it an older build.
    fn jobs(&self, scenario: Scenario) -> Option<Vec<Job>> {
        let from = |published: &Published| Job {
            scenario,
            from: Some(published.clone()),
        };
        let jobs: Vec<Job> = match scenario.guest {
            GuestKind::Published | GuestKind::DrivePublished => {
                self.before_this_build().map(from).collect()
            }
            GuestKind::Recorded => self.published.iter().map(from).collect(),
            GuestKind::Update if self.previous.is_none() => Vec::new(),
            _ => vec![Job::of(scenario)],
        };
        (!jobs.is_empty()).then_some(jobs)
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct ScenarioResult {
    pub id: String,
    pub name: String,
    pub proves: String,
    pub verdict: Verdict,
    pub reasons: Vec<String>,
    pub seconds: f64,
    /// The load of the host when the scenario started and when it
    /// ended. A scenario that did not run has none.
    pub load_at_start: Option<Load>,
    pub load_at_end: Option<Load>,
    /// The guest that the scenario ran in, and when it started, in
    /// seconds since 1970. Both say what ran before it in a shared
    /// guest. A scenario that did not run has neither.
    pub guest: Option<String>,
    pub started_at: Option<u64>,
    /// The scenario's directory of screenshots and logs.
    pub evidence: String,
    pub notes: Vec<String>,
}

impl ScenarioResult {
    /// The line of the result. A failure names the load of the host, so
    /// a person sees when the guest had little time on the processors.
    fn line(&self) -> String {
        let mut line = format!(
            "{} {} {} ({:.0}s)",
            self.verdict.label(),
            self.id,
            self.name,
            self.seconds
        );
        if let Some(reason) = self.reasons.first() {
            line = format!("{line}: {reason}");
        }
        if let Some(load) = self.load_at_end
            && self.verdict.is_red()
        {
            line = format!("{line} ({load})");
        }
        line
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct Report {
    pub run: String,
    pub image: String,
    pub build: String,
    pub passed: usize,
    pub failed: usize,
    pub skipped: usize,
    pub seconds: f64,
    /// The guests that were started a second time because another
    /// program had their disk image open, each with the line of the log
    /// of macOS that says so.
    pub second_tries: Vec<String>,
    /// What went wrong with a shared guest while the other one ran the
    /// scenarios, so that no scenario is red for it.
    pub warnings: Vec<String>,
    pub load_at_start: Option<Load>,
    pub scenarios: Vec<ScenarioResult>,
}

pub fn discover_repo_root() -> Result<PathBuf, Failure> {
    let mut candidates = Vec::new();
    if let Ok(exe) = std::env::current_exe() {
        candidates.extend(exe.ancestors().map(Path::to_path_buf));
    }
    if let Ok(cwd) = std::env::current_dir() {
        candidates.extend(cwd.ancestors().map(Path::to_path_buf));
    }
    candidates
        .into_iter()
        .find(|candidate| {
            candidate.join("Cargo.toml").is_file()
                && candidate.join("scripts").join("vm.sh").is_file()
        })
        .ok_or_else(|| Failure::new("cannot find the repository root; pass --repo-root"))
}

// -- The host ---------------------------------------------------------

/// A macOS guest cannot be newer than its host, and the image is
/// macOS 27.
const MIN_HOST_MACOS: u32 = 27;

/// The major version of the macOS this process runs on.
fn host_macos_major() -> Option<u32> {
    let output = Command::new("sw_vers")
        .arg("-productVersion")
        .output()
        .ok()?;
    String::from_utf8_lossy(&output.stdout)
        .trim()
        .split('.')
        .next()?
        .parse()
        .ok()
}

/// Fails with what to do when this machine cannot run the tier.
pub fn check_host() -> Result<(), Failure> {
    ensure!(
        cfg!(all(target_os = "macos", target_arch = "aarch64")),
        "Tier VM runs macOS guests, which needs a Mac with Apple silicon"
    );
    let host = host_macos_major();
    ensure!(
        host.is_some_and(|major| major >= MIN_HOST_MACOS),
        "the guest runs macOS {MIN_HOST_MACOS}, which needs macOS {MIN_HOST_MACOS} or newer on this Mac; it runs macOS {}",
        host.map_or_else(
            || "of an unknown version".to_string(),
            |major| major.to_string()
        )
    );
    let version = Tart::default().version().map_err(|failure| {
        Failure::new(format!(
            "{failure}\nTier VM needs Tart. Install it by hand, one time:\n  brew tap openai/tools\n  brew trust --formula openai/tools/tart openai/tools/softnet\n  brew install openai/tools/tart"
        ))
    })?;
    ensure!(
        version >= MIN_TART_VERSION,
        "Tart {}.{}.{} is too old for macOS 27 guests; {}.{}.{} or newer is needed",
        version.0,
        version.1,
        version.2,
        MIN_TART_VERSION.0,
        MIN_TART_VERSION.1,
        MIN_TART_VERSION.2
    );
    Ok(())
}

pub(crate) fn check_image() -> Result<(), Failure> {
    ensure!(
        Tart::default().image_present(),
        "the guest image is not in Tart's store. A run never downloads; pull it one time with:\n  ./scripts/vm.sh --setup"
    );
    Ok(())
}

/// The name of this program in the stage directory.
pub(crate) const HARNESS: &str = "vapor-vm";

/// Copies what the guests need into the stage directory: the
/// installer of the build, the installers of the older builds of the run,
/// and the programs that work inside a guest.
fn stage(paths: &Paths, older: &OlderBuilds) -> Result<(), Failure> {
    fs::create_dir_all(&paths.stage)?;
    let installer = paths.repo_root.join("dist").join(INSTALLER);
    ensure!(
        installer.is_file(),
        "{} does not exist; build it with ./scripts/build.sh package",
        installer.display()
    );
    fs::copy(&installer, paths.stage.join(INSTALLER))?;
    // Only a run with older builds runs the scenarios that read these
    // files, and it copies its own first. A copy of an earlier run stays,
    // so a run that stages next to a running one takes nothing from it.
    let previous = older.previous.iter().map(|previous| {
        let name = PREVIOUS_INSTALLER.to_string();
        (previous.clone(), name)
    });
    let published = older
        .published
        .iter()
        .map(|published| (published.installer(&paths.vm_root), published.staged()));
    for (older, name) in previous.chain(published) {
        fs::copy(&older, paths.stage.join(name))
            .map_err(|error| Failure::new(format!("cannot copy {}: {error}", older.display())))?;
    }
    stage_driver(paths)?;
    // The harness itself, for the scenarios that let it work in the guest.
    fs::copy(std::env::current_exe()?, paths.stage.join(HARNESS))?;

    // The scenario that needs the contract program says so when it does
    // not exist.
    let contract = paths.target_debug().join(service_contract::PROGRAM);
    if contract.is_file() {
        fs::copy(&contract, paths.stage.join(service_contract::PROGRAM))?;
    }
    Ok(())
}

pub(crate) fn stage_e2e(paths: &Paths) -> Result<(), Failure> {
    let e2e = paths.stage.join("e2e");
    fs::create_dir_all(&e2e)?;
    for name in e2e::BINARIES {
        let binary = paths.target_debug().join(name);
        if binary.is_file() {
            fs::copy(&binary, e2e.join(name))?;
        }
    }
    let recorded = e2e.join(e2e::RECORDED);
    if recorded.exists() {
        fs::remove_dir_all(&recorded)?;
    }
    copy_folder(
        &paths
            .repo_root
            .join(vapor_e2e::scenarios::updates::RECORDED),
        &recorded,
    )
}

fn copy_folder(from: &Path, to: &Path) -> Result<(), Failure> {
    fs::create_dir_all(to)?;
    for entry in fs::read_dir(from)? {
        let entry = entry?;
        let target = to.join(entry.file_name());
        if entry.file_type()?.is_dir() {
            copy_folder(&entry.path(), &target)?;
        } else {
            fs::copy(entry.path(), target)?;
        }
    }
    Ok(())
}

pub(crate) fn stage_driver(paths: &Paths) -> Result<(), Failure> {
    fs::create_dir_all(&paths.stage)?;
    let driver = paths
        .vm_root
        .join("driver-build")
        .join("release")
        .join(DRIVER);
    ensure!(
        driver.is_file(),
        "{} does not exist; ./scripts/vm.sh builds the driver",
        driver.display()
    );
    fs::copy(&driver, paths.stage.join(DRIVER))?;
    Ok(())
}

// -- The prepared guest -----------------------------------------------

/// The start of the name of a guest that becomes a prepared guest,
/// after the tag of its checkout.
const PREPARE_PREFIX: &str = "prepare-";

/// Which way of making a prepared guest this is. It is part of the
/// name, so a change to what [`ensure_prepared`] does gets a new number:
/// this harness then makes new prepared guests, and a checkout with an
/// older harness keeps its own.
const PREPARED_RECIPE: u32 = 5;

/// How many bytes a prepared guest must have free. macOS starts to free
/// space when less than 10 GiB are left and stops near 15 GB; the rest
/// is for what a scenario writes.
const LEAST_FREE: u64 = 20_000_000_000;

/// How long macOS can take to show the screen capture question. It took
/// 12 s in a guest that had just booted on a quiet host, and a loaded
/// host makes it slower.
const QUESTION_LIMIT: Duration = Duration::from_secs(120);

/// The name of the prepared guest of a place. One exists for each
/// image digest, recipe, and place.
pub fn prepared_name(place: Place) -> String {
    let digest = tart::IMAGE_DIGEST.trim_start_matches("sha256:");
    format!(
        "{VM_PREFIX}prepared-{}-{PREPARED_RECIPE}-{}",
        &digest[..12],
        place.label()
    )
}

/// Whether the prepared guest `name` is in the store. One that is not
/// saved to disk is half made, and nothing can be cloned from it.
fn has_prepared(vms: &[Vm], name: &str) -> bool {
    vms.iter().any(|vm| vm.name == name && vm.is_suspended())
}

/// Looks for the prepared guest of `place`, and removes one that is no
/// longer saved to disk, because a person started it: nothing can
/// resume from it. A prepared guest of another image digest or another
/// recipe is left alone: another checkout uses it.
fn find_prepared<P: Processes>(places: &Places<Tart, P>, place: Place) -> Result<bool, Failure> {
    let name = prepared_name(place);
    places.locked(|| {
        let store = places.store();
        let vms = store.list()?;
        if has_prepared(&vms, &name) {
            return Ok(true);
        }
        if vms.iter().any(|vm| vm.name == name) {
            let _ = store.stop(&name);
            store.delete(&name)?;
        }
        Ok(false)
    })
}

/// Makes the prepared guest of the claim's place when there is none. A
/// prepared guest is a clone of the image with a machine identifier of
/// its own that got a larger disk, booted again, accepted the screen
/// capture question of macOS, and was saved to disk. A clone of it
/// starts in seconds.
///
/// It is made in the place that it is for, after a wait for that place,
/// so it never runs next to two other guests. Until it is done it has
/// the name of a guest of this checkout: the list and the store show
/// who has the place, and `--guest-stop` removes what a killed process
/// left. The caller staged the driver.
pub(crate) fn ensure_prepared<P: Processes>(
    claim: &Claim<'_, Tart, P>,
    paths: &Paths,
) -> Result<(), Failure> {
    let (places, place) = (claim.places(), claim.place());
    if find_prepared(places, place)? {
        return Ok(());
    }
    let results = paths.vm_root.join("prepare");
    fs::create_dir_all(&results)?;

    let tart = places.store();
    let prepared = prepared_name(place);
    let name = paths.guest_name(&format!("{PREPARE_PREFIX}{}-{}", run_id(), place.label()));
    claim.hold(&name)?;
    // Another process can have made it while this one waited.
    if find_prepared(places, place)? {
        return Ok(());
    }
    println!("[vm] preparing `{prepared}`, a guest that runs are cloned from (one time)");
    let mut guest = start_clone(claim, &tart::image(), &name, || {
        tart.configure(&name).inspect_err(|_| {
            let _ = tart.delete(&name);
        })?;
        Guest::start(tart, &name, &paths.stage, &results, Session::Run)
    })?;
    if let Err(failure) = prepare(tart, &mut guest) {
        let _ = places.locked(|| guest.destroy());
        return Err(failure);
    }
    places.locked(|| {
        guest.suspend()?;
        tart.rename(&name, &prepared).inspect_err(|_| {
            let _ = tart.delete(&name);
        })
    })
}

/// Fails unless the driver may read the controls of an app, take a
/// picture of the screen, and act as a pointer and a keyboard.
fn check_permissions(guest: &Guest) -> Result<(), Failure> {
    let permissions = guest.sh_ok(&format!("'{}/{DRIVER}' permissions", guest_stage()))?;
    let permissions: serde_json::Value = serde_json::from_str(&permissions)?;
    for permission in ["accessibility", "screenCapture", "postEvent"] {
        ensure!(
            permissions[permission] == true,
            "the guest does not grant `{permission}` to the commands of the harness"
        );
    }
    Ok(())
}

fn prepare(tart: &Tart, guest: &mut Guest) -> Result<(), Failure> {
    check_permissions(guest)?;
    // The first boot found a low disk, and macOS frees space since then.
    // A guest that is saved in the middle of that work goes on with it
    // in each clone, so the work must end here: a boot with enough free
    // space starts none.
    guest.grow_disk()?;
    guest.reboot()?;
    let free = guest.free_space()?;
    ensure!(
        free >= LEAST_FREE,
        "the guest has {free} bytes free after its disk grew, and a prepared guest needs {LEAST_FREE}"
    );
    // The image turns the screen saver and the screen lock off for one
    // host, and a guest with an identifier of its own is another host.
    guest.sh_ok("defaults -currentHost write com.apple.screensaver idleTime 0")?;
    guest.sh_ok("sysadminctl -screenLock off -password admin")?;
    // The first capture makes macOS ask whether the guest agent may
    // capture the screen with no picker. The answer is kept in the
    // guest, so the clones do not ask again for a month. A guest that is
    // saved before the question is on the screen shows it in each clone,
    // in front of the app, where it closes an open menu. macOS notes the
    // question as asked before anyone answers, so only the answer counts.
    guest.sh_ok("screencapture -x /tmp/vapor-vm-prepare.png")?;
    tart.wait_until(
        QUESTION_LIMIT,
        "the screen capture question of macOS, which a prepared guest must have answered",
        || ui::allow_screen_capture(guest),
    )?;
    ui::close_notifications(guest);
    Ok(())
}

// -- Places for guests ------------------------------------------------

/// The places as this process sees them. The lock file and the list
/// are in the user's temporary directory, and they are all that the
/// tier keeps on the host outside the repository and Tart's store.
pub(crate) fn tart_places(paths: &Paths, wait: Duration) -> Result<TartPlaces, Failure> {
    places_of(Tart::default(), paths, wait)
}

fn places_of(tart: Tart, paths: &Paths, wait: Duration) -> Result<TartPlaces, Failure> {
    let checkout = vapor_shared::paths::canonicalize(&paths.repo_root).map_err(|error| {
        Failure::new(format!(
            "cannot resolve {}: {error}",
            paths.repo_root.display()
        ))
    })?;
    Places::new(
        tart,
        Ps,
        Files::of_this_user(),
        &checkout,
        std::process::id(),
        wait,
    )
}

/// Starts `name` as a clone of `source` in the place of the claim,
/// after waiting for the place, and waits until it is up. `start` runs
/// under the lock of the tier, so no process of the tier looks at the
/// disk image of the guest in that moment. The wait for the guest to
/// come up, which can last minutes, takes no lock.
///
/// A program outside the tier can still look, such as a `tart list`
/// that a person types. Then the guest gets one more try: nothing of
/// Vapor is in it yet, so this hides no fault of the product, and no
/// test is done again.
fn start_clone<P: Processes>(
    claim: &Claim<'_, Tart, P>,
    source: &str,
    name: &str,
    start: impl Fn() -> Result<Guest, Failure>,
) -> Result<Guest, Failure> {
    let tart = claim.places().store();
    let mut again = false;
    loop {
        let began = Cell::new(tart.clock().now());
        // A start that fails deletes its clone.
        let started = claim
            .start(source, name, || {
                began.set(tart.clock().now());
                start()
            })
            .and_then(|mut guest| match guest.come_up() {
                Ok(()) => Ok(guest),
                Err(failure) => {
                    // Under the lock, like every stop of a guest.
                    let _ = claim.places().locked(|| guest.destroy());
                    Err(failure)
                }
            });
        let failure = match started {
            Ok(guest) => return Ok(guest),
            Err(failure) => failure,
        };
        // Tart's store showed a free place, so a guest that the store
        // does not show has it.
        if tart::is_over_limit(&failure.message) {
            return Err(Failure::new(format!(
                "this Mac already runs {MAX_MACOS_GUESTS} macOS guests, the most that Apple permits, and Tart does not know each of them. A guest of another program, or of another user, counts too: {failure}"
            )));
        }
        let line = match tart.refused_disk(&failure, tart.clock().now() - began.get()) {
            Ok(Some(line)) => line,
            Ok(None) => return Err(failure),
            Err(reason) => {
                return Err(Failure::new(format!(
                    "the log of macOS cannot be read ({reason}), so nothing says whether the disk image of `{name}` was open in another program: {failure}"
                )));
            }
        };
        if again {
            return Err(Failure::new(format!(
                "another program had the disk image of `{name}` open at two starts in a row. `tart list` and `tart get` open it. The log of macOS says `{line}`: {failure}"
            )));
        }
        again = true;
        tart.note_second_try(name, &line);
        println!(
            "[vm] `{name}` did not start, because another program had its disk image open. `tart list` and `tart get` open it, so do not use them while a guest starts. One more try in {}s",
            START_AGAIN_AFTER.as_secs()
        );
        tart.clock().sleep(START_AGAIN_AFTER);
    }
}

/// Starts `name` as a clone of the prepared guest of the claim's
/// place, which [`ensure_prepared`] made.
pub(crate) fn start_guest<P: Processes>(
    claim: &Claim<'_, Tart, P>,
    name: &str,
    paths: &Paths,
    results: &Path,
    session: Session,
) -> Result<Guest, Failure> {
    let tart = claim.places().store();
    start_clone(claim, &prepared_name(claim.place()), name, || {
        Guest::start(tart, name, &paths.stage, results, session)
    })
}

// -- The shared guest -------------------------------------------------

/// Puts Vapor in a shared guest into a start state: no trace of an
/// earlier scenario, then the app started the way a user starts it.
fn reset(ctx: &Ctx, start: Start) -> Result<(), Failure> {
    if ctx.account.is_some() {
        // The sign-in is in the keychain, which the lines below leave.
        let _ = ctx.vapor("auth logout");
    }
    // End the app first, so it cannot start the service again, then
    // remove the service and everything Vapor wrote.
    ctx.guest.sh_ok(&format!(
        "pkill -x Vapor; '{CLI_PATH}' service uninstall >/dev/null 2>&1; pkill -x vapord; \
         rm -rf ~/.vapor ~/VaporTest; true"
    ))?;
    wait_until(
        Duration::from_secs(30),
        "the app and the daemon of the earlier scenario to end",
        || !ctx.process_runs("Vapor") && !ctx.process_runs("vapord"),
    )?;
    match start {
        Start::Profile => ctx.set_profile()?,
        // An install whose last profile went: the service stays, and the
        // app opened its setup at its first start already. The first
        // start of a new install is a scenario of its own.
        Start::Unconfigured => drop(ctx.vapor_ok("service install")?),
    }
    ctx.launch_app()?;
    if start == Start::Unconfigured {
        ctx.app().wait_for(SETUP_WINDOW, None)?;
        ctx.app().click(SETUP_CANCEL, Some(SETUP_WINDOW))?;
        ctx.app().wait_gone(SETUP_WINDOW, None)?;
    }
    ctx.wait_service_running()?;
    ui::close_notifications(ctx.guest);
    Ok(())
}

/// Answers once, for a shared guest, the question in which macOS asks
/// whether Vapor may notify. macOS keeps the answer, and the question
/// would otherwise come in the middle of a scenario, over the app. The
/// app asks once it has a profile.
fn allow_notifications(
    guest: &mut Guest,
    copy: &Copy,
    build: &Build,
    evidence: &str,
) -> Result<(), Failure> {
    let ctx = Ctx::new(guest, copy, build, evidence)?;
    ctx.set_profile()?;
    ctx.launch_app()?;
    ctx.wait_notifications_question()?;
    ctx.answer_notifications_question("Allow")
}

// -- One scenario -----------------------------------------------------

/// The failure of a scenario that did not run, with its line. The load
/// is the one of this moment: it can be why its guest did not come up.
fn failed(scenario: &Job, reason: String, results: &Path) -> ScenarioResult {
    not_run(scenario, Verdict::Fail, reason, results)
}

/// Why `--here` cannot run the scenario, or `None` when it can: it is one
/// machine, and nothing makes it fresh again.
fn not_here(scenario: &Scenario) -> Option<&'static str> {
    if !matches!(scenario.guest, GuestKind::Shared(_)) {
        return Some("it needs a guest with no trace of Vapor, and `--here` has none");
    }
    let needs_the_image = scenarios::GUEST_IMAGE_ONLY.contains(&scenario.name);
    needs_the_image.then_some(
        "it needs the keychain of the guest image and no Internet, and `--here` has neither",
    )
}

/// The result of a scenario that this run cannot give its older build, or
/// its guest: a skip in the whole suite, and a failure when `--only` named
/// it, because a person asked for it.
fn cannot_run(scenario: Scenario, reason: &str, named: bool, results: &Path) -> ScenarioResult {
    let verdict = if named { Verdict::Fail } else { Verdict::Skip };
    not_run(&Job::of(scenario), verdict, reason.to_string(), results)
}

fn not_run(scenario: &Job, verdict: Verdict, reason: String, results: &Path) -> ScenarioResult {
    let load = Load::now();
    let result = ScenarioResult {
        id: scenario.id.to_string(),
        name: scenario.name(),
        proves: scenario.proves.to_string(),
        verdict,
        reasons: vec![reason],
        seconds: 0.0,
        load_at_start: load,
        load_at_end: load,
        guest: None,
        started_at: None,
        evidence: results.join(scenario.slug()).display().to_string(),
        notes: Vec::new(),
    };
    println!("[vm] {}", result.line());
    result
}

/// Runs one scenario in `guest`, with a video when the run asked for
/// one and, on a failure, a screenshot and the list of controls. A video
/// that is not whole is a failure too: a person asked for it.
fn run_scenario(
    scenario: &Job,
    guest: &mut Guest,
    copy: &Copy,
    build: &Build,
    video: bool,
    account: Option<&TestAccount>,
    seed: u64,
) -> ScenarioResult {
    let evidence = guest.results().to_path_buf();
    or_panicked(|| {
        Ok(run_scenario_in(
            scenario, guest, copy, build, video, account, seed,
        ))
    })
    .unwrap_or_else(|failure| failed(scenario, failure.message, &evidence))
}

fn run_scenario_in(
    scenario: &Job,
    guest: &mut Guest,
    copy: &Copy,
    build: &Build,
    video: bool,
    account: Option<&TestAccount>,
    seed: u64,
) -> ScenarioResult {
    let started = Instant::now();
    let slug = scenario.slug();
    let evidence = guest.results().join(&slug).display().to_string();
    let mut result = ScenarioResult {
        id: scenario.id.to_string(),
        name: scenario.name(),
        proves: scenario.proves.to_string(),
        verdict: Verdict::Pass,
        reasons: Vec::new(),
        seconds: 0.0,
        load_at_start: Load::now(),
        load_at_end: None,
        guest: Some(guest.name().to_string()),
        started_at: Some(seconds_since_1970()),
        evidence,
        notes: Vec::new(),
    };
    let mut ctx = match Ctx::new(guest, copy, build, &slug) {
        Ok(ctx) => ctx,
        Err(failure) => {
            result.verdict = Verdict::Fail;
            result.reasons.push(failure.message);
            result.load_at_end = Load::now();
            println!("[vm] {}", result.line());
            return result;
        }
    };
    ctx.record_video = video;
    ctx.account = account;
    ctx.from = scenario.from.as_ref();
    ctx.seed = seed;
    let outcome = match scenario.guest {
        GuestKind::Shared(start) => reset(&ctx, start),
        GuestKind::Drive | GuestKind::DrivePublished => reset(&ctx, Start::Unconfigured),
        GuestKind::Fresh | GuestKind::Update | GuestKind::Published | GuestKind::Recorded => Ok(()),
    }
    .and_then(|()| {
        ctx.start_video();
        or_panicked(|| (scenario.run)(&mut ctx))
    });
    // Before the evidence is collected, which takes a while.
    result.load_at_end = Load::now();
    if let Err(failure) = outcome {
        result.verdict = Verdict::Fail;
        result.reasons.push(failure.message);
        if screen_stands_still(ctx.guest) {
            // A picture and the list of the controls would wait for nothing.
            ctx.trace_screen();
            // First, because it is why the scenario waited for something in vain.
            let cause = format!(
                "{STANDS_STILL}: `{SCREEN_TRACE}/` in the evidence says what its processes wait for"
            );
            result.reasons.insert(0, cause);
        } else {
            let _ = ctx.shot_with_notifications("failure");
            ctx.dump_controls();
        }
    }
    ctx.collect_logs();
    ctx.stop_video();
    if !ctx.lost_videos.is_empty() {
        result.verdict = Verdict::Fail;
        result.reasons.append(&mut ctx.lost_videos);
    }
    result.notes = std::mem::take(&mut ctx.notes);
    if let Some(account) = account {
        account.clean(&mut result);
    }
    result.seconds = started.elapsed().as_secs_f64();
    println!("[vm] {}", result.line());
    result
}

/// What `run` gives. A panic in it is a failure like any other, so the run
/// goes on and keeps the results that it has.
fn or_panicked<T>(run: impl FnOnce() -> Result<T, Failure>) -> Result<T, Failure> {
    panic::catch_unwind(AssertUnwindSafe(run)).unwrap_or_else(|payload| {
        let said = payload
            .downcast_ref::<String>()
            .map(String::as_str)
            .or_else(|| payload.downcast_ref::<&str>().copied())
            .unwrap_or("with no text");
        Err(Failure::new(format!("{PANICKED}: {said}")))
    })
}

const PANICKED: &str = "the harness panicked";
const STANDS_STILL: &str = "the screen of the guest stands still";

/// Whether a scenario left its guest in a state that no other one can use. What
/// it had to put back, such as a process that it stopped, is not put back when
/// the harness panicked in it. And with a screen that stands still each scenario
/// waits for its limits and is red.
fn spoiled_its_guest(result: &ScenarioResult) -> bool {
    (result.reasons.iter())
        .any(|reason| reason.starts_with(PANICKED) || reason.starts_with(STANDS_STILL))
}

// -- The scenarios of the installed app --------------------------------

/// How many scenarios must be left for a second shared guest. Its start
/// and the install take as long as one scenario.
const LEAST_FOR_A_SECOND_GUEST: usize = 4;

/// The name of the first shared guest of a run after the name of the
/// run, and of the second one. [`Place::of`] reads the place from it.
const FIRST_SHARED: &str = "shared";
const SECOND_SHARED: &str = "shared2";

/// The scenarios of the installed app that no guest took yet. Each
/// shared guest takes its next one here, so a scenario runs one time,
/// in the guest that is free first.
struct Left(Mutex<VecDeque<Job>>);

impl Left {
    fn new(jobs: &[Job]) -> Self {
        Self(Mutex::new(jobs.iter().cloned().collect()))
    }

    /// A guest that panicked with the lock took a whole scenario or none.
    fn list(&self) -> MutexGuard<'_, VecDeque<Job>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn take(&self) -> Option<Job> {
        self.list().pop_front()
    }

    fn count(&self) -> usize {
        self.list().len()
    }

    /// Runs `run` for one scenario after the other until none is left. After
    /// a red one it asks whether the guest `can_go_on`: one that is gone, or in
    /// a state that nobody knows, would fail each scenario, and so take them
    /// all from the other guest.
    fn each(
        &self,
        mut run: impl FnMut(&Job) -> ScenarioResult,
        can_go_on: impl Fn(&ScenarioResult) -> bool,
    ) -> OfAGuest {
        let mut of = OfAGuest::default();
        while let Some(scenario) = self.take() {
            let result = run(&scenario);
            let ends = result.verdict.is_red() && !can_go_on(&result);
            of.results.push(result);
            if ends {
                of.ended_after = Some(scenario.id);
                break;
            }
        }
        of
    }
}

/// What one shared guest did.
#[derive(Debug, Default)]
struct OfAGuest {
    results: Vec<ScenarioResult>,
    /// The scenario after which the guest took no other one: it gave no
    /// answer, its screen stood still, or the harness panicked in it.
    ended_after: Option<&'static str>,
}

/// How long a guest has to answer the smallest command, and how long it can
/// be away: one that starts again needs about half a minute.
const ANSWER_LIMIT: Duration = Duration::from_secs(20);
const AWAY_LIMIT: Duration = Duration::from_secs(60);

fn is_alive(guest: &Guest) -> bool {
    let answers = || {
        guest
            .sh_within("true", ANSWER_LIMIT)
            .is_ok_and(|output| output.status.success())
    };
    wait_until(AWAY_LIMIT, "the guest to answer", answers).is_ok()
}

/// How long a guest has to take a picture of its screen. It takes less than a
/// second, and some seconds on a busy host.
const PICTURE_LIMIT: Duration = Duration::from_secs(60);

/// Whether the guest runs commands and draws nothing any more. The process that
/// draws the screen can wait in the kernel for ever, and each process that asks
/// it for something waits too.
fn screen_stands_still(guest: &Guest) -> bool {
    let picture = "screencapture -x /tmp/vapor-vm-screen.png";
    is_alive(guest) && guest.sh_within(picture, PICTURE_LIMIT).is_err()
}

/// Whether a run uses the place of the fresh guests: for these, or for a
/// second shared guest. `one_guest` rules the second one out: the
/// scenarios against Google Drive share one sign-in and one folder in the
/// account, and `--here` is one machine.
fn asks_for_the_second_place(shared: &[Job], fresh: &[Job], one_guest: bool) -> bool {
    !fresh.is_empty() || (!one_guest && shared.len() > LEAST_FOR_A_SECOND_GUEST)
}

/// The scenarios of `asked` that have no result: no guest came up for
/// them, or the harness panicked while one ran.
fn without_result(asked: &[Job], results: &[ScenarioResult]) -> Vec<Job> {
    // By name: a scenario that starts from each published version has one id.
    let done: BTreeSet<&str> = results.iter().map(|result| result.name.as_str()).collect();
    asked
        .iter()
        .filter(|job| !done.contains(job.name().as_str()))
        .cloned()
        .collect()
}

struct Run<'a> {
    id: &'a str,
    dir: &'a Path,
    paths: &'a Paths,
    copy: &'a Copy,
    build: &'a Build,
    keep: bool,
    video: bool,
    places: &'a TartPlaces,
    /// The test account of a run with `--drive`.
    account: Option<&'a TestAccount>,
    seed: u64,
}

/// The claim of a group of scenarios on its place, or `None` for a
/// group with no scenario.
type GroupClaim<'a> = Option<TartClaim<'a>>;

impl Run<'_> {
    fn guest_name(&self, suffix: &str) -> String {
        self.paths
            .guest_name(&format!("run-{}-{}", self.id, suffix.to_lowercase()))
    }

    /// Deletes a guest, or with `--keep` leaves the guest of a failure
    /// running as the tier started it (no window, no route to the
    /// Internet) and says how to look at it and how to delete it.
    /// Returns whether the guest was kept.
    fn finish(&self, guest: Guest, any_failed: bool) -> bool {
        if self.keep && any_failed && is_alive(&guest) {
            println!(
                "[vm] kept the guest `{name}`, which still runs. A command in it: `tart exec {name} /usr/local/bin/vapor status`. It holds its place until `./scripts/vm.sh --guest-stop` deletes it",
                name = guest.name()
            );
            guest.detach();
            return true;
        }
        if let Err(failure) = self.places.locked(|| guest.destroy()) {
            println!("[vm] {failure}");
        }
        false
    }

    /// Scenarios of the installed app, in one guest, in turn, as long as
    /// some are left. In a run with `--drive` that guest has a route to
    /// the Internet. A guest that does not come up took no scenario.
    fn shared(&self, left: &Left, claim: TartClaim<'_>, suffix: &str) -> Result<OfAGuest, Failure> {
        let session = match self.account {
            Some(_) => Session::RunWithInternet,
            None => Session::Run,
        };
        let name = self.guest_name(suffix);
        let started = ensure_prepared(&claim, self.paths)
            .and_then(|()| start_guest(&claim, &name, self.paths, self.dir, session));
        let mut guest = match started {
            Ok(guest) => guest,
            // The other guest left nothing to wait for.
            Err(failure) if places::is_no_place(&failure) && !claim.is_wanted() => {
                return Ok(OfAGuest::default());
            }
            Err(failure) => return Err(failure),
        };
        let installed = check_permissions(&guest)
            .and_then(|()| {
                guest.sh_ok(&format!(
                    "sudo installer -pkg '{}/{INSTALLER}' -target / && test -d '{APP_PATH}'",
                    guest_stage()
                ))
            })
            // Before the first start of the app, which takes the client
            // from its environment.
            .and_then(|_| self.account.map_or(Ok(()), |it| it.give_client(&guest)))
            .and_then(|()| {
                allow_notifications(
                    &mut guest,
                    self.copy,
                    self.build,
                    &format!("{suffix}-notifications"),
                )
            });
        if let Err(failure) = installed {
            // Under the lock, like every stop of a guest.
            let _ = self.places.locked(|| guest.destroy());
            return Err(failure);
        }
        let guest = RefCell::new(guest);
        let of = left.each(
            |scenario| {
                if stop_requested() {
                    return failed(scenario, "not run: the run was stopped".into(), self.dir);
                }
                run_scenario(
                    scenario,
                    &mut guest.borrow_mut(),
                    self.copy,
                    self.build,
                    self.video,
                    self.account,
                    self.seed,
                )
            },
            |result| stop_requested() || (!spoiled_its_guest(result) && is_alive(&guest.borrow())),
        );
        let guest = guest.into_inner();
        let any_failed = of.results.iter().any(|result| result.verdict.is_red());
        if self.finish(guest, any_failed) {
            claim.leave_guest();
        }
        Ok(of)
    }

    /// The scenarios of the install, each in a fresh clone. The run
    /// has the place of the fresh guests from the first clone to the
    /// last, so no other process takes it between two scenarios. Gives
    /// the claim back when another guest can start in the place.
    fn fresh<'c>(
        &self,
        scenarios: &[Job],
        claim: TartClaim<'c>,
    ) -> (Vec<ScenarioResult>, GroupClaim<'c>) {
        // A guest that `--keep` left runs in the place, so no later
        // scenario can have it.
        let mut kept: Option<String> = None;
        // A wait that ended with no place is not repeated for each
        // scenario that comes after: the run waited as long as it was
        // told to.
        let mut no_place: Option<String> = None;
        if !scenarios.is_empty()
            && let Err(failure) = ensure_prepared(&claim, self.paths)
        {
            let results = scenarios
                .iter()
                .map(|scenario| {
                    failed(
                        scenario,
                        format!("not run: the fresh guests have no guest to clone: {failure}"),
                        self.dir,
                    )
                })
                .collect();
            return (results, None);
        }
        let results = scenarios
            .iter()
            .map(|scenario| {
                if let Some(kept) = &kept {
                    return failed(
                        scenario,
                        format!(
                            "not run: `--keep` left the guest `{kept}` in the place of the fresh guests"
                        ),
                        self.dir,
                    );
                }
                if let Some(reason) = &no_place {
                    return failed(
                        scenario,
                        format!("not run: an earlier scenario of the install got {reason}"),
                        self.dir,
                    );
                }
                let from = scenario.from.as_ref();
                let from = from.map_or(String::new(), |from| {
                    format!("-{}", from.version.replace('.', "-"))
                });
                let name = self.guest_name(&format!("{}{from}", scenario.id));
                match start_guest(&claim, &name, self.paths, self.dir, Session::Run) {
                    Ok(mut guest) => {
                        let result = run_scenario(
                            scenario,
                            &mut guest,
                            self.copy,
                            self.build,
                            self.video,
                            None,
                            self.seed,
                        );
                        if self.finish(guest, result.verdict.is_red()) {
                            kept = Some(name);
                        }
                        result
                    }
                    Err(failure) => {
                        if places::is_no_place(&failure) {
                            no_place = Some(failure.message.clone());
                        }
                        failed(
                            scenario,
                            format!("the fresh guest did not come up: {failure}"),
                            self.dir,
                        )
                    }
                }
            })
            .collect();
        if kept.is_some() {
            claim.leave_guest();
            return (results, None);
        }
        (results, no_place.is_none().then_some(claim))
    }

    /// Runs both groups side by side. Each waits for its own place, and
    /// gives it back when nothing is left for it. The scenarios of the
    /// installed app start in the place of the shared guest, and a
    /// second guest helps with them in the other place once the fresh
    /// guests are done. Returns the results, and what went wrong with a
    /// shared guest that no scenario is red for.
    fn both_groups(
        &self,
        shared: &[Job],
        fresh: &[Job],
        left: &Left,
        shared_claim: GroupClaim<'_>,
        fresh_claim: GroupClaim<'_>,
    ) -> (Vec<ScenarioResult>, Vec<String>) {
        // With no first guest any more, one scenario is reason enough.
        let first_ended = AtomicBool::new(shared_claim.is_none());
        let first_is_wanted = || left.count() > 0;
        let second_is_wanted = || match first_ended.load(Ordering::Relaxed) {
            true => left.count() > 0,
            false => left.count() >= LEAST_FOR_A_SECOND_GUEST,
        };
        let mut results = Vec::new();
        let mut faults = Vec::new();
        let mut take = |guest: &str, of: Result<OfAGuest, Failure>| {
            let fault = match of {
                Ok(of) => {
                    results.extend(of.results);
                    of.ended_after.map(|last| {
                        format!(
                            "the guest `{guest}` took no scenario after {last}: it gave no answer any more, its screen stood still, or the harness panicked"
                        )
                    })
                }
                Err(failure) => Some(format!("the guest `{guest}` did not come up: {failure}")),
            };
            faults.extend(fault.map(|it| self.account.map_or(it.clone(), |a| a.scrub(&it))));
        };
        thread::scope(|scope| {
            let first = shared_claim.map(|claim| {
                let claim = claim.while_wanted(&first_is_wanted);
                let first_ended = &first_ended;
                scope.spawn(move || {
                    let of = or_panicked(|| self.shared(left, claim, FIRST_SHARED));
                    first_ended.store(true, Ordering::Relaxed);
                    of
                })
            });
            if let Some(claim) = fresh_claim {
                let (of_the_install, claim) = self.fresh(fresh, claim);
                take(
                    SECOND_SHARED,
                    Ok(OfAGuest {
                        results: of_the_install,
                        ended_after: None,
                    }),
                );
                // The first guest can still end with work left for it. So the
                // place stays with the run until the list is empty.
                while !second_is_wanted() && left.count() > 0 && !stop_requested() {
                    thread::sleep(Duration::from_secs(1));
                }
                if let Some(claim) = claim.filter(|_| second_is_wanted()) {
                    let claim = claim.while_wanted(&second_is_wanted);
                    take(
                        SECOND_SHARED,
                        or_panicked(|| self.shared(left, claim, SECOND_SHARED)),
                    );
                }
            }
            if let Some(first) = first {
                take(
                    FIRST_SHARED,
                    first
                        .join()
                        .unwrap_or_else(|_| Err(Failure::new("the harness panicked"))),
                );
            }
        });
        end_of(shared, results, faults, self.dir)
    }
}

/// The results of a run whose guests are done, and what went wrong with one
/// that no scenario is red for. Each scenario of `shared` that no guest ran is
/// red here, with `faults` as the reason.
fn end_of(
    shared: &[Job],
    mut results: Vec<ScenarioResult>,
    faults: Vec<String>,
    dir: &Path,
) -> (Vec<ScenarioResult>, Vec<String>) {
    let missing = without_result(shared, &results);
    if missing.is_empty() {
        return (results, faults);
    }
    let reason = faults.join("; ");
    results.extend(
        missing
            .iter()
            .map(|scenario| failed(scenario, reason.clone(), dir)),
    );
    (results, Vec::new())
}

/// The scenarios of a run. The ones against Google Drive use an account
/// and the Internet, so they run with `drive` only, and alone.
fn select(only: &[String], drive: bool) -> Result<Vec<Scenario>, Failure> {
    let all = scenarios::all();
    let is = |scenario: &Scenario, wanted: &str| {
        scenario.id.eq_ignore_ascii_case(wanted) || scenario.name == wanted
    };
    for wanted in only {
        let Some(scenario) = all.iter().find(|scenario| is(scenario, wanted)) else {
            return Err(Failure::new(format!(
                "no scenario has the id or the name `{wanted}`; see --list"
            )));
        };
        let needs_drive = scenario.guest.needs_drive();
        ensure!(
            needs_drive == drive,
            "{} {}",
            scenario.id,
            if needs_drive {
                "runs against Google Drive with the test account: add --drive"
            } else {
                "does not run against Google Drive: run it with no --drive"
            }
        );
    }
    Ok(all
        .into_iter()
        .filter(|scenario| scenario.guest.needs_drive() == drive)
        .filter(|scenario| only.is_empty() || only.iter().any(|wanted| is(scenario, wanted)))
        .collect())
}

/// The guests in the store whose names start with `prefix`.
fn guests_of<P: Processes>(places: &Places<Tart, P>, prefix: &str) -> Result<Vec<String>, Failure> {
    let vms = places.locked(|| places.store().list())?;
    Ok(vms
        .into_iter()
        .map(|vm| vm.name)
        .filter(|name| name.starts_with(prefix))
        .collect())
}

/// The failure of a run that left a guest whose name starts with
/// `prefix`. A look that fails is one too, and not the end of the run:
/// the report of its scenarios is still to be written.
pub(crate) fn guest_left<P: Processes>(
    places: &Places<Tart, P>,
    prefix: &str,
    dir: &Path,
) -> Option<ScenarioResult> {
    let reason = match guests_of(places, prefix) {
        Ok(left) if left.is_empty() => return None,
        Ok(left) => format!("the run left these VMs: {}", left.join(", ")),
        Err(failure) => format!("nothing says whether the run left a VM: {failure}"),
    };
    Some(fault_of_the_run(
        "no-guest-left",
        "a run deletes every guest it made",
        vec![reason],
        dir,
    ))
}

/// The failure of the run itself and of no scenario, with its line.
fn fault_of_the_run(name: &str, proves: &str, reasons: Vec<String>, dir: &Path) -> ScenarioResult {
    let load = Load::now();
    let result = ScenarioResult {
        id: "VM".to_string(),
        name: name.to_string(),
        proves: proves.to_string(),
        verdict: Verdict::Fail,
        reasons,
        seconds: 0.0,
        load_at_start: load,
        load_at_end: load,
        guest: None,
        started_at: None,
        evidence: dir.display().to_string(),
        notes: Vec::new(),
    };
    println!("[vm] {}", result.line());
    result
}

fn seconds_since_1970() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs())
        .unwrap_or_default()
}

pub(crate) fn run_id() -> String {
    format!("{}-{}", seconds_since_1970(), std::process::id())
}

/// Runs the selected scenarios. `Ok(true)` is a green run.
pub fn run(options: &RunOptions) -> Result<bool, Failure> {
    let started = Instant::now();
    let paths = Paths::new(&options.repo_root)?;
    let tart = if options.here {
        Tart::on(Arc::new(Here::new()?))
    } else {
        check_host()?;
        check_image()?;
        Tart::default()
    };
    let scenarios = select(&options.only, options.drive)?;
    let copy = Copy::load(&options.repo_root)?;
    let build = Build::load(&options.repo_root)?;
    let older = OlderBuilds::of(options.previous.as_deref(), &build.version, &paths.vm_root);
    stage(&paths, &older)?;
    let id = run_id();
    // Before the run asks for a place: a sign-in that is missing or over
    // ends it here.
    let account = options
        .drive
        .then(|| TestAccount::open(&options.repo_root, &id))
        .transpose()?;
    if let Some(same) = older.not_tested() {
        println!(
            "[vm] this build has the version of the published {}, so no scenario updates from that one",
            same.version
        );
    }
    let (mut selected, mut cannot) = (Vec::new(), Vec::new());
    for scenario in scenarios {
        let refused = options.here.then(|| not_here(&scenario)).flatten();
        match (refused, older.jobs(scenario)) {
            (Some(reason), _) => cannot.push((scenario, reason)),
            (None, Some(jobs)) => selected.extend(jobs),
            (None, None) => cannot.push((scenario, older.reason.as_str())),
        }
    }
    let (mut shared, fresh): (Vec<Job>, Vec<Job>) = (selected.iter().cloned())
        .partition(|job| matches!(job.guest, GuestKind::Shared(_)) || job.guest.needs_drive());
    // One that fails can leave an older build in the guest, and only
    // another one of its kind installs what it needs.
    shared.sort_by_key(|job| job.guest == GuestKind::DrivePublished);
    // The run asks for its places before anything else in the store:
    // from here it has its turn, and a clean of another checkout
    // leaves the prepared guests for it.
    let left = Left::new(&shared);
    let places = places_of(tart, &paths, options.wait)?;
    let ask = |place: Place, wanted: bool| wanted.then(|| places.ask(place)).transpose();
    let shared_claim = ask(Place::Shared, !shared.is_empty())?;
    let fresh_claim = ask(
        Place::Fresh,
        asks_for_the_second_place(&shared, &fresh, options.drive || options.here),
    )?;
    remove_ended_guests(&paths, &places)?;

    let dir = paths.vm_root.join(format!("run-{id}"));
    fs::create_dir_all(&dir)?;
    println!(
        "[vm] run {id}: {} scenario(s), evidence in {}",
        selected.len() + cannot.len(),
        dir.display()
    );
    let named = !options.only.is_empty();
    let not_run: Vec<ScenarioResult> = cannot
        .iter()
        .map(|(scenario, reason)| cannot_run(*scenario, reason, named, &dir))
        .collect();
    let load_at_start = Load::now();
    if let Some(load) = load_at_start.filter(|load| load.is_high()) {
        println!(
            "[vm] WARNING: {load} before this run starts anything. The guests share those cores, so a scenario can fail on a wait for the app or the daemon with no fault of the product. Each FAIL names the load, and report.json has it for each scenario"
        );
    }

    let run = Run {
        id: &id,
        dir: &dir,
        paths: &paths,
        copy: &copy,
        build: &build,
        keep: options.keep,
        video: options.video,
        places: &places,
        account: account.as_ref(),
        seed: options.seed,
    };
    let (mut results, warnings) =
        run.both_groups(&shared, &fresh, &left, shared_claim, fresh_claim);
    for warning in &warnings {
        println!("[vm] WARNING: {warning}. Each scenario has a result all the same");
    }
    results.extend(not_run);
    results.sort_by(|a, b| a.id.cmp(&b.id));

    // A run leaves no VM of its own, except a guest that --keep asked for.
    let kept = options.keep && results.iter().any(|result| result.verdict.is_red());
    if !kept {
        results.extend(guest_left(
            &places,
            &paths.guest_name(&format!("run-{id}-")),
            &dir,
        ));
    }

    if let Some(account) = &account {
        let green = !options.keep
            && !stop_requested()
            && !results.iter().any(|result| result.verdict.is_red());
        let faults = account.close(&dir, green);
        if !faults.is_empty() {
            results.push(fault_of_the_run(
                "account-closed",
                "a run leaves no folder in the test account and nothing of its sign-in on this Mac",
                faults,
                &dir,
            ));
        }
    }

    let report = Report {
        run: id.clone(),
        image: if options.here {
            here::machine()
        } else {
            tart::image()
        },
        build: build.version.clone(),
        passed: results
            .iter()
            .filter(|result| result.verdict == Verdict::Pass)
            .count(),
        failed: results
            .iter()
            .filter(|result| result.verdict.is_red())
            .count(),
        skipped: results
            .iter()
            .filter(|result| result.verdict == Verdict::Skip)
            .count(),
        seconds: started.elapsed().as_secs_f64(),
        second_tries: places.store().second_tries(),
        warnings,
        load_at_start,
        scenarios: results,
    };
    let json = serde_json::to_string_pretty(&report)?;
    let report_path = options
        .json
        .clone()
        .unwrap_or_else(|| dir.join("report.json"));
    fs::write(&report_path, json)?;
    // A skip is named in the last line, so a gate that reads only that
    // line still sees which scenario did not run.
    let skipped: Vec<&str> = report
        .scenarios
        .iter()
        .filter(|result| result.verdict == Verdict::Skip)
        .map(|result| result.id.as_str())
        .collect();
    let skipped = if skipped.is_empty() {
        String::new()
    } else {
        format!(", {} skipped ({})", skipped.len(), skipped.join(", "))
    };
    println!(
        "[vm] {} passed, {} failed{skipped}, {} second tries to start a guest, in {:.0}s; report: {}",
        report.passed,
        report.failed,
        report.second_tries.len(),
        report.seconds,
        report_path.display()
    );
    Ok(report.failed == 0)
}

// -- Setup, the manual guest, and cleaning -----------------------------

/// Downloads the installers of the published versions, pulls the image
/// when it is missing, and makes the prepared guest. The one command of the
/// tier that uses the network. With `installers` it does the first part only.
pub fn setup(repo_root: &Path, installers: bool) -> Result<(), Failure> {
    let paths = Paths::new(repo_root)?;
    for published in published::all() {
        published.fetch(&paths.vm_root)?;
        println!("[vm] the installer of {} is here", published.version);
    }
    if installers {
        return Ok(());
    }
    check_host()?;
    let places = tart_places(&paths, places::DEFAULT_WAIT)?;
    if places.store().image_present() {
        println!("[vm] the guest image is already in Tart's store");
    } else {
        println!(
            "[vm] pulling {} into Tart's store (~/.tart): about 32 GB to download, 36 GB on disk",
            tart::image()
        );
        places.store().pull_image()?;
    }
    stage_driver(&paths)?;
    // One after the other, each in its own place, so that a setup next
    // to a run of another checkout asks for one place at a time.
    for place in Place::ALL {
        ensure_prepared(&places.ask(place)?, &paths)?;
    }
    println!("[vm] ready: ./scripts/vm.sh runs the scenarios");
    Ok(())
}

/// Deletes the guests of this checkout that no longer run and that no
/// run deletes: a manual guest whose window a person closed, and what a
/// process that was killed left of a prepared guest. A guest that runs
/// is never touched here; only its owner ends it.
pub(crate) fn remove_ended_guests(paths: &Paths, places: &TartPlaces) -> Result<(), Failure> {
    // Under the lock no guest is between its clone and its start.
    places.locked(|| {
        let store = places.store();
        let prefixes = Place::ALL
            .map(Place::manual_prefix)
            .into_iter()
            .chain([PREPARE_PREFIX])
            .map(|prefix| paths.guest_name(prefix))
            .collect::<Vec<_>>();
        for vm in store.list()?.iter().filter(|vm| {
            vm.is_ours()
                && !vm.is_running()
                && prefixes.iter().any(|prefix| vm.name.starts_with(prefix))
        }) {
            store.delete(&vm.name)?;
        }
        Ok(())
    })
}

/// Starts a guest with the build installed and the app started, and
/// leaves it running for manual work. It has no time limit. With
/// `second` it takes the place of the fresh guests, so the scenarios
/// of the installed app and another manual guest still have theirs.
/// With `internet` it has a route to the Internet. It waits for its
/// place in the same queue as a run, for `wait` behind a guest that no
/// run owns.
pub fn manual_guest(
    repo_root: &Path,
    window: bool,
    second: bool,
    internet: bool,
    wait: Duration,
) -> Result<(), Failure> {
    let paths = Paths::new(repo_root)?;
    check_host()?;
    check_image()?;
    let copy = Copy::load(repo_root)?;
    let build = Build::load(repo_root)?;
    stage(&paths, &OlderBuilds::default())?;
    let place = if second { Place::Fresh } else { Place::Shared };
    let places = tart_places(&paths, wait)?;
    let claim = places.ask(place)?;
    remove_ended_guests(&paths, &places)?;
    ensure_prepared(&claim, &paths)?;

    let id = run_id();
    let dir = paths.vm_root.join(format!("manual-{id}"));
    fs::create_dir_all(&dir)?;
    let name = paths.guest_name(&format!("{}{id}", place.manual_prefix()));
    let mut guest = start_guest(
        &claim,
        &name,
        &paths,
        &dir,
        Session::Manual { window, internet },
    )?;
    let ready = (|| {
        let ctx = Ctx::new(&mut guest, &copy, &build, "session")?;
        ctx.install()?;
        ctx.launch_app()?;
        // A new install has no profile: its first start opens the setup
        // and registers nothing before Start.
        ctx.app().wait_for(SETUP_WINDOW, None).map(drop)
    })();
    if let Err(failure) = ready {
        let _ = places.locked(|| guest.destroy());
        return Err(failure);
    }
    println!(
        "[vm] the guest `{name}` runs with this build installed and the app started, in its setup window."
    );
    if internet {
        println!("  it has a route to the Internet, for a test that needs it");
    }
    if window {
        println!(
            "  its screen is in a Tart window on this Mac: use the app in it as a user does. The guest user is `admin`"
        );
        println!(
            "  the window has no time limit: it stays until it is closed, or until --guest-stop"
        );
    }
    println!("  a command in the guest:  tart exec {name} /usr/local/bin/vapor status");
    println!(
        "  the controls of the app: tart exec {name} '{}/{DRIVER}' tree sh.arn.vapor",
        guest_stage()
    );
    println!(
        "  a screenshot:            tart exec {name} /usr/sbin/screencapture -x '{}/session/shot.png'",
        guest_results()
    );
    println!("  files from the guest:    {}", dir.display());
    println!("  stop and delete it:      ./scripts/vm.sh --guest-stop");
    guest.detach();
    claim.leave_guest();
    Ok(())
}

/// Stops and deletes every guest of this checkout: a manual guest, a
/// guest that `--keep` left, and a guest of a run that was killed.
/// Under the lock, like every stop of a guest.
pub fn stop_guests(repo_root: &Path) -> Result<usize, Failure> {
    let paths = Paths::new(repo_root)?;
    let places = tart_places(&paths, places::DEFAULT_WAIT)?;
    places.locked(|| places::delete_guests(places.store(), &paths.guest_name("")))
}

/// Stops and deletes the guests of this checkout, then the prepared
/// guests, which every checkout shares, unless another checkout still
/// needs them. The pulled image stays.
pub fn clean(repo_root: &Path) -> Result<usize, Failure> {
    let paths = Paths::new(repo_root)?;
    let cleaned = tart_places(&paths, places::DEFAULT_WAIT)?
        .clean(&paths.guest_name(""), &format!("{VM_PREFIX}prepared-"))?;
    if !cleaned.prepared_kept_for.is_empty() {
        println!(
            "[vm] the prepared guests stay, because another checkout needs them: {}",
            cleaned.prepared_kept_for.join("; ")
        );
    }
    Ok(cleaned.deleted)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_two_places_have_prepared_guests_of_their_own() {
        let shared = prepared_name(Place::Shared);
        let fresh = prepared_name(Place::Fresh);
        assert_ne!(shared, fresh);
        assert!(shared.starts_with(VM_PREFIX) && fresh.starts_with(VM_PREFIX));
    }

    fn stand_in(guest: GuestKind) -> Scenario {
        Scenario {
            id: "V0",
            name: "stand-in",
            proves: "nothing",
            guest,
            run: |_| Ok(()),
        }
    }

    #[test]
    fn a_scenario_of_an_update_with_no_older_installer_is_a_skip_unless_named() {
        let temp = tempfile::TempDir::new().expect("temp dir");
        let update = stand_in(GuestKind::Update);
        let none = OlderBuilds::of(None, "0.0.0-next", temp.path());
        assert!(none.reason.contains("--setup --installers"), "{none:?}");
        assert!(none.jobs(update).is_none());
        assert!(none.jobs(stand_in(GuestKind::Published)).is_none());
        assert!(none.jobs(stand_in(GuestKind::Fresh)).is_some());
        let given = OlderBuilds::of(Some(Path::new("older.pkg")), "0.0.0-next", temp.path());
        assert!(given.jobs(update).is_some());

        let results = Path::new("results");
        let in_the_suite = cannot_run(update, &none.reason, false, results);
        assert_eq!(in_the_suite.verdict, Verdict::Skip);
        assert!(!in_the_suite.verdict.is_red());
        assert_eq!(in_the_suite.reasons, [none.reason.as_str()]);
        let named = cannot_run(update, &none.reason, true, results);
        assert_eq!(named.verdict, Verdict::Fail);
        assert_eq!(named.reasons, in_the_suite.reasons);
    }

    #[test]
    fn one_machine_runs_the_scenarios_of_a_shared_guest_with_no_sign_in() {
        for guest in [
            GuestKind::Fresh,
            GuestKind::Update,
            GuestKind::Published,
            GuestKind::Recorded,
        ] {
            assert!(not_here(&stand_in(guest)).is_some(), "{guest:?}");
        }
        for start in [Start::Profile, Start::Unconfigured] {
            let mut shared = stand_in(GuestKind::Shared(start));
            assert_eq!(not_here(&shared), None);
            shared.name = scenarios::GUEST_IMAGE_ONLY[0];
            assert!(not_here(&shared).is_some());
        }
    }

    #[test]
    fn a_scenario_from_the_published_versions_runs_one_time_from_each() {
        let version = |version: &str| Published {
            version: version.to_string(),
            sha256: String::new(),
        };
        let older = |build: &str| OlderBuilds {
            previous: Some(PathBuf::from("the last one")),
            published: vec![version("1.0.0"), version("1.1.0")],
            version: build.to_string(),
            reason: String::new(),
        };
        let slugs = |build: &str, guest| -> Vec<String> {
            let jobs = older(build).jobs(stand_in(guest)).expect("jobs");
            jobs.iter().map(Job::slug).collect()
        };
        let from_each = ["V0-stand-in-from-1.0.0", "V0-stand-in-from-1.1.0"];
        for guest in [GuestKind::Published, GuestKind::DrivePublished] {
            assert_eq!(slugs("1.2.0", guest), from_each);
            // A daemon of the same version is not replaced.
            assert_eq!(slugs("1.1.0", guest), from_each[..1]);
        }
        // Right after a release the build still has its version, and that is
        // when the release gets recorded.
        assert_eq!(slugs("1.1.0", GuestKind::Recorded), from_each);
        assert_eq!(older("1.1.0").not_tested().expect("one").version, "1.1.0");
        assert!(older("1.2.0").not_tested().is_none());
        for guest in [GuestKind::Update, GuestKind::Fresh, GuestKind::Drive] {
            assert_eq!(slugs("1.2.0", guest), ["V0-stand-in"]);
        }
    }

    #[test]
    fn a_scenario_against_google_drive_runs_with_its_option_only() {
        let is_drive = |scenario: &Scenario| scenario.guest.needs_drive();
        let suite = select(&[], false).expect("a selection");
        assert!(!suite.is_empty() && !suite.iter().any(is_drive));
        let drive = select(&[], true).expect("a selection");
        assert!(!drive.is_empty() && drive.iter().all(is_drive));
        assert_eq!(suite.len() + drive.len(), scenarios::all().len());

        let (one, other) = (drive[0].name.to_string(), suite[0].id.to_string());
        let named = select(std::slice::from_ref(&one), true).expect("a selection");
        assert_eq!(named.len(), 1);
        let failure = select(&[one], false).expect_err("no account in this run");
        assert!(failure.message.contains("add --drive"), "{failure}");
        let failure = select(&[other], true).expect_err("not against Google Drive");
        assert!(failure.message.contains("no --drive"), "{failure}");
        assert!(select(&["V0".to_string()], false).is_err());
    }

    fn of_the_installed_app() -> Vec<Job> {
        select(&[], false)
            .expect("a selection")
            .into_iter()
            .filter(|scenario| matches!(scenario.guest, GuestKind::Shared(_)))
            .map(Job::of)
            .collect()
    }

    fn ids(jobs: &[Job]) -> Vec<&str> {
        jobs.iter().map(|job| job.id).collect()
    }

    /// The result of a scenario that passed.
    fn passes(scenario: &Job) -> ScenarioResult {
        ScenarioResult {
            id: scenario.id.to_string(),
            name: scenario.name(),
            proves: String::new(),
            verdict: Verdict::Pass,
            reasons: Vec::new(),
            seconds: 0.0,
            load_at_start: None,
            load_at_end: None,
            guest: None,
            started_at: None,
            evidence: String::new(),
            notes: Vec::new(),
        }
    }

    #[test]
    fn two_shared_guests_run_each_scenario_one_time() {
        let shared = of_the_installed_app();
        let left = Left::new(&shared);
        // Neither guest takes everything before the other one starts. The
        // wait has an end, so a guest with no scenario is a red test.
        let running = Mutex::new(0);
        let changed = std::sync::Condvar::new();
        let guest = || {
            let mut is_first = true;
            let of = left.each(
                |scenario| {
                    if std::mem::take(&mut is_first) {
                        let mut count = running.lock().expect("the count");
                        *count += 1;
                        changed.notify_all();
                        let (_count, waited) = changed
                            .wait_timeout_while(count, Duration::from_secs(20), |it| *it < 2)
                            .expect("the count");
                        assert!(!waited.timed_out(), "the other guest got no scenario");
                    }
                    passes(scenario)
                },
                |_| true,
            );
            of.results
        };
        let (one, two) = thread::scope(|scope| {
            let one = scope.spawn(guest);
            (guest(), one.join().expect("the guest ends"))
        });
        let mut ran: Vec<&str> = one.iter().chain(&two).map(|it| it.id.as_str()).collect();
        let mut asked = ids(&shared);
        ran.sort_unstable();
        asked.sort_unstable();
        assert_eq!(ran, asked);
        assert_eq!(left.count(), 0);
    }

    /// A guest that is gone fails each scenario at once. The other guest gets
    /// what is left, and a red scenario of a guest that lives ends nothing.
    #[test]
    fn a_guest_that_died_takes_no_more_scenarios() {
        let shared = &of_the_installed_app()[..4];
        let left = Left::new(shared);
        let is_red = |id: &'static str| {
            move |scenario: &Job| match scenario.id == id {
                true => failed(scenario, "red".to_string(), Path::new("")),
                false => passes(scenario),
            }
        };
        let died = left.each(is_red(shared[1].id), |_| false);
        assert_eq!(died.ended_after, Some(shared[1].id));
        assert_eq!(died.results.len(), 2);

        let other = left.each(is_red(shared[2].id), |_| true);
        assert_eq!(other.ended_after, None);
        let ran: Vec<&str> = other.results.iter().map(|it| it.id.as_str()).collect();
        assert_eq!(ran, [shared[2].id, shared[3].id]);
    }

    #[test]
    fn a_panic_is_the_failure_of_its_scenario() {
        let text = |of: Result<(), Failure>| of.expect_err("a failure").message;
        let index = 7;
        assert!(text(or_panicked(|| panic!("at {index}"))).ends_with("panicked: at 7"));
        assert!(text(or_panicked(|| panic!("a word"))).ends_with("panicked: a word"));
        assert_eq!(text(or_panicked(|| Err(Failure::new("plain")))), "plain");
    }

    /// The end of a run: a scenario that no guest ran is red, with the reason,
    /// and a guest that went wrong is a warning when nothing is missing.
    #[test]
    fn a_run_with_no_guest_is_red_for_each_scenario() {
        let shared = &of_the_installed_app()[..3];
        let faults = vec!["no guest".to_string(), "none either".to_string()];
        let (results, warnings) = end_of(shared, Vec::new(), faults.clone(), Path::new(""));
        assert!(warnings.is_empty());
        let named: Vec<&str> = results.iter().map(|it| it.id.as_str()).collect();
        assert_eq!(named, ids(shared));
        for result in &results {
            assert!(result.verdict.is_red());
            assert_eq!(result.reasons, ["no guest; none either"]);
        }

        let all = shared.iter().map(passes).collect();
        let (results, warnings) = end_of(shared, all, faults.clone(), Path::new(""));
        assert_eq!((results.len(), warnings), (3, faults));
        assert!(!results.iter().any(|it| it.verdict.is_red()));
    }

    #[test]
    fn a_scenario_with_no_result_is_named() {
        let shared = &of_the_installed_app()[..3];
        let results = [passes(&shared[0]), passes(&shared[2])];
        assert_eq!(ids(&without_result(shared, &results)), [shared[1].id]);
        assert_eq!(ids(&without_result(shared, &[])), ids(shared));

        // One scenario from two published versions, and one of them ran.
        let from = |version: &str| Job {
            scenario: stand_in(GuestKind::DrivePublished),
            from: Some(Published {
                version: version.to_string(),
                sha256: String::new(),
            }),
        };
        let both = [from("1.0.0"), from("1.1.0")];
        let missing = without_result(&both, &[passes(&both[0])]);
        assert_eq!(missing.len(), 1);
        assert_eq!(missing[0].name(), both[1].name());
    }

    #[test]
    fn a_second_shared_guest_starts_in_the_place_of_the_fresh_ones() {
        let name = |suffix| format!("{VM_PREFIX}00000001-run-1-1-{suffix}");
        assert_eq!(Place::of(&name(FIRST_SHARED)), Some(Place::Shared));
        assert_eq!(Place::of(&name(SECOND_SHARED)), Some(Place::Fresh));
    }

    #[test]
    fn a_run_asks_for_the_second_place_when_it_has_work_for_it() {
        let shared = of_the_installed_app();
        let few = &shared[..LEAST_FOR_A_SECOND_GUEST];
        assert!(asks_for_the_second_place(&shared, &[], false));
        assert!(!asks_for_the_second_place(few, &[], false));
        assert!(asks_for_the_second_place(&[], few, false));
        assert!(!asks_for_the_second_place(&shared, &[], true));
    }

    #[test]
    fn the_line_of_a_failure_names_the_load_of_the_host() {
        let mut result = ScenarioResult {
            id: "V02".to_string(),
            name: "first-start".to_string(),
            proves: String::new(),
            verdict: Verdict::Pass,
            reasons: Vec::new(),
            seconds: 41.6,
            load_at_start: None,
            load_at_end: Some(Load {
                one_minute: 61.2,
                cores: 12,
            }),
            guest: None,
            started_at: None,
            evidence: String::new(),
            notes: Vec::new(),
        };
        assert_eq!(result.line(), "PASS V02 first-start (42s)");
        result.verdict = Verdict::Fail;
        result.reasons = vec!["timed out".to_string()];
        assert_eq!(
            result.line(),
            "FAIL V02 first-start (42s): timed out (host load 61 on 12 cores)"
        );
    }

    #[test]
    fn a_checkout_tag_is_stable_and_differs_between_checkouts() {
        let here = Path::new(env!("CARGO_MANIFEST_DIR"));
        let tag = checkout_tag(here).expect("the crate directory resolves");
        assert_eq!(tag.len(), 8);
        assert_eq!(tag, checkout_tag(here).expect("resolves again"));
        assert_ne!(
            tag,
            checkout_tag(&here.join("src")).expect("the source directory resolves")
        );
    }
}

/// The work with Tart and the lock, on a Mac that is not there.
#[cfg(all(test, unix))]
mod tests_on_a_stand_in {
    use std::collections::BTreeMap;
    use std::sync::Arc;

    use super::*;
    use crate::stand_in::{self, Call, Mac};

    /// Every process runs.
    struct AllRun;

    impl Processes for AllRun {
        fn born(&self, pids: &[u32]) -> Option<BTreeMap<u32, String>> {
            Some(pids.iter().map(|pid| (*pid, format!("{pid}"))).collect())
        }
    }

    /// A Mac with the image, and a directory for the checkouts and the
    /// lock.
    struct Desk {
        mac: Mac,
        directory: tempfile::TempDir,
    }

    impl Desk {
        fn new() -> Self {
            let directory = tempfile::tempdir().expect("a temporary directory");
            let mac = Mac::new(&Files::in_directory(directory.path()).lock);
            stand_in::add_image(&mac);
            Self { mac, directory }
        }

        fn with_prepared_guests() -> Self {
            let desk = Self::new();
            for place in Place::ALL {
                desk.mac.add(&prepared_name(place), "local", "suspended");
            }
            desk
        }

        /// A process that does not wait behind a guest that no run
        /// owns.
        fn places(&self, pid: u32) -> Places<Tart, AllRun> {
            Places::new(
                Tart::on(Arc::new(self.mac.clone())),
                AllRun,
                Files::in_directory(self.directory.path()),
                &self.directory.path().join(pid.to_string()),
                pid,
                Duration::ZERO,
            )
            .expect("the process is listed")
        }

        /// The checkout of the process `pid`.
        fn paths(&self, pid: u32) -> Paths {
            let root = self.directory.path().join(pid.to_string());
            let vm_root = root.join(".vapor/vm");
            Paths {
                repo_root: root,
                checkout: format!("{pid:08}"),
                stage: vm_root.join("stage"),
                vm_root,
            }
        }

        fn results(&self) -> &Path {
            self.directory.path()
        }
    }

    fn seconds(count: u64) -> Duration {
        Duration::from_secs(count)
    }

    const GUEST: &str = "vapor-vm-00000001-run-1-1-shared";

    #[test]
    fn a_secret_reaches_a_guest_on_the_input_of_a_command_and_in_no_argument() {
        const SECRET: &str = "fixture-refresh-token";
        let desk = Desk::with_prepared_guests();
        let places = desk.places(1);
        let claim = places.ask(Place::Shared).expect("asks");
        let guest = start_guest(
            &claim,
            GUEST,
            &desk.paths(1),
            desk.results(),
            Session::RunWithInternet,
        )
        .expect("the guest starts");
        guest.sh_with_input("cat", SECRET).expect("the script ends");

        let run = &desk.mac.calls("run")[0].arguments;
        assert!(!run.iter().any(|argument| argument == "--net-host"));
        assert!(run.iter().any(|argument| argument == "--no-graphics"));
        let calls = desk.mac.calls("exec");
        let with_input: Vec<_> = calls.iter().filter(|call| !call.input.is_empty()).collect();
        let [call] = &with_input[..] else {
            panic!("one call has an input, not {}", with_input.len());
        };
        assert_eq!(call.input, SECRET);
        assert_eq!(call.arguments[..3], ["exec", "-i", GUEST]);
        assert!(
            !calls
                .iter()
                .any(|call| call.arguments.concat().contains(SECRET))
        );
    }

    #[test]
    fn a_start_keeps_the_lock_for_its_moment_and_not_until_the_guest_is_up() {
        let desk = Desk::with_prepared_guests();
        let places = desk.places(1);
        let claim = places.ask(Place::Shared).expect("asks");
        let paths = desk.paths(1);
        let guest = start_guest(&claim, GUEST, &paths, desk.results(), Session::Run)
            .expect("the guest starts");

        let mac = &desk.mac;
        assert!(mac.calls("clone").iter().all(|call| call.locked));
        assert!(mac.calls("run").iter().all(|call| call.locked));
        // Tart says when the guest is restored, so each command in it
        // comes after the moment.
        let commands = mac.calls("exec");
        assert!(!commands.is_empty());
        assert!(commands.iter().all(|call| !call.locked), "{commands:?}");
        places.locked(|| guest.destroy()).expect("the guest goes");
        assert!(!mac.is_locked());
    }

    #[test]
    fn a_guest_that_never_answers_keeps_the_lock_for_its_moment_only() {
        // A guest that is restored and then hangs, and one that boots
        // and hangs, so that nothing says that its moment is over.
        for restores in [true, false] {
            let desk = Desk::with_prepared_guests();
            let places = desk.places(1);
            let claim = places.ask(Place::Shared).expect("asks");
            let paths = desk.paths(1);
            desk.mac.starts(&[stand_in::Start::NeverAnswers]);
            let source = if restores {
                prepared_name(Place::Shared)
            } else {
                tart::image()
            };
            let failure = start_clone(&claim, &source, GUEST, || {
                Guest::start(
                    places.store(),
                    GUEST,
                    &paths.stage,
                    desk.results(),
                    Session::Run,
                )
            })
            .err()
            .expect("the guest does not come up");
            assert!(
                failure.message.contains("timed out after 180s"),
                "{failure}"
            );
            assert!(desk.mac.passed() > seconds(180));
            let hold = desk.mac.longest_hold();
            let most = seconds(if restores { 20 } else { 65 });
            assert!(hold < most, "the lock was taken for {hold:?}");
            assert!(!desk.mac.is_locked());
            // Nothing of the guest stays.
            assert!(!desk.mac.vms().iter().any(|(name, _)| name == GUEST));
        }
    }

    #[test]
    fn a_call_that_hangs_ends_and_leaves_the_lock_free() {
        for call in ["clone", "exec", "stop", "delete"] {
            let desk = Desk::with_prepared_guests();
            let places = desk.places(1);
            let claim = places.ask(Place::Shared).expect("asks");
            let paths = desk.paths(1);
            desk.mac.hang(Some(call));
            let outcome = start_guest(&claim, GUEST, &paths, desk.results(), Session::Run)
                .and_then(|guest| places.locked(|| guest.destroy()));
            assert!(!desk.mac.is_locked(), "`tart {call}` left the lock taken");
            if call != "stop" {
                let failure = outcome.expect_err("the call hangs").message;
                assert!(
                    failure.contains(call) || call == "exec",
                    "`tart {call}`: {failure}"
                );
            }
            let hold = desk.mac.longest_hold();
            assert!(
                hold <= seconds(125),
                "`tart {call}` held the lock for {hold:?}"
            );

            // Tart works again, and so does the next process.
            desk.mac.hang(None);
            let next = desk.places(2);
            let claim = next.ask(Place::Fresh).expect("asks");
            let name = "vapor-vm-00000002-run-1-2-v01";
            start_guest(&claim, name, &desk.paths(2), desk.results(), Session::Run)
                .expect("the next process starts its guest")
                .detach();
        }
    }

    #[test]
    fn prepared_guests_are_made_in_their_places_and_not_under_one_lock() {
        let desk = Desk::new();
        let places = desk.places(1);
        let paths = desk.paths(1);
        for place in Place::ALL {
            ensure_prepared(&places.ask(place).expect("asks"), &paths).expect("it is made");
        }
        let prepared = Place::ALL.map(|place| (prepared_name(place), "suspended".to_string()));
        assert_eq!(desk.mac.vms(), prepared);

        // The lock is taken for the start and for the save, and free
        // while the guest is made ready.
        let hold = desk.mac.longest_hold();
        assert!(hold < seconds(30), "the lock was taken for {hold:?}");
        let steps: Vec<_> = desk
            .mac
            .calls("exec")
            .into_iter()
            .filter(|call| {
                call.arguments
                    .iter()
                    .any(|argument| argument.contains("permissions"))
            })
            .collect();
        assert_eq!(steps.len(), 2, "one for each guest");
        assert!(steps.iter().all(|call| !call.locked));

        // The second time there is nothing to make.
        let runs = desk.mac.calls("run").len();
        ensure_prepared(&places.ask(Place::Shared).expect("asks"), &paths).expect("it is there");
        assert_eq!(desk.mac.calls("run").len(), runs);
    }

    #[test]
    fn no_prepared_guest_is_made_next_to_two_guests_that_run() {
        // The guests of two other checkouts, or of someone else.
        for others in [
            [
                "vapor-vm-0000000b-manual-1-2",
                "vapor-vm-0000000c-manual2-1-3",
            ],
            ["my-own-vm", "my-second-vm"],
        ] {
            let desk = Desk::new();
            for other in others {
                desk.mac.add(other, "local", "running");
            }
            let places = desk.places(1);
            let claim = places.ask(Place::Shared).expect("asks");
            let failure = ensure_prepared(&claim, &desk.paths(1)).expect_err("no place");
            assert!(places::is_no_place(&failure), "{failure}");
            assert!(desk.mac.calls("run").is_empty(), "a third guest started");
        }
    }

    #[test]
    fn a_guest_that_was_not_saved_is_never_the_prepared_one() {
        let desk = Desk::new();
        let (places, paths) = (desk.places(1), desk.paths(1));
        let claim = places.ask(Place::Fresh).expect("asks");
        desk.mac.fill_disk();
        let failure = ensure_prepared(&claim, &paths).expect_err("the save fails");
        assert!(
            failure.message.contains("could not save") && failure.message.contains("disk is full"),
            "{failure}"
        );
        assert!(desk.mac.calls("rename").is_empty());
        assert_eq!(desk.mac.vms(), [], "half a guest stays in the store");
        assert!(desk.mac.calls("delete").iter().all(|call| call.locked));
    }

    #[test]
    fn a_guest_with_an_open_screen_capture_question_is_never_the_prepared_one() {
        let desk = Desk::new();
        let (places, paths) = (desk.places(1), desk.paths(1));
        // macOS is slow to ask, as in a guest that just booted on a
        // loaded host: the harness waits for the question.
        desk.mac.ask_after(seconds(60));
        ensure_prepared(&places.ask(Place::Fresh).expect("asks"), &paths).expect("it is made");
        let made = vec![(prepared_name(Place::Fresh), "suspended".to_string())];
        assert_eq!(desk.mac.vms(), made);

        // It never asks: the guest is not kept.
        desk.mac.ask_after(Duration::MAX);
        let claim = places.ask(Place::Shared).expect("asks");
        let failure = ensure_prepared(&claim, &paths).expect_err("nobody answered");
        assert!(
            failure.message.contains("the screen capture question"),
            "{failure}"
        );
        assert_eq!(desk.mac.vms(), made, "half a guest stays in the store");
        assert!(!desk.mac.is_locked());
    }

    /// Where the first command with `part` in it is among the calls that
    /// run a command in a guest.
    fn position(mac: &Mac, part: &str) -> Option<usize> {
        mac.calls("exec").iter().position(|call| {
            call.arguments
                .iter()
                .any(|argument| argument.contains(part))
        })
    }

    #[test]
    fn a_prepared_guest_got_a_larger_disk_and_a_new_boot_before_its_save() {
        let desk = Desk::new();
        let (places, paths) = (desk.places(1), desk.paths(1));
        // The check of the volume fails two times, and the third try is
        // the last one.
        desk.mac.refuse_to_grow(&["Error: one", "Error: two"]);
        ensure_prepared(&places.ask(Place::Fresh).expect("asks"), &paths).expect("it is made");

        let mac = &desk.mac;
        let set = &mac.calls("set")[0].arguments;
        assert!(set.windows(2).any(|pair| pair == ["--disk-size", "60"]));
        let grown = position(mac, "resizeContainer").expect("the disk grows");
        let booted = position(mac, "shutdown -r").expect("the guest boots again");
        let looked = position(mac, "APFSContainerFree").expect("the free space is read");
        let asked = position(mac, "allow-screen-capture").expect("the question is answered");
        assert!(grown < booted && booted < looked && looked < asked);
        assert_eq!(
            mac.vms(),
            [(prepared_name(Place::Fresh), "suspended".to_string())]
        );
        assert!(!mac.is_locked());
    }

    #[test]
    fn a_guest_whose_disk_did_not_grow_is_never_the_prepared_one() {
        let desk = Desk::new();
        let (places, paths) = (desk.places(1), desk.paths(1));
        desk.mac
            .refuse_to_grow(&["Error: one", "Error: two", "Error: three"]);
        let claim = places.ask(Place::Fresh).expect("asks");
        let failure = ensure_prepared(&claim, &paths).expect_err("the disk stays small");
        assert!(
            failure.message.contains("did not grow in 3 tries")
                && failure.message.contains("Error: three"),
            "{failure}"
        );
        assert!(desk.mac.calls("suspend").is_empty());
        assert_eq!(desk.mac.vms(), [], "half a guest stays in the store");
        assert!(!desk.mac.is_locked());

        // It grew, and too little of it is free.
        desk.mac.leave_free(14_000_000_000);
        let claim = places.ask(Place::Shared).expect("asks");
        let failure = ensure_prepared(&claim, &paths).expect_err("the disk is too full");
        assert!(
            failure.message.contains("has 14000000000 bytes free"),
            "{failure}"
        );
        assert!(desk.mac.calls("suspend").is_empty());
        assert_eq!(desk.mac.vms(), [], "half a guest stays in the store");
        assert!(!desk.mac.is_locked());
    }

    /// The result of a scenario that does nothing, in a run with
    /// `--video` or with no video.
    fn run_nothing(desk: &Desk, video: bool) -> ScenarioResult {
        run_one(desk, video, |_| Ok(()))
    }

    fn run_one(
        desk: &Desk,
        video: bool,
        run: fn(&mut Ctx) -> Result<(), Failure>,
    ) -> ScenarioResult {
        let scenario = Scenario {
            id: "V00",
            name: "nothing",
            proves: "nothing",
            guest: GuestKind::Fresh,
            run,
        };
        let repo_root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let copy = Copy::load(&repo_root).expect("the catalog loads");
        let build = Build::load(&repo_root).expect("the version reads");
        let places = desk.places(1);
        let claim = places.ask(Place::Fresh).expect("asks");
        let mut guest = start_guest(&claim, GUEST, &desk.paths(1), desk.results(), Session::Run)
            .expect("the guest starts");
        let job = Job::of(scenario);
        run_scenario(&job, &mut guest, &copy, &build, video, None, 0)
    }

    /// The run goes on with its report, and the guest takes no other scenario.
    #[test]
    fn a_scenario_that_panics_is_red_and_says_so() {
        let desk = Desk::with_prepared_guests();
        let result = run_one(&desk, false, |_| panic!("in a scenario"));
        assert_eq!(result.verdict, Verdict::Fail);
        assert_eq!(result.reasons, ["the harness panicked: in a scenario"]);
        assert!(spoiled_its_guest(&result));
        assert!(result.guest.is_some(), "its evidence was not collected");
        let result = run_one(&desk, false, |_| Err(Failure::new("plain")));
        assert!(!spoiled_its_guest(&result));
        assert_eq!(result.reasons, ["plain"]);
    }

    /// Its trace is taken in place of a picture, and the guest takes no other
    /// scenario.
    #[test]
    fn a_red_scenario_in_a_guest_whose_screen_stands_still_leaves_a_trace() {
        let traces = |desk: &Desk| -> usize {
            let calls = desk.mac.calls("exec");
            let folder = format!("/{SCREEN_TRACE}/");
            let is_one = |call: &&Call| call.arguments.concat().contains(&folder);
            calls.iter().filter(is_one).count()
        };
        let desk = Desk::with_prepared_guests();
        desk.mac.hang_at("screencapture -x");
        let result = run_one(&desk, false, |_| Err(Failure::new("plain")));
        let [first, second] = &result.reasons[..] else {
            panic!("two reasons, not {:?}", result.reasons);
        };
        assert!(first.starts_with(STANDS_STILL), "{first}");
        assert_eq!(second, "plain");
        assert!(spoiled_its_guest(&result));
        assert_eq!(traces(&desk), 3);

        // A green scenario costs no look at the screen.
        assert_eq!(run_nothing(&desk, false).verdict, Verdict::Pass);
    }

    #[test]
    fn a_panic_after_the_scenario_is_its_failure_too() {
        let desk = Desk::with_prepared_guests();
        desk.mac.panic_at("pkill -INT -x screencapture");
        let result = run_nothing(&desk, true);
        assert_eq!(result.verdict, Verdict::Fail);
        assert_eq!(result.reasons, ["the harness panicked: at a call"]);
    }

    #[test]
    fn a_scenario_whose_recording_ended_early_fails_and_names_the_recorder() {
        let desk = Desk::with_prepared_guests();
        desk.mac.end_recordings();
        let result = run_nothing(&desk, true);
        assert_eq!(result.verdict, Verdict::Fail);
        let [reason] = &result.reasons[..] else {
            panic!("one reason, not {:?}", result.reasons);
        };
        for part in [
            "the screen recorder of macOS ended before the scenario did",
            "scenario.mov",
            "08:47:51",
            "exit status 0",
        ] {
            assert!(reason.contains(part), "`{part}` is not in: {reason}");
        }
    }

    #[test]
    fn a_scenario_whose_recorder_failed_at_its_stop_fails_too() {
        let desk = Desk::with_prepared_guests();
        desk.mac.fail_recordings(1);
        let result = run_nothing(&desk, true);
        assert_eq!(result.verdict, Verdict::Fail);
        assert!(
            result.reasons[0].contains("failed at its stop")
                && result.reasons[0].contains("exit status 1"),
            "{:?}",
            result.reasons
        );
    }

    #[test]
    fn a_recording_that_lasts_until_its_stop_leaves_the_verdict_alone() {
        for video in [true, false] {
            let desk = Desk::with_prepared_guests();
            let result = run_nothing(&desk, video);
            assert_eq!(result.verdict, Verdict::Pass, "{:?}", result.reasons);
            assert_eq!(position(&desk.mac, "screencapture -x -v").is_some(), video);
        }
    }

    #[test]
    fn a_run_whose_last_look_fails_still_has_a_result_to_report() {
        let desk = Desk::with_prepared_guests();
        let places = desk.places(1);
        let left = || guest_left(&places, "vapor-vm-00000001-run-1-", desk.results());
        assert!(left().is_none(), "the prepared guests are not of the run");

        desk.mac.add(GUEST, "local", "stopped");
        let result = left().expect("the run left a guest");
        assert_eq!(result.verdict, Verdict::Fail);
        assert!(result.reasons[0].contains(GUEST), "{:?}", result.reasons);

        desk.mac.lose_store();
        let result = left().expect("nothing says that no guest is left");
        assert_eq!(result.verdict, Verdict::Fail);
        assert!(
            result.reasons[0].contains("cannot look at Tart's store"),
            "{:?}",
            result.reasons
        );
        assert!(!desk.mac.is_locked());
    }

    #[test]
    fn no_look_attaches_a_disk_image_and_each_one_has_the_lock() {
        let desk = Desk::new();
        assert!(desk.places(1).store().image_present());
        let (places, paths) = (desk.places(1), desk.paths(1));
        // Someone else's VM, whose system a look asks for.
        desk.mac.add("my-own-vm", "local", "running");
        let claim = places.ask(Place::Shared).expect("asks");
        ensure_prepared(&claim, &paths).expect("it is made");
        let guest = start_guest(&claim, GUEST, &paths, desk.results(), Session::Run)
            .expect("the guest starts");
        let left = guests_of(&places, &paths.guest_name("run-1-")).expect("a look");
        assert_eq!(left, [GUEST]);
        guest.detach();

        // Tart attaches the disk image of each guest that does not run
        // for these two, on the Mac of the contributor.
        for call in ["list", "get"] {
            assert!(desk.mac.calls(call).is_empty(), "`tart {call}` ran");
        }
        let looks = desk.mac.looks();
        assert!(!looks.is_empty() && looks.iter().all(|locked| *locked));
    }

    #[test]
    fn two_guests_that_run_together_have_two_machine_identifiers() {
        let desk = Desk::new();
        // What a harness of before made: both are clones of the image,
        // with its identifier.
        let older = Place::ALL.map(|place| {
            let digest = &tart::IMAGE_DIGEST["sha256:".len()..][..12];
            format!("{VM_PREFIX}prepared-{digest}-{}", place.label())
        });
        let tart = Tart::on(Arc::new(desk.mac.clone()));
        for name in &older {
            tart.clone_vm(&tart::image(), name).expect("a clone");
            desk.mac.save(name);
        }

        let (first, second) = (desk.places(1), desk.places(2));
        let shared = first.ask(Place::Shared).expect("asks");
        let fresh = second.ask(Place::Fresh).expect("asks");
        let start = |claim: &Claim<'_, Tart, AllRun>, name: &str, pid: u32| {
            let paths = desk.paths(pid);
            ensure_prepared(claim, &paths).expect("it is made");
            start_guest(claim, name, &paths, desk.results(), Session::Run)
                .expect("the guest starts")
        };
        // The second prepared guest is made next to a guest that runs.
        let one = start(&shared, GUEST, 1);
        let two = start(&fresh, "vapor-vm-00000002-run-1-2-v01", 2);
        assert_eq!(desk.mac.most_running(), 2);
        assert!(!desk.mac.had_twins(), "two guests with one identifier ran");
        // A checkout with an older harness keeps its prepared guests.
        for name in &older {
            assert!(desk.mac.vms().iter().any(|(vm, _)| vm == name), "{name}");
        }
        one.detach();
        two.detach();
    }

    #[test]
    fn a_guest_that_comes_up_with_no_lock_still_has_its_place() {
        let desk = Desk::with_prepared_guests();
        let (first, second, third) = (desk.places(1), desk.places(2), desk.places(3));
        let guest = |places: &Places<Tart, AllRun>, claim: &Claim<'_, Tart, AllRun>, name: &str| {
            claim.start(&prepared_name(claim.place()), name, || {
                Guest::start(
                    places.store(),
                    name,
                    &desk.paths(1).stage,
                    desk.results(),
                    Session::Run,
                )
            })
        };
        let shared = first.ask(Place::Shared).expect("asks");
        let one = guest(&first, &shared, GUEST).expect("the first guest starts");
        assert!(!desk.mac.is_locked());
        // The first guest does not answer yet, and the second one
        // starts next to it.
        let fresh = second.ask(Place::Fresh).expect("asks");
        let two = guest(&second, &fresh, "vapor-vm-00000002-run-1-2-v01")
            .expect("the second guest starts");

        // No place is left for a third one. A wait behind a run has no
        // limit, so this only looks.
        for place in Place::ALL {
            let claim = third.ask(place).expect("asks");
            assert!(!claim.is_free().expect("a look"), "{place:?}");
        }
        assert_eq!(desk.mac.most_running(), 2);
        one.detach();
        two.detach();
    }

    #[test]
    fn only_a_start_whose_disk_was_in_use_gets_one_more_try() {
        use stand_in::Start::{DiskInUse, InternalError, Works};
        for (starts, log, runs, second_tries, failure) in [
            ([DiskInUse, Works], true, 2, 1, None),
            (
                [DiskInUse, DiskInUse],
                true,
                2,
                1,
                Some("another program had the disk image"),
            ),
            // The second failure says its own reason.
            ([DiskInUse, InternalError], true, 2, 1, Some("tart")),
            // The same text from Tart, and nothing in the log.
            ([InternalError, Works], true, 1, 0, Some("tart")),
            // No second try on a guess.
            (
                [DiskInUse, Works],
                false,
                1,
                0,
                Some("the log of macOS cannot be read"),
            ),
        ] {
            let desk = Desk::with_prepared_guests();
            if !log {
                desk.mac.hide_log();
            }
            let places = desk.places(1);
            let claim = places.ask(Place::Shared).expect("asks");
            desk.mac.starts(&starts);
            let outcome = start_guest(&claim, GUEST, &desk.paths(1), desk.results(), Session::Run);
            assert_eq!(desk.mac.calls("run").len(), runs, "{starts:?}");
            let noted = format!("{GUEST}: {}", stand_in::REFUSED_LINE);
            assert_eq!(
                places.store().second_tries(),
                vec![noted; second_tries],
                "{starts:?}"
            );
            match outcome {
                Ok(guest) => {
                    assert!(failure.is_none(), "{starts:?}");
                    guest.detach();
                }
                Err(says) => {
                    let start = failure.expect("the guest comes up");
                    assert!(says.message.starts_with(start), "{says}");
                    assert!(
                        says.message.contains("Internal Virtualization error"),
                        "{says}"
                    );
                    assert!(!desk.mac.vms().iter().any(|(name, _)| name == GUEST));
                }
            }
        }
    }

    #[test]
    fn a_start_over_the_limit_of_apple_is_not_tried_again() {
        let desk = Desk::with_prepared_guests();
        let places = desk.places(1);
        let claim = places.ask(Place::Shared).expect("asks");
        desk.mac.starts(&[stand_in::Start::OverLimit]);
        let failure = start_guest(&claim, GUEST, &desk.paths(1), desk.results(), Session::Run)
            .err()
            .expect("the Mac has no room");
        assert!(
            failure
                .message
                .starts_with("this Mac already runs 2 macOS guests"),
            "{failure}"
        );
        assert_eq!(desk.mac.calls("run").len(), 1);
        assert!(!desk.mac.vms().iter().any(|(name, _)| name == GUEST));
    }
}
