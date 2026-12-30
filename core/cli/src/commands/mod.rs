//! Per-command logic for the `vapor` CLI.
//!
//! Each submodule owns one command. Commands take typed arguments
//! (parsed by `clap` in `main.rs`) and return either a strongly-typed
//! value the binary can render, or an error type the binary translates
//! into a non-zero exit code.

pub mod auth;
pub mod blocked;
pub mod browse;
pub mod check;
pub mod cloud;
pub mod config;
pub mod daemon_binary;
pub mod decisions;
pub mod doctor;
pub mod folders;
pub mod ignored;
pub mod init;
pub mod ipc;
pub mod link;
pub mod mirror;
pub mod profiles;
pub mod providers;
pub mod redact;
pub mod refusal;
pub mod report;
pub mod run;
pub mod service;
pub mod sign_in_page;
pub mod stats;
pub mod supervisor;
pub mod trash;
pub mod uninstall;
pub mod values;
pub mod version;
pub mod when;

pub use auth::{AuthError, AuthStatusEntry, AuthStatusReport};
pub use config::{ConfigCommand, ConfigError};
pub use decisions::{DecisionJson, DecisionListReport};
pub use doctor::{DoctorCheck, DoctorCheckStatus, DoctorReport};
pub use ipc::IpcCliError;
pub use report::{LiveCaptures, SupportReport};
pub use run::{RunError, RunOptions};
pub use service::{ServiceCommand, ServiceCommandError, ServiceStatusReport};
pub use trash::{TrashEntryJson, TrashListReport};
pub use version::version_string;
