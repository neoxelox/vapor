//! Git repositories in the synced folder of the installed app, while git works in all of
//! them: with a cloud folder on a disk, with Google Drive, and with an update of Vapor in
//! the middle. Each repository has a control outside of the synced folder, and a second
//! device of the same person has the same cloud folder.
//!
//! `vapor_e2e::git_work` draws the steps and compares the ends. The harness runs it as a
//! program in the guest, next to the product. A run says its seed, and `--seed` repeats it.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde::de::DeserializeOwned;
use serde_json::Value;
use vapor_e2e::cloud::CloudSide;
use vapor_e2e::git_work::{Check, Look, MoreObjects, Order, PackedRef, Report, Seen, Work};
use vapor_e2e::wait::{stop_requested, wait_until};
use vapor_e2e::{Failure, ensure};
use vapor_shared::constants::engine::THROTTLE_INPUTS_STATIC;
use vapor_shared::constants::env::{
    VAPOR_DIR, VAPOR_GDRIVE_CLIENT_ID, VAPOR_GDRIVE_CLIENT_SECRET, VAPOR_LOG_LEVEL,
    VAPOR_THROTTLE_INPUTS,
};
use vapor_shared::constants::provider::{self, TEMP_FILE_PREFIX};
use vapor_shared::constants::service::{DAEMON_LABEL, UNRESPONSIVE_KILL_SECONDS};

use super::drive::{account, drive_profile};
use super::setup::home;
use super::update::wait_daemon_build;
use crate::guest::{guest_results, guest_stage};
use crate::runner::HARNESS;
use crate::scenario::{
    APP_PATH, CLI_PATH, CLOUD_ROOT, Ctx, GuestKind, LOCAL_ROOT, PROCESS_TIMEOUT, Scenario, Start,
};
use crate::ui;

pub fn scenarios() -> Vec<Scenario> {
    vec![
        Scenario {
            id: "V214",
            name: "git-at-work",
            proves: "in four repositories at one time, random steps of git, with a user at the device and with none, while the daemon is killed three times: at each look the copy in the cloud folder is whole, and a second device misses an object for a minute at most; in the end both, a `git clone` of the copy, and a control outside of the synced folder have the same commits, index, and files; then the second device works and this one receives; no conflict copy is made, no question is asked, and Vapor writes nothing into a `.git` of this Mac while only it works",
            guest: GuestKind::Shared(Start::Profile),
            run: git_at_work,
        },
        Scenario {
            id: "V215",
            name: "drive-git-at-work",
            proves: "the same with Google Drive, while the network is gone two times for a minute and the daemon is killed one time",
            guest: GuestKind::Drive,
            run: drive_git_at_work,
        },
        Scenario {
            id: "V216",
            name: "update-with-git-at-work",
            proves: "an install of this build over a published version while git works: the parts of `.git` that the ignore rules hid from that version, such as the reflogs and a branch `build/first`, go to the cloud, in one repository as new files, and in four over an older version of them that another program left there, also where git packed the branch and has the older commit no more, and where git is on a branch whose commits it wrote anew; nothing of a `.git` goes back to an older state; right after the update each repository is as its control, with at most one ref under `refs/remotes/cloud/` for a commit that only the cloud named until then, and at the end the cloud, a second device that comes new, and a `git clone` are too; meanwhile another program works in one more repository in the cloud, and both devices end with it as it is there",
            guest: GuestKind::Published,
            run: update_with_git_at_work,
        },
    ]
}

const REPOSITORIES: [&str; 4] = ["one", "two", "three", "four"];
/// The ignore rules of each project. The published versions took them for the `.git` too,
/// so they hid its reflogs and this branch.
const IGNORED: &str = "logs/\nbuild/\n";
const HIDDEN_BRANCH: &str = "build/first";
/// One more repository, for the update: git is on that branch and wrote its commits anew, and
/// nothing on this Mac names the old ones, which the cloud still has. Its project ignores a
/// folder `objects`, so a published version left the objects alone, on both sides. Without
/// that it takes the old commits out of the cloud when `git gc` throws them away here.
const WRITTEN_ANEW: &str = "five";
/// A person who works with several agents makes about one step each two seconds.
const PAUSE: Duration = Duration::from_secs(2);
/// After the last step the daemon can still have thousands of files to send and to
/// remove: `git gc` gives other files for all that it packs.
const ENDS_WITHIN: Duration = Duration::from_secs(420);
const ENDS_IN_DRIVE_WITHIN: Duration = Duration::from_secs(900);
/// How long a file next to the repositories takes at most to the other device. On a disk
/// the scan of a start after a kill holds an upload for a minute. Google Drive takes a few
/// files each second, and a file waits behind all that git wrote before it.
const NOTE_ON_A_DISK_WITHIN: Duration = Duration::from_secs(180);
const NOTE_IN_DRIVE_WITHIN: Duration = ENDS_IN_DRIVE_WITHIN;
/// How long an object may be missing on the device that receives. A download takes what the
/// cloud has at that moment. So a new index can come before the device knows of the objects
/// of the same commit, while the first device goes on to work.
const OBJECT_FOLLOWS_WITHIN: Duration = Duration::from_secs(60);
const NETWORK_GONE: Duration = Duration::from_secs(60);

/// One of the two devices. Both are in the guest: the installed app of this Mac, and the
/// installed daemon with a runtime directory of its own.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Device {
    ThisMac,
    Second,
}

impl Device {
    const BOTH: [Self; 2] = [Self::ThisMac, Self::Second];

    /// The synced folder, under the home of the guest.
    fn local(self) -> &'static str {
        match self {
            Self::ThisMac => LOCAL_ROOT,
            Self::Second => "second/local",
        }
    }

    /// The environment of a command for it.
    fn environment(self) -> String {
        match self {
            Self::ThisMac => String::new(),
            Self::Second => format!("export {VAPOR_DIR}=\"$HOME/second/vapor-dir\"; "),
        }
    }

    fn status(self, ctx: &Ctx) -> Option<Value> {
        self.json(ctx, "status")
    }

    fn json(self, ctx: &Ctx, command: &str) -> Option<Value> {
        let script = format!("{}'{CLI_PATH}' {command} --json", self.environment());
        let output = ctx.guest.sh(&script).ok()?;
        (output.status.success())
            .then(|| serde_json::from_slice(&output.stdout).ok())
            .flatten()
    }

    fn is_quiet(self, ctx: &Ctx) -> bool {
        self.status(ctx)
            .is_some_and(|status| status["reconcile"]["state"] == "idle" && status["queued"] == 0)
    }

    fn open_questions(self, ctx: &Ctx) -> Result<Vec<Value>, Failure> {
        let list = self.json(ctx, "decisions list");
        list.and_then(|list| list["decisions"].as_array().cloned())
            .ok_or_else(|| Failure::new(format!("{self:?} does not list its questions")))
    }
}

