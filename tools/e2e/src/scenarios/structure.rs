//! Names and shapes: renames, moves across subtrees, directory trees,
//! and a path that changes type. These are the operations a real fs
//! watcher reports as fragments the engine has to reassemble.

use std::fs;
use std::path::Path;
use std::time::Duration;

use vapor_shared::constants;

use crate::diskimage::{DiskImage, ImageFs};
use crate::host::Need;
use crate::scenario::{
    CONVERGE_TIMEOUT, Ctx, Expect, OracleMode, Scenario, conflict_copy_exists, read_string,
    tree_contains_content, write_file,
};
use crate::scenarios::disks::staged_file_in;
use crate::scenarios::sync::start_primary;
use crate::wait;
use crate::{Failure, ensure};

pub fn scenarios() -> Vec<Scenario> {
    vec![
        Scenario {
            id: "S25",
            name: "rename-and-move",
            proves: "renaming a file, renaming a directory with children, and moving a file across subtrees converge to the same shape in the cloud",
            needs: &[Need::NativeWatcher, Need::Filesystem],
            expect: Expect::Pass,
            run: rename_and_move,
        },
        Scenario {
            id: "S47",
            name: "local-rename-is-a-move",
            proves: "renaming a synced file locally moves the cloud object in place (same inode, no re-upload) and re-keys the index",
            needs: &[Need::NativeWatcher, Need::Filesystem, Need::Unix],
            expect: Expect::Pass,
            run: local_rename_is_a_move,
        },
        Scenario {
            id: "S91",
            name: "local-folder-rename-is-one-move",
            proves: "a synced folder with nested folders, empty folders, and more than sixteen files that is renamed on this device is one move of the cloud folder: the folder, a folder in it, and each file are the same ones under the new name (same inode), no file is moved or sent one by one, and nothing goes to a trash",
            needs: &[Need::NativeWatcher, Need::Filesystem, Need::Unix],
            expect: Expect::Pass,
            run: local_folder_rename_is_one_move,
        },
        Scenario {
            id: "S92",
            name: "local-folder-rename-while-stopped-is-one-move",
            proves: "a synced folder that is renamed on this device while Vapor does not run, with one file changed and one file added in it, is one move of the cloud folder at the next start (same inode); the changed file and the new file are sent, and each other file is the same object as before",
            needs: &[Need::NativeWatcher, Need::Filesystem, Need::Unix],
            expect: Expect::Pass,
            run: local_folder_rename_while_stopped_is_one_move,
        },
        Scenario {
            id: "S184",
            name: "local-folder-moved-with-a-new-first-file-is-one-move",
            proves: "a synced folder that is moved into another synced folder on this device while Vapor does not run, with a new file in it that is the first of the folder by name, is one move of the cloud folder at the next start (same inode); the new file is sent after it, each other file is the same object as before, and nothing goes to a trash",
            needs: &[Need::NativeWatcher, Need::Filesystem, Need::Unix],
            expect: Expect::Pass,
            run: local_folder_moved_with_a_new_first_file_is_one_move,
        },
        Scenario {
            id: "S185",
            name: "local-folder-renamed-during-a-download-in-it-is-one-move",
            proves: "a synced folder that is renamed on this device while three files that another device put in its cloud folder come down, one in transfer and two that wait for their turn, is one move of the cloud folder (same inode); each file lands whole in the folder under its new name, the old name is made again on neither side, no staged file and no conflict copy is left, and nothing goes to a trash",
            needs: &[Need::NativeWatcher, Need::Filesystem, Need::Unix],
            expect: Expect::Pass,
            run: local_folder_renamed_during_a_download_in_it_is_one_move,
        },
        Scenario {
            id: "S194",
            name: "cloud-folder-renamed-during-an-upload-in-it-stays-one-folder",
            proves: "a synced folder that another device renames in the cloud while a large file in it uploads from this device, right after a save, a new file, a deletion, and a rename of the user in it, is one folder under its new name on both sides (same cloud folder); each act of the user is in it, the old name is made again on neither side, and no staged file and no conflict copy is left",
            needs: &[Need::NativeWatcher, Need::Filesystem, Need::Unix],
            expect: Expect::Pass,
            run: cloud_folder_renamed_during_an_upload_in_it_stays_one_folder,
        },
        Scenario {
            id: "S195",
            name: "work-and-a-cloud-rename-during-a-pause-stay-one-folder",
            proves: "a save, a new file, and a deletion in a synced folder while sync is paused, and a rename of that folder by another device in the same pause, end in one folder under its new name on both sides after the resume (same cloud folder): the save and the new file are in it, the deleted file is on neither side, and the old name is made again on neither side",
            needs: &[Need::NativeWatcher, Need::Filesystem, Need::Unix],
            expect: Expect::Pass,
            run: work_and_a_cloud_rename_during_a_pause_stay_one_folder,
        },
        Scenario {
            id: "S168",
            name: "local-folder-rename-after-edits-is-one-move",
            proves: "a synced folder that is renamed on this device while Vapor does not run, after an edit in two of the sixteen files that tell the folder by its index, is one move of the cloud folder at the next start (same inode); the two edits are sent after it, each other file is the same object as before, and nothing goes to a trash",
            needs: &[Need::NativeWatcher, Need::Filesystem, Need::Unix],
            expect: Expect::Pass,
            run: local_folder_rename_after_edits_is_one_move,
        },
        Scenario {
            id: "S169",
            name: "edited-copy-of-a-removed-folder-is-a-new-folder",
            proves: "a copy of a synced folder that keeps the times of its files, with an edit in two of them, made while Vapor does not run and with the folder itself removed, is a new folder in the cloud at the next start and not the old one under another name: it holds each file one time and the two edits, on both sides, the old cloud folder goes, and there is no conflict copy and no question",
            needs: &[Need::NativeWatcher, Need::Filesystem, Need::Unix],
            expect: Expect::Pass,
            run: edited_copy_of_a_removed_folder_is_a_new_folder,
        },
        Scenario {
            id: "S170",
            name: "files-moved-behind-a-slow-upload-are-moves",
            proves: "twenty synced files that this device moves into another folder while large uploads hold every place for an upload, for longer than the nine seconds that a deletion waited before, are twenty moves of the same cloud objects: nothing is removed from the cloud, sent again, or put in a trash",
            needs: &[Need::NativeWatcher, Need::Filesystem, Need::Unix],
            expect: Expect::Pass,
            run: files_moved_behind_a_slow_upload_are_moves,
        },
        Scenario {
            id: "S154",
            name: "cloud-folder-rename-is-one-rename",
            proves: "a synced folder with nested folders, empty files, and more than sixteen files that gets another name in a cloud folder on a disk while Vapor runs is one rename on this device: the folder, a folder in it, and each file are the same ones under the new name (same inode), no file comes down or moves one by one, and nothing goes to a trash",
            needs: &[Need::NativeWatcher, Need::Filesystem, Need::Unix],
            expect: Expect::Pass,
            run: cloud_folder_rename_is_one_rename,
        },
        Scenario {
            id: "S155",
            name: "cloud-folder-rename-keeps-what-only-this-device-holds",
            proves: "a synced folder that gets another name in a cloud folder on a disk while Vapor runs, and that holds a file an ignore rule keeps on this device only: one folder stays on this device, under the new name, with that file in it, and no folder is left under the old name",
            needs: &[Need::NativeWatcher, Need::Filesystem, Need::Unix],
            expect: Expect::Pass,
            run: cloud_folder_rename_keeps_what_only_this_device_holds,
        },
        Scenario {
            id: "S73",
            name: "cloud-folder-rename-leaves-no-empty-folder",
            proves: "a synced folder that is renamed in the cloud while Vapor does not run: after the next start this device has it under the new name with its files, and no empty folder is left under the old one",
            needs: &[Need::NativeWatcher, Need::Filesystem],
            expect: Expect::Pass,
            run: cloud_folder_rename_leaves_no_empty_folder,
        },
        Scenario {
            id: "S362",
            name: "cloud-folder-removed-and-made-again",
            proves: "another device takes a synced folder out of the cloud folder and makes one of its name at once, with one new file and one of the old ones: with no scan of everything the other old files leave this device, and the two that are there stay",
            needs: &[Need::NativeWatcher, Need::Filesystem],
            expect: Expect::Pass,
            run: cloud_folder_removed_and_made_again,
        },
        Scenario {
            id: "S86",
            name: "cloud-folder-rename-leftover-folder",
            proves: "a folder whose files another device moved into a new cloud folder, one by one, while Vapor did not run, is removed when everything left in it is a file that an OS wrote there by itself (.DS_Store, Thumbs.db), and those files are in the trash; a folder that holds anything else (an ignored build tree) stays as it is",
            needs: &[Need::NativeWatcher, Need::Filesystem],
            expect: Expect::Pass,
            run: cloud_folder_rename_leftover_folder,
        },
        Scenario {
            id: "S90",
            name: "cloud-folder-on-a-disk-keeps-deleted-files",
            proves: "a file that is deleted on this device leaves the cloud folder and waits in the trash of that folder (.vapor/cloud-trash, under its day and its path); the trash never syncs to the device, and a scan of everything neither brings the file back nor removes it from the trash",
            needs: &[Need::NativeWatcher, Need::Filesystem],
            expect: Expect::Pass,
            run: cloud_folder_on_a_disk_keeps_deleted_files,
        },
        Scenario {
            id: "S173",
            name: "cloud-trash-of-a-disabled-profile-ages-out",
            proves: "the trash of a cloud folder on a disk loses its days past the retention also while its profile is disabled, with the cloud folder written with ~ in vapor.json: at the start of the daemon the old day goes, a day inside the retention stays, and the daemon log counts the day",
            needs: &[Need::NativeWatcher, Need::Filesystem],
            expect: Expect::Pass,
            run: cloud_trash_of_a_disabled_profile_ages_out,
        },
        Scenario {
            id: "S88",
            name: "disk-mounted-inside-the-local-root",
            proves: "a disk mounted at a folder of the local root syncs in no direction: its files are not sent, a cloud file of that folder is not written onto it, the synced file that it hides is not removed from the cloud, and when the disk leaves nothing is deleted and the folder syncs again",
            needs: &[Need::NativeWatcher, Need::Filesystem, Need::DiskImage],
            expect: Expect::Pass,
            run: disk_mounted_inside_the_local_root,
        },
        Scenario {
            id: "S95",
            name: "disk-mounted-inside-the-cloud-folder",
            proves: "a disk mounted at a folder of a cloud folder on a disk syncs in no direction: its files do not come down, no file of this device is written onto it, the synced files that it hides are not removed from this device, no scan fails, and when the disk leaves nothing is deleted, an edit made meanwhile goes up, and no conflict copy is made; a folder that this device removes while a disk is mounted two folders down in its cloud folder, over a synced file, loses its other files in the cloud, the folders on the way to the disk stay, the removal ends and no scan asks for it again, and the file that the disk hid leaves the cloud when the disk is away",
            needs: &[Need::NativeWatcher, Need::Filesystem, Need::DiskImage],
            expect: Expect::Pass,
            run: disk_mounted_inside_the_cloud_folder,
        },
        Scenario {
            id: "S97",
            name: "cloud-rename-of-a-folder-under-a-disk",
            proves: "a synced folder that a disk is mounted at on this device, and that gets another name in the cloud: its files come down under the new name next to the mount point, nothing on the disk moves or is added, and when the disk leaves the copies under the old name go to the trash and nothing is lost",
            needs: &[Need::NativeWatcher, Need::Filesystem, Need::DiskImage],
            expect: Expect::Pass,
            run: cloud_rename_of_a_folder_under_a_disk,
        },
        Scenario {
            id: "S87",
            name: "both-sides-case-rename-keeps-this-device",
            proves: "a synced file and a synced folder whose names both sides respelled in two ways while Vapor does not run end under the spelling of this device on both sides, with no conflict copy, no deletion, and nothing in the trash",
            needs: &[
                Need::NativeWatcher,
                Need::Filesystem,
                Need::CaseInsensitiveFs,
            ],
            expect: Expect::Pass,
            run: both_sides_case_rename_keeps_this_device,
        },
        Scenario {
            id: "S161",
            name: "cloud-rename-meets-a-respelled-folder",
            proves: "a synced folder that this device gives a name in other capitals, with an edit in it and a copy of it next to it, while the cloud gives it another name, ends as the same cloud folder moved to the spelling of this device: the copy goes up as a new folder, the edit reaches the cloud, and nothing goes to a trash",
            needs: &[
                Need::NativeWatcher,
                Need::Filesystem,
                Need::Unix,
                Need::CaseInsensitiveFs,
            ],
            expect: Expect::Pass,
            run: cloud_rename_meets_a_respelled_folder,
        },
        Scenario {
            id: "S162",
            name: "cloud-rename-meets-a-folder-moved-here",
            proves: "a synced folder that this device moves into another folder while the cloud gives it another name ends as the same cloud folder moved to the place of this device: no file is sent again, no second folder is left in the cloud, and nothing goes to a trash",
            needs: &[Need::NativeWatcher, Need::Filesystem, Need::Unix],
            expect: Expect::Pass,
            run: cloud_rename_meets_a_folder_moved_here,
        },
        Scenario {
            id: "S296",
            name: "two-folders-that-each-need-the-other-one-first",
            proves: "while sync is paused, another device takes a synced folder out of the folder that it is in, and the user gives that one the name of the first folder: Vapor comes to rest, both sides hold the same files with the two folders at the places of this device, and no content is lost",
            needs: &[Need::NativeWatcher, Need::Filesystem, Need::Unix],
            expect: Expect::Pass,
            run: two_folders_that_each_need_the_other_one_first,
        },
        Scenario {
            id: "S48",
            name: "cloud-rename-is-a-move",
            proves: "renaming a synced file in the cloud renames the local file in place (same inode, no download) and leaves nothing in the trash",
            needs: &[Need::NativeWatcher, Need::Filesystem, Need::Unix],
            expect: Expect::Pass,
            run: cloud_rename_is_a_move,
        },
        Scenario {
            id: "S56",
            name: "local-case-rename",
            proves: "renaming a synced file on this device so that only the case of its name changes moves the cloud object to the new spelling (same inode), with no conflict copy, no deletion, and nothing in the trash",
            needs: &[
                Need::NativeWatcher,
                Need::Filesystem,
                Need::Unix,
                Need::CaseInsensitiveFs,
            ],
            expect: Expect::Pass,
            run: local_case_rename,
        },
        Scenario {
            id: "S279",
            name: "removed-folder-comes-back-in-other-capitals",
            proves: "a synced folder that is removed on this device, and that comes back at once with other capitals and one new file, ends in the cloud with the new capitals and that file only: the files that were removed leave the cloud with no scan of everything",
            needs: &[
                Need::NativeWatcher,
                Need::Filesystem,
                Need::Unix,
                Need::CaseInsensitiveFs,
            ],
            expect: Expect::Pass,
            run: removed_folder_comes_back_in_other_capitals,
        },
        Scenario {
            id: "S57",
            name: "cloud-case-rename",
            proves: "renaming a synced file in the cloud so that only the case of its name changes renames the local file to the new spelling (same inode), with no conflict copy, no deletion, and nothing in the trash",
            needs: &[
                Need::NativeWatcher,
                Need::Filesystem,
                Need::Unix,
                Need::CaseInsensitiveFs,
            ],
            expect: Expect::Pass,
            run: cloud_case_rename,
        },
        Scenario {
            id: "S278",
            name: "folder-renamed-to-a-name-that-only-the-disk-joins",
            proves: "a synced folder that gets the name `Straße` in the place of `Strasse`, which the disk takes for one name, is one rename of the folder and no copy: renamed on this device, the cloud folder is the same one under the new name (same inode), and back to `Strasse` in the cloud, the folder on this device is the same one too; the files are as they were on both sides, with no conflict copy, no question, and nothing in a trash",
            needs: &[
                Need::NativeWatcher,
                Need::Filesystem,
                Need::Unix,
                Need::CaseInsensitiveFs,
            ],
            expect: Expect::Pass,
            run: folder_renamed_to_a_name_that_only_the_disk_joins,
        },
        Scenario {
            id: "S145",
            name: "folder-case-rename-during-an-upload",
            proves: "a synced folder that gets a name in other capitals on this device while a large file in it uploads ends with one copy of every file under the new name on both sides: the cloud folder is the same one moved, with no conflict copy, no warning, no deletion, and nothing in a trash",
            needs: &[
                Need::NativeWatcher,
                Need::Filesystem,
                Need::Unix,
                Need::CaseInsensitiveFs,
            ],
            expect: Expect::Pass,
            run: folder_case_rename_during_an_upload,
        },
        Scenario {
            id: "S58",
            name: "remove-and-put-back",
            proves: "a synced file moved out of the folder and moved back a few seconds later stays in the cloud",
            needs: &[Need::NativeWatcher, Need::Filesystem],
            expect: Expect::Pass,
            run: remove_and_put_back,
        },
        Scenario {
            id: "S26",
            name: "tree-removal-and-type-flip",
            proves: "rm -rf of a tree removes it from the cloud; recreating the name as a file converges to a file on both sides",
            needs: &[Need::NativeWatcher, Need::Filesystem],
            expect: Expect::Pass,
            run: tree_removal_and_type_flip,
        },
        Scenario {
            id: "S176",
            name: "storm-tree-removal-removes-the-folder",
            proves: "a synced folder of 400 files in 20 folders that is removed at once on this device, so that the burst is compacted into a scan of the folder, leaves the cloud with the folder too, and a later scan of everything does not bring it back",
            needs: &[Need::NativeWatcher, Need::Filesystem],
            expect: Expect::Pass,
            run: storm_tree_removal_removes_the_folder,
        },
        Scenario {
            id: "S179",
            name: "file-over-synced-folder-asks-about-what-the-index-never-saw",
            proves: "a synced folder that this device replaces with a file, while another device puts a new file in the cloud folder, opens one type-mismatch question that names the new file: the new file stays in the cloud, the file here stays, nothing fails and nothing waits, and keep-both brings the cloud folder down and sends the file under a conflict name",
            needs: &[Need::NativeWatcher, Need::Filesystem],
            expect: Expect::Pass,
            run: file_over_synced_folder_asks_about_what_the_index_never_saw,
        },
        Scenario {
            id: "S186",
            name: "cloud-removal-under-a-file-here-ends",
            proves: "while a synced folder that this device replaced with a file waits for the answer about it, another device removes a file from the cloud folder: the removal finds nothing under the file here and ends, nothing fails and nothing loops, and keep this device's removes the cloud folder and sends the file",
            needs: &[Need::NativeWatcher, Need::Filesystem],
            expect: Expect::Pass,
            run: cloud_removal_under_a_file_here_ends,
        },
        Scenario {
            id: "S187",
            name: "folder-over-a-file-the-cloud-changed-asks",
            proves: "a synced file that this device replaces with a folder, while another device changes the file in the cloud, opens one type-mismatch question that says the cloud file changed since the last sync: nothing goes up under the folder and nothing loops while it is open, and keep this device's removes the cloud file and sends the folder",
            needs: &[Need::NativeWatcher, Need::Filesystem],
            expect: Expect::Pass,
            run: folder_over_a_file_the_cloud_changed_asks,
        },
        Scenario {
            id: "S188",
            name: "type-mismatch-question-ends-when-a-side-goes",
            proves: "a type-mismatch question about a file here over a synced cloud folder closes by itself seconds after the user removes the file, with no reconcile asked for, and the file that the cloud folder holds and this device never synced comes down",
            needs: &[Need::NativeWatcher, Need::Filesystem],
            expect: Expect::Pass,
            run: type_mismatch_question_ends_when_a_side_goes,
        },
        Scenario {
            id: "S190",
            name: "keep-this-devices-file-asks-again-after-a-cloud-change",
            proves: "a type-mismatch question about a file here over a synced cloud folder, answered keep this device's after another device put one more file in the cloud folder: nothing moves, the answer is applied, and a new question names that file; keep this device's on the new question removes the cloud folder and sends the file",
            needs: &[Need::NativeWatcher, Need::Filesystem],
            expect: Expect::Pass,
            run: keep_this_devices_file_asks_again_after_a_cloud_change,
        },
        Scenario {
            id: "S197",
            name: "file-over-synced-folder-with-a-new-cloud-file-two-levels-down",
            proves: "a synced folder that this device replaces with a file, while another device puts a new file two levels down in the cloud folder, opens one type-mismatch question about the folder: no intent fails, nothing waits, and prefer-cloud brings the cloud folder down with the new file",
            needs: &[Need::NativeWatcher, Need::Filesystem],
            expect: Expect::Pass,
            run: file_over_synced_folder_with_a_new_cloud_file_two_levels_down,
        },
        Scenario {
            id: "S198",
            name: "save-that-waits-while-its-folder-becomes-a-file",
            proves: "a file that is saved, and whose folder is then replaced with a file before the save goes to the cloud, holds nothing back: the queue drains, and the new file takes the place of the folder in the cloud",
            needs: &[Need::NativeWatcher, Need::Filesystem],
            expect: Expect::Pass,
            run: save_that_waits_while_its_folder_becomes_a_file,
        },
        Scenario {
            id: "S36",
            name: "directory-trees",
            proves: "nested directories flow up when created locally and down when created in the cloud; an emptied directory's files are removed",
            needs: &[Need::NativeWatcher, Need::Filesystem],
            expect: Expect::Pass,
            run: directory_trees,
        },
        Scenario {
            id: "S140",
            name: "file-back-in-a-folder-that-left-both-sides",
            proves: "a folder that left this device and the cloud leaves no index row under it: a file that comes back in it with the content it had is sent to the cloud, and does not go to the trash as a file that the cloud deleted",
            needs: &[Need::NativeWatcher, Need::Filesystem],
            expect: Expect::Pass,
            run: file_back_in_a_folder_that_left_both_sides,
        },
        Scenario {
            id: "S231",
            name: "respelling-into-a-hidden-spelling-is-a-removal",
            proves: "a synced folder that gets a spelling on this device that a .vaporignore rule with a wildcard hides, and that did not hide the one it had, is a removal and not a move, for the rule `[!A-Z]rchive/` and other capitals and for the rule `Cafe*/` and a name with an accent: each file that the index vouches for leaves the cloud folder for the trash of that folder, a folder in it leaves the cloud with its file, a file that changed in the cloud and one that this device never had stay in the cloud and do not come down, the folder stays on this device with its files, and nothing under the hidden spelling reaches the cloud",
            needs: &[
                Need::NativeWatcher,
                Need::Filesystem,
                Need::Unix,
                Need::CaseInsensitiveFs,
            ],
            expect: Expect::Pass,
            run: respelling_into_a_hidden_spelling_is_a_removal,
        },
        Scenario {
            id: "S232",
            name: "both-sides-rename-to-a-hidden-name",
            proves: "a synced folder that the cloud renames while this device gives it a name that a .vaporignore rule hides is no move in the cloud: the cloud keeps its name and its files, which come down as a new folder, the folder of this device stays as it is, nothing under the hidden name reaches the cloud, and nothing goes to a trash",
            needs: &[Need::NativeWatcher, Need::Filesystem],
            expect: Expect::Pass,
            run: both_sides_rename_to_a_hidden_name,
        },
        Scenario {
            id: "S277",
            name: "folder-removal-with-many-hidden-cloud-files",
            proves: "a folder that is removed on this device, and that holds more than 10,000 entries in the cloud that a rule hides here, loses its synced file in the cloud and keeps what is hidden, and the daemon comes to rest: with the hidden entries in the folders of a node_modules, and with hidden files in front of the synced one",
            needs: &[Need::NativeWatcher, Need::Filesystem],
            expect: Expect::Pass,
            run: folder_removal_with_many_hidden_cloud_files,
        },
    ]
}

