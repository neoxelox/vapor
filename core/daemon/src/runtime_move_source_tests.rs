//! The user gives an entry another name or place here, and another device puts a
//! new one at its old name in the cloud. The move takes the object that the index
//! holds and never the new one, whenever that one comes.

use super::*;

/// When the entry of the index leaves the cloud. The new one comes right after a
/// look of this device at the old name.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Leaves {
    BeforeTheLook,
    AfterTheLook,
}

/// What this cloud tells its entries apart by.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Ids {
    Each,
    /// The index holds the ids of the files, and none of the folder.
    EachAndNoFolderInTheIndex,
    Folders,
    None,
}

/// Another device removes `gone`, the deepest entry first. The id that each had.
fn leaves(cloud: &IdCloud, gone: &[&str]) -> Vec<(String, Option<String>)> {
    let gone = gone.iter().filter(|name| cloud.root.join(name).exists());
    gone.map(|name| {
        let path = cloud.root.join(name);
        let is_folder = path.is_dir();
        match is_folder {
            true => vapor_platform::fs_ops::remove_empty_folder(&path).expect("the folder leaves"),
            false => {
                std::fs::remove_file(&path).expect("the file leaves");
                carry_the_tag(&path, None);
            }
        }
        let mut book = cloud.book();
        let id = book.id_for(name, is_folder);
        book.forget(name);
        (name.to_string(), id)
    })
    .collect()
}

/// The files of one side, with their content.
type Files = Vec<(String, Vec<u8>)>;

/// The user moves `from` to `to`. A new entry with the file `new` comes to the old
/// name after look number `look` of this device at it. What both sides hold in
/// the end, or `None` when there are fewer looks.
fn after_a_new_one_came(
    ids: Ids,
    (from, to): (&str, &str),
    gone: &'static [&'static str],
    new: &'static str,
    when: Leaves,
    look: usize,
) -> Option<[Files; 2]> {
    let files: &[(&str, &[u8])] = &[
        ("in/a.txt", b"the synced one"),
        ("in/b.txt", b"next to it"),
        ("pics/p.txt", b"another folder"),
    ];
    let without_ids = matches!(ids, Ids::Folders | Ids::None);
    let mut device = if ids == Ids::EachAndNoFolderInTheIndex {
        device_whose_folders_have_no_id(files)
    } else {
        let mut device = Device::synced_on(SyncMode::TwoWay, files, without_ids);
        device.cloud.book().folders_have_ids = ids == Ids::Folders;
        device.start();
        device.converge();
        device
    };
    let left = match when {
        Leaves::BeforeTheLook => leaves(&device.cloud, gone),
        Leaves::AfterTheLook => Vec::new(),
    };
    std::fs::rename(device.local(from), device.local(to)).expect("the user moves it");
    let looks = device.cloud.book().stats.get(from).copied().unwrap_or(0);
    let comes = move |cloud: &IdCloud| {
        for (name, id) in left.into_iter().chain(leaves(cloud, gone)) {
            cloud.announce_removal(&name, id, cloud.now());
        }
        let file = cloud.root.join(new);
        std::fs::create_dir_all(file.parent().expect("a folder")).expect("its folder");
        cloud.create(new, b"the new one");
    };
    device.cloud.book().after_stat = Some((from.to_string(), looks + look, Box::new(comes)));
    device.converge_in_steps_of(1_000);
    if device.cloud.book().after_stat.is_some() {
        return None;
    }
    device.converge();
    device.scan();
    Some([&device.watch_root, &device.cloud.root].map(|root| names_and_bodies(root)))
}

