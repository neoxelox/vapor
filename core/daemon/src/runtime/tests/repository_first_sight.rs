//! Two devices have one git repository, and parts of it never synced: a rule of an older version
//! hid them. This is the device that sends its parts second, so the cloud has those of the
//! other one by then. No commit and no stash loses its name, git understands each file, and both
//! sides come to rest.

use super::*;
use crate::git_objects::for_tests::write_commit;
use crate::repository_state::tests::id;
use std::collections::BTreeMap;

const OF_THE_OTHER: &str = "desktop-p01020304-op7-a0-t1";

/// The files of a `.git`, each with its text.
type Files<'a> = &'a [(&'a str, &'a str)];

struct Second {
    fixture: BidirectionalFixture,
    here: PathBuf,
    there: PathBuf,
}

/// `C5` is the move to the commit `c` at the time 5.
fn log(moves: &str) -> String {
    let mut before = '0';
    let line = |one: &str| {
        let new = one.chars().next().expect("a commit").to_ascii_lowercase();
        let (old, time) = (std::mem::replace(&mut before, new), &one[1..]);
        let who = format!("A <a@example.com> {time} +0100");
        format!("{} {} {who}\tto {new}\n", id(old), id(new))
    };
    moves.split_whitespace().map(line).collect()
}

/// A letter alone is a commit, `log:A1 B2` a reflog, and `packed:heads/main=a` a list of refs.
fn text(of: &str) -> String {
    let commit = |name: &str| id(name.chars().next().expect("a commit"));
    if let Some(moves) = of.strip_prefix("log:") {
        return log(moves);
    }
    if let Some(refs) = of.strip_prefix("packed:") {
        let refs = refs
            .split_whitespace()
            .filter_map(|one| one.split_once('='));
        return refs
            .map(|(name, at)| format!("{} refs/{name}\n", commit(at)))
            .collect();
    }
    match of.len() {
        1 => commit(of) + "\n",
        _ => of.to_string(),
    }
}

fn write(git: &Path, name: &str, of: &str) -> PathBuf {
    let path = git.join(name);
    std::fs::create_dir_all(path.parent().expect("a folder")).expect("folder");
    std::fs::write(&path, text(of)).expect("write");
    path
}

fn object_in(git: &Path, commit: &str) -> PathBuf {
    let (folder, name) = commit.split_at(2);
    git.join("objects").join(folder).join(name)
}

fn tags() -> vapor_providers::tags::OpIdTagStore {
    let caps = vapor_platform::NativeFilesystemCapabilities::for_current_host();
    vapor_providers::tags::OpIdTagStore::new(Arc::new(caps))
}

impl Second {
    /// `synced` is what both devices had, `own` and `other` what never synced.
    fn new(synced: Files<'_>, own: Files<'_>, other: Files<'_>) -> Self {
        let mut fixture = BidirectionalFixture::new();
        fixture.converge(10);
        let here = fixture.watch_root.join("app/.git");
        let there = fixture.cloud_root.join("app/.git");
        std::fs::create_dir_all(here.join("refs/heads")).expect("folder");
        for (commit, parents) in [
            ('a', vec![]),
            ('b', vec![id('a')]),
            ('c', vec![id('b')]),
            ('d', vec![id('a')]),
            ('e', vec![id('d')]),
        ] {
            write_commit(&here, &id(commit), &parents);
        }
        synced
            .iter()
            .for_each(|(name, of)| drop(write(&here, name, of)));
        let mut fixture = fixture.restarted(|provider| Box::new(provider));
        (0..60).for_each(|_| drop(fixture.tick(1_000)));
        assert!(synced.iter().all(|(name, _)| there.join(name).is_file()));
        let mut second = Self {
            fixture: fixture.restarted(|provider| Box::new(provider)),
            here,
            there,
        };
        own.iter()
            .for_each(|(name, of)| drop(write(&second.here, name, of)));
        other
            .iter()
            .for_each(|(name, of)| second.the_other_sends(name, of));
        second
    }

    fn the_other_sends(&mut self, name: &str, of: &str) {
        let path = write(&self.there, name, of);
        tags().write_op_id(&path, OF_THE_OTHER).expect("tag");
        let now = timestamp_ms(self.fixture.now_ms);
        self.fixture.feed.emit_modified(path, now);
    }

    fn at_rest(mut self) -> Self {
        for _ in 0..150 {
            self.fixture.tick(1_000);
            self.fixture.runtime.wait_for_the_workers();
        }
        let sent = |second: &Self| -> BTreeMap<PathBuf, Option<String>> {
            let files = files_and_folders_in(&second.there).into_iter();
            files
                .map(|path| (path.clone(), tags().read_op_id(&path)))
                .collect()
        };
        let before = sent(&self);
        for _ in 0..60 {
            self.fixture.tick(1_000);
            self.fixture.runtime.wait_for_the_workers();
        }
        let queued = self.fixture.runtime.state_db().list_queue_intents(9);
        assert_eq!(queued.expect("the queue"), []);
        assert_eq!(sent(&self), before, "something still goes up");
        let sides = [&self.here, &self.there].map(|git| state(git));
        assert_eq!(sides[0], sides[1]);
        self
    }

