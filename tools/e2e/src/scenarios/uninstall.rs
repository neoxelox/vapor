//! `vapor uninstall` on one runtime directory. The removal of the whole
//! install reaches the app, the preferences, and the login keychain of
//! an account, so it runs in a Tier VM guest and never here: every
//! command of this file names the runtime directory of its sandbox.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use serde_json::Value;
use vapor_shared::constants;
use vapor_shared::constants::uninstall as words;

use crate::cli::Cli;
use crate::diskimage::{DiskImage, ImageFs};
use crate::host::Need;
use crate::sandbox::Home;
use crate::scenario::{CONVERGE_TIMEOUT, Ctx, Expect, SIGN_IN_LIMIT, Scenario, write_file};
use crate::{Failure, ensure};

pub fn scenarios() -> Vec<Scenario> {
    vec![
        Scenario {
            id: "S202",
            name: "uninstall-removes-one-directory",
            proves: "vapor uninstall with a runtime directory of its own is refused while a daemon runs on it, with the code daemon-by-hand and nothing removed; after the stop it removes the settings, the state, the logs, and the sign-ins of that directory; the local folder, the cloud folder with the trash in it, the trash of this device, and the sign-in of another runtime directory stay, and the report names them; a second run finds nothing to remove and ends with exit code 0",
            needs: &[Need::NativeWatcher, Need::Filesystem, Need::SecretStore],
            expect: Expect::Pass,
            run: removes_one_directory,
        },
        Scenario {
            id: "S203",
            name: "uninstall-refusal-changes-nothing",
            proves: "vapor uninstall --dry-run names each step and what stays, and changes no file and no sign-in; with no answer to its question it is refused with the code needs-confirmation, and with a secret store that does not answer with the code look-failed, each with exit code 1 and nothing changed",
            needs: &[Need::NativeWatcher, Need::Filesystem, Need::SecretStore],
            expect: Expect::Pass,
            run: refusal_changes_nothing,
        },
        Scenario {
            id: "S204",
            name: "uninstall-empties-the-trash",
            proves: "vapor uninstall --empty-trash removes the trash of this install on the disk of the local folder, and then the whole runtime directory; the trash of another install on that disk, the trash of the cloud folder, and both synced folders stay; with the disk away the command names the trash that it cannot read",
            needs: &[
                Need::NativeWatcher,
                Need::Filesystem,
                Need::SecretStore,
                Need::DiskImage,
            ],
            expect: Expect::Pass,
            run: empties_the_trash,
        },
    ]
}

/// Every entry under a folder, with what would show a change of it.
type Tree = BTreeMap<PathBuf, (Option<Vec<u8>>, Option<SystemTime>)>;

fn tree(root: &Path) -> Result<Tree, Failure> {
    let mut found = Tree::new();
    let mut pending = vec![root.to_path_buf()];
    while let Some(folder) = pending.pop() {
        for entry in fs::read_dir(&folder)? {
            let path = entry?.path();
            let metadata = fs::symlink_metadata(&path)?;
            let bytes = if metadata.is_file() {
                Some(fs::read(&path)?)
            } else {
                None
            };
            found.insert(path.clone(), (bytes, metadata.modified().ok()));
            if metadata.is_dir() {
                pending.push(path);
            }
        }
    }
    Ok(found)
}

/// The paths that are in only one of two trees, or that changed.
fn changes(before: &Tree, after: &Tree) -> Vec<PathBuf> {
    let gone_or_changed = before
        .iter()
        .filter(|(path, facts)| after.get(*path) != Some(facts))
        .map(|(path, _)| path.clone());
    let new = after
        .keys()
        .filter(|path| !before.contains_key(*path))
        .cloned();
    gone_or_changed.chain(new).collect()
}

/// Runs `vapor uninstall` with `--json`, and returns its exit code and
/// its report.
fn uninstall(cli: &Cli, options: &[&str]) -> Result<(Option<i32>, Value), Failure> {
    let mut arguments = vec!["uninstall", "--json"];
    arguments.extend(options);
    let output = cli.run(&arguments)?;
    let report = serde_json::from_str(&output.stdout).map_err(|error| {
        Failure::new(format!(
            "vapor uninstall --json did not print JSON ({error}): {}",
            output.combined().trim()
        ))
    })?;
    Ok((output.code, report))
}

/// The state of each step of `report`, in the order of the report.
fn states(report: &Value) -> Vec<(&str, &str)> {
    report["steps"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|step| Some((step["step"].as_str()?, step["state"].as_str()?)))
        .collect()
}

/// What stays, by its kind, with its path.
fn kept(report: &Value) -> Vec<(&str, &str)> {
    report["kept"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|kept| Some((kept["kind"].as_str()?, kept["path"].as_str()?)))
        .collect()
}

