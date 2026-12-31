//! The scenario model: what a scenario declares, and the context it
//! runs in. A scenario is one behaviour of the installed product,
//! proven on the screen of a guest and through the CLI in that guest.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Output;
use std::time::Duration;

use vapor_e2e::wait::{wait_for, wait_until};
use vapor_e2e::{Failure, ensure};
use vapor_shared::constants::engine::THROTTLE_INPUTS_STATIC;
use vapor_shared::constants::env::VAPOR_THROTTLE_INPUTS;
use vapor_shared::constants::runtime::{
    APP_LOG_FILE_NAME, LOGS_DIRECTORY_NAME, VAPOR_DIRECTORY_NAME,
};
use vapor_shared::constants::service::{DAEMON_LABEL, SUPERVISOR_LABEL};
use vapor_shared::constants::throttle_state;

use crate::account::TestAccount;
use crate::guest::{Guest, guest_results, guest_stage};
use crate::published::Published;
use crate::ui::{self, Node, Ui};

/// The bundle identifier of the Mac app (`AGENTS.md` §2.2).
pub const APP_BUNDLE_ID: &str = "sh.arn.vapor";
/// Where the installer puts the app and the link to its CLI.
pub const APP_PATH: &str = "/Applications/Vapor.app";
pub const CLI_PATH: &str = "/usr/local/bin/vapor";
/// The installer under test, as `apps/macos/scripts/package.sh` names it.
pub const INSTALLER: &str = "Vapor-macos-arm64.pkg";
/// The installer of the older build for the scenarios of
/// [`GuestKind::Update`], as the stage holds it: the one that `--previous`
/// gives, or the one of the last published version.
pub const PREVIOUS_INSTALLER: &str = "Vapor-previous.pkg";
/// The sync roots of a scenario's profile, under the guest's home.
pub const LOCAL_ROOT: &str = "VaporTest/local";
pub const CLOUD_ROOT: &str = "VaporTest/cloud";

/// The app reads the daemon's state at its start, after each action of
/// the user, when the daemon says that something changed, and on a
/// 30-second timer. So a change that the app did not start itself is on
/// the screen in a second or two, and at the latest, when nobody tells it,
/// within one tick plus a margin.
pub const STATUS_TIMEOUT: Duration = Duration::from_secs(50);

/// How long the app takes to show the answer of a daemon that is up,
/// after its start or after an action of the user. It is well inside
/// one tick, so a pass is never the timer's.
pub const READ_TIMEOUT: Duration = Duration::from_secs(15);

/// How long the app, the daemon, or a job gets to start or to stop.
pub const PROCESS_TIMEOUT: Duration = Duration::from_secs(30);

/// Each record of the database names its identifier by the number of a
/// text, and the lowest bit of its disposition says whether it is on. The
/// text can come after the record, so `awk` reads the file two times. A
/// disposition that is no number is no answer, and neither is a file that
/// cannot be read.
const LOGIN_ITEM_SAVED_AS_OFF: &str = r#"
states=$(for file in $(sudo sh -c 'ls /private/var/db/com.apple.backgroundtaskmanagement/*.btm'); do
  sudo plutil -p "$file" > /tmp/login-items.txt || exit 1
  awk '
    NR == FNR { if ($2 == "=>" && $3 == "\"2.APP_BUNDLE_ID\"") texts[$1]; next }
    $2 == "=>" && $3 == "{" { state = "" }
    $1 == "\"disposition\"" { state = $3 }
    $1 == "\"identifier\"" {
      text = $0
      sub(/.*value = /, "", text)
      sub(/}.*/, "", text)
      if (text in texts) print (state !~ /^[0-9]+$/ ? "unknown" : state % 2 ? "on" : "off")
    }' /tmp/login-items.txt /tmp/login-items.txt || exit 1
done) || exit 1
[ "$states" = off ]
"#;

/// A press of the pointer button that is as slow as the one of a person who
/// takes their time.
pub const LONG_PRESS: Duration = Duration::from_millis(900);

/// The state of Vapor that a shared guest is put into before a
/// scenario, so the scenarios that share it do not depend on order.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Start {
    /// Installed and started, with no sync profile, as after the
    /// removal of the last one: the service runs, and the setup window
    /// that the first start opened was cancelled.
    Unconfigured,
    /// Installed and started, with one two-way profile between two
    /// folders of the guest (the filesystem provider).
    Profile,
}

/// Which guest a scenario needs. It follows from what the scenario
/// tests: an install or a first start needs a guest with no trace of
/// Vapor, and a look at a screen does not.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum GuestKind {
    /// A fresh clone with no Vapor on it. The scenario installs.
    Fresh,
    /// A fresh clone, and the installer of an older build next to the
    /// one under test. The scenario installs both. A run with no older
    /// installer cannot run it.
    Update,
    /// The same for each published version ([`crate::published`]): the
    /// scenario runs one time from each, in a fresh clone of its own.
    Published,
    /// The same, also for the published version that this build still has.
    /// The scenario records that version, and never installs this build.
    Recorded,
    /// The guest that scenarios of the installed app share, in turn.
    Shared(Start),
    /// The guest that the scenarios against Google Drive share, in turn.
    /// It is a shared guest with no profile that has a route to the
    /// Internet and a client of Google Drive. Only a run with `--drive`
    /// has it, and that run has no other guest.
    Drive,
    /// The same guest, one time for each published version, which the
    /// scenario installs first.
    DrivePublished,
}

impl GuestKind {
    /// Whether the scenario runs against Google Drive, in a run of its own.
    pub fn needs_drive(self) -> bool {
        matches!(self, Self::Drive | Self::DrivePublished)
    }
}

pub type ScenarioFn = fn(&mut Ctx) -> Result<(), Failure>;

#[derive(Clone, Copy, Debug)]
pub struct Scenario {
    /// Stable id (`V03`) used by `--only` and in reports.
    pub id: &'static str,
    /// Kebab-case name.
    pub name: &'static str,
    /// One line stating what a pass proves.
    pub proves: &'static str,
    pub guest: GuestKind,
    pub run: ScenarioFn,
}

impl Scenario {
    /// The directory name of the scenario's evidence.
    pub fn slug(&self) -> String {
        format!("{}-{}", self.id, self.name)
    }
}

/// The English copy of the app, read from the catalog in the
/// repository, so a scenario compares the screen with what the build
/// shows and not with a sentence written into the scenario.
#[derive(Clone, Debug, Default)]
pub struct Copy {
    /// For a profile with a folder on a disk, as nearly every scenario has.
    strings: BTreeMap<String, String>,
    /// For a profile with Google Drive.
    of_drive: BTreeMap<String, String>,
}