fn file_back_in_a_folder_that_left_both_sides(ctx: &mut Ctx) -> Result<(), Failure> {
    let home = ctx.primary.clone();
    start_primary(ctx)?;
    let files = ["album/a.txt", "album/b.txt", "album/trip/c.txt"];
    let mark = ctx.mark();
    for file in files {
        write_file(&home.local.join(file), format!("{file}\n"))?;
    }
    ctx.converge_from(&mark, files.len() as i64, CONVERGE_TIMEOUT)?;
    for file in files {
        ctx.wait_exists(&home.cloud.join(file), CONVERGE_TIMEOUT)?;
    }
    ctx.settle(CONVERGE_TIMEOUT)?;

    // The folder leaves each side in one step, so each side reports
    // the folder and no file of it. The cloud folder is gone when the
    // deletion of the folder of this device asks for it.
    let aside = ctx.sandbox.root.join("aside");
    fs::create_dir_all(&aside)?;
    let mark = ctx.mark();
    fs::rename(home.cloud.join("album"), aside.join("album-of-the-cloud"))?;
    fs::rename(home.local.join("album"), aside.join("album-of-this-device"))?;
    ctx.converge_from(&mark, 1, CONVERGE_TIMEOUT)?;
    ctx.settle(CONVERGE_TIMEOUT)?;
    let database = ctx.db();
    ctx.wait_until(
        CONVERGE_TIMEOUT,
        "the sync index to hold no row of the folder that left both sides",
        || database.sync_index_count() == Some(0),
    )?;

    // The file comes back with the content that the index knew.
    let back = home.local.join("album/a.txt");
    let mark = ctx.mark();
    write_file(&back, "album/a.txt\n")?;
    ctx.converge_from(&mark, 1, CONVERGE_TIMEOUT)?;
    ctx.settle(CONVERGE_TIMEOUT)?;
    ensure!(
        back.is_file(),
        "the file that came back went away from this device as a file that the cloud deleted"
    );
    ensure!(
        read_string(&home.cloud.join("album/a.txt"))? == "album/a.txt\n",
        "the file that came back is not in the cloud"
    );
    let trash = ctx.cli().json(&["trash", "list", "--json"])?;
    ensure!(
        trash["entries"].as_array().is_some_and(Vec::is_empty),
        "a file went to the trash of this device: {trash}"
    );
    Ok(())
}

fn rename_and_move(ctx: &mut Ctx) -> Result<(), Failure> {
    let home = ctx.primary.clone();
    start_primary(ctx)?;
    let mark = ctx.mark();
    write_file(&home.local.join("notes.txt"), "rename me\n")?;
    write_file(&home.local.join("folder/a.txt"), "child a\n")?;
    write_file(&home.local.join("folder/sub/b.txt"), "child b\n")?;
    write_file(&home.local.join("src/moving.txt"), "move me\n")?;
    ctx.converge_from(&mark, 4, CONVERGE_TIMEOUT)?;
    ctx.wait_exists(&home.cloud.join("folder/sub/b.txt"), CONVERGE_TIMEOUT)?;
    ctx.wait_exists(&home.cloud.join("src/moving.txt"), CONVERGE_TIMEOUT)?;
    ctx.settle(CONVERGE_TIMEOUT)?;

    // Rename a file.
    fs::rename(home.local.join("notes.txt"), home.local.join("renamed.txt"))?;
    ctx.wait_exists(&home.cloud.join("renamed.txt"), CONVERGE_TIMEOUT)?;
    ctx.wait_absent(&home.cloud.join("notes.txt"), CONVERGE_TIMEOUT)?;
    ensure!(
        read_string(&home.cloud.join("renamed.txt"))? == "rename me\n",
        "renamed file carries the wrong content in the cloud"
    );

    // Rename a directory with children.
    fs::rename(home.local.join("folder"), home.local.join("moved-folder"))?;
    ctx.wait_exists(&home.cloud.join("moved-folder/sub/b.txt"), CONVERGE_TIMEOUT)?;
    ctx.wait_absent(&home.cloud.join("folder/a.txt"), CONVERGE_TIMEOUT)?;
    ctx.wait_absent(&home.cloud.join("folder/sub/b.txt"), CONVERGE_TIMEOUT)?;

    // Move a file across subtrees.
    fs::create_dir_all(home.local.join("dst"))?;
    fs::rename(
        home.local.join("src/moving.txt"),
        home.local.join("dst/moving.txt"),
    )?;
    ctx.wait_exists(&home.cloud.join("dst/moving.txt"), CONVERGE_TIMEOUT)?;
    ctx.wait_absent(&home.cloud.join("src/moving.txt"), CONVERGE_TIMEOUT)?;
    ctx.settle(CONVERGE_TIMEOUT)?;
    Ok(())
}

fn tree_removal_and_type_flip(ctx: &mut Ctx) -> Result<(), Failure> {
    let home = ctx.primary.clone();
    start_primary(ctx)?;
    let mark = ctx.mark();
    write_file(&home.local.join("tree/one.txt"), "one\n")?;
    write_file(&home.local.join("tree/deeper/two.txt"), "two\n")?;
    write_file(&home.local.join("tree/deeper/deepest/three.txt"), "three\n")?;
    ctx.converge_from(&mark, 3, CONVERGE_TIMEOUT)?;
    ctx.wait_exists(
        &home.cloud.join("tree/deeper/deepest/three.txt"),
        CONVERGE_TIMEOUT,
    )?;
    ctx.settle(CONVERGE_TIMEOUT)?;

    fs::remove_dir_all(home.local.join("tree"))?;
    ctx.wait_absent(
        &home.cloud.join("tree/deeper/deepest/three.txt"),
        CONVERGE_TIMEOUT,
    )?;
    ctx.wait_absent(&home.cloud.join("tree/one.txt"), CONVERGE_TIMEOUT)?;
    ctx.settle(CONVERGE_TIMEOUT)?;

    // The same name comes back as a file.
    write_file(&home.local.join("tree"), "now a file\n")?;
    ctx.wait_until(
        CONVERGE_TIMEOUT,
        "the cloud 'tree' entry to become a file",
        || home.cloud.join("tree").is_file(),
    )?;
    ensure!(
        read_string(&home.cloud.join("tree"))? == "now a file\n",
        "the cloud file 'tree' carries the wrong content"
    );
    ctx.settle(Duration::from_secs(40))?;
    Ok(())
}

fn storm_tree_removal_removes_the_folder(ctx: &mut Ctx) -> Result<(), Failure> {
    let home = ctx.primary.clone();
    // The tree is in place before the start, so the scan at start
    // syncs it and no burst of new files comes first.
    for folder in 0..20 {
        for file in 0..20 {
            write_file(
                &home.local.join(format!("Top/f{folder:02}/n{file:02}.txt")),
                format!("{folder} {file}\n"),
            )?;
        }
    }
    write_file(&home.local.join("next-to.txt"), "stays\n")?;
    start_primary(ctx)?;
    ctx.wait_exists(&home.cloud.join("Top/f19/n19.txt"), CONVERGE_TIMEOUT)?;
    ctx.settle(CONVERGE_TIMEOUT)?;

    fs::remove_dir_all(home.local.join("Top"))?;
    ctx.wait_absent(&home.cloud.join("Top/f19/n19.txt"), CONVERGE_TIMEOUT)?;
    ctx.wait_absent(&home.cloud.join("Top/f00/n00.txt"), CONVERGE_TIMEOUT)?;
    ctx.settle(CONVERGE_TIMEOUT)?;
    ensure!(
        crate::logs::contains(
            &home.daemon_log(),
            "Compacted pending paths into a subtree reconcile intent"
        ),
        "the removal did not go through a storm; the scenario proves nothing on this host"
    );
    let kept_in_the_cloud = home.cloud.join("Top").exists();

    // A scan of everything does not bring the folder back.
    ctx.cli().reconcile()?;
    ctx.settle(CONVERGE_TIMEOUT)?;
    let back_here = home.local.join("Top").exists();
    let kept_after_the_scan = home.cloud.join("Top").exists();
    ensure!(
        !kept_in_the_cloud && !back_here && !kept_after_the_scan,
        "after the removal the cloud keeps 'Top': {kept_in_the_cloud}; after a scan of everything 'Top' is back on this device: {back_here}, and in the cloud: {kept_after_the_scan}"
    );
    Ok(())
}

fn file_over_synced_folder_asks_about_what_the_index_never_saw(
    ctx: &mut Ctx,
) -> Result<(), Failure> {
    let home = ctx.primary.clone();
    let id = ask_about_a_file_over_a_synced_folder(ctx)?;
    let cli = ctx.cli();
    cli.ok(&["decisions", "resolve", &id, "--choose", "keep-both"])?;
    ctx.wait_exists(&home.local.join("Top/new.txt"), CONVERGE_TIMEOUT)?;
    ctx.settle(CONVERGE_TIMEOUT)?;
    ensure!(
        read_string(&home.local.join("Top/new.txt"))? == "added elsewhere\n",
        "the cloud folder came down under the original name"
    );
    ensure!(
        conflict_copy_exists(&home.local, "Top") && conflict_copy_exists(&home.cloud, "Top"),
        "the file of this device lives on as a conflict copy on both sides"
    );
    ctx.allow_warning("type mismatch");
    Ok(())
}

/// `Top`, a synced folder, that this device replaces with a file while
/// another device puts `Top/new.txt` in the cloud folder. Returns the id
/// of the one question, once nothing waits on it.
fn ask_about_a_file_over_a_synced_folder(ctx: &mut Ctx) -> Result<String, Failure> {
    let home = ctx.primary.clone();
    start_primary(ctx)?;
    let mark = ctx.mark();
    write_file(&home.local.join("Top/a.txt"), "synced a\n")?;
    write_file(&home.local.join("Top/sub/b.txt"), "synced b\n")?;
    write_file(&home.local.join("next.txt"), "next to it\n")?;
    ctx.converge_from(&mark, 3, CONVERGE_TIMEOUT)?;
    ctx.wait_exists(&home.cloud.join("Top/sub/b.txt"), CONVERGE_TIMEOUT)?;
    settle_past_the_longest_debounce(ctx)?;

    // Vapor is paused, so both changes are in its hands before it syncs
    // either: another device puts a file in the cloud folder, and this
    // device replaces the folder with a file.
    ctx.cli().pause()?;
    let new_in_the_cloud = home.cloud.join("Top/new.txt");
    write_file(&new_in_the_cloud, "added elsewhere\n")?;
    fs::remove_dir_all(home.local.join("Top"))?;
    write_file(&home.local.join("Top"), "a file now\n")?;
    let (local, cloud) = (home.local.clone(), home.cloud.clone());
    wait::hold_for(
        Duration::from_secs(5),
        "a paused Vapor leaves both sides as they are",
        || local.join("Top").is_file() && cloud.join("Top/new.txt").is_file(),
    )?;
    ctx.cli().resume()?;

    let cli = ctx.cli();
    let named = home.local.join("Top/new.txt").display().to_string();
    let mut found = None;
    ctx.wait_until(
        Duration::from_secs(90),
        "a type-mismatch question that names the new cloud file",
        || {
            let Ok(report) = cli.json(&["decisions", "list", "--json"]) else {
                return false;
            };
            found = report["decisions"]
                .as_array()
                .into_iter()
                .flatten()
                .find(|decision| {
                    decision["kind"] == "type-mismatch"
                        && decision["choice"].is_null()
                        && decision["question"]
                            .as_str()
                            .is_some_and(|question| question.contains(&named))
                })
                .cloned();
            found.is_some()
        },
    )?;
    // The queue drains: nothing waits on the question.
    ctx.settle(CONVERGE_TIMEOUT)?;

    let decisions = cli.json(&["decisions", "list", "--json"])?;
    ensure!(
        decisions["decisions"]
            .as_array()
            .is_some_and(|open| open.len() == 1),
        "one question, asked one time: {decisions}"
    );
    ensure!(
        read_string(&home.local.join("Top"))? == "a file now\n"
            && read_string(&new_in_the_cloud)? == "added elsewhere\n",
        "both sides keep what the user and the other device made"
    );
    let trash = cli.json(&["trash", "list", "--json"])?;
    ensure!(
        trash["entries"].as_array().is_some_and(Vec::is_empty),
        "nothing of this device goes to the trash: {trash}"
    );

    found
        .and_then(|decision| decision["id"].as_i64())
        .map(|id| id.to_string())
        .ok_or_else(|| Failure::new("the question has no id"))
}

/// The open `type-mismatch` questions.
fn open_type_mismatch_questions(cli: &crate::cli::Cli) -> Result<usize, Failure> {
    let report = cli.json(&["decisions", "list", "--json"])?;
    Ok(report["decisions"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|decision| decision["kind"] == "type-mismatch" && decision["choice"].is_null())
        .count())
}

fn cloud_removal_under_a_file_here_ends(ctx: &mut Ctx) -> Result<(), Failure> {
    let home = ctx.primary.clone();
    let id = ask_about_a_file_over_a_synced_folder(ctx)?;
    // Another device removes the new file. Here the name of its folder
    // is a file: nothing is at the path, and the removal ends.
    let mark = ctx.mark();
    fs::remove_file(home.cloud.join("Top/new.txt"))?;
    ctx.converge_from(&mark, 1, CONVERGE_TIMEOUT)?;
    ctx.settle(CONVERGE_TIMEOUT)?;
    let cli = ctx.cli();
    ensure!(
        read_string(&home.local.join("Top"))? == "a file now\n"
            && home.cloud.join("Top/a.txt").is_file(),
        "both sides keep the file and the folder"
    );
    ensure!(
        open_type_mismatch_questions(&cli)? == 1,
        "the question stays while the cloud folder is there"
    );

    // Keep this device's: the cloud folder goes, and the file goes up.
    cli.ok(&["decisions", "resolve", &id, "--choose", "prefer-local"])?;
    let cloud_top = home.cloud.join("Top");
    ctx.wait_until(
        CONVERGE_TIMEOUT,
        "the file of this device in the cloud",
        || cloud_top.is_file(),
    )?;
    ctx.settle(CONVERGE_TIMEOUT)?;
    ensure!(
        read_string(&cloud_top)? == "a file now\n",
        "the cloud holds the file of this device"
    );
    ctx.allow_warning("type mismatch");
    Ok(())
}

