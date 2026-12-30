//! A known fault of the product that has a task in `docs/tasks/core.md`: a kill cuts off
//! the move of a folder, and a save in that folder ends in a conflict copy. The file has
//! its text from before, on both sides. No text is lost, so the first release does not
//! wait for the repair. The rule goes with the repair.

use std::collections::{BTreeMap, BTreeSet};

use vapor_e2e::oracle::FileFacts;

use crate::model::{Model, Violation};

/// What the report calls it.
pub(super) const SAVE_IN_A_COPY: &str = "a kill cut off the move of a folder, and a save in it stands in a conflict copy next to the \
     text from before";

type Tree = BTreeMap<String, FileFacts>;

/// Takes the files that this fault explains out of `violations`, and gives them back for
/// the report. The model takes each one as it is, and its copy too.
pub(super) fn excuse(
    model: &mut Model,
    trees: [&Tree; 2],
    violations: &mut Vec<Violation>,
    log: &str,
) -> Vec<Violation> {
    let mut known = Vec::new();
    for (path, copy) in saves_in_a_copy(model, trees, violations, log) {
        violations.retain(|one| one.path != path);
        for file in [&path, &copy] {
            model.take_as_it_is(file, &trees[0][file]);
        }
        known.push(Violation {
            kind: "save-in-a-copy".to_string(),
            detail: format!("the save is in `{copy}`"),
            path,
        });
    }
    known
}

/// The files of `violations` that this fault explains, each with its copy. All of this has
/// to be true:
/// - the file has one text on both sides, and it is one that this file had before;
/// - a conflict copy of the file holds the newest text, whole, on both sides;
/// - the `log` of the phase tells the story of exactly this copy ([`tells_of`]).
fn saves_in_a_copy(
    model: &Model,
    [here, there]: [&Tree; 2],
    violations: &[Violation],
    log: &str,
) -> Vec<(String, String)> {
    let on_both = |path: &str| {
        let text = &here.get(path)?.sha256;
        (*text == there.get(path)?.sha256).then_some(text)
    };
    let of_a_kind = |is_wrong_content: bool| -> BTreeSet<&str> {
        (violations.iter())
            .filter(|one| (one.kind == "wrong-content") == is_wrong_content)
            .map(|one| one.path.as_str())
            .collect()
    };
    let copy_of = |path: &str| {
        let newest = model.expected(path)?;
        let at_the_name = on_both(path)?;
        newest.before.contains(at_the_name).then_some(())?;
        let copy = here.keys().find(|copy| {
            original_of(copy).as_deref() == Some(path)
                && on_both(copy) == Some(&newest.sha256)
                && tells_of(log, name_of(path), name_of(copy))
        })?;
        Some((path.to_string(), copy.clone()))
    };
    let wrong = of_a_kind(true);
    (wrong.difference(&of_a_kind(false)))
        .filter_map(|path| copy_of(path))
        .collect()
}

