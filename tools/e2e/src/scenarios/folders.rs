//! What the two surfaces ask before a profile exists: which folders
//! are there, and whether a profile could sync them. No scenario here
//! starts a daemon, because a first run has none.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use serde_json::{Value, json};
use vapor_shared::constants::{auth, env, folders as names};

use crate::cli::Cli;
use crate::host::Need;
use crate::scenario::{Ctx, Expect, Scenario, write_file};
use crate::scenarios::cli::refusal_code;
use crate::{Failure, ensure};

/// `e` with an acute accent as one letter, as most systems store it.
pub(crate) const ONE_LETTER: &str = "Caf\u{e9}";
/// The same text as an argument of a Mac app arrives: `e`, then the
/// accent.
pub(crate) const TWO_LETTERS: &str = "Cafe\u{301}";

const NEEDS: &[Need] = &[Need::Unix, Need::Filesystem, Need::SecretStore];

pub fn scenarios() -> Vec<Scenario> {
    vec![
        Scenario {
            id: "S209",
            name: "folders-are-listed-before-a-profile-exists",
            proves: "with no profile and no daemon, vapor folders list --json gives one level of a cloud folder on a disk: each folder with its path, files and hidden folders left out, and truncated when there are more than the list holds; a path on stdin keeps its letters, and one on the command line takes the letters that are stored; a folder that is gone, a file, a folder with no access, a build with no Google client, and an account with no sign-in, named or not, each give a code on stdout alone; nothing is written",
            needs: NEEDS,
            expect: Expect::Pass,
            run: folders_are_listed_before_a_profile_exists,
        },
        Scenario {
            id: "S210",
            name: "a-profile-is-checked-before-it-is-written",
            proves: "vapor profiles check --json says what is at each of the two folders (exists, new, not-a-folder, refused, unchecked) and what would stop the profile, with the code of each problem and exit code 0; a profile that has the local folder already is named; the same folders given to vapor profiles add are refused with the same code, but a folder that the command may not read; the top of a cloud account is unusable, and an id that no profile can have is refused; the check writes nothing",
            needs: NEEDS,
            expect: Expect::Pass,
            run: a_profile_is_checked_before_it_is_written,
        },
        Scenario {
            id: "S227",
            name: "a-new-profile-gets-its-id-from-its-name",
            proves: "vapor profiles check --stdin --json with a name and no id gives the id that the new profile gets: the name in the letters of an id, or a numbered one when a profile has that id; vapor profiles add takes that id with the name; the check writes nothing",
            needs: NEEDS,
            expect: Expect::Pass,
            run: a_new_profile_gets_its_id_from_its_name,
        },
    ]
}

/// Every file under `root` with its bytes, and every folder: what a
/// command that writes nothing leaves as it was.
pub(crate) fn contents_of(root: &Path) -> Result<BTreeMap<PathBuf, Option<Vec<u8>>>, Failure> {
    let mut found = BTreeMap::new();
    let mut open = vec![root.to_path_buf()];
    while let Some(folder) = open.pop() {
        if !folder.exists() {
            continue;
        }
        for entry in fs::read_dir(&folder)? {
            let path = entry?.path();
            if path.is_dir() {
                found.insert(path.clone(), None);
                open.push(path);
            } else {
                // A socket has no bytes to read.
                found.insert(path.clone(), fs::read(&path).ok());
            }
        }
    }
    Ok(found)
}

/// Takes every right to `folder` away, and gives them back when the
/// scenario is over, so that the sandbox can go.
struct Locked(PathBuf);

impl Locked {
    fn new(folder: &Path) -> Result<Self, Failure> {
        set_mode(folder, 0o000)?;
        Ok(Self(folder.to_path_buf()))
    }
}

impl Drop for Locked {
    fn drop(&mut self) {
        let _ = set_mode(&self.0, 0o700);
    }
}

#[cfg(unix)]
fn set_mode(path: &Path, mode: u32) -> Result<(), Failure> {
    use std::os::unix::fs::PermissionsExt;
    Ok(fs::set_permissions(path, fs::Permissions::from_mode(mode))?)
}

#[cfg(not(unix))]
fn set_mode(_path: &Path, _mode: u32) -> Result<(), Failure> {
    Err(Failure::new("a folder is locked with a Unix mode only"))
}

