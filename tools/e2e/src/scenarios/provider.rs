//! The change of the provider of a profile that exists: the sign-in
//! that waits for it, and the change itself.

use std::time::Duration;

use serde_json::json;
use vapor_shared::constants;
use vapor_shared::constants::profile::DEFAULT_PROFILE_ID;

use crate::cli::Cli;
use crate::daemon::DaemonKind;
use crate::host::Need;
use crate::scenario::{
    CONVERGE_TIMEOUT, Ctx, Expect, SETTLE_QUIET, Scenario, read_string, write_file,
};
use crate::scenarios::cli::refusal_code;
use crate::scenarios::modes::open_decisions;
use crate::scenarios::sync::start_primary;
use crate::wait;
use crate::{Failure, ensure};

pub fn scenarios() -> Vec<Scenario> {
    vec![
        Scenario {
            id: "S239",
            name: "a-sign-in-waits-for-the-provider-change",
            proves: "vapor auth login --profile <id> --provider gdrive for a profile on a disk folder stores a sign-in that waits: vapor auth status lists it under switching, vapor.json stays as it is, and the profile syncs on with its folder; with no id the sign-in is refused; vapor auth logout --provider takes it away; with no sign-in, vapor profiles set --provider gdrive is refused with the code sign-in-required and writes nothing",
            needs: &[Need::NativeWatcher, Need::Filesystem, Need::SecretStore],
            expect: Expect::Pass,
            run: a_sign_in_waits_for_the_change,
        },
        Scenario {
            id: "S240",
            name: "a-profile-changes-from-drive-to-a-disk-folder",
            proves: "vapor profiles set --provider filesystem --cloud <folder> moves a Google Drive profile to a folder on a disk: the sign-in to Google Drive leaves the store, and the daemon makes the folder and fills it with no question and no deletion; a daemon that runs, whose profile waits for a sign-in with a change in its queue, takes the change of the provider with no restart, sends that change to the new folder, and leaves the folder before as it is",
            needs: &[Need::NativeWatcher, Need::Filesystem, Need::SecretStore],
            expect: Expect::Pass,
            run: a_drive_profile_moves_to_a_disk_folder,
        },
    ]
}

const SET: [&str; 4] = ["profiles", "set", DEFAULT_PROFILE_ID, "--stdin"];

/// A sign-in of the form that `--token -` reads. No request is ever
/// made with it.
fn a_sign_in() -> serde_json::Value {
    json!({ "accessToken": "ya29.test", "refreshToken": "1//test", "expiresAtMs": 1 })
}

fn sign_in(cli: &Cli, arguments: &[&str]) -> Result<crate::cli::CliOutput, Failure> {
    crate::secret_agent::ensure_in_use(cli)?;
    let login = [&["auth", "login", "--token", "-", "--json"], arguments].concat();
    cli.given(&login, &a_sign_in())
}

fn a_sign_in_waits_for_the_change(ctx: &mut Ctx) -> Result<(), Failure> {
    let home = ctx.primary.clone();
    start_primary(ctx)?;
    let cli = ctx.cli();
    let syncs = |ctx: &Ctx, name: &str| -> Result<(), Failure> {
        let mark = ctx.mark();
        write_file(&home.local.join(name), name)?;
        ctx.converge_from(&mark, 1, CONVERGE_TIMEOUT)?;
        ctx.wait_exists(&home.cloud.join(name), CONVERGE_TIMEOUT)
    };
    syncs(ctx, "before.txt")?;
    let written = read_string(&home.config_path())?;

    let drive = ["--provider", constants::provider::GDRIVE];
    let waits = sign_in(
        &cli,
        &[&["--profile", DEFAULT_PROFILE_ID], &drive[..]].concat(),
    )?;
    ensure!(
        waits.success(),
        "a sign-in for the change of the provider was refused: {}",
        waits.combined().trim()
    );
    let status = cli.json(&["auth", "status", "--json"])?;
    ensure!(
        status["switching"] == json!([{ "profileId": DEFAULT_PROFILE_ID, "provider": "gdrive" }])
            && status["pending"] == json!([])
            && status["profiles"][0]["provider"] == constants::provider::FILESYSTEM
            && status["profiles"][0]["state"] == constants::auth::STATE_NOT_NEEDED,
        "auth status must list the sign-in that waits next to the profile: {status}"
    );
    ensure!(
        read_string(&home.config_path())? == written,
        "a sign-in that waits changed vapor.json"
    );
    syncs(ctx, "while-it-waits.txt")?;

    // With no id the sign-in could be for a new profile.
    let code = refusal_code(&sign_in(&cli, &drive)?)?;
    ensure!(
        code == constants::auth::REFUSAL_INVALID_REQUEST,
        "a sign-in with no id was refused with {code}"
    );

    // What a setup that is cancelled does.
    let logout = [
        &["auth", "logout", "--profile", DEFAULT_PROFILE_ID, "--json"],
        &drive[..],
    ]
    .concat();
    let gone = cli.json(&logout)?;
    ensure!(
        gone["removed"] == true && ctx.stored_names(&home).is_empty(),
        "the sign-in that waited is still in the store: {gone}"
    );

    // With no sign-in the profile keeps what it has.
    let refused = cli.given(
        &["profiles", "set", DEFAULT_PROFILE_ID, "--stdin", "--json"],
        &json!({ "provider": constants::provider::GDRIVE, "cloud": "/VaporE2E" }),
    )?;
    let code = refusal_code(&refused)?;
    ensure!(
        code == constants::folders::REFUSAL_SIGN_IN_REQUIRED,
        "a change to a provider with no sign-in was refused with {code}"
    );
    ensure!(
        read_string(&home.config_path())? == written,
        "a refused change wrote vapor.json"
    );
    syncs(ctx, "after.txt")?;
    ctx.settle(CONVERGE_TIMEOUT)
}