/// The tokens that stand in the catalog where a text names the cloud, and the
/// words of the app for them (`CloudPlace` in `VaporCore`): for a folder on a
/// disk, and for Google Drive.
const CLOUD_TOKENS: [(&str, &str, &str); 4] = [
    ("{cloud}", "the disk", "Google Drive"),
    ("{in cloud}", "on the disk", "in Google Drive"),
    ("{Cloud}", "the Disk", "Google Drive"),
    ("{In Cloud}", "On the Disk", "In Google Drive"),
];

/// Sentences of the catalog as the app puts them into one text: between two of
/// them, and after the last, stands the full stop that the catalog leaves out
/// (`asParagraph` in `VaporCore`).
pub fn as_paragraph(sentences: &[&str], separator: &str) -> String {
    let ended = |sentence: &&str| match sentence.ends_with(['.', '!', '?', '…', ':']) {
        true => (*sentence).to_string(),
        false => format!("{sentence}."),
    };
    match sentences {
        [one] => (*one).to_string(),
        many => many.iter().map(ended).collect::<Vec<_>>().join(separator),
    }
}

fn with_the_words(texts: &BTreeMap<String, String>, is_drive: bool) -> BTreeMap<String, String> {
    let fill = |text: &String| {
        CLOUD_TOKENS
            .iter()
            .fold(text.clone(), |text, (token, disk, drive)| {
                let words = if is_drive { drive } else { disk };
                let mut start = words.chars();
                let upper: String = start
                    .next()
                    .into_iter()
                    .flat_map(char::to_uppercase)
                    .chain(start)
                    .collect();
                match text.strip_prefix(token) {
                    Some(rest) => format!("{upper}{rest}"),
                    None => text,
                }
                .replace(token, words)
            })
    };
    texts
        .iter()
        .map(|(key, text)| (key.clone(), fill(text)))
        .collect()
}

impl Copy {
    pub fn load(repo_root: &Path) -> Result<Self, Failure> {
        let path = repo_root.join("assets").join("locales").join("en.json");
        let text = fs::read_to_string(&path)
            .map_err(|error| Failure::new(format!("cannot read {}: {error}", path.display())))?;
        let texts = serde_json::from_str(&text)?;
        Ok(Self {
            strings: with_the_words(&texts, false),
            of_drive: with_the_words(&texts, true),
        })
    }

    /// The same catalog for a profile with Google Drive.
    pub fn of_drive(&self) -> Self {
        Self {
            strings: self.of_drive.clone(),
            of_drive: self.of_drive.clone(),
        }
    }

    /// The text of `key`. A key the catalog lacks is a failure of the
    /// scenario, not an empty string that matches everything.
    pub fn get(&self, key: &str) -> Result<&str, Failure> {
        self.strings
            .get(key)
            .map(String::as_str)
            .ok_or_else(|| Failure::new(format!("the English catalog has no key `{key}`")))
    }
}

/// The build under test.
#[derive(Clone, Debug, Default)]
pub struct Build {
    /// The product version of the app that the installer holds. `VERSION` in
    /// the root can be another one by the time of a run with `--skip-build`.
    pub version: String,
}

impl Build {
    pub fn load(repo_root: &Path) -> Result<Self, Failure> {
        let bundle = repo_root.join("dist/Vapor.app/Contents/Info.plist");
        if let Some(version) = (fs::read_to_string(bundle).ok()).and_then(|it| version_in(&it)) {
            return Ok(Self { version });
        }
        // Before the first build.
        let path = repo_root.join("VERSION");
        let version = fs::read_to_string(&path)
            .map_err(|error| Failure::new(format!("cannot read {}: {error}", path.display())))?
            .trim()
            .to_string();
        ensure!(!version.is_empty(), "{} is empty", path.display());
        Ok(Self { version })
    }
}

/// The version in the `Info.plist` of an app that `package.sh` made.
fn version_in(plist: &str) -> Option<String> {
    let (_, after) = plist.split_once("<key>VaporVersion</key>")?;
    let (_, value) = after.split_once("<string>")?;
    let (version, _) = value.split_once("</string>")?;
    Some(version.trim().to_string()).filter(|version| !version.is_empty())
}

/// The file with the controls of the screen that a scenario failed at.
pub const CONTROLS: &str = "controls.json";
/// The folder of the evidence for a guest whose screen stood still.
pub const SCREEN_TRACE: &str = "screen";

/// How the line about the end of the screen recorder starts.
pub const RECORDER_ENDED: &str = "it ended at";
/// How that line ends for a recorder that wrote its file.
const RECORDER_SUCCEEDED: &str = "with exit status 0";
/// How long the recorder gets to write its file after its stop.
const RECORDER_STOP_TIMEOUT: Duration = Duration::from_secs(15);

/// The shell command that records the screen to `video` in the
/// background. What the recorder prints, its end, and its exit status go
/// to a file next to the video.
fn record_command(video: &str) -> String {
    let record = format!(
        "screencapture -x -v \"$0\"; status=$?; \
         echo \"{RECORDER_ENDED} $(date +%H:%M:%S) with exit status $status\""
    );
    format!("nohup /bin/sh -c '{record}' '{video}' >'{video}.txt' 2>&1 &")
}

/// What a scenario works with: its guest, its evidence directory, and
/// the steps every scenario shares.
pub struct Ctx<'a> {
    pub guest: &'a mut Guest,
    pub copy: &'a Copy,
    pub build: &'a Build,
    /// The name of the scenario's evidence directory.
    pub slug: String,
    /// The scenario's directory inside the results share, as the guest
    /// and the host name it.
    guest_dir: String,
    host_dir: PathBuf,
    step: u32,
    /// Whether the run asked for a video of the scenario. Most
    /// scenarios show a screen that does not move, where the
    /// screenshots say everything.
    pub record_video: bool,
    /// How many video files the scenario started, and the name of the
    /// one that records now.
    videos: u32,
    recording: Option<String>,
    /// The videos that are not whole, each with what is known of its
    /// end.
    pub lost_videos: Vec<String>,
    /// How long each click on the app holds the button, for the
    /// scenario of the slow click. `None` is the short click of the
    /// driver.
    pub click_hold: Option<Duration>,
    pub notes: Vec<String>,
    /// The test account of a run with `--drive`.
    pub account: Option<&'a TestAccount>,
    /// The published version that the scenario starts from
    /// ([`GuestKind::Published`]).
    pub from: Option<&'a Published>,
    /// For a scenario that draws its steps.
    pub seed: u64,
}

