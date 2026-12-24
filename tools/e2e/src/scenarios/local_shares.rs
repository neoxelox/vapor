//! A local folder on a network share. The machine serves the folder to
//! itself, and the scenario is also another device: it works in the served
//! folder, of which the mounted side gets no word.

use std::path::PathBuf;
use std::time::Duration;

use crate::cli::Cli;
use crate::host::Need;
use crate::scenario::{
    CONVERGE_TIMEOUT, Ctx, Expect, OracleMode, Scenario, conflict_copies, conflict_copy_exists,
    read_string, write_file,
};
use crate::scenarios::disks::trash_entry_of;
use crate::share::{Protocol, Share, Turn};
use crate::wait;
use crate::{Failure, ensure};

pub fn scenarios() -> Vec<Scenario> {
    vec![Scenario {
        id: "S283",
        name: "a-local-folder-on-a-share",
        proves: "with the local folder on a network share, over SMB and over NFS, and the trash on: a file that the cloud removed goes to the trash of the share, and vapor trash restore brings it back to its name and to the cloud; a new version from the cloud lands and leaves no conflict copy; a file and a folder that get another name in the cloud get it on the share; an answer to a conflict puts the chosen version under the name on both sides; and a file that another device saves on the share under the name of a file that comes down at the same moment stays, 10 times, and so does the one that came down; and a file that another device saves under the name of a removed one, while this device remembers that the name is free, stays when vapor trash restore puts the removed one back, which gets a name beside it",
        needs: &[Need::NativeWatcher, Need::Filesystem, Need::Share],
        expect: Expect::Pass,
        run: a_local_folder_on_a_share,
    }]
}

struct OnAShare {
    id: String,
    cloud: PathBuf,
    share: Share,
}

impl OnAShare {
    /// The path on the server, where the other device works.
    fn there(&self, name: &str) -> PathBuf {
        self.share.served.join("local").join(name)
    }

    /// The same path as this device has it.
    fn here(&self, name: &str) -> PathBuf {
        self.share.mounted.join("local").join(name)
    }

    fn cloud(&self, name: &str) -> PathBuf {
        self.cloud.join(name)
    }

    /// `name` has `text` on the share and in the cloud.
    fn both_have(&self, name: &str, text: &str) -> Result<(), Failure> {
        for path in [self.there(name), self.cloud(name)] {
            wait_for(&format!("{} with its text", path.display()), || {
                read_string(&path).is_ok_and(|found| found == text)
            })?;
        }
        Ok(())
    }
}