    /// The moves of a reflog, by their commits.
    fn moves(&self, name: &str) -> String {
        let text = std::fs::read_to_string(self.here.join(name)).expect("the reflog");
        let line = |line: &str| line.chars().nth(41).expect("a commit").to_ascii_uppercase();
        text.lines().map(line).collect()
    }

    fn copies(&self) -> Vec<String> {
        let marker = vapor_shared::constants::conflict::COPY_MARKER;
        let names = state(&self.here).into_keys();
        let copies = names.filter_map(|name| Some(name.split_once(marker)?.0.to_string()));
        copies.collect()
    }

    /// Each ref here with a file.
    fn refs(&self) -> String {
        let refs = state(&self.here).into_iter();
        let refs = refs.filter(|(name, _)| name.starts_with("refs/"));
        let refs = refs.map(|(name, text)| format!("{name}={}", &text[..1]));
        let device = crate::repository_state::as_a_ref(&vapor_shared::device_id::for_process());
        let mut refs: Vec<String> = refs
            .map(|name| name.replace(&format!("refs/remotes/{device}/"), "~"))
            .map(|name| name.replace("refs/heads/", ""))
            .collect();
        refs.sort_by_key(|name| (name.starts_with('~'), name.clone()));
        refs.join(" ")
    }
}

/// Each file of a `.git` with its text, but for the objects.
fn state(git: &Path) -> BTreeMap<String, String> {
    let is_of_vapor = |name: &str| {
        name.ends_with(constants::provider::OP_ID_SIDE_FILE_SUFFIX)
            || name.contains(constants::provider::TEMP_FILE_PREFIX)
    };
    let files = files_and_folders_in(git)
        .into_iter()
        .filter(|path| path.is_file());
    let files = files.map(|path| {
        let name = path.strip_prefix(git).expect("in it").to_string_lossy();
        let text = String::from_utf8_lossy(&std::fs::read(&path).expect("read")).into_owned();
        (name.replace('\\', "/"), text)
    });
    files
        .filter(|(name, _)| !name.starts_with("objects/") && !is_of_vapor(name))
        .collect()
}

const MAIN: (&str, &str) = ("HEAD", "ref: refs/heads/main\n");

/// `.gitignore` had `logs/`: everything else synced, and the ref of the stash too.
#[test]
fn the_stashes_of_both_devices_are_in_one_list() {
    let log = "logs/refs/stash";
    let synced = [MAIN, ("refs/heads/main", "a"), ("refs/stash", "c")];
    for (own, other, wanted) in [
        ("log:B2 C3", "log:A1", "ABC"),
        ("log:B2 C3", "log:A9", "ABC"),
        ("log:C3", "log:C3", "C"),
        ("log:A1 B2 C3", "log:A1", "ABC"),
        ("log:C3", "log:B2 C3", "BC"),
    ] {
        let second = Second::new(&synced, &[(log, own)], &[(log, other)]).at_rest();
        assert_eq!(second.moves(log), wanted, "{own}, {other}");
        assert_eq!(second.copies(), [""; 0]);
        assert_eq!(second.refs(), "main=a refs/stash=c");
    }
}

/// The other device stashed since its update. The ref comes down, before the reflog or after it.
#[test]
fn a_stash_that_comes_with_the_reflog_is_the_last_one() {
    let log = "logs/refs/stash";
    let synced = [MAIN, ("refs/heads/main", "a"), ("refs/stash", "c")];
    for is_late in [false, true] {
        let other = [(log, "log:A1 D9"), ("refs/stash", "d")];
        let (first, last) = other.split_at(if is_late { 1 } else { 2 });
        let mut second = Second::new(&synced, &[(log, "log:B2 C12")], first);
        last.iter()
            .for_each(|(name, of)| second.the_other_sends(name, of));
        let second = second.at_rest();
        assert_eq!(second.moves(log), "ABCD", "{is_late}");
        assert_eq!(second.refs(), "main=a refs/stash=d");
        assert_eq!(second.copies(), [""; 0]);
    }
}

/// The version of the cloud changes after the lines were joined here and before they went up, and
/// the daemon ends there.
#[test]
fn a_join_that_was_not_sent_is_made_again() {
    let log = "logs/refs/stash";
    let synced = [MAIN, ("refs/heads/main", "a"), ("refs/stash", "c")];
    for (has_changed, ends) in [(true, false), (false, true), (true, true)] {
        let mut second = Second::new(&synced, &[(log, "log:B2 C3")], &[(log, "log:A1")]);
        let has_joined = (0..200).any(|_| {
            second.fixture.tick(250);
            second.moves(log) == "ABC"
        });
        let there = std::fs::read_to_string(second.there.join(log)).expect("the reflog");
        assert!(
            has_joined && there == text("log:A1"),
            "it did not go up yet"
        );
        if has_changed {
            second.the_other_sends(log, "log:A1 E2");
        }
        if ends {
            second.fixture = second.fixture.restarted(|provider| Box::new(provider));
        }
        let second = second.at_rest();
        let wanted = if has_changed { "AEBC" } else { "ABC" };
        assert_eq!(second.moves(log), wanted, "{has_changed} {ends}");
        assert_eq!(second.copies(), [""; 0]);
    }
}

