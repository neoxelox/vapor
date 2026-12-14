//! An update of the install and its rollback: the installer of an
//! older build, the installer of this build over it, and the older one
//! again over that one. Each install keeps one set of jobs, one login
//! item, the command, the settings, and the synced files, and the next
//! start of the app runs the build that is installed.

use std::fs;
use std::time::Duration;

use serde_json::Value;
use vapor_e2e::wait::wait_until;
use vapor_e2e::{Failure, ensure};
use vapor_shared::constants::install as names;
use vapor_shared::constants::runtime::{
    CONFIGURATION_FILE_NAME, DAEMON_LOG_FILE_NAME, SQLITE_DATABASE_FILE_NAME,
};
use vapor_shared::constants::service::{
    DAEMON_LABEL, HEALTH_TICK_INTERVAL_SECONDS, STATUS_RUNNING, SUPERVISOR_LABEL,
};

use super::app::CLOSE_BUTTON;
use crate::scenario::{
    APP_PATH, CLI_PATH, CLOUD_ROOT, Ctx, DIAGNOSTICS_VERSION, GuestKind, LOCAL_ROOT, MAIN_WINDOW,
    MENU_QUIT, PROCESS_TIMEOUT, SIDEBAR_DIAGNOSTICS, Scenario,
};

pub fn scenarios() -> Vec<Scenario> {
    vec![Scenario {
        id: "V143",
        name: "update-and-rollback",
        proves: "an install of this build over an older one, and of the older one over this one, each leave the two jobs of Vapor from their two files and no other, running the installed build with the app still open, one login item, the command linked to the CLI of the app, the settings, and the synced files, with a new file still syncing; after Quit and an open, one process of the app runs the installed build",
        guest: GuestKind::Update,
        run: update_and_rollback,
    }]
}

/// How long an install takes to reach the daemon while the app is
/// open. The supervisor looks at its own binary once in each health
/// interval and ends itself when the installer replaced it; launchd
/// starts the installed one, which replaces the daemon of the other
/// build.
const UPDATE_TIMEOUT: Duration = Duration::from_secs(2 * HEALTH_TICK_INTERVAL_SECONDS + 60);

/// How long a new file gets to reach the cloud folder. A daemon whose
/// database was set aside reconciles the whole scope first.
const SYNC_TIMEOUT: Duration = Duration::from_secs(120);

/// What the daemon logs when it sets aside a database of another
/// schema version.
const SET_ASIDE_LINE: &str = "has another schema version";