/// What happens to a device while git works.
#[derive(Clone, Copy, Debug)]
enum Trouble {
    DaemonKilled,
    NetworkGone,
    Update,
}

/// A stretch of work on one device.
struct Stretch<'a> {
    device: Device,
    /// The steps in each repository.
    steps: usize,
    branch: Option<&'a str>,
    /// The repositories where git writes that branch anew and packs it.
    packed: &'a [&'a str],
    /// The repositories where git only writes that branch anew.
    written_anew: &'a [&'a str],
    /// Whether a user moves the pointer meanwhile.
    with_a_user: bool,
    /// Whether each copy has to be whole all the time. The published versions hid parts of
    /// a repository, so a copy of one is whole only after the update.
    are_copies_whole: bool,
    /// Each comes at its part of the stretch, in percent.
    troubles: &'a [(u32, Trouble)],
}

/// The work of one scenario in the guest.
struct Round {
    seed: u64,
    names: Vec<String>,
    /// The repositories where this Mac keeps a commit of the cloud under a ref of Vapor.
    more_refs: Vec<String>,
    /// What this Mac had packed when the second device went on to work.
    packed_refs: Vec<PackedRef>,
    /// How many of these commits have a ref of their own at the end.
    kept_refs: usize,
    home: PathBuf,
    /// The cloud folder, where it is one on the disk of the guest.
    cloud: Option<PathBuf>,
    /// Whether the second device runs.
    has_two: bool,
    stretches: usize,
    notes: usize,
    slowest_note: Duration,
    /// At how many looks the daemon of this Mac had each pace.
    paces: BTreeMap<String, usize>,
    looks: usize,
    /// How many looks saw each copy as a repository. From the first one on it has to stay one.
    seen: BTreeMap<String, usize>,
    /// For each part of the round, how many copies the looks saw and how many they looked for.
    parts: Vec<[usize; 2]>,
    /// The looks at which the device that receives still missed an object.
    early_looks: usize,
    longest_miss: Duration,
    /// How often the `HEAD` of a copy named a branch that git had deleted.
    with_a_deleted_branch: usize,
    /// How long git took in the synced folder and in the control.
    seconds: [f64; 2],
    last: Report,
}

impl Round {
    fn new(ctx: &Ctx, cloud: Option<&str>) -> Result<Self, Failure> {
        let home = PathBuf::from(home(ctx)?);
        Ok(Self {
            seed: ctx.seed,
            names: REPOSITORIES.map(str::to_string).to_vec(),
            more_refs: Vec::new(),
            packed_refs: Vec::new(),
            kept_refs: 0,
            cloud: cloud.map(|cloud| home.join(cloud)),
            home,
            has_two: false,
            stretches: 0,
            notes: 0,
            slowest_note: Duration::ZERO,
            paces: BTreeMap::new(),
            looks: 0,
            seen: BTreeMap::new(),
            parts: Vec::new(),
            early_looks: 0,
            longest_miss: Duration::ZERO,
            with_a_deleted_branch: 0,
            seconds: [0.0; 2],
            last: Report::default(),
        })
    }

    fn folder_of(&self, device: Device) -> PathBuf {
        self.home.join(device.local()).join("code")
    }

    /// The folders that get what `device` sends: the cloud folder of a disk, and the synced
    /// folder of the other device.
    fn others(&self, device: Device) -> Vec<PathBuf> {
        let other = match device {
            Device::ThisMac => Device::Second,
            Device::Second => Device::ThisMac,
        };
        let device = self.has_two.then(|| self.home.join(other.local()));
        self.cloud.iter().cloned().chain(device).collect()
    }

    fn devices(&self) -> Vec<Device> {
        let mut devices = Device::BOTH.to_vec();
        devices.retain(|device| *device == Device::ThisMac || self.has_two);
        devices
    }

    fn control(&self) -> PathBuf {
        self.home.join("control")
    }

    /// Works, and has the troubles meanwhile. Files next to the repositories have to get to
    /// the other device all the time, and each copy has to be whole at each look.
    fn work(&mut self, ctx: &mut Ctx, stretch: &Stretch) -> Result<(), Failure> {
        self.stretches += 1;
        let order = Order::Work(Work {
            synced: self.folder_of(stretch.device),
            control: self.control(),
            names: self.names.clone(),
            steps: stretch.steps,
            pause: PAUSE,
            seed: self.seed,
            ignored: IGNORED.to_string(),
            branch: stretch.branch.map(str::to_string),
            packed: stretch.packed.iter().map(ToString::to_string).collect(),
            written_anew: (stretch.written_anew.iter())
                .map(ToString::to_string)
                .collect(),
            with_worktrees: stretch.device == Device::ThisMac,
        });
        let name = format!("work-{}", self.stretches);
        begin(ctx, &order, &name)?;
        self.parts.push([0; 2]);
        let began = Instant::now();
        let planned = PAUSE * u32::try_from(stretch.steps).unwrap_or(u32::MAX);
        let mut troubles = stretch.troubles.iter().peekable();
        let mut on_the_way: Vec<(usize, Instant)> = Vec::new();
        let mut missing: BTreeMap<String, Instant> = BTreeMap::new();
        let others = self.others(stretch.device);
        let last = others.last().expect("a stretch with a copy").clone();
        while !is_over(ctx, &name)? {
            ensure!(!stop_requested(), "the run was stopped while git worked");
            if stretch.with_a_user {
                let place = i64::try_from(self.looks % 200).unwrap_or_default();
                ui::point_at(ctx.guest, [300 + place, 300])?;
            }
            if let Some((_, trouble)) =
                troubles.next_if(|(percent, _)| began.elapsed() >= planned * *percent / 100)
            {
                trouble.comes(ctx)?;
            }
            self.notes += 1;
            let folder = format!("~/{}/notes", stretch.device.local());
            ctx.guest.sh_ok(&format!(
                "mkdir -p {folder} && echo {0} > {folder}/{0}.txt",
                self.notes
            ))?;
            on_the_way.push((self.notes, Instant::now()));
            self.look_for_notes(ctx, &last, &mut on_the_way)?;
            self.looks += 1;
            for other in others.iter().filter(|_| stretch.are_copies_whole) {
                let Seen {
                    with_a_head,
                    without_a_head,
                    with_a_deleted_branch,
                    faults,
                } = look(
                    ctx,
                    Look {
                        copies: other.join("code"),
                        worked: self.folder_of(stretch.device),
                        names: self.names.clone(),
                    },
                )?;
                self.with_a_deleted_branch += with_a_deleted_branch;
                let part = self.parts.last_mut().expect("a part");
                part[0] += with_a_head.len();
                part[1] += with_a_head.len() + without_a_head.len();
                for copy in without_a_head {
                    let before = *self.seen.entry(copy.clone()).or_default();
                    ensure!(before == 0, "at look {} {copy} lost its HEAD", self.looks);
                }
                for copy in with_a_head {
                    *self.seen.entry(copy).or_default() += 1;
                }
                if self.cloud.as_ref() == Some(other) {
                    ensure!(
                        faults.is_empty(),
                        "at look {} the copy in the cloud is not whole: {faults:?}",
                        self.looks
                    );
                    continue;
                }
                self.early_looks += usize::from(!faults.is_empty());
                missing.retain(|fault, _| faults.contains(fault));
                for fault in faults {
                    let since = missing.entry(fault).or_insert_with(Instant::now);
                    self.longest_miss = self.longest_miss.max(since.elapsed());
                    ensure!(
                        self.longest_miss < OBJECT_FOLLOWS_WITHIN,
                        "for {} s the other device is not whole: {:?}",
                        OBJECT_FOLLOWS_WITHIN.as_secs(),
                        missing.keys()
                    );
                }
            }
            if let Some((state, _)) = ctx.throttle() {
                *self.paces.entry(state).or_default() += 1;
            }
            // The looks take the processors from git and from the daemon.
            std::thread::sleep(PAUSE);
        }
        ensure!(
            troubles.next().is_none(),
            "the work was over before each trouble came"
        );
        while !on_the_way.is_empty() {
            self.look_for_notes(ctx, &last, &mut on_the_way)?;
        }
        self.last = result_of(ctx, &name)?;
        self.seconds[0] += self.last.seconds_here;
        self.seconds[1] += self.last.seconds_in_the_control;
        Ok(())
    }