/// What the user removes from a list that synced stays away, on both sides.
#[test]
fn a_stash_that_was_dropped_does_not_come_back() {
    let log = "logs/refs/stash";
    let synced = [MAIN, ("refs/heads/main", "a"), ("refs/stash", "c")];
    let mut second = Second::new(&synced, &[(log, "log:B2 C3")], &[(log, "log:A1")]).at_rest();
    assert_eq!(second.moves(log), "ABC");
    second
        .fixture
        .write_local(&format!("app/.git/{log}"), text("log:A1 C3").as_bytes());
    let mut second = second.at_rest();
    assert_eq!(second.moves(log), "AC");
    second.the_other_sends(log, "log:C3");
    assert_eq!(second.at_rest().moves(log), "C");
}

/// `.gitignore` had `*` or the name of a branch. Each commit of this device has a name, git finds
/// no file in `refs/` that it does not know, and the reflogs have the lines of both.
#[test]
fn each_commit_of_the_second_device_has_a_name() {
    let logs = |of: &'static str| ("logs/HEAD", of);
    type Case = (
        &'static [(&'static str, &'static str)],
        &'static [(&'static str, &'static str)],
        &'static str,
        &'static [&'static str],
    );
    let cases: [Case; 9] = [
        // One more commit there, and one more here.
        (
            &[("refs/heads/main", "a")],
            &[("refs/heads/main", "c")],
            "main=c",
            &[],
        ),
        (
            &[("refs/heads/main", "c")],
            &[("refs/heads/main", "a")],
            "main=a ~main=c",
            &[],
        ),
        // One on each side.
        (
            &[("refs/heads/main", "c")],
            &[("refs/heads/main", "e")],
            "main=e ~main=c",
            &[],
        ),
        (
            &[("packed-refs", "packed:heads/main=c heads/own=b")],
            &[("refs/heads/main", "e")],
            "main=e ~main=c",
            &[],
        ),
        (
            &[("packed-refs", "packed:heads/main=c heads/own=b")],
            &[("packed-refs", "packed:heads/main=e")],
            "own=b ~main=c",
            &[],
        ),
        (
            &[("refs/heads/main", "c")],
            &[("packed-refs", "packed:heads/main=e")],
            "main=c",
            &[],
        ),
        (
            &[("HEAD", "c"), ("refs/heads/main", "a")],
            &[MAIN, ("refs/heads/main", "a")],
            "main=a ~detached=c",
            &["HEAD"],
        ),
        (
            &[("refs/remotes/origin/main", "c")],
            &[("refs/remotes/origin/main", "a")],
            "refs/remotes/origin/main=a ~remotes/origin/main=c",
            &[],
        ),
        (
            &[("logs/refs/stash", "log:B2 C3"), ("refs/stash", "c")],
            &[("logs/refs/stash", "log:D1 E9"), ("refs/stash", "e")],
            "refs/stash=e ~stash=c",
            &[],
        ),
    ];
    for (own, other, wanted, copies) in cases {
        let mut own = own.to_vec();
        if !own.iter().any(|(name, _)| *name == "HEAD") {
            own.push(MAIN);
        }
        let mut other = [other, &[logs("log:A1 E4")]].concat();
        if !other.iter().any(|(name, _)| *name == "HEAD") {
            other.push(MAIN);
        }
        own.push(logs("log:A1 C2"));
        let second = Second::new(&[], &own, &other).at_rest();
        assert_eq!(second.refs(), wanted, "{own:?}");
        assert_eq!(second.copies(), copies, "{own:?}");
        let mut moves: Vec<char> = second.moves("logs/HEAD").chars().collect();
        moves.sort_unstable();
        assert_eq!(moves, ['A', 'C', 'E'], "{own:?}");
        if wanted.contains("stash") {
            assert_eq!(second.moves("logs/refs/stash"), "DBCE");
        }
    }
}

/// After a `git gc` and one more `git stash`, or a `git commit --amend`, git has a ref in two places:
/// an old line in the list, and the file. A new device gets both, in each order, at one time or one
/// after the other, and with a stop right after the first one landed. All of it is of one device, so
/// nothing gets a name of its own.
#[test]
fn a_new_device_makes_no_ref_of_its_own() {
    let list = "packed-refs";
    for (name, lines, now) in [
        ("refs/stash", "packed:stash=b", "e"),
        ("refs/heads/topic", "packed:heads/topic=c", "e"),
    ] {
        let both = [(list, lines), (name, now)];
        for is_list_first in [true, false] {
            for (at_one_time, stops) in [(true, false), (false, false), (false, true)] {
                let what = format!("{name}, {is_list_first}, {at_one_time}, {stops}");
                let mut order = both;
                if !is_list_first {
                    order.reverse();
                }
                let mut new = Second::new(&[MAIN, ("refs/heads/main", "a")], &[], &[]);
                new.the_other_sends(order[0].0, order[0].1);
                if stops {
                    crate::executor::ends_after_the_next_landing(true);
                    let mut fixture = new.fixture;
                    let has_ended = (0..400).any(|_| {
                        let tick = std::panic::AssertUnwindSafe(|| drop(fixture.tick(250)));
                        std::panic::catch_unwind(tick).is_err()
                    });
                    crate::executor::lands_as_ever();
                    assert!(has_ended && new.here.join(order[0].0).is_file(), "{what}");
                    new.fixture = fixture.restarted(|provider| Box::new(provider));
                } else if !at_one_time {
                    (0..60).for_each(|_| drop(new.fixture.tick(1_000)));
                    assert!(new.here.join(order[0].0).is_file(), "{what}");
                }
                new.the_other_sends(order[1].0, order[1].1);
                let new = new.at_rest();
                let here = state(&new.here);
                assert!(here.contains_key(list) && here.contains_key(name), "{what}");
                let own = here.keys().filter(|name| name.starts_with("refs/remotes/"));
                assert_eq!(own.count(), 0, "{what}: {}", new.refs());
                assert_eq!(new.copies(), [""; 0], "{what}");
            }
        }
    }
}

