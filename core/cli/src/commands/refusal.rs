//! A request that a command refused, with a code that a surface acts on.
//! With `--json` it is an answer, on stdout.

use serde::Serialize;
use vapor_shared::config::VaporConfigLoadResult;
use vapor_shared::constants;

/// `code` is one of the `REFUSED_*` and `REFUSAL_*` constants.
#[derive(Debug, Serialize)]
pub struct Refusal {
    pub code: &'static str,
    pub message: String,
}

/// Why a list of what the profiles hold is not complete: `vapor.json`
/// cannot be read, or it holds nothing. A command that can give a part
/// names these problems in its answer. One that can give nothing fails
/// with [`unreadable_configuration`], so an empty list always says that
/// there is nothing.
pub fn configuration_problems(load: &VaporConfigLoadResult) -> Vec<String> {
    if load.empty {
        return load.load_issue.clone().into_iter().collect();
    }
    vapor_daemon::profiles::unusable_configuration(load)
}

/// The refusal of a command that gives nothing without the profiles of
/// `vapor.json`.
pub fn unreadable_configuration(load: &VaporConfigLoadResult) -> Option<Refusal> {
    let problems = configuration_problems(load);
    (!problems.is_empty()).then(|| Refusal {
        code: constants::config::REFUSAL_UNREADABLE,
        message: problems.join("; "),
    })
}