    fn look_for_notes(
        &mut self,
        ctx: &Ctx,
        other: &Path,
        on_the_way: &mut Vec<(usize, Instant)>,
    ) -> Result<(), Failure> {
        let there = ctx
            .guest
            .sh_ok(&format!("ls '{}/notes' 2>/dev/null; true", other.display()))?;
        let there: BTreeSet<&str> = there.lines().collect();
        on_the_way.retain(|(note, since)| {
            let has_arrived = there.contains(format!("{note}.txt").as_str());
            if has_arrived {
                self.slowest_note = self.slowest_note.max(since.elapsed());
            }
            !has_arrived
        });
        let limit = match self.cloud {
            Some(_) => NOTE_ON_A_DISK_WITHIN,
            None => NOTE_IN_DRIVE_WITHIN,
        };
        let late = on_the_way.iter().find(|(_, since)| since.elapsed() > limit);
        ensure!(
            late.is_none(),
            "the file notes/{}.txt did not reach {} in {} s",
            late.map_or(0, |(note, _)| *note),
            other.display(),
            limit.as_secs()
        );
        Ok(())
    }

    /// Puts what each device says of itself into the evidence.
    fn keep_the_status(&self, ctx: &Ctx) {
        for device in self.devices() {
            let said = device.status(ctx).unwrap_or_default();
            // The failure that follows is the one to report.
            let _ = fs::write(
                ctx.dir().join(format!("status-{device:?}.json")),
                said.to_string(),
            );
        }
    }

    /// Compares this Mac with the control, with no word about a copy.
    fn is_as_the_control(&self, ctx: &Ctx) -> Result<(), Failure> {
        let order = Order::Check(Check {
            synced: self.folder_of(Device::ThisMac),
            control: self.control(),
            copy: None,
            names: self.names.clone(),
            clones: self.home.join("clones"),
            only_sent: true,
            more_objects: MoreObjects::Nobody,
            more_refs: self.more_refs.clone(),
            packed_refs: self.packed_refs.clone(),
        });
        let faults: Vec<String> = ask(ctx, &order)?;
        ensure!(faults.is_empty(), "{}", faults.join("; "));
        Ok(())
    }

    /// The comparison of the device that worked with its control and with a copy.
    fn check(&self, worked: Device, copy: PathBuf, only_sent: bool) -> Order {
        let is_the_cloud = copy.parent().is_some_and(|folder| {
            self.cloud.as_deref() == Some(folder) || folder.ends_with(FROM_GOOGLE)
        });
        Order::Check(Check {
            // The cloud keeps no object that the device that worked does not have. A device can
            // still have the ones that came down before.
            more_objects: match (only_sent, is_the_cloud) {
                (true, true) => MoreObjects::Nobody,
                (true, false) => MoreObjects::TheCopy,
                (false, true) => MoreObjects::TheOneThatWorked,
                (false, false) => MoreObjects::Each,
            },
            more_refs: self.more_refs.clone(),
            packed_refs: self.packed_refs.clone(),
            synced: self.folder_of(worked),
            control: self.control(),
            copy: Some(copy),
            names: self.names.clone(),
            clones: self.home.join("clones"),
            only_sent,
        })
    }

    /// Waits until no device has work left and `compare` finds no fault. A change that is still
    /// on its way is none yet, and the status does not name each one.
    fn wait_until_equal(
        &self,
        ctx: &Ctx,
        compare: impl Fn() -> Result<Vec<String>, Failure>,
    ) -> Result<(), Failure> {
        let until = Instant::now()
            + match self.cloud {
                Some(_) => ENDS_WITHIN,
                None => ENDS_IN_DRIVE_WITHIN,
            };
        let mut faults: Vec<String> = Vec::new();
        loop {
            let left = until.saturating_duration_since(Instant::now());
            wait_until(left, "each device to have no work left", || {
                self.devices().iter().all(|device| device.is_quiet(ctx))
            })
            .map_err(|failure| Failure::new(format!("{failure}; {}", faults.join("; "))))?;
            faults = compare()?;
            if faults.is_empty() {
                return Ok(());
            }
            if Instant::now() >= until {
                self.keep_the_status(ctx);
                return Err(Failure::new(faults.join("; ")));
            }
            std::thread::sleep(Duration::from_secs(10));
        }
    }

