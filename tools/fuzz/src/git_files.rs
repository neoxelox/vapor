//! The files of a git repository that Vapor reads itself, as git, another program, or
//! another device left them: a loose object, the list of a pack, an object that is
//! kept as a change of another one, and the index.

use std::io::Cursor;
use std::path::Path;

use vapor_daemon::git_index::index_in;
use vapor_daemon::git_objects::{
    Objects, changed, commit_in, loose_object_in, place_in, tagged_in, tree_in,
};
use vapor_shared::constants::repository::OBJECT_BYTES_AT_MOST;

/// The id of an object becomes a part of a path, so it is an id and nothing else.
fn check_the_id(id: &str) {
    assert!(
        matches!(id.len(), 40 | 64) && id.bytes().all(|byte| byte.is_ascii_hexdigit()),
        "{id:?} is no id"
    );
}

fn check_an_object(content: &[u8]) {
    if let Some((tree, parents)) = commit_in(content) {
        parents
            .iter()
            .chain([&tree])
            .for_each(|id| check_the_id(id));
    }
    if let Some(id) = tagged_in(content) {
        check_the_id(&id);
    }
    for id_bytes in [20, 32] {
        for entry in tree_in(content, id_bytes).unwrap_or_default() {
            check_the_id(&entry.id);
        }
    }
}

/// The bytes of a pack, which a right list leads into: the object `aa…` is the first one,
/// and the first byte says where `bb…` begins. Each can be a change of the other one.
fn check_a_pack(data: &[u8]) {
    let Some((second, bodies)) = data.split_first() else {
        return;
    };
    let temp = tempfile::tempdir().expect("a temporary directory");
    let folder = temp.path().join("objects/pack");
    std::fs::create_dir_all(&folder).expect("a folder");
    let head = b"PACK\0\0\0\x02\0\0\0\x02";
    let write = |name: &str, content: Vec<u8>| {
        std::fs::write(folder.join(name), content).expect("a file");
    };
    write("pack-1.pack", [head, bodies].concat());
    let mut list = b"\xfftOc\0\0\0\x02".to_vec();
    for first in 0..=255u8 {
        let count = u32::from(first >= 0xaa) + u32::from(first >= 0xbb);
        list.extend(count.to_be_bytes());
    }
    list.extend([[0xaa; 20], [0xbb; 20]].concat());
    list.extend([0; 8]);
    for at in [0, u32::from(*second)] {
        list.extend((head.len() as u32 + at).to_be_bytes());
    }
    write("pack-1.idx", list);
    check_the_objects_of(temp.path());
}

fn check_the_objects_of(git: &Path) {
    let objects = Objects::of(git);
    // One file `a`, against folders that can name themselves.
    let mut index = b"DIRC\0\0\0\x02\0\0\0\x01".to_vec();
    index.extend([0; 24]);
    index.extend(0o100_644u32.to_be_bytes());
    index.extend([[0; 12].as_slice(), &[0x7a; 20], b"\0\x01a\0", &[0; 20]].concat());
    let index = index_in(&index, 20).expect("an index");
    let _ = index.is_of(Some(&"a".repeat(40)), &|id| objects.tree(id));
    let [first, second, missing] = ["a", "b", "c"].map(|letter| letter.repeat(40));
    assert!(objects.has(&first) && objects.has(&second) && !objects.has(&missing));
    for (id, other) in [(&first, &second), (&second, &first)] {
        let commit = objects.commit(id);
        if let Some((tree, parents)) = &commit {
            parents.iter().chain([tree]).for_each(|id| check_the_id(id));
        }
        for entry in objects.tree(id).unwrap_or_default() {
            check_the_id(&entry.id);
        }
        // It ends, also when a commit is its own parent. A commit that is only named is no
        // part of the history, and a parent that is there is one.
        let leads_to = |wanted: &String| {
            let found = objects.first_in_history(id, &|commit| commit == wanted);
            let led_to = objects.led_to([id.clone()], &[wanted.clone()].into());
            assert_eq!(found.is_some(), !led_to.is_empty());
            found.is_some()
        };
        assert!(!leads_to(&missing));
        let is_a_parent = commit.is_some_and(|(_, parents)| parents.contains(other));
        assert!(leads_to(other) || !is_a_parent || objects.commit(other).is_none());
    }
}

pub fn git_files(data: &[u8]) {
    check_an_object(data);
    check_a_pack(data);
    for id in ["00", "7a", "ff"] {
        for length in [40, 64] {
            let id = format!("{id}{}", "07".repeat(length / 2 - 1));
            let _ = place_in(Cursor::new(data), &id);
        }
    }
    if let Some((_, content)) = loose_object_in(data) {
        assert!(content.len() as u64 <= OBJECT_BYTES_AT_MOST);
        check_an_object(&content);
    }
    // The first byte says where the object ends and its change begins.
    if let Some((at, rest)) = data.split_first() {
        let (base, change) = rest.split_at(usize::from(*at).min(rest.len()));
        let changed = changed(base, change).unwrap_or_default();
        assert!(changed.len() as u64 <= OBJECT_BYTES_AT_MOST);
    }
    for id_bytes in [20, 32] {
        if let Some(index) = index_in(data, id_bytes) {
            index
                .entries
                .iter()
                .for_each(|entry| check_the_id(&entry.id));
        }
    }
}
