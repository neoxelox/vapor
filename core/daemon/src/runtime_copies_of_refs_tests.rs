//! The conflict copies of git refs that `1.0.0-alpha.2` left: each gets a name that git
//! takes, on every device and in the cloud.

use super::*;
use vapor_shared::constants::decision::KIND_CONFLICT;

const COPY: &str = "~conflict-mac-1766000000000";
const LOCK: &str = "app/.git/index.lock";

fn commit(letter: char) -> String {
    format!("{}\n", letter.to_string().repeat(40))
}

fn write(device: &Device, name: &str, text: &str) {
    let path = device.local(name);
    std::fs::create_dir_all(path.parent().expect("a folder")).expect("the folders");
    std::fs::write(path, text).expect("write");
}

/// A repository in which both devices had a commit, as `1.0.0-alpha.2` left it.
fn with_copies(device: &Device) {
    write(device, "app/.git/HEAD", "ref: refs/heads/main\n");
    write(device, "app/.git/config", "[core]\n\tbare = false\n");
    write(device, "app/.git/refs/heads/main", &commit('a'));
    write(
        device,
        &format!("app/.git/refs/heads/main{COPY}"),
        &commit('b'),
    );
}

/// Starts the daemon of the device `name`.
fn start(device: &mut Device, name: &str) {
    device.start();
    device.running().runtime.set_device_id(name);
}

fn asked(device: &Device) -> Vec<String> {
    let open = device.runtime().state_db().decisions(false).expect("read");
    let conflicts = open.iter().filter(|one| one.kind == KIND_CONFLICT);
    let paths =
        conflicts.filter_map(|one| one.path.as_ref()?.strip_prefix(&device.watch_root).ok());
    let mut paths: Vec<String> = paths
        .map(|path| path.to_string_lossy().replace('\\', "/"))
        .collect();
    paths.sort();
    paths
}

/// The files of the repository with their content, the same on both sides.
fn repository(device: &Device) -> BTreeMap<String, String> {
    let read = |root: &Path| -> BTreeMap<String, String> {
        let names = files_under(root).into_iter();
        names
            .map(|name| {
                let text = std::fs::read_to_string(root.join(&name)).expect("a file");
                (name.replace("app/.git/", ""), text)
            })
            .collect()
    };
    let here = read(&device.watch_root);
    assert_eq!(here, read(&device.cloud.root), "both sides");
    here
}

fn names_of(files: &BTreeMap<String, String>) -> Vec<&str> {
    files.keys().map(String::as_str).collect()
}

#[test]
fn a_copy_of_a_ref_gets_a_name_that_git_takes_and_every_other_copy_stays() {
    let mut device = Device::new(SyncMode::TwoWay);
    with_copies(&device);
    let refs = [
        ("refs/tags/v1", "refs/remotes/mac/tags/v1", 'c'),
        ("refs/stash", "refs/remotes/mac/stash", 'd'),
        (
            "refs/remotes/origin/main",
            "refs/remotes/mac/origin/main",
            'e',
        ),
        ("refs/heads/feature/x", "refs/remotes/mac/feature/x", 'f'),
        (
            "modules/lib/refs/heads/main",
            "modules/lib/refs/remotes/mac/main",
            '1',
        ),
    ];
    write(
        &device,
        "app/.git/modules/lib/HEAD",
        "ref: refs/heads/main\n",
    );
    write(&device, "app/.git/modules/lib/objects/ab/cdef", "an object");
    for (original, _, letter) in refs {
        write(&device, &format!("app/.git/{original}"), &commit('0'));
        write(
            &device,
            &format!("app/.git/{original}{COPY}"),
            &commit(letter),
        );
    }
    // A branch with a dot has its copy with the end of the name behind it.
    write(&device, "app/.git/refs/heads/v1.2", &commit('0'));
    write(
        &device,
        "app/.git/refs/heads/v1~conflict-mac-1766000000000.2",
        &commit('2'),
    );
    let others = [
        "COMMIT_EDITMSG",
        "HEAD",
        "config",
        "index",
        "logs/refs/heads/main",
        "objects/ab/cdef",
        "worktrees/one/refs/bisect/bad",
    ];
    write(&device, "app/.git/worktrees/one/commondir", "../..\n");
    write(
        &device,
        "app/.git/worktrees/one/HEAD",
        "ref: refs/heads/one\n",
    );
    for name in others {
        write(&device, &format!("app/.git/{name}"), "one");
        write(&device, &format!("app/.git/{name}{COPY}"), "another");
    }
    write(&device, "app/.git/HEAD", "ref: refs/heads/main\n");
    // Files of the user: a time that is too short, and a place outside a repository.
    write(&device, "app/.git/refs/heads/main~conflict-mac-12", "mine");
    write(&device, "notes/refs/heads/main", "one");
    write(&device, &format!("notes/refs/heads/main{COPY}"), "another");

    start(&mut device, "nas");
    device.converge();
    device.scan();

    let files = repository(&device);
    assert_eq!(files["refs/remotes/mac/main"], commit('b'));
    assert_eq!(files["refs/remotes/mac/v1.2"], commit('2'));
    for (original, new, letter) in refs {
        assert_eq!(
            files.get(new),
            Some(&commit(letter)),
            "{original}: {files:?}"
        );
        assert_eq!(files[original], commit('0'));
    }
    let left: Vec<&str> = names_of(&files)
        .into_iter()
        .filter(|name| name.contains("~conflict-"))
        .collect();
    let mut stay: Vec<String> = others.iter().map(|name| format!("{name}{COPY}")).collect();
    stay.push(format!("notes/refs/heads/main{COPY}"));
    stay.push("refs/heads/main~conflict-mac-12".to_string());
    stay.sort();
    assert_eq!(left, stay);
    let mut questions: Vec<String> = others
        .iter()
        .map(|name| format!("app/.git/{name}"))
        .collect();
    questions.push("notes/refs/heads/main".to_string());
    questions.sort();
    assert_eq!(asked(&device), questions);
    assert!(device.trash_is_empty());
}

