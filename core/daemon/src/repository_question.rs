//! The question for a git repository in which two devices worked before they synced
//! ([`crate::repositories`]): its text, its answers, and what a surface can show with it.

use std::path::Path;
use std::time::SystemTime;

use vapor_shared::constants;

use crate::repository_work::{Clashing, Limit, Names, Stand, for_a_shell};
use crate::state_db::DecisionOption;

pub(crate) const DECISION_KIND: &str = constants::decision::KIND_REPOSITORY;

/// The question as it is shown.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Asking {
    pub question: String,
    pub options: Vec<DecisionOption>,
    pub evidence: serde_json::Value,
}

/// The answers: the state of the one device or of the other goes to both.
pub(crate) fn options(names: &Names, limit: Option<Limit>) -> Vec<DecisionOption> {
    let devices = match limit {
        None => vec![&names.here, &names.there],
        Some(Limit::IsOpen(_)) => vec![&names.here],
        Some(Limit::ACommitIsAway) => Vec::new(),
    };
    let option = |name: &String| DecisionOption {
        key: name.clone(),
        label: format!("Use {name}"),
    };
    devices.into_iter().map(option).collect()
}

/// What a person calls the repository `git`: the folder of its project, below the one that
/// syncs. The git folder of a submodule is in the one of its project, and has its path there.
pub(crate) fn project_of(git: &Path, local_root: &Path) -> String {
    let below = git.strip_prefix(local_root).unwrap_or(git);
    let below = below.to_string_lossy().replace('\\', "/");
    let below = format!("/{below}").replacen("/.git/modules/", "/", 1);
    let project = below.strip_suffix("/.git").unwrap_or(&below);
    match project.trim_start_matches('/') {
        "" => "of this profile".to_string(),
        project => project.to_string(),
    }
}

impl Asking {
    pub(crate) fn new(project: &str, names: &Names, clashing: Clashing) -> Self {
        let Names { here, there } = names;
        let stands = [clashing.here, clashing.there];
        let (others_differ, limit) = (clashing.others_differ, clashing.limit);
        // The files of the other device are here already, and git merges over none that is not
        // committed.
        let merge = clashing
            .to_merge
            .map(|to| (format!("git merge {}", for_a_shell(&to.name)), to.ends_it));
        let hint = match &merge {
            Some((merge, true)) => format!(
                " To have the work of both, commit all files in the folder, then run `{merge}`. \
                 This question then goes."
            ),
            Some((merge, false)) => format!(
                " To have the work of both, commit all files in the folder, then run `{merge}`, \
                 and choose {here} after that."
            ),
            None if limit.is_none() => format!(
                " Or end the difference in the repository yourself. {}.",
                clashing.by_hand
            ),
            None => String::new(),
        };
        let device = |name: &str, stand: &Stand, is_this: bool, is_whole: bool| {
            let at = stand
                .at
                .and_then(|at| at.duration_since(SystemTime::UNIX_EPOCH).ok());
            serde_json::json!({
                "name": name,
                "thisDevice": is_this,
                "branch": stand.branch,
                "commit": Some(&stand.commit).filter(|commit| !commit.is_empty()),
                "subject": stand.subject,
                "committedAt": at.map(|at| at.as_millis() as u64),
                "staged": stand.is_staged,
                "isWhole": is_whole,
            })
        };
        let is_one_branch = stands[0].branch == stands[1].branch;
        let on = |stand: &Stand| match &stand.branch {
            Some(branch) => format!("on {branch}"),
            None => "on no branch".to_string(),
        };
        let branches = match is_one_branch {
            true => String::new(),
            false => format!(", {here} {} and {there} {}", on(&stands[0]), on(&stands[1])),
        };
        let others = match others_differ {
            true => " Other branches, tags, or stashes differ too.",
            false => "",
        };
        let which = match is_one_branch {
            true => "state that both should use",
            false => "branch that both should have checked out",
        };
        let why = match limit {
            Some(Limit::ACommitIsAway) => format!(
                " A commit of {there} is not here yet. You can choose when {there} has sent it."
            ),
            Some(Limit::IsOpen(what)) => format!(
                " git has {what} open in the folder, so only {here} can be chosen until it ends."
            ),
            None => String::new(),
        };
        let question = format!(
            "{here} and {there} both worked in the git repository {project} before they \
             synced{branches}. All commits are safe.{others} Which device has the \
             {which}?{why}{hint}"
        );
        let is_there_whole = limit != Some(Limit::ACommitIsAway);
        Self {
            question,
            options: options(names, limit),
            evidence: serde_json::json!({
                "folder": project,
                "devices": [
                    device(here, &stands[0], true, true),
                    device(there, &stands[1], false, is_there_whole),
                ],
                "othersDiffer": others_differ,
                "merge": merge.as_ref().map(|(merge, _)| merge),
                "mergeEnds": merge.as_ref().map(|(_, ends_it)| ends_it),
                "byHand": clashing.by_hand,
                "open": match limit {
                    Some(Limit::IsOpen(what)) => Some(what),
                    _ => None,
                },
            }),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_repository_has_the_name_of_its_project() {
        for (git, name) in [
            ("/home/sam/Code/app/.git", "app"),
            ("/home/sam/Code/work/app/.git", "work/app"),
            ("/home/sam/Code/app/.git/modules/libs/one", "app/libs/one"),
            ("/home/sam/Code/.git", "of this profile"),
            ("/home/sam/Code/.git/modules/lib", "lib"),
        ] {
            let found = project_of(Path::new(git), Path::new("/home/sam/Code"));
            assert_eq!(found, name, "{git}");
        }
    }
}