fn update_and_rollback(ctx: &mut Ctx) -> Result<(), Failure> {
    ctx.install_previous()?;
    let older = app_version(ctx)?;
    let newer = ctx.build.version.clone();
    ensure!(
        older != newer,
        "the older installer holds this build, {newer}, so nothing would be updated"
    );
    ctx.note(format!("the older build is {older}; this build is {newer}"));

    ctx.guest
        .sh_ok(&format!("mkdir -p ~/{LOCAL_ROOT} ~/{CLOUD_ROOT}"))?;
    ctx.vapor_ok(&format!("config set localRoot \"$HOME/{LOCAL_ROOT}\""))?;
    ctx.vapor_ok(&format!("config set cloudRoot \"$HOME/{CLOUD_ROOT}\""))?;
    ctx.launch_app()?;
    ctx.wait_service_running()?;
    let mut files = Vec::new();
    sync_new_file(ctx, "first", &mut files)?;
    wait_daemon_build(ctx, &older)?;
    wait_until(
        PROCESS_TIMEOUT,
        "macOS to save the login item of the app",
        || ctx.login_item_saved(),
    )?;
    installed_as(ctx, "older", &older)?;
    let mut schema = schema_version(ctx)?;
    ctx.note(format!(
        "the state database of {older} has schema version {schema}"
    ));
    ctx.shot("older")?;

    for (step, back) in [("update", false), ("rollback", true)] {
        let (from, to) = if back {
            (&newer, &older)
        } else {
            (&older, &newer)
        };
        let apps = app_processes(ctx)?;
        let configuration = configuration(ctx)?;
        let set_aside_before = set_aside(ctx, None)?;
        let set_aside_of_schema = set_aside(ctx, Some(schema))?;
        let set_aside_lines_before = set_aside_lines(ctx)?;

        // With the app and the daemon running, as a user installs.
        if back {
            ctx.install_previous()?;
        } else {
            ctx.install()?;
        }
        wait_daemon_build(ctx, to)?;
        installed_as(ctx, step, to)?;
        let now = app_processes(ctx)?;
        if !now.is_empty() && now == apps {
            ctx.note(format!(
                "after the {step}, the app that runs is the process from before the install ({from})"
            ));
        } else {
            ctx.note(format!(
                "after the {step}, the processes of the app are {now:?}; before the install they were {apps:?}"
            ));
        }
        match shown_build(ctx) {
            Ok(shown) => ctx.note(format!(
                "after the {step}, Diagnostics of the open app shows `{shown}`; the installed build is {to}"
            )),
            Err(failure) => ctx.note(format!(
                "after the {step}, Diagnostics of the open app could not be read: {failure}"
            )),
        }
        configuration_kept(ctx, step, &configuration)?;
        files_kept(ctx, step, &files)?;
        sync_new_file(ctx, step, &mut files)?;

        // The file synced, so the daemon of the installed build has
        // opened the database.
        let after = schema_version(ctx)?;
        if after == schema {
            ensure!(
                set_aside(ctx, None)? == set_aside_before,
                "the {step} set a state database aside, and its schema version stayed {schema}"
            );
        } else {
            ensure!(
                set_aside(ctx, Some(schema))? == set_aside_of_schema + 1,
                "the {step} changed the schema version from {schema} to {after}, and the database of version {schema} was not set aside one time"
            );
            ensure!(
                set_aside_lines(ctx)? > set_aside_lines_before,
                "the {step} set the database aside with no line in the log of the daemon"
            );
            ctx.note(format!(
                "the {step} changed the schema version from {schema} to {after}, and the daemon set the database aside"
            ));
            schema = after;
        }
        ctx.shot(step)?;

        // The next start of the app is the installed build.
        ctx.click_menu_item(MENU_QUIT)?;
        wait_until(PROCESS_TIMEOUT, "the app to end", || {
            !ctx.process_runs("Vapor")
        })?;
        wait_until(PROCESS_TIMEOUT, "the daemon to stop", || {
            !ctx.process_runs("vapord")
        })?;
        ctx.launch_app()?;
        ctx.wait_service_running()?;
        let reopened = app_processes(ctx)?;
        ensure!(
            reopened.len() == 1,
            "after the {step} and an open, the app runs as {} processes",
            reopened.len()
        );
        ensure!(
            !apps.contains(&reopened[0]),
            "after the {step} and a quit, the app process from before the install still runs"
        );
        let shown = shown_build(ctx)?;
        ensure!(
            names_build(&shown, to),
            "after the {step} and an open, Diagnostics shows `{shown}`; the installed build is {to}"
        );
        wait_daemon_build(ctx, to)?;
        installed_as(ctx, &format!("{step}-open-again"), to)?;
        ctx.shot(&format!("{step}-open-again"))?;
    }
    Ok(())
}

// -- What an install leaves ---------------------------------------------

/// What an install of `version` leaves, whichever build of the app is
/// open: the app, one set of jobs that runs that build, the command,
/// and one login item.
fn installed_as(ctx: &Ctx, step: &str, version: &str) -> Result<(), Failure> {
    let app = app_version(ctx)?;
    ensure!(
        app == version,
        "after the {step}, {APP_PATH} is the build {app}, expected {version}"
    );
    one_set_of_jobs(ctx, step, version)?;

    let cli = ctx.vapor_ok("--version")?;
    ensure!(
        names_build(&cli, version),
        "after the {step}, `vapor --version` prints `{}`, expected the build {version}",
        cli.trim()
    );
    let service: Value = serde_json::from_str(&ctx.vapor_ok("service status --json")?)?;
    ensure!(
        service["status"] == STATUS_RUNNING && service["supervisorInstalled"] == true,
        "after the {step}, `vapor service status` gives {service}"
    );
    let link = ctx.guest.sh_ok(&format!("readlink '{CLI_PATH}'"))?;
    ensure!(
        link.trim() == names::MACOS_INSTALLED_CLI_PATH,
        "after the {step}, {CLI_PATH} links to `{}`, expected {}",
        link.trim(),
        names::MACOS_INSTALLED_CLI_PATH
    );
    one_login_item(ctx, step)
}

