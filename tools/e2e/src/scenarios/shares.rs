//! A cloud folder on a network share that another device writes to as
//! well. The machine serves the folder to itself, and the scenario is the
//! other device: it works in the served folder, of which the mounted side
//! gets no word.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

use vapor_shared::constants;

use crate::db::StateDb;
use crate::host::Need;
use crate::sandbox::Home;
use crate::scenario::{
    CONVERGE_TIMEOUT, Ctx, Expect, Scenario, conflict_copies, read_string, tree_contains_content,
    write_file,
};
use crate::scenarios::disks::trash_entry_of;
use crate::share::{Protocol, Share, Turn};
use crate::wait;
use crate::{Failure, ensure};

pub fn scenarios() -> Vec<Scenario> {
    vec![
        Scenario {
            id: "S275",
            name: "share-two-devices",
            proves: "two devices with a daemon each on one network share, over SMB and over NFS, with no vapor reconcile. Each of the two does all of this, and it reaches the other one within two rounds of looks and a minute: a new file, a save, a save that keeps the old file under another name, a file with another name, a folder with another name in which a file is saved right after, a removed file, and a removed folder. So does a write into a file by a program on the server, in a folder in which nothing else changes. So do two saves of a program on the other device that keeps the file open to write, one of them with the same size. An edit of one file on both devices, before either hears of the other, keeps both versions on both, and nothing of it asks a question. Each device has a mount of its own",
            needs: &[Need::NativeWatcher, Need::Filesystem, Need::Share],
            expect: Expect::Pass,
            run: share_two_devices,
        },
        Scenario {
            id: "S276",
            name: "share-claims",
            proves: "with the cloud folder on a network share, over SMB and over NFS: a new, a changed, a moved, and a removed file, and a renamed folder, reach the server, and a restore puts the removed one back from the trash there; of a name that this device and another one take at the same moment both files stay, for each of 40 names; a save of another device that keeps the old file as a backup, in the middle of the upload of a save of this device, stays, 3 times; an upload to a name that another device is putting a file at waits with that reason, spends no try, and keeps both files in the end; that wait is no error in the status; over SMB an upload over a file that a program on another device has locked waits with that reason, spends no try, and lands after the close; the claim that a stopped daemon left goes to the upload that comes next, with no conflict copy, and so does one of another device that is a day old by the server; without an upload it goes at the first look after a start; a file that is made while the share is away lands when it is back; and the look that decides what an upload replaces sees at once an edit, a new file over the old one, and a new file after a backup of the old one, and the one that decides what is gone sees a file at a name that was free, also in a folder that took the place of another one, 12 times each",
            needs: &[Need::NativeWatcher, Need::Filesystem, Need::Share],
            expect: Expect::Pass,
            run: share_claims,
        },
        Scenario {
            id: "S298",
            name: "share-with-many-files",
            proves: "two devices with a daemon each keep their cloud folder on one network share, over SMB and over NFS, with 100 files in it. The folder is listed again and again while the daemons check their roots three times, because a Mac then forgets a name in it on SMB. Then each device edits files. Each edit reaches the other device, no daemon takes the cloud folder for lost, and both keep their sync index",
            needs: &[Need::NativeWatcher, Need::Filesystem, Need::Share],
            expect: Expect::Pass,
            run: share_with_many_files,
        },
    ]
}

/// Two rounds of looks, and one minute for the time in which a file has to
/// stay the same, for the walk of a folder, and for the transfer. Each step
/// has it one time for all that it waits for.
const HEARD: Duration = Duration::from_secs(2 * constants::provider::SHARE_LOOKS_SECONDS + 60);

/// One share, and the folder that each of the two devices has of it.
struct Pair {
    id: String,
    share: Share,
    /// The share as the second device has it.
    of_the_second: PathBuf,
    first: PathBuf,
    second: PathBuf,
}

