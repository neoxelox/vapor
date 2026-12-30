//! The bounded run on stable: proptest edits the inputs of the corpus
//! and gives the results to each target, 4 000 cases for each by
//! default (the count of the release gate), or what `PROPTEST_CASES`
//! says. A machine with no nightly toolchain gets its finding power
//! from here. Tier 1 skips these tests: `./scripts/fuzz.sh --stable`
//! runs them, and writes the smallest input that fails to
//! `$VAPOR_DIR/fuzz/findings/<target>/`.

use std::hash::{DefaultHasher, Hash, Hasher};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::PathBuf;

use proptest::prelude::*;
use proptest::test_runner::{Config, TestError, TestRunner};
use vapor_fuzz::{LargestAllocation, TARGETS, corpus_directory};

#[global_allocator]
static ALLOCATOR: LargestAllocation = LargestAllocation;

const DEFAULT_CASES: u32 = 4000;

/// One change to an input. Places and lengths are taken modulo the
/// length of the input, so every edit applies to every input.
#[derive(Clone, Debug)]
enum Edit {
    Flip {
        at: usize,
        bit: u8,
    },
    Set {
        at: usize,
        byte: u8,
    },
    Insert {
        at: usize,
        bytes: Vec<u8>,
    },
    Remove {
        at: usize,
        len: usize,
    },
    /// Bytes from another input of the corpus.
    Splice {
        from: usize,
        start: usize,
        len: usize,
        at: usize,
    },
    /// A run of the input repeated: long names, deep nesting.
    Repeat {
        at: usize,
        len: usize,
        times: usize,
    },
}

fn edit() -> impl Strategy<Value = Edit> {
    prop_oneof![
        (any::<usize>(), 0u8..8).prop_map(|(at, bit)| Edit::Flip { at, bit }),
        (any::<usize>(), any::<u8>()).prop_map(|(at, byte)| Edit::Set { at, byte }),
        (any::<usize>(), prop::collection::vec(any::<u8>(), 1..8))
            .prop_map(|(at, bytes)| Edit::Insert { at, bytes }),
        (any::<usize>(), 1usize..16).prop_map(|(at, len)| Edit::Remove { at, len }),
        (any::<usize>(), any::<usize>(), 1usize..64, any::<usize>()).prop_map(
            |(from, start, len, at)| Edit::Splice {
                from,
                start,
                len,
                at
            }
        ),
        (any::<usize>(), 1usize..16, 2usize..64).prop_map(|(at, len, times)| Edit::Repeat {
            at,
            len,
            times
        }),
    ]
}

fn apply(base: &[u8], edits: &[Edit], corpus: &[Vec<u8>]) -> Vec<u8> {
    let mut data = base.to_vec();
    for edit in edits {
        let place = |at: usize, data: &Vec<u8>| at % (data.len() + 1);
        match edit {
            Edit::Flip { at, bit } if !data.is_empty() => {
                let at = at % data.len();
                data[at] ^= 1 << bit;
            }
            Edit::Set { at, byte } if !data.is_empty() => {
                let at = at % data.len();
                data[at] = *byte;
            }
            Edit::Insert { at, bytes } => {
                let at = place(*at, &data);
                data.splice(at..at, bytes.iter().copied());
            }
            Edit::Remove { at, len } if !data.is_empty() => {
                let at = at % data.len();
                let end = (at + len).min(data.len());
                data.drain(at..end);
            }
            Edit::Splice {
                from,
                start,
                len,
                at,
            } => {
                let source = &corpus[from % corpus.len()];
                if !source.is_empty() {
                    let start = start % source.len();
                    let end = (start + len).min(source.len());
                    let at = place(*at, &data);
                    data.splice(at..at, source[start..end].iter().copied());
                }
            }
            Edit::Repeat { at, len, times } if !data.is_empty() => {
                let at = at % data.len();
                let end = (at + len).min(data.len());
                let run = data[at..end].to_vec();
                for _ in 1..*times {
                    data.splice(end..end, run.iter().copied());
                }
            }
            _ => {}
        }
    }
    data
}