fn a_local_folder_on_a_share(ctx: &mut Ctx) -> Result<(), Failure> {
    // Dropped after the shares, also when a step fails.
    let turn = Turn::take();
    let mut profiles = Vec::new();
    for (id, protocol) in [("smb", Protocol::Smb), ("nfs", Protocol::Nfs)] {
        profiles.push(OnAShare {
            id: id.to_string(),
            cloud: ctx.sandbox.root.join(format!("cloud-{id}")),
            share: Share::create(&turn, &ctx.sandbox.root, protocol)?,
        });
    }
    let entries: Vec<serde_json::Value> = profiles
        .iter()
        .map(|p| {
            serde_json::json!({
                "id": p.id,
                "localRoot": p.share.mounted.join("local").to_string_lossy(),
                "cloudRoot": p.cloud.to_string_lossy(),
            })
        })
        .collect();
    let cli = ctx.cli();
    cli.config_set("profiles", &serde_json::Value::from(entries).to_string())?;
    for p in &profiles {
        write_file(&p.cloud("removed.txt"), "removed in the cloud\n")?;
        write_file(&p.cloud("changed.txt"), "one\n")?;
        write_file(&p.cloud("clash.txt"), "before\n")?;
        write_file(&p.cloud("docs/in.txt"), "in a folder\n")?;
        write_file(&p.cloud("renamed.txt"), "renamed in the cloud\n")?;
    }
    ctx.start_daemon()?;
    let in_each = |step: &dyn Fn(&OnAShare) -> Result<(), Failure>| -> Result<(), Failure> {
        profiles.iter().try_for_each(|p| {
            step(p).map_err(|failure| Failure::new(format!("{}: {failure}", p.id)))
        })
    };
    let settle = |ctx: &Ctx| in_each(&|p| ctx.settle_profile(&p.id, CONVERGE_TIMEOUT));
    in_each(&|p| {
        p.both_have("removed.txt", "removed in the cloud\n")?;
        p.both_have("changed.txt", "one\n")?;
        p.both_have("clash.txt", "before\n")?;
        p.both_have("docs/in.txt", "in a folder\n")?;
        p.both_have("renamed.txt", "renamed in the cloud\n")
    })?;
    settle(ctx)?;

    // The trash is on the share too, where a Mac has no rename that refuses
    // a taken name.
    in_each(&|p| {
        std::fs::remove_file(p.cloud("removed.txt"))?;
        Ok(())
    })?;
    in_each(&|p| {
        ctx.wait_absent(&p.there("removed.txt"), Duration::from_secs(90))?;
        let entry = trash_entry_of(&cli, &p.id, "device", "removed.txt")
            .ok_or_else(|| Failure::new("the trash lists no removed.txt"))?;
        cli.json(&["trash", "restore", &entry, "--profile", &p.id, "--json"])?;
        p.both_have("removed.txt", "removed in the cloud\n")
    })?;

    in_each(&|p| {
        write_file(&p.cloud("changed.txt"), "two, and longer\n")?;
        p.both_have("changed.txt", "two, and longer\n")
    })?;
    settle(ctx)?;
    in_each(&|p| {
        ensure!(
            !conflict_copy_exists(&p.there(""), "changed"),
            "nobody edited the old version"
        );
        Ok(())
    })?;

    in_each(&|p| {
        std::fs::rename(p.cloud("docs"), p.cloud("papers"))?;
        std::fs::rename(p.cloud("renamed.txt"), p.cloud("papers/moved.txt"))?;
        Ok(())
    })?;
    in_each(&|p| {
        p.both_have("papers/in.txt", "in a folder\n")?;
        p.both_have("papers/moved.txt", "renamed in the cloud\n")?;
        ctx.wait_absent(&p.there("docs"), CONVERGE_TIMEOUT)?;
        ctx.wait_absent(&p.there("renamed.txt"), CONVERGE_TIMEOUT)
    })?;
    settle(ctx)?;

    ctx.allow_warning("Resolved concurrent divergence by keeping both versions");
    ctx.allow_warning("Kept both versions");
    in_each(&|p| answer_a_conflict(ctx, &cli, p))?;
    settle(ctx)?;
    in_each(&|p| two_files_take_one_name(p))?;
    settle(ctx)?;
    in_each(&|p| a_restore_finds_the_name_taken(ctx, &cli, p))?;
    settle(ctx)?;
    in_each(&|p| {
        let blocked = cli.json(&["blocked", "--profile", &p.id, "--json"])?;
        ensure!(
            blocked["blocked"] == 0 && blocked["failed"] == 0,
            "a file cannot sync: {blocked}"
        );
        let oracle = crate::oracle::TreeOracle::new(&crate::oracle::OracleOptions {
            extra_ignore_rules: Vec::new(),
            // The modes on a share are the ones of the server.
            compare_mode: false,
        })?;
        let report = oracle.compare(&p.there(""), &p.cloud)?;
        ensure!(report.is_clean(), "{}", report.summary(10));
        Ok(())
    })?;
    ctx.set_oracle(OracleMode::Skip(
        "profiles use their own roots; compared explicitly above".to_string(),
    ));
    for p in profiles {
        ctx.keep_alive(Box::new(p.share));
    }
    ctx.keep_alive(Box::new(turn));
    Ok(())
}

