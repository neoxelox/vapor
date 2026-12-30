//! The shell contract of the built `vapor` binary: exit codes, what
//! goes to stdout and what to stderr, and the `--json` shapes the app
//! shells parse, exercised by spawning the real executable against a
//! throwaway runtime directory. No daemon is started, so every test
//! runs on every CI OS; the daemon paths belong to Tier E2E.

use std::io::Write;
use std::path::Path;
use std::process::{Command, Output, Stdio};

use tempfile::TempDir;
use vapor_shared::constants::profile::DEFAULT_PROFILE_ID as FIRST;

/// The secrets program of every test that sets none of its own:
/// `false` finds no secret and keeps none, so no test reaches the
/// keychain or a secret store of whoever runs the tests.
const NO_STORE: &str = "false";

/// Runs the binary with the throwaway directory as its runtime
/// directory and as its home directory, so no `~` path is in reach, and
/// with a secrets program that keeps nothing.
fn vapor(home: &Path, args: &[&str]) -> Output {
    command(home, args).output().expect("vapor binary runs")
}

/// The command that [`vapor`] runs, for a test that sets more of its
/// environment.
fn command(home: &Path, args: &[&str]) -> Command {
    command_of(env!("CARGO_BIN_EXE_vapor"), home, args)
}

fn command_of(program: &str, home: &Path, args: &[&str]) -> Command {
    let mut command = Command::new(program);
    command
        .args(args)
        .env("VAPOR_DIR", home)
        .env("VAPOR_ENV", "dev")
        .env("HOME", home)
        .env("USERPROFILE", home)
        .env(
            vapor_shared::constants::env::VAPOR_SECRETS_COMMAND,
            NO_STORE,
        )
        // Where the systemd units of a user are looked for before the
        // home directory: with it set, `vapor doctor` would read the
        // units of whoever runs the tests.
        .env_remove("XDG_CONFIG_HOME");
    command
}