fn corpus(target: &str) -> Vec<Vec<u8>> {
    let mut inputs: Vec<PathBuf> = std::fs::read_dir(corpus_directory(target))
        .expect("read the corpus")
        .map(|entry| entry.expect("a corpus entry").path())
        .collect();
    inputs.sort();
    inputs
        .iter()
        .map(|input| std::fs::read(input).expect("read a corpus input"))
        .collect()
}

fn cases() -> u32 {
    std::env::var("PROPTEST_CASES")
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(DEFAULT_CASES)
}

/// Where the smallest input that failed goes, under a name from its
/// bytes.
fn keep_finding(target: &str, data: &[u8]) -> PathBuf {
    let runtime = std::env::var_os("VAPOR_DIR").expect("VAPOR_DIR is set (./scripts/fuzz.sh)");
    let directory = PathBuf::from(runtime).join("fuzz/findings").join(target);
    std::fs::create_dir_all(&directory).expect("create the findings directory");
    let mut hasher = DefaultHasher::new();
    data.hash(&mut hasher);
    let path = directory.join(format!("stable-{:016x}", hasher.finish()));
    std::fs::write(&path, data).expect("write the finding");
    path
}

fn run(target: &str) {
    let fuzz = TARGETS
        .iter()
        .find(|(name, _)| *name == target)
        .map(|(_, run)| *run)
        .expect("a target of that name");
    let corpus = corpus(target);
    let inputs = prop_oneof![
        7 => (0..corpus.len(), prop::collection::vec(edit(), 0..8))
            .prop_map(|(index, edits)| (Some(index), edits, Vec::new())),
        1 => prop::collection::vec(any::<u8>(), 0..512)
            .prop_map(|bytes| (None, Vec::new(), bytes)),
    ];
    let input_of = |(index, edits, bytes): &(Option<usize>, Vec<Edit>, Vec<u8>)| match index {
        Some(index) => apply(&corpus[*index], edits, &corpus),
        None => bytes.clone(),
    };

    let cases = cases();
    let mut runner = TestRunner::new(Config {
        cases,
        failure_persistence: None,
        ..Config::default()
    });
    // Each case that fails while proptest looks for the smallest one
    // would print its panic; only the last one is worth reading.
    let hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(|_| {}));
    let outcome = runner.run(&inputs, |input| {
        let data = input_of(&input);
        catch_unwind(AssertUnwindSafe(|| fuzz(&data)))
            .map_err(|_| TestCaseError::fail("the target panicked"))
    });
    std::panic::set_hook(hook);

    match outcome {
        Ok(()) => println!("[fuzz] {target}: {cases} cases passed"),
        Err(TestError::Fail(_, input)) => {
            let data = input_of(&input);
            let kept = keep_finding(target, &data);
            println!("[fuzz] {target}: a failing input is at {}", kept.display());
            // Again, with the panic shown.
            fuzz(&data);
            panic!("{target} passed the smallest failing input on a second run");
        }
        Err(TestError::Abort(reason)) => panic!("{target}: the run stopped: {reason}"),
    }
}

#[test]
#[ignore = "the bounded run: ./scripts/fuzz.sh --stable"]
fn config_file_survives_edits_of_its_corpus() {
    run("config_file");
}

#[test]
#[ignore = "the bounded run: ./scripts/fuzz.sh --stable"]
fn event_path_survives_edits_of_its_corpus() {
    run("event_path");
}

#[test]
#[ignore = "the bounded run: ./scripts/fuzz.sh --stable"]
fn git_files_survives_edits_of_its_corpus() {
    run("git_files");
}

#[test]
#[ignore = "the bounded run: ./scripts/fuzz.sh --stable"]
fn ignore_rules_survives_edits_of_its_corpus() {
    run("ignore_rules");
}

#[test]
#[ignore = "the bounded run: ./scripts/fuzz.sh --stable"]
fn ipc_frame_survives_edits_of_its_corpus() {
    run("ipc_frame");
}