/// The database of `1.0.0-alpha.2` has a question for the copy.
#[test]
fn the_question_about_a_copy_of_a_branch_closes_with_its_new_name() {
    let mut device = Device::new(SyncMode::TwoWay);
    with_copies(&device);
    write(&device, LOCK, "");
    start(&mut device, "mac");
    device.converge();
    let main = device.local("app/.git/refs/heads/main");
    let now = timestamp_ms(device.now_ms);
    device
        .running()
        .runtime
        .state_db_mut()
        .create_decision(
            KIND_CONFLICT,
            crate::state_db::DecisionScope::Path,
            Some(&main),
            "Which version of main stays?",
            &[],
            &serde_json::json!({}),
            now,
        )
        .expect("the question");
    device.converge();
    assert_eq!(asked(&device), ["app/.git/refs/heads/main"]);
    std::fs::remove_file(device.local(LOCK)).expect("git ends");
    device.converge();
    assert_eq!(asked(&device), Vec::<String>::new());
    assert_eq!(repository(&device)["refs/remotes/mac/main"], commit('b'));
}

#[test]
fn a_name_that_is_taken_stays_with_its_commit() {
    let mut device = Device::new(SyncMode::TwoWay);
    with_copies(&device);
    let copies = [
        ("refs/heads/main~conflict-mac-1766000000001", 'c'),
        ("refs/heads/feature/x~conflict-mac-1766000000000", 'd'),
        ("refs/heads/main~conflict-nas-1766000000000", 'e'),
        ("refs/heads/main~conflict-a b~c-1766000000000", 'f'),
    ];
    for (name, letter) in copies {
        write(&device, &format!("app/.git/{name}"), &commit(letter));
    }
    // One name is a file, one is only in `packed-refs`, and one is a remote of the user.
    write(&device, "app/.git/refs/remotes/mac/main", &commit('1'));
    write(&device, "app/.git/refs/remotes/mac/feature", &commit('3'));
    let packed = format!(
        "# pack-refs with: peeled fully-peeled sorted \n{} refs/remotes/mac/main-2\n",
        commit('2').trim()
    );
    write(&device, "app/.git/packed-refs", &packed);
    write(
        &device,
        "app/.git/config",
        "[remote \"nas\"]\n\turl = ../nas\n",
    );

    start(&mut device, "mac");
    device.converge();
    let files = repository(&device);
    let named: Vec<(&str, &str)> = files
        .iter()
        .filter(|(name, _)| name.starts_with("refs/remotes/"))
        .map(|(name, text)| (name.as_str(), &text[..1]))
        .collect();
    assert_eq!(
        named,
        [
            ("refs/remotes/a-b-c/main", "f"),
            ("refs/remotes/mac/feature", "3"),
            ("refs/remotes/mac/feature-x", "d"),
            ("refs/remotes/mac/main", "1"),
            ("refs/remotes/mac/main-3", "b"),
            ("refs/remotes/mac/main-4", "c"),
            ("refs/remotes/nas-vapor/main", "e"),
        ]
    );
    assert!(!names_of(&files).iter().any(|name| name.contains('~')));
}