fn stdout(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

fn json(output: &Output) -> serde_json::Value {
    serde_json::from_str(&stdout(output)).unwrap_or_else(|error| {
        panic!(
            "stdout is not JSON ({error}): {:?} / stderr {:?}",
            stdout(output),
            stderr(output)
        )
    })
}

#[test]
fn version_prints_one_line_and_exits_zero() {
    let home = TempDir::new().expect("home");
    let output = vapor(home.path(), &["version"]);
    assert!(output.status.success());
    let printed = stdout(&output);
    assert_eq!(printed.trim().lines().count(), 1, "{printed:?}");
    assert!(printed.contains(env!("CARGO_PKG_VERSION")), "{printed:?}");
    assert!(stderr(&output).is_empty());
}

#[test]
fn help_names_every_command() {
    let home = TempDir::new().expect("home");
    let output = vapor(home.path(), &["--help"]);
    assert!(output.status.success());
    let help = stdout(&output);
    for command in [
        "init",
        "run",
        "status",
        "profiles",
        "folders",
        "ignored",
        "blocked",
        "config",
        "service",
        "decisions",
        "trash",
        "doctor",
        "report",
    ] {
        assert!(help.contains(command), "help lacks {command}: {help}");
    }
}

#[test]
fn an_unknown_command_is_a_usage_error_on_stderr() {
    let home = TempDir::new().expect("home");
    let output = vapor(home.path(), &["frobnicate"]);
    assert_eq!(output.status.code(), Some(2), "clap's usage exit code");
    assert!(stdout(&output).is_empty());
    assert!(stderr(&output).contains("frobnicate"));
}

#[test]
fn status_without_a_daemon_fails_with_the_reason_on_stderr_only() {
    let home = TempDir::new().expect("home");
    let output = vapor(home.path(), &["status"]);
    assert_eq!(output.status.code(), Some(1));
    assert!(
        stdout(&output).is_empty(),
        "stdout must stay clean for scripts"
    );
    let message = stderr(&output);
    assert!(message.starts_with("vapor: "), "{message:?}");
    // On an OS whose IPC transport has not shipped the reason is the
    // transport, not a missing daemon.
    assert!(
        message.contains("daemon") || message.contains("transport"),
        "{message:?}"
    );
    // The same holds with --json: an error never prints half a document.
    let output = vapor(home.path(), &["status", "--json"]);
    assert_eq!(output.status.code(), Some(1));
    assert!(stdout(&output).is_empty());
}

/// With a throwaway home no service manager is reached, so the command
/// fails before it reads a job.
#[test]
fn a_service_command_that_fails_prints_one_line_on_stderr_and_no_json() {
    let home = TempDir::new().expect("home");
    let output = vapor(home.path(), &["service", "uninstall", "--json"]);
    assert_eq!(output.status.code(), Some(1));
    assert!(stdout(&output).is_empty(), "{:?}", stdout(&output));
    let message = stderr(&output);
    assert!(message.starts_with("vapor: "), "{message:?}");
    assert_eq!(message.trim_end().lines().count(), 1, "{message:?}");
}

/// A list of processes shows `vapors`, so a person can start it by hand.
/// Only the arguments that the CLI gives it do anything.
#[cfg(any(target_os = "macos", target_os = "linux"))]
#[test]
fn the_supervisor_started_by_hand_says_what_it_is_and_touches_nothing() {
    let home = TempDir::new().expect("home");
    let start = |arguments: &[&str]| {
        command_of(env!("CARGO_BIN_EXE_vapors"), home.path(), arguments)
            .output()
            .expect("vapors runs")
    };
    for arguments in [
        &[][..],
        &["--help"],
        &["service", "uninstall"],
        &["service", "check"],
        &["service", "check", "--loop", "--now"],
    ] {
        let output = start(arguments);
        assert_eq!(output.status.code(), Some(2), "{arguments:?}");
        assert_eq!(
            stderr(&output).trim_end(),
            "vapors: this is a part of Vapor that starts by itself; use `vapor service status` \
             to see it"
        );
        assert!(output.stdout.is_empty(), "{arguments:?}");
    }
    let version = stdout(&start(&["--version"]));
    let of_the_cli = stdout(&vapor(home.path(), &["--version"]));
    assert_eq!(
        version.trim_end(),
        of_the_cli.trim_end().replacen("vapor ", "vapors ", 1)
    );
    assert_eq!(
        std::fs::read_dir(home.path()).expect("home").count(),
        0,
        "it made a file"
    );
}

/// The job of launchd names the CLI, which becomes the `vapors` next to it.
/// One that does not start, or that is of another build because an install
/// stopped in the middle, leaves the work to the CLI.
#[cfg(any(target_os = "macos", target_os = "linux"))]
#[test]
fn the_cli_becomes_only_a_supervisor_that_starts_and_is_of_its_build() {
    // Another process writes each program. One that this process has open for
    // writing can reach the child of another test, and does not start then.
    let sh = |script: &str, arguments: [&str; 2]| {
        let mut shell = Command::new("sh");
        let made = shell.args(["-c", script, "sh"]).args(arguments).status();
        assert!(made.expect("sh").success(), "{script}");
    };
    let home = TempDir::new().expect("home");
    let programs = TempDir::new().expect("programs");
    let cli = programs.path().join("vapor");
    let place = |path: &Path| path.to_str().expect("UTF-8").to_string();
    sh(
        r#"cp "$1" "$2""#,
        [env!("CARGO_BIN_EXE_vapor"), &place(&cli)],
    );
    std::fs::write(programs.path().join("vapord"), "").expect("a daemon to find");
    let version = stdout(&vapor(home.path(), &["--version"]));
    let of_this_build = version.trim_end().replacen("vapor ", "vapors ", 1);
    let supervise = |supervisor: Option<String>| {
        let program = programs.path().join("vapors");
        let _ = std::fs::remove_file(&program);
        if let Some(text) = supervisor {
            sh(
                r#"printf '%s' "$1" > "$2" && chmod 755 "$2""#,
                [&text, &place(&program)],
            );
        }
        let cli = &place(&cli);
        let arguments = ["service", "check", "--loop", "--interval", "7"];
        command_of(cli, home.path(), &arguments)
            .output()
            .expect("vapor runs")
    };
    let program = |version: &str, end: &str| {
        Some(format!(
            "#!/bin/sh\nif [ \"$1\" = --version ]; then echo '{version}'; {end}; fi\necho \"became it: $*\"\n"
        ))
    };

    let became = supervise(program(&of_this_build, "exit 0"));
    assert_eq!(
        stdout(&became).trim_end(),
        "became it: service check --loop --interval 7"
    );
    // The CLI does the work itself: with a home of its own it finds that it
    // reaches no service manager.
    for (what, supervisor, says) in [
        ("missing", None, None),
        (
            "of another build",
            program("vapors 0.0.0 (old)", "exit 0"),
            Some("another build"),
        ),
        (
            "killed at its start",
            program(&of_this_build, "kill -9 $$"),
            Some("it ended with"),
        ),
        (
            "no program",
            Some("no program".to_string()),
            Some("vapors is not used"),
        ),
    ] {
        let itself = supervise(supervisor);
        assert_eq!(itself.status.code(), Some(0), "{what}: {}", stderr(&itself));
        assert!(!stdout(&itself).contains("became"), "{what}");
        assert!(
            stderr(&itself).contains("service manager was not reached"),
            "{what}: {}",
            stderr(&itself)
        );
        assert!(
            says.is_none_or(|says| stderr(&itself).contains(says)),
            "{what}: {}",
            stderr(&itself)
        );
    }
}

/// The exit codes of `core/cli/README.md`, command by command, on a
/// fresh runtime directory with no daemon.
#[test]
fn each_command_ends_with_its_documented_exit_code() {
    let home = TempDir::new().expect("home");
    let cases: &[(&[&str], i32)] = &[
        // 0: done, and "nothing to do" counts.
        (&["version"], 0),
        (&["config", "get", "provider"], 0),
        (&["profiles", "list"], 0),
        // A check that finds a problem did its work.
        (&["profiles", "check", "--local", "Cargo.toml/below"], 0),
        (&["folders", "list", "--provider", "filesystem"], 0),
        (&["decisions", "list"], 0),
        (&["trash", "list"], 0),
        (&["trash", "empty", "--yes"], 0),
        (&["ignored"], 0),
        (&["blocked"], 0),
        (&["auth", "status"], 0),
        (&["logs"], 0),
        // 1: it could not be done.
        (&["config", "get", "nope"], 1),
        (&["config", "set", "nope", "1"], 1),
        (&["profiles", "link", "nope"], 1),
        (&["profiles", "enable", "nope"], 1),
        (&["profiles", "remove", "nope", "--yes"], 1),
        (&["profiles", "rename", "nope", "Name"], 1),
        (&["profiles", "set", "nope", "--mode", "two-way"], 1),
        (
            &[
                "profiles",
                "set",
                "nope",
                "--resource-limits-cpu-percent",
                "5",
            ],
            1,
        ),
        (&["decisions", "show", "99"], 1),
        (&["decisions", "resolve", "99", "--choose", "skip"], 1),
        (&["trash", "restore", "99"], 1),
        (&["init"], 1),
        (&["folders", "list"], 1),
        (&["auth", "account"], 1),
        // 1: the commands that need the daemon, with none running.
        (&["status"], 1),
        (&["pause"], 1),
        (&["resume"], 1),
        (&["reconcile"], 1),
        (&["timeline"], 1),
        // The statistics need none: the file answers, also one that is not
        // there yet.
        (&["stats"], 0),
        (&["stats", "--range", "week", "--json", "--full"], 0),
        (&["stats", "--profile", "nope"], 1),
        (&["stats", "--profile", ""], 1),
        (&["stats", "--full"], 2),
        (&["stats", "--export", "--profile", FIRST], 2),
        (&["diagnostics"], 1),
        // 2: a command line that is wrong.
        (&["nope"], 2),
        (&["status", "--nope"], 2),
        (&["profiles", "rename", "only-an-id"], 2),
        (&["profiles", "set", FIRST, "two-way"], 2),
        (&["profiles", "set", FIRST, "--idle-boost-enabled"], 2),
        (&["config", "set", "provider"], 2),
        (&["init", "--stdin", "--token", "-"], 2),
    ];
    for (args, expected) in cases {
        let output = vapor(home.path(), args);
        assert_eq!(
            output.status.code(),
            Some(*expected),
            "vapor {}: stdout {:?}, stderr {:?}",
            args.join(" "),
            stdout(&output),
            stderr(&output)
        );
        if *expected != 0 {
            assert!(
                !stderr(&output).is_empty(),
                "vapor {} says nothing on stderr",
                args.join(" ")
            );
        }
    }
}

#[test]
fn config_round_trips_and_types_its_keys() {
    let home = TempDir::new().expect("home");
    let set = vapor(home.path(), &["config", "set", "timelineLimit", "250"]);
    assert!(set.status.success(), "{}", stderr(&set));
    let get = vapor(home.path(), &["config", "get", "timelineLimit"]);
    assert!(get.status.success());
    assert_eq!(stdout(&get).trim(), "250");
    assert!(
        home.path().join("vapor.json").is_file(),
        "the file lives under VAPOR_DIR"
    );

    let bad_type = vapor(home.path(), &["config", "set", "timelineLimit", "lots"]);
    assert_eq!(bad_type.status.code(), Some(1));
    assert!(stdout(&bad_type).is_empty());
    assert!(
        stderr(&bad_type).contains("timelineLimit"),
        "{}",
        stderr(&bad_type)
    );

    let unknown = vapor(home.path(), &["config", "set", "noSuchKey", "1"]);
    assert_eq!(unknown.status.code(), Some(1));
    assert!(
        stderr(&unknown).contains("noSuchKey"),
        "{}",
        stderr(&unknown)
    );

    let structured = vapor(
        home.path(),
        &["config", "set", "trash", "{\"retentionDays\": 7}"],
    );
    assert!(structured.status.success(), "{}", stderr(&structured));
    let not_json = vapor(home.path(), &["config", "set", "trash", "retentionDays=7"]);
    assert_eq!(not_json.status.code(), Some(1));
    assert!(stderr(&not_json).contains("JSON"), "{}", stderr(&not_json));
}

#[test]
fn profiles_set_an_install_up_without_a_daemon_and_never_ask_without_a_terminal() {
    let home = TempDir::new().expect("home");
    let listed = vapor(home.path(), &["profiles", "list", "--json"]);
    assert!(listed.status.success());
    assert_eq!(json(&listed)["profiles"], serde_json::json!([]));

    let local = home.path().join("local");
    let cloud = home.path().join("cloud");
    std::fs::create_dir(&local).expect("the folder that push-only copies from");
    let added = vapor(
        home.path(),
        &[
            "profiles",
            "add",
            "--local",
            &local.to_string_lossy(),
            "--cloud",
            &cloud.to_string_lossy(),
            "--mode",
            "push-only",
        ],
    );
    assert!(added.status.success(), "{}", stderr(&added));
    let text = stdout(&added);
    assert!(text.contains(&format!("Added profile {FIRST}")), "{text}");
    assert!(
        text.contains("vapor decisions list"),
        "with no terminal a one-way mode is left for the daemon to ask: {text}"
    );
    assert!(!cloud.exists(), "adding a profile creates no folder");

    // One edit of one profile: the result on stdout. A refusal has exit
    // code 1, as `{code, message}` on stdout with `--json`, and on
    // stderr without.
    let disabled = vapor(home.path(), &["profiles", "disable", FIRST, "--json"]);
    assert!(disabled.status.success(), "{}", stderr(&disabled));
    assert_eq!(json(&disabled)["profile"]["enabled"], false);
    assert_eq!(json(&disabled)["changed"], true);
    let renamed = vapor(home.path(), &["profiles", "rename", FIRST, "Home"]);
    assert!(renamed.status.success(), "{}", stderr(&renamed));
    assert!(
        stdout(&renamed).contains("\"Home\""),
        "{}",
        stdout(&renamed)
    );
    let enabled = vapor(home.path(), &["profiles", "enable", FIRST]);
    assert!(enabled.status.success(), "{}", stderr(&enabled));
    let set = vapor(
        home.path(),
        &["profiles", "set", FIRST, "--mode", "two-way", "--json"],
    );
    assert!(set.status.success(), "{}", stderr(&set));
    assert_eq!(json(&set)["profile"]["syncMode"], "two-way");
    assert_eq!(json(&set)["changed"], true);
    let nothing = vapor(home.path(), &["profiles", "set", FIRST]);
    assert_eq!(nothing.status.code(), Some(1));
    assert!(stderr(&nothing).contains("nothing to change"));

    // The limits of one profile: the values on stdout, and a value
    // outside its range refused with exit code 1 and nothing written.
    let limited = vapor(
        home.path(),
        &[
            "profiles",
            "set",
            FIRST,
            "--resource-limits-cpu-percent",
            "5",
            "--idle-boost-enabled",
            "off",
            "--json",
        ],
    );
    assert!(limited.status.success(), "{}", stderr(&limited));
    assert_eq!(json(&limited)["changed"], true);
    assert_eq!(
        json(&limited)["profile"]["resourceLimits"],
        serde_json::json!({ "cpuPercent": 5 })
    );
    assert_eq!(
        json(&limited)["profile"]["idleBoost"],
        serde_json::json!({ "enabled": false })
    );
    let too_much = vapor(
        home.path(),
        &[
            "profiles",
            "set",
            FIRST,
            "--resource-limits-cpu-percent",
            "500",
            "--json",
        ],
    );
    assert_eq!(too_much.status.code(), Some(1));
    assert!(stderr(&too_much).is_empty(), "{}", stderr(&too_much));
    let refused = json(&too_much);
    assert_eq!(refused["code"], "invalid-request", "{refused}");
    assert!(
        refused["message"]
            .as_str()
            .is_some_and(|message| message.contains("from 1 to 100")),
        "{refused}"
    );
    // A negative number is refused the same way: the command names the
    // range, where the option parser would name an unknown option.
    let negative = vapor(
        home.path(),
        &[
            "profiles",
            "set",
            FIRST,
            "--idle-boost-min-idle-seconds",
            "-1",
        ],
    );
    assert_eq!(negative.status.code(), Some(1), "{}", stderr(&negative));
    assert!(
        stderr(&negative).contains("0 or more"),
        "{}",
        stderr(&negative)
    );
    let listed = vapor(home.path(), &["profiles", "list", "--json"]);
    assert_eq!(
        json(&listed)["profiles"][0]["resourceLimits"],
        serde_json::json!({ "cpuPercent": 5 }),
        "a refused value changes nothing"
    );
    let followed = vapor(
        home.path(),
        &[
            "profiles",
            "set",
            FIRST,
            "--resource-limits-cpu-percent",
            "null",
            "--idle-boost-enabled",
            "null",
        ],
    );
    assert!(followed.status.success(), "{}", stderr(&followed));
    assert!(
        stdout(&followed).contains("follows the global values"),
        "{}",
        stdout(&followed)
    );
    let listed = vapor(home.path(), &["profiles", "list", "--json"]);
    assert!(
        json(&listed)["profiles"][0].get("resourceLimits").is_none(),
        "{}",
        stdout(&listed)
    );
    for change in [
        &["profiles", "enable", "nope", "--json"][..],
        &["profiles", "disable", "nope", "--json"],
        &["profiles", "rename", "nope", "Name", "--json"],
        &["profiles", "set", "nope", "--mode", "two-way", "--json"],
        &["profiles", "link", "nope", "--json"],
    ] {
        let unknown = vapor(home.path(), change);
        assert_eq!(unknown.status.code(), Some(1), "{change:?}");
        assert!(stderr(&unknown).is_empty(), "{}", stderr(&unknown));
        let refused = json(&unknown);
        assert_eq!(refused["code"], "profile-unknown", "{refused}");
        assert!(
            refused["message"]
                .as_str()
                .is_some_and(|message| message.contains("no profile 'nope'")),
            "{refused}"
        );
    }
    let unknown = vapor(home.path(), &["profiles", "enable", "nope"]);
    assert_eq!(unknown.status.code(), Some(1));
    assert!(stdout(&unknown).is_empty(), "{}", stdout(&unknown));
    assert!(stderr(&unknown).contains("no profile 'nope'"));

    // No terminal and no --yes: remove does not guess a confirmation.
    let unconfirmed = vapor(home.path(), &["profiles", "remove", FIRST]);
    assert_eq!(unconfirmed.status.code(), Some(1));
    assert!(stderr(&unconfirmed).contains("--yes"));
    let removed = vapor(home.path(), &["profiles", "remove", FIRST, "--yes"]);
    assert!(removed.status.success(), "{}", stderr(&removed));
    let listed = vapor(home.path(), &["profiles", "list"]);
    assert!(stdout(&listed).contains("vapor init"));
}

#[test]
fn a_folder_that_overlaps_the_runtime_files_is_refused_in_a_command_and_in_the_file() {
    let temp = TempDir::new().expect("temp");
    let home = temp.path().join("vapor-data");
    let local = temp.path().to_string_lossy().into_owned();
    let add = |local: &str| {
        vapor(
            &home,
            &[
                "profiles",
                "add",
                "--provider",
                "gdrive",
                "--local",
                local,
                "--cloud",
                "/Vapor",
            ],
        )
    };
    let databases = home.join("state").join("profiles");
    for folder in [&local, &databases.to_string_lossy().into_owned()] {
        let refused = add(folder);
        assert_eq!(refused.status.code(), Some(1), "{}", stdout(&refused));
        assert!(
            stderr(&refused).contains("holds files that Vapor itself works with"),
            "{}",
            stderr(&refused)
        );
    }

    let added = add(&temp.path().join("docs").to_string_lossy());
    assert!(added.status.success(), "{}", stderr(&added));
    let file = home.join("vapor.json");
    let mut config: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&file).expect("vapor.json")).expect("JSON");
    config["localRoot"] = local.into();
    std::fs::write(&file, config.to_string()).expect("an edit by hand");
    let edited = vapor(&home, &["profiles", "set", FIRST, "--mode", "two-way"]);
    assert_eq!(edited.status.code(), Some(1), "{}", stdout(&edited));
    assert!(
        stderr(&edited).contains("holds files that Vapor itself works with"),
        "{}",
        stderr(&edited)
    );
}