/// Both sides edit `clash.txt` in a pause, and the user keeps the version
/// that has the name of a copy.
fn answer_a_conflict(ctx: &Ctx, cli: &Cli, p: &OnAShare) -> Result<(), Failure> {
    cli.ok(&["pause", "--profile", &p.id])?;
    write_file(&p.here("clash.txt"), "edited on the share\n")?;
    write_file(&p.cloud("clash.txt"), "edited in the cloud\n")?;
    cli.ok(&["resume", "--profile", &p.id])?;
    let question = |cli: &Cli| -> Option<serde_json::Value> {
        cli.json(&["decisions", "list", "--json"]).ok()?["decisions"]
            .as_array()?
            .iter()
            .find(|decision| {
                decision["kind"] == "conflict"
                    && decision["profileId"] == p.id.as_str()
                    && decision["path"]
                        .as_str()
                        .is_some_and(|path| path.ends_with("clash.txt"))
            })
            .cloned()
    };
    wait_for("the question about clash.txt", || question(cli).is_some())?;
    let question = question(cli).ok_or_else(|| Failure::new("the question went"))?;
    let copy = question["options"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|option| option["key"].as_str())
        .find(|key| key.contains("~conflict-"))
        .ok_or_else(|| Failure::new(format!("no copy to choose: {question}")))?
        .to_string();
    let chosen = read_string(&p.there(&copy))?;
    ctx.settle_profile(&p.id, CONVERGE_TIMEOUT)?;
    let id = question["id"].to_string();
    cli.ok(&[
        "decisions",
        "resolve",
        id.trim_matches('"'),
        "--profile",
        &p.id,
        "--choose",
        &copy,
    ])?;
    p.both_have("clash.txt", &chosen)?;
    ctx.wait_absent(&p.there(&copy), CONVERGE_TIMEOUT)?;
    ctx.wait_absent(&p.cloud(&copy), CONVERGE_TIMEOUT)
}

/// Another device saves files on the share while this one remembers that
/// their names are free, and files with these names come down.
fn two_files_take_one_name(p: &OnAShare) -> Result<(), Failure> {
    const HERE: &str = "saved on the share\n";
    const FROM_THE_CLOUD: &str = "saved in the cloud\n";
    let names: Vec<String> = (1..=10).map(|n| format!("both-{n}")).collect();
    for name in &names {
        let file = format!("{name}.txt");
        ensure!(!p.here(&file).exists(), "{file} is there already");
        write_file(&p.there(&file), HERE)?;
        write_file(&p.cloud(&file), FROM_THE_CLOUD)?;
    }
    for name in &names {
        wait_for(&format!("both files of {name} on both sides"), || {
            [p.there(""), p.cloud.clone()].iter().all(|side| {
                let mut found: Vec<String> = conflict_copies(side, name)
                    .chain([side.join(format!("{name}.txt"))])
                    .filter_map(|path| read_string(&path).ok())
                    .collect();
                found.sort();
                found == [FROM_THE_CLOUD, HERE]
            })
        })?;
    }
    Ok(())
}

/// The cloud removes files, and another device saves new ones on the share
/// under their names. This device removed them itself, so it remembers that
/// the names are free when it puts the old ones back.
fn a_restore_finds_the_name_taken(ctx: &Ctx, cli: &Cli, p: &OnAShare) -> Result<(), Failure> {
    const REMOVED: &str = "removed in the cloud\n";
    const NEW: &str = "a new file of another device\n";
    let names = ["again-1", "again-2", "again-3"];
    let file = |name: &str| format!("{name}.txt");
    for name in names {
        write_file(&p.cloud(&file(name)), REMOVED)?;
    }
    for name in names {
        p.both_have(&file(name), REMOVED)?;
    }
    ctx.settle_profile(&p.id, CONVERGE_TIMEOUT)?;
    for name in names {
        std::fs::remove_file(p.cloud(&file(name)))?;
    }
    for name in names {
        let file = file(name);
        ctx.wait_absent(&p.there(&file), Duration::from_secs(90))?;
        let entry = trash_entry_of(cli, &p.id, "device", &file)
            .ok_or_else(|| Failure::new(format!("the trash lists no {file}")))?;
        ensure!(!p.here(&file).exists(), "{file} is there already");
        write_file(&p.there(&file), NEW)?;
        cli.json(&["trash", "restore", &entry, "--profile", &p.id, "--json"])?;
        ensure!(
            read_string(&p.there(&file))? == NEW,
            "the restore replaced {file}, which another device had just saved"
        );
        let beside = format!("{name}~restored-");
        let is_beside = std::fs::read_dir(p.there(""))?.flatten().any(|entry| {
            entry.file_name().to_string_lossy().starts_with(&beside)
                && read_string(&entry.path()).is_ok_and(|text| text == REMOVED)
        });
        ensure!(is_beside, "{file} did not come back beside the new one");
    }
    // The watcher of this device tells nothing of what another one saves.
    cli.ok(&["reconcile", "--profile", &p.id])?;
    for name in names {
        p.both_have(&file(name), NEW)?;
    }
    Ok(())
}

fn wait_for(what: &str, is_so: impl Fn() -> bool) -> Result<(), Failure> {
    wait::wait_until(CONVERGE_TIMEOUT, what, is_so)
}
