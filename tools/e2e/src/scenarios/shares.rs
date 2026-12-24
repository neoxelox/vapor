//! A cloud folder on a network share that another device writes to as
//! well. The machine serves the folder to itself, and the scenario is the
//! other device: it works in the served folder, of which the mounted side
//! gets no word.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use vapor_shared::constants;

use crate::db::StateDb;
use crate::host::Need;
use crate::scenario::{
    CONVERGE_TIMEOUT, Ctx, Expect, Scenario, conflict_copies, read_string, tree_contains_content,
    write_file,
};
use crate::scenarios::disks::trash_entry_of;
use crate::share::{Protocol, Share, Turn};
use crate::wait;
use crate::{Failure, ensure};

pub fn scenarios() -> Vec<Scenario> {
    vec![Scenario {
        id: "S276",
        name: "share-claims",
        proves: "with the cloud folder on a network share, over SMB and over NFS: a new, a changed, a moved, and a removed file, and a renamed folder, reach the server, and a restore puts the removed one back from the trash there; of a name that this device and another one take at the same moment both files stay, for each of 40 names; a save of another device that keeps the old file as a backup, in the middle of the upload of a save of this device, stays, 3 times; an upload to a name that another device is putting a file at waits with that reason, spends no try, and keeps both files in the end; that wait is no error in the status; the claim that a stopped daemon left goes to the upload that comes next, with no conflict copy, and so does one of another device that is a day old by the server; without an upload it goes at the first look after a start; and a file that is made while the share is away lands when it is back",
        needs: &[Need::NativeWatcher, Need::Filesystem, Need::Share],
        expect: Expect::Pass,
        run: share_claims,
    }]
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
    ctx.allow_warning("Resolved concurrent divergence by keeping both versions");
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
    let start = std::time::Instant::now();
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