/// It can last for days, as with a lock that a killed command left.
#[test]
fn a_copy_waits_while_git_works_and_asks_when_that_lasts() {
    let mut device = Device::new(SyncMode::TwoWay);
    with_copies(&device);
    write(&device, LOCK, "");
    start(&mut device, "mac");
    device.converge();
    device.converge();
    let copy = format!("app/.git/refs/heads/main{COPY}");
    assert!(device.local(&copy).is_file() && device.has_row(&copy));
    assert_eq!(asked(&device), Vec::<String>::new());
    for _ in 0..constants::engine::GIT_WAIT_SHOWN_AFTER_SECONDS / 5 {
        device.tick(5_000);
    }
    assert_eq!(asked(&device), ["app/.git/refs/heads/main"]);
    std::fs::remove_file(device.local(LOCK)).expect("git ends");
    device.converge();
    assert_eq!(repository(&device)["refs/remotes/mac/main"], commit('b'));
    assert_eq!(asked(&device), Vec::<String>::new());
}

/// While this device was off, another one gave both copies a name, and git put these into
/// `packed-refs`. This device never saw the first copy, so the first name looks free here.
#[test]
fn a_name_that_the_cloud_has_is_not_free() {
    let other = "app/.git/refs/heads/main~conflict-mac-1766000000001";
    let mut nas = Device::new(SyncMode::PullOnly);
    write(&nas, "app/.git/HEAD", "ref: refs/heads/main\n");
    for name in [
        "app/.git/HEAD",
        "app/.git/config",
        "app/.git/refs/heads/main",
        other,
    ] {
        let path = nas.cloud.root.join(name);
        std::fs::create_dir_all(path.parent().expect("a folder")).expect("the folders");
        let text = match name {
            "app/.git/HEAD" => "ref: refs/heads/main\n".to_string(),
            "app/.git/config" => "[core]\n".to_string(),
            name if name == other => commit('c'),
            _ => commit('a'),
        };
        std::fs::write(path, text).expect("write");
    }
    start(&mut nas, "nas");
    nas.converge();
    assert!(nas.local(other).is_file() && nas.has_row(other));
    nas.stop();
    nas.sync_mode = SyncMode::TwoWay;

    let packed = format!(
        "# pack-refs with: peeled fully-peeled sorted \n{} refs/remotes/mac/main\n{} \
         refs/remotes/mac/main-2\n",
        commit('b').trim(),
        commit('c').trim()
    );
    std::fs::write(nas.cloud.root.join("app/.git/packed-refs"), &packed).expect("git gc");
    nas.cloud.remove_with_no_feed_entry(other);
    start(&mut nas, "nas");
    for _ in 0..60 {
        nas.tick(1_000);
        assert!(
            !nas.local(NEW).exists(),
            "it hides the commit that has the name"
        );
    }
    nas.converge();
    let files = repository(&nas);
    assert_eq!(files["packed-refs"], packed);
    assert_eq!(
        names_of(&files),
        ["HEAD", "config", "packed-refs", "refs/heads/main"]
    );
}

/// Its commit would have no name in the cloud any more, or a hidden one would go there.
#[test]
fn a_copy_keeps_its_name_when_a_rule_hides_the_old_or_the_new_one() {
    for rule in ["app/.git/refs/remotes/", "app/.git/refs/heads/"] {
        let mut device = Device::new(SyncMode::TwoWay);
        with_copies(&device);
        write(&device, LOCK, "");
        start(&mut device, "mac");
        device.converge();
        device.stop();
        write(&device, ".vaporignore", &format!("{rule}\n"));
        std::fs::remove_file(device.local(LOCK)).expect("git ends");
        start(&mut device, "mac");
        device.converge();
        device.scan();
        let copy = format!("app/.git/refs/heads/main{COPY}");
        for root in [&device.watch_root, &device.cloud.root] {
            assert!(root.join(&copy).is_file(), "{rule}");
            assert!(!root.join(NEW).exists(), "{rule}");
        }
    }
}