/// Signs the only profile of `home` in, as a profile that had Google
/// Drive and then changed to a folder.
fn leave_a_sign_in(ctx: &Ctx, home: &Home) -> Result<(), Failure> {
    let cli = ctx.cli_for(home);
    crate::secret_agent::ensure_in_use(&cli)?;
    cli.config_set(constants::config::KEY_PROVIDER, constants::provider::GDRIVE)?;
    let mut command = std::process::Command::new(&ctx.paths.cli_bin);
    command.args(["auth", "login", "--token", "-"]);
    home.apply_env(&mut command);
    let finished = crate::process::run_bounded(
        command,
        Some(b"ya29.test\n"),
        SIGN_IN_LIMIT,
        "vapor auth login --token -",
    )?;
    ensure!(
        finished.status.success(),
        "vapor auth login --token - failed: {}",
        finished.stderr.trim()
    );
    cli.config_set(
        constants::config::KEY_PROVIDER,
        constants::provider::FILESYSTEM,
    )?;
    Ok(())
}

/// Syncs three files, and removes one on each side: `kept.txt` is in
/// both folders after it, and one file is in the trash of each side.
/// Returns the daemon that did it.
fn sync_with_a_file_in_each_trash(ctx: &mut Ctx, home: &Home) -> Result<usize, Failure> {
    let daemon = ctx.start_daemon()?;
    let mark = ctx.mark();
    let names = ["kept.txt", "gone-here.txt", "gone-in-the-cloud.txt"];
    for name in names {
        write_file(&home.local.join(name), format!("{name}\n"))?;
    }
    ctx.converge_from(&mark, names.len() as i64, CONVERGE_TIMEOUT)?;
    for name in names {
        ctx.wait_exists(&home.cloud.join(name), CONVERGE_TIMEOUT)?;
    }
    ctx.settle(CONVERGE_TIMEOUT)?;
    fs::remove_file(home.local.join("gone-here.txt"))?;
    fs::remove_file(home.cloud.join("gone-in-the-cloud.txt"))?;
    ctx.wait_absent(&home.cloud.join("gone-here.txt"), CONVERGE_TIMEOUT)?;
    ctx.wait_absent(&home.local.join("gone-in-the-cloud.txt"), CONVERGE_TIMEOUT)?;
    ctx.settle(CONVERGE_TIMEOUT)?;
    Ok(daemon)
}