impl<'a> Ctx<'a> {
    pub fn new(
        guest: &'a mut Guest,
        copy: &'a Copy,
        build: &'a Build,
        slug: &str,
    ) -> Result<Self, Failure> {
        let host_dir = guest.results().join(slug);
        fs::create_dir_all(&host_dir)?;
        Ok(Self {
            guest,
            copy,
            build,
            slug: slug.to_string(),
            guest_dir: format!("{}/{slug}", guest_results()),
            host_dir,
            step: 0,
            record_video: false,
            videos: 0,
            recording: None,
            lost_videos: Vec::new(),
            click_hold: None,
            notes: Vec::new(),
            account: None,
            from: None,
            seed: 0,
        })
    }

    /// The scenario's evidence directory on the host.
    pub fn dir(&self) -> &Path {
        &self.host_dir
    }

    pub fn note(&mut self, text: impl Into<String>) {
        self.notes.push(text.into());
    }

    /// The driver, bound to the Vapor app.
    pub fn app(&self) -> Ui<'_> {
        Ui::new(self.guest, APP_BUNDLE_ID).holding(self.click_hold)
    }

    // -- Evidence ---------------------------------------------------

    /// Starts a video of the screen when the run asked for one. The
    /// first file of a scenario is `scenario.mov`; a scenario that
    /// restarts the guest gets one more file for each boot, because a
    /// restart ends the recording.
    pub fn start_video(&mut self) {
        if !self.record_video {
            return;
        }
        self.videos += 1;
        let file = match self.videos {
            1 => "scenario.mov".to_string(),
            part => format!("scenario-{part}.mov"),
        };
        let video = format!("{}/{file}", self.guest_dir);
        let _ = self.guest.sh(&record_command(&video));
        self.recording = Some(file);
    }

    /// Ends the video. An interrupt makes `screencapture` finish the
    /// file. macOS can end a recording by itself, with exit status 0 and
    /// no word about it, so the harness looks at the recorder before it
    /// stops it. The length of the file says nothing: it leaves out the
    /// time at the end in which the screen did not move.
    pub fn stop_video(&mut self) {
        let Some(file) = self.recording.take() else {
            return;
        };
        let log = self.host_dir.join(format!("{file}.txt"));
        let end = || {
            let text = fs::read_to_string(&log).ok()?;
            let line = text.lines().find(|line| line.starts_with(RECORDER_ENDED))?;
            Some(line.to_string())
        };
        if let Some(end) = end() {
            self.lost_videos.push(format!(
                "the screen recorder of macOS ended before the scenario did, so {file} is not whole: {end} ({file}.txt has what it printed)"
            ));
            return;
        }
        let _ = self.guest.sh("pkill -INT -x screencapture");
        match wait_for(RECORDER_STOP_TIMEOUT, "the video to be written", end) {
            Ok(end) if end.ends_with(RECORDER_SUCCEEDED) => {}
            Ok(end) => self.lost_videos.push(format!(
                "the screen recorder of macOS failed at its stop, so {file} may not be whole: {end} ({file}.txt has what it printed)"
            )),
            Err(_) => {
                // It must not record into the next scenario.
                let _ = self.guest.sh("pkill -KILL -x screencapture");
                self.lost_videos.push(format!(
                    "the screen recorder of macOS did not end within {}s after its stop, so {file} may not be whole",
                    RECORDER_STOP_TIMEOUT.as_secs()
                ));
            }
        }
    }

    /// Restarts the guest's operating system, as a user restarts a
    /// Mac. A run that records has one video before the restart and
    /// one after it.
    pub fn restart_guest(&mut self) -> Result<(), Failure> {
        self.stop_video();
        self.guest.reboot()?;
        self.start_video();
        Ok(())
    }

    /// A screenshot of the whole screen, named after the step. The
    /// notifications of macOS are closed first so they do not cover
    /// the app.
    pub fn shot(&mut self, step: &str) -> Result<(), Failure> {
        ui::close_notifications(self.guest);
        self.capture(step, None)
    }

    /// A screenshot of the menu bar around the menu bar item of Vapor
    /// only, for a reader who judges its mark.
    pub fn shot_menu_bar_item(&mut self, step: &str) -> Result<(), Failure> {
        ui::close_notifications(self.guest);
        let [x, y, width, height] = self
            .app()
            .find(MENU_BAR_ITEM, None)?
            .and_then(|node| node.frame)
            .ok_or_else(|| {
                Failure::new("the menu bar item of Vapor has no place on the screen".to_string())
            })?;
        // The bar is as far below the item as above it.
        let region = [
            x - MENU_BAR_SHOT_MARGIN,
            0,
            width + 2 * MENU_BAR_SHOT_MARGIN,
            height + 2 * y,
        ];
        self.capture(step, Some(region))
    }

    /// A screenshot that keeps the notifications of macOS, for the
    /// scenario that asserts them.
    pub fn shot_with_notifications(&mut self, step: &str) -> Result<(), Failure> {
        self.capture(step, None)
    }

    /// `region` is `x, y, width, height` in screen points, and `None`
    /// is the whole screen.
    fn capture(&mut self, step: &str, region: Option<[i64; 4]>) -> Result<(), Failure> {
        self.step += 1;
        let file = format!("{}/{:02}-{step}.png", self.guest_dir, self.step);
        let region = region
            .map(|[x, y, width, height]| format!("-R {x},{y},{width},{height} "))
            .unwrap_or_default();
        // macOS can ask again whether the guest agent may capture the
        // screen; the dialog would be in the picture.
        ui::allow_screen_capture(self.guest);
        self.guest
            .sh_ok(&format!("screencapture -x {region}'{file}'"))
            .map(drop)
    }

    /// Writes every control of the app to [`CONTROLS`], for a
    /// reader of a failure.
    pub fn dump_controls(&self) {
        if let Ok(nodes) = self.app().tree() {
            let lines: Vec<serde_json::Value> = nodes
                .iter()
                .map(|node| {
                    serde_json::json!({
                        "depth": node.depth, "role": node.role, "subrole": node.subrole,
                        "id": node.id, "title": node.title, "desc": node.desc,
                        "value": node.value, "enabled": node.enabled, "frame": node.frame,
                    })
                })
                .collect();
            if let Ok(text) = serde_json::to_string_pretty(&lines) {
                let _ = fs::write(self.host_dir.join(CONTROLS), text);
            }
        }
    }

    /// Writes to [`SCREEN_TRACE`] why the guest draws nothing: its processes with
    /// their state, what each thread waits for, in the kernel too, and what the
    /// kernel and the process that draws the screen wrote last. Each part has a
    /// limit of its own, so one that waits too costs no other.
    pub fn trace_screen(&self) {
        let _ = fs::create_dir_all(self.host_dir.join(SCREEN_TRACE));
        let dir = format!("{}/{SCREEN_TRACE}", self.guest_dir);
        for part in [
            format!("ps -axo pid,ppid,stat,wchan,etime,comm > '{dir}/processes.txt'"),
            format!("sudo spindump -notarget 3 50 -noFile -noBinary > '{dir}/stacks.txt'"),
            format!(
                "log show --last 15m --style compact --predicate \
                 'process == \"WindowServer\" OR process == \"kernel\"' > '{dir}/log.txt'"
            ),
        ] {
            let _ = self.guest.sh(&part);
        }
    }

    /// Copies the daemon's logs and the state of its launchd jobs out
    /// of the guest.
    pub fn collect_logs(&self) {
        let dir = &self.guest_dir;
        let _ = self.guest.sh(&format!(
            "mkdir -p '{dir}/logs' && cp -R ~/.vapor/logs/. '{dir}/logs/' 2>/dev/null; \
             launchctl list | grep -i vapor > '{dir}/launchd.txt' 2>/dev/null; \
             '{CLI_PATH}' status > '{dir}/status.txt' 2>&1; true"
        ));
    }

    // -- The product in the guest -----------------------------------

    /// Installs the build under test with the system installer, as a
    /// user's double click on the package does.
    pub fn install(&self) -> Result<(), Failure> {
        self.install_package(INSTALLER)
    }

    /// Installs the older build of the scenario, the same way.
    pub fn install_previous(&self) -> Result<(), Failure> {
        match self.from {
            Some(published) => self.install_published(published),
            None => self.install_package(PREVIOUS_INSTALLER),
        }
    }

    /// Installs a published version, the same way.
    pub fn install_published(&self, published: &Published) -> Result<(), Failure> {
        self.install_package(&published.staged())
    }

    fn install_package(&self, file: &str) -> Result<(), Failure> {
        self.guest
            .sh_ok(&format!(
                "sudo installer -pkg '{}/{file}' -target /",
                guest_stage()
            ))
            .map(drop)
    }

    /// Starts the installed app the way Finder does, and waits for its
    /// menu bar item.
    pub fn launch_app(&self) -> Result<(), Failure> {
        self.guest.sh_ok(&format!("open '{APP_PATH}'"))?;
        self.wait_menu_bar_item()
    }

    pub fn wait_menu_bar_item(&self) -> Result<(), Failure> {
        self.app()
            .wait(
                MENU_BAR_ITEM,
                None,
                PROCESS_TIMEOUT,
                "the menu bar item of Vapor to appear",
                Node::is_on_screen,
            )
            .map(drop)
    }

    /// Ends the app and starts it again. The daemon keeps running.
    pub fn restart_app(&self) -> Result<(), Failure> {
        self.guest.sh_ok("pkill -x Vapor; true")?;
        wait_until(PROCESS_TIMEOUT, "the app to end", || {
            !self.process_runs("Vapor")
        })?;
        self.launch_app()
    }

    /// Runs the installed `vapor` CLI in the guest.
    pub fn vapor(&self, arguments: &str) -> Result<Output, Failure> {
        self.guest.sh(&format!("'{CLI_PATH}' {arguments}"))
    }

    /// Runs the CLI and fails unless it exits with zero.
    pub fn vapor_ok(&self, arguments: &str) -> Result<String, Failure> {
        self.guest.sh_ok(&format!("'{CLI_PATH}' {arguments}"))
    }

    /// `vapor status --json`, or `None` while the daemon does not answer.
    pub fn status(&self) -> Option<serde_json::Value> {
        let output = self.vapor("status --json").ok()?;
        if !output.status.success() {
            return None;
        }
        serde_json::from_slice(&output.stdout).ok()
    }

    /// The throttle state of the daemon and its reason, or `None`
    /// while the daemon does not answer.
    pub fn throttle(&self) -> Option<(String, String)> {
        let status = self.status()?;
        let field = |name: &str| status["throttle"][name].as_str().map(str::to_string);
        Some((field("state")?, field("reason").unwrap_or_default()))
    }

    /// Starts the daemon again on neutral throttle inputs: no user at
    /// the device, no load, no heat. It then works at the pace of an
    /// idle Mac, whatever the guest does, and it moves bytes at one
    /// fixed rate on every host.
    ///
    /// A guest is not an idle Mac. A click of the driver is input, one
    /// busy core of its four is above the daemon's default CPU
    /// ceiling, and after a resume macOS runs the maintenance work
    /// that was due. Each of these can give the pace of `Throttled`.
    /// `vapor service install` carries the variable that pins the
    /// inputs from its own environment into the service definition,
    /// for a harness. The definition goes with the service at the
    /// reset before the next scenario.
    pub fn restart_daemon_on_neutral_inputs(&self) -> Result<(), Failure> {
        self.guest.sh_ok(&format!(
            "{VAPOR_THROTTLE_INPUTS}={THROTTLE_INPUTS_STATIC} '{CLI_PATH}' service install"
        ))?;
        self.wait_service_running()?;
        ensure!(
            self.guest.succeeds(&format!(
                "launchctl print gui/$(id -u)/{DAEMON_LABEL} | grep -q '{VAPOR_THROTTLE_INPUTS} => {THROTTLE_INPUTS_STATIC}'"
            )),
            "the daemon job does not carry {VAPOR_THROTTLE_INPUTS}={THROTTLE_INPUTS_STATIC}"
        );
        wait_until(
            PROCESS_TIMEOUT,
            "the daemon to report the throttle state `idle` on neutral inputs",
            || {
                self.throttle()
                    .is_some_and(|(state, _)| state == throttle_state::IDLE)
            },
        )
    }

    /// Whether a process with exactly this name runs in the guest.
    pub fn process_runs(&self, name: &str) -> bool {
        self.guest
            .succeeds(&format!("pgrep -x '{name}' >/dev/null"))
    }

    /// Whether launchd has a running job with this label for the user.
    pub fn job_runs(&self, label: &str) -> bool {
        // `launchctl list` prints `<pid> <status> <label>`, with `-`
        // for a job that is loaded but has no process.
        self.guest.succeeds(&format!(
            "launchctl list | awk -v label='{label}' '$3 == label && $1 != \"-\" {{ found = 1 }} END {{ exit !found }}'"
        ))
    }

    /// Whether launchd knows a job with this label at all.
    pub fn job_loaded(&self, label: &str) -> bool {
        self.guest.succeeds(&format!(
            "launchctl list | awk -v label='{label}' '$3 == label {{ found = 1 }} END {{ exit !found }}'"
        ))
    }

    /// Whether macOS has the app on record as a login item that is
    /// switched on. `sfltool` prints the records of the system's
    /// background task manager; the record of an app ends with its
    /// bundle identifier, a few lines after its disposition.
    pub fn login_item_registered(&self) -> bool {
        self.guest.succeeds(&format!(
            "sudo sfltool dumpbtm 2>/dev/null | grep -B6 'Bundle Identifier: {APP_BUNDLE_ID}$' \
             | grep -q 'Disposition: \\[enabled'"
        ))
    }

    /// Whether macOS has written the login item of the app to its
    /// database on disk. macOS does that a few seconds after the app
    /// registers the item, and a restart before it loses the item.
    pub fn login_item_saved(&self) -> bool {
        self.login_item_registered()
            && self.guest.succeeds(&format!(
                "sudo strings -a /private/var/db/com.apple.backgroundtaskmanagement/*.btm \
                 | grep -q '2\\.{}$'",
                APP_BUNDLE_ID.replace('.', "\\.")
            ))
    }

    /// Whether macOS has written to its database on disk that the login
    /// item of the app is off. A restart reads that file. macOS keeps the
    /// record of an item that is off, so no record is no answer.
    pub fn login_item_saved_as_off(&self) -> bool {
        self.guest
            .succeeds(&LOGIN_ITEM_SAVED_AS_OFF.replace("APP_BUNDLE_ID", APP_BUNDLE_ID))
    }

    /// Waits until the daemon and its supervisor both run under launchd.
    pub fn wait_service_running(&self) -> Result<(), Failure> {
        wait_until(
            PROCESS_TIMEOUT,
            "launchd to run the daemon job and the supervisor job",
            || self.job_runs(DAEMON_LABEL) && self.job_runs(SUPERVISOR_LABEL),
        )
    }

    // -- The screen ------------------------------------------------

    fn menu_is_open(&self) -> Result<bool, Failure> {
        Ok(self
            .app()
            .find(MENU_OPEN, None)?
            .is_some_and(|node| node.is_on_screen()))
    }

    /// Opens the window of the menu bar item with a click of the pointer
    /// that holds the button for a long press, and proves that the window
    /// opens with the press and stays after the release.
    /// [`Ctx::open_menu`] leaves the pointer out.
    pub fn click_menu_open(&self) -> Result<Node, Failure> {
        let pressed = self.app().holding(Some(LONG_PRESS)).click_until(
            MENU_BAR_ITEM,
            None,
            Some(MENU_OPEN),
        )?;
        wait_until(
            ui::APPEAR_TIMEOUT,
            &format!("the menu of Vapor to open after {}", pressed.press_text()),
            || self.menu_is_open().unwrap_or(false),
        )?;
        Ok(pressed)
    }

    /// Opens the window of the menu bar item, which this harness calls the
    /// menu, and waits for its controls.
    pub fn open_menu(&self) -> Result<(), Failure> {
        if self.menu_is_open()? {
            return Ok(());
        }
        let pressed = self.app().open_menu(MENU_BAR_ITEM)?;
        wait_until(
            ui::APPEAR_TIMEOUT,
            &format!("the menu of Vapor to open after {}", pressed.press_text()),
            || self.menu_is_open().unwrap_or(false),
        )?;
        self.stands_on_the_screen(MENU)
    }

    /// Fails unless the whole window is on the visible part of the screen. A
    /// window that takes its height from what it shows can else have its
    /// buttons under the edge, where no person reaches them.
    pub fn stands_on_the_screen(&self, window: &str) -> Result<(), Failure> {
        let [left, top, width, height] = ui::visible_screen(self.guest)?;
        let is_whole = |frame: [i64; 4]| {
            let [x, y, w, h] = frame;
            x >= left && y >= top && x + w <= left + width && y + h <= top + height
        };
        let mut last = None;
        wait_until(
            ui::APPEAR_TIMEOUT,
            &format!("the window `{window}` to be whole on the screen"),
            || {
                last = self
                    .app()
                    .find(window, None)
                    .ok()
                    .flatten()
                    .and_then(|node| node.frame);
                last.is_some_and(is_whole)
            },
        )
        .map_err(|failure| {
            Failure::new(format!(
                "{failure}; its frame is {last:?}, and the screen has {:?}",
                [left, top, width, height]
            ))
        })
    }

    /// Closes the menu with a click on the menu bar item.
    pub fn close_menu(&self) -> Result<(), Failure> {
        if !self.menu_is_open()? {
            return Ok(());
        }
        let clicked = self.app().click(MENU_BAR_ITEM, None)?;
        self.wait_menu_closed(&clicked, false)
    }

    /// Opens the menu, clicks a control, and waits until the menu has
    /// closed. Quit takes the whole app away.
    ///
    /// A file that syncs adds a row to the open menu, up to a few rows, and
    /// the buttons under the rows move down. One can leave its place between
    /// the look and the press, and a person presses again then. So does
    /// this, one time, and only when the control did move: one whose place at
    /// the click is not known did not.
    pub fn click_menu_item(&self, selector: &str) -> Result<Node, Failure> {
        self.open_menu()?;
        let ends_the_app = selector == MENU_QUIT;
        let clicked = self.app().click(selector, Some(MENU))?;
        let closed = self.wait_menu_closed(&clicked, ends_the_app);
        let Err(failure) = closed else {
            return Ok(clicked);
        };
        let now = self.app().find(selector, Some(MENU))?;
        let place = now.and_then(|control| control.frame);
        if place.is_none() || clicked.frame.is_none() || place == clicked.frame {
            return Err(Failure::new(format!(
                "{failure}; the control was at {:?} and is at {place:?}",
                clicked.frame
            )));
        }
        let clicked = self.app().click(selector, Some(MENU))?;
        self.wait_menu_closed(&clicked, ends_the_app)?;
        Ok(clicked)
    }

    /// An app that is gone has no menu. That is an answer only after Quit,
    /// and a crash everywhere else.
    fn wait_menu_closed(&self, clicked: &Node, ends_the_app: bool) -> Result<(), Failure> {
        wait_until(
            ui::APPEAR_TIMEOUT,
            &format!("the menu of Vapor to close after {}", clicked.press_text()),
            || !self.menu_is_open().unwrap_or(!ends_the_app),
        )
    }

    /// Whether the app runs and shows no main window. An app that
    /// crashed has no window either, and that is not what a scenario
    /// means by "no window".
    pub fn main_window_absent(&self) -> bool {
        self.process_runs("Vapor") && self.app().lacks(MAIN_WINDOW, None)
    }

    /// The app runs with neither its main window nor its setup: a start
    /// with a profile opens no window.
    pub fn no_window_open(&self) -> bool {
        self.main_window_absent() && self.app().lacks(SETUP_WINDOW, None)
    }

    /// Gives Vapor the one profile of `Start::Profile`: two folders of
    /// the guest. Before the first start of the app, it is the profile
    /// that `vapor init` in a terminal gives, and the app sets up nothing.
    pub fn set_profile(&self) -> Result<(), Failure> {
        self.guest
            .sh_ok(&format!("mkdir -p ~/{LOCAL_ROOT} ~/{CLOUD_ROOT}"))?;
        self.vapor_ok(&format!("config set localRoot \"$HOME/{LOCAL_ROOT}\""))?;
        self.vapor_ok(&format!("config set cloudRoot \"$HOME/{CLOUD_ROOT}\""))
            .map(drop)
    }

    // -- The notifications of macOS ---------------------------------

    /// Waits for the question in which macOS asks whether Vapor may
    /// notify.
    pub fn wait_notifications_question(&self) -> Result<(), Failure> {
        wait_until(
            STATUS_TIMEOUT,
            "macOS to ask whether Vapor may notify",
            || {
                ui::notifications(self.guest).is_ok_and(|shown| {
                    shown
                        .iter()
                        .any(|notification| notification.title == ui::NOTIFICATIONS_QUESTION)
                })
            },
        )
    }

    /// Answers that question: "Allow" or "Don’t Allow".
    pub fn answer_notifications_question(&self, answer: &str) -> Result<(), Failure> {
        self.notification_action(
            ui::NOTIFICATIONS_QUESTION,
            answer,
            STATUS_TIMEOUT,
            &format!("macOS to take the answer \"{answer}\" about notifications"),
        )
    }

    /// Waits for a banner of Vapor with this title and gives it. A banner
    /// stays on the screen for about five seconds.
    pub fn wait_banner(&self, title: &str) -> Result<ui::Notification, Failure> {
        wait_for(
            STATUS_TIMEOUT,
            &format!("a banner of Vapor that says \"{title}\""),
            || {
                ui::notifications(self.guest)
                    .ok()?
                    .into_iter()
                    .find(|notification| notification.title == title)
            },
        )
    }

    /// Clicks the banner of Vapor with this title, as a user does.
    pub fn click_banner(&self, title: &str) -> Result<(), Failure> {
        self.notification_action(
            title,
            "AXPress",
            READ_TIMEOUT,
            &format!("a click on the banner \"{title}\""),
        )
    }

    /// Performs an action on a notification until macOS takes it. A
    /// timeout names the last refusal of macOS, if there was one.
    fn notification_action(
        &self,
        desc: &str,
        action: &str,
        timeout: Duration,
        description: &str,
    ) -> Result<(), Failure> {
        let mut refusal = None;
        wait_until(timeout, description, || {
            ui::notification_action(self.guest, desc, action).unwrap_or_else(|failure| {
                refusal = Some(failure);
                false
            })
        })
        .map_err(|failure| match refusal {
            Some(refusal) => Failure::new(format!("{failure}; the last refusal: {refusal}")),
            None => failure,
        })
    }

    /// The lines of the app log that say the app notified the user of
    /// this kind of thing.
    pub fn notified(&self, kind: &str) -> Result<Vec<String>, Failure> {
        let log = self.app_log()?;
        Ok(log
            .lines()
            .filter(|line| {
                line.contains("Notified the user.")
                    && line
                        .split_whitespace()
                        .any(|word| word == format!("kind={kind}"))
            })
            .map(str::to_string)
            .collect())
    }

    /// The log of the app in the guest.
    pub fn app_log(&self) -> Result<String, Failure> {
        self.guest.sh_ok(&format!(
            "cat ~/{VAPOR_DIRECTORY_NAME}/{LOGS_DIRECTORY_NAME}/{APP_LOG_FILE_NAME}"
        ))
    }

    /// Opens the main window from the menu, as a user does.
    pub fn open_main_window(&self) -> Result<(), Failure> {
        self.click_menu_item(MENU_OPEN)?;
        self.app().wait_for(MAIN_WINDOW, None).map(drop)
    }

    /// Fails unless `selector` shows the text of `key` in the English
    /// catalog within `timeout`.
    pub fn wait_text(
        &self,
        selector: &str,
        within: Option<&str>,
        key: &str,
        timeout: Duration,
    ) -> Result<Node, Failure> {
        let expected = self.copy.get(key)?.to_string();
        self.app().wait(
            selector,
            within,
            timeout,
            &format!("`{selector}` to show \"{expected}\""),
            |node| node.text().contains(&expected),
        )
    }

    /// Opens Settings at a page, in the main window. It opens the window
    /// when none is open.
    pub fn open_settings(&self, page: SettingsPage) -> Result<(), Failure> {
        if self.app().lacks(MAIN_WINDOW, None) {
            self.open_main_window()?;
        }
        self.settings_page(page)
    }

    /// Goes to a page of Settings in the open main window. Settings stays on
    /// the page that was open last, so the way starts at the first one.
    pub fn settings_page(&self, page: SettingsPage) -> Result<(), Failure> {
        self.app().click(SIDEBAR_SETTINGS, Some(MAIN_WINDOW))?;
        let first = self.copy.get("nav_settings")?.to_string();
        let goes_back = || self.app().exists(SETTINGS_BACK, Some(MAIN_WINDOW));
        wait_until(ui::APPEAR_TIMEOUT, "Settings to show", || {
            goes_back()
                || self
                    .app()
                    .find(PAGE_TITLE, Some(MAIN_WINDOW))
                    .is_ok_and(|node| node.is_some_and(|node| node.text() == first))
        })?;
        if goes_back() {
            self.app().click(SETTINGS_BACK, Some(MAIN_WINDOW))?;
        }
        self.wait_page("nav_settings")?;
        let Some((row, title)) = page.row_and_title() else {
            return Ok(());
        };
        self.app().click(row, Some(MAIN_WINDOW))?;
        self.wait_page(title)
    }

    /// Opens the page of one profile in Settings.
    pub fn profile_page(&self, id: &str) -> Result<(), Failure> {
        self.open_settings(SettingsPage::First)?;
        self.app()
            .click(&format!("id=settings.profiles.row.{id}"), Some(MAIN_WINDOW))?;
        self.app()
            .wait(
                PROFILE_NAME,
                Some(MAIN_WINDOW),
                ui::APPEAR_TIMEOUT,
                &format!("the page of the profile `{id}` to show"),
                Node::is_on_screen,
            )
            .map(drop)
    }

    /// The top and the bottom of the part of the main window that shows a
    /// page under its head.
    fn visible_band(&self) -> Result<(i64, i64), Failure> {
        let window = self.app().wait_for(MAIN_WINDOW, None)?;
        let Some([_, y, _, height]) = window.frame else {
            return Err(Failure::new("the main window has no size"));
        };
        // The head of the page is at the top, and the panel ends a little
        // over the bottom of the window.
        Ok((y + 68, y + height - 10))
    }

    /// Turns the wheel at the left margin of the page, outside any list,
    /// until `selector` is in the window. A row that is far from the screen
    /// may not be in the accessibility tree yet.
    pub fn reveal(&self, selector: &str) -> Result<Node, Failure> {
        let band = self.visible_band()?;
        let is_visible = |node: &Node| {
            node.frame
                .is_some_and(|[_, y, _, height]| height > 0 && y >= band.0 && y + height <= band.1)
        };
        for _ in 0..30 {
            let found = self.app().find(selector, Some(MAIN_WINDOW))?;
            let lines = match &found {
                Some(node) if is_visible(node) => return Ok(node.clone()),
                Some(Node {
                    frame: Some([_, y, _, _]),
                    ..
                }) if *y < band.0 => -3,
                _ => 3,
            };
            self.app().scroll(PAGE, Some(MAIN_WINDOW), lines, true)?;
        }
        // From the bottom, a control above it is found on the way up.
        for _ in 0..30 {
            if let Some(node) = self.app().find(selector, Some(MAIN_WINDOW))?
                && is_visible(&node)
            {
                return Ok(node);
            }
            self.app().scroll(PAGE, Some(MAIN_WINDOW), -3, true)?;
        }
        Err(Failure::new(format!(
            "the wheel did not bring `{selector}` into the window"
        )))
    }

    /// Waits until the page in the main window has the title of `key`.
    pub fn wait_page(&self, key: &str) -> Result<(), Failure> {
        let title = self.copy.get(key)?.to_string();
        self.app()
            .wait(
                PAGE_TITLE,
                Some(MAIN_WINDOW),
                PROCESS_TIMEOUT,
                &format!("the main window to show the page \"{title}\""),
                |node| node.is_on_screen() && node.text() == title,
            )
            .map(drop)
    }
}