/// `vapor <args>` with `input` on its standard input.
fn vapor_given(home: &Path, args: &[&str], input: &serde_json::Value) -> Output {
    let mut child = command(home, args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("vapor binary runs");
    let mut stdin = child.stdin.take().expect("stdin");
    stdin
        .write_all(input.to_string().as_bytes())
        .expect("stdin is read");
    drop(stdin);
    child.wait_with_output().expect("vapor binary ends")
}

#[test]
fn the_folders_of_a_profile_are_listed_and_checked_before_anything_is_written() {
    let temp = TempDir::new().expect("temp");
    let home = temp.path().join("vapor-data");
    let disk = vapor_shared::paths::canonicalize(temp.path())
        .expect("the test folder")
        .join("disk");
    let at = |name: &str| disk.join(name).display().to_string();
    for folder in ["Caf\u{e9}/menu", "Photos", ".settings"] {
        std::fs::create_dir_all(disk.join(folder)).expect("folder");
    }
    std::fs::write(disk.join("notes.txt"), "notes").expect("file");
    let top = disk.display().to_string();

    let listed = json(&vapor(
        &home,
        &[
            "folders",
            "list",
            "--provider",
            "filesystem",
            "--path",
            &top,
            "--json",
        ],
    ));
    assert_eq!(
        listed,
        serde_json::json!({
            "provider": "filesystem",
            "path": top,
            "parent": disk.parent().expect("a parent").display().to_string(),
            "folders": [
                { "name": "Caf\u{e9}", "path": at("Caf\u{e9}"), "sameName": 1 },
                { "name": "Photos", "path": at("Photos"), "sameName": 1 },
            ],
            "truncated": false,
        })
    );
    // An argument can have its accents in another form; a value on
    // stdin is the name.
    let typed = json(&vapor(
        &home,
        &[
            "folders",
            "list",
            "--provider",
            "filesystem",
            "--path",
            &at("Cafe\u{301}"),
            "--json",
        ],
    ));
    assert_eq!(typed["path"], at("Caf\u{e9}"));
    let list = |values: &serde_json::Value| {
        vapor_given(&home, &["folders", "list", "--stdin", "--json"], values)
    };
    let given = json(&list(
        &serde_json::json!({ "provider": "filesystem", "path": at("Caf\u{e9}") }),
    ));
    assert_eq!(given["path"], at("Caf\u{e9}"));
    assert_eq!(given["folders"][0]["name"], "menu");
    for (values, code) in [
        (
            serde_json::json!({ "provider": "filesystem", "path": at("gone") }),
            "folder-gone",
        ),
        (
            serde_json::json!({ "provider": "filesystem", "path": at("notes.txt") }),
            "not-a-folder",
        ),
        (serde_json::json!({ "folder": top }), "invalid-request"),
        (serde_json::json!({}), "invalid-request"),
    ] {
        let refused = list(&values);
        assert_eq!(refused.status.code(), Some(1), "{values}");
        assert_eq!(stderr(&refused), "", "{values}");
        assert_eq!(json(&refused)["code"], code, "{values}");
    }

    let check = |values: &serde_json::Value| {
        let checked = vapor_given(&home, &["profiles", "check", "--stdin", "--json"], values);
        assert!(checked.status.success(), "{}", stderr(&checked));
        json(&checked)
    };
    assert_eq!(
        check(&serde_json::json!({ "local": at("Photos"), "cloud": at("new/inside") })),
        serde_json::json!({
            "local": { "path": at("Photos"), "state": "exists" },
            "cloud": { "path": at("new/inside"), "state": "new" },
            "problems": [],
        })
    );
    let one_in_the_other = serde_json::json!({ "local": top, "cloud": at("Photos") });
    let problems = check(&one_in_the_other);
    assert_eq!(problems["problems"][0]["code"], "folder-overlap");
    assert!(!home.exists(), "a look writes nothing");

    // What the check says is what the command that writes refuses.
    let refused = vapor_given(
        &home,
        &["profiles", "add", "--stdin", "--json"],
        &one_in_the_other,
    );
    assert_eq!(refused.status.code(), Some(1));
    assert_eq!(stderr(&refused), "");
    assert_eq!(
        json(&refused),
        serde_json::json!({
            "code": problems["problems"][0]["code"],
            "message": problems["problems"][0]["message"],
        })
    );
    assert!(!home.join("vapor.json").exists());
}

#[test]
fn a_change_from_an_app_keeps_its_letters_gives_its_question_and_refuses_with_a_code() {
    use serde_json::json as values;
    let temp = TempDir::new().expect("temp");
    let home = temp.path().join("vapor-data");
    let disk = vapor_shared::paths::canonicalize(temp.path())
        .expect("the test folder")
        .join("disk");
    let at = |name: &str| disk.join(name).display().to_string();
    for folder in ["local", "shared"] {
        std::fs::create_dir_all(disk.join(folder)).expect("folder");
    }
    let given = |args: &[&str], values: serde_json::Value| vapor_given(&home, args, &values);
    let added = given(
        &["profiles", "add", "--stdin", "--json"],
        values!({ "local": at("local"), "cloud": at("cloud") }),
    );
    assert!(added.status.success(), "{}", stderr(&added));
    let rename = ["profiles", "rename", FIRST, "--stdin", "--json"];
    let set = ["profiles", "set", FIRST, "--stdin", "--json"];

    // What stdin gives keeps its letters: a name, and a cloud folder
    // that is made later.
    let renamed = given(&rename, values!({ "name": "Caf\u{e9}" }));
    assert!(renamed.status.success(), "{}", stderr(&renamed));
    assert_eq!(json(&renamed)["profile"]["name"], "Caf\u{e9}");
    let moved = given(&set, values!({ "cloud": at("Cafe\u{301}") }));
    assert!(moved.status.success(), "{}", stderr(&moved));
    assert_eq!(json(&moved)["profile"]["cloudRoot"], at("Cafe\u{301}"));
    for (args, values) in [
        (&rename[..], values!({})),
        (
            &["profiles", "rename", FIRST, "Home", "--stdin", "--json"],
            values!({ "name": "Other" }),
        ),
        (&set, values!({ "folder": at("local") })),
    ] {
        let refused = given(args, values.clone());
        assert_eq!(refused.status.code(), Some(1), "{values}");
        assert_eq!(stderr(&refused), "", "{values}");
        assert_eq!(json(&refused)["code"], "invalid-request", "{values}");
    }

    // A one-way mode gives the question that the profile waits for, the
    // same one at each look, until it has its answer. The folder that it
    // copies from has to exist.
    let missing = given(&set, values!({ "mode": "pull-only" }));
    assert_eq!(
        json(&missing)["code"],
        "folder-missing",
        "{}",
        stdout(&missing)
    );
    std::fs::create_dir(at("Cafe\u{301}")).expect("the cloud folder");
    let mirror = given(&set, values!({ "mode": "pull-only" }));
    assert!(mirror.status.success(), "{}", stderr(&mirror));
    let question = json(&mirror)["question"].clone();
    assert_eq!(question["kind"], "one-way-mode", "{question}");
    assert_eq!(question["profileId"], FIRST, "{question}");
    assert_eq!(question["options"][0]["key"], "enable", "{question}");
    let again = json(&given(&set, values!({ "mode": "pull-only" })));
    assert_eq!(again["changed"], false, "{again}");
    assert_eq!(again["question"]["id"], question["id"], "{again}");
    assert_eq!(again["question"]["mark"], question["mark"], "{again}");

    // `check --id` checks with the mode of that profile: a folder that
    // a pull-only profile cannot share with another one.
    let other = given(
        &["profiles", "add", "--stdin", "--json"],
        values!({ "id": "other", "local": at("shared"), "cloud": at("cloud-other") }),
    );
    assert!(other.status.success(), "{}", stderr(&other));
    let checked = json(&given(
        &["profiles", "check", "--stdin", "--json"],
        values!({ "id": FIRST, "local": at("shared") }),
    ));
    assert_eq!(checked["problems"][0]["code"], "folder-shared", "{checked}");
    // `set` refuses it with the same code.
    let shared = given(&set, values!({ "local": at("shared") }));
    assert_eq!(shared.status.code(), Some(1), "{}", stdout(&shared));
    assert_eq!(
        json(&shared)["code"],
        "folder-shared",
        "{}",
        stdout(&shared)
    );
    // A folder among the files of Vapor: what `check` says again.
    let among_its_files = home.join("state").join("mine").display().to_string();
    let checked = json(&given(
        &["profiles", "check", "--stdin", "--json"],
        values!({ "id": FIRST, "local": among_its_files }),
    ));
    assert_eq!(
        checked["problems"][0]["code"], "folder-overlap",
        "{checked}"
    );
    let inside = given(&set, values!({ "local": among_its_files }));
    assert_eq!(inside.status.code(), Some(1), "{}", stdout(&inside));
    assert_eq!(
        json(&inside),
        values!({
            "code": checked["problems"][0]["code"],
            "message": checked["problems"][0]["message"],
        })
    );

    let answered = vapor(
        &home,
        &[
            "decisions",
            "resolve",
            &question["id"].to_string(),
            "--profile",
            FIRST,
            "--choose",
            "enable",
            "--mark",
            question["mark"].as_str().expect("a mark"),
            "--json",
        ],
    );
    assert!(answered.status.success(), "{}", stdout(&answered));
    let enabled = json(&vapor(&home, &["profiles", "enable", FIRST, "--json"]));
    assert!(enabled.get("question").is_none(), "{enabled}");

    // A disabled profile asks nothing until it starts, and two-way asks
    // nothing.
    let disabled = vapor(&home, &["profiles", "disable", FIRST, "--json"]);
    assert!(disabled.status.success(), "{}", stderr(&disabled));
    let quiet = json(&given(&set, values!({ "mode": "push-only" })));
    assert!(quiet.get("question").is_none(), "{quiet}");
    let started = json(&vapor(&home, &["profiles", "enable", FIRST, "--json"]));
    assert_eq!(started["question"]["kind"], "one-way-mode", "{started}");
    let two_way = json(&given(&set, values!({ "mode": "two-way" })));
    assert!(two_way.get("question").is_none(), "{two_way}");
}

#[test]
fn init_sets_an_install_up_and_a_second_run_changes_nothing() {
    let home = TempDir::new().expect("home");
    let local = home.path().join("local");
    let cloud = home.path().join("cloud");
    // `--auto-launch off` in each call that could register a service:
    // a test never does that to the host. The last call needs none: the
    // answer is in `vapor.json` by then, and the service follows it.
    // The service manager is reached only from the home of the account,
    // so from this home an off writes the key and says so.

    // Nobody to ask and no folders: a refusal, and nothing written.
    let refused = vapor(home.path(), &["init", "--auto-launch", "off", "--json"]);
    assert_eq!(refused.status.code(), Some(1));
    assert_eq!(stderr(&refused), "");
    let refusal = json(&refused);
    assert_eq!(refusal["code"], "invalid-request");
    assert!(
        refusal["message"]
            .as_str()
            .is_some_and(|message| message.contains("--local <path> --cloud <path>")),
        "{refusal}"
    );
    assert!(!home.path().join("vapor.json").exists());

    let first = vapor(
        home.path(),
        &[
            "init",
            "--local",
            &local.to_string_lossy(),
            "--cloud",
            &cloud.to_string_lossy(),
            "--auto-launch",
            "off",
            "--json",
        ],
    );
    assert!(first.status.success(), "{}", stderr(&first));
    let report = json(&first);
    assert_eq!(report["initialized"], true, "{report}");
    let states: Vec<(&str, &str)> = report["steps"]
        .as_array()
        .expect("steps")
        .iter()
        .map(|step| {
            (
                step["step"].as_str().expect("step"),
                step["state"].as_str().expect("state"),
            )
        })
        .collect();
    assert_eq!(
        states,
        [
            ("profile", "done"),
            ("sign-in", "not-needed"),
            ("service", "off"),
        ]
    );
    // Only macOS and Linux have a service manager to reach.
    let reaches = cfg!(any(target_os = "macos", target_os = "linux"));
    if reaches {
        let service = &report["steps"][2]["detail"];
        assert!(
            service.as_str().is_some_and(
                |detail| detail.contains("the service manager was not reached: HOME is")
            ),
            "{report}"
        );
    }
    assert_eq!(report["profiles"][0]["id"], FIRST);
    assert!(report.get("daemon").is_none(), "no daemon runs: {report}");
    assert!(!local.exists(), "init creates no folder");

    // The second run changes nothing and says so in words.
    let written = std::fs::read_to_string(home.path().join("vapor.json")).expect("config");
    let second = vapor(home.path(), &["init"]);
    assert!(second.status.success(), "{}", stderr(&second));
    let text = stdout(&second);
    assert!(text.starts_with("Vapor is initialized.\n"), "{text}");
    assert!(text.contains("daemon: not running"), "{text}");
    assert!(
        !reaches || text.contains("the service manager was not reached"),
        "{text}"
    );
    assert_eq!(
        std::fs::read_to_string(home.path().join("vapor.json")).expect("config"),
        written
    );
}

#[test]
fn init_exits_one_when_nobody_can_sign_in_here() {
    let home = TempDir::new().expect("home");
    // A provider with an account, no terminal for the browser, and no
    // token on stdin: nobody can sign in here, and the command says so
    // with exit code 1.
    let waiting = vapor(
        home.path(),
        &[
            "init",
            "--provider",
            "gdrive",
            "--local",
            &home.path().join("local").to_string_lossy(),
            "--cloud",
            "/Vapor",
            "--auto-launch",
            "off",
            "--json",
        ],
    );
    assert_eq!(waiting.status.code(), Some(1), "{}", stderr(&waiting));
    let report = json(&waiting);
    assert_eq!(report["initialized"], false, "{report}");
    let sign_in = report["steps"]
        .as_array()
        .expect("steps")
        .iter()
        .find(|step| step["step"] == "sign-in")
        .unwrap_or_else(|| panic!("no sign-in step: {report}"));
    match sign_in["state"].as_str() {
        // A store that outlives the command, as the secrets program
        // does: the profile is written, the sign-in waits for a person,
        // and the steps go on to the service, which this home does not
        // reach.
        Some("waits") => {
            assert_eq!(report["profiles"][0]["provider"], "gdrive", "{report}");
            let service = report["steps"]
                .as_array()
                .expect("steps")
                .iter()
                .find(|step| step["step"] == "service")
                .unwrap_or_else(|| panic!("no service step: {report}"));
            assert_eq!(service["state"], "off", "{report}");
            assert!(
                service["detail"]
                    .as_str()
                    .is_some_and(|detail| detail.contains("was not reached")),
                "{report}"
            );
        }
        // A host with no secrets program (Windows): a sign-in would be
        // gone when the command ends, so the step fails with that
        // reason and nothing is written.
        Some("failed") => {
            let detail = sign_in["detail"].as_str().expect("a reason");
            assert!(detail.contains("keeps no sign-in"), "{report}");
            assert_eq!(report["profiles"], serde_json::json!([]), "{report}");
        }
        other => panic!("the sign-in step must wait or fail, got {other:?}: {report}"),
    }

    // A token on the command line is refused before anything runs.
    let on_the_command_line = vapor(home.path(), &["init", "--token", "ya29.test"]);
    assert_eq!(on_the_command_line.status.code(), Some(1));
    let reason = stderr(&on_the_command_line);
    assert!(reason.contains("process list"), "{reason}");
    assert!(
        !reason.contains("ya29"),
        "the refusal must not repeat the token: {reason}"
    );
}

/// Where no secret store opens, a sign-out cannot know whether there was
/// a sign-in, so it refuses with the code that a sign-in gets. The
/// keychain of macOS always opens, so the test runs elsewhere.
#[cfg(not(target_os = "macos"))]
#[test]
fn a_sign_out_where_no_store_opens_is_refused() {
    let home = TempDir::new().expect("home");
    let refused = command(home.path(), &["auth", "logout", "--json"])
        .env_remove(vapor_shared::constants::env::VAPOR_SECRETS_COMMAND)
        .env_remove("DBUS_SESSION_BUS_ADDRESS")
        .output()
        .expect("vapor binary runs");
    assert_eq!(refused.status.code(), Some(1), "{}", stdout(&refused));
    assert_eq!(stderr(&refused), "");
    let refusal = json(&refused);
    assert_eq!(refusal["code"], "store-unavailable", "{refusal}");
    assert!(
        refusal["message"]
            .as_str()
            .is_some_and(|message| message.contains("keeps no sign-in")),
        "{refusal}"
    );
}

/// A sign-in as `--token -` reads it.
#[cfg(unix)]
const TOKEN: &str = r#"{"accessToken":"ya29.test","refreshToken":"1//test","expiresAtMs":1}"#;

/// A home directory whose sign-ins an external program keeps, each one
/// as a file. The program writes down its arguments.
#[cfg(unix)]
struct Keeper {
    home: TempDir,
    // Next to the test binaries: a temporary directory of the host can
    // be on a volume that runs no program.
    _tools: TempDir,
    command: String,
}

#[cfg(unix)]
impl Keeper {
    fn new() -> Self {
        let home = TempDir::new().expect("home");
        let tools = TempDir::new_in(env!("CARGO_TARGET_TMPDIR")).expect("tools");
        let keeper = tools.path().join("keeper.sh");
        // It takes two words before the verb, as a real wrapper can.
        // Another process writes it: a file that this process has open
        // for writing can reach the child of another test thread, and a
        // program that anything has open for writing does not start.
        let made = Command::new("sh")
            .arg("-c")
            .arg(r#"printf '%s' "$2" > "$1" && chmod 700 "$1""#)
            .arg("sh")
            .arg(&keeper)
            .arg(format!(
                "#!/bin/sh\necho \"$@\" >> \"{calls}\"\n[ \"$1\" = \"--vault\" ] && shift 2\nstore=\"{kept}\"\nmkdir -p \"$store\"\ncase \"$1\" in\n  get) [ -f \"$store/$2\" ] || exit 1; cat \"$store/$2\" ;;\n  set) cat > \"$store/$2\" ;;\n  delete) rm -f \"$store/$2\" ;;\n  list) ls \"$store\" ;;\n  *) exit 2 ;;\nesac\n",
                calls = home.path().join("calls.log").display(),
                kept = home.path().join("kept").display(),
            ))
            .status()
            .expect("make the keeper");
        assert!(made.success(), "the keeper is in place");
        Self {
            command: format!("{} --vault team-a", keeper.display()),
            home,
            _tools: tools,
        }
    }

    /// Runs the binary with this keeper. Nothing that waits can hold
    /// the suite: the command has a time limit.
    fn run(&self, args: &[&str], input: Option<&str>) -> Output {
        self.run_in(self.home.path(), self.home.path(), args, input)
    }

    /// The same with this `HOME` and this runtime directory.
    fn run_in(&self, home: &Path, directory: &Path, args: &[&str], input: Option<&str>) -> Output {
        let mut child = Command::new(env!("CARGO_BIN_EXE_vapor"))
            .args(args)
            .env("VAPOR_DIR", directory)
            .env("VAPOR_ENV", "dev")
            .env("HOME", home)
            .env("VAPOR_SECRETS_COMMAND", &self.command)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("vapor binary runs");
        let mut stdin = child.stdin.take().expect("stdin");
        if let Some(input) = input {
            stdin.write_all(input.as_bytes()).expect("input");
        }
        drop(stdin);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
        while child
            .try_wait()
            .expect("vapor binary is waited for")
            .is_none()
        {
            if std::time::Instant::now() >= deadline {
                let _ = child.kill();
                let _ = child.wait();
                panic!("vapor {args:?} did not end within 60 s: it waits on something");
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        child.wait_with_output().expect("vapor binary ends")
    }

    /// The names of the secrets that it keeps.
    fn kept_files(&self) -> Vec<String> {
        std::fs::read_dir(self.home.path().join("kept"))
            .into_iter()
            .flatten()
            .flatten()
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .collect()
    }
}

/// A test or a tool with a `HOME` of its own, and the usual directory in it,
/// can share the store of the account. The plain names in it are the ones of
/// the real install.
#[cfg(unix)]
#[test]
fn a_home_of_its_own_never_reads_or_removes_the_sign_in_of_the_account() {
    let keeper = Keeper::new();
    let kept = keeper.home.path().join("kept");
    std::fs::create_dir(&kept).expect("the store");
    let of_the_account = format!("auth.{FIRST}.gdrive.token");
    std::fs::write(kept.join(&of_the_account), "of the real install").expect("seed");

    // `VAPOR_DIR` counts with its links followed, and `HOME` as it is.
    let home = vapor_shared::paths::canonicalize(keeper.home.path()).expect("home");
    let run = |args: &[&str], input| keeper.run_in(&home, &home.join(".vapor"), args, input);
    let waiting = || json(&run(&["auth", "status", "--json"], None))["pending"].clone();

    assert_eq!(
        waiting(),
        serde_json::json!([]),
        "it reads the real sign-in"
    );
    let login = ["auth", "login", "--provider", "gdrive", "--token", "-"];
    let login = run(&login, Some(TOKEN));
    assert!(login.status.success(), "{}", stderr(&login));
    assert_eq!(
        waiting(),
        serde_json::json!([{ "profileId": FIRST, "provider": "gdrive" }])
    );
    assert_eq!(keeper.kept_files().len(), 2, "{:?}", keeper.kept_files());
    let logout = run(&["auth", "logout"], None);
    assert!(logout.status.success(), "{}", stderr(&logout));

    assert_eq!(keeper.kept_files(), std::slice::from_ref(&of_the_account));
    assert_eq!(
        std::fs::read_to_string(kept.join(of_the_account)).expect("still there"),
        "of the real install"
    );
}

/// Answers one connection as a daemon of an earlier build does, which
/// knows no method that the test asks for, and gives the methods that the
/// command called.
#[cfg(unix)]
fn older_daemon(home: &Path) -> std::sync::mpsc::Receiver<Vec<String>> {
    use vapor_ipc::{ErrorBody, HelloAck, Response, ResponseBody, read_frame, write_frame};
    let socket = home.join(vapor_shared::constants::ipc::SOCKET_FILE_NAME);
    let listener = std::os::unix::net::UnixListener::bind(socket).expect("the socket");
    let (called, calls) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().expect("a connection");
        let (current, minimum) = vapor_ipc::daemon_supported_versions();
        let mut methods = Vec::new();
        while let Ok(Some(frame)) = read_frame(&mut stream) {
            let request: serde_json::Value = serde_json::from_slice(&frame).expect("a request");
            let answer = if request["kind"] == "Hello" {
                Response::Ok(ResponseBody::HelloAck(HelloAck {
                    schema_version: current,
                    supported_min_version: minimum,
                    server_id: "vapord/older".to_string(),
                }))
            } else {
                let method = request["payload"]["method"].as_str().expect("a method");
                methods.push(method.to_string());
                Response::Err(ErrorBody::MethodNotFound(method.to_string()))
            };
            let answer = serde_json::to_vec(&answer).expect("an answer");
            if write_frame(&mut stream, &answer).is_err() {
                break;
            }
        }
        let _ = called.send(methods);
    });
    calls
}

/// The daemon of an earlier build finds a sign-out by itself. The command
/// tells it, and waits for nothing that it cannot say.
#[cfg(unix)]
#[test]
fn a_sign_out_ends_well_with_a_daemon_that_does_not_know_the_message() {
    let keeper = Keeper::new();
    let local = keeper.home.path().join("local").display().to_string();
    let added = keeper.run(
        &[
            "profiles",
            "add",
            "--provider",
            "gdrive",
            "--local",
            &local,
            "--cloud",
            "/Vapor",
        ],
        None,
    );
    assert!(added.status.success(), "{}", stderr(&added));
    let login = keeper.run(&["auth", "login", "--token", "-"], Some(TOKEN));
    assert!(login.status.success(), "{}", stderr(&login));

    let calls = older_daemon(keeper.home.path());
    let logout = keeper.run(&["auth", "logout", "--json"], None);
    assert!(logout.status.success(), "{}", stderr(&logout));
    assert_eq!(stderr(&logout), "");
    assert_eq!(
        json(&logout),
        serde_json::json!({ "profileId": FIRST, "removed": true })
    );
    assert!(keeper.kept_files().is_empty());
    let called = calls
        .recv_timeout(std::time::Duration::from_secs(60))
        .expect("the command told the daemon");
    assert_eq!(called, ["SignInChanged"], "and did not wait for it");
}

/// `VAPOR_SECRETS_COMMAND` names the program that keeps the sign-ins,
/// on macOS as on Linux.
///
/// The first question goes to `vapor doctor`, which reads no secret. A
/// build that ignored the variable fails there, before any command
/// writes one, so no write reaches the keychain of the host.
#[cfg(unix)]
#[test]
fn a_secret_command_keeps_the_sign_in_and_doctor_names_it() {
    let keeper = Keeper::new();
    let home = &keeper.home;
    let run = |args: &[&str], input: Option<&str>| keeper.run(args, input);
    let kept_files = || keeper.kept_files();
    let token = TOKEN;

    // Before any profile and any secret: which store is in use. With no
    // profile, doctor asks the store nothing.
    let doctor = run(&["doctor", "--json"], None);
    let report = json(&doctor);
    let row = report["checks"]
        .as_array()
        .expect("checks")
        .iter()
        .find(|check| check["name"] == "secret-store")
        .expect("the secret-store row");
    assert_eq!(row["status"], "ok", "{row}");
    assert_eq!(
        row["detail"],
        "external command `keeper.sh` (VAPOR_SECRETS_COMMAND); tokens persist across restarts"
    );
    assert!(
        !stdout(&doctor).contains("team-a"),
        "doctor shows an argument of the command"
    );

    // An app signs in before any profile exists. The sign-in waits for
    // the first one, and a logout takes it away.
    let early = run(
        &[
            "auth",
            "login",
            "--provider",
            "gdrive",
            "--token",
            "-",
            "--json",
        ],
        Some(&format!("{token}\n")),
    );
    assert!(early.status.success(), "{}", stderr(&early));
    assert_eq!(
        json(&early),
        serde_json::json!({
            "profileId": FIRST, "provider": "gdrive", "state": "signed-in"
        })
    );
    assert!(!home.path().join("vapor.json").exists());
    let status = json(&run(&["auth", "status", "--json"], None));
    assert_eq!(
        status,
        serde_json::json!({
            "profiles": [],
            "pending": [{ "profileId": FIRST, "provider": "gdrive" }],
            "switching": []
        })
    );
    let logout = run(&["auth", "logout"], None);
    assert!(logout.status.success(), "{}", stderr(&logout));
    assert!(kept_files().is_empty());

    let added = run(
        &[
            "profiles",
            "add",
            "--provider",
            "gdrive",
            "--local",
            &home.path().join("local").to_string_lossy(),
            "--cloud",
            "/Vapor",
        ],
        None,
    );
    assert!(added.status.success(), "{}", stderr(&added));

    let login = run(
        &["auth", "login", "--token", "-"],
        Some(&format!("{token}\n")),
    );
    assert!(login.status.success(), "{}", stderr(&login));
    let said = format!("{}{}", stdout(&login), stderr(&login));
    assert!(
        said.contains(&format!("Signed profile {FIRST} in to Google Drive.")),
        "{said}"
    );
    let files = kept_files();
    assert_eq!(files.len(), 1, "{files:?}");
    assert!(
        files[0].ends_with(&format!("auth.{FIRST}.gdrive.token")),
        "{files:?}"
    );
    assert_eq!(
        std::fs::read_to_string(home.path().join("kept").join(&files[0])).expect("the kept secret"),
        token
    );

    let status = json(&run(&["auth", "status", "--json"], None));
    assert_eq!(status["profiles"][0]["state"], "signed-in", "{status}");

    let logout = run(&["auth", "logout", "--json"], None);
    assert!(logout.status.success(), "{}", stderr(&logout));
    assert_eq!(
        json(&logout),
        serde_json::json!({ "profileId": FIRST, "removed": true })
    );
    assert!(kept_files().is_empty());
    let status = json(&run(&["auth", "status", "--json"], None));
    assert_eq!(status["profiles"][0]["state"], "signed-out", "{status}");
    // Nothing to remove is no failure.
    let again = run(&["auth", "logout", "--json"], None);
    assert!(again.status.success(), "{}", stderr(&again));
    assert_eq!(
        json(&again),
        serde_json::json!({ "profileId": FIRST, "removed": false })
    );

    // A sign-in made before its profile goes when the profile is then
    // written for another provider.
    let args = |line: &'static str| line.split(' ').collect::<Vec<_>>();
    let early = run(
        &args("auth login --profile disk --provider gdrive --token -"),
        Some(&format!("{token}\n")),
    );
    assert!(early.status.success(), "{}", stderr(&early));
    assert_eq!(kept_files().len(), 1);
    let mut disk = args("profiles add --id disk --provider filesystem");
    let local = home.path().join("disk");
    let cloud = home.path().join("cloud");
    let (local, cloud) = (local.to_string_lossy(), cloud.to_string_lossy());
    disk.extend(["--local", &local, "--cloud", &cloud]);
    let added = run(&disk, None);
    assert!(added.status.success(), "{}", stderr(&added));
    assert!(kept_files().is_empty());

    // The token went in on standard input, in every call.
    let called = std::fs::read_to_string(home.path().join("calls.log")).expect("the calls");
    assert!(called.contains("set "), "{called}");
    assert!(!called.contains("ya29.test"), "{called}");
}

/// Two commands change the provider of a profile: the sign-in to the
/// new one, which waits, and the change, which takes the sign-in of the
/// provider before away.
#[cfg(unix)]
#[test]
fn a_sign_in_and_a_set_change_the_provider_of_a_profile() {
    let keeper = Keeper::new();
    let home = keeper.home.path();
    let args = |line: &'static str| line.split(' ').collect::<Vec<_>>();
    let ok = |args: &[&str], input: Option<&str>| {
        let output = keeper.run(args, input);
        assert!(output.status.success(), "{args:?}: {}", stdout(&output));
        assert_eq!(stderr(&output), "", "{args:?}");
        json(&output)
    };
    let refused = |args: &[&str], input: Option<&str>| {
        let output = keeper.run(args, input);
        assert_eq!(output.status.code(), Some(1), "{args:?}");
        json(&output)
    };
    let written = || std::fs::read_to_string(home.join("vapor.json")).expect("vapor.json");

    let (local, cloud) = (home.join("local"), home.join("cloud"));
    let (local, cloud) = (local.to_string_lossy(), cloud.to_string_lossy());
    let mut add = args("profiles add --id work --provider filesystem --json");
    add.extend(["--local", &local, "--cloud", &cloud]);
    ok(&add, None);
    let before = written();

    // With no sign-in to the new provider nothing changes, and with no
    // id the sign-in could be for another profile.
    let set = args("profiles set work --stdin --json");
    let to_drive = r#"{"provider":"gdrive","cloud":"/Vapor"}"#;
    let answer = refused(&set, Some(to_drive));
    assert_eq!(answer["code"], "sign-in-required", "{answer}");
    let answer = refused(
        &args("auth login --provider gdrive --token - --json"),
        Some(TOKEN),
    );
    assert_eq!(answer["code"], "invalid-request", "{answer}");
    assert!(keeper.kept_files().is_empty());

    let login = ok(
        &args("auth login --profile work --provider gdrive --token - --json"),
        Some(TOKEN),
    );
    assert_eq!(login["provider"], "gdrive", "{login}");
    assert_eq!(
        ok(&args("auth status --json"), None),
        serde_json::json!({
            "profiles": [{ "profileId": "work", "provider": "filesystem", "state": "not-needed" }],
            "pending": [],
            "switching": [{ "profileId": "work", "provider": "gdrive" }]
        })
    );
    assert_eq!(written(), before, "the profile keeps its provider");
    // The provider that the profile has, by its name, asks nobody.
    assert_eq!(
        ok(&args("trash copy --clear --json"), None),
        serde_json::json!({ "keptEdit": false })
    );
    assert_eq!(
        ok(&args("auth account --provider filesystem --json"), None),
        serde_json::json!({ "profileId": "work", "provider": "filesystem", "email": null })
    );

    let changed = ok(&set, Some(to_drive));
    assert_eq!(changed["profile"]["provider"], "gdrive", "{changed}");
    assert_eq!(
        ok(&args("auth status --json"), None),
        serde_json::json!({
            "profiles": [{ "profileId": "work", "provider": "gdrive", "state": "signed-in" }],
            "pending": [],
            "switching": []
        })
    );

    // Another cloud folder of the same provider keeps the sign-in.
    ok(&set, Some(r#"{"provider":"gdrive","cloud":"/Vapor/Work"}"#));
    assert_eq!(keeper.kept_files().len(), 1);

    let back = serde_json::json!({ "provider": "filesystem", "cloud": cloud }).to_string();
    let changed = ok(&set, Some(&back));
    assert_eq!(changed["profile"]["provider"], "filesystem", "{changed}");
    assert!(keeper.kept_files().is_empty());
    assert_eq!(written(), before);
}

#[test]
fn a_token_on_the_command_line_is_refused_and_never_stored() {
    let home = TempDir::new().expect("home");
    let added = vapor(
        home.path(),
        &[
            "profiles",
            "add",
            "--provider",
            "gdrive",
            "--local",
            &home.path().join("local").to_string_lossy(),
            "--cloud",
            "/Vapor",
        ],
    );
    assert!(added.status.success(), "{}", stderr(&added));

    let login = vapor(home.path(), &["auth", "login", "--token", "ya29.test"]);
    assert_eq!(login.status.code(), Some(1));
    let reason = stderr(&login);
    assert!(reason.contains("process list"), "{reason}");
    assert!(reason.contains("--token -"), "{reason}");
    assert!(
        !reason.contains("ya29"),
        "the refusal must not repeat the token: {reason}"
    );
    assert!(stdout(&login).is_empty());

    for command in [&["auth", "login"][..], &["init"]] {
        let refused = vapor(
            home.path(),
            &[command, &["--token", "ya29.test", "--json"]].concat(),
        );
        assert_eq!(refused.status.code(), Some(1), "{command:?}");
        assert_eq!(stderr(&refused), "", "{command:?}");
        assert_eq!(json(&refused)["code"], "invalid-request", "{command:?}");
        assert!(!stdout(&refused).contains("ya29"), "{command:?}");
    }
}

#[test]
fn the_providers_are_listed_before_anything_is_set_up() {
    let home = TempDir::new().expect("home");
    let listed = vapor(home.path(), &["providers", "--json"]);
    assert!(listed.status.success(), "{}", stderr(&listed));
    let report = json(&listed);
    let providers: Vec<_> = report["providers"]
        .as_array()
        .expect("providers")
        .iter()
        .map(|provider| (provider["id"].as_str(), provider["signIn"].as_bool()))
        .collect();
    assert_eq!(
        providers,
        [
            (Some("filesystem"), Some(false)),
            (Some("gdrive"), Some(true))
        ]
    );
    assert_eq!(std::fs::read_dir(home.path()).expect("home").count(), 0);
}

#[test]
fn decisions_and_trash_are_empty_and_well_formed_on_a_fresh_home() {
    let home = TempDir::new().expect("home");
    let decisions = vapor(home.path(), &["decisions", "list", "--json"]);
    assert!(decisions.status.success(), "{}", stderr(&decisions));
    let report = json(&decisions);
    assert_eq!(report["decisions"], serde_json::json!([]));
    assert_eq!(report["skippedProfiles"], serde_json::json!([]));

    let text = vapor(home.path(), &["decisions", "list"]);
    assert!(text.status.success());
    assert_eq!(stdout(&text).trim(), "No pending decisions.");

    let trash = vapor(home.path(), &["trash", "list", "--json"]);
    assert!(trash.status.success(), "{}", stderr(&trash));
    assert_eq!(
        json(&trash),
        serde_json::json!({ "entries": [], "places": [], "unread": [], "problems": [] })
    );

    let missing = vapor(
        home.path(),
        &["decisions", "resolve", "7", "--choose", "skip"],
    );
    assert_eq!(missing.status.code(), Some(1));
    assert!(stderr(&missing).contains("7"), "{}", stderr(&missing));
    // Emptying the trash cannot be undone: with no terminal to ask on,
    // it needs an explicit yes.
    let unconfirmed = vapor(home.path(), &["trash", "empty"]);
    assert_eq!(unconfirmed.status.code(), Some(1));
    assert!(
        stderr(&unconfirmed).contains("--yes"),
        "{}",
        stderr(&unconfirmed)
    );
    let confirmed = vapor(home.path(), &["trash", "empty", "--yes", "--json"]);
    assert!(confirmed.status.success());
    assert_eq!(json(&confirmed)["removed"], 0);

    let missing = vapor(home.path(), &["trash", "restore", "nope"]);
    assert_eq!(missing.status.code(), Some(1));
    assert!(stderr(&missing).contains("nope"), "{}", stderr(&missing));
}

/// A refused trash command is an answer that is a no: with `--json` it
/// goes to stdout alone, with a code, and else to stderr alone.
#[test]
fn a_refused_trash_command_gives_a_code_on_stdout_with_json() {
    let home = TempDir::new().expect("home");
    let restore: &[&str] = &["trash", "restore", "nope"];
    let empty: &[&str] = &[
        "trash",
        "empty",
        "--yes",
        "--profile",
        FIRST,
        "--location",
        "device",
        "--mark",
        "0123456789abcdef",
    ];
    for (args, code, message) in [
        (restore, "trash-gone", "no trash holds entry nope"),
        (
            empty,
            "trash-changed",
            &format!(
                "the trash of profile {FIRST} on this device holds other items than the list \
                 with this mark, or it cannot be read; nothing was removed. List it again with \
                 `vapor trash list`"
            ),
        ),
    ] {
        let text = vapor(home.path(), args);
        assert_eq!(text.status.code(), Some(1), "{args:?}");
        assert!(stdout(&text).is_empty(), "{args:?}");
        assert_eq!(stderr(&text), format!("vapor: {message}\n"));

        let answer = vapor(home.path(), &[args, &["--json"]].concat());
        assert_eq!(answer.status.code(), Some(1), "{args:?}");
        assert!(stderr(&answer).is_empty(), "{}", stderr(&answer));
        assert_eq!(
            json(&answer),
            serde_json::json!({ "code": code, "message": message })
        );
    }

    // With no `vapor.json` to read, no one knows the mode of a profile,
    // so a restore refuses before it looks.
    std::fs::write(home.path().join("vapor.json"), "{").expect("damage");
    let answer = vapor(home.path(), &["trash", "restore", "nope", "--json"]);
    assert_eq!(answer.status.code(), Some(1));
    assert_eq!(json(&answer)["code"], "configuration-unreadable");
}

/// A removal that is refused, and an id that a removal still holds, give
/// a code the same way.
#[test]
fn a_refused_removal_and_an_id_that_is_not_free_yet_give_a_code_with_json() {
    let home = TempDir::new().expect("home");
    let add = |id: &str, flags: &[&str]| {
        let side = |side: &str| home.path().join(side).join(id).display().to_string();
        let (local, cloud) = (side("local"), side("cloud"));
        let args = [
            "profiles", "add", "--id", id, "--local", &local, "--cloud", &cloud,
        ];
        vapor(home.path(), &[&args, flags].concat())
    };
    // Two removals that the daemon has not ended.
    let removals = home.path().join("state").join("removals");
    std::fs::create_dir_all(&removals).expect("folder");
    for id in [FIRST, "work"] {
        std::fs::write(
            removals.join(format!("{id}.json")),
            r#"{"committed": true}"#,
        )
        .expect("order");
    }

    let refused = |output: std::process::Output, code: &str| {
        assert_eq!(output.status.code(), Some(1), "{code}");
        assert!(stderr(&output).is_empty(), "{}", stderr(&output));
        let answer = json(&output);
        assert_eq!(answer["code"], code);
        answer["message"].as_str().expect("a message").to_string()
    };
    let run = |args: &[&str]| vapor(home.path(), args);
    let local = home.path().join("local").display().to_string();
    let cloud = home.path().join("cloud").display().to_string();
    refused(
        run(&["init", "--local", &local, "--cloud", &cloud, "--json"]),
        "removal-open",
    );
    // A sign-in for a profile that does not exist yet goes to an id too.
    let login = ["auth", "login", "--provider", "gdrive", "--json"];
    for id in [&[][..], &["--profile", "work"]] {
        refused(run(&[&login[..], id].concat()), "removal-open");
    }
    let added = add("home", &[]);
    assert!(added.status.success(), "{}", stderr(&added));
    let config = std::fs::read_to_string(home.path().join("vapor.json")).expect("config");
    refused(
        run(&["profiles", "remove", "home", "--json"]),
        "removal-unconfirmed",
    );
    refused(
        run(&["profiles", "remove", "nope", "--yes", "--json"]),
        "profile-unknown",
    );
    let open = refused(add("work", &["--json"]), "removal-open");
    // With no `--json` the same words go to stderr alone.
    for output in [
        add("work", &[]),
        run(&["auth", "login", "--profile", "work"]),
    ] {
        assert_eq!(output.status.code(), Some(1));
        assert!(stdout(&output).is_empty(), "{}", stdout(&output));
        assert_eq!(stderr(&output), format!("vapor: {open}\n"));
    }
    assert_eq!(
        std::fs::read_to_string(home.path().join("vapor.json")).expect("config"),
        config,
        "a refusal changes nothing"
    );

    // With no daemon the command ends an open removal itself, and the
    // id is free.
    let ended = run(&["profiles", "remove", "work", "--yes", "--json"]);
    assert_eq!(json(&ended)["removed"], "work", "{}", stderr(&ended));
    assert_eq!(json(&ended)["ending"], false, "{}", stdout(&ended));
    let added = add("work", &[]);
    assert!(added.status.success(), "{}", stderr(&added));

    std::fs::write(home.path().join("vapor.json"), "{").expect("damage");
    refused(
        run(&["profiles", "remove", "home", "--yes", "--json"]),
        "configuration-unreadable",
    );
}

/// A mark is the one of one profile and one place, and an empty that
/// takes it asks nothing.
#[test]
fn a_mark_needs_yes_and_the_profile_and_the_place() {
    let home = TempDir::new().expect("home");
    let partners: [&[&str]; 3] = [&["--yes"], &["--profile", FIRST], &["--location", "cloud"]];
    for missing in 0..partners.len() {
        let mut args = vec!["trash", "empty", "--mark", "0123456789abcdef", "--json"];
        for (index, partner) in partners.iter().enumerate() {
            if index != missing {
                args.extend_from_slice(partner);
            }
        }
        let output = vapor(home.path(), &args);
        assert_eq!(output.status.code(), Some(2), "{args:?}");
        assert!(stdout(&output).is_empty(), "{args:?}");
        assert!(
            stderr(&output).contains(partners[missing][0]),
            "{args:?}: {}",
            stderr(&output)
        );
    }
}

/// Writes a `vapor.json` with the profile `photos`, and gives its state
/// database.
fn photos(home: &Path) -> vapor_daemon::state_db::DurableStateDb {
    std::fs::write(
        home.join("vapor.json"),
        serde_json::json!({
            "profiles": [{
                "id": "photos",
                "localRoot": home.join("Photos"),
                "cloudRoot": home.join("Cloud"),
            }],
        })
        .to_string(),
    )
    .expect("config");
    let database =
        vapor_shared::runtime_paths::profile_database_path_in(&home.join("state"), "photos");
    std::fs::create_dir_all(database.parent().expect("a parent")).expect("state directory");
    vapor_daemon::state_db::DurableStateDb::open(&database).expect("state database")
}

/// Each option says what it loses, by the settings of the moment when
/// the command runs: the question was stored before the trash went off.
/// The mark of the question follows.
#[test]
fn each_option_of_a_decision_says_what_it_loses_now() {
    use std::time::{Duration, UNIX_EPOCH};
    use vapor_daemon::state_db::{DecisionOption, DecisionScope};
    let home = TempDir::new().expect("home");
    let mut db = photos(home.path());
    let asked = UNIX_EPOCH + Duration::from_secs(1_700_000_000);
    let option = |key: &str| DecisionOption {
        key: key.to_string(),
        label: format!("Label of {key}"),
    };
    let mut ask = |kind: &str, options: &[DecisionOption]| {
        db.create_decision(
            kind,
            DecisionScope::Profile,
            None,
            "Which one?",
            options,
            &serde_json::json!({ "side": "local" }),
            asked,
        )
        .expect("question")
    };
    let known = ask(
        "type-mismatch",
        &["keep-both", "prefer-local", "prefer-cloud"].map(option),
    );
    // A question of another build: one kind and one option that this
    // build has no rule for.
    let unknown = ask("new-kind", &["keep-both"].map(option));
    let half_known = ask("type-mismatch", &["new-option"].map(option));
    drop(db);

    let shown = |id: i64| {
        let output = vapor(
            home.path(),
            &["decisions", "show", &id.to_string(), "--json"],
        );
        assert!(output.status.success(), "{}", stderr(&output));
        json(&output)
    };
    let expected = |loss: &str, mark: &serde_json::Value| {
        serde_json::json!({
            "profileId": "photos",
            "id": known,
            "mark": mark,
            "kind": "type-mismatch",
            "scope": "profile",
            "path": null,
            "question": "Which one?",
            "options": [
                { "key": "keep-both", "label": "Label of keep-both", "loss": "none" },
                { "key": "prefer-local", "label": "Label of prefer-local", "loss": loss },
                { "key": "prefer-cloud", "label": "Label of prefer-cloud", "loss": loss },
            ],
            "evidence": { "side": "local" },
            "createdAtMs": 1_700_000_000_000_u64,
            "resolvedAtMs": null,
            "choice": null,
            "appliedAtMs": null,
        })
    };
    let mut marks = Vec::new();
    for (trash, loss) in [("true", "trash"), ("false", "permanent")] {
        let set = vapor(home.path(), &["config", "set", "trash.enabled", trash]);
        assert!(set.status.success(), "{}", stderr(&set));
        let question = shown(known);
        marks.push(question["mark"].clone());
        assert_eq!(question, expected(loss, &question["mark"]));
        let listed = json(&vapor(home.path(), &["decisions", "list", "--json"]));
        let of = |id: i64| {
            listed["decisions"]
                .as_array()
                .expect("decisions")
                .iter()
                .find(|decision| decision["id"] == id)
                .unwrap_or_else(|| panic!("no decision {id}: {listed}"))
        };
        assert_eq!(*of(known), question);
        for id in [unknown, half_known] {
            assert_eq!(of(id)["options"][0]["loss"], "permanent", "{listed}");
            assert_eq!(shown(id)["options"][0]["loss"], "permanent");
        }
    }
    assert!(marks[0].is_string() && marks[0] != marks[1], "{marks:?}");

    let words = stdout(&vapor(
        home.path(),
        &["decisions", "show", &known.to_string()],
    ));
    assert!(words.contains("Loses nothing."), "{words}");
    assert!(
        words.contains("What it removes or overwrites is gone for good."),
        "{words}"
    );

    let answered = vapor(
        home.path(),
        &[
            "decisions",
            "resolve",
            &known.to_string(),
            "--choose",
            "keep-both",
            "--json",
        ],
    );
    assert!(answered.status.success(), "{}", stderr(&answered));
    let answered = json(&answered);
    let mut wanted = expected("permanent", &marks[1]);
    wanted["choice"] = "keep-both".into();
    wanted["resolvedAtMs"] = answered["resolvedAtMs"].clone();
    assert!(answered["resolvedAtMs"].is_u64(), "{answered}");
    assert_eq!(answered, wanted);
}

/// An answer is about the question that its mark was read from. With
/// `--json` each refusal is on stdout, with a code, and nothing is done.
#[test]
fn an_answer_with_the_mark_of_another_question_is_refused() {
    use vapor_daemon::state_db::{DecisionOption, DecisionScope};
    const CHANGED: &str = "versions-changed";
    const CLOSED: &str = "question-closed";
    let home = TempDir::new().expect("home");
    let mut db = photos(home.path());
    let options = ["keep-both", "prefer-cloud"].map(|key| DecisionOption {
        key: key.to_string(),
        label: key.to_string(),
    });
    let id = db
        .create_decision(
            "type-mismatch",
            DecisionScope::Profile,
            None,
            "Which one?",
            &options,
            &serde_json::json!({ "files": 1 }),
            std::time::SystemTime::now(),
        )
        .expect("question");
    let number = id.to_string();
    let mark = || {
        let shown = vapor(home.path(), &["decisions", "show", &number, "--json"]);
        json(&shown)["mark"].as_str().expect("a mark").to_string()
    };
    let answer = |id: &str, choice: &str, more: &[&str]| {
        let args = [
            "decisions",
            "resolve",
            id,
            "--profile=photos",
            "--choose",
            choice,
        ];
        vapor(home.path(), &[&args[..], more].concat())
    };
    let refused = |id: &str, choice: &str, mark: &str, code: &str| {
        let output = answer(id, choice, &["--mark", mark, "--json"]);
        assert_eq!(output.status.code(), Some(1), "{}", stdout(&output));
        assert_eq!(stderr(&output), "", "{code}");
        let refusal = json(&output);
        assert_eq!(refusal["code"], code, "{refusal}");
        refusal["message"].as_str().expect("a message").to_string()
    };

    // The trash goes off, and then the question itself is another one.
    let with_a_trash = mark();
    let off = vapor(home.path(), &["config", "set", "trash.enabled", "false"]);
    assert!(off.status.success(), "{}", stderr(&off));
    refused(&number, "prefer-cloud", &with_a_trash, CHANGED);
    let about_one_file = mark();
    db.update_open_decision(
        id,
        "Which one?",
        &options,
        &serde_json::json!({ "files": 2 }),
        std::time::SystemTime::now(),
    )
    .expect("rewrite");
    let message = refused(&number, "prefer-cloud", &about_one_file, CHANGED);
    let in_text = answer(&number, "prefer-cloud", &["--mark", &about_one_file]);
    assert_eq!(in_text.status.code(), Some(1));
    assert_eq!(stdout(&in_text), "");
    assert_eq!(stderr(&in_text).trim_end(), format!("vapor: {message}"));

    let now = mark();
    refused(&number, "prefer-nothing", &now, "answer-failed");
    refused("99", "prefer-cloud", &now, CLOSED);
    let of_no_profile = vapor(
        home.path(),
        &["decisions", "resolve", "99", "--choose", "skip", "--json"],
    );
    assert_eq!(json(&of_no_profile)["code"], CLOSED);
    let asked = db.decision(id).expect("read").expect("question");
    assert!(asked.is_open(), "a refused answer was recorded: {asked:?}");

    let taken = answer(&number, "prefer-cloud", &["--mark", &now, "--json"]);
    assert!(taken.status.success(), "{}", stdout(&taken));
    assert_eq!(json(&taken)["choice"], "prefer-cloud");

    // A warning about `vapor.json` is for a terminal.
    let config = home.path().join("vapor.json");
    let mut settings: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&config).expect("config")).expect("JSON");
    settings["notASetting"] = true.into();
    std::fs::write(&config, settings.to_string()).expect("config");
    let in_text = stderr(&answer(&number, "prefer-cloud", &[]));
    assert!(in_text.contains("warning: "), "{in_text}");
    refused(&number, "prefer-cloud", &now, CLOSED);
}

/// The versions on the disk count too, with a mark or without: the
/// daemon rewrites a question some seconds after a version changed.
#[test]
fn an_answer_about_versions_that_changed_is_refused_with_a_code() {
    use vapor_daemon::state_db::{DecisionOption, DecisionScope};
    const COPY: &str = "report~conflict-other-mac-1750000000123.md";
    let home = TempDir::new().expect("home");
    let mut db = photos(home.path());
    let root = home.path().join("Photos");
    std::fs::create_dir_all(&root).expect("local folder");
    let original = root.join("report.md");
    std::fs::write(&original, b"one").expect("a version");
    std::fs::write(root.join(COPY), b"two").expect("the other version");
    let id = db
        .create_decision(
            "conflict",
            DecisionScope::Path,
            Some(&original),
            "Which one?",
            &["report.md", COPY].map(|key| DecisionOption {
                key: key.to_string(),
                label: format!("Keep {key}"),
            }),
            // Not the versions that are there.
            &serde_json::json!({ "versions": [] }),
            std::time::SystemTime::now(),
        )
        .expect("question")
        .to_string();
    let shown = vapor(home.path(), &["decisions", "show", &id, "--json"]);
    let mark = json(&shown)["mark"].as_str().expect("a mark").to_string();

    let answer = ["decisions", "resolve", &id, "--choose", "report.md"];
    let refused = vapor(
        home.path(),
        &[&answer[..], &["--mark", &mark, "--json"]].concat(),
    );
    assert_eq!(refused.status.code(), Some(1));
    assert_eq!(stderr(&refused), "");
    let refusal = json(&refused);
    assert_eq!(refusal["code"], "versions-changed", "{refusal}");
    assert!(root.join(COPY).exists(), "a refused answer moved a file");

    // In text, an error leaves stdout alone.
    std::fs::write(&original, b"one, edited again").expect("another edit");
    let refused = vapor(home.path(), &answer);
    assert_eq!(refused.status.code(), Some(1));
    assert_eq!(stdout(&refused), "");
    assert!(stderr(&refused).contains("changed"), "{}", stderr(&refused));
}

/// An option of a conflict is a file name, and an argument of an app
/// arrives with its accents decomposed.
#[test]
fn an_option_in_another_unicode_form_is_the_option() {
    use vapor_daemon::state_db::{DecisionOption, DecisionScope};
    let home = TempDir::new().expect("home");
    let mut db = photos(home.path());
    for (stored, given) in [
        ("caf\u{e9}.txt", "cafe\u{301}.txt"),
        ("cafe\u{301}.txt", "caf\u{e9}.txt"),
    ] {
        let id = db
            .create_decision(
                "type-mismatch",
                DecisionScope::Profile,
                None,
                "Which one stays?",
                &[DecisionOption {
                    key: stored.to_string(),
                    label: "Keep it".to_string(),
                }],
                &serde_json::Value::Null,
                std::time::SystemTime::now(),
            )
            .expect("question")
            .to_string();
        let answered = vapor(
            home.path(),
            &["decisions", "resolve", &id, "--choose", given, "--json"],
        );
        assert!(answered.status.success(), "{}", stdout(&answered));
        assert_eq!(json(&answered)["choice"], stored);
    }
}

/// With a `vapor.json` that names no profile because it cannot be read,
/// an empty list does not say that there is nothing.
#[test]
fn a_list_says_that_the_configuration_cannot_be_read() {
    let home = TempDir::new().expect("home");
    for (contents, reason) in [
        (r#"{ "profiles": ["#, "vapor.json cannot be read: "),
        (
            r#"{ "profiles": "photos" }"#,
            "`profiles` in vapor.json has ",
        ),
        // A write that was cut off. No Vapor writes an empty file.
        ("", "vapor.json is empty: every setting and every profile"),
    ] {
        std::fs::write(home.path().join("vapor.json"), contents).expect("config");
        let listed = json(&vapor(home.path(), &["profiles", "list", "--json"]));
        let problems = &listed["problems"];
        let problem = problems[0].as_str().expect("a problem");
        assert!(problem.contains(reason), "{problem}");

        for args in [
            &["decisions", "list"][..],
            &["decisions", "show", "1", "--profile", "photos"],
            &["decisions", "resolve", "1", "--choose", "keep"],
            &["ignored"],
            &["blocked"],
            &["auth", "status"],
            &["auth", "login"],
            &["auth", "account"],
            &["folders", "list"],
            &["profiles", "check"],
        ] {
            let output = vapor(home.path(), &[args, &["--json"]].concat());
            assert_eq!(output.status.code(), Some(1), "{args:?}");
            assert_eq!(stderr(&output), "", "{args:?}");
            assert_eq!(
                json(&output),
                serde_json::json!({ "code": "configuration-unreadable", "message": problem }),
                "{args:?}"
            );
            let in_text = vapor(home.path(), args);
            assert_eq!(in_text.status.code(), Some(1), "{args:?}");
            assert_eq!(stdout(&in_text), "", "{args:?}");
            assert_eq!(stderr(&in_text).trim_end(), format!("vapor: {problem}"));
        }

        let init = vapor(home.path(), &["init", "--json"]);
        assert_eq!(
            (init.status.code(), stderr(&init)),
            (Some(1), String::new())
        );
        assert_eq!(
            json(&init),
            serde_json::json!({ "code": "configuration-unreadable", "message": problem })
        );

        let trash = vapor(home.path(), &["trash", "list", "--json"]);
        assert!(trash.status.success(), "{}", stderr(&trash));
        assert_eq!(json(&trash)["problems"], *problems);
        let trash = stdout(&vapor(home.path(), &["trash", "list"]));
        assert!(trash.contains(problem), "{trash}");
        // No mode is known, so a restore refuses before it looks: it
        // does not say that the item is gone.
        let restore = vapor(home.path(), &["trash", "restore", "nope", "--json"]);
        assert_eq!(stderr(&restore), "");
        assert_eq!(json(&restore)["code"], "configuration-unreadable");
    }

    // The next write repairs the file that is empty.
    let root = home.path().join("Photos");
    let added = vapor(
        home.path(),
        &[
            "profiles",
            "add",
            "--provider",
            "filesystem",
            "--local",
            &root.to_string_lossy(),
            "--cloud",
            &home.path().join("Cloud").to_string_lossy(),
        ],
    );
    assert!(added.status.success(), "{}", stderr(&added));
    let listed = json(&vapor(home.path(), &["profiles", "list", "--json"]));
    assert_eq!(listed["problems"], serde_json::json!([]));
}

#[test]
fn doctor_json_is_a_check_list_with_a_worst_status() {
    let home = TempDir::new().expect("home");
    let output = vapor(home.path(), &["doctor", "--json"]);
    let report = json(&output);
    let checks = report["checks"].as_array().expect("checks array");
    assert!(!checks.is_empty());
    for check in checks {
        assert!(check["name"].is_string(), "{check}");
        assert!(check["status"].is_string(), "{check}");
    }
    assert!(report["worstStatus"].is_string(), "{report}");
    // No service is installed in the throwaway home, so no platform
    // has a row about lingering.
    assert!(
        checks.iter().all(|check| check["name"] != "linger"),
        "{report}"
    );
    // The throwaway home is not the home of the account, so no service
    // manager is reached, and the service rows say so.
    if cfg!(any(target_os = "macos", target_os = "linux")) {
        for name in ["auto-launch", service_row()] {
            let row = checks
                .iter()
                .find(|check| check["name"] == name)
                .unwrap_or_else(|| panic!("no {name} row: {report}"));
            assert_eq!(row["status"], "warning", "{row}");
            assert!(
                row["detail"]
                    .as_str()
                    .is_some_and(|detail| detail.contains("was not reached")),
                "{row}"
            );
        }
    }
    // The exit code follows the worst check, never the JSON rendering.
    let expected = if report["worstStatus"] == "failure" {
        Some(1)
    } else {
        Some(0)
    };
    assert_eq!(output.status.code(), expected, "{report}");
}

/// The doctor row of the service of this platform.
fn service_row() -> &'static str {
    if cfg!(target_os = "linux") {
        "systemd-unit"
    } else {
        "launch-agent"
    }
}

/// A unit file under a home that is not the home of the account is one
/// that the systemd user manager never reads, so the binary reaches no
/// user manager from there: the unit row says so, and there is no row
/// about lingering, with a display or without. Which hosts get the row
/// is the unit tests of `check_linger` and `linger_wanted`.
#[cfg(target_os = "linux")]
#[test]
fn doctor_reaches_no_user_manager_from_a_home_that_is_not_the_account_home() {
    let home = TempDir::new().expect("home");
    let unit = home.path().join(".config/systemd/user").join(format!(
        "{}.service",
        vapor_shared::constants::service::DAEMON_LABEL
    ));
    std::fs::create_dir_all(unit.parent().expect("a parent")).expect("unit directory");
    std::fs::write(&unit, b"").expect("unit");
    let report = json(
        &command(home.path(), &["doctor", "--json"])
            .env_remove("DISPLAY")
            .env_remove("WAYLAND_DISPLAY")
            .env_remove("SSH_CONNECTION")
            .output()
            .expect("vapor binary runs"),
    );
    let checks = report["checks"].as_array().expect("checks array");
    let row = checks
        .iter()
        .find(|check| check["name"] == "systemd-unit")
        .unwrap_or_else(|| panic!("no unit row: {report}"));
    assert!(
        row["detail"]
            .as_str()
            .is_some_and(|detail| detail.contains("was not reached")),
        "{row}"
    );
    assert!(
        checks.iter().all(|check| check["name"] != "linger"),
        "{report}"
    );
}

#[test]
fn resolving_a_decision_that_does_not_exist_fails_on_stderr() {
    let home = TempDir::new().expect("home");
    let output = vapor(
        home.path(),
        &["decisions", "resolve", "99", "--choose", "report.md"],
    );
    assert_eq!(output.status.code(), Some(1));
    assert!(stdout(&output).is_empty());
    assert!(stderr(&output).contains("99"), "{}", stderr(&output));
}

#[cfg(unix)]
#[test]
fn a_closed_stdout_pipe_ends_the_process_quietly() {
    // `vapor --help | head -c 1`: the reader goes away first. The CLI
    // must die on SIGPIPE like any Unix tool, not panic with a
    // backtrace on stderr.
    use std::io::Read;
    let home = TempDir::new().expect("home");
    let mut child = Command::new(env!("CARGO_BIN_EXE_vapor"))
        .args(["--help"])
        .env("VAPOR_DIR", home.path())
        .env("VAPOR_ENV", "dev")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn");
    let mut first = [0u8; 1];
    child
        .stdout
        .take()
        .expect("stdout")
        .read_exact(&mut first)
        .expect("one byte");
    // Dropping the reader closes the pipe; the child's next write
    // raises SIGPIPE.
    let output = child.wait_with_output().expect("wait");
    let errors = String::from_utf8_lossy(&output.stderr);
    assert!(!errors.contains("panicked"), "{errors}");
}

/// `vapor run` is the `vapord` next to the CLI: one binary is the
/// daemon of an install, whichever command started it. A stand-in for
/// `vapord` proves that it runs in place of the CLI, with the
/// environment and the exit status passed through.
#[cfg(unix)]
#[test]
fn run_becomes_the_vapord_next_to_the_cli() {
    let home = TempDir::new().expect("home");
    // Next to the test binaries: a temporary directory of the host can
    // be on a volume that runs no program.
    let install = TempDir::new_in(env!("CARGO_TARGET_TMPDIR")).expect("install");
    let cli = install.path().join("vapor");
    let daemon = install.path().join("vapord");
    // Another process writes the two programs. A file that this process
    // has open for writing can reach the child of another test thread,
    // and a program that anything has open for writing does not start.
    let made = Command::new("sh")
        .arg("-c")
        .arg(
            r#"cp "$1" "$2" && chmod 755 "$2" &&
               printf '%s\n' '#!/bin/sh' 'echo "stand-in for vapord in $VAPOR_DIR"' 'exit 7' > "$3" &&
               chmod 755 "$3""#,
        )
        .arg("sh")
        .arg(env!("CARGO_BIN_EXE_vapor"))
        .arg(&cli)
        .arg(&daemon)
        .status()
        .expect("make the install");
    assert!(made.success(), "the CLI and the stand-in are in place");

    let output = Command::new(&cli)
        .arg("run")
        .env("VAPOR_DIR", home.path())
        .env("VAPOR_ENV", "dev")
        .env("HOME", home.path())
        .output()
        .expect("vapor run");
    assert_eq!(
        stdout(&output).trim(),
        format!("stand-in for vapord in {}", home.path().display())
    );
    assert_eq!(
        output.status.code(),
        Some(7),
        "the exit status of vapord is the exit status of vapor run"
    );
    assert!(
        !home.path().join("state").exists(),
        "the CLI started no daemon of its own"
    );
}

/// The option of each limit is its key in kebab-case, so a user and an
/// app derive one from the other. The command module spells the option
/// in its messages, and the help of `profiles set` here.
#[test]
fn each_limit_of_a_profile_has_the_option_that_its_key_names() {
    use vapor_cli::commands::profiles::LimitField;
    let home = TempDir::new().expect("home");
    let help = stdout(&vapor(home.path(), &["profiles", "set", "--help"]));
    // The lines that name an option, not the text about it, which can
    // name the option of another command.
    let options: Vec<&str> = help
        .lines()
        .map(str::trim_start)
        .filter(|line| line.starts_with('-'))
        .flat_map(str::split_whitespace)
        .filter(|word| word.starts_with("--"))
        .map(|word| word.trim_end_matches(','))
        .collect();
    for field in LimitField::ALL {
        assert!(
            options.contains(&field.flag().as_str()),
            "no option {} in {options:?}",
            field.flag()
        );
    }
    // The four that `add` has, the limits, `--stdin`, `--json`, and
    // `--help`: an option with no field behind it would be read and
    // dropped.
    let mut distinct = options.clone();
    distinct.sort_unstable();
    distinct.dedup();
    assert_eq!(
        distinct.len(),
        4 + LimitField::ALL.len() + 3,
        "{distinct:?}"
    );

    // A negative number is a value, so the command can refuse it with
    // the range of the field, and clap does not take it for an option.
    let negative = vapor(
        home.path(),
        &[
            "profiles",
            "set",
            "work",
            "--idle-boost-min-idle-seconds",
            "-1",
        ],
    );
    assert_ne!(negative.status.code(), Some(2), "{}", stderr(&negative));
    assert!(!stderr(&negative).contains("unexpected argument"));
}