/// The job files of Vapor in the three folders of launchd, and the jobs
/// with its labels: exactly the two of the build, each file with its
/// program in the installed app, and both running.
fn one_set_of_jobs(ctx: &Ctx, step: &str, version: &str) -> Result<(), Failure> {
    let prefix = names::MACOS_BUNDLE_ID;
    let files = ctx.guest.sh_ok(&format!(
        "find ~/Library/LaunchAgents /Library/LaunchAgents /Library/LaunchDaemons \
         -maxdepth 1 -name '{prefix}*' 2>/dev/null | sed \"s|^$HOME/|~/|\" | sort"
    ))?;
    let files: Vec<&str> = files.lines().collect();
    let expected = [
        format!("~/Library/LaunchAgents/{DAEMON_LABEL}.plist"),
        format!("~/Library/LaunchAgents/{SUPERVISOR_LABEL}.plist"),
    ];
    ensure!(
        files == expected,
        "after the {step}, the job files of Vapor are {files:?}, expected {expected:?}"
    );
    for label in [DAEMON_LABEL, SUPERVISOR_LABEL] {
        let program = ctx.guest.sh_ok(&format!(
            "plutil -extract ProgramArguments.0 raw -o - ~/Library/LaunchAgents/{label}.plist"
        ))?;
        ensure!(
            program.trim().starts_with(&format!("{APP_PATH}/")),
            "after the {step}, the job {label} runs `{}`, which is not in {APP_PATH}",
            program.trim()
        );
    }

    let jobs = ctx.guest.sh_ok(&format!(
        "launchctl list | awk 'index($3, \"{prefix}\") == 1 {{ print $3 }}' | sort"
    ))?;
    let jobs: Vec<&str> = jobs.lines().collect();
    ensure!(
        jobs == [DAEMON_LABEL, SUPERVISOR_LABEL],
        "after the {step}, launchd has the jobs {jobs:?} of Vapor, expected {DAEMON_LABEL} and {SUPERVISOR_LABEL}"
    );
    ensure!(
        ctx.job_runs(DAEMON_LABEL) && ctx.job_runs(SUPERVISOR_LABEL),
        "after the {step}, a job of {version} does not run"
    );
    Ok(())
}

/// The records of the background task manager of macOS: exactly one of
/// the app and one of each job. macOS records a job some seconds after
/// launchd has it, so the check waits until each has a record. The last
/// dump goes with the evidence.
fn one_login_item(ctx: &Ctx, step: &str) -> Result<(), Failure> {
    let app_line = format!("Bundle Identifier: {}", names::MACOS_BUNDLE_ID);
    // The identifier of a job record is its type, a dot, and its label.
    let counts = |dump: &str| {
        let job = |label: &str| {
            let end = format!(".{label}");
            records(dump, |line| {
                line.strip_prefix("Identifier: ")
                    .is_some_and(|identifier| identifier.ends_with(&end))
            })
        };
        [
            (
                "login items of the app",
                records(dump, |line| line == app_line),
            ),
            ("records of the daemon job", job(DAEMON_LABEL)),
            ("records of the supervisor job", job(SUPERVISOR_LABEL)),
        ]
    };
    let mut dump = String::new();
    let recorded = wait_until(
        PROCESS_TIMEOUT,
        "macOS to record the app and both jobs",
        || {
            dump = ctx
                .guest
                .sh_ok("sudo sfltool dumpbtm 2>/dev/null")
                .unwrap_or_default();
            counts(&dump).iter().all(|(_, count)| *count >= 1)
        },
    );
    fs::write(ctx.dir().join(format!("btm-{step}.txt")), &dump)?;
    recorded?;
    for (what, count) in counts(&dump) {
        ensure!(
            count == 1,
            "after the {step}, macOS has {count} {what}, expected one (btm-{step}.txt)"
        );
    }
    Ok(())
}