impl Pair {
    /// Each device does the same things, in a folder of its own.
    fn devices(&self) -> [(&'static str, &Path); 2] {
        [("first", &self.first), ("second", &self.second)]
    }

    fn on_both(
        &self,
        until: Instant,
        what: &str,
        is_so: impl Fn(&Path) -> bool,
    ) -> Result<(), Failure> {
        for (device, local) in self.devices() {
            let what = format!("{}: {what} on the {device} device", self.id);
            let left = until.saturating_duration_since(Instant::now());
            wait::wait_until(left, &what, || is_so(local))?;
        }
        Ok(())
    }

    fn text_on_both(&self, until: Instant, name: &str, text: &str) -> Result<(), Failure> {
        self.on_both(until, &format!("{name} with {text:?}"), |local| {
            read_string(&local.join(name)).is_ok_and(|there| there == text)
        })
    }

    fn gone_on_both(&self, until: Instant, name: &str) -> Result<(), Failure> {
        self.on_both(until, &format!("no {name}"), |local| {
            !local.join(name).exists()
        })
    }
}

/// Writes `text` over the start of the file, which stays open.
fn save_in_place(mut file: &fs::File, text: &[u8]) -> Result<(), Failure> {
    use std::io::{Seek, Write};
    file.rewind()?;
    file.write_all(text)?;
    Ok(file.sync_all()?)
}

/// Two devices with one cloud folder on each share, a mount for each of them,
/// and a profile for each share. No daemon runs yet.
fn two_devices(ctx: &Ctx, turn: &Turn, other: &Home) -> Result<Vec<Pair>, Failure> {
    let mut pairs = Vec::new();
    let (mut firsts, mut seconds) = (Vec::new(), Vec::new());
    for (id, protocol) in [("smb", Protocol::Smb), ("nfs", Protocol::Nfs)] {
        let mut share = Share::create(turn, &ctx.sandbox.root, protocol)?;
        let of_the_second = share.for_a_second_device()?;
        let pair = Pair {
            id: id.to_string(),
            first: ctx.sandbox.root.join(format!("first-{id}")),
            second: ctx.sandbox.root.join(format!("second-{id}")),
            of_the_second,
            share,
        };
        let entry = |local: &Path, cloud: &Path| {
            serde_json::json!({
                "id": id,
                "localRoot": local.to_string_lossy(),
                "cloudRoot": cloud.join("cloud").to_string_lossy(),
            })
        };
        firsts.push(entry(&pair.first, &pair.share.mounted));
        seconds.push(entry(&pair.second, &pair.of_the_second));
        pairs.push(pair);
    }
    ctx.cli()
        .config_set("profiles", &serde_json::Value::from(firsts).to_string())?;
    ctx.cli_for(other)
        .config_set("profiles", &serde_json::Value::from(seconds).to_string())?;
    Ok(pairs)
}

fn share_two_devices(ctx: &mut Ctx) -> Result<(), Failure> {
    // Dropped after the shares, also when a step fails.
    let turn = Turn::take();
    let other = ctx.new_home("second")?;
    let pairs = two_devices(ctx, &turn, &other)?;
    ctx.start_daemon()?;
    const FILES: [&str; 8] = [
        "held.txt",
        "swapped.txt",
        "saved.txt",
        "replaced.txt",
        "removed.txt",
        "still/in.txt",
        "trip/sub/photo.txt",
        "old/x.txt",
    ];
    for pair in &pairs {
        for (device, _) in pair.devices() {
            for name in FILES {
                write_file(&pair.first.join(device).join(name), format!("{name}\n"))?;
            }
        }
        write_file(&pair.first.join("both.txt"), "of the start\n")?;
        for name in ["first/old/x.txt", "second/old/x.txt", "both.txt"] {
            ctx.wait_exists(
                &pair.share.served.join("cloud").join(name),
                CONVERGE_TIMEOUT,
            )?;
        }
    }
    ctx.start_daemon_in(&other, ctx.paths.daemon_kind, true)?;
    let until = Instant::now() + HEARD;
    for pair in &pairs {
        for (device, _) in pair.devices() {
            for name in FILES {
                pair.text_on_both(until, &format!("{device}/{name}"), &format!("{name}\n"))?;
            }
        }
        pair.text_on_both(until, "both.txt", "of the start\n")?;
    }

    // Each device does all of it, on both shares, before the first wait. The
    // file in the renamed folder is saved again right after that.
    for pair in &pairs {
        for (device, local) in pair.devices() {
            let own = local.join(device);
            write_file(&own.join("saved.txt"), "saved again\n")?;
            fs::rename(own.join("replaced.txt"), own.join("before.txt"))?;
            write_file(&own.join("replaced.txt"), "a new file at the name\n")?;
            fs::remove_file(own.join("removed.txt"))?;
            write_file(&own.join("docs/new.txt"), "new\n")?;
            fs::rename(own.join("trip"), own.join("journey"))?;
            write_file(&own.join("journey/sub/photo.txt"), "a better photo\n")?;
        }
    }
    // A program on the other device saves two files, one in its place and one
    // under a new name, and keeps both open to write, as an office program
    // does with a document.
    let mut kept_open = Vec::new();
    for pair in &pairs {
        for (device, elsewhere) in [
            ("first", &pair.of_the_second),
            ("second", &pair.share.mounted),
        ] {
            let there = elsewhere.join("cloud").join(device);
            wait_for("the files on the other device", || {
                there.join("held.txt").exists()
            })?;
            let mut to_write = fs::File::options();
            to_write.read(true).write(true);
            let held = to_write.open(there.join("held.txt"))?;
            save_in_place(&held, b"a longer text\n")?;
            let staged = there.join(format!("{}theirs", constants::provider::TEMP_FILE_PREFIX));
            let swapped = to_write.create_new(true).open(&staged)?;
            save_in_place(&swapped, b"another file\n")?;
            fs::rename(&staged, there.join("swapped.txt"))?;
            kept_open.push((held, swapped));
        }
    }
    let until = Instant::now() + HEARD;
    for pair in &pairs {
        for (device, _) in pair.devices() {
            for (name, text) in [
                ("saved.txt", "saved again\n"),
                ("replaced.txt", "a new file at the name\n"),
                ("before.txt", "replaced.txt\n"),
                ("docs/new.txt", "new\n"),
                ("journey/sub/photo.txt", "a better photo\n"),
                ("held.txt", "a longer text\n"),
                ("swapped.txt", "another file\n"),
            ] {
                pair.text_on_both(until, &format!("{device}/{name}"), text)?;
            }
            for name in ["removed.txt", "trip"] {
                pair.gone_on_both(until, &format!("{device}/{name}"))?;
            }
        }
    }
    // The program saves again, and the size stays.
    for (held, swapped) in &kept_open {
        save_in_place(held, b"A LONGER TEXT\n")?;
        save_in_place(swapped, b"ANOTHER FILE\n")?;
    }
    for pair in &pairs {
        for (device, local) in pair.devices() {
            let own = local.join(device);
            fs::rename(own.join("docs/new.txt"), own.join("docs/named.txt"))?;
            fs::remove_dir_all(own.join("old"))?;
            // A program on the server writes into the file that is there.
            // Nothing else changes in the folder, so its time says nothing.
            use std::io::Write;
            let there = pair.share.served.join("cloud").join(device);
            fs::File::options()
                .append(true)
                .open(there.join("still/in.txt"))?
                .write_all(b"and a line of the server\n")?;
        }
    }
    let until = Instant::now() + HEARD;
    for pair in &pairs {
        for (device, _) in pair.devices() {
            for (name, text) in [
                ("docs/named.txt", "new\n"),
                ("held.txt", "A LONGER TEXT\n"),
                ("swapped.txt", "ANOTHER FILE\n"),
            ] {
                pair.text_on_both(until, &format!("{device}/{name}"), text)?;
            }
            pair.text_on_both(
                until,
                &format!("{device}/still/in.txt"),
                "still/in.txt\nand a line of the server\n",
            )?;
            for name in ["docs/new.txt", "old"] {
                pair.gone_on_both(until, &format!("{device}/{name}"))?;
            }
        }
    }

    drop(kept_open);

    // Both devices save one file before either hears of the other. The second
    // one saves when the server has the first version. That leaves out two
    // versions that reach the server within one round trip: the later one
    // replaces the other there, because a share has no exchange of two files.
    for pair in &pairs {
        for local in [&pair.first, &pair.second] {
            two_versions_meet_at(ctx, &local.join("both.txt"));
        }
    }
    for pair in &pairs {
        write_file(&pair.first.join("both.txt"), "the edit of the first\n")?;
        let there = pair.share.served.join("cloud/both.txt");
        wait_for("the edit of the first device on the server", || {
            read_string(&there).is_ok_and(|text| text == "the edit of the first\n")
        })?;
        write_file(&pair.second.join("both.txt"), "an edit of the second\n")?;
    }
    let until = Instant::now() + HEARD;
    for pair in &pairs {
        for text in ["the edit of the first\n", "an edit of the second\n"] {
            pair.on_both(until, &format!("{text:?}"), |local| {
                tree_contains_content(local, text.as_bytes())
            })?;
        }
    }
    for pair in &pairs {
        for home in [&ctx.primary.clone(), &other] {
            let decisions = ctx.cli_for(home).json(&["decisions", "list", "--json"])?;
            let asked = decisions["decisions"].as_array().is_some_and(|all| {
                all.iter()
                    .any(|decision| decision["kind"] != constants::decision::KIND_CONFLICT)
            });
            ensure!(!asked, "a question that nobody needs: {decisions}");
        }
        let cloud = pair.share.served.join("cloud");
        for local in [&pair.first, &pair.second] {
            wait::wait_until(HEARD, "the two sides to be the same", || {
                compare(local, &cloud).is_ok()
            })
            .map_err(|_| match compare(local, &cloud) {
                Err(difference) => difference,
                Ok(()) => Failure::new("the two sides became the same too late"),
            })?;
        }
    }
    ctx.set_oracle(crate::scenario::OracleMode::Skip(
        "profiles use their own roots; compared explicitly above".to_string(),
    ));
    for pair in pairs {
        ctx.keep_alive(Box::new(pair.share));
    }
    ctx.keep_alive(Box::new(turn));
    Ok(())
}

/// On SMB, a `stat` of the root marker in capitals says "nothing there" after
/// a listing of a folder with 60 files or more, until the folder changes.
/// With 10 files it does not. So the folder is listed again and again while
/// the daemons check their roots.
fn share_with_many_files(ctx: &mut Ctx) -> Result<(), Failure> {
    const FILES: usize = 100;
    // Dropped after the shares, also when a step fails.
    let turn = Turn::take();
    let other = ctx.new_home("second")?;
    let pairs = two_devices(ctx, &turn, &other)?;
    let name = |n: usize| format!("file-{n:03}.txt");
    ctx.start_daemon()?;
    for pair in &pairs {
        for n in 0..FILES {
            write_file(&pair.first.join(name(n)), "of the start\n")?;
        }
    }
    ctx.start_daemon_in(&other, ctx.paths.daemon_kind, true)?;
    let until = Instant::now() + HEARD;
    for pair in &pairs {
        for n in 0..FILES {
            pair.text_on_both(until, &name(n), "of the start\n")?;
        }
    }
    let mounts = pairs.iter().flat_map(|pair| {
        [&pair.share.mounted, &pair.of_the_second].map(|mount| (&pair.id, mount.join("cloud")))
    });
    let mounts: Vec<_> = mounts.collect();
    let mut forgot = BTreeSet::new();
    let check = Duration::from_secs(constants::engine::ROOT_CHECK_INTERVAL_SECONDS);
    let until = Instant::now() + 3 * check;
    while Instant::now() < until {
        for (id, cloud) in &mounts {
            let listed = fs::read_dir(cloud)?.count();
            ensure!(listed > FILES, "{id}: a listing has {listed} names");
            let in_capitals = cloud.join(constants::provider::ROOT_MARKER_IN_CAPITALS);
            if fs::symlink_metadata(in_capitals).is_err() {
                forgot.insert(*id);
            }
        }
        std::thread::sleep(Duration::from_secs(1));
    }
    ctx.note(format!(
        "a stat missed the marker in capitals on: {forgot:?}"
    ));
    // Each device edits files of its own.
    for pair in &pairs {
        for (at, (device, local)) in pair.devices().into_iter().enumerate() {
            for n in (at..FILES).step_by(10) {
                write_file(&local.join(name(n)), format!("{device}\n"))?;
            }
        }
    }
    let until = Instant::now() + HEARD;
    for pair in &pairs {
        for (at, (device, _)) in pair.devices().into_iter().enumerate() {
            for n in (at..FILES).step_by(10) {
                pair.text_on_both(until, &name(n), &format!("{device}\n"))?;
            }
        }
    }
    for home in [&ctx.primary.clone(), &other] {
        let log = read_string(&home.daemon_log())?;
        for line in [
            "Cloud root became unavailable",
            "dropped the sync index",
            "Re-baselining the remote changes feed after the sync root recovery",
        ] {
            let count = log.matches(line).count();
            ensure!(count == 0, "{count} times in the log: {line}");
        }
        for pair in &pairs {
            let rows = StateDb::at(&home.profile_state_db(&pair.id)).sync_index_count();
            ensure!(
                rows == Some(FILES as i64),
                "{}: the index holds {rows:?} of {FILES} files",
                pair.id
            );
        }
    }
    ctx.set_oracle(crate::scenario::OracleMode::Skip(
        "profiles use their own roots; each file is compared above".to_string(),
    ));
    for pair in pairs {
        ctx.keep_alive(Box::new(pair.share));
    }
    ctx.keep_alive(Box::new(turn));
    Ok(())
}

struct OnAShare {
    id: String,
    local: PathBuf,
    share: Share,
}

impl OnAShare {
    /// The path on the server, where the other device works.
    fn there(&self, name: &str) -> PathBuf {
        self.share.served.join("cloud").join(name)
    }