/// Both devices moved a branch that had synced. It is the same for git: no name of a copy.
#[test]
fn a_branch_that_both_moved_gets_no_copy() {
    let main = "refs/heads/main";
    let mut second = Second::new(&[MAIN, (main, "a")], &[(main, "c")], &[]);
    second.the_other_sends(main, "e");
    let second = second.at_rest();
    assert_eq!(second.refs(), "main=e ~main=c");
    assert_eq!(second.copies(), [""; 0]);
}

/// The user goes on right when the version of the cloud is here and has not landed yet.
#[test]
fn what_git_writes_before_the_landing_is_kept() {
    let (main, log) = ("refs/heads/main", "logs/refs/stash");
    type Case = (
        &'static str,
        &'static str,
        &'static str,
        [(&'static str, &'static str); 2],
    );
    let cases: [Case; 2] = [
        (main, "b", "e", [(main, "c"), ("ORIG_HEAD", "b")]),
        (
            log,
            "log:B2",
            "log:A1",
            [("refs/stash", "c"), (log, "log:B2 C3")],
        ),
    ];
    for (name, own, other, then) in cases {
        let synced = [MAIN, ("refs/heads/other", "a"), ("refs/stash", "b")];
        let mut second = Second::new(&synced, &[(name, own)], &[(name, other)]);
        let waker = second.fixture.runtime.tick_waker.clone();
        second.fixture.runtime.enable_transfer_workers(Some(waker));
        let folder = second.here.join(name);
        let folder = folder.parent().expect("a folder").to_path_buf();
        let has_come = (0..400).any(|_| {
            second.fixture.tick(250);
            second.fixture.runtime.wait_for_the_workers();
            files_and_folders_in(&folder).iter().any(|path| {
                let name = path.file_name().expect("a name").to_string_lossy();
                name.starts_with(constants::provider::TEMP_FILE_PREFIX)
            })
        });
        assert!(has_come, "{name}");
        for (name, of) in then {
            let path = format!("app/.git/{name}");
            second.fixture.write_local(&path, text(of).as_bytes());
        }
        let second = second.at_rest();
        assert_eq!(second.copies(), [""; 0], "{name}");
        match name == main {
            true => assert_eq!(second.refs(), "main=e other=a refs/stash=b ~main=c"),
            false => assert_eq!(second.moves(log), "ABC"),
        }
    }
}

/// The watcher reports the last landing of the branch late, and again each time a new version is
/// about to land. The file is the one that Vapor wrote, so it is no version of the user.
#[test]
fn a_late_report_of_a_landed_branch_makes_no_copy() {
    let main = "refs/heads/main";
    let mut second = Second::new(&[MAIN, (main, "a")], &[], &[]);
    second.the_other_sends(main, "b");
    let mut second = second.at_rest();
    assert_eq!(second.refs(), "main=b");
    (0..20).for_each(|_| drop(second.fixture.tick(60_000)));
    second.the_other_sends(main, "c");
    let mut tries = 0;
    for _ in 0..40 {
        let now = second.fixture.now_ms;
        let path = second.here.join(main);
        (second.fixture).record_local_event(&path, FsEventKind::Modified, now);
        second.fixture.tick(250);
        let queued = second.fixture.runtime.state_db().list_queue_intents(9);
        for intent in queued.expect("the queue") {
            assert_eq!(intent.attempt_count, 0, "{intent:?}");
            let prefix = constants::engine::SOURCE_CHANGED_WAIT_PREFIX;
            let why = intent.last_error.unwrap_or_default();
            let step = why
                .strip_prefix(prefix)
                .and_then(|rest| rest[1..].split(')').next());
            tries = tries.max(step.and_then(|step| step.parse().ok()).unwrap_or(0));
        }
    }
    assert!(
        tries >= 2,
        "one wait is the way of each other file: {tries}"
    );
    let second = second.at_rest();
    assert_eq!(second.copies(), [""; 0]);
    assert_eq!(second.refs(), "main=c");
}

