//! Tier 1: every input of the corpus in the tree, through its target.
//! An input that a fuzz run found once stays here, so the fault it
//! found stays fixed. Nothing is drawn at random.

use std::collections::BTreeMap;
use std::fs;
use std::io::Cursor;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};

use vapor_fuzz::{LargestAllocation, TARGETS, Target, corpus_directory};
use vapor_ipc::{Response, ResponseBody, Service, StatusResponse, read_frame, serve_connection};

/// The most inputs that the corpus of a target holds in the tree. The
/// replay of every corpus stays well under a second.
const MAX_INPUTS: usize = 64;

#[global_allocator]
static ALLOCATOR: LargestAllocation = LargestAllocation;

/// The inputs of `target` that make it panic. Each panic is printed as
/// it happens.
fn failures(target: &str, run: Target) -> Vec<String> {
    let directory = corpus_directory(target);
    let mut inputs: Vec<_> = fs::read_dir(&directory)
        .unwrap_or_else(|error| panic!("read {}: {error}", directory.display()))
        .map(|entry| entry.expect("a corpus entry").path())
        .collect();
    inputs.sort();
    assert!(!inputs.is_empty(), "{} holds no input", directory.display());
    inputs
        .iter()
        .filter(|input| {
            let data = fs::read(input).expect("read a corpus input");
            catch_unwind(AssertUnwindSafe(|| run(&data))).is_err()
        })
        .map(|input| input.display().to_string())
        .collect()
}

#[test]
fn every_input_of_every_corpus_passes_its_target() {
    let failed: Vec<String> = TARGETS
        .iter()
        .flat_map(|(target, run)| failures(target, *run))
        .collect();
    assert!(
        failed.is_empty(),
        "{} inputs fail (each panic is above): {failed:#?}",
        failed.len()
    );
}

/// The inputs of the IPC corpus that open a session. Each one must still
/// pass the handshake of today's daemon, or it tests the refusal of an
/// old client and nothing after it.
const IPC_SESSION_SEEDS: &[&str] = &[
    "every-method",
    "hello-then-status",
    "not-json",
    "oversized-after-hello",
    "payload-before-kind",
    "second-hello",
    "unknown-method",
];

struct Daemon;

impl Service for Daemon {
    fn status(&self) -> StatusResponse {
        StatusResponse::default()
    }
}

#[test]
fn each_ipc_seed_that_opens_a_session_passes_the_handshake() {
    for seed in IPC_SESSION_SEEDS {
        let path = corpus_directory("ipc_frame").join(seed);
        let data =
            fs::read(&path).unwrap_or_else(|error| panic!("read {}: {error}", path.display()));
        let mut written = Vec::new();
        let _ = serve_connection(&mut Cursor::new(data), &mut written, &Daemon);
        let first = read_frame(&mut Cursor::new(written))
            .expect("an answer is a whole frame")
            .unwrap_or_else(|| panic!("{seed}: no answer"));
        let answer: Response = serde_json::from_slice(&first).expect("an answer decodes");
        assert!(
            matches!(answer, Response::Ok(ResponseBody::HelloAck(_))),
            "{seed}: the daemon answers the handshake with {answer:?}; update the seed's schemaVersion"
        );
    }
}

/// The largest input of each target, from `scripts/fuzz.sh`.
fn max_lengths(script: &str) -> BTreeMap<String, usize> {
    let body = script
        .split("max_len() {")
        .nth(1)
        .and_then(|rest| rest.split("\n}").next())
        .expect("scripts/fuzz.sh defines max_len");
    body.lines()
        .filter_map(|line| {
            let (name, rest) = line.trim().split_once(") echo ")?;
            let length = rest.trim_end_matches(";;").trim().parse().ok()?;
            Some((name.to_string(), length))
        })
        .collect()
}

fn repository_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn read(path: &Path) -> String {
    fs::read_to_string(path).unwrap_or_else(|error| panic!("read {}: {error}", path.display()))
}

#[test]
fn the_corpus_of_each_target_stays_within_its_caps() {
    let lengths = max_lengths(&read(&repository_root().join("scripts/fuzz.sh")));
    for (target, _) in TARGETS {
        let directory = corpus_directory(target);
        let inputs: Vec<_> = fs::read_dir(&directory)
            .expect("read a corpus")
            .map(|entry| entry.expect("a corpus entry").path())
            .collect();
        assert!(
            inputs.len() <= MAX_INPUTS,
            "{target} holds {} inputs, over {MAX_INPUTS}: keep the found ones and the seeds that reach the most code",
            inputs.len()
        );
        let max = lengths[*target];
        for input in &inputs {
            let size = fs::metadata(input).expect("a corpus input").len() as usize;
            assert!(
                size <= max,
                "{} has {size} bytes; cargo-fuzz reads no more than {max} of it",
                input.display()
            );
        }
    }
}

/// The targets by name, wherever a list of them is kept: the crate, the
/// corpus, the cargo-fuzz crate, and the script.
#[test]
fn every_list_of_targets_names_the_same_targets() {
    let root = repository_root();
    let expected: Vec<String> = TARGETS.iter().map(|(name, _)| name.to_string()).collect();
    let names_in = |directory: &Path, suffix: &str| -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(directory)
            .unwrap_or_else(|error| panic!("read {}: {error}", directory.display()))
            .map(|entry| {
                entry
                    .expect("an entry")
                    .file_name()
                    .to_string_lossy()
                    .into_owned()
            })
            .filter_map(|name| name.strip_suffix(suffix).map(str::to_string))
            .collect();
        names.sort();
        names
    };

    assert_eq!(
        names_in(&root.join("tools/fuzz/corpus"), ""),
        expected,
        "corpus directories"
    );

    let binaries = root.join("tools/fuzz/libfuzzer/fuzz_targets");
    assert_eq!(names_in(&binaries, ".rs"), expected, "cargo-fuzz binaries");
    for name in &expected {
        assert!(
            read(&binaries.join(format!("{name}.rs")))
                .contains(&format!("vapor_fuzz::{name}(data)")),
            "fuzz_targets/{name}.rs runs another target"
        );
    }

    let manifest = read(&root.join("tools/fuzz/libfuzzer/Cargo.toml"));
    let mut declared: Vec<String> = manifest
        .split("[[bin]]")
        .skip(1)
        .filter_map(|section| {
            let line = section.lines().find(|line| line.starts_with("name = "))?;
            Some(
                line.trim_start_matches("name = ")
                    .trim_matches('"')
                    .to_string(),
            )
        })
        .collect();
    declared.sort();
    assert_eq!(
        declared, expected,
        "[[bin]] entries of libfuzzer/Cargo.toml"
    );

    let script = read(&root.join("scripts/fuzz.sh"));
    let listed: Vec<String> = script
        .lines()
        .find_map(|line| line.strip_prefix("TARGETS=("))
        .expect("scripts/fuzz.sh lists its targets")
        .trim_end_matches(')')
        .split_whitespace()
        .map(str::to_string)
        .collect();
    assert_eq!(listed, expected, "TARGETS of scripts/fuzz.sh");
    assert_eq!(
        max_lengths(&script).into_keys().collect::<Vec<_>>(),
        expected,
        "max_len of scripts/fuzz.sh"
    );
}