fn removes_one_directory(ctx: &mut Ctx) -> Result<(), Failure> {
    let home = ctx.primary.clone();
    ctx.configure_scope(&home)?;
    // Another runtime directory that keeps its sign-in in the same
    // store, as a checkout next to the install does.
    let mut other = ctx.new_home("other")?;
    let variable = constants::env::VAPOR_SECRETS_COMMAND;
    other
        .extra_env
        .insert(variable.to_string(), home.extra_env[variable].clone());
    ctx.register_home(other.clone());
    ctx.configure_scope(&other)?;
    leave_a_sign_in(ctx, &other)?;
    let theirs = ctx.stored_names(&home);
    leave_a_sign_in(ctx, &home)?;
    let stored = ctx.stored_names(&home);
    ensure!(
        theirs.len() == 1 && stored.len() == 2,
        "each runtime directory must have one sign-in: {stored:?}"
    );

    let daemon = sync_with_a_file_in_each_trash(ctx, &home)?;
    let cli = ctx.cli();
    let (code, refused) = uninstall(&cli, &["--yes"])?;
    ensure!(
        code == Some(1)
            && refused["code"] == words::REFUSED_DAEMON
            && refused["uninstalled"] == false,
        "a daemon that no job started must stop the command: {refused}"
    );
    ensure!(
        cli.run_state_is(constants::run_state::RUNNING)
            && home.config_path().is_file()
            && home.state_db().is_file()
            && ctx.stored_names(&home) == stored,
        "a refused command removed something"
    );

    ctx.stop_daemon(daemon)?;
    let (local, cloud) = (tree(&home.local)?, tree(&home.cloud)?);
    ensure!(
        cloud
            .values()
            .any(|(bytes, _)| bytes.as_deref() == Some(b"gone-here.txt\n")),
        "the trash of the cloud folder must hold the file that was removed on this device"
    );
    let trash = home.dir.join(constants::runtime::TRASH_DIRECTORY_NAME);
    let in_the_trash = tree(&trash)?;
    let (code, report) = uninstall(&cli, &["--yes"])?;
    ensure!(
        code == Some(0) && report["uninstalled"] == true && report["scope"] == "directory",
        "the command must end well: {report}"
    );
    ensure!(
        states(&report)
            == [
                (words::STEP_SERVICE, words::STATE_ABSENT),
                (words::STEP_SIGN_INS, words::STATE_REMOVED),
                (words::STEP_TRASH, words::STATE_KEPT),
                (words::STEP_DIRECTORY, words::STATE_REMOVED),
            ],
        "the steps of one runtime directory: {report}"
    );
    let paths = [&home.local, &home.cloud, &trash].map(|path| path.to_string_lossy());
    ensure!(
        kept(&report)
            == [
                (words::KEPT_LOCAL_FOLDER, &*paths[0]),
                (words::KEPT_CLOUD_FOLDER, &*paths[1]),
                (words::KEPT_TRASH, &*paths[2]),
            ]
            && report["kept"][2]["items"] == 1
            && report["kept"][2]["sizeBytes"] == "gone-in-the-cloud.txt\n".len(),
        "the report must name what stays: {report}"
    );
    for (folder, before) in [
        (&home.local, &local),
        (&home.cloud, &cloud),
        (&trash, &in_the_trash),
    ] {
        let changed = changes(before, &tree(folder)?);
        ensure!(
            changed.is_empty(),
            "vapor uninstall changed {changed:?} in {}",
            folder.display()
        );
    }
    let left: Vec<_> = fs::read_dir(&home.dir)?
        .flatten()
        .map(|entry| entry.file_name())
        .collect();
    ensure!(
        left == [constants::runtime::TRASH_DIRECTORY_NAME],
        "only the trash stays in the runtime directory: {left:?}"
    );
    ensure!(
        ctx.stored_names(&home) == theirs && other.config_path().is_file(),
        "the sign-in of this runtime directory goes, and the other one stays: {:?}",
        ctx.stored_names(&home)
    );

    let (code, again) = uninstall(&cli, &["--yes"])?;
    ensure!(
        code == Some(0)
            && again["uninstalled"] == true
            && states(&again)
                == [
                    (words::STEP_SERVICE, words::STATE_ABSENT),
                    (words::STEP_SIGN_INS, words::STATE_ABSENT),
                    (words::STEP_TRASH, words::STATE_KEPT),
                    (words::STEP_DIRECTORY, words::STATE_KEPT),
                ],
        "a second run has nothing to remove: {again}"
    );
    ensure!(
        changes(&in_the_trash, &tree(&trash)?).is_empty(),
        "the second run changed the trash"
    );
    Ok(())
}

fn refusal_changes_nothing(ctx: &mut Ctx) -> Result<(), Failure> {
    let home = ctx.primary.clone();
    ctx.configure_scope(&home)?;
    leave_a_sign_in(ctx, &home)?;
    let daemon = sync_with_a_file_in_each_trash(ctx, &home)?;
    ctx.stop_daemon(daemon)?;

    // The whole sandbox: the runtime directory, both folders, and the
    // home folder that the command sees.
    let before = tree(&ctx.sandbox.root)?;
    let stored = ctx.stored_names(&home);
    let state_directory = home.dir.join(constants::runtime::STATE_DIRECTORY_NAME);
    let unchanged = |what: &str| -> Result<(), Failure> {
        let mut changed = changes(&before, &tree(&ctx.sandbox.root)?);
        // The command reads the state to find the trash. Each reader of a
        // database marks its place in the `-shm` file, which holds no
        // data. Where SQLite does not keep its two side files, as on
        // Linux, a read makes and removes them, and that sets the time of
        // their folder.
        changed.retain(|path| {
            !path.to_string_lossy().ends_with(".sqlite-shm") && *path != state_directory
        });
        ensure!(changed.is_empty(), "{what} changed {changed:?}");
        ensure!(
            ctx.stored_names(&home) == stored,
            "{what} changed a sign-in"
        );
        Ok(())
    };
    let cli = ctx.cli();

    let (code, plan) = uninstall(&cli, &["--dry-run"])?;
    ensure!(
        code == Some(0)
            && plan["uninstalled"] == false
            && states(&plan)
                == [
                    (words::STEP_SERVICE, words::STATE_ABSENT),
                    (words::STEP_SIGN_INS, words::STATE_NOT_RUN),
                    (words::STEP_TRASH, words::STATE_KEPT),
                    (words::STEP_DIRECTORY, words::STATE_NOT_RUN),
                ]
            && kept(&plan).len() == 3,
        "a dry run must name each step and what stays: {plan}"
    );
    unchanged("vapor uninstall --dry-run")?;
    let (code, plan) = uninstall(&cli, &["--dry-run", "--yes", "--empty-trash"])?;
    ensure!(
        code == Some(0)
            && states(&plan).contains(&(words::STEP_TRASH, words::STATE_NOT_RUN))
            && kept(&plan).len() == 2,
        "with --empty-trash the trash goes too: {plan}"
    );
    unchanged("vapor uninstall --dry-run --yes --empty-trash")?;
    let text = cli.ok(&["uninstall", "--dry-run"])?;
    ensure!(
        text.contains("Nothing was removed: this was a dry run.")
            && text.contains(&*home.local.to_string_lossy()),
        "the text of a dry run: {text}"
    );
    unchanged("vapor uninstall --dry-run")?;

    // Nobody is there to answer the question.
    let (code, refused) = uninstall(&cli, &["--empty-trash"])?;
    ensure!(
        code == Some(1) && refused["code"] == words::REFUSED_CONFIRMATION,
        "no answer is no confirmation: {refused}"
    );
    let text = cli.run(&["uninstall"])?;
    ensure!(
        text.code == Some(1) && text.stdout.is_empty() && text.stderr.contains("--yes"),
        "the refusal must name the option that gives the answer: {text:?}"
    );
    unchanged("a command with no answer")?;

    let mut silent = home.clone();
    silent.extra_env.insert(
        constants::env::VAPOR_SECRETS_COMMAND.to_string(),
        ctx.sandbox
            .root
            .join("no-such-program")
            .to_string_lossy()
            .into_owned(),
    );
    let (code, refused) = uninstall(&ctx.cli_for(&silent), &["--yes"])?;
    ensure!(
        code == Some(1) && refused["code"] == words::REFUSED_LOOK,
        "a store that does not answer must stop the command before its first step: {refused}"
    );
    unchanged("a command with no secret store")
}