    fn here(&self, name: &str) -> PathBuf {
        self.local.join(name)
    }
}

/// An upload of this size is on its way for long enough to do something in
/// the middle of it, and not for long: a guest sends 4 MB in a second.
const LARGE: usize = 4 * 1024 * 1024;

fn kept(n: usize) -> String {
    format!("kept-{n}/file.txt")
}

/// The text of a claim of the device `device`, 16 hex digits.
fn claim_of(device: &str) -> String {
    format!(
        "{}{device}0123456789abcdef\n",
        constants::provider::NAME_CLAIM_TEXT
    )
}

/// The looks that decide what an upload replaces, and what is gone, see at
/// once what another device did, on the mounted side of `share`. Each round reads the file
/// first, so the system has an answer in its memory that is old then.
fn a_look_asks_the_server(share: &Share) -> Result<(), Failure> {
    use vapor_platform::fs_ops::{Asked, OpenFolder};
    const ROUNDS: usize = 12;
    let there = share.served.join("looks");
    fs::create_dir(&there)?;
    for how in [
        "an edit in it",
        "a backup and a new file",
        "a new file over it",
    ] {
        let mut missed = Vec::new();
        for n in 0..ROUNDS {
            let name = format!("{}-{n}.txt", how.replace(' ', "-"));
            let (file, aside) = (there.join(&name), there.join(format!("{name}.aside")));
            write_file(&file, "first")?;
            let mounted = share.mounted.join("looks").join(&name);
            wait_for("the file on the mounted side", || mounted.exists())?;
            read_string(&mounted)?;
            match how {
                "an edit in it" => {
                    use std::io::Write;
                    let mut open = fs::File::options().append(true).open(&file)?;
                    open.write_all(b" and more")?;
                }
                "a backup and a new file" => {
                    fs::rename(&file, &aside)?;
                    write_file(&file, "a new file")?;
                }
                _ => {
                    write_file(&aside, "a new file")?;
                    fs::rename(&aside, &file)?;
                }
            }
            let open = OpenFolder::open(&share.mounted)?;
            let (_, seen) = open.look_at_file(&Path::new("looks").join(&name))?;
            if seen.len() == "first".len() as u64 {
                missed.push(n);
            }
        }
        ensure!(
            missed.is_empty(),
            "a look did not see {how} in the rounds {missed:?} of {ROUNDS}"
        );
    }
    // A name that this side asked for while it was free. A look that still
    // says so would take a file of the user off this device.
    // The same in a folder that takes the place of another one meanwhile.
    let mut missed = Vec::new();
    for n in 0..2 * ROUNDS {
        let folder = there.join(format!("in-{n}"));
        fs::create_dir(&folder)?;
        let name = format!("in-{n}/free.txt");
        ensure!(
            !share.mounted.join("looks").join(&name).exists(),
            "{name} is there before it was made"
        );
        if n % 2 == 1 {
            fs::rename(&folder, there.join(format!("before-{n}")))?;
            fs::create_dir(&folder)?;
        }
        write_file(&there.join(&name), "a file")?;
        let open = OpenFolder::open(&share.mounted)?;
        let name = Path::new("looks").join(&name);
        if open.look_at(&name, &mut Asked::default()).is_err() {
            missed.push(n);
        }
    }
    ensure!(
        missed.is_empty(),
        "a look did not see a file at a name that was free in the rounds {missed:?} of {}",
        2 * ROUNDS
    );
    Ok(fs::remove_dir_all(&there)?)
}

/// Lets the log say that `file` has two versions. The upload of this device
/// finds the one of the other device, or a round of looks brings it down before
/// the upload is tried again. Both ways keep both versions, each with a line of
/// its own.
fn two_versions_meet_at(ctx: &mut Ctx, file: &Path) {
    for line in [
        "Resolved concurrent divergence by keeping both versions.",
        "Kept both versions on download-apply (local edit diverged from the incoming payload).",
    ] {
        ctx.allow_warning(&format!("{line} canonical={}", file.display()));
    }
}

fn share_claims(ctx: &mut Ctx) -> Result<(), Failure> {
    // Dropped after the shares, also when a step fails.
    let turn = Turn::take();
    let mut profiles = Vec::new();
    for (id, protocol) in [("smb", Protocol::Smb), ("nfs", Protocol::Nfs)] {
        profiles.push(OnAShare {
            id: id.to_string(),
            local: ctx.sandbox.root.join(format!("local-{id}")),
            share: Share::create(&turn, &ctx.sandbox.root, protocol)?,
        });
    }
    for p in &profiles {
        a_look_asks_the_server(&p.share)
            .map_err(|failure| Failure::new(format!("{}: {failure}", p.id)))?;
    }
    let entries: Vec<serde_json::Value> = profiles
        .iter()
        .map(|p| {
            serde_json::json!({
                "id": p.id,
                "localRoot": p.local.to_string_lossy(),
                "cloudRoot": p.share.mounted.join("cloud").to_string_lossy(),
            })
        })
        .collect();
    let cli = ctx.cli();
    cli.config_set("profiles", &serde_json::Value::from(entries).to_string())?;
    let first = ctx.start_daemon()?;
    let in_each = |step: &dyn Fn(&OnAShare) -> Result<(), Failure>| -> Result<(), Failure> {
        profiles.iter().try_for_each(|p| {
            step(p).map_err(|failure| Failure::new(format!("{}: {failure}", p.id)))
        })
    };
    let settle = |ctx: &Ctx| in_each(&|p| ctx.settle_profile(&p.id, CONVERGE_TIMEOUT));
    let text_there = |p: &OnAShare, name: &str, text: &str| {
        wait_for(&format!("{name} on the server"), || {
            read_string(&p.there(name)).is_ok_and(|there| there == text)
        })
    };

    // What this device does reaches the server.
    in_each(&|p| {
        write_file(&p.here("changed.txt"), "one\n")?;
        write_file(&p.here("removed.txt"), "removed here\n")?;
        write_file(&p.here("docs/in.txt"), "in a folder\n")
    })?;
    in_each(&|p| {
        text_there(p, "changed.txt", "one\n")?;
        text_there(p, "removed.txt", "removed here\n")?;
        text_there(p, "docs/in.txt", "in a folder\n")
    })?;
    settle(ctx)?;
    in_each(&|p| {
        write_file(&p.here("changed.txt"), "two, and longer\n")?;
        fs::rename(p.here("docs"), p.here("papers"))?;
        fs::remove_file(p.here("removed.txt"))?;
        Ok(())
    })?;
    in_each(&|p| {
        text_there(p, "changed.txt", "two, and longer\n")?;
        text_there(p, "papers/in.txt", "in a folder\n")?;
        ctx.wait_absent(&p.there("docs"), CONVERGE_TIMEOUT)?;
        ctx.wait_absent(&p.there("removed.txt"), CONVERGE_TIMEOUT)
    })?;
    settle(ctx)?;
    in_each(&|p| {
        fs::rename(p.here("changed.txt"), p.here("papers/moved.txt"))?;
        let entry = trash_entry_of(&cli, &p.id, "cloud", "removed.txt")
            .ok_or_else(|| Failure::new("the trash on the server lists no removed.txt"))?;
        cli.json(&[
            "trash",
            "restore",
            &entry,
            "--profile",
            &p.id,
            "--location",
            "cloud",
            "--json",
        ])?;
        text_there(p, "papers/moved.txt", "two, and longer\n")?;
        text_there(p, "removed.txt", "removed here\n")
    })?;
    settle(ctx)?;

    // The other device is in the middle of putting a file there.
    let theirs = claim_of("fedcba9876543210");
    in_each(&|p| {
        write_file(&p.there("claimed.txt"), &theirs)?;
        write_file(&p.here("claimed.txt"), "of this device\n")
    })?;
    in_each(&|p| {
        wait_for("the upload to wait with its reason", || {
            StateDb::at(&ctx.primary.profile_state_db(&p.id))
                .rows("SELECT last_error FROM queue_intents WHERE kind = 'upload' AND attempt_count = 0")
                .iter()
                .any(|why| why.contains("another device puts a file"))
        })
    })?;
    let status = cli
        .status()
        .ok_or_else(|| Failure::new("the daemon gives no status"))?;
    ensure!(
        status.profiles.iter().all(|p| p.run.state != "error"),
        "the wait reads as an error: {:?}",
        status.profiles
    );
    in_each(&|p| {
        ensure!(
            read_string(&p.there("claimed.txt"))? == theirs,
            "the claim of the other device was replaced"
        );
        ensure!(
            read_string(&p.here("claimed.txt"))? == "of this device\n",
            "the claim came down"
        );
        let staged = p.there(&format!("{}theirs", constants::provider::TEMP_FILE_PREFIX));
        write_file(&staged, "of the other device\n")?;
        fs::rename(&staged, p.there("claimed.txt"))?;
        Ok(())
    })?;
    in_each(&|p| {
        wait_for("both files of claimed.txt on both sides", || {
            [&p.local, &p.there("")].iter().all(|root| {
                tree_contains_content(root, b"of this device\n")
                    && tree_contains_content(root, b"of the other device\n")
            })
        })
    })?;
    settle(ctx)?;

    // A program on another device has the file open, and lets nobody write.
    // NFS tells no other device of that.
    let smb = &profiles[0];
    write_file(&smb.here("held.txt"), "one\n")?;
    text_there(smb, "held.txt", "one\n")?;
    settle(ctx)?;
    let held = fs::File::options()
        .append(true)
        .open(smb.there("held.txt"))?;
    held.lock()?;
    write_file(&smb.here("held.txt"), "two, and longer\n")?;
    wait_for("the upload to wait for the file that is open", || {
        StateDb::at(&ctx.primary.profile_state_db(&smb.id))
            .rows(
                "SELECT last_error FROM queue_intents WHERE kind = 'upload' AND attempt_count = 0",
            )
            .iter()
            .any(|why| why.contains("open in the cloud folder"))
    })?;
    ensure!(
        read_string(&smb.there("held.txt"))? == "one\n",
        "the upload replaced a file that is open"
    );
    drop(held);
    text_there(smb, "held.txt", "two, and longer\n")?;
    settle(ctx)?;

    // Two claims whose tries are over, and an upload that comes before any
    // scan looks at them: one of this device, and one of another device that
    // stopped a day ago.
    let device = vapor_shared::runtime_paths::volume_trash_scope(
        &cli.config_get(constants::config::KEY_DEVICE_ID)?,
    )
    .ok_or_else(|| Failure::new("vapor.json holds no device id"))?;
    let a_day_old = |path: &Path| -> Result<(), Failure> {
        write_file(path, &theirs)?;
        let made = SystemTime::now() - Duration::from_secs(25 * 60 * 60);
        let file = fs::File::options().append(true).open(path)?;
        Ok(file.set_modified(made)?)
    };
    in_each(&|p| {
        write_file(&p.there("own.txt"), claim_of(&device))?;
        a_day_old(&p.there("over.txt"))?;
        write_file(&p.here("own.txt"), "in the place of the first\n")?;
        write_file(&p.here("over.txt"), "in the place of the second\n")
    })?;
    in_each(&|p| {
        text_there(p, "own.txt", "in the place of the first\n")?;
        text_there(p, "over.txt", "in the place of the second\n")
    })?;
    settle(ctx)?;
    in_each(&|p| {
        for root in [&p.local, &p.there("")] {
            for name in ["own", "over"] {
                ensure!(
                    conflict_copies(root, name).next().is_none(),
                    "{name}.txt lost its name to a claim in {}",
                    root.display()
                );
            }
        }
        Ok(())
    })?;

    // Both devices take the same names at the same time. The other one waits
    // for the first upload of this one, and then takes the names from the
    // other end: they meet in the middle, on a slow machine too.
    const RACES: usize = 40;
    let first_there = std::thread::scope(|scope| -> Result<Vec<usize>, Failure> {
        for n in 0..RACES {
            in_each(&|p| write_file(&p.here(&format!("race-{n}.txt")), format!("here {n}\n")))?;
        }
        let others: Vec<_> = profiles
            .iter()
            .map(|p| {
                scope.spawn(move || -> Result<usize, Failure> {
                    at_once_when("the first upload of the race", || {
                        (0..RACES).any(|n| p.there(&format!("race-{n}.txt")).exists())
                    })?;
                    let mut first = 0;
                    for n in (0..RACES).rev() {
                        let name = p.there(&format!("race-{n}.txt"));
                        if let Ok(mut file) = fs::File::create_new(&name) {
                            use std::io::Write;
                            file.write_all(format!("there {n}\n").as_bytes())?;
                            first += 1;
                        } else {
                            write_file(&p.there(&format!("late-{n}.txt")), format!("there {n}\n"))?;
                        }
                        // About as fast as this device lands its files.
                        std::thread::sleep(Duration::from_millis(25));
                    }
                    Ok(first)
                })
            })
            .collect();
        others
            .into_iter()
            .map(|other| other.join().expect("the other device"))
            .collect()
    })?;
    ctx.note(format!(
        "of {RACES} names the other device had {first_there:?} first"
    ));
    ensure!(
        first_there.iter().all(|first| (1..RACES).contains(first)),
        "the two devices did not meet: {first_there:?} of {RACES}"
    );
    settle(ctx)?;
    cli.ok(&["reconcile"])?;
    in_each(&|p| {
        for n in 0..RACES {
            for text in [format!("here {n}\n"), format!("there {n}\n")] {
                wait_for(&format!("{text:?} on both sides"), || {
                    [&p.local, &p.there("")]
                        .iter()
                        .all(|root| tree_contains_content(root, text.as_bytes()))
                })?;
            }
        }
        Ok(())
    })?;
    for p in &profiles {
        two_versions_meet_at(ctx, &p.here("claimed.txt"));
        for n in 0..RACES {
            two_versions_meet_at(ctx, &p.here(&format!("race-{n}.txt")));
        }
        for n in 0..SAVES {
            two_versions_meet_at(ctx, &p.here(&kept(n)));
        }
    }
    settle(ctx)?;

    // While the upload of a save of this device is on its way, another device
    // saves the file as an editor that keeps a backup does. This device has
    // looked at the file by then, so only its last look can find that. A
    // client that does not ask the server takes the backup for the file.
    const SAVES: usize = 3;
    let large = |what: &str, n: usize| format!("{what} {n}\n{}", "x".repeat(LARGE));
    in_each(&|p| (0..SAVES).try_for_each(|n| write_file(&p.here(&kept(n)), large("base", n))))?;
    in_each(&|p| (0..SAVES).try_for_each(|n| text_there(p, &kept(n), &large("base", n))))?;
    settle(ctx)?;
    in_each(&|p| {
        (0..SAVES).try_for_each(|n| {
            write_file(&p.here(&kept(n)), large("edit", n))?;
            let there = p.there(&format!("kept-{n}"));
            at_once_when("the staged file of the upload", || {
                fs::read_dir(&there).is_ok_and(|entries| {
                    entries.flatten().any(|entry| {
                        let name = entry.file_name();
                        name.to_string_lossy()
                            .starts_with(constants::provider::TEMP_FILE_PREFIX)
                    })
                })
            })?;
            fs::rename(p.there(&kept(n)), there.join("before.txt"))?;
            write_file(&p.there(&kept(n)), large("save", n))
        })
    })?;
    settle(ctx)?;
    cli.ok(&["reconcile"])?;
    in_each(&|p| {
        for n in 0..SAVES {
            for what in ["save", "edit", "base"] {
                wait_for(&format!("the {what} {n} on both sides"), || {
                    [&p.local, &p.there("")]
                        .iter()
                        .all(|root| tree_contains_content(root, large(what, n).as_bytes()))
                })?;
            }
        }
        Ok(())
    })?;
    settle(ctx)?;

    // A daemon that stopped after its claim, and before its file.
    ctx.stop_daemon(first)?;
    in_each(&|p| {
        write_file(&p.there("stopped.txt"), claim_of(&device))?;
        write_file(&p.here("stopped.txt"), "after the stop\n")?;
        a_day_old(&p.there("dead.txt"))?;
        write_file(&p.here("dead.txt"), "after a day\n")?;
        a_day_old(&p.there("papers/left.txt"))
    })?;
    ctx.start_daemon()?;
    in_each(&|p| {
        text_there(p, "stopped.txt", "after the stop\n")?;
        text_there(p, "dead.txt", "after a day\n")?;
        ctx.wait_absent(&p.there("papers/left.txt"), CONVERGE_TIMEOUT)
    })?;
    settle(ctx)?;

    // The share leaves, and comes back.
    ctx.allow_warning("Sync root is missing");
    in_each(&|p| {
        p.share.leave()?;
        write_file(&p.here("late.txt"), "made while the share was away\n")
    })?;
    wait::hold_for(
        Duration::from_secs(5),
        "nothing lands in the folder under the share",
        || {
            profiles
                .iter()
                .all(|p| !p.share.mounted.join("cloud").exists())
        },
    )?;
    in_each(&|p| p.share.mount())?;
    in_each(&|p| text_there(p, "late.txt", "made while the share was away\n"))?;
    settle(ctx)?;

    in_each(&|p| {
        let blocked = cli.json(&["blocked", "--profile", &p.id, "--json"])?;
        ensure!(
            blocked["blocked"] == 0 && blocked["failed"] == 0,
            "a file cannot sync: {blocked}"
        );
        ensure!(
            !tree_contains_content(&p.local, constants::provider::NAME_CLAIM_TEXT.as_bytes()),
            "a claim came down"
        );
        compare(&p.local, &p.there(""))
    })?;
    ctx.set_oracle(crate::scenario::OracleMode::Skip(
        "profiles use their own roots; compared explicitly above".to_string(),
    ));
    for p in profiles {
        ctx.keep_alive(Box::new(p.share));
    }
    ctx.keep_alive(Box::new(turn));
    Ok(())
}

/// Waits for a moment that is over soon: it looks each millisecond.
fn at_once_when(what: &str, is_so: impl Fn() -> bool) -> Result<(), Failure> {
    let start = Instant::now();
    while !is_so() {
        ensure!(
            start.elapsed() < CONVERGE_TIMEOUT,
            "timed out waiting for: {what}"
        );
        std::thread::sleep(Duration::from_millis(1));
    }
    Ok(())
}

fn wait_for(what: &str, is_so: impl Fn() -> bool) -> Result<(), Failure> {
    wait::wait_until(CONVERGE_TIMEOUT, what, is_so)
}

/// The two sides hold the same files. The modes on a share are the ones of
/// the server.
fn compare(local: &Path, cloud: &Path) -> Result<(), Failure> {
    let oracle = crate::oracle::TreeOracle::new(&crate::oracle::OracleOptions {
        extra_ignore_rules: Vec::new(),
        compare_mode: false,
    })?;
    let report = oracle.compare(local, cloud)?;
    ensure!(report.is_clean(), "{}", report.summary(10));
    Ok(())
}