fn folder_over_a_file_the_cloud_changed_asks(ctx: &mut Ctx) -> Result<(), Failure> {
    let home = ctx.primary.clone();
    start_primary(ctx)?;
    let mark = ctx.mark();
    write_file(&home.local.join("next.txt"), "synced\n")?;
    ctx.converge_from(&mark, 1, CONVERGE_TIMEOUT)?;
    ctx.wait_exists(&home.cloud.join("next.txt"), CONVERGE_TIMEOUT)?;
    settle_past_the_longest_debounce(ctx)?;

    // Vapor is paused, so both changes are in its hands before it syncs
    // either: another device changes the file, and this device replaces
    // it with a folder.
    ctx.cli().pause()?;
    let cloud_file = home.cloud.join("next.txt");
    write_file(&cloud_file, "changed in the cloud\n")?;
    fs::remove_file(home.local.join("next.txt"))?;
    write_file(&home.local.join("next.txt/inner.txt"), "inner\n")?;
    let local = home.local.clone();
    wait::hold_for(
        Duration::from_secs(5),
        "a paused Vapor leaves both sides as they are",
        || local.join("next.txt/inner.txt").is_file() && cloud_file.is_file(),
    )?;
    ctx.cli().resume()?;

    let cli = ctx.cli();
    let mut found = None;
    ctx.wait_until(
        Duration::from_secs(90),
        "a type-mismatch question that says the cloud file changed",
        || {
            let Ok(report) = cli.json(&["decisions", "list", "--json"]) else {
                return false;
            };
            found = report["decisions"]
                .as_array()
                .into_iter()
                .flatten()
                .find(|decision| {
                    decision["kind"] == "type-mismatch"
                        && decision["choice"].is_null()
                        && decision["question"].as_str().is_some_and(|question| {
                            question.contains("changed in the cloud since the last sync")
                        })
                })
                .cloned();
            found.is_some()
        },
    )?;
    // The queue drains: nothing goes up under the folder, and nothing
    // tries again.
    ctx.settle(CONVERGE_TIMEOUT)?;
    ensure!(
        open_type_mismatch_questions(&cli)? == 1,
        "one question, asked one time"
    );
    ensure!(
        read_string(&cloud_file)? == "changed in the cloud\n"
            && read_string(&home.local.join("next.txt/inner.txt"))? == "inner\n",
        "both sides keep what the user and the other device made"
    );

    // Keep this device's: the cloud file goes, and the folder goes up.
    let id = found
        .and_then(|decision| decision["id"].as_i64())
        .ok_or_else(|| Failure::new("the question has no id"))?
        .to_string();
    cli.ok(&["decisions", "resolve", &id, "--choose", "prefer-local"])?;
    ctx.wait_exists(&home.cloud.join("next.txt/inner.txt"), CONVERGE_TIMEOUT)?;
    ctx.settle(CONVERGE_TIMEOUT)?;
    ensure!(
        read_string(&home.cloud.join("next.txt/inner.txt"))? == "inner\n",
        "the folder of this device is in the cloud"
    );
    let trash = cli.json(&["trash", "list", "--json"])?;
    let entries = trash["entries"]
        .as_array()
        .ok_or_else(|| Failure::new(format!("vapor trash list --json has no entries: {trash}")))?;
    ensure!(
        entries.len() == 1
            && entries[0]["location"] == "cloud"
            && entries[0]["originalPath"]
                .as_str()
                .is_some_and(|path| std::path::Path::new(path).ends_with("next.txt")),
        "the cloud file is in the trash of the cloud, and nothing of this device goes to a trash: {trash}"
    );
    ctx.allow_warning("type mismatch");
    Ok(())
}

fn keep_this_devices_file_asks_again_after_a_cloud_change(ctx: &mut Ctx) -> Result<(), Failure> {
    let home = ctx.primary.clone();
    let id = ask_about_a_file_over_a_synced_folder(ctx)?;
    // Another device puts one more file in the cloud folder. The
    // question does not show it, and stays as it is.
    let mark = ctx.mark();
    write_file(
        &home.cloud.join("Top/later.txt"),
        "added after the question\n",
    )?;
    ctx.converge_from(&mark, 1, CONVERGE_TIMEOUT)?;
    ctx.settle(CONVERGE_TIMEOUT)?;
    let cli = ctx.cli();
    ensure!(
        open_type_mismatch_questions(&cli)? == 1,
        "one question while the user reads it"
    );

    // Keep this device's: the cloud folder holds a file that the user
    // did not see, so nothing moves and a new question names it.
    cli.ok(&["decisions", "resolve", &id, "--choose", "prefer-local"])?;
    let named = home.local.join("Top/later.txt").display().to_string();
    let mut again = None;
    ctx.wait_until(
        CONVERGE_TIMEOUT,
        "a new type-mismatch question that names the later file",
        || {
            let Ok(report) = cli.json(&["decisions", "list", "--json"]) else {
                return false;
            };
            again = report["decisions"]
                .as_array()
                .into_iter()
                .flatten()
                .find(|decision| {
                    decision["kind"] == "type-mismatch"
                        && decision["choice"].is_null()
                        && decision["id"].as_i64().map(|new| new.to_string()) != Some(id.clone())
                        && decision["question"]
                            .as_str()
                            .is_some_and(|question| question.contains(&named))
                })
                .cloned();
            again.is_some()
        },
    )?;
    ctx.settle(CONVERGE_TIMEOUT)?;
    ensure!(
        open_type_mismatch_questions(&cli)? == 1,
        "the answered question is closed, and one new question is open"
    );
    ensure!(
        read_string(&home.local.join("Top"))? == "a file now\n"
            && ["Top/a.txt", "Top/sub/b.txt", "Top/new.txt", "Top/later.txt"]
                .iter()
                .all(|path| home.cloud.join(path).is_file()),
        "nothing moved on either side"
    );

    // Keep this device's on the new question: the cloud folder goes, and
    // the file goes up.
    let again = again
        .and_then(|decision| decision["id"].as_i64())
        .map(|id| id.to_string())
        .ok_or_else(|| Failure::new("the new question has no id"))?;
    cli.ok(&["decisions", "resolve", &again, "--choose", "prefer-local"])?;
    let cloud_top = home.cloud.join("Top");
    ctx.wait_until(
        CONVERGE_TIMEOUT,
        "the file of this device in the cloud",
        || cloud_top.is_file(),
    )?;
    ctx.settle(CONVERGE_TIMEOUT)?;
    ensure!(
        read_string(&cloud_top)? == "a file now\n",
        "the cloud holds the file of this device"
    );
    ctx.allow_warning("type mismatch");
    ctx.allow_warning("not what the question showed");
    Ok(())
}

fn type_mismatch_question_ends_when_a_side_goes(ctx: &mut Ctx) -> Result<(), Failure> {
    let home = ctx.primary.clone();
    ask_about_a_file_over_a_synced_folder(ctx)?;
    // The user removes the file. No `vapor reconcile` follows.
    fs::remove_file(home.local.join("Top"))?;
    let cli = ctx.cli();
    ctx.wait_until(
        Duration::from_secs(30),
        "the question to close with no answer",
        || open_type_mismatch_questions(&cli).is_ok_and(|open| open == 0),
    )?;
    ctx.wait_exists(&home.local.join("Top/new.txt"), CONVERGE_TIMEOUT)?;
    ctx.settle(CONVERGE_TIMEOUT)?;
    ensure!(
        read_string(&home.local.join("Top/new.txt"))? == "added elsewhere\n",
        "the file that this device never synced came down"
    );
    ctx.allow_warning("type mismatch");
    Ok(())
}

fn file_over_synced_folder_with_a_new_cloud_file_two_levels_down(
    ctx: &mut Ctx,
) -> Result<(), Failure> {
    let home = ctx.primary.clone();
    start_primary(ctx)?;
    let mark = ctx.mark();
    write_file(&home.local.join("Top/a.txt"), "synced a\n")?;
    write_file(&home.local.join("Top/sub/b.txt"), "synced b\n")?;
    write_file(&home.local.join("next.txt"), "next to it\n")?;
    ctx.converge_from(&mark, 3, CONVERGE_TIMEOUT)?;
    ctx.wait_exists(&home.cloud.join("Top/sub/b.txt"), CONVERGE_TIMEOUT)?;
    settle_past_the_longest_debounce(ctx)?;

    // Vapor is paused, so both changes are in its hands before it syncs
    // either: another device puts a file in a folder of the cloud
    // folder, and this device replaces the folder with a file. The new
    // file is then two levels under a file here.
    ctx.cli().pause()?;
    let new_in_the_cloud = home.cloud.join("Top/sub/new.txt");
    write_file(&new_in_the_cloud, "added elsewhere\n")?;
    fs::remove_dir_all(home.local.join("Top"))?;
    write_file(&home.local.join("Top"), "a file now\n")?;
    let (local, cloud) = (home.local.clone(), home.cloud.clone());
    wait::hold_for(
        Duration::from_secs(5),
        "a paused Vapor leaves both sides as they are",
        || local.join("Top").is_file() && cloud.join("Top/sub/new.txt").is_file(),
    )?;
    ctx.cli().resume()?;

    let cli = ctx.cli();
    let top = home.local.join("Top");
    let mut found = None;
    ctx.wait_until(
        Duration::from_secs(90),
        "a type-mismatch question about the folder",
        || {
            let Ok(report) = cli.json(&["decisions", "list", "--json"]) else {
                return false;
            };
            found = report["decisions"]
                .as_array()
                .into_iter()
                .flatten()
                .find(|decision| {
                    decision["kind"] == "type-mismatch"
                        && decision["choice"].is_null()
                        && decision["path"].as_str() == top.to_str()
                })
                .cloned();
            found.is_some()
        },
    )?;
    // The queue drains: nothing waits on the question.
    ctx.settle(CONVERGE_TIMEOUT)?;

    let decisions = cli.json(&["decisions", "list", "--json"])?;
    ensure!(
        decisions["decisions"]
            .as_array()
            .is_some_and(|open| open.len() == 1),
        "one question, asked one time: {decisions}"
    );
    ensure!(
        ctx.db().failed_intents().unwrap_or(0) == 0,
        "the download under the file failed instead of waiting on the question"
    );
    ensure!(
        read_string(&top)? == "a file now\n"
            && read_string(&new_in_the_cloud)? == "added elsewhere\n",
        "both sides keep what the user and the other device made"
    );

    let id = found
        .and_then(|decision| decision["id"].as_i64())
        .ok_or_else(|| Failure::new("the question has no id"))?
        .to_string();
    cli.ok(&["decisions", "resolve", &id, "--choose", "prefer-cloud"])?;
    ctx.wait_exists(&home.local.join("Top/sub/new.txt"), CONVERGE_TIMEOUT)?;
    ctx.settle(CONVERGE_TIMEOUT)?;
    ensure!(
        read_string(&home.local.join("Top/sub/new.txt"))? == "added elsewhere\n"
            && read_string(&home.local.join("Top/sub/b.txt"))? == "synced b\n",
        "the cloud folder came down with the new file"
    );
    ensure!(
        ctx.db().failed_intents().unwrap_or(0) == 0,
        "an intent failed after the answer"
    );
    ctx.allow_warning("type mismatch");
    Ok(())
}

fn save_that_waits_while_its_folder_becomes_a_file(ctx: &mut Ctx) -> Result<(), Failure> {
    let home = ctx.primary.clone();
    start_primary(ctx)?;
    let mark = ctx.mark();
    write_file(&home.local.join("Top/a.txt"), "synced a\n")?;
    write_file(&home.local.join("Top/sub/b.txt"), "synced b\n")?;
    write_file(&home.local.join("next.txt"), "next to it\n")?;
    ctx.converge_from(&mark, 3, CONVERGE_TIMEOUT)?;
    ctx.wait_exists(&home.cloud.join("Top/sub/b.txt"), CONVERGE_TIMEOUT)?;
    settle_past_the_longest_debounce(ctx)?;

    // Vapor is paused, so the uploads of both saves wait in the queue,
    // one and two levels under the folder that becomes a file.
    let uploads_queued = "SELECT COUNT(*) FROM queue_intents WHERE kind = 'upload';";
    ctx.cli().pause()?;
    write_file(&home.local.join("Top/a.txt"), "saved again\n")?;
    write_file(&home.local.join("Top/sub/b.txt"), "saved again too\n")?;
    ctx.wait_until(CONVERGE_TIMEOUT, "the uploads of both saves wait", || {
        ctx.db().scalar_i64(uploads_queued) == Some(2)
    })?;
    fs::remove_dir_all(home.local.join("Top"))?;
    write_file(&home.local.join("Top"), "a file now\n")?;
    ctx.cli().resume()?;

    let cloud = home.cloud.join("Top");
    ctx.wait_until(
        CONVERGE_TIMEOUT,
        "the file takes the place of the folder in the cloud",
        || read_string(&cloud).is_ok_and(|body| body == "a file now\n"),
    )?;
    ctx.settle(CONVERGE_TIMEOUT)?;
    Ok(())
}

fn directory_trees(ctx: &mut Ctx) -> Result<(), Failure> {
    let home = ctx.primary.clone();
    start_primary(ctx)?;
    // Local nested creation flows up.
    let mark = ctx.mark();
    write_file(&home.local.join("a/b/c/leaf.txt"), "leaf\n")?;
    write_file(&home.local.join("a/sibling.txt"), "sibling\n")?;
    ctx.converge_from(&mark, 2, CONVERGE_TIMEOUT)?;
    ctx.wait_exists(&home.cloud.join("a/b/c/leaf.txt"), CONVERGE_TIMEOUT)?;
    ctx.wait_exists(&home.cloud.join("a/sibling.txt"), CONVERGE_TIMEOUT)?;

    // Cloud nested creation flows down through reconcile.
    write_file(&home.cloud.join("x/y/z/remote-leaf.txt"), "remote leaf\n")?;
    ctx.cli().reconcile()?;
    ctx.wait_exists(&home.local.join("x/y/z/remote-leaf.txt"), CONVERGE_TIMEOUT)?;
    ctx.settle(CONVERGE_TIMEOUT)?;

    // Emptying a directory removes its files on the other side.
    fs::remove_file(home.local.join("a/b/c/leaf.txt"))?;
    ctx.wait_absent(&home.cloud.join("a/b/c/leaf.txt"), CONVERGE_TIMEOUT)?;
    ctx.settle(CONVERGE_TIMEOUT)?;
    ensure!(
        home.cloud.join("a/sibling.txt").is_file(),
        "removing one file took its sibling with it"
    );
    Ok(())
}

#[cfg(unix)]
pub(crate) fn inode_of(path: &std::path::Path) -> Result<u64, Failure> {
    use std::os::unix::fs::MetadataExt;
    Ok(fs::metadata(path)?.ino())
}

#[cfg(not(unix))]
pub(crate) fn inode_of(_path: &std::path::Path) -> Result<u64, Failure> {
    Ok(0)
}

/// The names in `directory` as the filesystem stores them, without
/// Vapor's own files.
pub(crate) fn stored_names(directory: &std::path::Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(directory)
        .map(|entries| {
            entries
                .flatten()
                .map(|entry| entry.file_name().to_string_lossy().into_owned())
                .filter(|name| !name.starts_with(".vapor"))
                .collect()
        })
        .unwrap_or_default();
    names.sort();
    names
}

/// What a change in the spelling of a name must never leave behind.
fn ensure_nothing_but_a_rename(ctx: &Ctx) -> Result<(), Failure> {
    let trash = ctx.cli().json(&["trash", "list", "--json"])?;
    ensure!(
        trash["entries"].as_array().is_some_and(Vec::is_empty),
        "a rename must not put anything in the trash: {trash}"
    );
    let decisions = ctx.cli().json(&["decisions", "list", "--json"])?;
    ensure!(
        decisions["decisions"].as_array().is_some_and(Vec::is_empty),
        "a rename must not ask a question: {decisions}"
    );
    Ok(())
}

fn folder_renamed_to_a_name_that_only_the_disk_joins(ctx: &mut Ctx) -> Result<(), Failure> {
    let home = ctx.primary.clone();
    start_primary(ctx)?;
    let mark = ctx.mark();
    let files = [
        ("a.txt", "the first page\n"),
        ("sub/b.txt", "the second page\n"),
    ];
    for (name, text) in files {
        write_file(&home.local.join("Strasse").join(name), text)?;
    }
    ctx.converge_from(&mark, 2, CONVERGE_TIMEOUT)?;
    for (name, _) in files {
        ctx.wait_exists(&home.cloud.join("Strasse").join(name), CONVERGE_TIMEOUT)?;
    }
    settle_past_the_longest_debounce(ctx)?;
    let here = inode_of(&home.local.join("Strasse"))?;
    let there = inode_of(&home.cloud.join("Strasse"))?;

    // This device renames the folder, then another device renames it back.
    for (renames, follows, inode, from, to) in [
        (&home.local, &home.cloud, there, "Strasse", "Straße"),
        (&home.cloud, &home.local, here, "Straße", "Strasse"),
    ] {
        fs::rename(renames.join(from), renames.join(to))?;
        ensure!(
            renames.join(from).exists(),
            "this disk must take {from} and {to} for one name"
        );
        ctx.wait_until(
            Duration::from_secs(60),
            &format!("the other side has the name {to}"),
            || stored_names(follows) == [to],
        )?;
        ctx.settle(CONVERGE_TIMEOUT)?;
        for root in [&home.local, &home.cloud] {
            ensure!(
                stored_names(root) == [to] && stored_names(&root.join(to)) == ["a.txt", "sub"],
                "one folder with the name {to} on both sides: {:?}",
                stored_names(root)
            );
            for (name, text) in files {
                ensure!(
                    read_string(&root.join(to).join(name))? == text,
                    "{name} must stay as it was"
                );
            }
        }
        ensure!(
            inode_of(&follows.join(to))? == inode,
            "the folder must be the same one under its new name, and no copy"
        );
        ensure_nothing_but_a_rename(ctx)?;
    }
    Ok(())
}

fn local_case_rename(ctx: &mut Ctx) -> Result<(), Failure> {
    let home = ctx.primary.clone();
    start_primary(ctx)?;
    let mark = ctx.mark();
    write_file(&home.local.join("report.txt"), "quarterly numbers\n")?;
    write_file(&home.local.join("other.txt"), "untouched\n")?;
    ctx.converge_from(&mark, 2, CONVERGE_TIMEOUT)?;
    ctx.wait_exists(&home.cloud.join("report.txt"), CONVERGE_TIMEOUT)?;
    ctx.settle(CONVERGE_TIMEOUT)?;
    let cloud_inode = inode_of(&home.cloud.join("report.txt"))?;

    fs::rename(home.local.join("report.txt"), home.local.join("Report.txt"))?;
    let cloud = home.cloud.clone();
    ctx.wait_until(
        Duration::from_secs(60),
        "the cloud folder spells the name Report.txt",
        || stored_names(&cloud) == ["Report.txt", "other.txt"],
    )?;
    ctx.settle(Duration::from_secs(60))?;

    ensure!(
        stored_names(&home.local) == ["Report.txt", "other.txt"],
        "the local folder must hold exactly the renamed file: {:?}",
        stored_names(&home.local)
    );
    ensure!(
        stored_names(&home.cloud) == ["Report.txt", "other.txt"],
        "the cloud folder must hold exactly the renamed file: {:?}",
        stored_names(&home.cloud)
    );
    ensure!(
        inode_of(&home.cloud.join("Report.txt"))? == cloud_inode,
        "the cloud object must be the same one moved, not a re-upload"
    );
    ensure!(
        read_string(&home.cloud.join("Report.txt"))? == "quarterly numbers\n",
        "payload intact"
    );
    ensure_nothing_but_a_rename(ctx)
}