/// The refs of the repository, each with the first letter of its commit. Both sides have the
/// same.
fn refs(device: &Device) -> Vec<(String, String)> {
    let read = |root: &Path| -> Vec<(String, String)> {
        let folder = root.join("app").join(".git").join("refs");
        let names = files_under(&folder).into_iter();
        names
            .map(|name| {
                let text = std::fs::read_to_string(folder.join(&name)).expect("a ref");
                (name, text[..1].to_string())
            })
            .collect()
    };
    let here = read(&device.watch_root);
    assert_eq!(here, read(&device.cloud.root), "both sides");
    here
}

/// The copies stay with their questions, and `git gc` throws away what no ref leads to.
#[test]
fn each_commit_that_only_another_copy_names_gets_a_branch() {
    use crate::git_objects::for_tests::write_commit;
    let mut device = Device::new(SyncMode::TwoWay);
    with_copies(&device);
    let git = device.local("app/.git");
    let id = |letter: char| commit(letter).trim().to_string();
    write_commit(&git, &id('a'), &[id('4')]);
    for letter in ['b', 'c', 'd', 'e', '1', '2', '4'] {
        write_commit(&git, &id(letter), &[]);
    }
    write(&device, "app/.git/worktrees/one/commondir", "../..\n");
    write(
        &device,
        "app/.git/worktrees/one/HEAD",
        "ref: refs/heads/one\n",
    );
    write(&device, "app/.git/packed-refs", "");
    write(&device, "app/.git/logs/refs/stash", "");
    let line = |id: String| format!("{} {id} A <a@example.com> 1 +0100\tWIP\n", "0".repeat(40));
    // The branch leads to `4`, and `3` is not on this device.
    let packed = format!(
        "# pack-refs with: peeled fully-peeled sorted \n{} refs/heads/main\n{} \
         refs/heads/older\n{} refs/heads/topic\n{} refs/tags/away\n",
        id('a'),
        id('4'),
        id('c'),
        id('3')
    );
    let copies = [
        ("HEAD", commit('d')),
        ("logs/refs/stash", line(id('1')) + &line(id('2'))),
        ("packed-refs", packed),
        ("worktrees/one/HEAD", commit('e')),
    ];
    for (name, text) in &copies {
        write(&device, &format!("app/.git/{name}{COPY}"), text);
    }
    let expected: Vec<(String, String)> = [
        ("heads/main", "a"),
        ("remotes/mac/detached", "d"),
        ("remotes/mac/detached-one", "e"),
        ("remotes/mac/main", "b"),
        ("remotes/mac/stash-0", "2"),
        ("remotes/mac/stash-1", "1"),
        ("remotes/mac/topic", "c"),
    ]
    .map(|(name, letter)| (name.to_string(), letter.to_string()))
    .into();
    let questions = copies
        .each_ref()
        .map(|(name, _)| format!("app/.git/{name}"));
    // The second start finds nothing more to do.
    for _ in 0..2 {
        start(&mut device, "nas");
        device.converge();
        assert_eq!(refs(&device), expected);
        assert_eq!(asked(&device), questions);
        device.stop();
    }
    start(&mut device, "nas");
    write_commit(&git, &id('3'), &[]);
    for _ in 0..constants::engine::GIT_WAIT_SHOWN_AFTER_SECONDS / 5 + 10 {
        device.tick(5_000);
    }
    device.converge();
    let late = ("remotes/mac/tags/away".to_string(), "3".to_string());
    assert!(refs(&device).contains(&late), "its commit came later");
}

/// The rename is done, and nobody told the queue of it.
#[test]
fn a_stop_right_after_the_rename_loses_nothing() {
    let mut device = Device::new(SyncMode::TwoWay);
    with_copies(&device);
    start(&mut device, "mac");
    let new = device.local("app/.git/refs/remotes/mac/main");
    for _ in 0..100 {
        device.tick(1_000);
        if new.is_file() {
            break;
        }
    }
    assert!(new.is_file());
    device.stop();
    start(&mut device, "mac");
    device.converge();
    let files = repository(&device);
    assert_eq!(files["refs/remotes/mac/main"], commit('b'));
    assert!(!names_of(&files).iter().any(|name| name.contains('~')));
}