/// A page of Settings.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SettingsPage {
    /// The profiles, start at login, the language, and the way to the
    /// others.
    First,
    Performance,
    Ignored,
    Trash,
    /// The files that cannot sync, what sync does now, and the restart.
    Help,
}

impl SettingsPage {
    /// The row of the first page that opens it, and the key of its title.
    fn row_and_title(self) -> Option<(&'static str, &'static str)> {
        Some(match self {
            Self::First => return None,
            Self::Performance => ("id=settings.page.performance", "settings_performance"),
            Self::Ignored => ("id=settings.page.ignored", "settings_ignored"),
            Self::Trash => ("id=settings.page.trash", "settings_trash"),
            Self::Help => ("id=settings.page.help", "settings_help"),
        })
    }
}

// How a scenario names a control. A control in a window has an
// accessibility identifier; the source of truth for those is
// `apps/macos/Sources/VaporCore/AccessibilityID.swift`, and a test
// below fails when an `id=` selector anywhere in this crate names an
// identifier that is not in that file.

/// The menu bar item itself. The app has exactly one.
pub const MENU_BAR_ITEM: &str = "subrole=AXMenuExtra";
/// How much of the menu bar a screenshot of the menu bar item shows on
/// each side of the item, in screen points: its neighbours.
const MENU_BAR_SHOT_MARGIN: i64 = 120;
/// The small window that the item opens, and its controls.
pub const MENU: &str = "id=menu";
pub const MENU_STATUS: &str = "id=menu.status";
pub const MENU_STATE_ACTION: &str = "id=menu.state-action";
pub const MENU_NOTICE: &str = "id=menu.notice";
pub const MENU_PAUSE: &str = "id=menu.pause";
pub const MENU_RESUME: &str = "id=menu.resume";
pub const MENU_OPEN: &str = "id=menu.open-vapor";
pub const MENU_QUIT: &str = "id=menu.quit";
/// The Settings item of the app menu. It has no identifier.
pub const APP_MENU_SETTINGS: &str = "title=Settings…";
pub const MAIN_WINDOW: &str = "id=main-window";
pub const SIDEBAR_OVERVIEW: &str = "id=sidebar.overview";
pub const SIDEBAR_DECISIONS: &str = "id=sidebar.decisions";
pub const SIDEBAR_ACTIVITY: &str = "id=sidebar.activity";
pub const SIDEBAR_SETTINGS: &str = "id=sidebar.settings";
/// The title of the page in the main window. Home has none.
pub const PAGE: &str = "id=page";
pub const PAGE_TITLE: &str = "id=page.title";
pub const OVERVIEW_STATUS: &str = "id=overview.status";
pub const OVERVIEW_STATUS_DETAIL: &str = "id=overview.status-detail";
/// The one button of the headline.
pub const OVERVIEW_ACTION: &str = "id=overview.action";
pub const OVERVIEW_PAUSE: &str = "id=overview.pause";
pub const OVERVIEW_RESUME: &str = "id=overview.resume";
pub const OVERVIEW_SYNC_NOW: &str = "id=overview.sync-now";
pub const OVERVIEW_OTHER_VOLUME: &str = "id=overview.other-volume";
pub const OVERVIEW_STILL_WRITTEN: &str = "id=overview.still-written";
/// The state on the page Help, and the reason in the words of the daemon.
pub const DIAGNOSTICS_STATUS_DETAIL: &str = "id=diagnostics.status-detail";
pub const DIAGNOSTICS_VERSION: &str = "id=diagnostics.version";
pub const DIAGNOSTICS_RESTART: &str = "id=diagnostics.restart";
pub const NOTICE_RESTART_REQUIRED: &str = "id=notice.restart-required";
pub const NOTICE_SIGN_IN_BUTTON: &str = "id=notice.sign-in-button";
/// What start at login off means for sync, under the switch.
pub const NOTICE_START_AT_LOGIN_OFF: &str = "id=notice.start-at-login-off";
/// Why the last action did not work, next to its control.
pub const NOTICE_ACTION_FAILURE: &str = "id=notice.action-failure";
/// The way back from a page of Settings to the first one.
pub const SETTINGS_BACK: &str = "id=settings.back";
/// The name on the page of a profile in Settings.
pub const PROFILE_NAME: &str = "id=settings.profile.name";
pub const SETTINGS_USE_GITIGNORE: &str = "id=settings.use-gitignore";
/// The window of the setup of a profile, and its Cancel button.
pub const SETUP_WINDOW: &str = "id=setup-window";
pub const SETUP_CANCEL: &str = "id=setup.cancel";
pub const SETTINGS_AUTO_LAUNCH: &str = "id=settings.auto-launch";
pub const SETTINGS_UNINSTALL: &str = "id=settings.uninstall";
/// What Settings shows while `vapor uninstall` runs.
pub const SETTINGS_UNINSTALLING: &str = "id=settings.uninstalling";
/// The controls of the alerts of "Uninstall Vapor…", which are sheets on
/// the main window.
pub const UNINSTALL_CANCEL: &str = "id=settings.uninstall.cancel";
pub const UNINSTALL_CONFIRM: &str = "id=settings.uninstall.confirm";
pub const UNINSTALL_EMPTY_TRASH: &str = "id=settings.uninstall.empty-trash";
pub const UNINSTALL_REFUSED_OK: &str = "id=settings.uninstall.refused-ok";
pub const UNINSTALL_QUIT: &str = "id=settings.uninstall.quit";