    /// Waits until everything is equal, and nobody is asked anything.
    fn ends_the_same(&self, ctx: &Ctx, worked: Device, only_sent: bool) -> Result<(), Failure> {
        let copies = self.others(worked);
        self.wait_until_equal(ctx, || {
            let mut faults: Vec<String> = Vec::new();
            for copy in &copies {
                let found: Vec<String> =
                    ask(ctx, &self.check(worked, copy.join("code"), only_sent))?;
                faults.extend(found);
            }
            Ok(faults)
        })?;
        for device in self.devices() {
            let open = device.open_questions(ctx)?;
            ensure!(open.is_empty(), "{device:?} asks {open:?}");
        }
        let [here, control] = self.seconds;
        ensure!(
            here <= control * 2.0 + 5.0,
            "git took {here:.1} s in the synced folder and {control:.1} s outside"
        );
        Ok(())
    }

    /// A round whose looks never saw a copy says nothing about it.
    fn saw_each_copy(&self) -> Result<(), Failure> {
        let never: Vec<&String> = (self.seen.iter())
            .filter(|(_, looks)| **looks == 0)
            .map(|(copy, _)| copy)
            .collect();
        ensure!(
            !self.seen.is_empty() && never.is_empty(),
            "{} looks never saw these copies: {never:?}",
            self.looks
        );
        Ok(())
    }

    fn note(&self, ctx: &mut Ctx) {
        let did = self.last.did;
        let [here, control] = self.seconds;
        ctx.note(format!(
            "seed {}: {} commits, {} merges, {} rebases, {} stashes, {} runs of `git gc`, {} of `git repack`, {} packs at the end; {} looks saw {} in the parts of the round; at {} of the looks the device that receives still missed an object, one for {:.0} s at most; {} times the `HEAD` of a copy named a branch that git had deleted; git took {here:.1} s in the synced folder and {control:.1} s outside; the slowest of {} files next to the repositories came after {:.0} s; {} commits that this Mac had packed and the second device replaced have a ref of their own; the pace of the daemon at the looks: {:?}",
            self.seed,
            did.commits,
            did.merges,
            did.rebases,
            did.stashes,
            did.gcs,
            did.repacks,
            self.last.packs_now,
            self.looks,
            (self.parts.iter())
                .filter(|[_, of]| *of > 0)
                .map(|[saw, of]| format!("{saw} of {of} copies"))
                .collect::<Vec<_>>()
                .join(", "),
            self.early_looks,
            self.longest_miss.as_secs_f64(),
            self.with_a_deleted_branch,
            self.notes,
            self.slowest_note.as_secs_f64(),
            self.kept_refs,
            self.paces
        ));
    }
}

impl Trouble {
    fn comes(self, ctx: &Ctx) -> Result<(), Failure> {
        match self {
            Self::DaemonKilled => {
                let killed = daemon_process(ctx);
                ensure!(!killed.is_empty(), "no daemon runs that a kill ends");
                ctx.guest.sh_ok(&format!("kill -9 {killed}"))?;
                wait_until(
                    PROCESS_TIMEOUT,
                    "the supervisor to start the daemon again",
                    || {
                        let now = daemon_process(ctx);
                        !now.is_empty() && now != killed
                    },
                )
            }
            Self::NetworkGone => {
                (ctx.guest)
                    .sh_ok(&NO_NETWORK.replace("SECONDS", &NETWORK_GONE.as_secs().to_string()))?;
                ensure!(
                    !ctx.guest.succeeds("nc -z -G 3 www.googleapis.com 443"),
                    "the guest still reaches Google with its network gone"
                );
                Ok(())
            }
            Self::Update => ctx.install(),
        }
    }
}

/// The process id of the daemon that launchd runs. The second device has one too.
fn daemon_process(ctx: &Ctx) -> String {
    let script =
        format!("launchctl list | awk '$3 == \"{DAEMON_LABEL}\" && $1 != \"-\" {{ print $1 }}'");
    let found = ctx.guest.sh_ok(&script).unwrap_or_default();
    found.trim().to_string()
}

/// It ends by itself, whatever happens to the harness meanwhile.
const NO_NETWORK: &str = "printf 'set skip on lo0\\nblock drop all\\n' | sudo pfctl -q -f - \
     && { sudo pfctl -q -e; true; } \
     && { nohup sh -c 'sleep SECONDS; sudo pfctl -q -d; sudo pfctl -q -f /etc/pf.conf' \
          >/dev/null 2>&1 & }";

// -- The program in the guest ------------------------------------------

/// How long a check takes at most: git reads each object of each repository a few times.
const ORDER_TIMEOUT: Duration = Duration::from_secs(300);

fn command(order: &Order) -> Result<String, Failure> {
    let order = serde_json::to_string(order)?;
    ensure!(!order.contains('\''), "an order with a quote: {order}");
    Ok(format!("'{}/{HARNESS}' git '{order}'", guest_stage()))
}

fn ask<T: DeserializeOwned>(ctx: &Ctx, order: &Order) -> Result<T, Failure> {
    answer(ctx, &command(order)?)
}

fn answer<T: DeserializeOwned>(ctx: &Ctx, script: &str) -> Result<T, Failure> {
    let output = ctx.guest.sh_within(script, ORDER_TIMEOUT)?;
    ensure!(
        output.status.success(),
        "the harness in the guest said: {}",
        String::from_utf8_lossy(&output.stderr).trim()
    );
    Ok(serde_json::from_slice(&output.stdout)?)
}

/// Looks while no daemon writes: git reads some files and then others, and a commit that comes
/// in between would look like a missing one. What is there at that moment is what a crash of
/// Vapor would leave.
fn look(ctx: &Ctx, look: Look) -> Result<Seen, Failure> {
    let script = format!(
        "held=$(pgrep -x vapord); test -z \"$held\" || kill -STOP $held; {}; code=$?; \
         test -z \"$held\" || kill -CONT $held; exit $code",
        command(&Order::Look(look))?
    );
    let began = Instant::now();
    let seen = answer(ctx, &script);
    // Then the supervisor ends the daemon and starts another one, which writes.
    ensure!(
        began.elapsed() < Duration::from_secs(UNRESPONSIVE_KILL_SECONDS),
        "a look took {} s, too long for a daemon that is held",
        began.elapsed().as_secs()
    );
    seen
}

/// Starts the work and lets it run. What it prints goes into the evidence.
fn begin(ctx: &Ctx, order: &Order, name: &str) -> Result<(), Failure> {
    let script = format!(
        "{} > {name}.json 2> {name}.txt; echo $? > {name}.done",
        command(order)?
    );
    fs::write(ctx.dir().join(format!("{name}.sh")), script)?;
    let dir = format!("{}/{}", guest_results(), ctx.slug);
    ctx.guest
        .sh_ok(&format!(
            "cd '{dir}' || exit 1; nohup /bin/sh {name}.sh </dev/null >/dev/null 2>&1 &"
        ))
        .map(drop)
}