fn folders_are_listed_before_a_profile_exists(ctx: &mut Ctx) -> Result<(), Failure> {
    ctx.skip_oracle("no daemon runs, and no profile has the folders");
    let mut home = ctx.primary.clone();
    home.removed_env
        .push(env::VAPOR_GDRIVE_CLIENT_ID.to_string());
    let disk = ctx.sandbox.root.join("disk");
    let at = |name: &str| disk.join(name).display().to_string();
    for folder in ["Photos/2024", ONE_LETTER, ".settings", "locked"] {
        fs::create_dir_all(disk.join(folder))?;
    }
    fs::create_dir(disk.join(ONE_LETTER).join("menu"))?;
    write_file(&disk.join("notes.txt"), "notes")?;
    let _locked = Locked::new(&disk.join("locked"))?;
    let before = contents_of(&home.dir)?;

    let cli = ctx.cli_for(&home);
    let list =
        |cli: &Cli, values: Value| cli.given(&["folders", "list", "--stdin", "--json"], &values);
    let level = |path: &str| {
        cli.json_given(
            &["folders", "list", "--stdin", "--json"],
            &json!({ "provider": "filesystem", "path": path }),
        )
    };
    let row = |name: &str| json!({ "name": name, "path": at(name), "sameName": 1 });
    let top = level(&disk.display().to_string())?;
    ensure!(
        top == json!({
            "provider": "filesystem",
            "path": disk,
            "parent": ctx.sandbox.root,
            "folders": [row(ONE_LETTER), row("locked"), row("Photos")],
            "truncated": false,
        }),
        "folders list gives each folder of the level one time, with its path: {top}"
    );
    let below = level(&at(ONE_LETTER))?;
    ensure!(
        below["path"] == at(ONE_LETTER) && below["folders"][0]["name"] == "menu",
        "a path on stdin keeps its letters: {below}"
    );
    let typed = cli.json(&[
        "folders",
        "list",
        "--provider",
        "filesystem",
        "--path",
        &at(TWO_LETTERS),
        "--json",
    ])?;
    ensure!(
        typed == below,
        "an accent on the command line is the one of the folder that is there: {typed}"
    );

    let many = disk.join("many");
    for number in 0..=names::LEVEL_MAX {
        fs::create_dir_all(many.join(format!("{number:05}")))?;
    }
    let cut = level(&many.display().to_string())?;
    ensure!(
        cut["truncated"] == true
            && cut["folders"].as_array().map(Vec::len) == Some(names::LEVEL_MAX),
        "a list holds {} folders and says that there are more: truncated is {}",
        names::LEVEL_MAX,
        cut["truncated"]
    );

    // Nothing here reaches the network: the client of Google is
    // invented, and with no sign-in there is nothing to ask with.
    let mut with_a_client = home.clone();
    with_a_client.removed_env.clear();
    with_a_client.extra_env.insert(
        env::VAPOR_GDRIVE_CLIENT_ID.to_string(),
        "an-invented-client".to_string(),
    );
    let with_a_client = ctx.cli_for(&with_a_client);
    crate::secret_agent::ensure_in_use(&with_a_client)?;
    for (cli, values, code) in [
        (
            &cli,
            json!({ "provider": "filesystem", "path": at("gone") }),
            names::REFUSAL_GONE,
        ),
        (
            &cli,
            json!({ "provider": "filesystem", "path": at("notes.txt") }),
            names::REFUSAL_NOT_A_FOLDER,
        ),
        (
            &cli,
            json!({ "provider": "filesystem", "path": at("locked") }),
            names::REFUSAL_REFUSED,
        ),
        (
            &cli,
            json!({ "provider": "gdrive", "path": "/" }),
            auth::REFUSAL_PROVIDER_UNAVAILABLE,
        ),
        (
            &with_a_client,
            json!({ "provider": "gdrive", "path": "/" }),
            names::REFUSAL_SIGN_IN_REQUIRED,
        ),
        (&cli, json!({ "path": "/" }), auth::REFUSAL_INVALID_REQUEST),
    ] {
        let refused = list(cli, values.clone())?;
        ensure!(
            refusal_code(&refused)? == code,
            "folders list for {values} must be refused with {code}: {}",
            refused.stdout
        );
    }
    for profile in [&[][..], &["--profile", "photos"][..]] {
        let account = with_a_client.run(&[&["auth", "account", "--json"][..], profile].concat())?;
        ensure!(
            refusal_code(&account)? == names::REFUSAL_SIGN_IN_REQUIRED,
            "with no sign-in and no profile there is no account to name ({profile:?}): \
             {account:?}"
        );
    }
    ensure!(
        contents_of(&home.dir)? == before,
        "a look at folders wrote into the runtime directory"
    );
    Ok(())
}