#[test]
fn a_move_takes_no_entry_that_came_to_the_old_name() {
    const FILE: &[&str] = &["in/a.txt"];
    const FOLDER: &[&str] = &["in/a.txt", "in/b.txt", "in"];
    let (synced, next, new) = ("the synced one", "next to it", "the new one");
    let the_disk_tells = vapor_platform::fs_ops::volume_tells_folders_apart(&std::env::temp_dir());
    let mut wrong = String::new();
    for (moved, gone, came, wanted) in [
        (
            ("in/a.txt", "pics/x.txt"),
            FILE,
            "in/a.txt",
            [
                ("in/a.txt", new),
                ("in/b.txt", next),
                ("pics/x.txt", synced),
            ],
        ),
        (
            ("in", "kept"),
            FOLDER,
            "in/n.txt",
            [
                ("in/n.txt", new),
                ("kept/a.txt", synced),
                ("kept/b.txt", next),
            ],
        ),
    ] {
        let mut wanted = Vec::from(wanted);
        wanted.push(("pics/p.txt", "another folder"));
        wanted.sort();
        for ids in [
            Ids::Each,
            Ids::EachAndNoFolderInTheIndex,
            Ids::Folders,
            Ids::None,
        ] {
            for when in [Leaves::BeforeTheLook, Leaves::AfterTheLook] {
                // The disk under this cloud compares a file that has no id by its
                // size and its time, when it keeps the numbers of its files.
                // Nothing tells two folders with no id apart.
                let has_an_id = ids == Ids::Each
                    || ids == Ids::EachAndNoFolderInTheIndex
                    || (ids == Ids::Folders && gone == FOLDER);
                let nothing_tells = !has_an_id && (gone == FOLDER || !the_disk_tells);
                if when == Leaves::AfterTheLook && nothing_tells {
                    continue;
                }
                // Without an id for each object, the looks are the ones with it. A folder
                // with no id in the index moves in two steps, with a look more.
                let numbers = match ids {
                    Ids::Each | Ids::EachAndNoFolderInTheIndex => 1..100,
                    Ids::Folders | Ids::None => 1..2,
                };
                let mut looks = 0;
                for look in numbers {
                    let Some(sides) = after_a_new_one_came(ids, moved, gone, came, when, look)
                    else {
                        break;
                    };
                    looks += 1;
                    for (side, files) in ["here", "cloud"].into_iter().zip(sides) {
                        let files: Vec<(String, String)> = (files.into_iter())
                            .map(|(name, body)| (name, String::from_utf8(body).expect("text")))
                            .collect();
                        let same = (files.iter())
                            .map(|(name, body)| (name.as_str(), body.as_str()))
                            .eq(wanted.iter().copied());
                        if !same {
                            wrong += &format!(
                                "\n{moved:?} {ids:?} {when:?} look {look}, {side}: {files:?}"
                            );
                        }
                    }
                }
                assert!(
                    looks > 0,
                    "{moved:?} {ids:?} {when:?}: no look at the old name"
                );
            }
        }
    }
    assert!(wrong.is_empty(), "{wrong}");
}

/// A cloud folder on a disk moved the new folder, and the disk refused to put it
/// back. So the folder of another device stands at the name of the user. The two
/// become one folder there, and each content stays.
///
/// Where folders have no number here, the engine looks one time more before the
/// move, so the new folder comes after the look that a move follows.
#[test]
fn a_new_folder_that_cannot_go_back_takes_no_content_away() {
    for nothing_tells in [false, true] {
        crate::root_identity::NOTHING_TELLS_FOLDERS_APART.set(nothing_tells);
        let moved = (1..5).any(a_new_folder_stays_at_the_new_name);
        assert!(moved, "no move followed a look, {nothing_tells}");
    }
}

/// The case for one look at the old name. Whether a move follows the look.
fn a_new_folder_stays_at_the_new_name(look: usize) -> bool {
    let files: &[(&str, &[u8])] = &[("in/a.txt", b"the synced one"), ("in/b.txt", b"next to it")];
    let mut device = Device::synced_on(SyncMode::TwoWay, files, true);
    device.cloud.book().folders_have_ids = true;
    device.start();
    device.converge();
    std::fs::rename(device.local("in"), device.local("kept")).expect("the user moves it");
    let looks = device.cloud.book().stats.get("in").copied().unwrap_or(0);
    let comes = |cloud: &IdCloud| {
        for (name, id) in leaves(cloud, &["in/a.txt", "in/b.txt", "in"]) {
            cloud.announce_removal(&name, id, cloud.now());
        }
        std::fs::create_dir(cloud.root.join("kept")).expect("the new folder");
        cloud.announce_folder("kept");
        cloud.create("kept/a.txt", b"the new one");
        cloud.create("kept/n.txt", b"next to the new one");
        cloud.book().next_move = Some(MoveFault::NotMade);
    };
    device.cloud.book().after_stat = Some(("in".to_string(), looks + look, Box::new(comes)));
    device.converge_in_steps_of(1_000);
    if device.cloud.book().after_stat.is_some() {
        return false;
    }
    let was_moved = device.cloud.book().next_move.take().is_none();
    device.converge();
    device.scan();

    let here = names_and_bodies(&device.watch_root);
    assert_eq!(here, names_and_bodies(&device.cloud.root));
    let mut bodies: Vec<&[u8]> = here.iter().map(|(_, body)| body.as_slice()).collect();
    bodies.sort();
    let wanted: [&[u8]; 4] = [
        b"next to it",
        b"next to the new one",
        b"the new one",
        b"the synced one",
    ];
    assert_eq!(bodies, wanted, "{here:?}");
    assert!(device.trash_is_empty(), "{here:?}");
    was_moved
}