fn removed_folder_comes_back_in_other_capitals(ctx: &mut Ctx) -> Result<(), Failure> {
    let home = ctx.primary.clone();
    start_primary(ctx)?;
    let mark = ctx.mark();
    for name in ["a.txt", "b.txt"] {
        write_file(&home.local.join("Docs").join(name), "removed later\n")?;
    }
    ctx.converge_from(&mark, 2, CONVERGE_TIMEOUT)?;
    ctx.wait_exists(&home.cloud.join("Docs/b.txt"), CONVERGE_TIMEOUT)?;
    ctx.settle(CONVERGE_TIMEOUT)?;

    fs::remove_dir_all(home.local.join("Docs"))?;
    write_file(&home.local.join("docs/new.txt"), "new\n")?;

    let cloud = home.cloud.clone();
    ctx.wait_until(
        Duration::from_secs(60),
        "the cloud holds docs with the new file only",
        || stored_names(&cloud) == ["docs"] && stored_names(&cloud.join("docs")) == ["new.txt"],
    )?;
    ctx.settle(CONVERGE_TIMEOUT)?;
    ensure!(
        stored_names(&home.local.join("docs")) == ["new.txt"],
        "nothing came back to this device: {:?}",
        stored_names(&home.local.join("docs"))
    );
    Ok(())
}

fn folder_case_rename_during_an_upload(ctx: &mut Ctx) -> Result<(), Failure> {
    // On its way for about 18 seconds at the rate that a sandbox pins:
    // the daemon has to plan the move of the folder in that time, also
    // on a host that many scenarios load.
    const LARGE_BYTES: usize = 48 * 1024 * 1024;
    const NOTES: i64 = 5;
    const SETTLES_WITHIN: Duration = Duration::from_secs(120);
    let home = ctx.primary.clone();
    start_primary(ctx)?;
    let mark = ctx.mark();
    for note in 1..=NOTES {
        write_file(
            &home.local.join(format!("docs/note-{note}.txt")),
            format!("note {note}\n"),
        )?;
    }
    ctx.converge_from(&mark, NOTES, CONVERGE_TIMEOUT)?;
    ctx.wait_exists(&home.cloud.join("docs/note-5.txt"), CONVERGE_TIMEOUT)?;
    ctx.settle(CONVERGE_TIMEOUT)?;
    let note_inode = inode_of(&home.cloud.join("docs/note-1.txt"))?;

    let payload: Vec<u8> = (0..LARGE_BYTES).map(|index| (index % 251) as u8).collect();
    write_file(&home.local.join("docs/big.bin"), &payload)?;
    let cloud_docs = home.cloud.join("docs");
    wait::wait_until(
        Duration::from_secs(60),
        "the upload of big.bin to stage its file in the cloud folder",
        || staged_file_in(&cloud_docs),
    )?;
    fs::rename(home.local.join("docs"), home.local.join("Docs"))?;
    ensure!(
        !home.cloud.join("docs/big.bin").exists(),
        "the upload ended before the folder got its new name, so the run proves nothing"
    );

    let cloud = home.cloud.clone();
    ctx.wait_until(
        SETTLES_WITHIN,
        "the cloud folder spells the name Docs and holds big.bin",
        || stored_names(&cloud) == ["Docs"] && cloud.join("Docs/big.bin").is_file(),
    )?;
    ctx.settle(SETTLES_WITHIN)?;

    let mut files: Vec<String> = (1..=NOTES).map(|note| format!("note-{note}.txt")).collect();
    files.insert(0, "big.bin".to_owned());
    for (side, root) in [("local", &home.local), ("cloud", &home.cloud)] {
        ensure!(
            stored_names(root) == ["Docs"],
            "the {side} folder must hold one folder, spelled Docs: {:?}",
            stored_names(root)
        );
        ensure!(
            stored_names(&root.join("Docs")) == files,
            "the {side} folder Docs must hold each file one time, with no conflict copy: {:?}",
            stored_names(&root.join("Docs"))
        );
    }
    ensure!(
        fs::read(home.cloud.join("Docs/big.bin"))? == payload,
        "the cloud holds other bytes for big.bin than this device wrote"
    );
    ensure!(
        inode_of(&home.cloud.join("Docs/note-1.txt"))? == note_inode,
        "the cloud folder must be the same one moved, not sent again"
    );
    ensure_the_index_names_the_folder_one_way(&ctx.db(), "docs", "Docs", &files)?;
    let decisions = ctx.cli().json(&["decisions", "list", "--json"])?;
    ensure!(
        decisions["decisions"].as_array().is_some_and(Vec::is_empty),
        "a rename must not ask a question: {decisions}"
    );
    ensure_the_move_waited_for_the_upload(&home)?;
    ensure_the_rename_was_one_move(ctx)
}

/// The sync index must name each file under the new spelling of its
/// folder, and none under the old one. The name of the folder is
/// compared, not the whole path: the sandbox is under a checkout
/// whose own path can hold any name.
pub(crate) fn ensure_the_index_names_the_folder_one_way(
    db: &crate::db::StateDb,
    old: &str,
    new: &str,
    files: &[String],
) -> Result<(), Failure> {
    let names_in = |folder: &str| {
        let mut names: Vec<String> = db
            .rows("SELECT path_text FROM sync_index")
            .iter()
            .map(Path::new)
            .filter(|path| {
                path.parent()
                    .and_then(Path::file_name)
                    .is_some_and(|name| name == folder)
            })
            .filter_map(|path| Some(path.file_name()?.to_string_lossy().into_owned()))
            .collect();
        names.sort();
        names
    };
    ensure!(
        names_in(old).is_empty(),
        "the sync index still names a file under the old spelling of the folder: {:?}",
        names_in(old)
    );
    ensure!(
        names_in(new) == files,
        "the sync index must name each file one time under the new spelling of the folder: {:?}",
        names_in(new)
    );
    Ok(())
}

/// Proves that the run met the race that it is for: the daemon planned
/// the move of the folder while the upload ran, and made it wait. With
/// an upload that ended before the plan, a daemon with no such wait
/// gives the same end state, and the run proves nothing.
pub(crate) fn ensure_the_move_waited_for_the_upload(
    home: &crate::sandbox::Home,
) -> Result<(), Failure> {
    let log = fs::read_to_string(home.daemon_log()).unwrap_or_default();
    ensure!(
        log.contains("The move of a renamed entry to the cloud waits for the work under its name"),
        "the daemon did not plan the move of the folder while the upload ran, so the run \
         proves nothing"
    );
    Ok(())
}

fn cloud_case_rename(ctx: &mut Ctx) -> Result<(), Failure> {
    let home = ctx.primary.clone();
    start_primary(ctx)?;
    let mark = ctx.mark();
    write_file(&home.local.join("notes.txt"), "meeting minutes\n")?;
    write_file(&home.local.join("other.txt"), "untouched\n")?;
    ctx.converge_from(&mark, 2, CONVERGE_TIMEOUT)?;
    ctx.wait_exists(&home.cloud.join("notes.txt"), CONVERGE_TIMEOUT)?;
    ctx.settle(CONVERGE_TIMEOUT)?;
    let local_inode = inode_of(&home.local.join("notes.txt"))?;

    fs::rename(home.cloud.join("notes.txt"), home.cloud.join("Notes.txt"))?;
    let local = home.local.clone();
    ctx.wait_until(
        Duration::from_secs(90),
        "the local folder spells the name Notes.txt",
        || stored_names(&local) == ["Notes.txt", "other.txt"],
    )?;
    ctx.settle(Duration::from_secs(60))?;

    ensure!(
        stored_names(&home.cloud) == ["Notes.txt", "other.txt"],
        "the cloud folder must hold exactly the renamed file: {:?}",
        stored_names(&home.cloud)
    );
    ensure!(
        stored_names(&home.local) == ["Notes.txt", "other.txt"],
        "the local folder must hold exactly the renamed file: {:?}",
        stored_names(&home.local)
    );
    ensure!(
        inode_of(&home.local.join("Notes.txt"))? == local_inode,
        "the local file must be the same one renamed, not a download"
    );
    ensure!(
        read_string(&home.local.join("Notes.txt"))? == "meeting minutes\n",
        "payload intact"
    );
    ensure_nothing_but_a_rename(ctx)
}

fn remove_and_put_back(ctx: &mut Ctx) -> Result<(), Failure> {
    let home = ctx.primary.clone();
    start_primary(ctx)?;
    let mark = ctx.mark();
    write_file(&home.local.join("keep.txt"), "do not lose me\n")?;
    ctx.converge_from(&mark, 1, CONVERGE_TIMEOUT)?;
    ctx.wait_exists(&home.cloud.join("keep.txt"), CONVERGE_TIMEOUT)?;
    ctx.settle(CONVERGE_TIMEOUT)?;

    // Out for longer than the debounce window, back before the delete
    // has settled: an undo in the Finder a few seconds after a delete.
    let elsewhere = home.dir.join("keep.txt.elsewhere");
    let db = ctx.db();
    let enqueued_before = db.enqueue_high_water().unwrap_or(0);
    fs::rename(home.local.join("keep.txt"), &elsewhere)?;
    ctx.wait_until(
        CONVERGE_TIMEOUT,
        "the removal became a queued deletion",
        || db.enqueue_high_water().unwrap_or(0) > enqueued_before,
    )?;
    fs::rename(&elsewhere, home.local.join("keep.txt"))?;
    // Long enough for the delete's settle window and its probe.
    std::thread::sleep(Duration::from_secs(12));
    ctx.settle(Duration::from_secs(60))?;

    ensure!(
        read_string(&home.cloud.join("keep.txt"))? == "do not lose me\n",
        "the cloud copy must survive a removal that was undone"
    );
    ensure!(
        read_string(&home.local.join("keep.txt"))? == "do not lose me\n",
        "the local copy is back"
    );
    Ok(())
}

fn large_payload() -> Vec<u8> {
    (0..2_000_000u32).map(|i| (i % 249) as u8).collect()
}

/// Waits until the daemon holds no event for the file of a rename
/// scenario. The names end in `.bin` and `.raw`, which debounce on the
/// longest window (4 s), and the daemon reports a file of a sync
/// folder it has just made a second time. That event must be through
/// before the rename: an upload that is planned in the moment of a
/// cloud rename finds the old name gone and removes the local file,
/// and the rename is then a download.
fn settle_past_the_longest_debounce(ctx: &Ctx) -> Result<(), Failure> {
    let home = ctx.primary.clone();
    ctx.settle_home(&home, Duration::from_secs(6), CONVERGE_TIMEOUT)
}

fn local_rename_is_a_move(ctx: &mut Ctx) -> Result<(), Failure> {
    let home = ctx.primary.clone();
    start_primary(ctx)?;
    let before = home.local.join("dataset-v1.bin");
    let mark = ctx.mark();
    fs::write(&before, large_payload())?;
    ctx.converge_from(&mark, 1, Duration::from_secs(60))?;
    ctx.wait_exists(&home.cloud.join("dataset-v1.bin"), CONVERGE_TIMEOUT)?;
    settle_past_the_longest_debounce(ctx)?;
    let cloud_inode = inode_of(&home.cloud.join("dataset-v1.bin"))?;

    let after = home.local.join("archive/dataset-final.bin");
    fs::create_dir_all(after.parent().unwrap())?;
    fs::rename(&before, &after)?;
    ctx.wait_exists(
        &home.cloud.join("archive/dataset-final.bin"),
        Duration::from_secs(60),
    )?;
    ctx.wait_absent(&home.cloud.join("dataset-v1.bin"), Duration::from_secs(60))?;
    ctx.settle(Duration::from_secs(60))?;
    ensure!(
        inode_of(&home.cloud.join("archive/dataset-final.bin"))? == cloud_inode,
        "the cloud object must be the same one moved, not a re-upload"
    );
    ensure!(
        read_string(&after).is_err() || fs::read(&after)? == large_payload(),
        "payload intact"
    );
    let log = fs::read_to_string(home.daemon_log()).unwrap_or_default();
    ensure!(
        log.contains("Moved the cloud object instead of re-uploading"),
        "the daemon log must record the move"
    );
    Ok(())
}

/// Fills `folder` with what a renamed folder has to carry: folders in
/// folders, folders that hold nothing, files that share one content,
/// and more files than the engine reads to tell that a folder under a
/// new name is the one the index holds. Returns the files, each as its
/// path under the folder.
fn write_library(folder: &std::path::Path) -> Result<Vec<String>, Failure> {
    let mut files = Vec::new();
    for number in 0..12 {
        files.push((
            format!("photos/p{number:02}.txt"),
            format!("photo {number}\n"),
        ));
    }
    for number in 0..6 {
        files.push((
            format!("photos/raw/r{number}.txt"),
            format!("raw {number}\n"),
        ));
    }
    for number in 0..4 {
        files.push((format!("notes/n{number}.txt"), format!("note {number}\n")));
    }
    files.push(("readme.txt".to_string(), "the library\n".to_string()));
    for empty in [
        "notes/empty.txt",
        "photos/empty.txt",
        "photos/raw/empty.txt",
    ] {
        files.push((empty.to_string(), String::new()));
    }
    for copy in ["license.txt", "notes/license.txt"] {
        files.push((copy.to_string(), "one text in two files\n".to_string()));
    }
    for (name, body) in &files {
        write_file(&folder.join(name), body)?;
    }
    fs::create_dir_all(folder.join("empty"))?;
    fs::create_dir_all(folder.join("photos/raw/empty-too"))?;
    Ok(files.into_iter().map(|(name, _)| name).collect())
}

/// Waits until the cloud folder holds each of `files`, and until the
/// daemon holds no event for any of them. A rename that comes while
/// one file is still on its way is another test.
fn wait_until_all_are_synced(
    ctx: &Ctx,
    cloud_folder: &std::path::Path,
    files: &[String],
) -> Result<(), Failure> {
    for file in files {
        ctx.wait_exists(&cloud_folder.join(file), Duration::from_secs(90))?;
    }
    settle_past_the_longest_debounce(ctx)
}

/// The inode of each of `files` under `folder`, in the order given.
fn inodes_of(folder: &std::path::Path, files: &[String]) -> Result<Vec<u64>, Failure> {
    files
        .iter()
        .map(|file| inode_of(&folder.join(file)))
        .collect()
}

/// The daemon moved one folder in the cloud and did nothing else for
/// the rename: its log has one move of a folder, no move and no
/// removal of a single file, and neither trash holds anything.
fn ensure_the_rename_was_one_move(ctx: &Ctx) -> Result<(), Failure> {
    let home = ctx.primary.clone();
    let log = fs::read_to_string(home.daemon_log()).unwrap_or_default();
    let lines = |text: &str| log.matches(text).count();
    ensure!(
        lines("Moved the cloud object to the name that this device has for it") == 1,
        "the daemon log must record one move of the folder"
    );
    ensure!(
        lines("Moved the cloud object instead of re-uploading a renamed file") == 0,
        "no file of the folder must be moved one by one"
    );
    ensure!(
        lines("Removed from the cloud") == 0,
        "the rename must remove nothing from the cloud"
    );
    let trash = ctx.cli().json(&["trash", "list", "--json"])?;
    ensure!(
        trash["entries"].as_array().is_some_and(Vec::is_empty),
        "a rename must not put anything in the trash: {trash}"
    );
    ensure!(
        fs::read_dir(home.cloud.join(".vapor/cloud-trash"))
            .map(|mut days| days.next().is_none())
            .unwrap_or(true),
        "a rename must not put anything in the trash of the cloud folder"
    );
    Ok(())
}

fn local_folder_rename_is_one_move(ctx: &mut Ctx) -> Result<(), Failure> {
    let home = ctx.primary.clone();
    start_primary(ctx)?;
    let mark = ctx.mark();
    let files = write_library(&home.local.join("library"))?;
    ctx.converge_from(&mark, files.len() as i64, Duration::from_secs(90))?;
    wait_until_all_are_synced(ctx, &home.cloud.join("library"), &files)?;
    let folder = inode_of(&home.cloud.join("library"))?;
    let nested = inode_of(&home.cloud.join("library/photos/raw"))?;
    let objects = inodes_of(&home.cloud.join("library"), &files)?;

    fs::rename(home.local.join("library"), home.local.join("archive"))?;
    ctx.wait_exists(
        &home.cloud.join("archive/photos/raw/r5.txt"),
        Duration::from_secs(90),
    )?;
    ctx.wait_absent(&home.cloud.join("library"), Duration::from_secs(90))?;
    ctx.settle(Duration::from_secs(90))?;

    ensure!(
        inode_of(&home.cloud.join("archive"))? == folder,
        "the cloud folder must be the same one under its new name, not a new folder"
    );
    ensure!(
        inode_of(&home.cloud.join("archive/photos/raw"))? == nested,
        "a folder in the renamed folder must be the same one, not a new folder"
    );
    ensure!(
        inodes_of(&home.cloud.join("archive"), &files)? == objects,
        "each file of the renamed folder must be the same object, not a new upload"
    );
    ensure_the_rename_was_one_move(ctx)
}

fn local_folder_rename_while_stopped_is_one_move(ctx: &mut Ctx) -> Result<(), Failure> {
    let home = ctx.primary.clone();
    let first = start_primary(ctx)?;
    let mark = ctx.mark();
    let unchanged: Vec<String> = (0..18).map(|number| format!("a{number:02}.txt")).collect();
    for (number, file) in unchanged.iter().enumerate() {
        write_file(
            &home.local.join("reports").join(file),
            format!("report {number}\n"),
        )?;
    }
    write_file(&home.local.join("reports/zz-last.txt"), "the last report\n")?;
    ctx.converge_from(&mark, 19, Duration::from_secs(90))?;
    // Every file is in the cloud and in the index before the daemon
    // stops: the engine tells the renamed folder by the first sixteen
    // files of its index, and the file that changes is none of them.
    let mut synced = unchanged.clone();
    synced.push("zz-last.txt".to_string());
    wait_until_all_are_synced(ctx, &home.cloud.join("reports"), &synced)?;
    let folder = inode_of(&home.cloud.join("reports"))?;
    let objects = inodes_of(&home.cloud.join("reports"), &unchanged)?;

    // While Vapor does not run: one file of the folder changes, one is
    // new, and the folder gets another name. No event says so. The
    // scan of the next start finds a folder that is gone and one that
    // is new.
    ctx.stop_daemon(first)?;
    let edit = "the last report, with a page more\n";
    write_file(&home.local.join("reports/zz-last.txt"), edit)?;
    write_file(
        &home.local.join("reports/zz-new.txt"),
        "a report made while Vapor did not run\n",
    )?;
    fs::rename(home.local.join("reports"), home.local.join("reports-2026"))?;
    ctx.start_daemon()?;
    ctx.wait_exists(
        &home.cloud.join("reports-2026/zz-new.txt"),
        Duration::from_secs(90),
    )?;
    ctx.wait_absent(&home.cloud.join("reports"), Duration::from_secs(90))?;
    ctx.settle(Duration::from_secs(90))?;

    ensure!(
        inode_of(&home.cloud.join("reports-2026"))? == folder,
        "the cloud folder must be the same one under its new name, not a new folder"
    );
    ensure!(
        inodes_of(&home.cloud.join("reports-2026"), &unchanged)? == objects,
        "each file that did not change must be the same object, not a new upload"
    );
    ensure!(
        read_string(&home.cloud.join("reports-2026/zz-last.txt"))? == edit,
        "the file that changed before the rename must reach the cloud with its new content"
    );
    ensure_the_rename_was_one_move(ctx)
}