/// "Add Profile" asks for a name first; the sign-in and the folder
/// list of the next steps go by the id that the profile gets.
fn a_new_profile_gets_its_id_from_its_name(ctx: &mut Ctx) -> Result<(), Failure> {
    ctx.skip_oracle("no daemon runs, and no file is in the folders");
    let home = ctx.primary.clone();
    let cli = ctx.cli_for(&home);
    crate::secret_agent::ensure_in_use(&cli)?;
    let disk = ctx.sandbox.root.join("disk");
    let at = |name: &str| disk.join(name).display().to_string();
    cli.ok(&[
        "profiles",
        "add",
        "--local",
        &at("First"),
        "--cloud",
        &at("Cloud/First"),
    ])?;
    let before = contents_of(&home.dir)?;

    let id_of = |name: &str| -> Result<Value, Failure> {
        let report = cli.json_given(
            &["profiles", "check", "--stdin", "--json"],
            &json!({ "name": name }),
        )?;
        Ok(report["id"].clone())
    };
    let id = id_of("Work Files")?;
    ensure!(
        id == json!("work-files"),
        "the id of a new profile comes from its name: {id}"
    );
    ensure!(contents_of(&home.dir)? == before, "a check writes nothing");
    let added = cli.json_given(
        &["profiles", "add", "--stdin", "--json"],
        &json!({
            "id": id, "name": "Work Files", "local": at("Work"), "cloud": at("Cloud/Work"),
        }),
    )?;
    ensure!(
        added["profile"]["id"] == "work-files" && added["profile"]["name"] == "Work Files",
        "profiles add takes the id with the name: {added}"
    );
    let next = id_of("Work Files")?;
    ensure!(
        next == json!("profile-3"),
        "a name whose id a profile has gives a numbered id: {next}"
    );
    Ok(())
}