fn a_drive_profile_moves_to_a_disk_folder(ctx: &mut Ctx) -> Result<(), Failure> {
    let mut home = ctx.primary.clone();
    // A client id builds the provider. With no sign-in every call fails
    // before it reaches the network.
    home.extra_env.insert(
        constants::env::VAPOR_GDRIVE_CLIENT_ID.to_string(),
        "e2e-placeholder.apps.googleusercontent.com".to_string(),
    );
    home.removed_env
        .push(constants::env::VAPOR_GDRIVE_CLIENT_SECRET.to_string());
    ctx.register_home(home.clone());
    let cli = ctx.cli_for(&home);
    let on_drive = json!([{
        constants::profile::KEY_ID: DEFAULT_PROFILE_ID,
        constants::profile::KEY_ENABLED: true,
        constants::profile::KEY_PROVIDER: constants::provider::GDRIVE,
        constants::profile::KEY_LOCAL_ROOT: home.local.to_string_lossy(),
        constants::profile::KEY_CLOUD_ROOT: "/VaporE2E",
    }])
    .to_string();
    let to_the_disk = |folder: &std::path::Path| -> Result<(), Failure> {
        let answer = cli.json_given(
            &[&SET[..], &["--json"]].concat(),
            &json!({
                "provider": constants::provider::FILESYSTEM,
                "cloud": folder.to_string_lossy(),
            }),
        )?;
        ensure!(
            answer["profile"]["provider"] == constants::provider::FILESYSTEM
                && answer.get("question").is_none(),
            "set did not change the provider: {answer}"
        );
        Ok(())
    };

    // No daemon runs, so nothing uses the sign-in to Google Drive.
    cli.config_set("profiles", &on_drive)?;
    write_file(&home.local.join("kept.txt"), "kept\n")?;
    let signed_in = sign_in(&cli, &["--profile", DEFAULT_PROFILE_ID])?;
    ensure!(
        signed_in.success() && ctx.stored_names(&home).len() == 1,
        "the profile did not sign in: {}",
        signed_in.combined().trim()
    );
    let first = ctx.sandbox.root.join("cloud-first");
    to_the_disk(&first)?;
    ensure!(
        ctx.stored_names(&home).is_empty(),
        "the sign-in to the provider before is still in the store"
    );

    ctx.start_daemon_in(&home, DaemonKind::CliRun, true)?;
    ctx.wait_exists(&first.join("kept.txt"), CONVERGE_TIMEOUT)?;
    ctx.settle_home(&home, SETTLE_QUIET, CONVERGE_TIMEOUT)?;

    // The profile is on Google Drive again, by hand and with no
    // sign-in: it waits, and so does a change of this device.
    cli.config_set("profiles", &on_drive)?;
    ctx.wait_until(CONVERGE_TIMEOUT, "the profile to need a sign-in", || {
        cli.status().is_some_and(|status| {
            status
                .profiles
                .iter()
                .any(|profile| profile.id == DEFAULT_PROFILE_ID && profile.sign_in_required)
        })
    })?;
    ctx.allow_warning(
        "The provider refused the sign-in; sync is on hold until the user signs in again",
    );
    write_file(&home.local.join("draft.txt"), "written while on hold\n")?;
    let db = ctx.db_for(&home);
    ctx.wait_until(CONVERGE_TIMEOUT, "the change to be queued", || {
        db.pending_intents().is_some_and(|pending| pending >= 1)
    })?;

    let second = ctx.sandbox.root.join("cloud-second");
    to_the_disk(&second)?;
    for name in ["kept.txt", "draft.txt"] {
        ctx.wait_exists(&second.join(name), CONVERGE_TIMEOUT)?;
    }
    cli.wait_run_state(constants::run_state::RUNNING, CONVERGE_TIMEOUT)?;
    // The oracle compares the folder that the profile has now.
    home.cloud = second;
    ctx.register_home(home.clone());
    ctx.settle_home(&home, SETTLE_QUIET, CONVERGE_TIMEOUT)?;
    let open = open_decisions(&cli)?;
    ensure!(
        open.is_empty(),
        "the change of the provider opened a question: {open:?}"
    );
    ensure!(
        first.join("kept.txt").is_file() && !first.join("draft.txt").exists(),
        "the change of the provider touched the folder before"
    );
    let trash = cli.json(&["trash", "list", "--json"])?;
    ensure!(
        trash["entries"] == json!([]),
        "the change of the provider put a file in the trash: {trash}"
    );
    wait::hold_for(
        Duration::from_secs(2),
        "no file goes on this device",
        || home.local.join("kept.txt").is_file() && home.local.join("draft.txt").is_file(),
    )
}