/// Whether the work is over. One that failed is a failure here.
fn is_over(ctx: &Ctx, name: &str) -> Result<bool, Failure> {
    let read = |end: &str| fs::read_to_string(ctx.dir().join(format!("{name}.{end}")));
    let Ok(status) = read("done") else {
        return Ok(false);
    };
    // The file is there before its line.
    if status.is_empty() {
        return Ok(false);
    }
    ensure!(
        status.trim() == "0",
        "the work of git failed: {}",
        read("txt")?.trim()
    );
    Ok(true)
}

fn result_of(ctx: &Ctx, name: &str) -> Result<Report, Failure> {
    let text = fs::read(ctx.dir().join(format!("{name}.json")))?;
    Ok(serde_json::from_slice(&text)?)
}

// -- The second device --------------------------------------------------

/// Starts the installed daemon as another device of the same person. It has no user, and
/// it works at the pace of an idle Mac.
fn start_second_device(ctx: &Ctx, round: &mut Round, cloud_root: &str) -> Result<(), Failure> {
    round.has_two = true;
    let device = Device::Second;
    let environment = device.environment();
    let is_drive = ctx.account.is_some();
    let kind = if is_drive {
        provider::GDRIVE
    } else {
        provider::FILESYSTEM
    };
    let token = if is_drive { "--token -" } else { "" };
    // launchd has the client and the log level, and this daemon is no job of it.
    let client = [
        VAPOR_GDRIVE_CLIENT_ID,
        VAPOR_GDRIVE_CLIENT_SECRET,
        VAPOR_LOG_LEVEL,
    ]
    .map(|name| format!("export {name}=\"$(launchctl getenv {name})\"; "))
    .concat();
    let client = if is_drive { client } else { String::new() };
    let init = format!(
        "{environment}{client}mkdir -p ~/second && '{CLI_PATH}' init --provider {kind} \
         --local \"$HOME/{}\" --cloud \"{cloud_root}\" {token} --auto-launch off --json",
        device.local()
    );
    match ctx.account {
        Some(account) => account.sign_in(ctx.guest, &init)?,
        None => ctx.guest.sh_ok(&init)?,
    };
    ctx.guest.sh_ok(&format!(
        "{environment}{client}export {VAPOR_THROTTLE_INPUTS}={THROTTLE_INPUTS_STATIC}; \
         nohup '{APP_PATH}/Contents/MacOS/vapord' </dev/null >/dev/null 2>&1 & echo $! > ~/second/pid"
    ))?;
    wait_until(PROCESS_TIMEOUT, "the second device to run", || {
        device
            .status(ctx)
            .is_some_and(|status| status["profiles"][0]["run"]["state"] == "running")
    })
}

/// Ends the work and the daemon of the second device, and keeps what a person needs to find a fault: its
/// logs, both state databases, and after a failure the repositories.
fn end_of_the_round(ctx: &Ctx, outcome: Result<(), Failure>) -> Result<(), Failure> {
    let dir = format!("{}/{}", guest_results(), ctx.slug);
    let environment = Device::Second.environment();
    let repositories = match &outcome {
        Ok(()) => String::new(),
        Err(_) => format!(
            "tar -czf '{dir}/repositories.tgz' -C ~ control $(cd ~ && ls -d control-of-another-program 2>/dev/null) second/local {LOCAL_ROOT} \
             $(cd ~ && ls -d {CLOUD_ROOT} 2>/dev/null) 2>/dev/null; "
        ),
    };
    let kept = ctx.guest.sh_within(
        &format!(
            "{environment}pkill -x {HARNESS}; pkill -CONT -x vapord; kill \"$(cat ~/second/pid)\" 2>/dev/null; mkdir -p '{dir}/second/logs'; \
             cp -R \"${VAPOR_DIR}/logs/.\" '{dir}/second/logs/' 2>/dev/null; \
             cp -R \"${VAPOR_DIR}/state\" '{dir}/second/state' 2>/dev/null; \
             cp -R ~/.vapor/state '{dir}/state' 2>/dev/null; {repositories} rm -rf ~/second ~/control ~/control-of-another-program ~/clones ~/{FROM_GOOGLE} ~/{OLD_NAMES}; true"
        ),
        ORDER_TIMEOUT,
    );
    outcome.and(kept.map(drop))
}

// -- The scenarios ------------------------------------------------------

/// Each ref in the `packed-refs` of this Mac, with the name that would keep its commit. A
/// known gap: when the second device replaces the commit, this Mac cannot tell whether that
/// one knew it, so it keeps the commit under its own name.
fn packed_on_this_mac(ctx: &Ctx, names: &[String]) -> Result<Vec<PackedRef>, Failure> {
    let device = (ctx.guest).sh_ok("plutil -extract deviceId raw -o - ~/.vapor/vapor.json")?;
    let mut all = Vec::new();
    for name in names {
        let list = format!("~/{LOCAL_ROOT}/code/{name}/.git/packed-refs");
        for line in lines_of(ctx, &format!("cat {list} 2>/dev/null; true"))? {
            let Some((commit, of)) = line.split_once(" refs/") else {
                continue;
            };
            let short = of.strip_prefix("heads/").unwrap_or(of);
            all.push(PackedRef {
                repository: name.clone(),
                name: format!("refs/{of}"),
                commit: commit.to_string(),
                kept_as: format!("refs/remotes/{}/{short}", device.trim()),
            });
        }
    }
    Ok(all)
}

/// The app syncs the folder at the pace that the host gives it: git keeps the processors
/// of the guest busy, as it does on the Mac of a person.
fn work_on_both_devices(
    ctx: &mut Ctx,
    round: &mut Round,
    steps: [usize; 3],
    troubles: [&[(u32, Trouble)]; 2],
) -> Result<(), Failure> {
    for (with_a_user, steps, troubles) in [
        (true, steps[0], troubles[0]),
        (false, steps[1], troubles[1]),
    ] {
        let stretch = Stretch {
            device: Device::ThisMac,
            steps,
            branch: None,
            packed: &[],
            written_anew: &[],
            with_a_user,
            are_copies_whole: true,
            troubles,
        };
        round.work(ctx, &stretch)?;
        round.ends_the_same(ctx, Device::ThisMac, true)?;
    }
    round.packed_refs = packed_on_this_mac(ctx, &round.names)?;
    let stretch = Stretch {
        device: Device::Second,
        steps: steps[2],
        branch: None,
        packed: &[],
        written_anew: &[],
        with_a_user: false,
        are_copies_whole: true,
        troubles: &[],
    };
    round.work(ctx, &stretch)?;
    round.ends_the_same(ctx, Device::Second, false)?;
    for name in &round.names {
        round.kept_refs += refs_of_vapor(ctx, name)?.len();
    }
    round.saw_each_copy()
}