/// Both devices stashed after the last sync. The reflog of this one gives way as each file that
/// both changed, so its last stash has a ref.
#[test]
fn a_stash_that_both_made_after_a_sync_has_a_name() {
    let (stash, log) = ("refs/stash", "logs/refs/stash");
    let synced = [
        MAIN,
        ("refs/heads/main", "a"),
        (stash, "b"),
        (log, "log:B1"),
    ];
    let own = [(stash, "c"), (log, "log:B1 C2")];
    let mut second = Second::new(&synced, &own, &[]);
    for (name, of) in [(stash, "e"), (log, "log:B1 E3")] {
        second.the_other_sends(name, of);
    }
    let second = second.at_rest();
    assert_eq!(second.refs(), "main=a refs/stash=e ~stash=c");
    assert_eq!(second.moves(log), "BCE");
    assert_eq!(second.copies(), [""; 0]);
}

/// The first device was off while the second one sent the joined list, and made a stash meanwhile.
/// Its new stash is the last one, and no other one goes.
#[test]
fn a_stash_that_was_made_offline_is_the_last_one() {
    let (stash, log) = ("refs/stash", "logs/refs/stash");
    let synced = [
        MAIN,
        ("refs/heads/main", "a"),
        (stash, "b"),
        (log, "log:B1"),
    ];
    for ends in [false, true] {
        let own = [(stash, "c"), (log, "log:B1 C5")];
        let mut first = Second::new(&synced, &own, &[(log, "log:B1 D2 E3")]);
        if ends {
            (0..30).for_each(|_| drop(first.fixture.tick(250)));
            first.fixture = first.fixture.restarted(|provider| Box::new(provider));
        }
        let first = first.at_rest();
        assert_eq!(first.moves(log), "BDEC");
        assert_eq!(first.refs(), "main=a refs/stash=c");
        assert_eq!(first.copies(), [""; 0]);
    }
}

/// The user dropped the last stash that synced and made two new ones, and the other device made one
/// too. Nobody can say then which lines are new, so the list here gets a copy. Each stash has a
/// name all the same, on both sides, and the one that was dropped does not come back to the list.
#[test]
fn each_stash_of_a_list_that_gives_way_has_a_ref() {
    let (stash, log) = ("refs/stash", "logs/refs/stash");
    let synced = [
        MAIN,
        ("refs/heads/main", "a"),
        (stash, "b"),
        (log, "log:B1"),
    ];
    let own = [(stash, "c"), (log, "log:D2 C3")];
    let mut second = Second::new(&synced, &own, &[]);
    for (name, of) in [(stash, "e"), (log, "log:E4")] {
        second.the_other_sends(name, of);
    }
    let second = second.at_rest();
    assert_eq!(second.moves(log), "E");
    assert_eq!(second.refs(), "main=a refs/stash=e ~stash-2=d ~stash=c");
    assert_eq!(second.copies(), ["logs/refs/stash"]);
}

/// `git gc` threw the objects of a dropped stash and of a removed branch away on this device, and
/// they left the cloud. The other device was off, and gives both a ref when it comes back. git
/// fails over a ref to nothing, so these stay in the cloud. The branch that is here stays where
/// it is. When a commit comes all the same, its ref lands by itself.
#[test]
fn a_ref_of_another_device_to_a_commit_that_is_nowhere_does_not_land() {
    let refs = [
        "refs/remotes/desktop/stash",
        "refs/heads/topic",
        "refs/heads/main",
    ];
    let mut first = Second::new(&[MAIN, ("refs/heads/main", "a")], &[], &[]);
    for (name, of) in refs.iter().zip(["7", "8", "9"]) {
        first.the_other_sends(name, of);
    }
    let within = constants::repository::OBJECTS_COME_WITHIN_SECONDS;
    for _ in 0..3 * within {
        first.fixture.tick(1_000);
        assert_eq!(first.refs(), "main=a");
        let queued = first.fixture.runtime.state_db().list_queue_intents(9);
        for intent in queued.expect("the queue") {
            assert_eq!(intent.attempt_count, 0, "{intent:?}");
        }
    }
    let queued = first.fixture.runtime.state_db().list_queue_intents(9);
    assert_eq!(queued.expect("the queue"), [], "no wait is left");
    // Nobody changed `main` here, so the older commit does not go over the one there.
    for (name, of) in refs.iter().zip(["7", "8", "9"]) {
        let there = std::fs::read_to_string(first.there.join(name)).expect("the ref");
        assert_eq!(there, text(of), "{name}");
    }

    write_commit(&first.there, &id('8'), &[]);
    let object = object_in(&first.there, &id('8'));
    let now = timestamp_ms(first.fixture.now_ms);
    first.fixture.feed.emit_created(object, now);
    (0..60).for_each(|_| drop(first.fixture.tick(1_000)));
    assert_eq!(first.refs(), "main=a topic=8");
}

/// How the wait of a branch ends whose name has a commit in the cloud that is nowhere.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Ends {
    ItsCommitComes,
    TheOtherMovesIt,
    TheOtherRemovesIt,
    TheUserRenamesIt,
}