fn local_folder_moved_with_a_new_first_file_is_one_move(ctx: &mut Ctx) -> Result<(), Failure> {
    let home = ctx.primary.clone();
    let first = start_primary(ctx)?;
    let names = synced_reports(ctx)?;
    let mark = ctx.mark();
    write_file(&home.local.join("archive/index.txt"), "the archive\n")?;
    ctx.converge_from(&mark, 1, Duration::from_secs(90))?;
    wait_until_all_are_synced(ctx, &home.cloud.join("archive"), &["index.txt".to_string()])?;
    let folder = inode_of(&home.cloud.join("reports"))?;
    let objects = inodes_of(&home.cloud.join("reports"), &names)?;

    // While Vapor does not run, the folder moves into another one and
    // gets a new file that is the first of it by name. The new file has
    // no synced twin to pair the folder with, and it can reach the
    // upload gate before any file that has one.
    ctx.stop_daemon(first)?;
    fs::rename(
        home.local.join("reports"),
        home.local.join("archive/reports"),
    )?;
    let new = "a report made while Vapor did not run\n";
    write_file(&home.local.join("archive/reports/0-new.txt"), new)?;
    ctx.start_daemon()?;
    ctx.wait_exists(
        &home.cloud.join("archive/reports/0-new.txt"),
        Duration::from_secs(90),
    )?;
    ctx.wait_absent(&home.cloud.join("reports"), Duration::from_secs(90))?;
    ctx.settle(Duration::from_secs(90))?;

    ensure!(
        inode_of(&home.cloud.join("archive/reports"))? == folder,
        "the cloud folder must be the same one at its new place, not a new folder"
    );
    ensure!(
        inodes_of(&home.cloud.join("archive/reports"), &names)? == objects,
        "each file of the moved folder must be the same object, not a new upload"
    );
    ensure!(
        read_string(&home.cloud.join("archive/reports/0-new.txt"))? == new,
        "the new file must reach the cloud in the moved folder"
    );
    ensure_the_rename_was_one_move(ctx)
}