fn name_of(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

/// The path of the file that `copy` is a conflict copy of.
fn original_of(copy: &str) -> Option<String> {
    let (stem, rest) = copy.rsplit_once("~conflict-")?;
    let extension = rest.rfind('.').map_or("", |dot| &rest[dot..]);
    Some(format!("{stem}{extension}"))
}

/// How far the log told the story of the move of a folder.
#[derive(PartialEq)]
enum Told {
    Sent,
    /// The daemon started again with no stop in order, and nothing had ended the move.
    CutOff,
    /// This start of the daemon gave the move up, because the folder changed since.
    GivenUp,
}

const CHANGED_SINCE: &str = "the folder under the new name is no longer what the index describes";

/// Whether the `log` has these lines in this order, and none in between that ends the
/// story: the daemon sends the move of a folder, it starts with no stop in order before
/// it, it gives the move up because the folder changed since, and the same start keeps
/// both versions of the file `name` in that folder, with `copy` as the second one. The
/// folder can have got another name since, so only the last names are compared.
fn tells_of(log: &str, name: &str, copy: &str) -> bool {
    let mut moves = BTreeMap::<&str, Told>::new();
    for line in log.lines() {
        let (names, reason) = line.split_once(" reason=").unwrap_or((line, ""));
        let to = names.rsplit_once(" to=").map_or("", |(_, to)| to);
        if line.contains("A folder was renamed on this device; the cloud folder is moved") {
            moves.insert(to, Told::Sent);
        } else if line.contains("Moved the cloud object to the name that this device has") {
            moves.remove(to);
        } else if line.contains("does not go to the cloud as one move") {
            if moves.remove(to) == Some(Told::CutOff) && reason == CHANGED_SINCE {
                moves.insert(to, Told::GivenUp);
            }
        } else if line.contains("Received shutdown signal") {
            moves.clear();
        } else if line.contains(": vapord started. ") {
            moves.retain(|_, told| *told != Told::GivenUp);
            moves.values_mut().for_each(|told| *told = Told::CutOff);
        } else if line.contains("Resolved concurrent divergence by keeping both versions.")
            && let Some((_, files)) = line.split_once(" canonical=")
            && let Some((canonical, conflict_copy)) = files.split_once(" conflict_copy=")
            && name_of(canonical) == name
            && name_of(conflict_copy) == copy
        {
            let is_in = |folder: &str| {
                let below = canonical.strip_prefix(folder);
                below.is_some_and(|below| below.starts_with('/'))
            };
            return moves
                .iter()
                .any(|(to, told)| *told == Told::GivenUp && is_in(to));
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Expected, SyncMode};
    use crate::workload::{Op, Side};

    const FILE: &str = "later/inner/plan.txt";
    const COPY: &str = "later/inner/plan~conflict-host-1-1798656871073.txt";
    const MOVE: &str = "1 [INFO] (vapord): A folder was renamed on this device; the cloud folder \
                        is moved to the new name. from=/r/inner to=/r/outer/inner\n";
    const MOVED: &str = "2 [INFO] (vapord): Moved the cloud object to the name that this device \
                         has for it. from=/r/inner to=/r/outer/inner\n";
    const START: &str = "3 [INFO] (vapord): vapord started. version=1\n";
    const GIVEN_UP: &str = "3 [INFO] (vapord): A folder renamed on this device does not go to \
                            the cloud as one move; its files go one by one. from=/r/inner \
                            to=/r/outer/inner reason=the folder under the new name is no longer \
                            what the index describes\n";
    const STOP: &str = "3 [INFO] (vapord): Received shutdown signal; exiting. intents_flushed=0\n";
    const BOTH: &str = "4 [WARNING] (vapord): Resolved concurrent divergence by keeping both \
                        versions. canonical=/r/outer/inner/plan.txt \
                        conflict_copy=/r/outer/inner/plan~conflict-host-1-1798656871073.txt\n";

    fn text(version: u64) -> Expected {
        Expected::of(version, &[version as u8; 9], false, Side::Local)
    }

    /// A file with three texts, in a folder that moved two times since.
    fn model() -> Model {
        let mut model = Model::new(1, SyncMode::TwoWay);
        let path = || "inner/plan.txt".to_string();
        let size = crate::workload::SizeClass::Small;
        let make = Op::Create { path: path(), size };
        model.record(Side::Local, &make, Some(text(1)));
        for version in [2, 3] {
            let save = Op::SameSizeEdit { path: path() };
            model.record(Side::Local, &save, Some(text(version)));
        }
        for (from, to) in [("inner", "outer/inner"), ("outer", "later")] {
            let (from, to) = (from.to_string(), to.to_string());
            model.record(Side::Local, &Op::MoveDir { from, to }, None);
        }
        model
    }

    fn tree(files: &[(&str, u64)]) -> Tree {
        let facts = |version: u64| FileFacts {
            size: 9,
            executable: false,
            sha256: text(version).sha256,
        };
        let files = files.iter();
        files
            .map(|(path, version)| (path.to_string(), facts(*version)))
            .collect()
    }

    /// The log of the fault.
    fn killed() -> String {
        [MOVE, START, GIVEN_UP, BOTH].concat()
    }

    fn found(here: &Tree, there: &Tree, log: &str) -> Vec<(String, String)> {
        let (violations, _) = model().check_trees(here, there, Vec::new(), Vec::new());
        saves_in_a_copy(&model(), [here, there], &violations, log)
    }

    #[test]
    fn a_kill_in_the_move_of_a_folder_explains_the_save_in_its_copy() {
        let is_known = [(FILE.to_string(), COPY.to_string())];
        for old in [1, 2] {
            let both = tree(&[(FILE, old), (COPY, 3)]);
            assert_eq!(found(&both, &both, &killed()), is_known, "text {old}");
        }
        // A second kill, and the same folder moves well before that.
        let both = tree(&[(FILE, 2), (COPY, 3)]);
        let log = [MOVE, MOVED, MOVE, START, START, GIVEN_UP, BOTH].concat();
        assert_eq!(found(&both, &both, &log), is_known);
    }

    #[test]
    fn any_part_of_the_proof_that_is_missing_leaves_the_file_red() {
        let right = tree(&[(FILE, 2), (COPY, 3)]);
        let killed = killed();
        let red = |here: &Tree, there: &Tree, log: &str| found(here, there, log).is_empty();
        assert!(!red(&right, &right, &killed));
        for (what, log) in [
            ("no kill", [MOVE, GIVEN_UP, BOTH].concat()),
            ("no move", [START, GIVEN_UP, BOTH].concat()),
            (
                "the move ended before the kill",
                [MOVE, MOVED, START, GIVEN_UP, BOTH].concat(),
            ),
            (
                "the daemon gave the move up before the kill",
                [MOVE, GIVEN_UP, START, BOTH].concat(),
            ),
            (
                "the daemon did not give the move up",
                [MOVE, START, BOTH].concat(),
            ),
            (
                "the cloud refused the move",
                killed.replace("reason=the folder under", "reason=a folder has"),
            ),
            (
                "the move ended after the kill",
                [MOVE, START, MOVED, GIVEN_UP, BOTH].concat(),
            ),
            (
                "a later start kept both versions",
                [MOVE, START, GIVEN_UP, START, BOTH].concat(),
            ),
            (
                "a stop in order",
                [MOVE, STOP, START, GIVEN_UP, BOTH].concat(),
            ),
            (
                "the kill came later",
                [MOVE, BOTH, START, GIVEN_UP].concat(),
            ),
            (
                "the daemon kept no second version",
                [MOVE, START, GIVEN_UP].concat(),
            ),
            ("another copy", killed.replace("073.txt", "074.txt")),
            (
                "another file",
                killed.replace("inner/plan.txt", "inner/list.txt"),
            ),
            (
                "another folder moved",
                killed.replace("to=/r/outer/inner", "to=/r/outer/in"),
            ),
        ] {
            assert!(red(&right, &right, &log), "{what}");
        }
        for (what, other) in [
            ("the copy has an older text", tree(&[(FILE, 2), (COPY, 1)])),
            (
                "the copy has a text of nobody",
                tree(&[(FILE, 2), (COPY, 7)]),
            ),
            ("there is no copy", tree(&[(FILE, 2)])),
            (
                "the copy is in another folder",
                tree(&[(FILE, 2), (&COPY.replace("later/", "other/"), 3)]),
            ),
            (
                "the name has a text of nobody",
                tree(&[(FILE, 7), (COPY, 3)]),
            ),
            ("the file is gone", tree(&[(COPY, 3)])),
        ] {
            assert!(red(&other, &other, &killed), "{what}, on both sides");
            assert!(red(&right, &other, &killed), "{what}, in the cloud");
            assert!(red(&other, &right, &killed), "{what}, here");
        }
        let older = tree(&[(FILE, 1), (COPY, 3)]);
        assert!(red(&right, &older, &killed), "two old texts at the name");
    }

    #[test]
    fn a_file_with_another_violation_too_stays_red() {
        let right = tree(&[(FILE, 2), (COPY, 3)]);
        let (mut violations, _) = model().check_trees(&right, &right, Vec::new(), Vec::new());
        assert_eq!(violations.len(), 2, "{violations:?}");
        violations.push(Violation {
            kind: "divergence".to_string(),
            path: FILE.to_string(),
            detail: String::new(),
        });
        assert!(saves_in_a_copy(&model(), [&right, &right], &violations, &killed()).is_empty());
    }

    #[test]
    fn a_known_file_and_its_copy_are_the_model_of_the_next_phase() {
        let (mut model, right) = (model(), tree(&[(FILE, 2), (COPY, 3)]));
        let judge = |model: &Model, tree: &Tree| {
            let (violations, _) = model.check_trees(tree, tree, Vec::new(), Vec::new());
            violations
        };
        let mut violations = judge(&model, &right);
        violations.push(Violation {
            kind: "loss".to_string(),
            path: "other.txt".to_string(),
            detail: String::new(),
        });
        let known = excuse(&mut model, [&right, &right], &mut violations, &killed());
        assert_eq!((known.len(), known[0].path.as_str()), (1, FILE));
        assert_eq!(violations.len(), 1, "{violations:?}");
        assert_eq!(violations[0].path, "other.txt");
        assert!(judge(&model, &right).is_empty());
        let lost = judge(&model, &tree(&[(FILE, 2)]));
        assert_eq!(
            (lost[0].kind.as_str(), lost[0].path.as_str()),
            ("loss", COPY)
        );
    }
}