/// A ref to a commit that is nowhere stays in the cloud, and the user makes a branch with that name
/// here. Nobody here can say that the commit is not on its way from the other device, so nothing
/// goes over it. The commit of the user goes up under the name of this device, the status names
/// the branch, and everything else of the repository goes on.
#[test]
fn a_branch_of_the_user_waits_in_the_open_for_a_name_that_is_taken() {
    let (main, topic) = ("refs/heads/main", "refs/heads/topic");
    let within = constants::repository::OBJECTS_COME_WITHIN_SECONDS;
    for ends in [
        Ends::ItsCommitComes,
        Ends::TheOtherMovesIt,
        Ends::TheOtherRemovesIt,
        Ends::TheUserRenamesIt,
    ] {
        let mut first = Second::new(&[MAIN, (main, "a")], &[], &[]);
        let goes_on = |first: &mut Second, seconds: u64| {
            (0..seconds).for_each(|_| drop(first.fixture.tick(1_000)));
        };
        first.the_other_sends(topic, "8");
        goes_on(&mut first, 2 * within);
        assert_eq!(first.refs(), "main=a");
        let at = format!("app/.git/{topic}");
        first.fixture.write_local(&at, text("d").as_bytes());
        goes_on(&mut first, 2 * within);

        // It waits, says so, and costs no try.
        let waits = |first: &Second| {
            assert_eq!(first.refs(), "main=a topic=d ~topic=d", "{ends:?}");
            let there = std::fs::read_to_string(first.there.join(topic)).expect("the ref");
            assert_eq!(there, text("8"), "nothing goes over it");
            let state_db = first.fixture.runtime.state_db();
            let queued = state_db.list_queue_intents(9).expect("the queue");
            assert_eq!(queued.len(), 1, "{queued:?}");
            assert_eq!(queued[0].attempt_count, 0);
            let list = state_db.files_that_cannot_sync(9).expect("the list");
            assert_eq!((list.blocked, list.failed), (1, 0));
            let reason = list.files[0].reason.replace('\\', "/");
            let blocked = constants::engine::REPOSITORY_BLOCKED_PREFIX;
            assert!(
                reason.starts_with(blocked) && reason.ends_with(topic),
                "{reason}"
            );
        };
        waits(&first);
        let kept = state(&first.there).into_keys();
        let kept = kept.filter(|name| name.starts_with("refs/remotes/"));
        assert_eq!(kept.count(), 1, "the commit is in the cloud");

        // The other files go on, `HEAD` and the removal of an object too.
        first.the_other_sends("refs/heads/other", "b");
        first.the_other_sends("HEAD", "ref: refs/heads/other\n");
        goes_on(&mut first, 60);
        let head = std::fs::read_to_string(first.here.join("HEAD")).expect("HEAD");
        assert_eq!(head, "ref: refs/heads/other\n", "{ends:?}");
        first
            .fixture
            .write_local("app/.git/refs/heads/mine", text("c").as_bytes());
        goes_on(&mut first, 60);
        assert!(first.there.join("refs/heads/mine").is_file());

        let now = timestamp_ms(first.fixture.now_ms);
        let wanted = match ends {
            Ends::ItsCommitComes => {
                write_commit(&first.there, &id('8'), &[]);
                let object = object_in(&first.there, &id('8'));
                first.fixture.feed.emit_created(object, now);
                "main=a mine=c other=b topic=8 ~topic=d"
            }
            Ends::TheOtherMovesIt => {
                first.the_other_sends(topic, "e");
                // The commit that comes leads to the one here, but the ref is there already.
                "main=a mine=c other=b topic=e ~topic=d"
            }
            Ends::TheOtherRemovesIt => {
                std::fs::remove_file(first.there.join(topic)).expect("remove");
                let gone = first.there.join(topic);
                first.fixture.feed.emit_removed(gone, now);
                "main=a mine=c other=b topic=d ~topic=d"
            }
            Ends::TheUserRenamesIt => {
                first
                    .fixture
                    .write_local("app/.git/refs/heads/yours", text("d").as_bytes());
                first.fixture.remove_local(&at);
                "main=a mine=c other=b yours=d ~topic=d"
            }
        };
        goes_on(&mut first, 3 * within);
        assert_eq!(first.refs(), wanted, "{ends:?}");
        let queued = first.fixture.runtime.state_db().list_queue_intents(9);
        assert_eq!(queued.expect("the queue"), [], "{ends:?}");
        assert_eq!(first.copies(), [""; 0], "{ends:?}");
        let there = std::fs::read_to_string(first.there.join(topic)).expect("the ref");
        let of = match ends {
            Ends::ItsCommitComes | Ends::TheUserRenamesIt => "8",
            Ends::TheOtherMovesIt => "e",
            Ends::TheOtherRemovesIt => "d",
        };
        assert_eq!(there, text(of), "{ends:?}");
    }
}