/// A file has the name of the folder that each new name needs.
#[test]
fn a_copy_that_gets_no_name_keeps_its_question() {
    let mut device = Device::new(SyncMode::TwoWay);
    with_copies(&device);
    write(&device, "app/.git/refs/remotes/mac", &commit('1'));
    start(&mut device, "mac");
    device.converge();
    device.converge();
    let files = repository(&device);
    assert_eq!(files[&format!("refs/heads/main{COPY}")], commit('b'));
    assert_eq!(files["refs/remotes/mac"], commit('1'));
    assert_eq!(asked(&device), ["app/.git/refs/heads/main"]);
}

/// Both have the copy, and both rename it at the same moment. A mirror renames nothing.
#[test]
fn two_devices_give_a_copy_the_same_name() {
    let mut mac = Device::new(SyncMode::TwoWay);
    with_copies(&mac);
    write(&mac, LOCK, "");
    start(&mut mac, "mac");
    mac.converge();

    let mut nas = Device::new(SyncMode::PullOnly);
    nas.cloud = mac.cloud.clone();
    nas.now_ms = mac.now_ms;
    start(&mut nas, "nas");
    nas.converge();
    nas.converge();
    let copy = format!("app/.git/refs/heads/main{COPY}");
    assert!(nas.has_row(&copy) && nas.local(&copy).is_file(), "a mirror");
    nas.stop();
    nas.sync_mode = SyncMode::TwoWay;
    start(&mut nas, "nas");
    std::fs::remove_file(mac.local(LOCK)).expect("git ends");
    for _ in 0..60 {
        mac.tick(1_000);
        nas.tick(1_000);
    }
    mac.scan();
    nas.scan();
    mac.scan();
    let files = repository(&mac);
    assert_eq!(files, repository(&nas));
    assert_eq!(files["refs/remotes/mac/main"], commit('b'));
    assert_eq!(
        names_of(&files),
        ["HEAD", "config", "refs/heads/main", "refs/remotes/mac/main"]
    );
    assert_eq!((asked(&mac), asked(&nas)), (Vec::new(), Vec::new()));
}

const NEW: &str = "app/.git/refs/remotes/mac/main";

/// Longer than each removal waits for a file that can be its other half.
fn for_an_hour(device: &mut Device, looks: impl Fn(&Device)) {
    for _ in 0..720 {
        device.tick(5_000);
        looks(device);
    }
}

/// The new name takes long on its way up. The cloud has the commit under the one name or
/// the other at each moment.
#[test]
fn the_cloud_keeps_a_copy_until_it_has_the_new_name() {
    let copy = format!("app/.git/refs/heads/main{COPY}");
    let mut device = Device::new(SyncMode::TwoWay);
    with_copies(&device);
    write(&device, LOCK, "");
    start(&mut device, "mac");
    device.converge();
    device.cloud.book().stat_fails_at = Some(NEW.to_string());
    std::fs::remove_file(device.local(LOCK)).expect("git ends");
    for_an_hour(&mut device, |device| {
        assert!(device.cloud.root.join(&copy).is_file());
    });
    assert!(device.local(NEW).is_file() && !device.local(&copy).exists());
    assert!(!device.cloud.root.join(NEW).exists());
    device.cloud.book().stat_fails_at = None;
    device.converge();
    assert_eq!(repository(&device)["refs/remotes/mac/main"], commit('b'));
    assert!(!device.cloud.root.join(&copy).exists());
}

/// The same on the way down to another device.
#[test]
fn another_device_keeps_a_copy_until_it_has_the_new_name() {
    let copy = format!("app/.git/refs/heads/main{COPY}");
    let mut mac = Device::new(SyncMode::TwoWay);
    with_copies(&mac);
    write(&mac, LOCK, "");
    start(&mut mac, "mac");
    mac.converge();
    let mut nas = Device::new(SyncMode::PullOnly);
    nas.cloud = mac.cloud.clone();
    start(&mut nas, "nas");
    nas.converge();
    assert!(nas.local(&copy).is_file());

    std::fs::remove_file(mac.local(LOCK)).expect("git ends");
    mac.converge();
    assert!(!mac.cloud.root.join(&copy).exists());
    nas.cloud.book().download_fails = Some(NEW.to_string());
    nas.queue_a_walk_after_a_storm("app");
    for_an_hour(&mut nas, |nas| assert!(nas.local(&copy).is_file()));
    assert!(!nas.local(NEW).exists());
    nas.cloud.book().download_fails = None;
    nas.converge();
    nas.scan();
    assert_eq!(repository(&nas), repository(&mac));
}