fn empties_the_trash(ctx: &mut Ctx) -> Result<(), Failure> {
    // The local folder is on a disk, so the trash of this device is on
    // that disk.
    let mut disk = DiskImage::create(&ctx.sandbox.root, "local-disk", 64, ImageFs::Apfs)?;
    let mut home = ctx.primary.clone();
    home.local = disk.mount_point.join("local");
    fs::create_dir_all(&home.local)?;
    ctx.register_home(home.clone());
    ctx.configure_scope(&home)?;
    let daemon = sync_with_a_file_in_each_trash(ctx, &home)?;
    ctx.stop_daemon(daemon)?;

    let trash = home
        .volume_trash(&disk.mount_point)
        .ok_or_else(|| Failure::new("vapor.json holds no device id"))?;
    ensure!(
        tree(&trash)?
            .values()
            .any(|(bytes, _)| bytes.as_deref() == Some(b"gone-in-the-cloud.txt\n")),
        "the trash on the disk must hold the file that was removed in the cloud folder"
    );
    // The folder of another install in the trash on the same disk.
    let theirs = vapor_shared::runtime_paths::volume_trash_scope("another-device")
        .and_then(|scope| Some(trash.parent()?.join(scope)))
        .ok_or_else(|| Failure::new("no scope for a device id"))?;
    write_file(&theirs.join("default/an-entry/theirs.txt"), "theirs\n")?;

    let cli = ctx.cli();
    disk.disconnect()?;
    let (code, away) = uninstall(&cli, &["--dry-run", "--empty-trash"])?;
    let named = away["kept"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|kept| kept["kind"] == words::KEPT_TRASH)
        .cloned()
        .unwrap_or_default();
    ensure!(
        code == Some(0) && named["reason"].is_string() && named["items"].is_null(),
        "the trash on a disk that is away must be named, with the reason: {away}"
    );
    disk.connect()?;

    let (local, cloud) = (tree(&home.local)?, tree(&home.cloud)?);
    let (code, report) = uninstall(&cli, &["--yes", "--empty-trash"])?;
    ensure!(
        code == Some(0)
            && report["uninstalled"] == true
            && states(&report)
                == [
                    (words::STEP_SERVICE, words::STATE_ABSENT),
                    (words::STEP_SIGN_INS, words::STATE_ABSENT),
                    (words::STEP_TRASH, words::STATE_REMOVED),
                    (words::STEP_DIRECTORY, words::STATE_REMOVED),
                ]
            && kept(&report).len() == 2,
        "the trash and the runtime directory must go: {report}"
    );
    ensure!(
        !home.dir.exists() && !trash.exists(),
        "a part of the runtime directory or of its trash is still there"
    );
    ensure!(
        theirs.join("default/an-entry/theirs.txt").is_file(),
        "the trash of another install on the disk lost its entry"
    );
    for (folder, before) in [(&home.local, &local), (&home.cloud, &cloud)] {
        let changed = changes(before, &tree(folder)?);
        ensure!(
            changed.is_empty(),
            "vapor uninstall changed {changed:?} in {}",
            folder.display()
        );
    }
    ctx.keep_alive(Box::new(disk));
    Ok(())
}