fn git_at_work(ctx: &mut Ctx) -> Result<(), Failure> {
    let mut round = Round::new(ctx, Some(CLOUD_ROOT))?;
    let killed = Trouble::DaemonKilled;
    let steps = [60, 60, 30];
    let troubles: [&[_]; 2] = [&[(30, killed), (70, killed)], &[(50, killed)]];
    let outcome = start_second_device(ctx, &mut round, &format!("$HOME/{CLOUD_ROOT}"))
        .and_then(|()| work_on_both_devices(ctx, &mut round, steps, troubles));
    round.note(ctx);
    end_of_the_round(ctx, outcome)
}

fn drive_git_at_work(ctx: &mut Ctx) -> Result<(), Failure> {
    let cloud = drive_profile(ctx, "V215")?;
    // The profile runs at the pace of an idle Mac until here.
    ctx.vapor_ok("service install")?;
    ctx.wait_service_running()?;
    let root = account(ctx)?.cloud_root("V215");
    let mut round = Round::new(ctx, None)?;
    // Google Drive takes a few files each second.
    let steps = [15, 15, 6];
    let (gone, killed) = (Trouble::NetworkGone, Trouble::DaemonKilled);
    let troubles: [&[_]; 2] = [&[(30, gone)], &[(10, killed), (30, gone)]];
    let outcome = start_second_device(ctx, &mut round, &root)
        .and_then(|()| work_on_both_devices(ctx, &mut round, steps, troubles))
        .and_then(|()| google_drive_has_the_same(ctx, &round, &cloud));
    round.note(ctx);
    end_of_the_round(ctx, outcome)
}

/// Compares the files of this Mac with what Google says that it has: each name with its
/// hash. No daemon has a part in that. Then git checks what Google has, in a copy of these
/// files.
fn google_drive_has_the_same(
    ctx: &mut Ctx,
    round: &Round,
    cloud: &CloudSide,
) -> Result<(), Failure> {
    let here = ctx.guest.sh_ok(&format!(
        "cd ~/{LOCAL_ROOT} && find code -type f ! -name '{TEMP_FILE_PREFIX}*' -exec md5 -r {{}} +"
    ))?;
    let here: BTreeSet<String> = here.lines().map(str::to_string).collect();
    let listing = cloud.listing()?;
    let there: BTreeSet<String> = (listing.files.iter())
        .filter(|(name, _)| name.starts_with("code/"))
        .map(|(name, file)| format!("{} {name}", file.hash.as_deref().unwrap_or_default()))
        .collect();
    // This Mac keeps the objects that a `git gc` on the second device took out of the cloud.
    let kept = |line: &&String| -> bool {
        let path = line.split_once(' ').map_or("", |(_, path)| path);
        path.contains("/.git/") && path.contains("/objects/")
    };
    let (left, only_here): (Vec<&String>, Vec<&String>) = here.difference(&there).partition(kept);
    let only_there: Vec<&String> = there.difference(&here).collect();
    ensure!(
        only_here.is_empty() && only_there.is_empty() && listing.unsyncable.is_empty(),
        "this Mac has {} files and Google Drive has {}. Only here, objects of git left out: {:?}. Only there: {:?}. Names that cannot sync: {}",
        here.len(),
        there.len(),
        &only_here[..only_here.len().min(10)],
        &only_there[..only_there.len().min(10)],
        listing.unsyncable.len()
    );
    let left: Vec<&str> = (left.iter())
        .filter_map(|line| Some(line.split_once(' ')?.1))
        .collect();
    fs::write(ctx.dir().join(NOT_IN_GOOGLE), left.join("\n") + "\n")?;
    ctx.guest.sh_ok(&format!(
        "rm -rf ~/{FROM_GOOGLE} && mkdir ~/{FROM_GOOGLE} && cp -R ~/{LOCAL_ROOT}/code ~/{FROM_GOOGLE}/code \
         && cd ~/{FROM_GOOGLE} && while IFS= read -r file; do \
           test -z \"$file\" || rm \"$file\" || exit 1; done < '{}/{}/{NOT_IN_GOOGLE}'",
        guest_results(),
        ctx.slug
    ))?;
    let copy = round.home.join(FROM_GOOGLE).join("code");
    let faults: Vec<String> = ask(ctx, &round.check(Device::Second, copy, false))?;
    ensure!(faults.is_empty(), "what Google has: {}", faults.join("; "));
    ctx.note(format!(
        "Google names {} files with their hashes, and this Mac has each of them; without the {} objects that are only here, git finds each repository whole",
        there.len(),
        left.len()
    ));
    Ok(())
}

/// The folder in the home directory with what Google has, and the list of what it lacks.
const FROM_GOOGLE: &str = "from-google";
const NOT_IN_GOOGLE: &str = "not-in-google.txt";

/// Where the scenario writes down each commit that the old copies name, one file for each.
const OLD_NAMES: &str = "old-names";

/// Another program left the hidden parts in the cloud, as they are now. The last repository
/// gets none, as for a person who never had another program. The copy of a published version
/// must have none of the parts, or the scenario tests nothing.
const OLDER_PARTS: &str = "cd ~/LOCAL/code && for name in NAMES; do \
     here=$name/.git; there=~/CLOUD/code/$name/.git; \
     hidden=\"logs refs/heads/build\"; \
     if test $name = ANEW; then hidden=\"$hidden objects\"; \
     else test -d \"$there/objects\" || { echo \"$name did not sync\" >&2; exit 1; }; fi; \
     for part in $hidden; do \
       test ! -e \"$there/$part\" || { echo \"$name/.git/$part went up\" >&2; exit 1; }; \
     done; \
     test $name != LAST || continue; \
     test $name != ANEW || cp -R $here/objects \"$there/objects\" || exit 1; \
     mkdir -p ~/WRITTEN_DOWN && { git -C $name rev-parse BRANCH; \
       find $here/logs -type f -exec cat {} + | awk '{ print $1; print $2 }'; } > ~/WRITTEN_DOWN/$name; \
     mkdir -p \"$there/refs/heads/build\" && cp -R $here/logs \"$there/logs\" \
       && git -C $name rev-parse BRANCH > \"$there/refs/heads/BRANCH\" || exit 1; done";

fn lines_of(ctx: &Ctx, script: &str) -> Result<BTreeSet<String>, Failure> {
    let said = ctx.guest.sh_ok(script)?;
    Ok(said.lines().map(str::to_string).collect())
}