/// How many records of `sfltool dumpbtm` have a line that `matches`. A
/// record starts with a line such as `#3:`.
fn records(dump: &str, matches: impl Fn(&str) -> bool) -> usize {
    let mut count = 0;
    let mut matched = false;
    for line in dump.lines().map(str::trim) {
        let starts_record = line
            .strip_prefix('#')
            .and_then(|rest| rest.strip_suffix(':'))
            .is_some_and(|number| number.parse::<u32>().is_ok());
        if starts_record {
            matched = false;
        } else if !matched && matches(line) {
            matched = true;
            count += 1;
        }
    }
    count
}

// -- Builds -------------------------------------------------------------

/// The build of the app on disk, from its bundle.
fn app_version(ctx: &Ctx) -> Result<String, Failure> {
    Ok(ctx
        .guest
        .sh_ok(&format!(
            "plutil -extract VaporVersion raw -o - '{APP_PATH}/Contents/Info.plist'"
        ))?
        .trim()
        .to_string())
}

/// Whether `text`, such as `vapor 0.2.0 (abc1234)`, names `version` as
/// one word, so 0.2.0-alpha.1 is not found in 0.2.0-alpha.10.
fn names_build(text: &str, version: &str) -> bool {
    text.split(|c: char| c.is_whitespace() || c == '(' || c == ')')
        .any(|word| word == version)
}

/// Waits until the daemon that answers is the build `version`.
fn wait_daemon_build(ctx: &Ctx, version: &str) -> Result<(), Failure> {
    let expected = format!("vapord/{version}");
    wait_until(
        UPDATE_TIMEOUT,
        &format!("the daemon of the build {version} to answer"),
        || {
            ctx.status()
                .is_some_and(|status| status["daemon"] == expected.as_str())
        },
    )
}

/// The process ids of the app.
fn app_processes(ctx: &Ctx) -> Result<Vec<u32>, Failure> {
    let output = ctx.guest.sh("pgrep -x Vapor")?;
    Ok(String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter_map(|line| line.trim().parse().ok())
        .collect())
}

/// The build that Diagnostics of the open app shows, which is the code
/// that runs, whatever is on disk.
fn shown_build(ctx: &Ctx) -> Result<String, Failure> {
    ctx.open_main_window()?;
    ctx.app().click(SIDEBAR_DIAGNOSTICS, Some(MAIN_WINDOW))?;
    let shown = ctx
        .app()
        .wait_for(DIAGNOSTICS_VERSION, Some(MAIN_WINDOW))?
        .text()
        .to_string();
    ctx.app().click(CLOSE_BUTTON, Some(MAIN_WINDOW))?;
    wait_until(PROCESS_TIMEOUT, "the main window to close", || {
        ctx.app().lacks(MAIN_WINDOW, None)
    })?;
    Ok(shown)
}

// -- What the user had --------------------------------------------------

fn configuration(ctx: &Ctx) -> Result<Value, Failure> {
    Ok(serde_json::from_str(&ctx.guest.sh_ok(&format!(
        "cat ~/.vapor/{CONFIGURATION_FILE_NAME}"
    ))?)?)
}

/// Every key of the settings from before the install has its value. A
/// build may add a key; that is a note.
fn configuration_kept(ctx: &mut Ctx, step: &str, before: &Value) -> Result<(), Failure> {
    let after = configuration(ctx)?;
    let (Some(before), Some(after)) = (before.as_object(), after.as_object()) else {
        return Err(Failure::new(format!(
            "after the {step}, {CONFIGURATION_FILE_NAME} is not an object"
        )));
    };
    for (key, value) in before {
        ensure!(
            after.get(key) == Some(value),
            "after the {step}, `{key}` in {CONFIGURATION_FILE_NAME} is {:?}, before it was {value}",
            after.get(key)
        );
    }
    let added: Vec<&String> = after
        .keys()
        .filter(|key| !before.contains_key(*key))
        .collect();
    if !added.is_empty() {
        ctx.note(format!(
            "after the {step}, {CONFIGURATION_FILE_NAME} has the new keys {added:?}"
        ));
    }
    Ok(())
}