fn local_folder_renamed_during_a_download_in_it_is_one_move(ctx: &mut Ctx) -> Result<(), Failure> {
    let home = ctx.primary.clone();
    ctx.configure_scope(&home)?;
    // 2% of the capacity the sandbox pins: about 250 KB each second,
    // so each 1.5 MiB download below is in work for seconds. One
    // transfers at a time, as on a device that its user works at.
    ctx.cli()
        .slow_link(r#"{"bandwidthPercent": 2, "concurrentTransfers": 1}"#)?;
    ctx.start_daemon()?;
    let mark = ctx.mark();
    let pages: Vec<String> = (1..=5).map(|number| format!("page-{number}.txt")).collect();
    for (number, page) in pages.iter().enumerate() {
        write_file(
            &home.local.join("docs").join(page),
            format!("page {number}\n"),
        )?;
    }
    ctx.converge_from(&mark, pages.len() as i64, CONVERGE_TIMEOUT)?;
    wait_until_all_are_synced(ctx, &home.cloud.join("docs"), &pages)?;
    let folder = inode_of(&home.cloud.join("docs"))?;

    // Another device puts three large files into the cloud folder.
    // While the first one downloads and the others wait for their turn,
    // the user renames the folder on this device. The staged file goes
    // along with the folder.
    let payload: Vec<u8> = (0..1536 * 1024u32).map(|i| (i % 251) as u8).collect();
    let large = ["large-1.bin", "large-2.bin", "large-3.bin"];
    for name in large {
        write_file(&home.cloud.join("docs").join(name), &payload)?;
    }
    let in_work =
        "SELECT COUNT(*) FROM queue_intents WHERE kind = 'download' AND state = 'leased';";
    wait::wait_until(
        Duration::from_secs(60),
        "one download to stage its file and the others to wait for their turn",
        || {
            ctx.db().scalar_i64(in_work) == Some(large.len() as i64)
                && staged_file_in(&home.local.join("docs"))
        },
    )?;
    fs::rename(home.local.join("docs"), home.local.join("papers"))?;
    for name in large {
        ctx.wait_exists(
            &home.local.join("papers").join(name),
            Duration::from_secs(120),
        )?;
    }
    ctx.wait_absent(&home.cloud.join("docs"), CONVERGE_TIMEOUT)?;
    ctx.settle(CONVERGE_TIMEOUT)?;

    ensure!(
        inode_of(&home.cloud.join("papers"))? == folder,
        "the cloud folder must be the same one under its new name, not a new folder"
    );
    ensure!(
        !home.local.join("docs").exists(),
        "the old name of the folder must not be made again on this device"
    );
    for name in large {
        ensure!(
            fs::read(home.local.join("papers").join(name))? == payload,
            "{name} must land whole in the folder under its new name"
        );
    }
    ensure!(
        !staged_file_in(&home.local.join("papers")),
        "the move must remove the staged file that the folder took along"
    );
    ensure!(
        !conflict_copy_exists(&home.local.join("papers"), "large")
            && !conflict_copy_exists(&home.cloud.join("papers"), "large"),
        "the rename must make no conflict copy"
    );
    ensure_the_rename_was_one_move(ctx)
}

/// Puts five synced pages in the folder `docs` and returns the inode of
/// the cloud folder.
fn sync_five_pages(ctx: &mut Ctx) -> Result<u64, Failure> {
    let home = ctx.primary.clone();
    let mark = ctx.mark();
    let pages: Vec<String> = (1..=5).map(|number| format!("page-{number}.txt")).collect();
    for page in &pages {
        write_file(&home.local.join("docs").join(page), format!("{page}\n"))?;
    }
    ctx.converge_from(&mark, pages.len() as i64, CONVERGE_TIMEOUT)?;
    wait_until_all_are_synced(ctx, &home.cloud.join("docs"), &pages)?;
    ctx.settle(CONVERGE_TIMEOUT)?;
    inode_of(&home.cloud.join("docs"))
}

/// The folder `docs` is `papers` on both sides, the same cloud folder as
/// before, and holds exactly `files`.
fn ensure_one_renamed_folder(
    ctx: &Ctx,
    folder: u64,
    files: &[(&str, &[u8])],
) -> Result<(), Failure> {
    let home = ctx.primary.clone();
    let names: Vec<&str> = files.iter().map(|(name, _)| *name).collect();
    for (side, root) in [("local", &home.local), ("cloud", &home.cloud)] {
        ensure!(
            stored_names(root) == ["papers"],
            "the {side} folder must hold one folder, under its new name: {:?}",
            stored_names(root)
        );
        ensure!(
            stored_names(&root.join("papers")) == names,
            "the {side} folder papers must hold what the user left in it and nothing else: {:?}",
            stored_names(&root.join("papers"))
        );
        for (name, body) in files {
            ensure!(
                fs::read(root.join("papers").join(name))? == *body,
                "{name} has other bytes in the {side} folder"
            );
        }
    }
    ensure!(
        inode_of(&home.cloud.join("papers"))? == folder,
        "the cloud folder must be the one that the other device renamed, not a new one"
    );
    let decisions = ctx.cli().json(&["decisions", "list", "--json"])?;
    ensure!(
        decisions["decisions"].as_array().is_some_and(Vec::is_empty),
        "a rename must not ask a question: {decisions}"
    );
    Ok(())
}

fn cloud_folder_renamed_during_an_upload_in_it_stays_one_folder(
    ctx: &mut Ctx,
) -> Result<(), Failure> {
    let home = ctx.primary.clone();
    ctx.configure_scope(&home)?;
    // About 250 KB each second: the upload below runs for seconds.
    ctx.cli().slow_link(r#"{"bandwidthPercent": 2}"#)?;
    ctx.start_daemon()?;
    let folder = sync_five_pages(ctx)?;

    let (here, there) = (home.local.join("docs"), home.cloud.join("docs"));
    let payload: Vec<u8> = (0..3 * 1024 * 1024u32).map(|i| (i % 251) as u8).collect();
    write_file(&here.join("large.bin"), &payload)?;
    wait::wait_until(
        Duration::from_secs(60),
        "the upload to stage its file in the cloud folder",
        || staged_file_in(&there),
    )?;
    // The user works in the folder, and another device renames it before
    // any of that work can go up.
    write_file(&here.join("page-1.txt"), "page 1, saved again\n")?;
    write_file(&here.join("page-6.txt"), "a new page\n")?;
    fs::remove_file(here.join("page-2.txt"))?;
    fs::rename(here.join("page-3.txt"), here.join("page-three.txt"))?;
    fs::rename(&there, home.cloud.join("papers"))?;
    ensure!(
        !home.cloud.join("papers/large.bin").exists(),
        "the upload ended before the folder got its new name, so the run proves nothing"
    );

    ctx.wait_exists(
        &home.cloud.join("papers/large.bin"),
        Duration::from_secs(120),
    )?;
    ctx.wait_absent(&here, CONVERGE_TIMEOUT)?;
    ctx.settle(Duration::from_secs(120))?;
    ensure_one_renamed_folder(
        ctx,
        folder,
        &[
            ("large.bin", &payload),
            ("page-1.txt", b"page 1, saved again\n"),
            ("page-4.txt", b"page-4.txt\n"),
            ("page-5.txt", b"page-5.txt\n"),
            ("page-6.txt", b"a new page\n"),
            ("page-three.txt", b"page-3.txt\n"),
        ],
    )?;
    ensure!(
        !staged_file_in(&home.cloud.join("papers")),
        "the upload that the rename stopped must leave no staged file"
    );
    Ok(())
}

fn work_and_a_cloud_rename_during_a_pause_stay_one_folder(ctx: &mut Ctx) -> Result<(), Failure> {
    let home = ctx.primary.clone();
    start_primary(ctx)?;
    let folder = sync_five_pages(ctx)?;

    ctx.cli().pause()?;
    ctx.cli().wait_run_state("paused", CONVERGE_TIMEOUT)?;
    let here = home.local.join("docs");
    write_file(&here.join("page-1.txt"), "page 1, saved again\n")?;
    write_file(&here.join("page-6.txt"), "a new page\n")?;
    fs::remove_file(here.join("page-2.txt"))?;
    // The work is due at the resume, before the feed of the cloud folder
    // reports a rename of this moment.
    let database = ctx.db();
    for name in ["page-1.txt", "page-2.txt", "page-6.txt"] {
        ctx.wait_until(
            CONVERGE_TIMEOUT,
            &format!("{name} to be in the queue"),
            || {
                database
                    .scalar_i64(&format!(
                        "SELECT COUNT(*) FROM queue_intents WHERE path_text LIKE '%/{name}';"
                    ))
                    .is_some_and(|rows| rows > 0)
            },
        )?;
    }
    fs::rename(home.cloud.join("docs"), home.cloud.join("papers"))?;
    ctx.cli().resume()?;

    ctx.wait_exists(&home.cloud.join("papers/page-6.txt"), CONVERGE_TIMEOUT)?;
    ctx.wait_absent(&here, CONVERGE_TIMEOUT)?;
    ctx.settle(CONVERGE_TIMEOUT)?;
    ensure_one_renamed_folder(
        ctx,
        folder,
        &[
            ("page-1.txt", b"page 1, saved again\n"),
            ("page-3.txt", b"page-3.txt\n"),
            ("page-4.txt", b"page-4.txt\n"),
            ("page-5.txt", b"page-5.txt\n"),
            ("page-6.txt", b"a new page\n"),
        ],
    )
}

/// Fills the folder `reports` with eighteen files and waits until each
/// one is in the cloud and in the index. The index tells the folder by
/// its first sixteen files, `a00.txt` to `a15.txt`. Returns the names.
fn synced_reports(ctx: &Ctx) -> Result<Vec<String>, Failure> {
    let home = ctx.primary.clone();
    let mark = ctx.mark();
    let names: Vec<String> = (0..18).map(|number| format!("a{number:02}.txt")).collect();
    for (number, name) in names.iter().enumerate() {
        write_file(
            &home.local.join("reports").join(name),
            format!("report {number}\n"),
        )?;
    }
    ctx.converge_from(&mark, names.len() as i64, Duration::from_secs(90))?;
    wait_until_all_are_synced(ctx, &home.cloud.join("reports"), &names)?;
    Ok(names)
}

/// Two of the sixteen files that tell the folder by its index.
const EDITED_REPORTS: [&str; 2] = ["a03.txt", "a11.txt"];

fn edited_report(name: &str) -> String {
    format!("{name}, edited with a page more before the rename\n")
}

/// Waits until the cloud folder `folder` holds the edit of each file
/// of [`EDITED_REPORTS`], then checks the rest: the cloud folder is the
/// one that had `inode`, each other file of `names` is the object that
/// `objects` lists, and the daemon moved one folder and nothing else.
fn ensure_edited_folder_is_one_move(
    ctx: &Ctx,
    folder: &std::path::Path,
    names: &[String],
    inode: u64,
    objects: &[u64],
) -> Result<(), Failure> {
    for name in EDITED_REPORTS {
        let file = folder.join(name);
        ctx.wait_until(
            Duration::from_secs(90),
            &format!("the edit of {name} in the cloud"),
            || read_string(&file).is_ok_and(|text| text == edited_report(name)),
        )?;
    }
    ctx.settle(Duration::from_secs(90))?;
    ensure!(
        inode_of(folder)? == inode,
        "the cloud folder must be the same one under its new name, not a new folder"
    );
    for (name, object) in names.iter().zip(objects) {
        if EDITED_REPORTS.contains(&name.as_str()) {
            continue;
        }
        ensure!(
            inode_of(&folder.join(name))? == *object,
            "{name} did not change and must be the same object, not a new upload"
        );
    }
    ensure_the_rename_was_one_move(ctx)
}

fn local_folder_rename_after_edits_is_one_move(ctx: &mut Ctx) -> Result<(), Failure> {
    let home = ctx.primary.clone();
    let first = start_primary(ctx)?;
    let names = synced_reports(ctx)?;
    let folder = inode_of(&home.cloud.join("reports"))?;
    let objects = inodes_of(&home.cloud.join("reports"), &names)?;

    // While Vapor does not run, two of the files that tell the folder
    // change, and the folder gets another name.
    ctx.stop_daemon(first)?;
    for name in EDITED_REPORTS {
        write_file(&home.local.join("reports").join(name), edited_report(name))?;
    }
    fs::rename(home.local.join("reports"), home.local.join("reports-2026"))?;
    ctx.start_daemon()?;
    ctx.wait_absent(&home.cloud.join("reports"), Duration::from_secs(90))?;

    ensure_edited_folder_is_one_move(
        ctx,
        &home.cloud.join("reports-2026"),
        &names,
        folder,
        &objects,
    )
}

fn edited_copy_of_a_removed_folder_is_a_new_folder(ctx: &mut Ctx) -> Result<(), Failure> {
    let home = ctx.primary.clone();
    let first = start_primary(ctx)?;
    let names = synced_reports(ctx)?;
    // After a scan the index knows which folder of this device it is.
    ctx.cli().reconcile()?;
    ctx.settle(CONVERGE_TIMEOUT)?;
    let folder = inode_of(&home.cloud.join("reports"))?;

    // While Vapor does not run, the folder is copied with the times of
    // its files, two files of the copy change, and the folder goes.
    ctx.stop_daemon(first)?;
    let (original, copy) = (home.local.join("reports"), home.local.join("reports-copy"));
    fs::create_dir_all(&copy)?;
    for name in &names {
        fs::copy(original.join(name), copy.join(name))?;
        let modified = fs::metadata(original.join(name))?.modified()?;
        fs::File::options()
            .write(true)
            .open(copy.join(name))?
            .set_modified(modified)?;
    }
    for name in EDITED_REPORTS {
        write_file(&copy.join(name), edited_report(name))?;
    }
    fs::remove_dir_all(&original)?;
    ctx.start_daemon()?;
    let there = home.cloud.join("reports-copy");
    for name in EDITED_REPORTS {
        ctx.wait_until(
            Duration::from_secs(90),
            &format!("the edit of {name} in the cloud"),
            || read_string(&there.join(name)).is_ok_and(|text| text == edited_report(name)),
        )?;
    }
    ctx.wait_absent(&home.cloud.join("reports"), Duration::from_secs(90))?;
    ctx.settle(Duration::from_secs(90))?;

    ensure!(
        inode_of(&there)? != folder,
        "a copy is another folder than the one that it was made from"
    );
    for root in [&home.local, &home.cloud] {
        let copy = root.join("reports-copy");
        ensure!(
            stored_names(root) == ["reports-copy"] && stored_names(&copy) == names,
            "the copy with each file one time, and nothing else: {:?}, {:?}",
            stored_names(root),
            stored_names(&copy)
        );
        for (number, name) in names.iter().enumerate() {
            let wanted = match EDITED_REPORTS.contains(&name.as_str()) {
                true => edited_report(name),
                false => format!("report {number}\n"),
            };
            ensure!(
                read_string(&copy.join(name))? == wanted,
                "{name} must hold what this device wrote"
            );
        }
    }
    let decisions = ctx.cli().json(&["decisions", "list", "--json"])?;
    ensure!(
        decisions["decisions"].as_array().is_some_and(Vec::is_empty),
        "a copy must not ask a question: {decisions}"
    );
    Ok(())
}

fn files_moved_behind_a_slow_upload_are_moves(ctx: &mut Ctx) -> Result<(), Failure> {
    // More than a small transfer, so that the upload of each moved file
    // waits for a place that the large uploads hold. A deletion moves
    // no bytes, so it takes a place in the lane of small transfers.
    const CLIP_BYTES: usize = 300 * 1024;
    const FOOTAGE_BYTES: usize = 6 * 1024 * 1024;
    // No ceiling on the count of transfers: a ceiling closes the lane
    // of small transfers, and the deletions would wait for a place too.
    const SLOW: &str = r#"{"bandwidthPercent": 1}"#;
    const FAST: &str = r#"{"bandwidthPercent": 100}"#;

    let home = ctx.primary.clone();
    start_primary(ctx)?;
    let mark = ctx.mark();
    let names: Vec<String> = (0..20)
        .map(|number| format!("clip{number:02}.bin"))
        .collect();
    for (number, name) in names.iter().enumerate() {
        let clip: Vec<u8> = (0..CLIP_BYTES)
            .map(|index| (index as u8).wrapping_mul(7).wrapping_add(number as u8))
            .collect();
        write_file(&home.local.join("inbox").join(name), clip)?;
    }
    write_file(&home.local.join("inbox/stays.txt"), "stays in the inbox\n")?;
    write_file(&home.local.join("archive/keep.txt"), "the archive\n")?;
    ctx.converge_from(&mark, names.len() as i64 + 2, Duration::from_secs(90))?;
    wait_until_all_are_synced(ctx, &home.cloud.join("inbox"), &names)?;
    let objects = inodes_of(&home.cloud.join("inbox"), &names)?;

    // Large and slow uploads hold every place for an upload: as many
    // as the daemon has places at most.
    let cli = ctx.cli();
    cli.config_set("resourceLimits", SLOW)?;
    let footage: Vec<String> = (0..constants::engine::IDLE_CONCURRENCY_MAX)
        .map(|number| format!("footage{number}.bin"))
        .collect();
    for (number, name) in footage.iter().enumerate() {
        let bytes: Vec<u8> = (0..FOOTAGE_BYTES)
            .map(|index| (index as u8).wrapping_mul(29).wrapping_add(number as u8))
            .collect();
        write_file(&home.local.join(name), &bytes)?;
    }
    let places_are_held = || {
        let stages: Vec<Option<String>> = footage
            .iter()
            .map(|name| crate::scenarios::drive::stage_of(&cli, name))
            .collect();
        stages
            .iter()
            .any(|stage| stage.as_deref() == Some(constants::intent::STAGE_UPLOADING))
            && stages.iter().all(|stage| {
                [
                    Some(constants::intent::STAGE_UPLOADING),
                    Some(constants::intent::STAGE_WAITING_TO_UPLOAD),
                ]
                .contains(&stage.as_deref())
            })
    };
    ctx.wait_until(
        Duration::from_secs(90),
        "every place for an upload to be held by a large upload",
        places_are_held,
    )?;

    // The files move into another folder one by one. Each deletion of
    // an old name waits while an upload of its size waits for a place,
    // for longer than the nine seconds of before.
    for name in &names {
        fs::rename(
            home.local.join("inbox").join(name),
            home.local.join("archive").join(name),
        )?;
    }
    wait::hold_for(
        Duration::from_secs(20),
        "every place for an upload is held while the deletions of the old names wait longer \
         than nine seconds; a large upload that ended makes this run prove nothing, so run the \
         scenario again",
        places_are_held,
    )?;

    cli.config_set("resourceLimits", FAST)?;
    for name in &footage {
        ctx.wait_exists(&home.cloud.join(name), Duration::from_secs(90))?;
    }
    for name in &names {
        ctx.wait_absent(
            &home.cloud.join("inbox").join(name),
            Duration::from_secs(90),
        )?;
    }
    ctx.settle(Duration::from_secs(90))?;

    ensure!(
        inodes_of(&home.cloud.join("archive"), &names)? == objects,
        "each moved file must be the same cloud object, moved, not a new upload"
    );
    let log = fs::read_to_string(home.daemon_log()).unwrap_or_default();
    let lines = |text: &str| log.matches(text).count();
    ensure!(
        lines("Moved the cloud object instead of re-uploading a renamed file") == names.len(),
        "the daemon log must record one move for each file"
    );
    ensure!(
        lines("Removed from the cloud") == 0,
        "the moves must remove nothing from the cloud"
    );
    ensure!(
        fs::read_dir(home.cloud.join(".vapor/cloud-trash"))
            .map(|mut days| days.next().is_none())
            .unwrap_or(true),
        "the moves must not put anything in the trash of the cloud folder"
    );
    let trash = cli.json(&["trash", "list", "--json"])?;
    ensure!(
        trash["entries"].as_array().is_some_and(Vec::is_empty),
        "the moves must not put anything in the trash: {trash}"
    );
    Ok(())
}

fn cloud_folder_rename_is_one_rename(ctx: &mut Ctx) -> Result<(), Failure> {
    let home = ctx.primary.clone();
    start_primary(ctx)?;
    let mark = ctx.mark();
    let files = write_library(&home.local.join("library"))?;
    ctx.converge_from(&mark, files.len() as i64, Duration::from_secs(90))?;
    wait_until_all_are_synced(ctx, &home.cloud.join("library"), &files)?;
    let folder = inode_of(&home.local.join("library"))?;
    let nested = inode_of(&home.local.join("library/photos/raw"))?;
    let objects = inodes_of(&home.local.join("library"), &files)?;

    // Another device gives the folder another name in the cloud folder.
    fs::rename(home.cloud.join("library"), home.cloud.join("archive"))?;
    ctx.wait_exists(
        &home.local.join("archive/photos/raw/r5.txt"),
        Duration::from_secs(90),
    )?;
    ctx.wait_absent(&home.local.join("library"), Duration::from_secs(90))?;
    ctx.settle(Duration::from_secs(90))?;

    ensure!(
        inode_of(&home.local.join("archive"))? == folder,
        "the local folder must be the same one under its new name, not a new folder"
    );
    ensure!(
        inode_of(&home.local.join("archive/photos/raw"))? == nested,
        "a folder in the renamed folder must be the same one, not a new folder"
    );
    ensure!(
        inodes_of(&home.local.join("archive"), &files)? == objects,
        "each file of the renamed folder must be the same file, not a download"
    );
    let log = fs::read_to_string(home.daemon_log()).unwrap_or_default();
    let lines = |text: &str| log.matches(text).count();
    ensure!(
        lines("Renamed on this device what got another name or place in the cloud") == 1,
        "the daemon log must record one rename of the folder"
    );
    ensure!(
        lines("Renamed the local file instead of downloading a moved cloud object") == 0,
        "no file of the folder must be renamed one by one"
    );
    let trash = ctx.cli().json(&["trash", "list", "--json"])?;
    ensure!(
        trash["entries"].as_array().is_some_and(Vec::is_empty),
        "a rename must not put anything in the trash: {trash}"
    );
    Ok(())
}

fn cloud_folder_rename_keeps_what_only_this_device_holds(ctx: &mut Ctx) -> Result<(), Failure> {
    let home = ctx.primary.clone();
    start_primary(ctx)?;
    let mark = ctx.mark();
    write_file(&home.local.join("albums/first.txt"), "the first photo\n")?;
    write_file(
        &home.local.join("albums/second.txt"),
        "the second photo, a longer one\n",
    )?;
    ctx.converge_from(&mark, 2, CONVERGE_TIMEOUT)?;
    let synced = ["first.txt".to_string(), "second.txt".to_string()];
    wait_until_all_are_synced(ctx, &home.cloud.join("albums"), &synced)?;
    // A default rule leaves `*.log` on this device.
    let kept = "the notes of an editor\n";
    write_file(&home.local.join("albums/edits.log"), kept)?;
    settle_past_the_longest_debounce(ctx)?;

    fs::rename(home.cloud.join("albums"), home.cloud.join("archive"))?;
    ctx.wait_exists(
        &home.local.join("archive/edits.log"),
        Duration::from_secs(90),
    )?;
    ctx.wait_absent(&home.local.join("albums"), Duration::from_secs(90))?;
    ctx.settle(Duration::from_secs(60))?;

    ensure!(
        read_string(&home.local.join("archive/edits.log"))? == kept,
        "the file that only this device holds must go with its folder"
    );
    ensure!(
        read_string(&home.local.join("archive/second.txt"))? == "the second photo, a longer one\n",
        "a synced file must be under the new folder name"
    );
    ensure!(
        !home.cloud.join("archive/edits.log").exists(),
        "an ignored file must not reach the cloud"
    );
    Ok(())
}

fn cloud_folder_rename_leaves_no_empty_folder(ctx: &mut Ctx) -> Result<(), Failure> {
    let home = ctx.primary.clone();
    let first = start_primary(ctx)?;
    let mark = ctx.mark();
    write_file(&home.local.join("albums/first.txt"), "the first photo\n")?;
    write_file(
        &home.local.join("albums/second.txt"),
        "the second photo, a longer one\n",
    )?;
    ctx.converge_from(&mark, 2, CONVERGE_TIMEOUT)?;
    ctx.wait_exists(&home.cloud.join("albums/second.txt"), CONVERGE_TIMEOUT)?;
    ctx.settle(CONVERGE_TIMEOUT)?;

    // Another device renames the folder while Vapor does not run. No
    // event says that the old folder went away: the scan of the next
    // start finds the new name.
    ctx.stop_daemon(first)?;
    fs::rename(home.cloud.join("albums"), home.cloud.join("archive"))?;
    ctx.start_daemon()?;
    ctx.wait_exists(
        &home.local.join("archive/first.txt"),
        Duration::from_secs(90),
    )?;
    ctx.wait_exists(
        &home.local.join("archive/second.txt"),
        Duration::from_secs(90),
    )?;
    // The cloud has no `albums` any more, and the local one is empty.
    ctx.wait_absent(&home.local.join("albums"), Duration::from_secs(90))?;
    ctx.settle(Duration::from_secs(60))?;
    ensure!(
        read_string(&home.local.join("archive/first.txt"))? == "the first photo\n",
        "the file under the new folder name has another content"
    );
    Ok(())
}

fn cloud_folder_removed_and_made_again(ctx: &mut Ctx) -> Result<(), Failure> {
    let home = ctx.primary.clone();
    start_primary(ctx)?;
    let mark = ctx.mark();
    for name in ["old.txt", "part.txt", "sub/deep.txt"] {
        write_file(&home.local.join("album").join(name), name)?;
    }
    ctx.converge_from(&mark, 3, CONVERGE_TIMEOUT)?;
    ctx.wait_exists(&home.cloud.join("album/sub/deep.txt"), CONVERGE_TIMEOUT)?;
    ctx.settle(CONVERGE_TIMEOUT)?;

    // The trash of another program is not in the cloud folder. So no event names what
    // the folder held.
    let (album, trash) = (home.cloud.join("album"), ctx.sandbox.root.join("a trash"));
    fs::rename(&album, &trash)?;
    fs::create_dir(&album)?;
    fs::rename(trash.join("part.txt"), album.join("part.txt"))?;
    write_file(&album.join("new.txt"), "a new file\n")?;
    ctx.wait_exists(&home.local.join("album/new.txt"), CONVERGE_TIMEOUT)?;
    ctx.wait_absent(&home.local.join("album/old.txt"), CONVERGE_TIMEOUT)?;
    ctx.wait_absent(&home.local.join("album/sub"), CONVERGE_TIMEOUT)?;
    ctx.settle(CONVERGE_TIMEOUT)?;
    ensure!(
        read_string(&home.local.join("album/part.txt"))? == "part.txt",
        "the old file that is in the new folder left this device"
    );
    Ok(())
}

fn cloud_folder_rename_leftover_folder(ctx: &mut Ctx) -> Result<(), Failure> {
    let home = ctx.primary.clone();
    let first = start_primary(ctx)?;
    let mark = ctx.mark();
    write_file(&home.local.join("albums/first.txt"), "the first photo\n")?;
    write_file(
        &home.local.join("albums/second.txt"),
        "the second photo, a longer one\n",
    )?;
    write_file(&home.local.join("projects/app/main.txt"), "the source\n")?;
    ctx.converge_from(&mark, 3, CONVERGE_TIMEOUT)?;
    ctx.wait_exists(&home.cloud.join("albums/second.txt"), CONVERGE_TIMEOUT)?;
    ctx.wait_exists(&home.cloud.join("projects/app/main.txt"), CONVERGE_TIMEOUT)?;
    ctx.settle(CONVERGE_TIMEOUT)?;

    // While Vapor does not run: the file managers of two systems write
    // their view settings into one folder, the other folder gets a
    // build tree that an ignore rule hides, and another device moves the
    // files of both into new folders. The scan of the next start moves the
    // synced files, and each old folder is left behind.
    ctx.stop_daemon(first)?;
    write_file(&home.local.join("albums/.DS_Store"), "a view\n")?;
    write_file(&home.local.join("albums/Thumbs.db"), "thumbnails\n")?;
    write_file(&home.local.join("projects/app/.DS_Store"), "a view\n")?;
    write_file(
        &home.local.join("projects/app/node_modules/pkg/index.js"),
        "a dependency\n",
    )?;
    for (old, new, files) in [
        ("albums", "archive", &["first.txt", "second.txt"][..]),
        ("projects/app", "projects/tool", &["main.txt"]),
    ] {
        let [old, new] = [old, new].map(|name| home.cloud.join(name));
        fs::create_dir(&new)?;
        for file in files {
            fs::rename(old.join(file), new.join(file))?;
        }
        vapor_platform::fs_ops::remove_empty_folder(&old)?;
    }
    ctx.start_daemon()?;
    ctx.wait_exists(
        &home.local.join("archive/second.txt"),
        Duration::from_secs(90),
    )?;
    ctx.wait_exists(
        &home.local.join("projects/tool/main.txt"),
        Duration::from_secs(90),
    )?;
    // Nothing of the user is left in `albums`: the folder goes.
    ctx.wait_absent(&home.local.join("albums"), Duration::from_secs(90))?;
    ctx.settle(Duration::from_secs(60))?;

    let trash = ctx.cli().json(&["trash", "list", "--json"])?;
    let mut trashed: Vec<String> = trash["entries"]
        .as_array()
        .map(|entries| {
            entries
                .iter()
                .filter_map(|entry| entry["originalPath"].as_str())
                .filter_map(|path| path.rsplit(['/', '\\']).next())
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();
    trashed.sort();
    ensure!(
        trashed == [".DS_Store", "Thumbs.db"],
        "the two files of the OS are in the trash, and no synced file is: {trash}"
    );
    // The build tree is the user's: its folder stays, with everything
    // that was left in it.
    ensure!(
        read_string(&home.local.join("projects/app/node_modules/pkg/index.js"))?
            == "a dependency\n",
        "the ignored build tree was touched"
    );
    ensure!(
        read_string(&home.local.join("projects/app/.DS_Store"))? == "a view\n",
        "a folder that holds anything else must stay as it is"
    );
    ensure!(
        !home.local.join("projects/app/main.txt").exists(),
        "the synced file moved to the new folder name"
    );
    let decisions = ctx.cli().json(&["decisions", "list", "--json"])?;
    ensure!(
        decisions["decisions"].as_array().is_some_and(Vec::is_empty),
        "a leftover folder must not ask a question: {decisions}"
    );
    Ok(())
}

fn both_sides_case_rename_keeps_this_device(ctx: &mut Ctx) -> Result<(), Failure> {
    let home = ctx.primary.clone();
    let first = start_primary(ctx)?;
    let mark = ctx.mark();
    write_file(&home.local.join("draft.txt"), "chapter one\n")?;
    write_file(&home.local.join("photos/a.txt"), "the first photo\n")?;
    ctx.converge_from(&mark, 2, CONVERGE_TIMEOUT)?;
    ctx.wait_exists(&home.cloud.join("photos/a.txt"), CONVERGE_TIMEOUT)?;
    ctx.settle(CONVERGE_TIMEOUT)?;

    // Each side gives the file and the folder another spelling before
    // either syncs. No time decides: in two-way the spelling of this
    // device has priority.
    ctx.stop_daemon(first)?;
    fs::rename(home.local.join("draft.txt"), home.local.join("DRAFT.txt"))?;
    fs::rename(home.local.join("photos"), home.local.join("PHOTOS"))?;
    fs::rename(home.cloud.join("draft.txt"), home.cloud.join("Draft.txt"))?;
    fs::rename(home.cloud.join("photos"), home.cloud.join("Photos"))?;
    ctx.start_daemon()?;
    let cloud = home.cloud.clone();
    ctx.wait_until(
        Duration::from_secs(90),
        "the cloud folder spells the names as this device does",
        || stored_names(&cloud) == ["DRAFT.txt", "PHOTOS"],
    )?;
    ctx.settle(Duration::from_secs(60))?;

    ensure!(
        stored_names(&home.local) == ["DRAFT.txt", "PHOTOS"],
        "this device must keep its spelling: {:?}",
        stored_names(&home.local)
    );
    ensure!(
        stored_names(&home.cloud) == ["DRAFT.txt", "PHOTOS"],
        "the cloud must take the spelling of this device: {:?}",
        stored_names(&home.cloud)
    );
    ensure!(
        read_string(&home.cloud.join("DRAFT.txt"))? == "chapter one\n"
            && read_string(&home.cloud.join("PHOTOS/a.txt"))? == "the first photo\n",
        "payload intact"
    );
    ensure_nothing_but_a_rename(ctx)
}

fn cloud_rename_meets_a_respelled_folder(ctx: &mut Ctx) -> Result<(), Failure> {
    let home = ctx.primary.clone();
    start_primary(ctx)?;
    let mark = ctx.mark();
    write_file(&home.local.join("Photos/a.txt"), "the first photo\n")?;
    write_file(&home.local.join("Photos/2026/b.txt"), "the second photo\n")?;
    ctx.converge_from(&mark, 2, CONVERGE_TIMEOUT)?;
    ctx.wait_exists(&home.cloud.join("Photos/2026/b.txt"), CONVERGE_TIMEOUT)?;
    settle_past_the_longest_debounce(ctx)?;
    let folder = inode_of(&home.cloud.join("Photos"))?;

    // Vapor is paused, so the rename in the cloud reaches the daemon
    // after the changes of this device and before it syncs them.
    ctx.cli().pause()?;
    fs::rename(home.cloud.join("Photos"), home.cloud.join("Pictures"))?;
    let local = home.local.clone();
    wait::hold_for(
        Duration::from_secs(6),
        "a paused Vapor leaves the folder of this device under its name",
        || stored_names(&local) == ["Photos"],
    )?;
    // A copy as a file manager makes it: the files keep their times, so
    // the copy holds what the index rows of the folder describe.
    for name in ["a.txt", "2026/b.txt"] {
        let source = home.local.join("Photos").join(name);
        let copy = home.local.join("Photos copy").join(name);
        fs::create_dir_all(copy.parent().expect("a file in a folder"))?;
        fs::copy(&source, &copy)?;
        let modified = fs::metadata(&source)?.modified()?;
        fs::File::options()
            .write(true)
            .open(&copy)?
            .set_modified(modified)?;
    }
    fs::rename(home.local.join("Photos"), home.local.join("photos"))?;
    let edit = "the first photo, edited on this device\n";
    write_file(&home.local.join("photos/a.txt"), edit)?;
    ctx.cli().resume()?;

    let cloud = home.cloud.clone();
    ctx.wait_until(
        Duration::from_secs(90),
        "the cloud folder holds the folder of this device and its copy",
        || stored_names(&cloud) == ["Photos copy", "photos"],
    )?;
    ctx.settle(Duration::from_secs(60))?;

    ensure!(
        stored_names(&home.local) == ["Photos copy", "photos"],
        "this device must keep its folder and its copy: {:?}",
        stored_names(&home.local)
    );
    ensure!(
        inode_of(&home.cloud.join("photos"))? == folder,
        "the cloud folder must be the same one moved to the spelling of this device, not the copy"
    );
    ensure!(
        read_string(&home.cloud.join("photos/a.txt"))? == edit
            && read_string(&home.cloud.join("photos/2026/b.txt"))? == "the second photo\n",
        "the edit must reach the cloud in the folder of this device"
    );
    ensure!(
        read_string(&home.cloud.join("Photos copy/a.txt"))? == "the first photo\n"
            && read_string(&home.cloud.join("Photos copy/2026/b.txt"))? == "the second photo\n",
        "the copy must reach the cloud as it is on this device"
    );
    ensure_nothing_but_a_rename(ctx)
}

fn respelling_into_a_hidden_spelling_is_a_removal(ctx: &mut Ctx) -> Result<(), Failure> {
    // The spelling that syncs, and the one that a rule hides.
    const FOLDERS: [(&str, &str); 2] = [("Archive", "archive"), ("CAF\u{c9}", "Caf\u{e9}")];
    let home = ctx.primary.clone();
    start_primary(ctx)?;
    let mark = ctx.mark();
    write_file(&home.local.join(".vaporignore"), "[!A-Z]rchive/\nCafe*/\n")?;
    for (synced, _) in FOLDERS {
        let here = home.local.join(synced);
        write_file(&here.join("a.txt"), "the first page\n")?;
        write_file(&here.join("b.txt"), "the second page\n")?;
        write_file(&here.join("old/d.txt"), "an old page\n")?;
    }
    ctx.converge_from(&mark, 7, CONVERGE_TIMEOUT)?;
    for (synced, _) in FOLDERS {
        ctx.wait_exists(&home.cloud.join(synced).join("b.txt"), CONVERGE_TIMEOUT)?;
        ctx.wait_exists(&home.cloud.join(synced).join("old/d.txt"), CONVERGE_TIMEOUT)?;
    }
    settle_past_the_longest_debounce(ctx)?;

    // Vapor is paused, so the changes in the cloud reach the daemon with
    // the new spelling, before it syncs either.
    ctx.cli().pause()?;
    let changed = "the second page, changed in the cloud\n";
    for (synced, hidden) in FOLDERS {
        let there = home.cloud.join(synced);
        write_file(&there.join("b.txt"), changed)?;
        write_file(&there.join("c.txt"), "a page of the cloud\n")?;
        // The new spelling is a name that the rule hides: the folder stays
        // here, out of sync, and the oracle leaves it out. The two files
        // that the index cannot vouch for stay in the cloud, under the name
        // that the hidden folder holds on this device: the oracle leaves
        // them out too, and the checks below name each file.
        ctx.oracle_ignore(&format!("{synced}/"));
        ctx.oracle_ignore(&format!("{hidden}/"));
        // The removal of the changed file is refused, and the user hears
        // it: the deletion of this device did not win.
        ctx.allow_warning(&format!(
            "Remote changed since last sync; preserving it over a local deletion. path={}",
            home.local.join(synced).join("b.txt").display()
        ));
        fs::rename(home.local.join(synced), home.local.join(hidden))?;
    }
    ctx.cli().resume()?;
    let cloud = home.cloud.clone();
    ctx.wait_until(
        Duration::from_secs(90),
        "the files that the index vouches for leave the cloud folders",
        || {
            FOLDERS.iter().all(|(synced, _)| {
                let there = cloud.join(synced);
                !there.join("a.txt").exists() && !there.join("old/d.txt").exists()
            })
        },
    )?;
    ctx.settle(Duration::from_secs(60))?;

    let in_the_cloud_trash = |name: &str| {
        fs::read_dir(home.cloud.join(".vapor/cloud-trash"))
            .map(|days| days.flatten().any(|day| day.path().join(name).is_file()))
            .unwrap_or(false)
    };
    for (synced, hidden) in FOLDERS {
        let (here, there) = (home.local.join(hidden), home.cloud.join(synced));
        ensure!(
            fs::read_to_string(there.join("b.txt")).ok().as_deref() == Some(changed),
            "the file that changed in the cloud must stay there with its change: {:?}",
            stored_names(&there)
        );
        ensure!(
            stored_names(&home.cloud).iter().any(|name| name == synced)
                && stored_names(&there) == ["b.txt", "c.txt"],
            "the cloud must keep the two files that the index cannot vouch for, and no folder that holds neither: {:?}",
            stored_names(&there)
        );
        ensure!(
            stored_names(&home.local).iter().any(|name| name == hidden),
            "the folder must stay on this device under its new spelling: {:?}",
            stored_names(&home.local)
        );
        ensure!(
            stored_names(&here) == ["a.txt", "b.txt", "old"]
                && read_string(&here.join("a.txt"))? == "the first page\n"
                && read_string(&here.join("b.txt"))? == "the second page\n"
                && read_string(&here.join("old/d.txt"))? == "an old page\n",
            "the files must stay on this device as they are, and nothing comes down into them: {:?}",
            stored_names(&here)
        );
        ensure!(
            in_the_cloud_trash(&format!("{synced}/a.txt"))
                && in_the_cloud_trash(&format!("{synced}/old/d.txt"))
                && !in_the_cloud_trash(&format!("{synced}/b.txt"))
                && !in_the_cloud_trash(&format!("{synced}/c.txt")),
            "only the files that the index vouches for leave the cloud folder for its trash"
        );
    }
    ensure!(
        stored_names(&home.cloud).len() == 2 && stored_names(&home.local).len() == 2,
        "no other folder comes on either side: {:?} and {:?}",
        stored_names(&home.cloud),
        stored_names(&home.local)
    );
    let trash = ctx.cli().json(&["trash", "list", "--json"])?;
    ensure!(
        trash["entries"]
            .as_array()
            .is_some_and(|entries| entries.iter().all(|entry| entry["location"] == "cloud")),
        "nothing goes to the trash of this device: {trash}"
    );
    Ok(())
}

fn both_sides_rename_to_a_hidden_name(ctx: &mut Ctx) -> Result<(), Failure> {
    let home = ctx.primary.clone();
    start_primary(ctx)?;
    let mark = ctx.mark();
    write_file(&home.local.join(".vaporignore"), "drafts/\n")?;
    write_file(&home.local.join("Photos/a.txt"), "the first photo\n")?;
    write_file(&home.local.join("Photos/b.txt"), "the second photo\n")?;
    ctx.converge_from(&mark, 3, CONVERGE_TIMEOUT)?;
    ctx.wait_exists(&home.cloud.join("Photos/b.txt"), CONVERGE_TIMEOUT)?;
    settle_past_the_longest_debounce(ctx)?;

    // Vapor is paused, so the rename in the cloud reaches the daemon
    // with the rename of this device, before it syncs either.
    ctx.cli().pause()?;
    fs::rename(home.cloud.join("Photos"), home.cloud.join("Pictures"))?;
    let local = home.local.clone();
    wait::hold_for(
        Duration::from_secs(6),
        "a paused Vapor leaves the folder of this device under its name",
        || stored_names(&local) == ["Photos"],
    )?;
    // The name of this device is one that the rule hides: the folder
    // stays here, out of sync, and the oracle leaves it out.
    ctx.oracle_ignore("drafts/");
    fs::rename(home.local.join("Photos"), home.local.join("drafts"))?;
    ctx.cli().resume()?;

    ctx.wait_until(
        Duration::from_secs(90),
        "this device holds the folder of the cloud next to its own",
        || stored_names(&local) == ["Pictures", "drafts"],
    )?;
    ctx.settle(Duration::from_secs(60))?;

    ensure!(
        stored_names(&home.cloud) == ["Pictures"],
        "the cloud must keep its name, and hold nothing under the hidden name: {:?}",
        stored_names(&home.cloud)
    );
    for root in [&home.cloud, &home.local] {
        ensure!(
            read_string(&root.join("Pictures/a.txt"))? == "the first photo\n"
                && read_string(&root.join("Pictures/b.txt"))? == "the second photo\n",
            "the folder of the cloud must hold its files on both sides"
        );
    }
    ensure!(
        read_string(&home.local.join("drafts/a.txt"))? == "the first photo\n"
            && read_string(&home.local.join("drafts/b.txt"))? == "the second photo\n",
        "the folder of this device must stay as it is"
    );
    let log = fs::read_to_string(home.daemon_log()).unwrap_or_default();
    ensure!(
        log.contains("reason=an ignore rule hides the name that this device gave the entry"),
        "the move of the cloud must meet the name that the rule hides, and work file by file"
    );
    let trash = ctx.cli().json(&["trash", "list", "--json"])?;
    ensure!(
        trash["entries"].as_array().is_some_and(Vec::is_empty),
        "nothing goes to the trash of this device: {trash}"
    );
    ensure!(
        fs::read_dir(home.cloud.join(".vapor/cloud-trash"))
            .map(|mut days| days.next().is_none())
            .unwrap_or(true),
        "nothing goes to the trash of the cloud folder"
    );
    Ok(())
}

fn cloud_rename_meets_a_folder_moved_here(ctx: &mut Ctx) -> Result<(), Failure> {
    let home = ctx.primary.clone();
    start_primary(ctx)?;
    let mark = ctx.mark();
    write_file(&home.local.join("Photos/a.txt"), "the first photo\n")?;
    write_file(&home.local.join("Photos/2026/b.txt"), "the second photo\n")?;
    ctx.converge_from(&mark, 2, CONVERGE_TIMEOUT)?;
    ctx.wait_exists(&home.cloud.join("Photos/2026/b.txt"), CONVERGE_TIMEOUT)?;
    settle_past_the_longest_debounce(ctx)?;
    let folder = inode_of(&home.cloud.join("Photos"))?;
    let file = inode_of(&home.cloud.join("Photos/a.txt"))?;

    // Vapor is paused, so both changes are in its hands before it syncs
    // either: the move of this device in its queue, the rename of the
    // cloud in the changes feed.
    ctx.cli().pause()?;
    fs::rename(home.cloud.join("Photos"), home.cloud.join("Pictures"))?;
    fs::create_dir(home.local.join("Albums"))?;
    fs::rename(home.local.join("Photos"), home.local.join("Albums/Pics"))?;
    let local = home.local.clone();
    wait::hold_for(
        Duration::from_secs(10),
        "a paused Vapor leaves the folder of this device where it is",
        || stored_names(&local) == ["Albums"],
    )?;
    ctx.cli().resume()?;

    let cloud = home.cloud.clone();
    ctx.wait_until(
        Duration::from_secs(90),
        "the cloud folder holds the folder at the place of this device",
        || stored_names(&cloud) == ["Albums"],
    )?;
    ctx.settle(Duration::from_secs(60))?;

    ensure!(
        stored_names(&home.local) == ["Albums"]
            && stored_names(&home.local.join("Albums")) == ["Pics"],
        "this device must keep its folder where it moved it: {:?}",
        stored_names(&home.local)
    );
    ensure!(
        stored_names(&home.cloud.join("Albums")) == ["Pics"],
        "the cloud must hold one folder: {:?}",
        stored_names(&home.cloud.join("Albums"))
    );
    ensure!(
        inode_of(&home.cloud.join("Albums/Pics"))? == folder,
        "the cloud folder must be the same one moved to the place of this device, not a new one"
    );
    ensure!(
        inode_of(&home.cloud.join("Albums/Pics/a.txt"))? == file,
        "a file of the folder must not be sent again"
    );
    ensure!(
        read_string(&home.cloud.join("Albums/Pics/a.txt"))? == "the first photo\n"
            && read_string(&home.cloud.join("Albums/Pics/2026/b.txt"))? == "the second photo\n",
        "the files must be in the folder at the place of this device"
    );
    ensure_nothing_but_a_rename(ctx)
}

fn two_folders_that_each_need_the_other_one_first(ctx: &mut Ctx) -> Result<(), Failure> {
    let home = ctx.primary.clone();
    start_primary(ctx)?;
    let mark = ctx.mark();
    // Both folders hold a file of one name, so a mix of the two shows.
    for file in ["in/a.txt", "in/deep/b.txt", "pics/a.txt", "pics/c.txt"] {
        write_file(&home.local.join(file), format!("the first {file}\n"))?;
    }
    ctx.converge_from(&mark, 4, CONVERGE_TIMEOUT)?;
    settle_past_the_longest_debounce(ctx)?;
    // Another device moves `in` into `pics`, and this device follows.
    fs::rename(home.cloud.join("in"), home.cloud.join("pics/in"))?;
    ctx.wait_exists(&home.local.join("pics/in/deep/b.txt"), CONVERGE_TIMEOUT)?;
    ctx.wait_absent(&home.local.join("in"), CONVERGE_TIMEOUT)?;
    settle_past_the_longest_debounce(ctx)?;

    // Vapor is paused, so it knows neither change when the other one is
    // made: the cloud has `in` at its old place again, and `pics` takes
    // that name here. The work of this device can begin before the feed of the
    // cloud folder says so. Then `in/a.txt` is another file on each side, and
    // both versions stay.
    ctx.allow_warning("Resolved concurrent divergence by keeping both versions");
    ctx.cli().pause()?;
    ctx.cli().wait_run_state("paused", CONVERGE_TIMEOUT)?;
    fs::rename(home.cloud.join("pics/in"), home.cloud.join("in"))?;
    fs::rename(home.local.join("pics"), home.local.join("in"))?;
    let local = home.local.clone();
    wait::hold_for(
        Duration::from_secs(10),
        "a paused Vapor leaves the two folders of this device where they are",
        || stored_names(&local) == ["in"],
    )?;
    ctx.cli().resume()?;

    let cloud = home.cloud.clone();
    ctx.wait_until(
        Duration::from_secs(90),
        "the cloud has the files at the places of this device, and nothing under the old name",
        || {
            stored_names(&cloud) == ["in"]
                && ["in/in/a.txt", "in/in/deep/b.txt", "in/c.txt"]
                    .iter()
                    .all(|file| cloud.join(file).is_file())
        },
    )?;
    ctx.settle(Duration::from_secs(60))?;

    for root in [&home.cloud, &home.local] {
        for (now_at, written_as) in [
            ("in/in/a.txt", "in/a.txt"),
            ("in/in/deep/b.txt", "in/deep/b.txt"),
            ("in/c.txt", "pics/c.txt"),
        ] {
            ensure!(
                read_string(&root.join(now_at))? == format!("the first {written_as}\n"),
                "{now_at} does not hold what {written_as} held"
            );
        }
        ensure!(
            tree_contains_content(root, b"the first pics/a.txt\n"),
            "what pics/a.txt held is lost"
        );
    }
    Ok(())
}

fn cloud_rename_is_a_move(ctx: &mut Ctx) -> Result<(), Failure> {
    let home = ctx.primary.clone();
    start_primary(ctx)?;
    let local = home.local.join("footage.raw");
    let mark = ctx.mark();
    fs::write(&local, large_payload())?;
    ctx.converge_from(&mark, 1, Duration::from_secs(60))?;
    ctx.wait_exists(&home.cloud.join("footage.raw"), CONVERGE_TIMEOUT)?;
    settle_past_the_longest_debounce(ctx)?;
    let local_inode = inode_of(&local)?;

    let cloud_after = home.cloud.join("2026/footage-renamed.raw");
    fs::create_dir_all(cloud_after.parent().unwrap())?;
    fs::rename(home.cloud.join("footage.raw"), &cloud_after)?;
    let local_after = home.local.join("2026/footage-renamed.raw");
    ctx.wait_exists(&local_after, Duration::from_secs(90))?;
    ctx.wait_absent(&local, Duration::from_secs(60))?;
    ctx.settle(Duration::from_secs(60))?;
    ensure!(
        inode_of(&local_after)? == local_inode,
        "the local file must be the same one renamed, not a download"
    );
    let trash = ctx.cli().json(&["trash", "list", "--json"])?;
    ensure!(
        trash["entries"].as_array().is_some_and(Vec::is_empty),
        "a rename must not leave the old name in the trash: {trash}"
    );
    let log = fs::read_to_string(home.daemon_log()).unwrap_or_default();
    ensure!(
        log.contains("Renamed the local file instead of downloading"),
        "the daemon log must record the move"
    );
    Ok(())
}

fn disk_mounted_inside_the_local_root(ctx: &mut Ctx) -> Result<(), Failure> {
    let home = ctx.primary.clone();
    start_primary(ctx)?;
    let cli = ctx.cli();
    let folder = home.local.join("disk");
    let kept = folder.join("kept.txt");
    let cloud_kept = home.cloud.join("disk/kept.txt");
    let mark = ctx.mark();
    write_file(&kept, "synced before the disk came\n")?;
    ctx.converge_from(&mark, 1, CONVERGE_TIMEOUT)?;
    ctx.wait_exists(&cloud_kept, CONVERGE_TIMEOUT)?;
    ctx.settle(CONVERGE_TIMEOUT)?;

    // A disk is mounted at the folder. The synced file is out of sight
    // and the files of the disk are there.
    let mut image = DiskImage::create_at(
        &ctx.sandbox.root.join("inside.dmg"),
        &folder,
        "inside",
        16,
        ImageFs::Apfs,
    )?;
    ensure!(!kept.exists(), "the mount did not cover the folder");
    for index in 0..6 {
        write_file(&folder.join(format!("of-the-disk-{index}.txt")), "disk\n")?;
    }
    // A scan of everything: on a build that syncs through the mount it
    // sends the six files, and reads the hidden file as deleted here.
    cli.ok(&["reconcile"])?;
    ctx.settle(CONVERGE_TIMEOUT)?;
    write_file(&home.cloud.join("disk/from-the-cloud.txt"), "cloud\n")?;
    cli.ok(&["reconcile"])?;
    ctx.settle(CONVERGE_TIMEOUT)?;
    ensure!(
        cloud_kept.is_file(),
        "the file that the disk hides was removed from the cloud"
    );
    ensure!(
        !home.cloud.join("disk/of-the-disk-0.txt").exists(),
        "a file of the disk was sent to the cloud"
    );
    ensure!(
        !folder.join("from-the-cloud.txt").exists(),
        "a cloud file was written onto the disk"
    );

    // The disk leaves, and no event says so. Nothing is deleted, and
    // the folder syncs again.
    image.detach()?;
    ensure!(kept.is_file(), "the folder under the mount is back");
    cli.ok(&["reconcile"])?;
    ctx.wait_exists(&folder.join("from-the-cloud.txt"), CONVERGE_TIMEOUT)?;
    ctx.settle(CONVERGE_TIMEOUT)?;
    ensure!(
        cloud_kept.is_file(),
        "the absence of the disk deleted a file"
    );
    ensure!(
        read_string(&kept)? == "synced before the disk came\n",
        "the synced file changed"
    );
    Ok(())
}

fn disk_mounted_inside_the_cloud_folder(ctx: &mut Ctx) -> Result<(), Failure> {
    let home = ctx.primary.clone();
    start_primary(ctx)?;
    let cli = ctx.cli();
    let kept = home.local.join("docs/kept.txt");
    let deep = home.local.join("docs/sub/deep.txt");
    let cloud_docs = home.cloud.join("docs");
    let mark = ctx.mark();
    write_file(&kept, "synced before the disk came\n")?;
    write_file(&deep, "a file in a folder under it\n")?;
    ctx.converge_from(&mark, 2, CONVERGE_TIMEOUT)?;
    ctx.wait_exists(&cloud_docs.join("sub/deep.txt"), CONVERGE_TIMEOUT)?;
    ctx.settle(CONVERGE_TIMEOUT)?;

    // A disk at a folder of the cloud folder that held nothing, with
    // files of its own.
    let shared = home.cloud.join("shared-disk");
    let mut at_empty_folder = DiskImage::create_at(
        &ctx.sandbox.root.join("cloud-empty.dmg"),
        &shared,
        "shared",
        16,
        ImageFs::Apfs,
    )?;
    for index in 0..4 {
        write_file(&shared.join(format!("of-the-disk-{index}.txt")), "disk\n")?;
    }
    // A disk over the synced folder. The synced files are out of sight
    // in the cloud, and the files of the disk are there.
    let mut over_synced_files = DiskImage::create_at(
        &ctx.sandbox.root.join("cloud-over.dmg"),
        &cloud_docs,
        "over",
        16,
        ImageFs::Apfs,
    )?;
    ensure!(
        !cloud_docs.join("kept.txt").exists(),
        "the mount did not cover the cloud folder"
    );
    write_file(&cloud_docs.join("of-the-disk.txt"), "disk\n")?;
    // A file of the disk with the name of a synced file that the disk
    // hides.
    write_file(&cloud_docs.join("kept.txt"), "a file of the disk\n")?;

    // A scan of everything. On a build that lists the mount point as a
    // folder, the scan fails at that folder and is tried again without
    // end.
    cli.ok(&["reconcile"])?;
    ctx.settle(CONVERGE_TIMEOUT)?;
    // The file of the disk goes: that is no removal of the synced file
    // of the same name. Then this device changes files whose cloud
    // copies are out of sight.
    fs::remove_file(cloud_docs.join("kept.txt"))?;
    write_file(&kept, "edited while the disk hid the cloud copy\n")?;
    write_file(&home.local.join("docs/new.txt"), "new on this device\n")?;
    cli.ok(&["reconcile"])?;
    ctx.settle(CONVERGE_TIMEOUT)?;
    ensure!(
        kept.is_file() && deep.is_file(),
        "a file that the disk hides in the cloud was removed from this device"
    );
    ensure!(
        !home.local.join("docs/of-the-disk.txt").exists()
            && !home.local.join("shared-disk").exists(),
        "a file of a disk came down to this device"
    );
    ensure!(
        stored_names(&cloud_docs)
            .iter()
            .filter(|name| !name.starts_with('.'))
            .eq(["of-the-disk.txt"].iter()),
        "a file of this device was written onto the disk: {:?}",
        stored_names(&cloud_docs)
    );
    let trash = cli.json(&["trash", "list", "--json"])?;
    ensure!(
        trash["entries"].as_array().is_some_and(Vec::is_empty),
        "a file went to the trash while the disk was there: {trash}"
    );

    // The disk over the folder leaves. Nothing is deleted, the edit
    // goes up, and the new file goes up.
    over_synced_files.detach()?;
    // The daemon may send the edit as soon as it sees the disk leave,
    // so a file that nothing writes shows that the folder is back.
    ensure!(
        read_string(&cloud_docs.join("sub/deep.txt"))? == "a file in a folder under it\n",
        "the cloud folder under the mount is not back"
    );
    cli.ok(&["reconcile"])?;
    ctx.wait_same_content(&kept, &cloud_docs.join("kept.txt"), CONVERGE_TIMEOUT)?;
    ctx.wait_exists(&cloud_docs.join("new.txt"), CONVERGE_TIMEOUT)?;
    ctx.settle(CONVERGE_TIMEOUT)?;
    ensure!(
        read_string(&cloud_docs.join("kept.txt"))? == "edited while the disk hid the cloud copy\n",
        "the edit of this device did not reach the cloud"
    );
    ensure!(
        deep.is_file() && cloud_docs.join("sub/deep.txt").is_file(),
        "the absence of the disk deleted a file"
    );
    ensure!(
        !conflict_copy_exists(&home.local.join("docs"), "kept")
            && !conflict_copy_exists(&cloud_docs, "kept"),
        "the edit became a conflict copy"
    );
    let trash = cli.json(&["trash", "list", "--json"])?;
    ensure!(
        trash["entries"].as_array().is_some_and(Vec::is_empty)
            && !home.cloud.join(".vapor/cloud-trash").exists(),
        "a file went to a trash: {trash}"
    );

    // A folder of this device goes while a disk is mounted two folders
    // down in its cloud folder, over a synced file. The file next to
    // the mount point leaves the cloud, and the folders on the way to
    // the disk stay. A removal that named those folders again would
    // have no end, and the queue would not drain.
    let above_a_disk = home.local.join("parent/sub/synced.txt");
    let cloud_above_a_disk = home.cloud.join("parent/sub/synced.txt");
    let deep = home.cloud.join("parent/sub/disk");
    let mark = ctx.mark();
    write_file(&above_a_disk, "in a folder above a disk\n")?;
    write_file(
        &home.local.join("parent/sub/disk/hidden.txt"),
        "synced, then under the disk\n",
    )?;
    ctx.converge_from(&mark, 2, CONVERGE_TIMEOUT)?;
    ctx.wait_exists(&deep.join("hidden.txt"), CONVERGE_TIMEOUT)?;
    ctx.settle(CONVERGE_TIMEOUT)?;
    let mut two_folders_down = DiskImage::create_at(
        &ctx.sandbox.root.join("cloud-deep.dmg"),
        &deep,
        "deep",
        16,
        ImageFs::Apfs,
    )?;
    ensure!(
        !deep.join("hidden.txt").exists(),
        "the mount two folders down did not cover the cloud folder"
    );
    write_file(&deep.join("of-the-disk.txt"), "disk\n")?;
    fs::remove_dir_all(home.local.join("parent"))?;
    ctx.wait_absent(&cloud_above_a_disk, CONVERGE_TIMEOUT)?;
    ctx.settle(CONVERGE_TIMEOUT)?;
    // A scan after the removal asks for it no second time. The folders
    // on the way to the disk are still in the cloud, and the index
    // still holds the file that the disk hides: the walk must not read
    // that as a folder to remove again.
    let removals_of_the_folder = || -> Result<usize, Failure> {
        Ok(fs::read_to_string(home.daemon_log())?
            .lines()
            .filter(|line| line.contains("Removed from the cloud") && line.contains("/parent"))
            .count())
    };
    let before_the_scan = removals_of_the_folder()?;
    cli.ok(&["reconcile"])?;
    ctx.settle(CONVERGE_TIMEOUT)?;
    ensure!(
        removals_of_the_folder()? == before_the_scan,
        "a scan removed the cloud folder above the disk again"
    );
    ensure!(
        home.cloud.join("parent/sub").is_dir(),
        "a folder on the way to the disk left the cloud"
    );
    ensure!(
        deep.join("of-the-disk.txt").is_file(),
        "a file of the disk two folders down was removed"
    );
    ensure!(
        !home.local.join("parent/sub/disk").exists(),
        "the disk two folders down came to this device"
    );
    // The disk leaves. The file that it hid is in sight again, and the
    // removal of the folder on this device reaches it now.
    two_folders_down.detach()?;
    cli.ok(&["reconcile"])?;
    ctx.wait_absent(&deep.join("hidden.txt"), CONVERGE_TIMEOUT)?;
    ctx.settle(CONVERGE_TIMEOUT)?;

    // The trees are compared with no disk in them.
    at_empty_folder.detach()?;
    ctx.settle(CONVERGE_TIMEOUT)?;
    Ok(())
}

fn cloud_rename_of_a_folder_under_a_disk(ctx: &mut Ctx) -> Result<(), Failure> {
    let home = ctx.primary.clone();
    start_primary(ctx)?;
    let cli = ctx.cli();
    let albums = home.local.join("albums");
    let mark = ctx.mark();
    write_file(&albums.join("first.txt"), "the first photo\n")?;
    write_file(
        &albums.join("more/second.txt"),
        "the second photo, a longer one\n",
    )?;
    ctx.converge_from(&mark, 2, CONVERGE_TIMEOUT)?;
    ctx.wait_exists(&home.cloud.join("albums/more/second.txt"), CONVERGE_TIMEOUT)?;
    ctx.settle(CONVERGE_TIMEOUT)?;

    // A disk is mounted at the folder on this device, with a file of
    // its own. The synced files are out of sight here.
    let mut image = DiskImage::create_at(
        &ctx.sandbox.root.join("albums.dmg"),
        &albums,
        "albums",
        16,
        ImageFs::Apfs,
    )?;
    ensure!(
        !albums.join("first.txt").exists(),
        "the mount did not cover the folder"
    );
    write_file(&albums.join("of-the-disk.txt"), "disk\n")?;
    cli.ok(&["reconcile"])?;
    ctx.settle(CONVERGE_TIMEOUT)?;
    let on_the_disk = || {
        let mut names: Vec<String> = stored_names(&albums)
            .into_iter()
            .filter(|name| !name.starts_with('.'))
            .collect();
        names.sort();
        names
    };
    ensure!(
        on_the_disk() == ["of-the-disk.txt"],
        "the disk holds more than its own file: {:?}",
        on_the_disk()
    );

    // Another device gives the folder another name in the cloud.
    fs::rename(home.cloud.join("albums"), home.cloud.join("archive"))?;
    ctx.wait_exists(&home.local.join("archive/first.txt"), CONVERGE_TIMEOUT)?;
    ctx.wait_exists(
        &home.local.join("archive/more/second.txt"),
        CONVERGE_TIMEOUT,
    )?;
    cli.ok(&["reconcile"])?;
    ctx.settle(CONVERGE_TIMEOUT)?;
    ensure!(
        read_string(&home.local.join("archive/first.txt"))? == "the first photo\n",
        "the file under the new folder name has another content"
    );
    ensure!(
        on_the_disk() == ["of-the-disk.txt"]
            && read_string(&albums.join("of-the-disk.txt"))? == "disk\n",
        "the rename in the cloud changed the disk: {:?}",
        on_the_disk()
    );
    ensure!(
        !home.cloud.join("albums").exists() && !home.cloud.join("archive/of-the-disk.txt").exists(),
        "a file of the disk reached the cloud"
    );
    let trash = cli.json(&["trash", "list", "--json"])?;
    ensure!(
        trash["entries"].as_array().is_some_and(Vec::is_empty),
        "a file went to the trash while the disk was there: {trash}"
    );

    // The disk leaves. The copies under the old name are back in
    // sight. The cloud has no folder of that name any more, and each
    // copy is what was synced: they go to the trash, and the files
    // under the new name stay on both sides.
    image.detach()?;
    // The daemon sees the copies when the volume leaves, which can be
    // before `hdiutil` returns: a copy is at its place or in the trash.
    let first = albums.join("first.txt");
    let in_the_trash = || -> Result<bool, Failure> {
        let trash = cli.json(&["trash", "list", "--location", "device", "--json"])?;
        Ok(trash["entries"].as_array().is_some_and(|entries| {
            entries.iter().any(|entry| {
                entry["originalPath"]
                    .as_str()
                    .is_some_and(|path| std::path::Path::new(path).ends_with("albums/first.txt"))
            })
        }))
    };
    ensure!(
        first.is_file() || in_the_trash()?,
        "the folder under the mount is not back"
    );
    cli.ok(&["reconcile"])?;
    ctx.wait_absent(&albums.join("first.txt"), CONVERGE_TIMEOUT)?;
    ctx.wait_absent(&albums.join("more/second.txt"), CONVERGE_TIMEOUT)?;
    ctx.settle(CONVERGE_TIMEOUT)?;
    for (path, content) in [
        ("archive/first.txt", "the first photo\n"),
        (
            "archive/more/second.txt",
            "the second photo, a longer one\n",
        ),
    ] {
        ensure!(
            read_string(&home.local.join(path))? == content
                && read_string(&home.cloud.join(path))? == content,
            "{path} is not on both sides as it was synced"
        );
    }
    let trash = cli.json(&["trash", "list", "--json"])?;
    let trashed = trash["entries"].as_array().map_or(0, Vec::len);
    ensure!(
        trashed == 2,
        "the two copies under the old name are in the trash, and nothing else: {trash}"
    );
    Ok(())
}

fn cloud_folder_on_a_disk_keeps_deleted_files(ctx: &mut Ctx) -> Result<(), Failure> {
    let home = ctx.primary.clone();
    start_primary(ctx)?;
    let cli = ctx.cli();
    let local = home.local.join("docs/doomed.txt");
    let cloud = home.cloud.join("docs/doomed.txt");
    let mark = ctx.mark();
    write_file(&local, "deleted on this device\n")?;
    ctx.converge_from(&mark, 1, CONVERGE_TIMEOUT)?;
    ctx.wait_exists(&cloud, CONVERGE_TIMEOUT)?;
    ctx.settle(CONVERGE_TIMEOUT)?;

    fs::remove_file(&local)?;
    ctx.wait_absent(&cloud, CONVERGE_TIMEOUT)?;
    ctx.settle(CONVERGE_TIMEOUT)?;
    // Under a folder for the day (`2026-11-29`, in UTC), at the path
    // that the file had: the user finds it by the day and the name.
    let trash = home.cloud.join(".vapor/cloud-trash");
    let kept = || {
        fs::read_dir(&trash)
            .into_iter()
            .flatten()
            .flatten()
            .filter(|day| {
                let name = day.file_name().to_string_lossy().into_owned();
                name.len() == 10
                    && name.bytes().enumerate().all(|(index, byte)| match index {
                        4 | 7 => byte == b'-',
                        _ => byte.is_ascii_digit(),
                    })
            })
            .any(|day| {
                fs::read(day.path().join("docs/doomed.txt"))
                    .is_ok_and(|bytes| bytes == b"deleted on this device\n")
            })
    };
    ensure!(
        kept(),
        "the deleted file is not in the trash of the cloud folder, under its day and its path"
    );

    // The trash is Vapor's own: it is no content of the cloud folder.
    cli.ok(&["reconcile"])?;
    ctx.settle(CONVERGE_TIMEOUT)?;
    ensure!(
        !home.local.join(".vapor").exists(),
        "the trash of the cloud folder came down to the device"
    );
    ensure!(!local.exists(), "the scan brought the deleted file back");
    ensure!(kept(), "the scan removed the file from the trash");
    Ok(())
}

fn cloud_trash_of_a_disabled_profile_ages_out(ctx: &mut Ctx) -> Result<(), Failure> {
    let home = ctx.primary.clone();
    let user_home = home
        .user_home
        .clone()
        .ok_or_else(|| Failure::new("the sandbox gives the daemon no home directory"))?;
    let alpha_local = ctx.sandbox.root.join("alpha-local");
    let alpha_cloud = ctx.sandbox.root.join("alpha-cloud");
    let beta_local = ctx.sandbox.root.join("beta-local");
    // Written with `~`, as a user can write it in vapor.json.
    let beta_cloud = user_home.join("beta-cloud");
    let profiles = serde_json::json!([
        {
            "id": "alpha",
            "enabled": true,
            "localRoot": alpha_local.to_string_lossy(),
            "cloudRoot": alpha_cloud.to_string_lossy(),
        },
        {
            "id": "beta",
            "enabled": true,
            "localRoot": beta_local.to_string_lossy(),
            "cloudRoot": "~/beta-cloud",
        }
    ]);
    let cli = ctx.cli();
    cli.config_set("profiles", &profiles.to_string())?;
    let daemon = ctx.start_daemon()?;
    let runs = |id: &str| {
        cli.status().is_some_and(|status| {
            status
                .profiles
                .iter()
                .any(|profile| profile.id == id && profile.run.state == "running")
        })
    };
    ctx.wait_until(CONVERGE_TIMEOUT, "beta to run", || runs("beta"))?;
    write_file(&beta_local.join("b1.txt"), "beta one\n")?;
    ctx.wait_exists(&beta_cloud.join("b1.txt"), CONVERGE_TIMEOUT)?;
    ctx.stop_daemon(daemon)?;

    // A day long past the retention, and the day of today.
    let trash = vapor_providers::filesystem::cloud_trash_root(&beta_cloud);
    let today = vapor_platform::time::utc_time(std::time::SystemTime::now());
    let today = format!("{:04}-{:02}-{:02}", today.year, today.month, today.day);
    write_file(&trash.join("2000-01-01/old.txt"), "old\n")?;
    write_file(&trash.join(&today).join("new.txt"), "new\n")?;
    cli.ok(&["profiles", "disable", "beta"])?;
    ctx.start_daemon()?;

    ctx.wait_absent(&trash.join("2000-01-01"), CONVERGE_TIMEOUT)?;
    ensure!(
        trash.join(&today).join("new.txt").is_file(),
        "a day inside the retention went with the old one"
    );
    // The line comes after the last removal.
    ctx.wait_until(
        CONVERGE_TIMEOUT,
        "the daemon log to count the day of the trash of the cloud folder that went",
        || {
            crate::logs::has_line(
                &home.daemon_log(),
                &[
                    "Purged expired trash entries of profiles that do not run",
                    "cloud_days=1",
                ],
            )
        },
    )?;

    let oracle = crate::oracle::TreeOracle::new(&crate::oracle::OracleOptions {
        extra_ignore_rules: Vec::new(),
        compare_mode: cfg!(unix),
    })?;
    for (label, local, cloud) in [
        ("alpha", &alpha_local, &alpha_cloud),
        ("beta", &beta_local, &beta_cloud),
    ] {
        let report = oracle.compare(local, cloud)?;
        ensure!(report.is_clean(), "profile {label}: {}", report.summary(10));
    }
    ctx.set_oracle(OracleMode::Skip(
        "profiles use their own roots; compared explicitly above".to_string(),
    ));
    Ok(())
}

/// More entries than one look of a folder removal lists in the cloud.
const MORE_THAN_ONE_LOOK: usize = 10_200;

fn folder_removal_with_many_hidden_cloud_files(ctx: &mut Ctx) -> Result<(), Failure> {
    let home = ctx.primary.clone();
    start_primary(ctx)?;
    write_file(&home.local.join(".vaporignore"), "*.log\n")?;
    let synced = ["project/main.txt", "reports/z.txt"];
    for name in synced {
        write_file(&home.local.join(name), format!("{name}, synced\n"))?;
    }
    for name in [".vaporignore", synced[0], synced[1]] {
        ctx.wait_same_content(
            &home.local.join(name),
            &home.cloud.join(name),
            CONVERGE_TIMEOUT,
        )?;
    }

    // Another device has no such rules. Each package is two folders and two
    // files, and each report is one file.
    let packages = home.cloud.join("project/node_modules");
    for package in 0..MORE_THAN_ONE_LOOK / 4 {
        let package = packages.join(format!("p{package:04}"));
        fs::create_dir_all(package.join("lib"))?;
        fs::write(package.join("index.js"), "a dependency\n")?;
        fs::write(package.join("lib/part.js"), "a part of it\n")?;
    }
    for report in 0..MORE_THAN_ONE_LOOK {
        fs::write(
            home.cloud.join(format!("reports/{report:05}.log")),
            "a line\n",
        )?;
    }
    let hidden_in_the_cloud = || -> Result<(usize, usize), Failure> {
        let logs = fs::read_dir(home.cloud.join("reports"))?
            .flatten()
            .filter(|entry| entry.path().extension().is_some_and(|kind| kind == "log"))
            .count();
        let whole = fs::read_dir(&packages)?
            .flatten()
            .filter(|package| {
                package.path().join("index.js").is_file()
                    && package.path().join("lib/part.js").is_file()
            })
            .count();
        Ok((whole, logs))
    };
    let all = hidden_in_the_cloud()?;
    ctx.settle(Duration::from_secs(60))?;

    let log = home.daemon_log();
    let db = ctx.db_for(&home);
    // The daemon writes one line for each look at the folder that found
    // something to remove.
    let looks_at = |folder: &str| {
        let path = format!("path={} ", home.local.join(folder).display());
        fs::read_to_string(&log)
            .unwrap_or_default()
            .lines()
            .filter(|line| line.contains("Expanded a directory delete") && line.contains(&path))
            .count()
    };
    let mut faults = Vec::new();
    for (folder, file) in [
        ("reports", "reports/z.txt"),
        ("project", "project/main.txt"),
    ] {
        // The folder leaves in one step, as with the trash of the user. So the
        // daemon hears of the folder, and not of the file in it.
        fs::rename(home.local.join(folder), ctx.sandbox.root.join(folder))?;
        if ctx
            .wait_absent(&home.cloud.join(file), CONVERGE_TIMEOUT)
            .is_err()
        {
            faults.push(format!("{file} is still in the cloud"));
        }
        // A removal that goes round never leaves the queue empty.
        let goes_round = || looks_at(folder) > 3;
        let ended = ctx.wait_until(
            Duration::from_secs(120),
            "the removal of a folder to end",
            || db.queue_drained() || goes_round(),
        );
        if ended.is_err() || goes_round() {
            faults.push(format!(
                "the removal of {folder} did not end, after {} looks at the folder",
                looks_at(folder)
            ));
        }
    }
    ensure!(faults.is_empty(), "{}", faults.join("; "));
    ctx.settle(Duration::from_secs(60))?;
    ensure!(
        hidden_in_the_cloud()? == all,
        "a file that a rule hides here left the cloud: {:?} of {all:?}",
        hidden_in_the_cloud()?
    );
    ctx.oracle_ignore("*.log");
    Ok(())
}