/// Each ref of this Mac that the control does not have, with its commit.
fn refs_of_vapor(ctx: &Ctx, name: &str) -> Result<BTreeSet<String>, Failure> {
    let refs = |folder: String| {
        let format = "--format='%(refname) %(objectname)'";
        lines_of(ctx, &format!("git -C {folder} for-each-ref {format}"))
    };
    let known = refs(format!("~/control/{name}"))?;
    let here = refs(format!("~/{LOCAL_ROOT}/code/{name}"))?;
    Ok(here.difference(&known).cloned().collect())
}

/// The refs that Vapor made for each repository. It may make one kind: a name under
/// `refs/remotes/cloud/` for a commit that the cloud named before this build ended its first
/// work, and that no ref here leads to. Nobody can say whether a person still needs such a
/// commit.
fn vapor_keeps_only_old_commits(
    ctx: &mut Ctx,
    round: &Round,
    old: &str,
) -> Result<BTreeMap<String, BTreeSet<String>>, Failure> {
    let mut all = BTreeMap::new();
    for name in round.names.clone() {
        let lines = |script: String| lines_of(ctx, &script);
        let refs = refs_of_vapor(ctx, &name)?;
        let control = format!("~/control/{name}");
        let named_by_the_cloud = lines(format!("cat ~/{OLD_NAMES}/{name} 2>/dev/null; true"))?;
        let led_to = lines(format!(
            "cd {control} && git rev-list --all $(git stash list --format=%H)"
        ))?;
        let in_a_reflog = lines(format!(
            "git -C {control} log --walk-reflogs --all --format=%H"
        ))?;
        let more: Vec<(&str, &str)> = (refs.iter())
            .filter_map(|line| line.split_once(' '))
            .collect();
        for (of, commit) in &more {
            ensure!(
                of.starts_with("refs/remotes/cloud/")
                    && named_by_the_cloud.contains(*commit)
                    && !led_to.contains(*commit),
                "{name} has the ref {of} at {commit}, which the control lacks. Named by the cloud before: {}. A ref here leads to it: {}",
                named_by_the_cloud.contains(*commit),
                led_to.contains(*commit)
            );
        }
        let commits: BTreeSet<&str> = more.iter().map(|(_, commit)| *commit).collect();
        ensure!(
            commits.len() == more.len(),
            "{name} has two refs for one commit: {more:?}"
        );
        let keeps_the_branch =
            (more.iter()).any(|(of, commit)| *commit == old && of.ends_with(HIDDEN_BRANCH));
        ensure!(
            keeps_the_branch || name != WRITTEN_ANEW,
            "{name} has no ref for the old commit {old}, only {more:?}"
        );
        // A known gap: this Mac had sent the branch, and the user took the commit back or deleted
        // the branch just before the update. A reflog here still has the commit.
        let (taken_back, only_there): (Vec<_>, Vec<_>) =
            (more.iter()).partition(|(_, commit)| in_a_reflog.contains(*commit));
        // The published version sent neither the hidden branch nor a `HEAD` on no branch.
        let never_sent = [HIDDEN_BRANCH, "detached"];
        for (of, _) in &taken_back {
            ensure!(
                !never_sent.iter().any(|name| of.ends_with(name)),
                "{name} has the ref {of}, and a reflog here has its commit"
            );
        }
        for (refs, why) in [
            (only_there, "because only the cloud named it"),
            (taken_back, "a known gap: a reflog here has it"),
        ] {
            let refs: Vec<String> = (refs.iter())
                .map(|(of, commit)| format!("{of} at {}", &commit[..7]))
                .collect();
            if !refs.is_empty() {
                ctx.note(format!("{name}: Vapor keeps {}, {why}", refs.join(", ")));
            }
        }
        all.insert(name, refs);
    }
    Ok(all)
}

/// With one device that works, no later moment is a reason for one more ref.
fn no_ref_came_later(ctx: &Ctx, kept: &BTreeMap<String, BTreeSet<String>>) -> Result<(), Failure> {
    for (name, before) in kept {
        let now = refs_of_vapor(ctx, name)?;
        let later: Vec<&String> = now.difference(before).collect();
        ensure!(
            later.is_empty(),
            "{name} has refs that came after the update: {later:?}"
        );
    }
    Ok(())
}

/// What the daemon logs when it leaves a repository to the rule for single files, because
/// another device of Vapor changed it too.
const GOES_FILE_BY_FILE: &str = "Another device changed a git repository too";

/// Until the second device comes, no other device of Vapor changed anything.
fn no_other_device_was_seen(ctx: &Ctx) -> Result<(), Failure> {
    let lines = ctx.guest.sh_ok(&format!(
        "cat ~/.vapor/logs/vapord.log* | grep -F '{GOES_FILE_BY_FILE}' || true"
    ))?;
    ensure!(
        lines.trim().is_empty(),
        "with one device, the daemon says: {}",
        lines.trim()
    );
    Ok(())
}

/// Writes down each commit that the copies in the cloud name while git works, until
/// `~/OLD/over` is there: git can drop a commit here a moment after it went up.
const WRITES_DOWN_THE_CLOUD: &str = "nohup /bin/sh -c 'while ! test -e ~/OLD/over; do \
     for name in NAMES; do there=~/CLOUD/code/$name/.git; \
       { find \"$there/refs\" -type f -exec cat {} +; cat \"$there/packed-refs\"; } 2>/dev/null \
         | grep -Eo \"^[0-9a-f]{40}\" >> ~/OLD/$name; done; sleep 1; done' \
     </dev/null >/dev/null 2>&1 &";

/// A program that is not Vapor works in one more repository, right in the cloud folder, while
/// the devices take it. So the files come to them in any order, and change meanwhile.
struct AnotherProgram {
    work: Work,
}

impl AnotherProgram {
    const FOLDER: &str = "other";
    const RUN: &str = "work-of-another-program";

    fn begins(ctx: &Ctx, round: &Round) -> Result<Self, Failure> {
        let work = Work {
            synced: round.home.join(CLOUD_ROOT).join(Self::FOLDER),
            control: round.home.join("control-of-another-program"),
            names: vec!["six".to_string()],
            // The second device comes in the first half of them.
            steps: 30,
            pause: PAUSE,
            seed: round.seed,
            ignored: IGNORED.to_string(),
            branch: None,
            packed: Vec::new(),
            written_anew: Vec::new(),
            with_worktrees: true,
        };
        begin(ctx, &Order::Work(work.clone()), Self::RUN)?;
        let head = work.synced.join("six/.git/HEAD");
        wait_until(PROCESS_TIMEOUT, "the repository of another program", || {
            ctx.guest.succeeds(&format!("test -e '{}'", head.display()))
        })?;
        Ok(Self { work })
    }