/// A pack of some GB takes longer than a ref waits for a commit that is nowhere. The ref waits for
/// all of that time, costs no try, and says why. Then it lands by itself.
#[test]
fn a_ref_of_another_device_waits_for_its_pack_however_long_it_takes() {
    let topic = "refs/heads/topic";
    let mut first = Second::new(&[MAIN, ("refs/heads/main", "a")], &[], &[]);
    write_commit(&first.there, &id('8'), &[]);
    let at = object_in(&first.here, &id('8'));
    let start = first.fixture.now_ms;
    // Its transfer goes on for all of this time.
    let ends = timestamp_ms(start + 3_600_000);
    let state_db = &mut first.fixture.runtime.state_db;
    let row = state_db.enqueue_intent(&at, PendingIntentKind::Download, timestamp_ms(start));
    let row = row.expect("enqueue").id;
    state_db.make_due_at(&[row], ends, None).expect("the queue");
    first.the_other_sends(topic, "8");
    let mut said = 0;
    while first.fixture.now_ms < start + 3_590_000 {
        first.fixture.tick(10_000);
        assert!(!first.here.join(topic).exists() && !at.exists());
        let queued = first.fixture.runtime.state_db().list_queue_intents(9);
        let queued = queued.expect("the queue");
        let row = queued.iter().find(|intent| intent.path.ends_with(topic));
        if let Some(row) = row {
            assert_eq!(row.attempt_count, 0);
            let reason = constants::engine::REPOSITORY_ORDER_WAIT_REASON;
            said += usize::from(row.last_error.as_deref() == Some(reason));
        }
    }
    assert!(said > 300, "it says why it waits: {said}");
    let has_landed = (0..60).any(|_| {
        first.fixture.tick(10_000);
        first.here.join(topic).is_file()
    });
    assert!(has_landed && at.is_file());
    assert_eq!(first.refs(), "main=a topic=8");
}

/// Whether the disk of the tests gives two files the name of the other one in one step.
fn can_exchange(folder: &Path) -> bool {
    let [one, two] = ["one", "two"].map(|name| folder.join(name));
    for path in [&one, &two] {
        std::fs::write(path, "x").expect("write");
    }
    let can = vapor_platform::fs_ops::atomic_swap(&one, &two).is_ok();
    for path in [&one, &two] {
        std::fs::remove_file(path).expect("remove");
    }
    can
}

/// The daemon ends right after the version of the cloud got the name of the file. The version of
/// before is under a name of Vapor then, and nobody needs it: the next start removes it, and
/// makes no copy of it.
#[test]
fn a_stop_right_after_a_landing_loses_nothing_and_makes_no_copy() {
    let (main, log) = ("refs/heads/main", "logs/refs/stash");
    let list = "packed-refs";
    let cases = [
        (main, "c", "e"),
        (log, "log:B2 C3", "log:A1"),
        (list, "packed:heads/main=c", "packed:heads/main=e"),
    ];
    let moments = cases.map(|case| [(case, false), (case, true)]);
    for ((name, own, other), has_its_tag) in moments.into_iter().flatten() {
        let synced = [MAIN, ("refs/heads/other", "a"), ("refs/stash", "c")];
        let mut second = Second::new(&synced, &[(name, own)], &[(name, other)]);
        if !can_exchange(&second.fixture.watch_root) {
            return;
        }
        let parts = (second.here.clone(), second.there.clone());
        let mut fixture = second.fixture;
        crate::executor::ends_after_the_next_landing(has_its_tag);
        let has_ended = (0..400).any(|_| {
            let tick = std::panic::AssertUnwindSafe(|| drop(fixture.tick(250)));
            std::panic::catch_unwind(tick).is_err()
        });
        crate::executor::lands_as_ever();
        assert!(has_ended, "{name}");
        second = Second {
            fixture: fixture.restarted(|provider| Box::new(provider)),
            here: parts.0,
            there: parts.1,
        };
        // A file under a name of Vapor goes a day later.
        let second = second.at_rest();
        assert_eq!(second.copies(), [""; 0], "{name}");
        match name {
            _ if name == log => assert_eq!(second.moves(log), "ABC"),
            _ if name == main => {
                assert_eq!(second.refs(), "main=e other=a refs/stash=c ~main=c");
            }
            _ => assert_eq!(second.refs(), "other=a refs/stash=c ~main=c"),
        }
    }
}

/// git moves the branch each second for five minutes, and the cloud has another version. Vapor
/// waits, says for which file, and counts no failed try. When git is done, the version of the
/// cloud lands.
#[test]
fn a_branch_that_moves_all_the_time_waits_with_no_try_and_no_copy() {
    let main = "refs/heads/main";
    let mut second = Second::new(&[MAIN, (main, "a")], &[(main, "b")], &[]);
    second.the_other_sends(main, "e");
    let mut waited = 0;
    for second_of_the_loop in 0..300 {
        let of = if second_of_the_loop % 2 == 0 {
            "c"
        } else {
            "b"
        };
        let path = format!("app/.git/{main}");
        second.fixture.write_local(&path, text(of).as_bytes());
        second.fixture.tick(1_000);
        let queued = second.fixture.runtime.state_db().list_queue_intents(9);
        for intent in queued.expect("the queue") {
            assert_eq!(intent.attempt_count, 0, "{intent:?}");
            let is_said = intent.last_error.is_some_and(|why| why.contains("wait"));
            waited += usize::from(is_said);
        }
        assert_eq!(second.copies(), [""; 0]);
    }
    assert!(waited > 0, "nothing said that it waits");
    (second.fixture).write_local(&format!("app/.git/{main}"), text("c").as_bytes());
    let second = second.at_rest();
    assert_eq!(second.refs(), "main=e ~main=c");
    assert_eq!(second.copies(), [""; 0]);
}