fn a_profile_is_checked_before_it_is_written(ctx: &mut Ctx) -> Result<(), Failure> {
    ctx.skip_oracle("no daemon runs, and no file is in the folders");
    let mut home = ctx.primary.clone();
    home.extra_env.insert(
        env::VAPOR_GDRIVE_CLIENT_ID.to_string(),
        "an-invented-client".to_string(),
    );
    let cli = ctx.cli_for(&home);
    crate::secret_agent::ensure_in_use(&cli)?;
    let disk = ctx.sandbox.root.join("disk");
    let at = |name: &str| disk.join(name).display().to_string();
    for folder in ["Photos/2024", "Work", "locked", ONE_LETTER] {
        fs::create_dir_all(disk.join(folder))?;
    }
    write_file(&disk.join("notes.txt"), "notes")?;
    let _locked = Locked::new(&disk.join("locked"))?;
    cli.ok(&[
        "profiles",
        "add",
        "--id",
        "photos",
        "--local",
        &at("Photos"),
        "--cloud",
        &at("Cloud/Photos"),
    ])?;
    let before = contents_of(&home.dir)?;

    let check =
        |values: Value| cli.json_given(&["profiles", "check", "--stdin", "--json"], &values);
    // What a profile can have: a folder that is there, and one that the
    // daemon makes, with the folder around it.
    let good = check(json!({ "id": "work", "local": at("Work"), "cloud": at("new/inside") }))?;
    ensure!(
        good == json!({
            "local": { "path": at("Work"), "state": names::STATE_EXISTS },
            "cloud": { "path": at("new/inside"), "state": names::STATE_NEW },
            "problems": [],
        }),
        "two folders that the profile can have: {good}"
    );
    let shared = check(json!({ "id": "two", "local": at("Photos"), "cloud": at("Work") }))?;
    ensure!(
        shared["local"]["sharedWith"] == json!(["photos"]) && shared["problems"] == json!([]),
        "a local folder can have two clouds, and the check names the other profile: {shared}"
    );
    let itself = check(json!({
        "id": "photos", "local": at("Photos"), "cloud": at("Cloud/Photos"),
    }))?;
    ensure!(
        itself["local"].get("sharedWith").is_none() && itself["problems"] == json!([]),
        "a profile is no neighbour of itself: {itself}"
    );
    let accent = cli.json(&["profiles", "check", "--cloud", &at(TWO_LETTERS), "--json"])?;
    ensure!(
        accent
            == json!({
                "cloud": { "path": at(ONE_LETTER), "state": names::STATE_EXISTS },
                "problems": [],
            }),
        "one folder can be checked, and a typed accent is the stored one: {accent}"
    );
    let no_sign_in = check(json!({ "id": "work", "provider": "gdrive", "cloud": "/Work" }))?;
    ensure!(
        no_sign_in["cloud"]["state"] == names::STATE_UNCHECKED
            && no_sign_in["cloud"]["unchecked"]["code"] == names::REFUSAL_SIGN_IN_REQUIRED
            && no_sign_in["problems"] == json!([]),
        "a cloud that nobody could look into is no problem of the folder: {no_sign_in}"
    );

    // The top of an account is no folder of a profile.
    let top = json!({ "id": "work", "provider": "gdrive", "local": at("Work"), "cloud": "/" });
    let checked = check(top.clone())?;
    ensure!(
        checked["problems"].as_array().is_some_and(|problems| {
            problems.len() == 1
                && problems[0]["folder"] == names::CLOUD
                && problems[0]["code"] == names::PROBLEM_UNUSABLE
        }),
        "the top of a cloud account is unusable: {checked}"
    );
    let refused = cli.given(&["profiles", "add", "--stdin", "--json"], &top)?;
    ensure!(
        refusal_code(&refused)? == names::PROBLEM_UNUSABLE,
        "profiles add must refuse the top of a cloud account: {}",
        refused.stdout
    );

    // What stops a profile. `add` refuses each one too, but a folder
    // that it may not read: the daemon can read it.
    let inside_vapor = home.dir.join("state").display().to_string();
    // A problem of one folder, or of both: another folder on either
    // side ends an overlap of the two.
    const ONE: bool = false;
    const BOTH: bool = true;
    for (local, cloud, side, state, code, add_refuses, both) in [
        (
            at("notes.txt"),
            at("new"),
            names::LOCAL,
            names::STATE_NOT_A_FOLDER,
            names::PROBLEM_UNUSABLE,
            true,
            ONE,
        ),
        (
            at("Work"),
            at("notes.txt/in"),
            names::CLOUD,
            names::STATE_NOT_A_FOLDER,
            names::PROBLEM_UNUSABLE,
            true,
            ONE,
        ),
        (
            at("locked"),
            at("new"),
            names::LOCAL,
            names::STATE_REFUSED,
            names::REFUSAL_REFUSED,
            false,
            ONE,
        ),
        (
            at("locked/new"),
            at("new"),
            names::LOCAL,
            names::STATE_REFUSED,
            names::REFUSAL_REFUSED,
            false,
            ONE,
        ),
        (
            at("Work"),
            at("Work/in"),
            names::CLOUD,
            names::STATE_NEW,
            names::PROBLEM_OVERLAP,
            true,
            BOTH,
        ),
        (
            inside_vapor,
            at("new"),
            names::LOCAL,
            names::STATE_NEW,
            names::PROBLEM_OVERLAP,
            true,
            ONE,
        ),
        (
            at("Photos/2024"),
            at("new"),
            names::LOCAL,
            names::STATE_EXISTS,
            names::PROBLEM_OVERLAP,
            true,
            ONE,
        ),
        (
            at("Photos"),
            at("Cloud/Photos/in"),
            names::CLOUD,
            names::STATE_NEW,
            names::PROBLEM_SHARED,
            true,
            ONE,
        ),
    ] {
        let choice = json!({ "id": "work", "local": local, "cloud": cloud });
        let report = check(choice.clone())?;
        let folders = if both {
            vec![names::LOCAL, names::CLOUD]
        } else {
            vec![side]
        };
        ensure!(
            report[side]["state"] == state
                && report["problems"].as_array().is_some_and(|problems| {
                    problems.len() == folders.len()
                        && problems.iter().zip(&folders).all(|(problem, folder)| {
                            problem["folder"] == *folder && problem["code"] == code
                        })
                }),
            "{choice} must have the {side} folder {state} and the problem {code} of {folders:?}: {report}"
        );
        if add_refuses {
            let refused = cli.given(&["profiles", "add", "--stdin", "--json"], &choice)?;
            ensure!(
                refusal_code(&refused)? == code
                    && refused
                        .stdout
                        .contains(&report["problems"][0]["message"].to_string()),
                "profiles add must refuse {choice} as the check says: {}",
                refused.stdout
            );
        }
    }
    let wrong = cli.given(
        &["profiles", "check", "--stdin", "--json"],
        &json!({ "provider": "floppy" }),
    )?;
    ensure!(
        refusal_code(&wrong)? == auth::REFUSAL_INVALID_REQUEST,
        "a provider that Vapor does not have: {wrong:?}"
    );
    let bad_id = cli.given(
        &["profiles", "check", "--stdin", "--json"],
        &json!({ "id": "Not An Id" }),
    )?;
    ensure!(
        refusal_code(&bad_id)? == auth::REFUSAL_INVALID_REQUEST,
        "an id that no profile can have: {bad_id:?}"
    );
    ensure!(
        contents_of(&home.dir)? == before && !disk.join("new").exists(),
        "a check wrote something"
    );
    Ok(())
}