    /// Waits for the end of the work. Each device has to have a part of the repository before.
    fn ends(&self, ctx: &Ctx) -> Result<(), Failure> {
        let has_a_part = |device: &Device| {
            let objects = format!("~/{}/{}/six/.git/objects", device.local(), Self::FOLDER);
            ctx.guest.succeeds(&format!("test -d {objects}"))
        };
        let mut waits: Vec<Device> = Device::BOTH.to_vec();
        let mut ended = Ok(false);
        wait_until(ENDS_WITHIN, "the other program to end its work", || {
            waits.retain(|device| !has_a_part(device));
            ended = is_over(ctx, Self::RUN);
            !matches!(ended, Ok(false)) || waits.is_empty()
        })?;
        ensure!(
            waits.is_empty() || ended.is_err(),
            "the other program was over before {waits:?} had a part of its repository"
        );
        wait_until(ENDS_WITHIN, "the other program to end its work", || {
            ended = is_over(ctx, Self::RUN);
            !matches!(ended, Ok(false))
        })?;
        ended.map(drop)
    }

    /// Each device has what the cloud has, and Vapor changed nothing in the cloud.
    fn came_to_each_device(&self, ctx: &mut Ctx, round: &Round) -> Result<(), Failure> {
        round.wait_until_equal(ctx, || {
            let mut faults = Vec::new();
            for device in Device::BOTH {
                let found: Vec<String> = ask(
                    ctx,
                    &Order::Check(Check {
                        synced: self.work.synced.clone(),
                        control: self.work.control.clone(),
                        copy: Some(round.home.join(device.local()).join(Self::FOLDER)),
                        names: self.work.names.clone(),
                        clones: round.home.join("clones"),
                        only_sent: true,
                        more_objects: MoreObjects::TheCopy,
                        more_refs: Vec::new(),
                        packed_refs: Vec::new(),
                    }),
                )?;
                let at =
                    |fault| format!("the repository of another program on {device:?}: {fault}");
                faults.extend(found.into_iter().map(at));
            }
            Ok(faults)
        })?;
        let did = result_of(ctx, Self::RUN)?.did;
        ctx.note(format!(
            "another program made {} commits in the cloud while the devices took its repository",
            did.commits
        ));
        Ok(())
    }
}

fn update_with_git_at_work(ctx: &mut Ctx) -> Result<(), Failure> {
    ctx.install_previous()?;
    ctx.set_profile()?;
    ctx.launch_app()?;
    ctx.wait_service_running()?;
    let mut round = Round::new(ctx, Some(CLOUD_ROOT))?;
    round.names.push(WRITTEN_ANEW.to_string());
    // Which ones they may be, `vapor_keeps_only_old_commits` says.
    round.more_refs.clone_from(&round.names);
    let mut stretch = Stretch {
        device: Device::ThisMac,
        steps: 40,
        branch: Some(HIDDEN_BRANCH),
        packed: &[],
        written_anew: &[WRITTEN_ANEW],
        with_a_user: false,
        are_copies_whole: false,
        troubles: &[],
    };
    round.work(ctx, &stretch)?;
    wait_until(ENDS_WITHIN, "the published version to end its work", || {
        Device::ThisMac.is_quiet(ctx)
    })?;
    let older = OLDER_PARTS
        .replace("LOCAL", LOCAL_ROOT)
        .replace("CLOUD", CLOUD_ROOT)
        .replace("NAMES", &round.names.join(" "))
        .replace("LAST", REPOSITORIES[3])
        .replace("WRITTEN_DOWN", OLD_NAMES)
        .replace("ANEW", WRITTEN_ANEW)
        .replace("BRANCH", HIDDEN_BRANCH);
    ctx.guest.sh_ok(&older)?;
    wait_until(ENDS_WITHIN, "the published version to look at them", || {
        Device::ThisMac.is_quiet(ctx)
    })?;
    let writes_down = WRITES_DOWN_THE_CLOUD
        .replace("OLD", OLD_NAMES)
        .replace("NAMES", &round.names.join(" "))
        .replace("CLOUD", CLOUD_ROOT);
    ctx.guest.sh_ok(&writes_down)?;
    // git works on during the install, and stops when the new daemon takes in the cloud. In
    // one repository the file of the branch is only in the cloud then, and names a commit
    // that this Mac does not have any more.
    stretch.packed = &REPOSITORIES[..1];
    stretch.steps = 8;
    stretch.troubles = &[(5, Trouble::Update)];
    let written = format!("{CLOUD_ROOT}/code/{WRITTEN_ANEW}/.git/refs/heads/{HIDDEN_BRANCH}");
    let old = ctx.guest.sh_ok(&format!("cat ~/{written}"))?;
    let updated = round.work(ctx, &stretch).and_then(|()| {
        let control = format!("~/control/{WRITTEN_ANEW}");
        let is_there = format!("git -C {control} cat-file -e {}", old.trim());
        ensure!(
            !ctx.guest.succeeds(&is_there),
            "git still knows the commit that it wrote anew"
        );
        Ok(())
    });
    let mut kept = BTreeMap::new();
    let outcome = wait_daemon_build(ctx, &ctx.build.version)
        .and_then(|()| {
            wait_until(ENDS_WITHIN, "this build to end its first work", || {
                Device::ThisMac.is_quiet(ctx)
            })
        })
        .and_then(|()| {
            ctx.guest
                .sh_ok(&format!("touch ~/{OLD_NAMES}/over"))
                .map(drop)
        })
        .and_then(|()| round.is_as_the_control(ctx))
        .and_then(|()| {
            kept = vapor_keeps_only_old_commits(ctx, &round, old.trim())?;
            Ok(())
        })
        .and(updated)
        .and_then(|()| round.ends_the_same(ctx, Device::ThisMac, true))
        .and_then(|()| {
            stretch.packed = &[];
            stretch.written_anew = &[];
            // From here on this build keeps the copies whole.
            stretch.are_copies_whole = true;
            stretch.steps = 40;
            stretch.troubles = &[];
            round.work(ctx, &stretch)
        })
        .and_then(|()| no_other_device_was_seen(ctx))
        .and_then(|()| AnotherProgram::begins(ctx, &round))
        .and_then(|other| {
            start_second_device(ctx, &mut round, &format!("$HOME/{CLOUD_ROOT}"))?;
            other.ends(ctx)?;
            round.ends_the_same(ctx, Device::ThisMac, true)?;
            other.came_to_each_device(ctx, &round)
        })
        .and_then(|()| no_ref_came_later(ctx, &kept))
        .and_then(|()| round.saw_each_copy());
    round.note(ctx);
    end_of_the_round(ctx, outcome)
}