/// One device, and another program writes the `.git` in the cloud: its files have no tag. The
/// branch had synced, and both moved it.
#[test]
fn a_branch_that_another_program_moved_in_the_cloud_gets_no_copy() {
    let main = "refs/heads/main";
    let second = Second::new(&[MAIN, (main, "a")], &[(main, "c")], &[]);
    write(&second.there, main, "e");
    let second = second.at_rest();
    assert_eq!(second.refs(), "main=e ~main=c");
    assert_eq!(second.copies(), [""; 0]);
}

/// The list of the stashes came down, so Vapor wrote its tag into the file. git appends the next
/// stashes to that same file, and the tag stays. Then the state database is set aside. The new
/// lines are of the user all the same.
#[test]
fn a_stash_in_a_list_that_came_down_is_of_this_device() {
    let (stash, log) = ("refs/stash", "logs/refs/stash");
    let mut second = Second::new(&[MAIN, ("refs/heads/main", "a")], &[], &[]);
    second.the_other_sends(stash, "b");
    second.the_other_sends(log, "log:B1");
    let mut second = second.at_rest();
    assert_eq!(second.moves(log), "B");

    let path = second.here.join(log);
    let appends = |text: &str| {
        use std::io::Write;
        let mut file = std::fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .expect("open");
        file.write_all(text.as_bytes()).expect("append");
    };
    appends(&text("log:B1 C2 D3")[text("log:B1").len()..]);
    write(&second.here, stash, "d");
    let state_db = &mut second.fixture.runtime.state_db;
    for name in [stash, log] {
        state_db
            .remove_sync_index(&second.here.join(name))
            .expect("the row");
    }
    second.the_other_sends(stash, "e");
    second.the_other_sends(log, "log:B1 E4");
    for name in [stash, log] {
        let now = second.fixture.now_ms;
        let path = second.here.join(name);
        (second.fixture).record_local_event(&path, FsEventKind::Modified, now);
    }
    let second = second.at_rest();
    let mut moves: Vec<char> = second.moves(log).chars().collect();
    assert_eq!(moves.last(), Some(&'E'), "it is the one of the ref");
    moves.sort_unstable();
    assert_eq!(moves, ['B', 'C', 'D', 'E']);
    assert_eq!(second.copies(), [""; 0]);
}

/// One device whose state database was set aside, and that worked on since: the cloud has what this
/// device sent. That is no version of another device, so it takes no name here, and the work
/// goes up.
#[test]
fn a_device_that_lost_its_rows_goes_on_with_its_own_work() {
    let (main, log) = ("refs/heads/main", "logs/refs/stash");
    let synced = [MAIN, (main, "a"), ("refs/stash", "b"), (log, "log:B1")];
    let mut second = Second::new(&synced, &[], &[]);
    let state_db = &mut second.fixture.runtime.state_db;
    for name in synced.map(|(name, _)| name) {
        state_db
            .remove_sync_index(&second.here.join(name))
            .expect("the row");
    }
    for (name, of) in [(main, "c"), ("refs/stash", "c"), (log, "log:B1 C2")] {
        let path = format!("app/.git/{name}");
        second.fixture.write_local(&path, text(of).as_bytes());
    }
    let second = second.at_rest();
    assert_eq!(second.refs(), "main=c refs/stash=c");
    assert_eq!(second.moves(log), "BC");
    assert_eq!(second.copies(), [""; 0]);
}

/// What is no reflog keeps the way of each other file, and so does `config`.
#[test]
fn a_file_next_to_the_reflogs_gets_its_copy() {
    let second = Second::new(
        &[MAIN, ("refs/heads/main", "a")],
        &[
            ("config", "mine"),
            ("logs/notes", "mine"),
            ("logs/HEAD", "log:A1"),
        ],
        &[
            ("config", "yours"),
            ("logs/notes", "yours"),
            ("logs/HEAD", "log:A1"),
        ],
    );
    assert_eq!(second.at_rest().copies(), ["config", "logs/notes"]);
}

/// The list of the packed refs can be large.
#[test]
fn the_tick_thread_reads_no_file_of_the_repository() {
    let mut second = Second::new(
        &[],
        &[
            MAIN,
            ("packed-refs", "packed:heads/main=c"),
            ("logs/HEAD", "log:C2"),
        ],
        &[
            MAIN,
            ("packed-refs", "packed:heads/main=e"),
            ("logs/HEAD", "log:E3"),
        ],
    );
    let waker = second.fixture.runtime.tick_waker.clone();
    second.fixture.runtime.enable_transfer_workers(Some(waker));
    let before = crate::local_hash::content_reads_on_this_thread();
    let second = second.at_rest();
    assert_eq!(second.refs(), "~main=c");
    assert_eq!(crate::local_hash::content_reads_on_this_thread(), before);
}