/// Writes a new file into the local folder and waits until the cloud
/// folder has it.
fn sync_new_file(ctx: &Ctx, name: &str, files: &mut Vec<String>) -> Result<(), Failure> {
    ctx.guest
        .sh_ok(&format!("echo '{name}' > ~/{LOCAL_ROOT}/{name}.txt"))?;
    wait_until(
        SYNC_TIMEOUT,
        &format!("`{name}.txt` to reach the cloud folder"),
        || {
            ctx.guest.succeeds(&format!(
                "test \"$(cat ~/{CLOUD_ROOT}/{name}.txt 2>/dev/null)\" = '{name}'"
            ))
        },
    )?;
    files.push(name.to_string());
    Ok(())
}

/// Both folders hold exactly the files that synced before the install,
/// each with its content.
fn files_kept(ctx: &Ctx, step: &str, files: &[String]) -> Result<(), Failure> {
    let mut expected: Vec<String> = files.iter().map(|name| format!("{name}.txt")).collect();
    expected.sort();
    for root in [LOCAL_ROOT, CLOUD_ROOT] {
        let listing = ctx.guest.sh_ok(&format!("ls -1 ~/{root} | sort"))?;
        let listing: Vec<&str> = listing.lines().collect();
        ensure!(
            listing == expected,
            "after the {step}, ~/{root} holds {listing:?}, expected {expected:?}"
        );
        for name in files {
            ensure!(
                ctx.guest
                    .succeeds(&format!("test \"$(cat ~/{root}/{name}.txt)\" = '{name}'")),
                "after the {step}, ~/{root}/{name}.txt changed"
            );
        }
    }
    Ok(())
}

// -- The state database -------------------------------------------------

/// The folder of the state database of the profile.
fn state_dir(ctx: &Ctx) -> Result<String, Failure> {
    let found = ctx.guest.sh_ok(&format!(
        "find ~/.vapor/state -name {SQLITE_DATABASE_FILE_NAME} -type f"
    ))?;
    let found: Vec<&str> = found.lines().collect();
    ensure!(
        found.len() == 1,
        "the runtime directory holds {} state databases, expected one: {found:?}",
        found.len()
    );
    Ok(found[0]
        .rsplit_once('/')
        .map_or(".", |(dir, _)| dir)
        .to_string())
}

fn schema_version(ctx: &Ctx) -> Result<u32, Failure> {
    let dir = state_dir(ctx)?;
    let version = ctx.guest.sh_ok(&format!(
        "sqlite3 -readonly '{dir}/{SQLITE_DATABASE_FILE_NAME}' 'SELECT schema_version FROM schema_meta'"
    ))?;
    version
        .trim()
        .parse()
        .map_err(|_| Failure::new(format!("the schema version reads `{}`", version.trim())))
}

/// How many lines of the logs of the daemon say that it set a database
/// aside.
fn set_aside_lines(ctx: &Ctx) -> Result<usize, Failure> {
    // `grep -c` prints 0 and fails when no line matches.
    let count = ctx.guest.sh_ok(&format!(
        "cat ~/.vapor/logs/{DAEMON_LOG_FILE_NAME}* 2>/dev/null | grep -c '{SET_ASIDE_LINE}' || true"
    ))?;
    count
        .trim()
        .parse()
        .map_err(|_| Failure::new(format!("cannot count the lines of the log: `{count}`")))
}

/// How many databases were set aside next to the state database: of
/// the schema version `schema`, or of any.
fn set_aside(ctx: &Ctx, schema: Option<u32>) -> Result<usize, Failure> {
    let dir = state_dir(ctx)?;
    let version = schema.map_or("*".to_string(), |schema| format!("{schema}-*"));
    let count = ctx.guest.sh_ok(&format!(
        "find '{dir}' -maxdepth 1 -name '{SQLITE_DATABASE_FILE_NAME}.schema-v{version}' | wc -l"
    ))?;
    count
        .trim()
        .parse()
        .map_err(|_| Failure::new(format!("cannot count the databases set aside: `{count}`")))
}