#[cfg(test)]
mod tests {
    use super::*;

    fn repo_root() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("..").join("..")
    }

    #[test]
    fn the_build_is_the_one_in_dist_and_not_the_one_of_the_version_file() {
        let temp = tempfile::TempDir::new().expect("temp dir");
        fs::write(temp.path().join("VERSION"), "1.0.0\n").expect("the file");
        let version = || Build::load(temp.path()).expect("a version").version;
        assert_eq!(version(), "1.0.0", "before the first build");
        let contents = temp.path().join("dist/Vapor.app/Contents");
        fs::create_dir_all(&contents).expect("the app");
        let plist = "<dict>\n  <key>CFBundleVersion</key>\n  <string>7</string>\n  \
                     <key>VaporVersion</key>\n  <string>1.1.0-rc.1</string>\n</dict>\n";
        fs::write(contents.join("Info.plist"), plist).expect("the plist");
        assert_eq!(version(), "1.1.0-rc.1");
    }

    /// Every `"id=<identifier>"` literal in the Rust sources of this
    /// crate, with the file it is in.
    fn id_selectors(directory: &Path, found: &mut Vec<(String, PathBuf)>) {
        for entry in fs::read_dir(directory).expect("a source directory lists") {
            let path = entry.expect("a directory entry reads").path();
            if path.is_dir() {
                id_selectors(&path, found);
            } else if path.extension().is_some_and(|extension| extension == "rs") {
                let text = fs::read_to_string(&path).expect("a source file reads");
                for part in text.split("\"id=").skip(1) {
                    let identifier: String = part
                        .chars()
                        .take_while(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-'))
                        .collect();
                    // A literal that ends right after the identifier is
                    // a selector; anything else is prose or a format.
                    if !identifier.is_empty() && part[identifier.len()..].starts_with('"') {
                        found.push((identifier, path.clone()));
                    }
                }
            }
        }
    }

    #[test]
    fn every_identifier_a_scenario_uses_is_defined_by_the_app() {
        let swift = repo_root().join("apps/macos/Sources/VaporCore/AccessibilityID.swift");
        let source = fs::read_to_string(&swift).expect("the identifier file of the app exists");
        let mut selectors = Vec::new();
        id_selectors(
            &Path::new(env!("CARGO_MANIFEST_DIR")).join("src"),
            &mut selectors,
        );
        assert!(
            selectors
                .iter()
                .any(|(identifier, _)| identifier == "main-window"),
            "the scan found no selector; it no longer reads the sources"
        );
        for (identifier, file) in selectors {
            assert!(
                source.contains(&format!("\"{identifier}\"")),
                "{} uses the identifier `{identifier}`, which {} does not define",
                file.display(),
                swift.display()
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn the_file_next_to_a_video_has_the_words_and_the_exit_status_of_the_recorder() {
        use std::os::unix::fs::PermissionsExt;

        let directory = tempfile::tempdir().expect("a temporary directory");
        // A guest has its evidence in a directory with spaces.
        let evidence = directory.path().join("My Shared Files");
        fs::create_dir(&evidence).expect("the directory is made");
        let recorder = directory.path().join("screencapture");
        fs::write(&recorder, "#!/bin/sh\necho \"$1 $2 $3\"\nexit 3\n").expect("a recorder");
        fs::set_permissions(&recorder, fs::Permissions::from_mode(0o755)).expect("it can run");

        let video = evidence.join("scenario.mov").display().to_string();
        let ended = std::process::Command::new("/bin/sh")
            .args(["-c", &format!("{} wait", record_command(&video))])
            .env(
                "PATH",
                format!("{}:/usr/bin:/bin", directory.path().display()),
            )
            .status()
            .expect("the shell runs");
        assert!(ended.success());
        let text = fs::read_to_string(format!("{video}.txt")).expect("the file is there");
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines[0], format!("-x -v {video}"));
        assert!(lines[1].starts_with(RECORDER_ENDED), "{text}");
        assert!(lines[1].ends_with("with exit status 3"), "{text}");
    }

    #[test]
    fn the_english_catalog_refuses_a_missing_key() {
        let copy = Copy::load(&repo_root()).expect("the catalog loads");
        assert!(
            !copy
                .get("app_title")
                .expect("the name of the app")
                .is_empty()
        );
        assert!(copy.get("no_such_key").is_err());
    }
}
