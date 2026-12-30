//! Fuzz targets for the parsers that read input Vapor did not write.
//!
//! Each target is a function over bytes. It feeds them to the parser by
//! the entry the product uses, and panics when the parser panics or when
//! what comes out breaks a rule of that parser. A target that returns is
//! a pass. The same functions run in three places: the Tier 1 replay of
//! the corpus (`tests/replay.rs`), the bounded run on stable
//! (`tests/mutate.rs`), and cargo-fuzz (`libfuzzer/`).
//!
//! A target that reads files works in a temporary directory of its own.
//! The daemon's log goes where `VAPOR_DIR` says, so a run sets it.

pub mod allocation;
mod config_file;
mod event_path;
mod git_files;
mod ignore_rules;
mod ipc_frame;

pub use allocation::LargestAllocation;
pub use config_file::config_file;
pub use event_path::event_path;
pub use git_files::git_files;
pub use ignore_rules::ignore_rules;
pub use ipc_frame::ipc_frame;

/// A fuzz target: it returns, or it panics on a fault.
pub type Target = fn(&[u8]);

/// Every target by the name of its corpus directory and of its
/// cargo-fuzz binary.
pub const TARGETS: &[(&str, Target)] = &[
    ("config_file", config_file),
    ("event_path", event_path),
    ("git_files", git_files),
    ("ignore_rules", ignore_rules),
    ("ipc_frame", ipc_frame),
];

/// The corpus of `target` in the tree, one input for each file.
pub fn corpus_directory(target: &str) -> std::path::PathBuf {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("corpus")
        .join(target)
}
