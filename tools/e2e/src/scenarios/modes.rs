//! Sync modes, deletion semantics, profiles, decisions, and name
//! collisions. Several scenarios here pin behavior the product has
//! today so a change of policy is a deliberate edit, not an accident.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use vapor_shared::constants::engine::IGNORE_RULES_RETRY_SECONDS;
use vapor_shared::constants::profile::DEFAULT_PROFILE_ID;

use vapor_shared::constants;

use crate::cli::Cli;
use crate::daemon::Signal;
use crate::diskimage::{DiskImage, ImageFs};
use crate::host::Need;
use crate::scenario::{
    CONVERGE_TIMEOUT, Ctx, Expect, OracleMode, Scenario, conflict_copy_exists, read_string,
    tree_contains_content, write_file,
};
use crate::scenarios::cli::answer_with_its_mark;
use crate::scenarios::resilience::{large_payload, staged_bytes};
use crate::scenarios::structure::inode_of;
use crate::scenarios::sync::{set_mode, start_primary};
use crate::wait;
use crate::{Failure, ensure};

pub fn scenarios() -> Vec<Scenario> {
    vec![
        Scenario {
            id: "S27",
            name: "offline-local-delete",
            proves: "a file deleted locally while the daemon was down is deleted in the cloud on restart when the cloud copy is unchanged, and restored when the cloud copy changed meanwhile",
            needs: &[Need::NativeWatcher, Need::Filesystem],
            expect: Expect::Pass,
            run: offline_local_delete,
        },
        Scenario {
            id: "S28",
            name: "offline-cloud-delete",
            proves: "a file deleted in the cloud while the daemon was down is removed here into the trash on restart when the local copy is unchanged, and re-uploaded when the local copy changed meanwhile",
            needs: &[Need::NativeWatcher, Need::Filesystem],
            expect: Expect::Pass,
            run: offline_cloud_delete,
        },
        Scenario {
            id: "S68",
            name: "left-both-sides-then-put-back",
            proves: "a file that left both folders while the daemon was down, and that is put back on this device with the same bytes, is uploaded and never moved to the trash",
            needs: &[Need::NativeWatcher, Need::Filesystem],
            expect: Expect::Pass,
            run: left_both_sides_then_put_back,
        },
        Scenario {
            id: "S69",
            name: "moved-in-folder-keeps-its-rules",
            proves: "a folder that moves into the sync root with a .gitignore of its own syncs by those rules: the files the rules hide never reach the cloud",
            needs: &[Need::NativeWatcher, Need::Filesystem],
            expect: Expect::Pass,
            run: moved_in_folder_keeps_its_rules,
        },
        Scenario {
            id: "S29",
            name: "push-only-mirror",
            proves: "push-only uploads local content, overwrites a divergent cloud edit, and removes a cloud-only file without ever downloading; a cloud folder with the name of a link here goes, and no file of where the link leads goes up",
            needs: &[Need::NativeWatcher, Need::Filesystem],
            expect: Expect::Pass,
            run: push_only_mirror,
        },
        Scenario {
            id: "S62",
            name: "one-way-mode-asks-first",
            proves: "setting pull-only prints what the mode does; the daemon then syncs nothing, in either direction, and status says the mode needs a confirmation; after the decision is answered enable the mirror runs",
            needs: &[Need::NativeWatcher, Need::Filesystem],
            expect: Expect::Pass,
            run: one_way_mode_asks_first,
        },
        Scenario {
            id: "S320",
            name: "resume-reads-the-settings",
            proves: "after vapor pause, a change of vapor.json that comes right before vapor resume holds for all the work of the resume: a pull-only mirror that the user set to two-way does not run one more time over an edit of this device, which comes to both sides, for vapor resume and for vapor resume --profile; and a file that a new ignore rule hides does not go to the cloud",
            needs: &[Need::NativeWatcher, Need::Filesystem],
            expect: Expect::Pass,
            run: resume_reads_the_settings,
        },
        Scenario {
            id: "S237",
            name: "profile-add-gives-the-one-way-question",
            proves: "vapor profiles add --json of a pull-only profile with no terminal opens the question of the mode and gives it: vapor decisions list has that question, with the same id and mark, and no other; the daemon holds the profile on it and asks no second one; the answer enable with that mark lets the mirror run",
            needs: &[Need::NativeWatcher, Need::Filesystem],
            expect: Expect::Pass,
            run: profile_add_gives_the_one_way_question,
        },
        Scenario {
            id: "S67",
            name: "push-only-keeps-its-spelling",
            proves: "in push-only, a file whose name the cloud respells so that only the case changes gets this device's spelling back in the cloud, with no restart and no reconcile request",
            needs: &[
                Need::NativeWatcher,
                Need::Filesystem,
                Need::Unix,
                Need::CaseInsensitiveFs,
            ],
            expect: Expect::Pass,
            run: push_only_keeps_its_spelling,
        },
        Scenario {
            id: "S52",
            name: "push-only-cloud-only-folder",
            proves: "push-only removes a cloud-only folder and everything under it, one entry at a time, and never leaves the delete retrying",
            needs: &[Need::NativeWatcher, Need::Filesystem],
            expect: Expect::Pass,
            run: push_only_cloud_only_folder,
        },
        Scenario {
            id: "S37",
            name: "push-only-same-size-divergence",
            proves: "push-only overwrites a cloud edit that kept the byte count even when the daemon has no index row for the pair",
            needs: &[Need::NativeWatcher, Need::Filesystem],
            expect: Expect::Pass,
            run: push_only_same_size_divergence,
        },
        Scenario {
            id: "S117",
            name: "push-only-rename-is-one-move",
            proves: "in push-only, renaming a synced file on this device moves its cloud object (same inode): the file is not sent again, and nothing goes to the trash of the cloud folder",
            needs: &[Need::NativeWatcher, Need::Filesystem, Need::Unix],
            expect: Expect::Pass,
            run: push_only_rename_is_one_move,
        },
        Scenario {
            id: "S118",
            name: "push-only-sends-only-what-differs",
            proves: "push-only sends no file whose bytes the cloud folder holds already: a first sync onto a folder that holds the same files and a save of the same bytes keep each cloud object (same inode), and a file that differs is replaced",
            needs: &[Need::NativeWatcher, Need::Filesystem, Need::Unix],
            expect: Expect::Pass,
            run: push_only_sends_only_what_differs,
        },
        Scenario {
            id: "S130",
            name: "push-only-counts-no-revert-for-what-it-does-not-send",
            proves: "a push-only first sync onto a cloud folder that holds the same files sends nothing and counts no mirror revert in `vapor status`; an edit in the cloud that the mirror puts back counts one",
            needs: &[Need::NativeWatcher, Need::Filesystem],
            expect: Expect::Pass,
            run: push_only_counts_no_revert_for_what_it_does_not_send,
        },
        Scenario {
            id: "S153",
            name: "pull-only-counts-no-revert-for-what-it-does-not-replace",
            proves: "a pull-only first sync onto a local folder that holds the same files counts no mirror revert in `vapor status`; a touch of a file (the same bytes at a new time) brings no download and counts none; an edit that the mirror puts back counts one",
            needs: &[Need::NativeWatcher, Need::Filesystem],
            expect: Expect::Pass,
            run: pull_only_counts_no_revert_for_what_it_does_not_replace,
        },
        Scenario {
            id: "S30",
            name: "two-profiles-isolated",
            proves: "two profiles in one daemon sync their own roots with their own durable state and never cross",
            needs: &[Need::NativeWatcher, Need::Filesystem],
            expect: Expect::Pass,
            run: two_profiles_isolated,
        },
        Scenario {
            id: "S80",
            name: "two-profiles-edit-one-file",
            proves: "two profiles on one cloud folder that both change one file before either upload lands keep both edits: each local folder and the cloud folder end with the file and one conflict copy, whichever upload reached the cloud first",
            needs: &[Need::NativeWatcher, Need::Filesystem],
            expect: Expect::Pass,
            run: two_profiles_edit_one_file,
        },
        Scenario {
            id: "S74",
            name: "nested-profile-does-not-run",
            proves: "a profile in vapor.json whose local folder is inside the one of an earlier profile does not run: vapor status lists it as suspended with the reason, neither of its folders is created, and the earlier profile syncs",
            needs: &[Need::NativeWatcher, Need::Filesystem],
            expect: Expect::Pass,
            run: nested_profile_does_not_run,
        },
        Scenario {
            id: "S71",
            name: "pause-one-profile",
            proves: "vapor pause --profile stops one profile while the other keeps syncing, resume --profile lets its file through, reconcile --profile is accepted, and a name with no profile behind it is refused with the names there are",
            needs: &[Need::NativeWatcher, Need::Filesystem],
            expect: Expect::Pass,
            run: pause_one_profile,
        },
        Scenario {
            id: "S82",
            name: "profile-changes-need-no-restart",
            proves: "a profile that vapor profiles adds, disables, enables, or renames while the daemon runs is started, stopped, or renamed within seconds; the other profile keeps syncing and status asks for no restart",
            needs: &[Need::NativeWatcher, Need::Filesystem],
            expect: Expect::Pass,
            run: profile_changes_need_no_restart,
        },
        Scenario {
            id: "S96",
            name: "mirror-keeps-a-folder-that-holds-a-disk",
            proves: "a pull-only mirror removes no folder while a disk is mounted somewhere inside it, by the list of the mounts of the host: the folder that the cloud removed stays with the disk and its files, a folder with no disk in it is removed at once, and when the disk leaves the first folder is removed and no file of the disk is in the trash",
            needs: &[Need::NativeWatcher, Need::Filesystem, Need::DiskImage],
            expect: Expect::Pass,
            run: mirror_keeps_a_folder_that_holds_a_disk,
        },
        Scenario {
            id: "S89",
            name: "profiles-set-changes-one-profile",
            proves: "vapor profiles set changes the mode of one profile in vapor.json, and the daemon that runs starts the profile again in that mode with no restart: it holds until the user confirms the mirror, then removes a file that only the cloud has; it then refuses a local folder that is not there, and the same change by an edit of vapor.json holds the profile and deletes nothing",
            needs: &[Need::NativeWatcher, Need::Filesystem],
            expect: Expect::Pass,
            run: profiles_set_changes_one_profile,
        },
        Scenario {
            id: "S93",
            name: "new-cloud-folder-path",
            proves: "a cloud folder path that vapor profiles set or an edit of vapor.json gives a running profile, and that names no folder, is made, adopted, and filled from the device with no question and no deletion on either side; a path that names a folder that exists holds the profile behind a question",
            needs: &[Need::NativeWatcher, Need::Filesystem],
            expect: Expect::Pass,
            run: new_cloud_folder_path,
        },
        Scenario {
            id: "S259",
            name: "left-cloud-folder-gets-its-file-back",
            proves: "a file that a stopped deletion took out in a cloud folder on a disk goes back to its name, or next to the file that has the name, after vapor profiles set gave the profile another cloud folder: while the daemon runs, and at a later start when the disk was away at the change, with no folder made at its path meanwhile",
            needs: &[Need::NativeWatcher, Need::Filesystem],
            expect: Expect::Pass,
            run: left_cloud_folder_gets_its_file_back,
        },
        Scenario {
            id: "S94",
            name: "changed-local-folder",
            proves: "a profile whose local folder changes keeps its sync index and its queue until the user answers: a path that is set back loses nothing, and after reattach no intent of the folder before is tried, no index row names it, the two sides merge, and nothing is deleted",
            needs: &[Need::NativeWatcher, Need::Filesystem],
            expect: Expect::Pass,
            run: changed_local_folder,
        },
        Scenario {
            id: "S229",
            name: "a-mode-set-from-an-app-gives-its-question",
            proves: "vapor profiles set --stdin --json, as the Settings of an app run it, gives the one-way question in its answer; the daemon that runs asks that same question, with the same id and mark, and removes nothing until it has the answer; the answer by that mark makes the mirror run, and what it removes is in the trash; a change back to two-way gives no question",
            needs: &[Need::NativeWatcher, Need::Filesystem],
            expect: Expect::Pass,
            run: a_mode_set_from_an_app_gives_its_question,
        },
        Scenario {
            id: "S230",
            name: "a-new-cloud-folder-from-stdin-keeps-its-letters",
            proves: "a cloud folder path that names no folder, given to vapor profiles set on stdin as an app gives it, is written in vapor.json and made with the letters that were given, then adopted and filled from the device with no question",
            needs: &[Need::NativeWatcher, Need::Filesystem],
            expect: Expect::Pass,
            run: a_new_cloud_folder_from_stdin_keeps_its_letters,
        },
        Scenario {
            id: "S238",
            name: "old-local-root-respelled",
            proves: "a folder that was the local root before the profile moved to its parent is a folder of the profile: other capitals of its name, given on this device while the daemon runs, reach the cloud folder as a move of the same object, with nothing in a trash and no question",
            needs: &[
                Need::NativeWatcher,
                Need::Filesystem,
                Need::CaseInsensitiveFs,
            ],
            expect: Expect::Pass,
            run: old_local_root_respelled,
        },
        Scenario {
            id: "S254",
            name: "name-taken-by-a-hidden-cloud-folder",
            proves: "on a device whose disk keeps capitals apart, a folder here whose name the cloud folder holds under other capitals, as a folder that an ignore rule hides, opens one unsyncable-name decision that names both, whatever it holds; nothing lands in the hidden folder and no upload is tried again; when the folder in the cloud gets another name, the question closes and both folders sync, with no restart",
            needs: &[
                Need::NativeWatcher,
                Need::Filesystem,
                Need::CaseInsensitiveFs,
                Need::DiskImage,
            ],
            expect: Expect::Pass,
            run: name_taken_by_a_hidden_cloud_folder,
        },
        Scenario {
            id: "S46",
            name: "type-mismatch-decision",
            proves: "a name that is a file here and a folder in the cloud opens a type-mismatch decision and touches nothing; keep-both moves the file to a conflict name and brings the folder down",
            needs: &[Need::NativeWatcher, Need::Filesystem],
            expect: Expect::Pass,
            run: type_mismatch_decision,
        },
        Scenario {
            id: "S196",
            name: "link-in-the-place-of-a-synced-folder",
            proves: "a synced folder that the user moves out of the local folder, with a link left in its place, stays in the cloud with every file and opens one type-mismatch decision with two answers; no file is read, sent, changed, or written where the link leads, also when the cloud folder changes; prefer-cloud moves the link alone to the trash and brings the folder down",
            needs: &[Need::NativeWatcher, Need::Filesystem, Need::Unix],
            expect: Expect::Pass,
            run: link_in_the_place_of_a_synced_folder,
        },
        Scenario {
            id: "S50",
            name: "names-that-are-no-text",
            proves: "local files whose names are not valid UTF-8 are one question for each folder and never reach the cloud; rename gives each one a name that both sides hold, and skip leaves the other ones here with no question after a restart",
            needs: &[
                Need::NativeWatcher,
                Need::Filesystem,
                Need::Unix,
                Need::NonUtf8Names,
            ],
            expect: Expect::Pass,
            run: unsyncable_name_decision,
        },
        Scenario {
            id: "S83",
            name: "names-of-a-folder-get-one-answer",
            proves: "names with a backslash, here and in the cloud folder, are one question for each folder that shows each old and new name; one answer renames all of them on their own side, one that is taken gets a number and replaces nothing, both sides are equal after it, and no question is left; a file that gets a good name by hand ends its question",
            needs: &[Need::NativeWatcher, Need::Filesystem, Need::Unix],
            expect: Expect::Pass,
            run: names_of_a_folder_get_one_answer,
        },
        Scenario {
            id: "S266",
            name: "file-with-the-name-of-a-hidden-cloud-folder",
            proves: "a file here whose name a cloud folder has that an ignore rule hides opens an unsyncable-name decision, and the daemon comes to rest: a new file, and one that synced before the folder came; the hidden folder stays as it is, and under another name the file syncs and the question is withdrawn",
            needs: &[Need::NativeWatcher, Need::Filesystem],
            expect: Expect::Pass,
            run: file_with_the_name_of_a_hidden_cloud_folder,
        },
        Scenario {
            id: "S177",
            name: "cloud-only-files-decision",
            proves: "a folder removed on this device whose cloud folder holds a file and a folder that do not sync stays in the cloud with them and comes back here empty, with one cloud-only-files decision that names the file, and the folder as a folder that goes with all it holds; a second removal opens no second question, and neither does a scan for the names; a removal that finds one more such file opens a new question with every file, and an answer to the old one fails and moves nothing; remove moves all to the trash of the cloud folder and the folder leaves both sides",
            needs: &[Need::NativeWatcher, Need::Filesystem, Need::Unix],
            expect: Expect::Pass,
            run: cloud_only_files_decision,
        },
        Scenario {
            id: "S199",
            name: "options-say-what-they-lose",
            proves: "each option in vapor decisions list and show says what it loses, by the settings of that moment: for a folder here against a cloud file, keep-both loses nothing, and an answer that removes a side says trash, permanent as soon as the trash is off, and trash again when it is back on, for questions that were asked before; an answer that comes right after a change of the trash runs under the new setting: the cloud file is in no trash after the one, and in the trash of the cloud folder after the other; the confirmation of a mirror says permanent with the trash on",
            needs: &[Need::NativeWatcher, Need::Filesystem],
            expect: Expect::Pass,
            run: options_say_what_they_lose,
        },
        Scenario {
            id: "S212",
            name: "profile-removed-while-another-syncs",
            proves: "vapor profiles remove with a running daemon deletes the sync state and the sign-in of that profile alone, puts back the file that a stopped deletion left in the trash of its cloud folder, and names the trash that stays; every file on both sides stays, and the upload that another profile has in flight goes on and ends",
            needs: &[Need::NativeWatcher, Need::Filesystem, Need::Unix],
            expect: Expect::Pass,
            run: profile_removed_while_another_syncs,
        },
        Scenario {
            id: "S213",
            name: "profile-removal-survives-a-stop",
            proves: "a removal that the daemon does not end in time answers, shows in vapor profiles list with what it waits for, and keeps its id taken, also from the id that vapor profiles check gives for a name; the next start of the daemon ends it after a SIGKILL, also when vapor.json names the id again, and the new profile starts with no sync index of the old one; when the daemon dies while the command waits, the command ends the removal itself",
            needs: &[Need::NativeWatcher, Need::Filesystem, Need::Unix],
            expect: Expect::Pass,
            run: profile_removal_survives_a_stop,
        },
        Scenario {
            id: "S247",
            name: "profile-removal-asked-for-again",
            proves: "a removal that cannot delete the sync state stays open, and vapor profiles list --json shows it with the name of the profile; each later vapor profiles remove names both folders as the first one did, in the JSON, which has the name too, and in the text, and ends the removal once nothing is in its way; no file on either side is touched",
            needs: &[Need::NativeWatcher, Need::Filesystem, Need::Unix],
            expect: Expect::Pass,
            run: profile_removal_asked_for_again,
        },
        Scenario {
            id: "S263",
            name: "push-only-empty-local-folder-asks-again",
            proves: "in push-only, a local folder that is empty at the first contact ends a confirmation that the user gave before: a yes that does not name the question is not enough for it, so the daemon asks one more time and says that nothing is in the folder and that all files of the cloud folder are deleted, which keeps its files, also after a restart; a yes to that question runs the mirror",
            needs: &[Need::NativeWatcher, Need::Filesystem],
            expect: Expect::Pass,
            run: |ctx| {
                let home = ctx.primary.clone();
                a_mirror_asks_about_its_empty_source(ctx, "push-only", &home.local, &home.cloud)
            },
        },
        Scenario {
            id: "S264",
            name: "pull-only-empty-cloud-folder-asks-again",
            proves: "in pull-only, a cloud folder that is empty at the first contact, but for a file that the system writes, ends the confirmation the same way, and the device keeps its files until the user says yes to the question about the empty folder",
            needs: &[Need::NativeWatcher, Need::Filesystem],
            expect: Expect::Pass,
            run: |ctx| {
                let home = ctx.primary.clone();
                write_file(&home.cloud.join(".DS_Store"), "of the system\n")?;
                a_mirror_asks_about_its_empty_source(ctx, "pull-only", &home.cloud, &home.local)
            },
        },
        Scenario {
            id: "S269",
            name: "a-yes-is-for-the-folder-that-was-there",
            proves: "a yes to a push-only mirror that comes before the first start is for the folder that is there then: another folder with files at the path asks one more time, says so, and removes nothing in the cloud, also after a restart; a folder that is away at the start and comes back runs the mirror with no question; a pull-only mirror of a cloud folder whose one file a rule of this device hides asks, and the device keeps its files; a yes for the folder that the profile has now counts only while a file in it syncs, or when the question said that it is empty; a yes by the number of a text that is gone does nothing",
            needs: &[Need::NativeWatcher, Need::Filesystem],
            expect: Expect::Pass,
            run: a_yes_is_for_the_folder_that_was_there,
        },
        Scenario {
            id: "S314",
            name: "one-question-for-an-empty-source",
            proves: "a pull-only profile on an empty cloud folder, set up before the daemon starts, and a push-only one on an empty local folder, set up while it runs, ask one time each: the question that the setup gives says that nothing is in the folder, one yes to it is enough, also when the daemon took the folder before the yes, the mirror makes the other side a copy, and nothing asks again, also after a restart; a push-only profile on an empty folder that an edit of vapor.json adds asks one time too, with the same words; when another empty folder is at the path at the first start, the daemon asks and removes nothing",
            needs: &[Need::NativeWatcher, Need::Filesystem],
            expect: Expect::Pass,
            run: one_question_for_an_empty_source,
        },
        Scenario {
            id: "S214",
            name: "removed-profile-comes-back-as-a-new-one",
            proves: "the last profile is removed while the daemon runs, and the install has no profile then; a profile with the same id on the same folders starts with no sync index: what left one side meanwhile comes back from the other, and nothing is deleted or put in the trash",
            needs: &[Need::NativeWatcher, Need::Filesystem],
            expect: Expect::Pass,
            run: removed_profile_comes_back_as_a_new_one,
        },
        Scenario {
            id: "S42",
            name: "trash-keeps-cloud-deletions",
            proves: "a file removed on this device because the cloud deleted it lands in the trash; vapor trash list shows it and vapor trash restore brings it back and re-uploads it",
            needs: &[Need::NativeWatcher, Need::Filesystem],
            expect: Expect::Pass,
            run: trash_keeps_cloud_deletions,
        },
        Scenario {
            id: "S280",
            name: "a-program-keeps-the-old-version-open",
            proves: "a program that has a file open while a new version comes from the cloud, and writes into it after that, loses nothing: the old version with that write is in the trash with the reason replaced, or a conflict copy on both sides when the trash is off; the old version of a file that nobody has open goes to neither, and no temporary name stays in the folder",
            needs: &[Need::NativeWatcher, Need::Filesystem],
            expect: Expect::Pass,
            run: a_program_keeps_the_old_version_open,
        },
        Scenario {
            id: "S221",
            name: "a-mirror-and-the-trash",
            proves: "in push-only, vapor trash list says that an item of the cloud folder goes back to the local folder, and vapor trash restore puts it there: the mirror sends it, and it stays in both folders; in pull-only, the list gives no path and the code trash-pull-only for each item, a restore of an item of either place and an empty of the cloud folder refuse with that code and change nothing, and a plain empty removes what is on this device only and names the place that it passed over",
            needs: &[Need::NativeWatcher, Need::Filesystem],
            expect: Expect::Pass,
            run: a_mirror_and_the_trash,
        },
        Scenario {
            id: "S72",
            name: "sync-now-after-a-full-cloud",
            proves: "an upload that finds the cloud folder's volume full is not failed: the profile reports that uploads wait; once there is room, vapor reconcile tries the waiting upload at once, with no wait for the next automatic try",
            needs: &[Need::NativeWatcher, Need::Filesystem, Need::DiskImage],
            expect: Expect::Pass,
            run: sync_now_after_a_full_cloud,
        },
        Scenario {
            id: "S49",
            name: "trash-on-the-sync-root-volume",
            proves: "a sync root that is a whole volume of its own gets its trash in the folder of this install at <volume>/.vapor/volume-trash/<install>/: a cloud deletion is a rename on that volume (same inode, no copy onto the runtime directory's volume), vapor trash list shows it, restore puts it back, and the .vapor directory inside the root never syncs",
            needs: &[Need::NativeWatcher, Need::Filesystem, Need::DiskImage],
            expect: Expect::Pass,
            run: trash_on_the_sync_root_volume,
        },
        Scenario {
            id: "S193",
            name: "os-files-go-with-a-folder-by-a-copy",
            proves: "a folder that the cloud removed, and that holds only a file that the OS wrote (.DS_Store), goes with that file when the volume of the sync root refuses a trash folder: a worker copies each file to the trash of the runtime directory, vapor trash list shows both, and nothing is made at the top of the volume",
            needs: &[Need::NativeWatcher, Need::Filesystem, Need::DiskImage],
            expect: Expect::Pass,
            run: os_files_go_with_a_folder_by_a_copy,
        },
        Scenario {
            id: "S33",
            name: "case-collision-conflict-copy",
            proves: "two cloud files whose names differ only by case both materialize on a case-insensitive local filesystem, the second as a conflict copy; one question offers Rename, and that gives the copy a number on both sides",
            needs: &[
                Need::NativeWatcher,
                Need::Filesystem,
                Need::CaseInsensitiveFs,
                Need::DiskImage,
            ],
            expect: Expect::Pass,
            run: case_collision,
        },
        Scenario {
            id: "S38",
            name: "case-collision-stable",
            proves: "a cloud name that would alias a differently-cased local file never rewrites either cloud object, materializes once as a conflict copy, and a second reconcile adds nothing",
            needs: &[
                Need::NativeWatcher,
                Need::Filesystem,
                Need::CaseInsensitiveFs,
                Need::DiskImage,
            ],
            expect: Expect::Pass,
            run: case_collision_untouched,
        },
        Scenario {
            id: "S235",
            name: "mirror-compares-before-it-downloads",
            proves: "a pull-only mirror compares a file that this device reports as changed before it downloads it: the same bytes written in place and a change of mode bring no download, and the file keeps its inode; other bytes of the same size bring the content of the cloud back",
            needs: &[Need::NativeWatcher, Need::Filesystem, Need::Unix],
            expect: Expect::Pass,
            run: mirror_compares_before_it_downloads,
        },
        Scenario {
            id: "S242",
            name: "unread-ignore-file-holds-its-folder",
            proves: "an ignore file that loses its permissions while the daemon runs holds its folder: the file that it hides and a new file of the folder stay on this device, another folder syncs, status, vapor blocked, and vapor ignored name the ignore file, a restart changes nothing, and when the file can be read again the folder syncs by its rules",
            needs: &[Need::NativeWatcher, Need::Filesystem, Need::Unix],
            expect: Expect::Pass,
            run: unread_ignore_file_holds_its_folder,
        },
        Scenario {
            id: "S243",
            name: "mirror-keeps-what-unread-rules-may-hide",
            proves: "a pull-only mirror removes nothing in a folder whose ignore file it cannot read: a file on this device alone stays, also when the cloud removes the folder above and the file next to the folder leaves this device, and when the ignore file can be read again the mirror removes the file that no rule hides and keeps the one that a rule hides",
            needs: &[Need::NativeWatcher, Need::Filesystem, Need::Unix],
            expect: Expect::Pass,
            run: mirror_keeps_what_unread_rules_may_hide,
        },
    ]
}

fn offline_local_delete(ctx: &mut Ctx) -> Result<(), Failure> {
    let home = ctx.primary.clone();
    let first = start_primary(ctx)?;
    let mark = ctx.mark();
    write_file(&home.local.join("keep.txt"), "kept\n")?;
    write_file(&home.local.join("gone.txt"), "deleted offline\n")?;
    write_file(
        &home.local.join("outran.txt"),
        "deleted offline, edited in the cloud\n",
    )?;
    ctx.converge_from(&mark, 3, CONVERGE_TIMEOUT)?;
    ctx.wait_exists(&home.cloud.join("outran.txt"), CONVERGE_TIMEOUT)?;
    ctx.settle(CONVERGE_TIMEOUT)?;
    ctx.stop_daemon(first)?;
    fs::remove_file(home.local.join("gone.txt"))?;
    fs::remove_file(home.local.join("outran.txt"))?;
    // The cloud side edits one of them meanwhile.
    write_file(
        &home.cloud.join("outran.txt"),
        "the cloud edited this one after the device deleted it\n",
    )?;
    ctx.start_daemon()?;
    ctx.wait_absent(&home.cloud.join("gone.txt"), Duration::from_secs(60))?;
    ctx.wait_exists(&home.local.join("outran.txt"), Duration::from_secs(60))?;
    ctx.settle(Duration::from_secs(60))?;
    ensure!(
        !home.local.join("gone.txt").exists() && !home.cloud.join("gone.txt").exists(),
        "an offline deletion of an unchanged file propagates instead of resurrecting it"
    );
    ensure!(
        read_string(&home.local.join("outran.txt"))?
            == "the cloud edited this one after the device deleted it\n",
        "a cloud copy that changed since the last sync is kept and restored"
    );
    ensure!(
        home.cloud.join("keep.txt").is_file(),
        "untouched files stay"
    );
    Ok(())
}

fn offline_cloud_delete(ctx: &mut Ctx) -> Result<(), Failure> {
    let home = ctx.primary.clone();
    let first = start_primary(ctx)?;
    let mark = ctx.mark();
    write_file(
        &home.local.join("gone.txt"),
        "deleted in the cloud offline\n",
    )?;
    write_file(
        &home.local.join("outran.txt"),
        "deleted in the cloud, edited here\n",
    )?;
    ctx.converge_from(&mark, 2, CONVERGE_TIMEOUT)?;
    ctx.wait_exists(&home.cloud.join("outran.txt"), CONVERGE_TIMEOUT)?;
    ctx.settle(CONVERGE_TIMEOUT)?;
    ctx.stop_daemon(first)?;
    fs::remove_file(home.cloud.join("gone.txt"))?;
    fs::remove_file(home.cloud.join("outran.txt"))?;
    write_file(
        &home.local.join("outran.txt"),
        "this device edited it after the cloud deleted it\n",
    )?;
    ctx.start_daemon()?;
    ctx.wait_absent(&home.local.join("gone.txt"), Duration::from_secs(60))?;
    ctx.wait_exists(&home.cloud.join("outran.txt"), Duration::from_secs(60))?;
    ctx.settle(Duration::from_secs(60))?;
    ensure!(
        !home.cloud.join("gone.txt").exists(),
        "an offline cloud deletion is not undone by a re-upload"
    );
    let trash = ctx.cli().json(&["trash", "list", "--json"])?;
    ensure!(
        trash["entries"]
            .as_array()
            .is_some_and(|entries| entries.iter().any(|entry| entry["originalPath"]
                .as_str()
                .is_some_and(|path| path.ends_with("gone.txt")))),
        "the removed file is kept in the trash: {trash}"
    );
    ensure!(
        read_string(&home.cloud.join("outran.txt"))?
            == "this device edited it after the cloud deleted it\n",
        "a local copy that changed since the last sync is kept and re-uploaded"
    );
    Ok(())
}

fn left_both_sides_then_put_back(ctx: &mut Ctx) -> Result<(), Failure> {
    let home = ctx.primary.clone();
    let first = start_primary(ctx)?;
    let mark = ctx.mark();
    write_file(&home.local.join("keep.txt"), "kept\n")?;
    write_file(&home.local.join("report.txt"), "the report\n")?;
    ctx.converge_from(&mark, 2, CONVERGE_TIMEOUT)?;
    ctx.wait_exists(&home.cloud.join("report.txt"), CONVERGE_TIMEOUT)?;
    ctx.settle(CONVERGE_TIMEOUT)?;
    ctx.stop_daemon(first)?;
    // The file leaves both folders while no daemon watches.
    fs::remove_file(home.local.join("report.txt"))?;
    fs::remove_file(home.cloud.join("report.txt"))?;
    ctx.start_daemon()?;
    ctx.settle(Duration::from_secs(60))?;

    // The user puts it back from a copy: the same bytes as the last
    // version that synced. The sync index must not read that as "the
    // cloud deleted it".
    write_file(&home.local.join("report.txt"), "the report\n")?;
    ctx.wait_exists(&home.cloud.join("report.txt"), Duration::from_secs(60))?;
    ctx.settle(Duration::from_secs(60))?;
    ensure!(
        read_string(&home.local.join("report.txt"))? == "the report\n",
        "the file that was put back stays on this device"
    );
    let trash = ctx.cli().json(&["trash", "list", "--json"])?;
    ensure!(
        trash["entries"]
            .as_array()
            .is_some_and(|entries| entries.is_empty()),
        "nothing went to the trash: {trash}"
    );
    Ok(())
}

fn moved_in_folder_keeps_its_rules(ctx: &mut Ctx) -> Result<(), Failure> {
    let home = ctx.primary.clone();
    start_primary(ctx)?;
    ctx.settle(CONVERGE_TIMEOUT)?;
    // A project made next to the sync root, then moved in whole: the
    // watcher reports the folder and nothing for the files under it.
    let staged = home
        .local
        .parent()
        .ok_or_else(|| Failure::new("the local root has no parent"))?
        .join("staged-project");
    write_file(&staged.join(".gitignore"), "secret.env\nbuild-output/\n")?;
    write_file(&staged.join("secret.env"), "TOKEN=not-for-the-cloud\n")?;
    write_file(&staged.join("src/main.rs"), "fn main() {}\n")?;
    write_file(&staged.join("build-output/app.bin"), "binary\n")?;
    fs::rename(&staged, home.local.join("project"))?;
    // The two hidden entries are on this device only, by the rules: the
    // oracle leaves them out, and the check below names what leaked.
    ctx.oracle_ignore("secret.env");
    ctx.oracle_ignore("build-output/");

    ctx.wait_exists(
        &home.cloud.join("project/src/main.rs"),
        Duration::from_secs(60),
    )?;
    ctx.wait_exists(
        &home.cloud.join("project/.gitignore"),
        Duration::from_secs(60),
    )?;
    ctx.settle(Duration::from_secs(60))?;
    let leaked: Vec<&str> = ["project/secret.env", "project/build-output"]
        .into_iter()
        .filter(|entry| home.cloud.join(entry).exists())
        .collect();
    ensure!(
        leaked.is_empty(),
        "what the folder's own rules hide never reaches the cloud; in the cloud: {}",
        leaked.join(", ")
    );
    Ok(())
}

fn one_way_mode_asks_first(ctx: &mut Ctx) -> Result<(), Failure> {
    let home = ctx.primary.clone();
    fs::create_dir_all(&home.local)?;
    fs::create_dir_all(&home.cloud)?;
    write_file(&home.local.join("only-here.txt"), "a mirror removes me\n")?;
    write_file(&home.cloud.join("from-cloud.txt"), "cloud canonical\n")?;
    ctx.configure_scope(&home)?;
    let said = ctx.cli().config_set("syncMode", "pull-only")?;
    ensure!(
        said.contains("removes files that are only here") && said.contains("vapor decisions list"),
        "config set must say what pull-only does and that the daemon asks first: {said}"
    );

    let kind = ctx.paths.daemon_kind;
    ctx.start_daemon_in(&home, kind, false)?;
    let cli = ctx.cli();
    ctx.wait_until(
        CONVERGE_TIMEOUT,
        "status to say that the mode needs a confirmation",
        || {
            cli.status().is_some_and(|status| {
                status.run.state == "error"
                    && status
                        .run
                        .reason
                        .contains("pull-only needs your confirmation")
            })
        },
    )?;
    // Long enough for a startup scan and a mirror removal to happen,
    // if anything let them.
    std::thread::sleep(Duration::from_secs(6));
    ensure!(
        home.local.join("only-here.txt").exists(),
        "an unconfirmed mirror removed a local-only file"
    );
    ensure!(
        !home.local.join("from-cloud.txt").exists(),
        "an unconfirmed profile synced in the safe direction"
    );

    ctx.confirm_one_way(&home)?;
    cli.wait_run_state("running", CONVERGE_TIMEOUT)?;
    ctx.wait_absent(&home.local.join("only-here.txt"), CONVERGE_TIMEOUT)?;
    ctx.wait_same_content(
        &home.cloud.join("from-cloud.txt"),
        &home.local.join("from-cloud.txt"),
        CONVERGE_TIMEOUT,
    )?;
    ctx.settle(CONVERGE_TIMEOUT)?;
    Ok(())
}

/// Writes a file of this device while the profile is paused, and waits
/// until its work is in the queue: the resume then starts it at once.
fn write_and_wait_for_its_intent(ctx: &Ctx, path: &Path, text: &str) -> Result<(), Failure> {
    let queue = ctx.db_for(&ctx.primary);
    let before = queue.enqueue_high_water().unwrap_or(0);
    write_file(path, text)?;
    ctx.wait_until(CONVERGE_TIMEOUT, "the work of the paused profile", || {
        queue.enqueue_high_water().is_some_and(|now| now > before)
    })
}

fn resume_reads_the_settings(ctx: &mut Ctx) -> Result<(), Failure> {
    let home = ctx.primary.clone();
    start_primary(ctx)?;
    let cli = ctx.cli();
    let (here, there) = (home.local.join("notes.txt"), home.cloud.join("notes.txt"));
    write_file(&there, "the first text\n")?;
    ctx.wait_same_content(&there, &here, Duration::from_secs(90))?;
    ctx.settle(CONVERGE_TIMEOUT)?;
    let profile = cli.json(&["profiles", "list", "--json"])?["profiles"][0]["id"]
        .as_str()
        .ok_or_else(|| Failure::new("the profile has no id"))?
        .to_string();

    // The mirror ends to keep an edit of this device. The resume comes
    // right after that, before the daemon would look at the file again
    // on its own.
    let every: &[&str] = &["resume"];
    let one: &[&str] = &["resume", "--profile", &profile];
    for (resume, edit) in [(every, "the second text\n"), (one, "the third text\n")] {
        cli.config_set("syncMode", "pull-only")?;
        ctx.confirm_one_way(&home)?;
        cli.wait_run_state("running", CONVERGE_TIMEOUT)?;
        ctx.settle(CONVERGE_TIMEOUT)?;

        cli.pause()?;
        cli.wait_run_state("paused", CONVERGE_TIMEOUT)?;
        write_and_wait_for_its_intent(ctx, &here, edit)?;
        cli.config_set("syncMode", "two-way")?;
        // For a moment the daemon refuses a request that names this
        // profile, because it composes the profile again.
        ctx.wait_until(
            Duration::from_secs(5),
            "the daemon to take the resume",
            || cli.run(resume).is_ok_and(|answer| answer.success()),
        )?;
        ctx.wait_until(CONVERGE_TIMEOUT, "the edit to come to the cloud", || {
            read_string(&there).is_ok_and(|text| text == edit)
        })?;
        ctx.settle(CONVERGE_TIMEOUT)?;
        ensure!(
            read_string(&here)? == edit,
            "the edit stays on this device after {resume:?}"
        );
    }

    // A file that waits to go up, and a new rule that hides it.
    cli.pause()?;
    cli.wait_run_state("paused", CONVERGE_TIMEOUT)?;
    write_and_wait_for_its_intent(ctx, &home.local.join("private.txt"), "not for the cloud\n")?;
    cli.config_set("postIgnoreRules", "[\"private.txt\"]")?;
    ctx.oracle_ignore("private.txt");
    cli.resume()?;
    write_file(&home.local.join("open.txt"), "for the cloud\n")?;
    ctx.wait_exists(&home.cloud.join("open.txt"), CONVERGE_TIMEOUT)?;
    ctx.settle(CONVERGE_TIMEOUT)?;
    ensure!(
        !home.cloud.join("private.txt").exists(),
        "a file that a rule hides went to the cloud"
    );
    Ok(())
}

fn profile_add_gives_the_one_way_question(ctx: &mut Ctx) -> Result<(), Failure> {
    use vapor_shared::constants::decision;
    let home = ctx.primary.clone();
    fs::create_dir_all(&home.local)?;
    fs::create_dir_all(&home.cloud)?;
    write_file(&home.local.join("only-here.txt"), "a mirror removes me\n")?;
    write_file(&home.cloud.join("from-cloud.txt"), "cloud canonical\n")?;
    let cli = ctx.cli();
    // The harness gives the command no terminal, so nobody can answer
    // the question here.
    let added = cli.json(&[
        "profiles",
        "add",
        "--provider",
        "filesystem",
        "--local",
        &home.local.to_string_lossy(),
        "--cloud",
        &home.cloud.to_string_lossy(),
        "--mode",
        "pull-only",
        "--json",
    ])?;
    let question = added["question"].clone();
    ensure!(
        added["oneWay"] == "asks"
            && question["kind"] == decision::KIND_ONE_WAY_MODE
            && question["profileId"] == added["profile"]["id"]
            && question["choice"].is_null(),
        "profiles add gives the open question of the mode: {added}"
    );
    let the_one_question = |when: &str| -> Result<(), Failure> {
        let listed = cli.json(&["decisions", "list", "--json"])?;
        let decisions = listed["decisions"].as_array().cloned().unwrap_or_default();
        ensure!(
            decisions.len() == 1
                && decisions[0]["id"] == question["id"]
                && decisions[0]["mark"] == question["mark"],
            "{when}, vapor decisions list has the question of profiles add and no other: {listed}"
        );
        Ok(())
    };
    the_one_question("before the daemon starts")?;

    let kind = ctx.paths.daemon_kind;
    ctx.start_daemon_in(&home, kind, false)?;
    ctx.allow_warning("A one-way mode needs the user's confirmation");
    ctx.wait_until(
        CONVERGE_TIMEOUT,
        "status to say that the mode needs a confirmation",
        || {
            cli.status().is_some_and(|status| {
                status.run.state == "error"
                    && status
                        .run
                        .reason
                        .contains("pull-only needs your confirmation")
            })
        },
    )?;
    the_one_question("with the daemon")?;
    ensure!(
        home.local.join("only-here.txt").exists(),
        "an unconfirmed mirror removed a local-only file"
    );

    let id = question["id"].to_string();
    let mark = question["mark"].as_str().unwrap_or_default();
    let profile = added["profile"]["id"].as_str().unwrap_or_default();
    cli.ok(&[
        "decisions",
        "resolve",
        &id,
        "--choose",
        decision::OPTION_ENABLE,
        "--profile",
        profile,
        "--mark",
        mark,
    ])?;
    cli.wait_run_state("running", CONVERGE_TIMEOUT)?;
    ctx.wait_absent(&home.local.join("only-here.txt"), CONVERGE_TIMEOUT)?;
    ctx.wait_same_content(
        &home.cloud.join("from-cloud.txt"),
        &home.local.join("from-cloud.txt"),
        CONVERGE_TIMEOUT,
    )?;
    ctx.settle(CONVERGE_TIMEOUT)?;
    Ok(())
}

fn a_mirror_and_the_trash(ctx: &mut Ctx) -> Result<(), Failure> {
    let home = ctx.primary.clone();
    let first = start_primary(ctx)?;
    let cli = ctx.cli();
    let mark = ctx.mark();
    let names = ["back.txt", "cloud.txt", "device.txt"];
    for name in names {
        write_file(&home.local.join("docs").join(name), format!("{name}\n"))?;
    }
    ctx.converge_from(&mark, names.len() as i64, CONVERGE_TIMEOUT)?;
    ctx.settle(CONVERGE_TIMEOUT)?;

    // The one entry of `name`, which is in the trash at `location`.
    let entry_of = |location: &str, name: &str| -> Option<serde_json::Value> {
        let listed = cli.json(&["trash", "list", "--json"]).ok()?;
        listed["entries"]
            .as_array()?
            .iter()
            .find(|entry| {
                entry["location"] == location
                    && entry["originalPath"]
                        .as_str()
                        .is_some_and(|path| std::path::Path::new(path).ends_with(name))
            })
            .cloned()
    };
    let entry = |location: &str, name: &str| {
        entry_of(location, name).ok_or_else(|| Failure::new(format!("{name} is in no trash")))
    };
    fs::remove_file(home.local.join("docs/back.txt"))?;
    fs::remove_file(home.local.join("docs/cloud.txt"))?;
    fs::remove_file(home.cloud.join("docs/device.txt"))?;
    ctx.wait_until(CONVERGE_TIMEOUT, "the three files in the trash", || {
        entry_of("cloud", "back.txt").is_some()
            && entry_of("cloud", "cloud.txt").is_some()
            && entry_of("device", "device.txt").is_some()
    })?;
    ctx.settle(CONVERGE_TIMEOUT)?;
    ctx.stop_daemon(first)?;

    // In push-only the local folder is the source of truth: the mirror
    // would remove a file that came back in the cloud folder alone.
    // Nothing is left in it, and the question does not say so: the first
    // yes changes nothing on either side.
    cli.config_set("syncMode", "push-only")?;
    let kind = ctx.paths.daemon_kind;
    let second = ctx.start_daemon_in(&home, kind, false)?;
    let items = || -> Result<Vec<serde_json::Value>, Failure> {
        let listed = cli.json(&["trash", "list", "--json"])?;
        let entries = listed["entries"].as_array().cloned().unwrap_or_default();
        Ok(entries.iter().map(|entry| entry["id"].clone()).collect())
    };
    let before = items()?;
    ctx.confirm_one_way_too_early(&home)?;
    ensure!(
        !cli.run_state_is("running") && items()? == before,
        "a yes that was refused ran the mirror"
    );
    ctx.confirm_one_way(&home)?;
    cli.wait_run_state("running", CONVERGE_TIMEOUT)?;
    ctx.settle(CONVERGE_TIMEOUT)?;
    let back = entry("cloud", "back.txt")?;
    let local = home.local.join("docs/back.txt");
    let names_the_local_file = |path: &serde_json::Value| {
        path.as_str()
            .is_some_and(|path| std::path::Path::new(path) == local)
    };
    ensure!(
        names_the_local_file(&back["restoresTo"]) && back["refusal"].is_null(),
        "the list must say that the item goes back to the local folder: {back}"
    );
    let id = back["id"].as_str().unwrap_or_default();
    let restored = cli.json(&["trash", "restore", id, "--json"])?;
    ensure!(
        restored["location"] == "cloud" && names_the_local_file(&restored["restoredTo"]),
        "the item of the cloud folder must come back to the local folder: {restored}"
    );
    ctx.wait_same_content(&local, &home.cloud.join("docs/back.txt"), CONVERGE_TIMEOUT)?;
    ctx.settle(CONVERGE_TIMEOUT)?;
    cli.ok(&["reconcile"])?;
    ctx.settle(CONVERGE_TIMEOUT)?;
    for copy in [&local, &home.cloud.join("docs/back.txt")] {
        ensure!(
            read_string(copy)? == "back.txt\n",
            "the mirror changed {} after the restore",
            copy.display()
        );
    }
    ensure!(
        entry_of("cloud", "back.txt").is_none(),
        "the restored item is in the trash of the cloud folder still"
    );
    ctx.stop_daemon(second)?;

    // In pull-only the cloud decides what this device has.
    cli.config_set("syncMode", "pull-only")?;
    ctx.start_daemon_confirming_one_way()?;
    ctx.settle(CONVERGE_TIMEOUT)?;
    let refused = |args: &[&str]| -> Result<(), Failure> {
        let answer = cli.run(args)?;
        let refusal: serde_json::Value = serde_json::from_str(&answer.stdout).unwrap_or_default();
        ensure!(
            !answer.success() && refusal["code"] == "trash-pull-only",
            "{args:?} must refuse with the code trash-pull-only: {}{}",
            answer.stdout,
            answer.stderr
        );
        Ok(())
    };
    for (location, name) in [("cloud", "cloud.txt"), ("device", "device.txt")] {
        let item = entry(location, name)?;
        ensure!(
            item["restoresTo"].is_null() && item["refusal"] == "trash-pull-only",
            "the list must say that no restore of {name} is there: {item}"
        );
        let id = item["id"].as_str().unwrap_or_default();
        refused(&["trash", "restore", id, "--json"])?;
    }
    let cloud_only = ["trash", "empty", "--location", "cloud", "--yes", "--json"];
    refused(&cloud_only)?;
    ensure!(
        entry_of("cloud", "cloud.txt").is_some() && entry_of("device", "device.txt").is_some(),
        "a refusal changed the trash: {}",
        cli.ok(&["trash", "list", "--json"])?
    );

    let emptied = cli.json(&["trash", "empty", "--yes", "--json"])?;
    ensure!(
        emptied["device"] == 1
            && emptied["cloud"] == 0
            && emptied["passedOver"][0]["refusal"] == "trash-pull-only",
        "a plain empty must remove the item of this device only: {emptied}"
    );
    entry("cloud", "cloud.txt")?;
    ctx.settle(CONVERGE_TIMEOUT)?;
    ensure!(
        !home.local.join("docs/cloud.txt").exists()
            && !home.cloud.join("docs/cloud.txt").exists()
            && !home.local.join("docs/device.txt").exists()
            && !home.cloud.join("docs/device.txt").exists(),
        "a refused restore put a file back"
    );
    Ok(())
}

fn mirror_keeps_a_folder_that_holds_a_disk(ctx: &mut Ctx) -> Result<(), Failure> {
    let home = ctx.primary.clone();
    fs::create_dir_all(&home.local)?;
    write_file(&home.cloud.join("photos/a.txt"), "a photo\n")?;
    write_file(
        &home.cloud.join("photos/album/b.txt"),
        "a photo in an album\n",
    )?;
    write_file(
        &home.cloud.join("plain/c.txt"),
        "a folder with no disk in it\n",
    )?;
    write_file(&home.cloud.join("stays.txt"), "stays\n")?;
    ctx.configure_scope(&home)?;
    ctx.cli().config_set("syncMode", "pull-only")?;
    ctx.start_daemon_confirming_one_way()?;
    let cli = ctx.cli();
    ctx.wait_exists(&home.local.join("photos/album/b.txt"), CONVERGE_TIMEOUT)?;
    ctx.wait_exists(&home.local.join("plain/c.txt"), CONVERGE_TIMEOUT)?;
    ctx.settle(CONVERGE_TIMEOUT)?;

    // A disk is mounted two folders below `photos`. The daemon is
    // paused for the moment between the new folder and the mount: an
    // empty folder that only this device has is what a mirror removes.
    cli.pause()?;
    let disk = home.local.join("photos/album/disk");
    let mut image = DiskImage::create_at(
        &ctx.sandbox.root.join("in-photos.dmg"),
        &disk,
        "inphotos",
        16,
        ImageFs::Apfs,
    )?;
    write_file(&disk.join("of-the-disk.txt"), "disk\n")?;
    cli.resume()?;

    // The cloud removes both folders. The one with no disk in it goes
    // at once: the disk is mounted beside it. The files of the other
    // one that are on the volume of the root go too.
    fs::remove_dir_all(home.cloud.join("photos"))?;
    fs::remove_dir_all(home.cloud.join("plain"))?;
    cli.ok(&["reconcile"])?;
    ctx.wait_absent(&home.local.join("plain"), CONVERGE_TIMEOUT)?;
    ctx.wait_absent(&home.local.join("photos/a.txt"), CONVERGE_TIMEOUT)?;
    ctx.wait_absent(&home.local.join("photos/album/b.txt"), CONVERGE_TIMEOUT)?;
    // The folder that holds the disk waits, and says why.
    let db = ctx.db();
    ctx.wait_until(
        CONVERGE_TIMEOUT,
        "the removal of the folder to say that it waits for the disk",
        || {
            db.rows("SELECT last_error FROM queue_intents WHERE kind = 'apply_remote_delete'")
                .iter()
                .any(|reason| reason.contains("holds a disk that is mounted inside it"))
        },
    )?;
    wait::hold_for(
        Duration::from_secs(8),
        "the folder that holds the disk stays, with the file of the disk",
        || disk.join("of-the-disk.txt").is_file(),
    )?;

    // The disk leaves, and the folder goes.
    image.detach()?;
    cli.ok(&["reconcile"])?;
    ctx.wait_absent(&home.local.join("photos"), Duration::from_secs(90))?;
    ctx.settle(CONVERGE_TIMEOUT)?;
    let trash = cli.json(&["trash", "list", "--json"])?;
    ensure!(
        !trash.to_string().contains("of-the-disk.txt"),
        "a file of the disk is in the trash: {trash}"
    );
    ensure!(
        home.local.join("stays.txt").is_file(),
        "a file that the cloud still holds was removed"
    );
    Ok(())
}

fn push_only_mirror(ctx: &mut Ctx) -> Result<(), Failure> {
    let home = ctx.primary.clone();
    fs::create_dir_all(&home.cloud)?;
    write_file(&home.cloud.join("cloud-only.txt"), "must go\n")?;
    write_file(
        &home.cloud.join("shared.txt"),
        "the cloud version of shared\n",
    )?;
    fs::create_dir_all(&home.local)?;
    write_file(&home.local.join("shared.txt"), "local version\n")?;
    write_file(&home.local.join("local-only.txt"), "must upload\n")?;
    #[cfg(unix)]
    let elsewhere = link_to_a_folder_outside(ctx, "linked")?;
    ctx.configure_scope(&home)?;
    ctx.cli().config_set("syncMode", "push-only")?;
    ctx.start_daemon_confirming_one_way()?;
    #[cfg(unix)]
    ctx.wait_absent(&home.cloud.join("linked"), CONVERGE_TIMEOUT)?;
    ctx.wait_exists(&home.cloud.join("local-only.txt"), CONVERGE_TIMEOUT)?;
    ctx.wait_absent(&home.cloud.join("cloud-only.txt"), CONVERGE_TIMEOUT)?;
    ctx.wait_same_content(
        &home.local.join("shared.txt"),
        &home.cloud.join("shared.txt"),
        CONVERGE_TIMEOUT,
    )?;
    ensure!(
        read_string(&home.cloud.join("shared.txt"))? == "local version\n",
        "push-only did not overwrite the divergent cloud edit"
    );
    ensure!(
        !home.local.join("cloud-only.txt").exists(),
        "push-only downloaded a cloud-only file"
    );
    ensure!(
        !tree_contains_content(&home.local, b"the cloud version of shared\n")
            && !tree_contains_content(&home.cloud, b"the cloud version of shared\n"),
        "push-only kept the cloud version somewhere (strict mirror must not)"
    );
    #[cfg(unix)]
    {
        ensure!(
            fs::symlink_metadata(home.local.join("linked"))?.is_symlink(),
            "the link of the user left the local folder"
        );
        ensure!(
            !tree_contains_content(&home.cloud, b"never part of the sync\n"),
            "push-only sent a file from outside the local folder"
        );
        ensure_outside_is_untouched(&elsewhere)?;
    }
    ctx.settle(CONVERGE_TIMEOUT)?;
    Ok(())
}

fn push_only_keeps_its_spelling(ctx: &mut Ctx) -> Result<(), Failure> {
    // The device is the source of truth, and a name's spelling is part
    // of it. On a folder that folds case the cloud's `Report.txt` and
    // the local `report.txt` are one name, so nothing here looks
    // missing: the daemon has to notice the spelling itself.
    let home = ctx.primary.clone();
    fs::create_dir_all(&home.cloud)?;
    fs::create_dir_all(&home.local)?;
    write_file(&home.local.join("report.txt"), "the local version\n")?;
    ctx.configure_scope(&home)?;
    ctx.cli().config_set("syncMode", "push-only")?;
    ctx.start_daemon_confirming_one_way()?;
    ctx.wait_exists(&home.cloud.join("report.txt"), CONVERGE_TIMEOUT)?;
    ctx.settle(CONVERGE_TIMEOUT)?;

    fs::rename(home.cloud.join("report.txt"), home.cloud.join("Report.txt"))?;
    let cloud = home.cloud.clone();
    ctx.wait_until(
        Duration::from_secs(90),
        "the cloud folder spells the name report.txt again",
        || crate::scenarios::structure::stored_names(&cloud) == ["report.txt"],
    )?;
    ctx.settle(Duration::from_secs(60))?;

    ensure!(
        read_string(&home.cloud.join("report.txt"))? == "the local version\n",
        "the cloud file must hold the local content"
    );
    ensure!(
        crate::scenarios::structure::stored_names(&home.local) == ["report.txt"],
        "push-only must not change the local name: {:?}",
        crate::scenarios::structure::stored_names(&home.local)
    );
    Ok(())
}

fn push_only_cloud_only_folder(ctx: &mut Ctx) -> Result<(), Failure> {
    // No provider deletes a tree in one call, so a cloud-only folder
    // is only ever removed by expanding it into its entries. The
    // folder itself, sent to the provider, is refused as non-empty
    // for ever.
    let home = ctx.primary.clone();
    fs::create_dir_all(home.cloud.join("stale/deep"))?;
    write_file(&home.cloud.join("stale/one.txt"), "cloud only\n")?;
    write_file(&home.cloud.join("stale/deep/two.txt"), "cloud only too\n")?;
    fs::create_dir_all(&home.local)?;
    write_file(&home.local.join("keep.txt"), "local canonical\n")?;
    ctx.configure_scope(&home)?;
    ctx.cli().config_set("syncMode", "push-only")?;
    ctx.start_daemon_confirming_one_way()?;
    ctx.wait_exists(&home.cloud.join("keep.txt"), CONVERGE_TIMEOUT)?;
    ctx.wait_absent(&home.cloud.join("stale/deep/two.txt"), CONVERGE_TIMEOUT)?;
    ctx.wait_absent(&home.cloud.join("stale/one.txt"), CONVERGE_TIMEOUT)?;
    ctx.wait_absent(&home.cloud.join("stale"), CONVERGE_TIMEOUT)?;
    ensure!(
        !home.local.join("stale").exists(),
        "push-only brought a cloud-only folder down"
    );
    ctx.settle(CONVERGE_TIMEOUT)?;
    Ok(())
}

fn push_only_rename_is_one_move(ctx: &mut Ctx) -> Result<(), Failure> {
    let home = ctx.primary.clone();
    fs::create_dir_all(&home.cloud)?;
    // A mirror of an empty folder asks one more time.
    write_file(&home.local.join("stays.txt"), "stays\n")?;
    ctx.configure_scope(&home)?;
    ctx.cli().config_set("syncMode", "push-only")?;
    ctx.start_daemon_confirming_one_way()?;
    let before = home.local.join("plan.txt");
    let mark = ctx.mark();
    write_file(&before, "the plan of the quarter\n")?;
    ctx.converge_from(&mark, 1, CONVERGE_TIMEOUT)?;
    ctx.wait_same_content(&before, &home.cloud.join("plan.txt"), CONVERGE_TIMEOUT)?;
    ctx.settle(CONVERGE_TIMEOUT)?;
    let cloud_inode = inode_of(&home.cloud.join("plan.txt"))?;

    let after = home.local.join("archive/plan-final.txt");
    fs::create_dir_all(home.local.join("archive"))?;
    fs::rename(&before, &after)?;
    ctx.wait_exists(
        &home.cloud.join("archive/plan-final.txt"),
        Duration::from_secs(60),
    )?;
    ctx.wait_absent(&home.cloud.join("plan.txt"), Duration::from_secs(60))?;
    ctx.settle(Duration::from_secs(60))?;
    ensure!(
        inode_of(&home.cloud.join("archive/plan-final.txt"))? == cloud_inode,
        "the cloud object must be the same one moved, not a file sent again"
    );
    ensure!(
        fs::read_dir(home.cloud.join(".vapor/cloud-trash"))
            .map(|mut days| days.next().is_none())
            .unwrap_or(true),
        "a rename must not put the old name in the trash of the cloud folder"
    );
    Ok(())
}

fn push_only_sends_only_what_differs(ctx: &mut Ctx) -> Result<(), Failure> {
    let home = ctx.primary.clone();
    fs::create_dir_all(&home.cloud)?;
    fs::create_dir_all(&home.local)?;
    let same = ["a.txt", "b.txt", "notes/c.txt"];
    for name in same {
        let body = format!("the same {name} on both sides\n");
        write_file(&home.local.join(name), &body)?;
        write_file(&home.cloud.join(name), &body)?;
    }
    write_file(&home.local.join("d.txt"), "this device's d\n")?;
    write_file(&home.cloud.join("d.txt"), "the cloud's d\n")?;
    let inodes = same
        .iter()
        .map(|name| inode_of(&home.cloud.join(name)))
        .collect::<Result<Vec<_>, _>>()?;

    ctx.configure_scope(&home)?;
    ctx.cli().config_set("syncMode", "push-only")?;
    ctx.start_daemon_confirming_one_way()?;
    ctx.wait_same_content(
        &home.local.join("d.txt"),
        &home.cloud.join("d.txt"),
        CONVERGE_TIMEOUT,
    )?;
    ctx.settle(CONVERGE_TIMEOUT)?;
    ensure!(
        read_string(&home.cloud.join("d.txt"))? == "this device's d\n",
        "push-only must replace the cloud's d.txt with this device's"
    );
    for (name, inode) in same.iter().zip(&inodes) {
        ensure!(
            inode_of(&home.cloud.join(name))? == *inode,
            "{name}: the cloud held these bytes, and nothing was to be sent"
        );
    }

    // A save of the same bytes.
    let mark = ctx.mark();
    write_file(&home.local.join("a.txt"), "the same a.txt on both sides\n")?;
    ctx.converge_from(&mark, 1, CONVERGE_TIMEOUT)?;
    ctx.settle(CONVERGE_TIMEOUT)?;
    ensure!(
        inode_of(&home.cloud.join("a.txt"))? == inodes[0],
        "a save of the same bytes must send nothing"
    );
    Ok(())
}

fn push_only_counts_no_revert_for_what_it_does_not_send(ctx: &mut Ctx) -> Result<(), Failure> {
    let home = ctx.primary.clone();
    fs::create_dir_all(&home.cloud)?;
    fs::create_dir_all(&home.local)?;
    let same = ["a.txt", "b.txt", "notes/c.txt"];
    for name in same {
        let body = format!("the same {name} on both sides\n");
        write_file(&home.local.join(name), &body)?;
        write_file(&home.cloud.join(name), &body)?;
    }
    ctx.configure_scope(&home)?;
    ctx.cli().config_set("syncMode", "push-only")?;
    ctx.start_daemon_confirming_one_way()?;
    let db = ctx.db();
    ctx.wait_until(CONVERGE_TIMEOUT, "a row for each file", || {
        db.sync_index_count().unwrap_or(0) >= same.len() as i64
    })?;
    ctx.settle(CONVERGE_TIMEOUT)?;
    let status = ctx
        .cli()
        .status()
        .ok_or_else(|| Failure::new("status did not answer"))?;
    ensure!(
        status.mirror.reverts == 0,
        "the mirror sent nothing, and status counts {} reverts",
        status.mirror.reverts
    );

    // Another writer edits a file in the cloud: the mirror puts the
    // file of this device back, and that is one revert.
    write_file(&home.cloud.join("b.txt"), "an edit in the cloud\n")?;
    ctx.wait_until(CONVERGE_TIMEOUT, "the edit in the cloud reverted", || {
        read_string(&home.cloud.join("b.txt")).is_ok_and(|body| body.starts_with("the same"))
    })?;
    ctx.settle(CONVERGE_TIMEOUT)?;
    let status = ctx
        .cli()
        .status()
        .ok_or_else(|| Failure::new("status did not answer"))?;
    ensure!(
        status.mirror.reverts == 1,
        "the mirror put back one file, and status counts {} reverts",
        status.mirror.reverts
    );
    Ok(())
}

fn pull_only_counts_no_revert_for_what_it_does_not_replace(ctx: &mut Ctx) -> Result<(), Failure> {
    let home = ctx.primary.clone();
    fs::create_dir_all(&home.cloud)?;
    fs::create_dir_all(&home.local)?;
    let same = ["a.txt", "b.txt", "notes/c.txt"];
    for name in same {
        let body = format!("the same {name} on both sides\n");
        write_file(&home.local.join(name), &body)?;
        write_file(&home.cloud.join(name), &body)?;
    }
    ctx.configure_scope(&home)?;
    ctx.cli().config_set("syncMode", "pull-only")?;
    ctx.start_daemon_confirming_one_way()?;
    let db = ctx.db();
    ctx.wait_until(CONVERGE_TIMEOUT, "a row for each file", || {
        db.sync_index_count().unwrap_or(0) >= same.len() as i64
    })?;
    ctx.settle(CONVERGE_TIMEOUT)?;
    let reverts = |ctx: &Ctx| -> Result<u64, Failure> {
        Ok(ctx
            .cli()
            .status()
            .ok_or_else(|| Failure::new("status did not answer"))?
            .mirror
            .reverts)
    };
    let counted = reverts(ctx)?;
    ensure!(
        counted == 0,
        "the mirror replaced nothing, and status counts {counted} reverts"
    );

    // A touch: the same bytes at a time an hour ahead. The file still
    // holds what the index row saw, so the mirror compares it and
    // downloads nothing. A file put back would have a time of now. The
    // margin lets a filesystem keep a coarser time than the touch.
    let touched = home.local.join("a.txt");
    let log = home.daemon_log();
    let compared = format!("nothing to download. path={}", touched.display());
    let compares = || {
        fs::read_to_string(&log)
            .unwrap_or_default()
            .lines()
            .filter(|logged| logged.contains(&compared))
            .count()
    };
    let seen = compares();
    let ahead = std::time::SystemTime::now() + Duration::from_secs(3600);
    fs::File::options()
        .write(true)
        .open(&touched)?
        .set_modified(ahead)?;
    let put_back_before = ahead - Duration::from_secs(60);
    let put_back = || {
        fs::metadata(&touched)
            .and_then(|metadata| metadata.modified())
            .is_ok_and(|modified| modified < put_back_before)
    };
    ctx.wait_until(CONVERGE_TIMEOUT, "the mirror answers the touch", || {
        compares() > seen || put_back()
    })?;
    ctx.settle(CONVERGE_TIMEOUT)?;
    ensure!(
        !put_back() && read_string(&touched)? == "the same a.txt on both sides\n",
        "a touch must bring no download, and the mirror put the file back"
    );
    let counted = reverts(ctx)?;
    ensure!(
        counted == 0,
        "a touch replaced no other bytes, and status counts {counted} reverts"
    );

    // An edit: the mirror puts the cloud bytes back, one revert.
    let edited = home.local.join("b.txt");
    write_file(&edited, "an edit on this device\n")?;
    ctx.wait_until(CONVERGE_TIMEOUT, "the edit reverted", || {
        read_string(&edited).is_ok_and(|body| body.starts_with("the same"))
    })?;
    ctx.settle(CONVERGE_TIMEOUT)?;
    let counted = reverts(ctx)?;
    ensure!(
        counted == 1,
        "the mirror put back one edit, and status counts {counted} reverts"
    );
    Ok(())
}

fn push_only_same_size_divergence(ctx: &mut Ctx) -> Result<(), Failure> {
    let home = ctx.primary.clone();
    fs::create_dir_all(&home.cloud)?;
    fs::create_dir_all(&home.local)?;
    write_file(&home.cloud.join("shared.txt"), "cloud version\n")?;
    write_file(&home.local.join("shared.txt"), "local version\n")?;
    ctx.configure_scope(&home)?;
    ctx.cli().config_set("syncMode", "push-only")?;
    ctx.start_daemon_confirming_one_way()?;
    ctx.wait_same_content(
        &home.local.join("shared.txt"),
        &home.cloud.join("shared.txt"),
        CONVERGE_TIMEOUT,
    )?;
    ensure!(
        read_string(&home.cloud.join("shared.txt"))? == "local version\n",
        "push-only did not overwrite the same-size cloud edit"
    );
    ctx.settle(CONVERGE_TIMEOUT)?;
    Ok(())
}

fn two_profiles_isolated(ctx: &mut Ctx) -> Result<(), Failure> {
    let home = ctx.primary.clone();
    let alpha_local = ctx.sandbox.root.join("alpha-local");
    let alpha_cloud = ctx.sandbox.root.join("cloud").join("Alpha");
    let beta_local = ctx.sandbox.root.join("beta-local");
    let beta_cloud = ctx.sandbox.root.join("cloud").join("Beta");
    let profiles = serde_json::json!([
        {
            "id": "alpha",
            "name": "Alpha",
            "enabled": true,
            "localRoot": alpha_local.to_string_lossy(),
            "cloudRoot": alpha_cloud.to_string_lossy(),
        },
        {
            "id": "beta",
            "name": "Beta",
            "enabled": true,
            "localRoot": beta_local.to_string_lossy(),
            "cloudRoot": beta_cloud.to_string_lossy(),
        }
    ]);
    ctx.cli().config_set("profiles", &profiles.to_string())?;
    ctx.start_daemon()?;
    let status = ctx
        .cli()
        .status()
        .ok_or_else(|| Failure::new("status did not answer"))?;
    let ids: Vec<&str> = status
        .profiles
        .iter()
        .map(|profile| profile.id.as_str())
        .collect();
    ensure!(
        ids.contains(&"alpha") && ids.contains(&"beta"),
        "status does not list both profiles: {ids:?}"
    );
    write_file(&alpha_local.join("a.txt"), "alpha payload\n")?;
    write_file(&beta_local.join("b.txt"), "beta payload\n")?;
    ctx.wait_exists(&alpha_cloud.join("a.txt"), CONVERGE_TIMEOUT)?;
    ctx.wait_exists(&beta_cloud.join("b.txt"), CONVERGE_TIMEOUT)?;
    // Each profile has its own durable state; each stays in its lane.
    let alpha_db = crate::db::StateDb::at(&home.profile_state_db("alpha"));
    let beta_db = crate::db::StateDb::at(&home.profile_state_db("beta"));
    ctx.wait_until(CONVERGE_TIMEOUT, "both profile queues to drain", || {
        alpha_db.queue_drained() && beta_db.queue_drained()
    })?;
    ensure!(
        alpha_db.exists() && beta_db.exists(),
        "per-profile state DBs missing"
    );
    ensure!(
        !alpha_cloud.join("b.txt").exists() && !beta_cloud.join("a.txt").exists(),
        "a profile's file crossed into the other profile's cloud root"
    );
    ensure!(
        !alpha_local.join("b.txt").exists() && !beta_local.join("a.txt").exists(),
        "a profile's file crossed into the other profile's local root"
    );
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

fn two_profiles_edit_one_file(ctx: &mut Ctx) -> Result<(), Failure> {
    let home = ctx.primary.clone();
    let alpha_local = ctx.sandbox.root.join("alpha-local");
    let beta_local = ctx.sandbox.root.join("beta-local");
    let shared_cloud = ctx.sandbox.root.join("cloud").join("Shared");
    let profiles = serde_json::json!([
        {
            "id": "alpha",
            "name": "Alpha",
            "enabled": true,
            "localRoot": alpha_local.to_string_lossy(),
            "cloudRoot": shared_cloud.to_string_lossy(),
        },
        {
            "id": "beta",
            "name": "Beta",
            "enabled": true,
            "localRoot": beta_local.to_string_lossy(),
            "cloudRoot": shared_cloud.to_string_lossy(),
        }
    ]);
    ctx.cli().config_set("profiles", &profiles.to_string())?;
    ctx.start_daemon()?;
    let alpha_db = crate::db::StateDb::at(&home.profile_state_db("alpha"));
    let beta_db = crate::db::StateDb::at(&home.profile_state_db("beta"));
    let oracle = crate::oracle::TreeOracle::new(&crate::oracle::OracleOptions {
        extra_ignore_rules: Vec::new(),
        compare_mode: cfg!(unix),
    })?;
    let converged = |ctx: &Ctx, what: &str| {
        ctx.wait_until(Duration::from_secs(90), what, || {
            alpha_db.queue_drained()
                && beta_db.queue_drained()
                && [&alpha_local, &beta_local].iter().all(|local| {
                    oracle
                        .compare(local, &shared_cloud)
                        .is_ok_and(|report| report.is_clean())
                })
        })
    };

    write_file(
        &alpha_local.join("doc.txt"),
        "the version both start from\n",
    )?;
    ctx.wait_exists(&beta_local.join("doc.txt"), CONVERGE_TIMEOUT)?;
    converged(ctx, "the first version on both devices")?;

    // Both devices save while nothing is released, so both uploads
    // start in the same tick.
    ctx.cli().pause()?;
    write_file(&alpha_local.join("doc.txt"), "the edit made on alpha\n")?;
    write_file(&beta_local.join("doc.txt"), "the edit made on beta\n")?;
    std::thread::sleep(Duration::from_secs(3));
    ctx.cli().resume()?;
    ctx.wait_until(
        CONVERGE_TIMEOUT,
        "a conflict copy in the cloud folder",
        || conflict_copy_exists(&shared_cloud, "doc"),
    )?;
    converged(ctx, "both devices to hold what the cloud holds")?;

    for (label, tree) in [
        ("alpha", &alpha_local),
        ("beta", &beta_local),
        ("the cloud folder", &shared_cloud),
    ] {
        for edit in ["the edit made on alpha\n", "the edit made on beta\n"] {
            ensure!(
                tree_contains_content(tree, edit.as_bytes()),
                "{label} lost {edit:?}"
            );
        }
        let copies = crate::scenario::conflict_copies(tree, "doc").count();
        ensure!(
            copies == 1,
            "{label} holds {copies} conflict copies of doc.txt, not one"
        );
    }
    // Which of the two the daemon logs depends on which upload reached
    // the cloud first, and on whether the other one saw it in time.
    ctx.allow_warning("Resolved concurrent divergence by keeping both versions");
    ctx.allow_warning("An upload replaced a version another writer had just put in the cloud");
    ctx.set_oracle(OracleMode::Skip(
        "profiles use their own roots; compared explicitly above".to_string(),
    ));
    Ok(())
}

fn nested_profile_does_not_run(ctx: &mut Ctx) -> Result<(), Failure> {
    let outer_local = ctx.sandbox.root.join("outer-local");
    let outer_cloud = ctx.sandbox.root.join("cloud").join("Outer");
    let inner_local = outer_local.join("inner");
    let inner_cloud = ctx.sandbox.root.join("cloud").join("Inner");
    // A file edited by hand: `vapor profiles add` refuses this pair.
    let profiles = serde_json::json!([
        {
            "id": "outer",
            "enabled": true,
            "localRoot": outer_local.to_string_lossy(),
            "cloudRoot": outer_cloud.to_string_lossy(),
        },
        {
            "id": "inner",
            "enabled": true,
            "localRoot": inner_local.to_string_lossy(),
            "cloudRoot": inner_cloud.to_string_lossy(),
        }
    ]);
    ctx.cli().config_set("profiles", &profiles.to_string())?;
    // The state of the whole daemon is the worst one of its profiles,
    // so it does not say `running` here.
    let home = ctx.primary.clone();
    let kind = ctx.paths.daemon_kind;
    ctx.start_daemon_in(&home, kind, false)?;
    ctx.allow_warning("Suspending a profile that cannot run as configured");
    let cli = ctx.cli();
    let profile = |id: &str| {
        cli.status()?
            .profiles
            .into_iter()
            .find(|profile| profile.id == id)
    };
    ctx.wait_until(CONVERGE_TIMEOUT, "outer to run", || {
        profile("outer").is_some_and(|outer| outer.run.state == "running")
    })?;
    let inner = profile("inner").ok_or_else(|| Failure::new("status does not list inner"))?;
    ensure!(
        inner.suspended,
        "the nested profile must not run: {:?}",
        inner.run
    );
    ensure!(
        inner
            .run
            .reason
            .contains("overlaps the one of profile `outer`"),
        "the reason does not name the other profile: {}",
        inner.run.reason
    );

    write_file(&outer_local.join("note.txt"), "outer payload\n")?;
    ctx.wait_exists(&outer_cloud.join("note.txt"), CONVERGE_TIMEOUT)?;
    ensure!(
        !inner_local.exists() && !inner_cloud.exists(),
        "a profile that does not run made one of its folders"
    );

    let oracle = crate::oracle::TreeOracle::new(&crate::oracle::OracleOptions {
        extra_ignore_rules: Vec::new(),
        compare_mode: cfg!(unix),
    })?;
    let report = oracle.compare(&outer_local, &outer_cloud)?;
    ensure!(report.is_clean(), "profile outer: {}", report.summary(10));
    ctx.set_oracle(OracleMode::Skip(
        "the profiles use their own roots; the one that runs is compared above".to_string(),
    ));
    Ok(())
}

fn pause_one_profile(ctx: &mut Ctx) -> Result<(), Failure> {
    let alpha_local = ctx.sandbox.root.join("alpha-local");
    let alpha_cloud = ctx.sandbox.root.join("cloud").join("Alpha");
    let beta_local = ctx.sandbox.root.join("beta-local");
    let beta_cloud = ctx.sandbox.root.join("cloud").join("Beta");
    let profiles = serde_json::json!([
        {
            "id": "alpha",
            "name": "Alpha",
            "enabled": true,
            "localRoot": alpha_local.to_string_lossy(),
            "cloudRoot": alpha_cloud.to_string_lossy(),
        },
        {
            "id": "beta",
            "name": "Beta",
            "enabled": true,
            "localRoot": beta_local.to_string_lossy(),
            "cloudRoot": beta_cloud.to_string_lossy(),
        }
    ]);
    ctx.cli().config_set("profiles", &profiles.to_string())?;
    ctx.start_daemon()?;
    let cli = ctx.cli();
    let run_state_of = |id: &str| -> Option<String> {
        cli.status()?
            .profiles
            .into_iter()
            .find(|profile| profile.id == id)
            .map(|profile| profile.run.state)
    };

    // A name with no profile behind it changes nothing, and the answer
    // lists the names there are.
    let unknown = cli.run(&["pause", "--profile", "gamma", "--json"])?;
    ensure!(
        !unknown.success(),
        "a pause for a profile that does not exist was accepted"
    );
    ensure!(
        unknown.stdout.contains("alpha") && unknown.stdout.contains("beta"),
        "the refusal does not list the profiles: {}",
        unknown.combined()
    );

    cli.ok(&["pause", "--profile", "alpha"])?;
    ctx.wait_until(CONVERGE_TIMEOUT, "alpha to report paused", || {
        run_state_of("alpha").as_deref() == Some("paused")
    })?;
    ensure!(
        run_state_of("beta").as_deref() == Some("running"),
        "the pause of alpha reached beta: {:?}",
        run_state_of("beta")
    );

    write_file(&alpha_local.join("a.txt"), "alpha payload\n")?;
    write_file(&beta_local.join("b.txt"), "beta payload\n")?;
    ctx.wait_exists(&beta_cloud.join("b.txt"), CONVERGE_TIMEOUT)?;
    // The comparison of beta's folders is beta's alone.
    cli.ok(&["reconcile", "--profile", "beta"])?;
    ensure!(
        !alpha_cloud.join("a.txt").exists(),
        "the paused profile synced a file"
    );

    cli.ok(&["resume", "--profile", "alpha"])?;
    ctx.wait_exists(&alpha_cloud.join("a.txt"), CONVERGE_TIMEOUT)?;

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

fn profiles_set_changes_one_profile(ctx: &mut Ctx) -> Result<(), Failure> {
    let home = ctx.primary.clone();
    start_primary(ctx)?;
    let cli = ctx.cli();
    let mark = ctx.mark();
    write_file(&home.local.join("here.txt"), "here\n")?;
    ctx.converge_from(&mark, 1, CONVERGE_TIMEOUT)?;
    ctx.wait_exists(&home.cloud.join("here.txt"), CONVERGE_TIMEOUT)?;
    ctx.settle(CONVERGE_TIMEOUT)?;

    let set = cli.json(&[
        "profiles",
        "set",
        DEFAULT_PROFILE_ID,
        "--mode",
        "push-only",
        "--json",
    ])?;
    ensure!(
        set["changed"] == true && set["profile"]["syncMode"] == "push-only",
        "set reports the profile as it is written now: {set}"
    );
    // The daemon that runs starts the profile again in the new mode.
    // No restart is asked for, and the mirror waits for the user. Then
    // a file that only the cloud has is removed there.
    ctx.confirm_one_way(&home)?;
    cli.wait_run_state("running", CONVERGE_TIMEOUT)?;
    let extra = home.cloud.join("only-in-the-cloud.txt");
    write_file(&extra, "extra\n")?;
    ctx.wait_absent(&extra, CONVERGE_TIMEOUT)?;
    ctx.settle(CONVERGE_TIMEOUT)?;
    let Some(status) = cli.status() else {
        return Err(Failure::new("no status after profiles set"));
    };
    ensure!(
        status.restart_required.is_none(),
        "status asks for a restart after profiles set: {:?}",
        status.restart_required
    );
    ensure!(
        !home.local.join("only-in-the-cloud.txt").exists(),
        "a push-only profile took a file from the cloud"
    );

    // The mirror would copy from another local folder, and nothing is
    // there: the change is refused.
    let moved = ctx.sandbox.root.join("moved-local");
    let before = read_string(&home.config_path())?;
    let refused = cli.run(&[
        "profiles",
        "set",
        DEFAULT_PROFILE_ID,
        "--local",
        &moved.to_string_lossy(),
    ])?;
    ensure!(
        !refused.success()
            && refused.stderr.contains("moved-local does not exist")
            && read_string(&home.config_path())? == before,
        "set took a folder that is not there for the mirror to copy from: {}",
        refused.combined()
    );

    // The same path, by an edit of the file. The profile adopted the
    // first folder, so it holds with a question. It makes no folder and
    // deletes nothing.
    ctx.allow_warning("Local root is missing; holding the profile until it returns");
    let mut config: serde_json::Value = serde_json::from_str(&before)
        .map_err(|error| Failure::new(format!("vapor.json is no JSON: {error}")))?;
    let entry = match config["profiles"].get_mut(0) {
        Some(entry) if entry["localRoot"].is_string() => entry,
        _ => &mut config,
    };
    entry["localRoot"] = moved.to_string_lossy().into();
    write_file(&home.config_path(), config.to_string())?;
    // The profile is composed again and parks: it says that its folder
    // is missing, and it asks. A profile that only starts again is not
    // that.
    ctx.wait_until(CONVERGE_TIMEOUT, "the profile to hold", || {
        cli.status().is_some_and(|status| {
            status.profiles.iter().any(|profile| {
                profile.id == DEFAULT_PROFILE_ID
                    && profile.run.state == "error"
                    && profile.run.reason.contains("is missing")
            })
        })
    })?;
    let question =
        crate::scenarios::resilience::wait_open_decision(&cli, "root-missing", CONVERGE_TIMEOUT)?;
    ensure!(
        question["evidence"]["side"] == "local",
        "the question is about another folder: {question}"
    );
    ensure!(!moved.exists(), "a folder that was not adopted was made");
    ensure!(
        home.cloud.join("here.txt").is_file(),
        "a profile whose folder moved away removed a file from the cloud"
    );
    // The folder that the profile adopted, again: it runs.
    cli.ok(&[
        "profiles",
        "set",
        DEFAULT_PROFILE_ID,
        "--local",
        &home.local.to_string_lossy(),
    ])?;
    cli.wait_run_state("running", CONVERGE_TIMEOUT)?;
    ctx.settle(CONVERGE_TIMEOUT)?;
    Ok(())
}

/// S263 and S264. `source` is the folder that the mirror copies from, and
/// `target` the one that it makes equal to it.
fn a_mirror_asks_about_its_empty_source(
    ctx: &mut Ctx,
    mode: &str,
    source: &Path,
    target: &Path,
) -> Result<(), Failure> {
    use vapor_shared::constants::decision::{KIND_ONE_WAY_MODE, OPTION_ENABLE};
    let home = ctx.primary.clone();
    fs::create_dir_all(source)?;
    let files = ["one.txt", "album/two.txt"];
    for name in files {
        write_file(&target.join(name), "kept\n")?;
    }
    ctx.configure_scope(&home)?;
    let cli = ctx.cli();
    let yes = |question: &serde_json::Value| -> Result<(), Failure> {
        cli.ok(&[
            "decisions",
            "resolve",
            &question["id"].to_string(),
            "--choose",
            OPTION_ENABLE,
        ])
        .map(drop)
    };
    // The user says yes to the mirror before the daemon saw a folder.
    let set = cli.json(&[
        "profiles",
        "set",
        DEFAULT_PROFILE_ID,
        "--mode",
        mode,
        "--json",
    ])?;
    yes(&set["question"])?;

    let kind = ctx.paths.daemon_kind;
    let daemon = ctx.start_daemon_in(&home, kind, false)?;
    let every_file = || files.iter().all(|name| target.join(name).is_file());
    let mut asked = None;
    ctx.wait_until(
        CONVERGE_TIMEOUT,
        "a question about the empty folder, or a file that is gone",
        || {
            asked = open_decisions(&cli)
                .unwrap_or_default()
                .into_iter()
                .find(|decision| decision["kind"] == KIND_ONE_WAY_MODE);
            asked.is_some() || !every_file()
        },
    )?;
    ensure!(
        every_file(),
        "{mode} removed the files of the other side for an empty folder"
    );
    let asked = asked.unwrap_or_default();
    let words = asked["question"].as_str().unwrap_or_default();
    ensure!(
        words.contains("has nothing to sync.") && words.contains("all its files are deleted"),
        "the question does not say what the empty folder does: {words}"
    );

    ctx.stop_daemon(daemon)?;
    ctx.start_daemon_in(&home, kind, false)?;
    // Longer than the first check of both roots.
    std::thread::sleep(Duration::from_secs(8));
    let again = open_decisions(&cli)?;
    ensure!(
        every_file() && again.len() == 1 && again[0]["id"] == asked["id"],
        "a restart changed the question: {again:?}"
    );

    yes(&asked)?;
    ctx.wait_until(CONVERGE_TIMEOUT, "the mirror to run", || {
        files.iter().all(|name| !target.join(name).exists())
    })?;
    cli.wait_run_state("running", CONVERGE_TIMEOUT)?;
    ctx.settle(CONVERGE_TIMEOUT)?;
    ctx.allow_warning("A one-way mode needs the user's confirmation");
    Ok(())
}

fn a_yes_is_for_the_folder_that_was_there(ctx: &mut Ctx) -> Result<(), Failure> {
    use vapor_shared::constants;
    use vapor_shared::constants::decision::{KIND_ONE_WAY_MODE, OPTION_ENABLE};
    let home = ctx.primary.clone();
    let cli = ctx.cli();
    // Three mirrors of one daemon, by the name of the profile. The yes to
    // each one comes while no daemon runs.
    let folder = |side: &str, id: &str| home.dir.join(format!("{side}-{id}"));
    let add_with_a_yes = |id: &str, mode: &str| -> Result<(), Failure> {
        let added = cli.json(&[
            "profiles",
            "add",
            "--id",
            id,
            "--provider",
            constants::provider::FILESYSTEM,
            "--local",
            &folder("local", id).to_string_lossy(),
            "--cloud",
            &folder("cloud", id).to_string_lossy(),
            "--mode",
            mode,
            "--json",
        ])?;
        cli.ok(&[
            "decisions",
            "resolve",
            &added["question"]["id"].to_string(),
            "--profile",
            id,
            "--choose",
            OPTION_ENABLE,
        ])
        .map(drop)
    };
    for id in ["same", "other"] {
        write_file(&folder("local", id).join("mine.txt"), "mine\n")?;
        write_file(&folder("cloud", id).join("extra.txt"), "extra\n")?;
        add_with_a_yes(id, constants::sync_mode::PUSH_ONLY)?;
        fs::rename(folder("local", id), folder("away", id))?;
    }
    write_file(&folder("local", "other").join("theirs.txt"), "theirs\n")?;
    // The one file of the cloud is hidden by a rule of this device.
    let hidden = folder("local", "hidden");
    write_file(&hidden.join(".vaporignore"), ".vaporignore\n*.txt\n")?;
    write_file(&hidden.join("notes.md"), "notes\n")?;
    write_file(&folder("cloud", "hidden").join("a.txt"), "a\n")?;
    add_with_a_yes("hidden", constants::sync_mode::PULL_ONLY)?;

    let extra = |id: &str| folder("cloud", id).join("extra.txt");
    let asked_by = |id: &str| -> Result<Vec<serde_json::Value>, Failure> {
        let mut open = open_decisions(&cli)?;
        open.retain(|decision| {
            decision["profileId"] == id && decision["kind"] == KIND_ONE_WAY_MODE
        });
        Ok(open)
    };
    // Each start says one time that the folder of `same` is away.
    const MISSING: &str =
        "Local root is missing; holding the profile until it returns. profile_id=same ";
    ctx.allow_warning(MISSING);
    let kind = ctx.paths.daemon_kind;
    let daemon = ctx.start_daemon_in(&home, kind, false)?;
    ctx.wait_until(
        CONVERGE_TIMEOUT,
        "a question about the other folder, or a file that is gone",
        || asked_by("other").is_ok_and(|asked| !asked.is_empty()) || !extra("other").exists(),
    )?;
    ensure!(
        extra("other").is_file(),
        "the mirror removed a file of the cloud for a folder that the user did not confirm"
    );
    let asked = asked_by("other")?;
    let words = asked[0]["question"].as_str().unwrap_or_default();
    ensure!(
        words.contains("is not the one that you confirmed"),
        "the question does not say that the folder is another one: {words}"
    );
    ctx.wait_until(
        CONVERGE_TIMEOUT,
        "a question about the hidden files, or a file that is gone",
        || {
            asked_by("hidden").is_ok_and(|asked| {
                asked.iter().any(|asked| {
                    let words = asked["question"].as_str().unwrap_or_default();
                    words.contains("has nothing to sync.")
                })
            }) || !hidden.join("notes.md").exists()
        },
    )?;
    ctx.stop_daemon(daemon)?;
    ctx.start_daemon_in(&home, kind, false)?;

    // Longer than the first look at both roots of each profile.
    std::thread::sleep(Duration::from_secs(8));
    // The folder that was away is the one of the yes.
    let log = home.daemon_log();
    let said_missing = || {
        fs::read_to_string(&log)
            .unwrap_or_default()
            .matches(MISSING)
            .count()
    };
    let said_before = said_missing();
    ensure!(
        extra("same").is_file() && !folder("local", "same").exists(),
        "a mirror whose folder is away removed a file, or made the folder"
    );
    fs::rename(folder("away", "same"), folder("local", "same"))?;
    ctx.wait_absent(&extra("same"), CONVERGE_TIMEOUT)?;
    ctx.wait_exists(&folder("cloud", "same").join("mine.txt"), CONVERGE_TIMEOUT)?;
    ensure!(
        asked_by("same")?.is_empty(),
        "the mirror asked again for the folder that the user confirmed"
    );
    ensure!(
        said_before == 2 && said_missing() == said_before,
        "the log says {said_before} times that the folder is away before it was back, and {} \
         times after",
        said_missing()
    );
    ensure!(
        extra("other").is_file()
            && asked_by("other")? == asked
            && hidden.join("notes.md").is_file()
            && asked_by("hidden")?.len() == 1,
        "a restart changed a question, or ran a mirror"
    );

    // The profile adopted the other folder. It gets empty, and the user
    // answers the question that they read before.
    let resolve = |question: &serde_json::Value| {
        let id = question["id"].to_string();
        cli.run(&[
            "decisions",
            "resolve",
            &id,
            "--profile",
            "other",
            "--choose",
            OPTION_ENABLE,
        ])
    };
    fs::remove_file(folder("local", "other").join("theirs.txt"))?;
    let refused = resolve(&asked[0])?;
    let now = asked_by("other")?;
    let words = now[0]["question"].as_str().unwrap_or_default();
    ensure!(
        !refused.success()
            && now[0]["id"] != asked[0]["id"]
            && words.contains("has nothing to sync."),
        "a yes for a folder that got empty: {}; the question is now: {words}",
        refused.combined()
    );
    ensure!(
        extra("other").is_file(),
        "the mirror removed a file on a yes that was refused"
    );
    // The number stands for the text that the user read, and is over with it.
    let refused = resolve(&asked[0])?;
    ensure!(
        !refused.success() && extra("other").is_file() && asked_by("other")? == now,
        "a yes by the number of a text that is gone: {}",
        refused.combined()
    );
    write_file(&folder("local", "other").join("theirs.txt"), "theirs\n")?;
    let counted = resolve(&now[0])?;
    ensure!(counted.success(), "the yes: {}", counted.combined());
    ctx.wait_absent(&extra("other"), CONVERGE_TIMEOUT)?;
    ctx.wait_exists(
        &folder("cloud", "other").join("theirs.txt"),
        CONVERGE_TIMEOUT,
    )?;
    ctx.allow_warning("A one-way mode needs the user's confirmation");
    Ok(())
}

fn one_question_for_an_empty_source(ctx: &mut Ctx) -> Result<(), Failure> {
    use vapor_shared::constants;
    use vapor_shared::constants::decision::{KIND_ONE_WAY_MODE, OPTION_ENABLE};
    use vapor_shared::constants::sync_mode::{PULL_ONLY, PUSH_ONLY};
    const FILES: [&str; 2] = ["one.txt", "album/two.txt"];
    let home = ctx.primary.clone();
    let cli = ctx.cli();
    let folder = |side: &str, id: &str| home.dir.join(format!("{side}-{id}"));
    // The setup of a surface: the profile, and its question in the answer.
    let set_up = |id: &str, mode: &str| -> Result<serde_json::Value, Failure> {
        let (source, target) = match mode {
            PULL_ONLY => ("cloud", "local"),
            _ => ("local", "cloud"),
        };
        fs::create_dir_all(folder(source, id))?;
        for name in FILES {
            write_file(&folder(target, id).join(name), "kept\n")?;
        }
        let mut added = cli.json(&[
            "profiles",
            "add",
            "--id",
            id,
            "--provider",
            constants::provider::FILESYSTEM,
            "--local",
            &folder("local", id).to_string_lossy(),
            "--cloud",
            &folder("cloud", id).to_string_lossy(),
            "--mode",
            mode,
            "--json",
        ])?;
        Ok(added["question"].take())
    };
    let yes = |id: &str, question: &serde_json::Value| -> Result<(), Failure> {
        cli.ok(&[
            "decisions",
            "resolve",
            &question["id"].to_string(),
            "--profile",
            id,
            "--mark",
            question["mark"].as_str().unwrap_or_default(),
            "--choose",
            OPTION_ENABLE,
        ])
        .map(drop)
    };
    let asked_by = |id: &str| -> Result<Vec<serde_json::Value>, Failure> {
        let mut all = cli.json(&["decisions", "list", "--all", "--json"])?;
        let mut asked = match all["decisions"].take() {
            serde_json::Value::Array(asked) => asked,
            other => return Err(Failure::new(format!("no list of questions: {other}"))),
        };
        asked.retain(|asked| asked["profileId"] == id && asked["kind"] == KIND_ONE_WAY_MODE);
        Ok(asked)
    };
    let has_its_files = |folder: &Path| FILES.iter().all(|name| folder.join(name).is_file());
    let is_a_copy = |folder: &Path| FILES.iter().all(|name| !folder.join(name).exists());

    let pull = set_up("pull", PULL_ONLY)?;
    yes("pull", &pull)?;
    // Another empty folder takes the path, as the place of a disk that left.
    let swapped = set_up("swapped", PUSH_ONLY)?;
    yes("swapped", &swapped)?;
    fs::rename(folder("local", "swapped"), folder("away", "swapped"))?;
    fs::create_dir(folder("local", "swapped"))?;

    let kind = ctx.paths.daemon_kind;
    let daemon = ctx.start_daemon_in(&home, kind, false)?;
    let asks_again = || -> Result<bool, Failure> {
        let asked = asked_by("swapped")?;
        Ok(asked.iter().any(|asked| asked["choice"].is_null()))
    };
    let cloud_of_swapped = folder("cloud", "swapped");
    ctx.wait_until(
        CONVERGE_TIMEOUT,
        "a question about the other empty folder, or a file that is gone",
        || asks_again().unwrap_or_default() || !has_its_files(&cloud_of_swapped),
    )?;
    ensure!(
        has_its_files(&cloud_of_swapped),
        "the mirror removed files for a folder that the user did not confirm"
    );
    ctx.wait_until(CONVERGE_TIMEOUT, "the pull-only mirror to run", || {
        is_a_copy(&folder("local", "pull")) || asked_by("pull").is_ok_and(|asked| asked.len() > 1)
    })?;
    let asked = asked_by("pull")?;
    ensure!(
        asked.len() == 1,
        "the user answered the question of the setup, and was asked again: {asked:?}"
    );

    // The daemon takes the folder while the user reads the question.
    let push = set_up("push", PUSH_ONLY)?;
    // No setup looked into this folder: the daemon is the first to ask.
    fs::create_dir_all(folder("local", "edited"))?;
    for name in FILES {
        write_file(&folder("cloud", "edited").join(name), "kept\n")?;
    }
    let mut config: serde_json::Value = serde_json::from_str(&read_string(&home.config_path())?)
        .map_err(|error| Failure::new(format!("vapor.json does not parse: {error}")))?;
    config["profiles"]
        .as_array_mut()
        .ok_or_else(|| Failure::new("vapor.json has no list of profiles"))?
        .push(serde_json::json!({
            "id": "edited",
            "provider": constants::provider::FILESYSTEM,
            "localRoot": folder("local", "edited").to_string_lossy(),
            "cloudRoot": folder("cloud", "edited").to_string_lossy(),
            "syncMode": PUSH_ONLY,
        }));
    write_file(&home.config_path(), config.to_string())?;
    ctx.wait_until(
        CONVERGE_TIMEOUT,
        "the question about the edited file",
        || asked_by("edited").is_ok_and(|asked| !asked.is_empty()),
    )?;
    std::thread::sleep(Duration::from_secs(8));
    ensure!(
        has_its_files(&folder("cloud", "push")) && has_its_files(&folder("cloud", "edited")),
        "the mirror ran before the user said yes"
    );
    yes("push", &push)?;
    ctx.wait_until(CONVERGE_TIMEOUT, "the push-only mirror to run", || {
        is_a_copy(&folder("cloud", "push"))
    })?;

    ctx.stop_daemon(daemon)?;
    ctx.start_daemon_in(&home, kind, false)?;
    // Longer than the first look at both roots of each profile.
    std::thread::sleep(Duration::from_secs(8));
    for (id, question) in [("pull", &pull), ("push", &push)] {
        let asked = asked_by(id)?;
        ensure!(
            asked.len() == 1 && asked[0]["id"] == question["id"],
            "{id} asked more than the question of its setup: {asked:?}"
        );
        ensure!(
            question["evidence"]["asksAgain"] == "nothing-syncs",
            "the question of {id} does not say that nothing is in the folder: {question}"
        );
    }
    // The first question of a profile has the number 1, also when it went.
    let asked = asked_by("edited")?;
    ensure!(
        asked.len() == 1
            && asked[0]["id"] == 1
            && asked[0]["evidence"]["asksAgain"] == "nothing-syncs",
        "the mirror of the edited file asked more than one question: {asked:?}"
    );
    ensure!(
        asks_again()? && has_its_files(&cloud_of_swapped),
        "a restart ran the mirror of the other folder, or closed its question"
    );
    ctx.allow_warning("A one-way mode needs the user's confirmation");
    Ok(())
}

/// The open questions of the primary profile. A state database that the
/// command could not read is an error: its questions are unknown, not
/// gone.
pub(crate) fn open_decisions(cli: &crate::cli::Cli) -> Result<Vec<serde_json::Value>, Failure> {
    let report = cli.json(&["decisions", "list", "--json"])?;
    let skipped = &report["skippedProfiles"];
    ensure!(
        skipped.as_array().is_some_and(Vec::is_empty),
        "vapor decisions could not read the profiles {skipped}"
    );
    Ok(report["decisions"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|decision| decision["choice"].is_null())
        .cloned()
        .collect())
}

fn new_cloud_folder_path(ctx: &mut Ctx) -> Result<(), Failure> {
    let home = ctx.primary.clone();
    start_primary(ctx)?;
    let cli = ctx.cli();
    let mark = ctx.mark();
    write_file(&home.local.join("kept.txt"), "kept\n")?;
    ctx.converge_from(&mark, 1, CONVERGE_TIMEOUT)?;
    ctx.wait_exists(&home.cloud.join("kept.txt"), CONVERGE_TIMEOUT)?;
    ctx.settle(CONVERGE_TIMEOUT)?;

    // A cloud folder path that names no folder is a first contact:
    // the folder is made, adopted, and filled from the device.
    let made_or_filled =
        |ctx: &Ctx, folder: &Path, before: &Path, how: &str| -> Result<(), Failure> {
            ctx.wait_exists(&folder.join("kept.txt"), CONVERGE_TIMEOUT)?;
            cli.wait_run_state("running", CONVERGE_TIMEOUT)?;
            ctx.settle(CONVERGE_TIMEOUT)?;
            let open = open_decisions(&cli)?;
            ensure!(open.is_empty(), "{how} opened a question: {open:?}");
            ensure!(
                folder.join(".vapor-root").is_file(),
                "{how}: the new cloud folder was not adopted"
            );
            ensure!(
                home.local.join("kept.txt").is_file() && before.join("kept.txt").is_file(),
                "{how} removed a file from the device or from the cloud folder before"
            );
            let trash = cli.json(&["trash", "list", "--json"])?;
            ensure!(
                trash["entries"].as_array().is_some_and(Vec::is_empty),
                "{how} put a file in the trash: {trash}"
            );
            Ok(())
        };
    let second = ctx.sandbox.root.join("cloud-second");
    cli.ok(&[
        "profiles",
        "set",
        DEFAULT_PROFILE_ID,
        "--cloud",
        &second.to_string_lossy(),
    ])?;
    made_or_filled(ctx, &second, &home.cloud, "vapor profiles set --cloud")?;
    // The profile syncs with the new folder, and not with the one
    // before.
    write_file(&home.local.join("after.txt"), "after\n")?;
    ctx.wait_exists(&second.join("after.txt"), CONVERGE_TIMEOUT)?;
    ctx.settle(CONVERGE_TIMEOUT)?;
    ensure!(
        !home.cloud.join("after.txt").exists(),
        "the profile still writes to the cloud folder that it left"
    );

    // An edit of the file by hand follows the same rule.
    let third = ctx.sandbox.root.join("cloud-third");
    let mut config: serde_json::Value = serde_json::from_str(&read_string(&home.config_path())?)
        .map_err(|error| Failure::new(format!("vapor.json does not parse: {error}")))?;
    let entry = match config["profiles"].get_mut(0) {
        Some(entry) if entry["cloudRoot"].is_string() => entry,
        _ => &mut config,
    };
    entry["cloudRoot"] = serde_json::Value::String(third.to_string_lossy().into_owned());
    write_file(&home.config_path(), config.to_string())?;
    made_or_filled(ctx, &third, &second, "an edit of vapor.json")?;
    ensure!(
        third.join("after.txt").is_file(),
        "the new cloud folder does not hold every file of the device"
    );
    ensure!(
        second.join("after.txt").is_file() && home.cloud.join("kept.txt").is_file(),
        "a cloud folder that the profile left lost a file"
    );

    // A path that names a folder that exists is a folder that the
    // profile did not adopt: it asks, and nothing syncs with it.
    let taken = ctx.sandbox.root.join("cloud-taken");
    write_file(&taken.join("theirs.txt"), "theirs\n")?;
    cli.ok(&[
        "profiles",
        "set",
        DEFAULT_PROFILE_ID,
        "--cloud",
        &taken.to_string_lossy(),
    ])?;
    let question =
        crate::scenarios::resilience::wait_open_decision(&cli, "root-replaced", CONVERGE_TIMEOUT)?;
    ensure!(
        question["evidence"]["side"] == "cloud",
        "the question is about another folder: {question}"
    );
    wait::hold_for(
        Duration::from_secs(5),
        "nothing syncs with a cloud folder that was not adopted",
        || !taken.join("kept.txt").exists() && !home.local.join("theirs.txt").exists(),
    )?;
    ctx.allow_warning("Sync root replaced");

    // The adopted folder again: the question goes and the profile runs.
    cli.ok(&[
        "profiles",
        "set",
        DEFAULT_PROFILE_ID,
        "--cloud",
        &third.to_string_lossy(),
    ])?;
    cli.wait_run_state("running", CONVERGE_TIMEOUT)?;
    ctx.wait_until(CONVERGE_TIMEOUT, "the question to be withdrawn", || {
        open_decisions(&cli).is_ok_and(|open| open.is_empty())
    })?;
    ctx.settle(CONVERGE_TIMEOUT)?;

    let oracle = crate::oracle::TreeOracle::new(&crate::oracle::OracleOptions {
        extra_ignore_rules: Vec::new(),
        compare_mode: cfg!(unix),
    })?;
    let report = oracle.compare(&home.local, &third)?;
    ensure!(report.is_clean(), "{}", report.summary(10));
    ctx.set_oracle(OracleMode::Skip(
        "the profile ends on another cloud folder; compared explicitly above".to_string(),
    ));
    Ok(())
}

/// What a stop in the middle of a deletion leaves: the file is in the
/// comparing area of this install and `profile` in the cloud folder
/// `cloud`, under its path. Returns where it is.
fn left_by_a_stopped_deletion(
    ctx: &Ctx,
    cloud: &Path,
    profile: &str,
    path: &str,
    contents: &str,
) -> Result<PathBuf, Failure> {
    let config: serde_json::Value = serde_json::from_str(&read_string(&ctx.primary.config_path())?)
        .map_err(|error| Failure::new(format!("vapor.json: {error}")))?;
    let install = config["deviceId"]
        .as_str()
        .and_then(vapor_shared::runtime_paths::volume_trash_scope)
        .ok_or_else(|| Failure::new("vapor.json holds no device id"))?;
    let taken = vapor_providers::filesystem::cloud_trash_root(cloud)
        .join(vapor_shared::constants::provider::CLOUD_TRASH_COMPARING_DIRECTORY)
        .join(install)
        .join(profile)
        .join("0123456789abcdef-0")
        .join(path);
    write_file(&taken, contents)?;
    Ok(taken)
}

fn left_cloud_folder_gets_its_file_back(ctx: &mut Ctx) -> Result<(), Failure> {
    let home = ctx.primary.clone();
    let first = start_primary(ctx)?;
    let cli = ctx.cli();
    let mark = ctx.mark();
    write_file(&home.local.join("kept.txt"), "kept\n")?;
    ctx.converge_from(&mark, 1, CONVERGE_TIMEOUT)?;
    ctx.wait_exists(&home.cloud.join("kept.txt"), CONVERGE_TIMEOUT)?;
    ctx.settle(CONVERGE_TIMEOUT)?;
    let set_cloud = |cloud: &Path| {
        cli.ok(&[
            "profiles",
            "set",
            DEFAULT_PROFILE_ID,
            "--cloud",
            &cloud.to_string_lossy(),
        ])
        .map(|_| ())
    };

    // The daemon runs, and the profile leaves the folder.
    let stopped = |ctx: &Ctx, cloud: &Path, path: &str| {
        left_by_a_stopped_deletion(ctx, cloud, DEFAULT_PROFILE_ID, path, "taken out\n")
    };
    stopped(ctx, &home.cloud, "docs/gone.txt")?;
    let name_is_taken = stopped(ctx, &home.cloud, "kept.txt")?;
    let second = ctx.sandbox.root.join("cloud-second");
    set_cloud(&second)?;
    ctx.wait_exists(&second.join("kept.txt"), CONVERGE_TIMEOUT)?;
    ctx.wait_exists(&home.cloud.join("docs/gone.txt"), CONVERGE_TIMEOUT)?;
    ctx.wait_absent(&name_is_taken, CONVERGE_TIMEOUT)?;
    ensure!(
        read_string(&home.cloud.join("docs/gone.txt"))? == "taken out\n"
            && read_string(&home.cloud.join("kept.txt"))? == "kept\n",
        "a file of the folder that the profile left is not as it was"
    );
    let beside = fs::read_dir(&home.cloud)?
        .flatten()
        .filter(|entry| {
            entry
                .file_name()
                .to_string_lossy()
                .starts_with("kept~restored-")
                && read_string(&entry.path()).is_ok_and(|text| text == "taken out\n")
        })
        .count();
    ensure!(
        beside == 1,
        "the file whose name is taken is not next to it"
    );
    ctx.settle(CONVERGE_TIMEOUT)?;

    // The disk of the second folder is away when the profile leaves it.
    ctx.stop_daemon(first)?;
    stopped(ctx, &second, "later.txt")?;
    let away = ctx.sandbox.root.join("cloud-away");
    fs::rename(&second, &away)?;
    let third = ctx.sandbox.root.join("cloud-third");
    set_cloud(&third)?;
    let without_the_disk = ctx.start_daemon()?;
    ctx.wait_exists(&third.join("kept.txt"), CONVERGE_TIMEOUT)?;
    ctx.settle(CONVERGE_TIMEOUT)?;
    ctx.stop_daemon(without_the_disk)?;
    ensure!(
        !second.exists() && !away.join("later.txt").exists(),
        "the daemon made a folder where the disk was"
    );
    fs::rename(&away, &second)?;
    ctx.start_daemon()?;
    ctx.wait_exists(&second.join("later.txt"), CONVERGE_TIMEOUT)?;
    ctx.settle(CONVERGE_TIMEOUT)?;
    for path in ["docs/gone.txt", "later.txt"] {
        ensure!(
            !home.local.join(path).exists() && !third.join(path).exists(),
            "{path} of a folder that the profile left came into the profile"
        );
    }

    let oracle = crate::oracle::TreeOracle::new(&crate::oracle::OracleOptions {
        extra_ignore_rules: Vec::new(),
        compare_mode: cfg!(unix),
    })?;
    let report = oracle.compare(&home.local, &third)?;
    ensure!(report.is_clean(), "{}", report.summary(10));
    ctx.set_oracle(OracleMode::Skip(
        "the profile ends on another cloud folder; compared explicitly above".to_string(),
    ));
    Ok(())
}

fn a_mode_set_from_an_app_gives_its_question(ctx: &mut Ctx) -> Result<(), Failure> {
    use vapor_shared::constants::decision::{KIND_ONE_WAY_MODE, OPTION_ENABLE};
    let home = ctx.primary.clone();
    start_primary(ctx)?;
    let cli = ctx.cli();
    let mark = ctx.mark();
    write_file(&home.local.join("synced.txt"), "synced\n")?;
    ctx.converge_from(&mark, 1, CONVERGE_TIMEOUT)?;
    ctx.wait_exists(&home.cloud.join("synced.txt"), CONVERGE_TIMEOUT)?;
    ctx.settle(CONVERGE_TIMEOUT)?;

    let set = ["profiles", "set", DEFAULT_PROFILE_ID, "--stdin", "--json"];
    let answer = cli.json_given(&set, &serde_json::json!({ "mode": "pull-only" }))?;
    let question = answer["question"].clone();
    ensure!(
        answer["changed"] == true
            && question["kind"] == KIND_ONE_WAY_MODE
            && question["options"][0]["key"] == OPTION_ENABLE
            && question["options"][0]["loss"] == "permanent",
        "the answer of set has no question to show: {answer}"
    );
    // The daemon composes the profile again and holds it behind that
    // same question: there is one, whoever asked first.
    ctx.wait_until(
        CONVERGE_TIMEOUT,
        "the profile to hold for the answer",
        || {
            cli.status().is_some_and(|status| {
                status.profiles.iter().any(|profile| {
                    profile.id == DEFAULT_PROFILE_ID
                        && profile.run.state == "error"
                        && profile
                            .run
                            .reason
                            .contains("pull-only needs your confirmation")
                })
            })
        },
    )?;
    let open = open_decisions(&cli)?;
    ensure!(
        open.len() == 1 && open[0]["id"] == question["id"] && open[0]["mark"] == question["mark"],
        "the daemon asks another question than set gave: {open:?} / {question}"
    );
    let only_here = home.local.join("only-here.txt");
    write_file(&only_here, "a mirror removes me\n")?;
    wait::hold_for(
        Duration::from_secs(5),
        "a mirror with no answer removes nothing",
        || only_here.exists(),
    )?;

    // The answer by the mark of the question in the answer of set.
    cli.json(&[
        "decisions",
        "resolve",
        &question["id"].to_string(),
        "--profile",
        DEFAULT_PROFILE_ID,
        "--choose",
        OPTION_ENABLE,
        "--mark",
        question["mark"].as_str().unwrap_or_default(),
        "--json",
    ])?;
    cli.wait_run_state("running", CONVERGE_TIMEOUT)?;
    ctx.wait_absent(&only_here, CONVERGE_TIMEOUT)?;
    ctx.settle(CONVERGE_TIMEOUT)?;
    let trash = cli.json(&["trash", "list", "--json"])?;
    ensure!(
        trash["entries"].as_array().is_some_and(|entries| {
            entries
                .iter()
                .any(|entry| entry["originalPath"].as_str() == only_here.to_str())
        }),
        "what the mirror removed is not in the trash: {trash}"
    );

    let back = cli.json_given(&set, &serde_json::json!({ "mode": "two-way" }))?;
    ensure!(
        back.get("question").is_none(),
        "two-way gave a question: {back}"
    );
    cli.wait_run_state("running", CONVERGE_TIMEOUT)?;
    ctx.settle(CONVERGE_TIMEOUT)?;
    // Set gives the question, or the daemon that reads the new mode asks it
    // before that and writes its warning.
    ctx.allow_warning("A one-way mode needs the user's confirmation");
    Ok(())
}

fn a_new_cloud_folder_from_stdin_keeps_its_letters(ctx: &mut Ctx) -> Result<(), Failure> {
    use crate::scenarios::folders::ONE_LETTER;
    let home = ctx.primary.clone();
    start_primary(ctx)?;
    let cli = ctx.cli();
    let mark = ctx.mark();
    write_file(&home.local.join("kept.txt"), "kept\n")?;
    ctx.converge_from(&mark, 1, CONVERGE_TIMEOUT)?;
    ctx.wait_exists(&home.cloud.join("kept.txt"), CONVERGE_TIMEOUT)?;
    ctx.settle(CONVERGE_TIMEOUT)?;

    let parent = ctx.sandbox.root.join("clouds");
    fs::create_dir_all(&parent)?;
    let given = parent.join(ONE_LETTER);
    let given_text = given.to_string_lossy().into_owned();
    let answer = cli.json_given(
        &["profiles", "set", DEFAULT_PROFILE_ID, "--stdin", "--json"],
        &serde_json::json!({ "cloud": given_text }),
    )?;
    ensure!(
        answer["profile"]["cloudRoot"].as_str() == Some(given_text.as_str()),
        "set wrote another cloud folder: {answer}"
    );
    ctx.wait_exists(&given.join("kept.txt"), CONVERGE_TIMEOUT)?;
    cli.wait_run_state("running", CONVERGE_TIMEOUT)?;
    ctx.settle(CONVERGE_TIMEOUT)?;
    let open = open_decisions(&cli)?;
    ensure!(
        open.is_empty(),
        "a new cloud folder opened a question: {open:?}"
    );

    // The letters, byte for byte: in vapor.json and on the disk.
    let config: serde_json::Value = serde_json::from_str(&read_string(&home.config_path())?)
        .map_err(|error| Failure::new(format!("vapor.json does not parse: {error}")))?;
    let written = config["profiles"][0]["cloudRoot"]
        .as_str()
        .or(config["cloudRoot"].as_str());
    ensure!(
        written == Some(given_text.as_str()),
        "vapor.json has other letters: {written:?}"
    );
    let made: Vec<Vec<u8>> = fs::read_dir(&parent)?
        .map(|entry| entry.map(|entry| entry.file_name().as_encoded_bytes().to_vec()))
        .collect::<Result<_, _>>()?;
    ensure!(
        made == vec![ONE_LETTER.as_bytes().to_vec()],
        "the cloud folder was made with other letters: {made:?}"
    );

    let oracle = crate::oracle::TreeOracle::new(&crate::oracle::OracleOptions {
        extra_ignore_rules: Vec::new(),
        compare_mode: cfg!(unix),
    })?;
    let report = oracle.compare(&home.local, &given)?;
    ensure!(report.is_clean(), "{}", report.summary(10));
    ctx.set_oracle(OracleMode::Skip(
        "the profile ends on another cloud folder; compared explicitly above".to_string(),
    ));
    Ok(())
}

fn changed_local_folder(ctx: &mut Ctx) -> Result<(), Failure> {
    let home = ctx.primary.clone();
    start_primary(ctx)?;
    let cli = ctx.cli();
    let mark = ctx.mark();
    write_file(&home.local.join("kept.txt"), "kept\n")?;
    ctx.converge_from(&mark, 1, CONVERGE_TIMEOUT)?;
    ctx.wait_exists(&home.cloud.join("kept.txt"), CONVERGE_TIMEOUT)?;
    ctx.settle(CONVERGE_TIMEOUT)?;

    // What the state database holds for the folder that the profile
    // has now: the names of its index rows and of its queued intents.
    let database = ctx.db();
    // The state database spells a path with the separator of the
    // system.
    let separator = std::path::MAIN_SEPARATOR;
    let rows_named = |table: &str, name: &str| {
        database.scalar_i64(&format!(
            "SELECT COUNT(*) FROM {table} WHERE path_text LIKE '%{separator}{name}';"
        ))
    };
    // A change that the profile has not sent when its folder changes:
    // a paused daemon records it in the queue and sends nothing.
    let queue_a_change = |ctx: &Ctx, name: &str| -> Result<(), Failure> {
        cli.pause()?;
        cli.wait_run_state("paused", CONVERGE_TIMEOUT)?;
        write_file(&home.local.join(name), "not sent yet\n")?;
        ctx.wait_until(CONVERGE_TIMEOUT, "the change to be in the queue", || {
            rows_named("queue_intents", name).is_some_and(|rows| rows > 0)
        })
    };
    // The rows of the first folder, by the path that the daemon holds:
    // the folder with its links resolved.
    let first_folder = vapor_shared::paths::canonicalize(&home.local)?
        .to_string_lossy()
        .replace('\'', "''");
    let rows_of_the_first_folder = |table: &str| {
        database.scalar_i64(&format!(
            "SELECT COUNT(*) FROM {table} WHERE instr(path_text, '{first_folder}{separator}') > 0;"
        ))
    };
    let moved = ctx.sandbox.root.join("moved-local");
    write_file(&moved.join("other.txt"), "other\n")?;
    let set_local = |folder: &Path| {
        cli.ok(&[
            "profiles",
            "set",
            DEFAULT_PROFILE_ID,
            "--local",
            &folder.to_string_lossy(),
        ])
    };

    // Another local folder, which exists: the profile adopted the
    // first one, so it holds with a question. Until the answer it
    // keeps what it holds for the first folder.
    // The pause ends when the daemon has taken the new folder, which
    // the question shows: until then the profile of the first folder
    // would send the change.
    queue_a_change(ctx, "first-change.txt")?;
    // The intent and the index row as they are now. An intent that is
    // queued again gets a new id, and a row that is written again gets
    // a new time, so both tell "kept" from "dropped and built again".
    let the_intent = database
        .scalar_i64(&format!(
            "SELECT id FROM queue_intents WHERE path_text LIKE '%{separator}first-change.txt';"
        ))
        .ok_or_else(|| Failure::new("the queued change has no row"))?;
    let the_row_time = database
        .scalar_i64(&format!(
            "SELECT updated_at_ms FROM sync_index WHERE path_text LIKE '%{separator}kept.txt';"
        ))
        .ok_or_else(|| Failure::new("the synced file has no index row"))?;
    let kept_as_they_were = || {
        database.scalar_i64(&format!(
            "SELECT COUNT(*) FROM queue_intents WHERE id = {the_intent};"
        )) == Some(1)
            && database.scalar_i64(&format!(
                "SELECT updated_at_ms FROM sync_index WHERE path_text LIKE '%{separator}kept.txt';"
            )) == Some(the_row_time)
    };
    set_local(&moved)?;
    let question =
        crate::scenarios::resilience::wait_open_decision(&cli, "root-replaced", CONVERGE_TIMEOUT)?;
    ensure!(
        question["evidence"]["side"] == "local",
        "the question is about another folder: {question}"
    );
    cli.resume()?;
    wait::hold_for(
        Duration::from_secs(5),
        "the index and the queue of the first folder stay until the answer, and nothing syncs",
        || kept_as_they_were() && !home.cloud.join("other.txt").exists(),
    )?;
    ctx.allow_warning("Sync root replaced");

    // The path set back before the answer loses nothing. The daemon is
    // paused for the change, so that the queue can be read before the
    // profile sends what is in it: the question goes, and the intent
    // and the index row are the ones from before.
    cli.pause()?;
    cli.wait_run_state("paused", CONVERGE_TIMEOUT)?;
    set_local(&home.local)?;
    ctx.wait_until(CONVERGE_TIMEOUT, "the question to be withdrawn", || {
        open_decisions(&cli).is_ok_and(|open| open.is_empty())
    })?;
    ensure!(
        kept_as_they_were(),
        "the profile dropped its queue or its index when the path was set back"
    );
    cli.resume()?;
    ctx.wait_exists(&home.cloud.join("first-change.txt"), CONVERGE_TIMEOUT)?;
    cli.wait_run_state("running", CONVERGE_TIMEOUT)?;
    ctx.settle(CONVERGE_TIMEOUT)?;
    ensure!(
        !moved.join("kept.txt").exists(),
        "a file was written into a folder that the user did not confirm"
    );

    // The same change again, and this time the user answers. The index
    // and the queue name paths of the first folder: both go with the
    // answer, so no intent is tried against a path outside the folder
    // that the profile has now.
    queue_a_change(ctx, "second-change.txt")?;
    set_local(&moved)?;
    let question =
        crate::scenarios::resilience::wait_open_decision(&cli, "root-replaced", CONVERGE_TIMEOUT)?;
    // Before the answer both tables name the first folder, which also
    // shows that the count below can find such a row.
    for table in ["sync_index", "queue_intents"] {
        let rows = rows_of_the_first_folder(table);
        ensure!(
            rows.is_some_and(|rows| rows > 0),
            "{table} holds {rows:?} rows of the first folder before the answer"
        );
    }
    // The daemon stays paused while it applies the answer, so nothing
    // of the queue runs before it is counted.
    let id = question["id"].as_i64().unwrap_or_default().to_string();
    cli.ok(&["decisions", "resolve", &id, "--choose", "reattach"])?;
    ctx.wait_until(CONVERGE_TIMEOUT, "the answer to be applied", || {
        cli.json(&["decisions", "show", &id, "--json"])
            .is_ok_and(|decision| !decision["appliedAtMs"].is_null())
    })?;
    for table in ["sync_index", "queue_intents"] {
        let left = rows_of_the_first_folder(table);
        ensure!(
            left == Some(0),
            "{table} still holds {left:?} rows of the folder before"
        );
    }
    cli.resume()?;
    cli.wait_run_state("running", CONVERGE_TIMEOUT)?;
    ctx.wait_exists(&home.cloud.join("other.txt"), CONVERGE_TIMEOUT)?;
    ctx.wait_exists(&moved.join("kept.txt"), CONVERGE_TIMEOUT)?;
    ctx.wait_exists(&moved.join("first-change.txt"), CONVERGE_TIMEOUT)?;
    ctx.settle(CONVERGE_TIMEOUT)?;
    // An intent of the folder before that the answer kept would fail for
    // good when it ran.
    let failed = rows_of_the_first_folder("failed_intents");
    ensure!(
        failed == Some(0),
        "failed_intents holds {failed:?} rows of the folder before"
    );
    ensure!(
        !home.cloud.join("second-change.txt").exists(),
        "an intent of the folder before was run after the answer"
    );
    // Nothing is deleted on either side, the folder before included.
    for kept in ["kept.txt", "first-change.txt", "second-change.txt"] {
        ensure!(
            home.local.join(kept).is_file(),
            "{kept} left the folder that the profile had before"
        );
    }
    let trash = cli.json(&["trash", "list", "--json"])?;
    ensure!(
        trash["entries"].as_array().is_some_and(Vec::is_empty),
        "the change of the local folder put a file in the trash: {trash}"
    );

    let oracle = crate::oracle::TreeOracle::new(&crate::oracle::OracleOptions {
        extra_ignore_rules: Vec::new(),
        compare_mode: cfg!(unix),
    })?;
    let report = oracle.compare(&moved, &home.cloud)?;
    ensure!(report.is_clean(), "{}", report.summary(10));
    ctx.set_oracle(OracleMode::Skip(
        "the profile ends on another local folder; compared explicitly above".to_string(),
    ));
    Ok(())
}

fn old_local_root_respelled(ctx: &mut Ctx) -> Result<(), Failure> {
    let home = ctx.primary.clone();
    let work = home.local.join("Work");
    write_file(&work.join("report.txt"), "quarterly numbers\n")?;
    ctx.configure_scope(&home)?;
    let cli = ctx.cli();
    cli.config_set("localRoot", &work.to_string_lossy())?;
    ctx.start_daemon()?;
    ctx.wait_exists(&home.cloud.join("report.txt"), CONVERGE_TIMEOUT)?;
    ctx.settle(CONVERGE_TIMEOUT)?;

    // The local folder of the profile becomes the parent of the one
    // before, while the daemon runs.
    cli.ok(&[
        "profiles",
        "set",
        DEFAULT_PROFILE_ID,
        "--local",
        &home.local.to_string_lossy(),
    ])?;
    let question =
        crate::scenarios::resilience::wait_open_decision(&cli, "root-replaced", CONVERGE_TIMEOUT)?;
    ctx.allow_warning("Sync root replaced");
    let id = question["id"].as_i64().unwrap_or_default().to_string();
    cli.ok(&["decisions", "resolve", &id, "--choose", "reattach"])?;
    ctx.wait_exists(
        &home.cloud.join("Work").join("report.txt"),
        CONVERGE_TIMEOUT,
    )?;
    ctx.wait_exists(&home.local.join("report.txt"), CONVERGE_TIMEOUT)?;
    ctx.settle(CONVERGE_TIMEOUT)?;
    let cloud_inode = inode_of(&home.cloud.join("Work").join("report.txt"))?;

    fs::rename(&work, home.local.join("work"))?;
    let cloud = home.cloud.clone();
    ctx.wait_until(
        Duration::from_secs(60),
        "the cloud folder spells the name work",
        || crate::scenarios::structure::stored_names(&cloud) == ["report.txt", "work"],
    )?;
    ctx.settle(Duration::from_secs(60))?;

    ensure!(
        crate::scenarios::structure::stored_names(&home.cloud.join("work")) == ["report.txt"],
        "the renamed cloud folder must hold exactly its file: {:?}",
        crate::scenarios::structure::stored_names(&home.cloud.join("work"))
    );
    ensure!(
        inode_of(&home.cloud.join("work").join("report.txt"))? == cloud_inode,
        "the cloud object must be the same one moved, not a re-upload"
    );
    let trash = cli.json(&["trash", "list", "--json"])?;
    ensure!(
        trash["entries"].as_array().is_some_and(Vec::is_empty),
        "a rename must not put anything in the trash: {trash}"
    );
    let open = open_decisions(&cli)?;
    ensure!(
        open.is_empty(),
        "a rename must not ask a question: {open:?}"
    );
    Ok(())
}

fn profile_changes_need_no_restart(ctx: &mut Ctx) -> Result<(), Failure> {
    let alpha_local = ctx.sandbox.root.join("alpha-local");
    let alpha_cloud = ctx.sandbox.root.join("cloud").join("Alpha");
    let beta_local = ctx.sandbox.root.join("beta-local");
    let beta_cloud = ctx.sandbox.root.join("cloud").join("Beta");
    let cli = ctx.cli();
    let add = |id: &str, local: &Path, cloud: &Path| {
        cli.json(&[
            "profiles",
            "add",
            "--id",
            id,
            "--provider",
            "filesystem",
            "--local",
            &local.to_string_lossy(),
            "--cloud",
            &cloud.to_string_lossy(),
            "--json",
        ])
    };
    add("alpha", &alpha_local, &alpha_cloud)?;
    ctx.start_daemon()?;
    let profile = |id: &str| {
        cli.status()?
            .profiles
            .into_iter()
            .find(|profile| profile.id == id)
    };
    let runs = |id: &str| profile(id).is_some_and(|profile| profile.run.state == "running");
    let no_restart = |after: &str| -> Result<(), Failure> {
        // A status that did not come is no answer.
        let Some(status) = cli.status() else {
            return Err(Failure::new(format!("no status after {after}")));
        };
        ensure!(
            status.restart_required.is_none(),
            "status asks for a restart after {after}: {:?}",
            status.restart_required
        );
        Ok(())
    };
    write_file(&alpha_local.join("a1.txt"), "alpha one\n")?;
    ctx.wait_exists(&alpha_cloud.join("a1.txt"), CONVERGE_TIMEOUT)?;

    // A second profile, added next to one that runs.
    add("beta", &beta_local, &beta_cloud)?;
    ctx.wait_until(CONVERGE_TIMEOUT, "beta to run", || runs("beta"))?;
    no_restart("profiles add")?;
    write_file(&beta_local.join("b1.txt"), "beta one\n")?;
    ctx.wait_exists(&beta_cloud.join("b1.txt"), CONVERGE_TIMEOUT)?;

    // Disabled: beta leaves status and syncs nothing; alpha goes on.
    let disabled = cli.json(&["profiles", "disable", "beta", "--json"])?;
    ensure!(
        disabled["changed"] == true && disabled["profile"]["enabled"] == false,
        "disable reports the profile as it is now: {disabled}"
    );
    ctx.wait_until(CONVERGE_TIMEOUT, "beta to leave status", || {
        cli.status().is_some() && profile("beta").is_none()
    })?;
    no_restart("profiles disable")?;
    ensure!(runs("alpha"), "alpha stopped with beta");
    write_file(&beta_local.join("b2.txt"), "beta two\n")?;
    write_file(&alpha_local.join("a2.txt"), "alpha two\n")?;
    ctx.wait_exists(&alpha_cloud.join("a2.txt"), CONVERGE_TIMEOUT)?;
    ensure!(
        !beta_cloud.join("b2.txt").exists(),
        "the disabled profile synced a file"
    );

    // A new name, taken while the profile runs.
    cli.ok(&["profiles", "rename", "alpha", "Main files"])?;
    ctx.wait_until(CONVERGE_TIMEOUT, "alpha to show its new name", || {
        profile("alpha").is_some_and(|profile| profile.name == "Main files")
    })?;
    no_restart("profiles rename")?;

    // Enabled again: beta starts on the state it left and syncs what
    // changed while it was off.
    cli.ok(&["profiles", "enable", "beta"])?;
    ctx.wait_until(CONVERGE_TIMEOUT, "beta to run again", || runs("beta"))?;
    no_restart("profiles enable")?;
    ctx.wait_exists(&beta_cloud.join("b2.txt"), CONVERGE_TIMEOUT)?;
    write_file(&beta_local.join("b3.txt"), "beta three\n")?;
    ctx.wait_exists(&beta_cloud.join("b3.txt"), CONVERGE_TIMEOUT)?;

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

/// A profile of the `filesystem` provider with folders of its own in
/// the sandbox, as `vapor.json` names it, and the two folders.
fn profile_on_disk(ctx: &Ctx, id: &str) -> (serde_json::Value, PathBuf, PathBuf) {
    let local = ctx.sandbox.root.join(format!("{id}-local"));
    let cloud = ctx.sandbox.root.join(format!("{id}-cloud"));
    let entry = serde_json::json!({
        "id": id,
        "localRoot": local.to_string_lossy(),
        "cloudRoot": cloud.to_string_lossy(),
    });
    (entry, local, cloud)
}

fn profile_removed_while_another_syncs(ctx: &mut Ctx) -> Result<(), Failure> {
    let home = ctx.primary.clone();
    let cli = ctx.cli();
    let (work, work_local, work_cloud) = profile_on_disk(ctx, "work");
    let (photos, photos_local, photos_cloud) = profile_on_disk(ctx, "photos");
    // Disabled, so it never asks for the network; its sign-in is stored.
    let account = serde_json::json!({
        "id": "account",
        "enabled": false,
        "provider": "gdrive",
        "localRoot": ctx.sandbox.root.join("account-local").to_string_lossy(),
        "cloudRoot": "/Account",
    });
    cli.config_set(
        "profiles",
        &serde_json::json!([work, photos, account]).to_string(),
    )?;
    let daemon = ctx.start_daemon()?;
    ctx.drive_sign_in_as(&home, Some("account"), r#"{"access_token": "ya29.test"}"#)?;

    write_file(&work_local.join("kept.txt"), "kept\n")?;
    write_file(&work_local.join("gone.txt"), "deleted in the cloud\n")?;
    ctx.wait_exists(&work_cloud.join("kept.txt"), CONVERGE_TIMEOUT)?;
    ctx.wait_exists(&work_cloud.join("gone.txt"), CONVERGE_TIMEOUT)?;
    let work_db = crate::db::StateDb::at(&home.profile_state_db("work"));
    ctx.wait_until(CONVERGE_TIMEOUT, "the queue of work to drain", || {
        work_db.queue_drained()
    })?;
    fs::remove_file(work_cloud.join("gone.txt"))?;
    ctx.wait_absent(&work_local.join("gone.txt"), CONVERGE_TIMEOUT)?;

    left_by_a_stopped_deletion(
        ctx,
        &work_cloud,
        "work",
        "stopped.txt",
        "taken out to compare\n",
    )?;

    // 2% of the capacity that the sandbox pins: the upload of the other
    // profile is in flight for longer than the removal takes.
    cli.config_set("resourceLimits", r#"{"bandwidthPercent": 2}"#)?;
    let large = photos_local.join("large.bin");
    write_file(&large, large_payload(3))?;
    ctx.wait_until(
        CONVERGE_TIMEOUT,
        "the upload of photos to be in flight",
        || staged_bytes(&photos_cloud) > 0,
    )?;
    let staged = staged_bytes(&photos_cloud);
    let removed = cli.json(&["profiles", "remove", "work", "--yes", "--json"])?;
    ensure!(
        staged_bytes(&photos_cloud) >= staged && !photos_cloud.join("large.bin").exists(),
        "the upload of photos did not stay in flight, so the removal stopped it or the window \
         proves nothing"
    );
    ensure!(
        removed["removed"] == "work"
            && removed["localRoot"] == work_local.to_string_lossy().as_ref()
            && removed["ending"] == false
            && removed["waitsFor"].is_null(),
        "remove reports that the removal is over: {removed}"
    );
    ensure!(
        !home
            .state_db()
            .with_file_name("profiles")
            .join("work")
            .exists(),
        "the sync state of the removed profile is still there"
    );
    let trash = removed["trash"].as_array().cloned().unwrap_or_default();
    ensure!(
        trash.len() == 1
            && trash[0]["location"] == "device"
            && trash[0]["path"]
                .as_str()
                .is_some_and(|path| tree_contains_content(
                    Path::new(path),
                    b"deleted in the cloud\n"
                )),
        "remove names the trash on this device, and the file is still in it: {removed}"
    );
    ensure!(
        read_string(&work_cloud.join("stopped.txt"))? == "taken out to compare\n",
        "the file that a stopped deletion took out is back at its path"
    );
    for root in [&work_local, &work_cloud] {
        ensure!(
            read_string(&root.join("kept.txt"))? == "kept\n",
            "the removal took a file from {}",
            root.display()
        );
    }
    let listed = cli.json(&["profiles", "list", "--json"])?;
    ensure!(
        listed["profiles"]
            .as_array()
            .is_some_and(|profiles| profiles.len() == 2)
            && listed["removals"] == serde_json::json!([]),
        "the removed profile is in no list: {listed}"
    );

    // The sign-in of another profile stayed. It goes with its own.
    ensure!(
        ctx.stored_sign_in(&home).is_some(),
        "the removal of work took the sign-in of account"
    );
    let removed = cli.json(&["profiles", "remove", "account", "--yes", "--json"])?;
    ensure!(
        removed["ending"] == false && ctx.stored_sign_in(&home).is_none(),
        "the sign-in of the removed profile is still there: {removed}"
    );

    // The daemon never stopped: the upload ends, and only photos syncs.
    write_file(&work_local.join("after.txt"), "after the removal\n")?;
    cli.config_set("resourceLimits", r#"{"bandwidthPercent": 80}"#)?;
    ctx.wait_same_content(
        &large,
        &photos_cloud.join("large.bin"),
        Duration::from_secs(60),
    )?;
    write_file(&photos_local.join("after.txt"), "after the removal\n")?;
    ctx.wait_exists(&photos_cloud.join("after.txt"), CONVERGE_TIMEOUT)?;
    ensure!(
        !work_cloud.join("after.txt").exists(),
        "a removed profile synced a file"
    );
    ensure!(
        ctx.daemon(daemon).is_alive(),
        "the daemon that ran at the start is gone"
    );
    ctx.set_oracle(OracleMode::Skip(
        "profiles use their own roots, and one is removed; compared explicitly above".to_string(),
    ));
    Ok(())
}

fn profile_removal_survives_a_stop(ctx: &mut Ctx) -> Result<(), Failure> {
    let home = ctx.primary.clone();
    let cli = ctx.cli();
    let (alpha, alpha_local, alpha_cloud) = profile_on_disk(ctx, "alpha");
    let (beta, beta_local, beta_cloud) = profile_on_disk(ctx, "beta");
    cli.config_set("profiles", &serde_json::json!([alpha, beta]).to_string())?;
    let first = ctx.start_daemon()?;
    write_file(&alpha_local.join("a.txt"), "alpha\n")?;
    write_file(&beta_local.join("b.txt"), "beta\n")?;
    ctx.wait_exists(&alpha_cloud.join("a.txt"), CONVERGE_TIMEOUT)?;
    ctx.wait_exists(&beta_cloud.join("b.txt"), CONVERGE_TIMEOUT)?;
    let has_state = |id: &str| home.state_db().with_file_name("profiles").join(id).exists();

    // A daemon that does not answer, and dies while the command waits
    // for it: the command ends the removal.
    ctx.daemon(first).signal(Signal::Stop)?;
    let waiting = {
        let cli = cli.clone();
        std::thread::spawn(move || cli.json(&["profiles", "remove", "beta", "--yes", "--json"]))
    };
    ctx.wait_until(CONVERGE_TIMEOUT, "beta to leave vapor.json", || {
        read_string(&home.config_path()).is_ok_and(|text| !text.contains("\"beta\""))
    })?;
    ensure!(has_state("beta"), "a daemon that stands still ended it");
    ctx.kill_daemon(first)?;
    let removed = waiting
        .join()
        .map_err(|_| Failure::new("the thread of the command panicked"))??;
    ensure!(
        removed["ending"] == false && !has_state("beta") && has_state("alpha"),
        "the command ends the removal that a dead daemon left: {removed}"
    );

    // A daemon that does not answer in time.
    let second = ctx.start_daemon()?;
    ctx.daemon(second).signal(Signal::Stop)?;
    let removed = cli.json(&["profiles", "remove", "alpha", "--yes", "--json"])?;
    ensure!(
        removed["ending"] == true && removed["waitsFor"]["code"] == "work" && has_state("alpha"),
        "the command answers while the removal is open: {removed}"
    );
    let removals = |of: &Cli| -> Result<serde_json::Value, Failure> {
        Ok(of.json(&["profiles", "list", "--json"])?["removals"].clone())
    };
    let open = removals(&cli)?;
    ensure!(
        open[0]["id"] == "alpha" && open[0]["waitsFor"]["code"] == "work",
        "profiles list shows the open removal: {open}"
    );
    let taken = cli.run(&[
        "profiles",
        "add",
        "--id",
        "alpha",
        "--provider",
        "filesystem",
        "--local",
        &alpha_local.to_string_lossy(),
        "--cloud",
        &alpha_cloud.to_string_lossy(),
        "--json",
    ])?;
    ensure!(
        taken.code == Some(1) && taken.stdout.contains("\"removal-open\""),
        "the id is not free before the removal is over: {}",
        taken.combined()
    );
    let checked = cli.json(&["profiles", "check", "--name", "Alpha", "--json"])?;
    ensure!(
        checked["id"].as_str().is_some_and(|id| id != "alpha"),
        "a check gives no id whose removal is not over: {checked}"
    );
    ctx.kill_daemon(second)?;
    ensure!(has_state("alpha"), "nothing ran that could end the removal");

    // An edit by hand gives the id to a new profile on the same folders.
    // With the sync index of the old one, a file that left one side
    // would read as a deletion.
    cli.config_set("profiles", &serde_json::json!([alpha]).to_string())?;
    fs::remove_file(alpha_local.join("a.txt"))?;
    ensure!(
        removals(&cli)? == open,
        "the removal does not stand when its id comes back"
    );
    ctx.start_daemon()?;
    ctx.wait_until(
        CONVERGE_TIMEOUT,
        "the next start to end the removal",
        || removals(&cli).is_ok_and(|open| open == serde_json::json!([])),
    )?;
    ctx.wait_exists(&alpha_local.join("a.txt"), CONVERGE_TIMEOUT)?;
    for (file, text) in [
        (alpha_local.join("a.txt"), "alpha\n"),
        (alpha_cloud.join("a.txt"), "alpha\n"),
        (beta_local.join("b.txt"), "beta\n"),
        (beta_cloud.join("b.txt"), "beta\n"),
    ] {
        ensure!(read_string(&file)? == text, "{} changed", file.display());
    }
    ctx.set_oracle(OracleMode::Skip(
        "the profiles are removed; their files are compared above".to_string(),
    ));
    Ok(())
}

/// Every request for a removal names the profile and both folders, also
/// one that comes after `vapor.json` forgot them.
fn profile_removal_asked_for_again(ctx: &mut Ctx) -> Result<(), Failure> {
    let home = ctx.primary.clone();
    let cli = ctx.cli();
    let (mut work, local, cloud) = profile_on_disk(ctx, "work");
    work["name"] = "Work".into();
    cli.config_set("profiles", &serde_json::json!([work]).to_string())?;
    let daemon = ctx.start_daemon()?;
    write_file(&local.join("kept.txt"), "kept\n")?;
    ctx.wait_exists(&cloud.join("kept.txt"), CONVERGE_TIMEOUT)?;
    ctx.stop_daemon(daemon)?;

    // A folder that nobody may change, so the removal cannot delete it.
    ctx.allow_warning("The removal of a profile is not over");
    let state = home.state_db().with_file_name("profiles").join("work");
    set_mode(&state, 0o555)?;
    let asked = ask_for_the_removal_twice(&cli, &local, &cloud);
    // Always, so that the sandbox can be deleted.
    set_mode(&state, 0o755)?;
    asked?;

    let over = cli.json(&["profiles", "remove", "work", "--yes", "--json"])?;
    names_both_folders(&over, &local, &cloud)?;
    ensure!(
        over["ending"] == false && over["name"] == "Work" && !state.exists(),
        "the removal does not end, or loses its name, once nothing is in its way: {over}"
    );
    for root in [&local, &cloud] {
        ensure!(
            read_string(&root.join("kept.txt"))? == "kept\n",
            "the removal touched {}",
            root.display()
        );
    }
    ctx.set_oracle(OracleMode::Skip(
        "the profile is removed; its files are compared above".to_string(),
    ));
    Ok(())
}

fn ask_for_the_removal_twice(cli: &Cli, local: &Path, cloud: &Path) -> Result<(), Failure> {
    let mut answers = Vec::new();
    for request in ["the first", "the second"] {
        let open = cli.json(&["profiles", "remove", "work", "--yes", "--json"])?;
        ensure!(
            open["ending"] == true && open["waitsFor"]["code"] == "state",
            "{request} request says that the removal is over: {open}"
        );
        names_both_folders(&open, local, cloud)?;
        answers.push(open);
    }
    ensure!(
        answers.iter().all(|answer| answer["name"] == "Work"),
        "an answer does not name the profile: {answers:?}"
    );
    let removals = cli.json(&["profiles", "list", "--json"])?["removals"].clone();
    ensure!(
        removals[0]["id"] == "work" && removals[0]["name"] == "Work",
        "profiles list does not name the profile that goes: {removals}"
    );
    let text = cli.ok(&["profiles", "remove", "work", "--yes"])?;
    let stay = format!(
        "The files stay: {} and {}.",
        local.display(),
        cloud.display()
    );
    ensure!(
        text.contains(&stay),
        "the text does not name both folders: {text}"
    );
    Ok(())
}

fn names_both_folders(
    answer: &serde_json::Value,
    local: &Path,
    cloud: &Path,
) -> Result<(), Failure> {
    ensure!(
        answer["localRoot"] == local.to_string_lossy().as_ref()
            && answer["cloudRoot"] == cloud.to_string_lossy().as_ref(),
        "the answer does not name both folders: {answer}"
    );
    Ok(())
}

fn removed_profile_comes_back_as_a_new_one(ctx: &mut Ctx) -> Result<(), Failure> {
    let home = ctx.primary.clone();
    let cli = ctx.cli();
    let daemon = start_primary(ctx)?;
    let mark = ctx.mark();
    for name in ["kept.txt", "left-here.txt", "left-there.txt"] {
        write_file(&home.local.join(name), format!("{name}\n"))?;
    }
    ctx.converge_from(&mark, 3, CONVERGE_TIMEOUT)?;
    ctx.settle(CONVERGE_TIMEOUT)?;

    let removed = cli.json(&["profiles", "remove", DEFAULT_PROFILE_ID, "--yes", "--json"])?;
    ensure!(
        removed["ending"] == false && removed["trash"] == serde_json::json!([]),
        "the removal of the last profile is over: {removed}"
    );
    cli.wait_run_state(
        vapor_shared::constants::run_state::UNCONFIGURED,
        CONVERGE_TIMEOUT,
    )?;
    ensure!(
        !home.state_db().exists(),
        "the sync state of the removed profile is still there"
    );

    fs::remove_file(home.local.join("left-here.txt"))?;
    fs::remove_file(home.cloud.join("left-there.txt"))?;
    write_file(&home.cloud.join("new.txt"), "new.txt\n")?;
    let added = cli.json(&[
        "profiles",
        "add",
        "--provider",
        "filesystem",
        "--local",
        &home.local.to_string_lossy(),
        "--cloud",
        &home.cloud.to_string_lossy(),
        "--json",
    ])?;
    ensure!(
        added["profile"]["id"] == DEFAULT_PROFILE_ID,
        "the id of a removed profile is free again: {added}"
    );
    cli.wait_run_state("running", CONVERGE_TIMEOUT)?;
    ctx.wait_exists(&home.local.join("left-here.txt"), CONVERGE_TIMEOUT)?;
    ctx.wait_exists(&home.cloud.join("left-there.txt"), CONVERGE_TIMEOUT)?;
    ctx.wait_exists(&home.local.join("new.txt"), CONVERGE_TIMEOUT)?;
    ctx.settle(CONVERGE_TIMEOUT)?;
    for name in ["kept.txt", "left-here.txt", "left-there.txt", "new.txt"] {
        for root in [&home.local, &home.cloud] {
            ensure!(
                read_string(&root.join(name))? == format!("{name}\n"),
                "{name} changed in {}",
                root.display()
            );
        }
    }
    let trash = cli.json(&["trash", "list", "--json"])?;
    ensure!(
        trash["entries"].as_array().is_some_and(Vec::is_empty),
        "the new profile put a file in the trash: {trash}"
    );
    ensure!(
        ctx.daemon(daemon).is_alive(),
        "the daemon that ran at the start is gone"
    );
    Ok(())
}

#[cfg(unix)]
fn unsyncable_name_decision(ctx: &mut Ctx) -> Result<(), Failure> {
    use std::os::unix::ffi::OsStrExt;
    let home = ctx.primary.clone();
    let kind = constants::decision::KIND_FOLDER_NAMES;
    ctx.allow_warning("has names that one side cannot hold");
    let old = home.local.join("old");
    for (folder, name) in [
        (&home.local, &b"report-\xe9.txt"[..]),
        (&home.local, b"keep-\xff.bin"),
        (&old, b"skipped-\xff.txt"),
    ] {
        fs::create_dir_all(folder)?;
        fs::write(folder.join(std::ffi::OsStr::from_bytes(name)), name)?;
    }
    write_file(&home.local.join("fine.txt"), "fine\n")?;
    ctx.configure_scope(&home)?;
    let first = ctx.start_daemon()?;
    ctx.wait_exists(&home.cloud.join("fine.txt"), CONVERGE_TIMEOUT)?;
    let cli = ctx.cli();
    let of_the_names = || -> Result<Vec<serde_json::Value>, Failure> {
        let mut open = open_decisions(&cli)?;
        open.retain(|decision| decision["kind"] == kind);
        Ok(open)
    };
    wait::wait_until(
        CONVERGE_TIMEOUT,
        "a question for each of the two folders",
        || of_the_names().is_ok_and(|open| open.len() == 2),
    )?;
    ctx.settle(CONVERGE_TIMEOUT)?;
    ensure!(
        crate::scenarios::structure::stored_names(&home.cloud) == ["fine.txt"],
        "a name that is no text never reaches the cloud"
    );
    for question in of_the_names()? {
        let listed = listed_names(&question);
        let choice = match listed.len() {
            2 => constants::decision::OPTION_RENAME,
            _ => constants::decision::OPTION_SKIP,
        };
        answer_with_its_mark(&cli, &question, choice)?;
    }
    for name in ["report--.txt", "keep--.bin"] {
        ctx.wait_same_content(
            &home.local.join(name),
            &home.cloud.join(name),
            CONVERGE_TIMEOUT,
        )?;
    }
    ctx.settle(CONVERGE_TIMEOUT)?;

    // The scan of a new start asks nothing again.
    ctx.stop_daemon(first)?;
    ctx.start_daemon()?;
    ctx.settle(CONVERGE_TIMEOUT)?;
    cli.reconcile()?;
    ctx.settle(CONVERGE_TIMEOUT)?;
    let open = of_the_names()?;
    ensure!(
        open.is_empty(),
        "a name that was skipped is asked about: {open:?}"
    );
    let left: Vec<_> = fs::read_dir(&old)?.flatten().collect();
    ensure!(
        left.len() == 1 && !home.cloud.join("old").exists(),
        "the skipped file stays on this device, and only there"
    );
    Ok(())
}

/// The one open question of `kind` at `path`: it names `stored`, the
/// name in the cloud folder, and has one answer.
pub(crate) fn wait_for_a_taken_name(
    ctx: &Ctx,
    path: &Path,
    stored: &str,
) -> Result<serde_json::Value, Failure> {
    let cli = ctx.cli();
    let at_the_path = || -> Option<Vec<serde_json::Value>> {
        Some(
            open_decisions(&cli)
                .ok()?
                .into_iter()
                .filter(|decision| {
                    decision["path"]
                        .as_str()
                        .is_some_and(|at| Path::new(at).starts_with(path))
                })
                .collect(),
        )
    };
    ctx.wait_until(
        CONVERGE_TIMEOUT,
        &format!("the question about {}", path.display()),
        || at_the_path().is_some_and(|open| !open.is_empty()),
    )?;
    ctx.settle(CONVERGE_TIMEOUT)?;
    let open = at_the_path().unwrap_or_default();
    ensure!(open.len() == 1, "one question for the name: {open:?}");
    let question = open[0].clone();
    ensure!(
        question["kind"] == "unsyncable-name"
            && question["path"].as_str().map(Path::new) == Some(path)
            && question["question"].as_str().is_some_and(
                |text| text.contains(&format!("the folder in the cloud has \"{stored}\""))
            ),
        "the question names the two: {question}"
    );
    let answers = question["options"].as_array().cloned().unwrap_or_default();
    let answers: Vec<_> = answers.iter().map(|answer| &answer["key"]).collect();
    ensure!(
        answers == ["rename", "skip"],
        "the answers are rename and skip: {question}"
    );
    Ok(question)
}

fn name_taken_by_a_hidden_cloud_folder(ctx: &mut Ctx) -> Result<(), Failure> {
    let mut home = ctx.primary.clone();
    // On a disk that ignores capitals the rule hides both names.
    let image = DiskImage::create(
        &ctx.sandbox.root,
        "cs-device",
        64,
        ImageFs::ApfsCaseSensitive,
    )?;
    home.local = image.mount_point.join("Vapor");
    ctx.register_home(home.clone());
    ctx.allow_warning("cannot be synced");
    write_file(&home.local.join(".vaporignore"), "Photos/\n")?;
    write_file(&home.local.join("Photos/here.txt"), "out of sync here\n")?;
    write_file(&home.cloud.join("Photos/there.txt"), "out of sync there\n")?;
    ctx.configure_scope(&home)?;
    ctx.start_daemon()?;
    ctx.wait_exists(&home.cloud.join(".vaporignore"), CONVERGE_TIMEOUT)?;
    ctx.settle(CONVERGE_TIMEOUT)?;

    let photos = home.local.join("photos");
    fs::rename(home.local.join("Photos"), &photos)?;
    write_file(&photos.join("new.txt"), "new here\n")?;
    let question = wait_for_a_taken_name(ctx, &photos, "Photos")?;
    let hidden = home.cloud.join("Photos");
    ensure!(
        crate::scenarios::structure::stored_names(&hidden) == ["there.txt"],
        "a file landed in the hidden folder: {:?}",
        crate::scenarios::structure::stored_names(&hidden)
    );
    // One more file asks nothing new, and waits for nothing.
    write_file(&photos.join("later.txt"), "later here\n")?;
    std::thread::sleep(Duration::from_secs(5));
    ctx.settle(CONVERGE_TIMEOUT)?;
    let cli = ctx.cli();
    let open = open_decisions(&cli)?;
    ensure!(open == [question], "the question stays as it was: {open:?}");

    // The hidden folder gets a name of its own: both sync.
    fs::rename(&hidden, home.cloud.join("Pictures"))?;
    for name in ["here.txt", "new.txt", "later.txt"] {
        ctx.wait_same_content(
            &photos.join(name),
            &home.cloud.join("photos").join(name),
            CONVERGE_TIMEOUT,
        )?;
    }
    ctx.wait_exists(&home.local.join("Pictures/there.txt"), CONVERGE_TIMEOUT)?;
    ctx.settle(CONVERGE_TIMEOUT)?;
    let open = open_decisions(&cli)?;
    ensure!(open.is_empty(), "the name is free: {open:?}");
    ensure!(
        crate::scenarios::structure::stored_names(&home.cloud).contains(&"photos".to_string()),
        "the cloud folder has the name of this device: {:?}",
        crate::scenarios::structure::stored_names(&home.cloud)
    );
    // The drop detaches the image after the daemon has stopped.
    ctx.keep_alive(Box::new(image));
    Ok(())
}

/// The names that a question about a folder lists, each with its new name.
pub(crate) fn listed_names(question: &serde_json::Value) -> Vec<(String, String)> {
    let text = |value: &serde_json::Value| value.as_str().unwrap_or("?").to_string();
    let names = question["evidence"]["names"]
        .as_array()
        .into_iter()
        .flatten();
    names
        .map(|name| (text(&name["name"]), text(&name["newName"])))
        .collect()
}

fn names_of_a_folder_get_one_answer(ctx: &mut Ctx) -> Result<(), Failure> {
    let kind = constants::decision::KIND_FOLDER_NAMES;
    let home = ctx.primary.clone();
    ctx.allow_warning("has names that one side cannot hold");
    ctx.allow_warning("has a name that cannot be synced");
    let (here, there) = (home.local.join("Plans"), home.cloud.join("Plans"));
    for (file, text) in [
        (there.join("a\\b.txt"), "from the cloud"),
        (there.join("a-b.txt"), "it has the name already"),
        (here.join("c\\d.txt"), "from here"),
        (here.join("fine.txt"), "fine"),
    ] {
        write_file(&file, text)?;
    }
    write_file(&home.cloud.join("Notes/e\\f.txt"), "by hand")?;
    ctx.configure_scope(&home)?;
    ctx.start_daemon()?;
    let cli = ctx.cli();
    let of_the_names = || -> Result<Vec<serde_json::Value>, Failure> {
        let mut open = open_decisions(&cli)?;
        open.retain(|decision| decision["kind"] == kind);
        Ok(open)
    };
    wait::wait_until(
        CONVERGE_TIMEOUT,
        "a question for each of the two folders",
        || of_the_names().is_ok_and(|open| open.len() == 2),
    )?;
    ctx.settle(CONVERGE_TIMEOUT)?;
    let open = of_the_names()?;
    let about = |folder: &str| {
        let path = |decision: &&serde_json::Value| {
            decision["path"]
                .as_str()
                .is_some_and(|path| path.ends_with(folder))
        };
        let found = open.iter().find(path).cloned();
        found.ok_or_else(|| Failure::new(format!("no question about {folder}: {open:?}")))
    };
    let plans = about("Plans")?;
    let pair = |old: &str, new: &str| (old.to_string(), new.to_string());
    ensure!(
        listed_names(&plans) == [pair("a\\b.txt", "a-b (2).txt"), pair("c\\d.txt", "c-d.txt")],
        "the question shows each old and new name: {plans}"
    );

    answer_with_its_mark(&cli, &plans, constants::decision::OPTION_RENAME)?;
    for (name, text) in [
        ("a-b.txt", "it has the name already"),
        ("a-b (2).txt", "from the cloud"),
        ("c-d.txt", "from here"),
        ("fine.txt", "fine"),
    ] {
        for side in [&here, &there] {
            ctx.wait_until(CONVERGE_TIMEOUT, "each file on both sides", || {
                read_string(&side.join(name)).is_ok_and(|found| found == text)
            })?;
        }
    }
    ensure!(
        !there.join("a\\b.txt").exists() && !here.join("c\\d.txt").exists(),
        "a file has its old name still"
    );

    fs::rename(
        home.cloud.join("Notes/e\\f.txt"),
        home.cloud.join("Notes/ef.txt"),
    )?;
    ctx.wait_exists(&home.local.join("Notes/ef.txt"), CONVERGE_TIMEOUT)?;
    cli.reconcile()?;
    wait::wait_until(CONVERGE_TIMEOUT, "no question about a name", || {
        of_the_names().is_ok_and(|open| open.is_empty())
    })?;
    ctx.settle(CONVERGE_TIMEOUT)
}

fn file_with_the_name_of_a_hidden_cloud_folder(ctx: &mut Ctx) -> Result<(), Failure> {
    let home = ctx.primary.clone();
    ctx.allow_warning("cannot be synced");
    start_primary(ctx)?;
    let cli = ctx.cli();
    let open_names = || -> Result<usize, Failure> {
        Ok(open_decisions(&cli)?
            .iter()
            .filter(|decision| decision["kind"] == "unsyncable-name")
            .count())
    };
    // `dist` syncs as a file. Another device puts a folder in its place
    // while this device changes it. The rules that Vapor starts with
    // hide a folder of that name, and a folder `build`.
    let (dist, build) = (home.local.join("dist"), home.local.join("build"));
    write_file(&dist, "a list\n")?;
    ctx.wait_same_content(&dist, &home.cloud.join("dist"), CONVERGE_TIMEOUT)?;
    ctx.settle(CONVERGE_TIMEOUT)?;
    cli.pause()?;
    fs::remove_file(home.cloud.join("dist"))?;
    let hidden = [
        home.cloud.join("dist/app.js"),
        home.cloud.join("build/out.o"),
    ];
    for file in &hidden {
        write_file(file, "made by a build\n")?;
    }
    write_file(&dist, "a list, changed here\n")?;
    cli.resume()?;
    write_file(&build, "a script\n")?;

    wait::wait_until(
        CONVERGE_TIMEOUT,
        "a question about each of the two files",
        || open_names().is_ok_and(|open| open == 2),
    )?;
    ctx.settle(CONVERGE_TIMEOUT)?;
    let db = ctx.db_for(&home);
    let work_so_far = db.enqueue_high_water();
    wait::hold_for(
        Duration::from_secs(10),
        "no upload and no scan for a file that has no name in the cloud",
        || db.enqueue_high_water() == work_so_far && open_names().is_ok_and(|open| open == 2),
    )?;
    ensure!(
        read_string(&dist)? == "a list, changed here\n" && read_string(&build)? == "a script\n",
        "a file with the name of a hidden cloud folder changed on this device"
    );

    for (file, name) in [(&dist, "dist.txt"), (&build, "build.sh")] {
        let renamed = home.local.join(name);
        fs::rename(file, &renamed)?;
        ctx.wait_same_content(&renamed, &home.cloud.join(name), CONVERGE_TIMEOUT)?;
    }
    cli.reconcile()?;
    wait::wait_until(
        CONVERGE_TIMEOUT,
        "no question about a name that is free",
        || open_names().is_ok_and(|open| open == 0),
    )?;
    ctx.settle(CONVERGE_TIMEOUT)?;
    for file in &hidden {
        ensure!(
            read_string(file)? == "made by a build\n",
            "a hidden folder of the cloud changed: {}",
            file.display()
        );
    }
    // The two hidden folders are in the cloud only, by the rules.
    ctx.oracle_ignore("dist/");
    ctx.oracle_ignore("build/");
    Ok(())
}

fn cloud_only_files_decision(ctx: &mut Ctx) -> Result<(), Failure> {
    let home = ctx.primary.clone();
    ctx.allow_warning("cannot be synced");
    ctx.allow_warning("holds files in the cloud that do not sync");
    // A walk can meet the odd names before the folder goes, and that is a
    // question of its own then. It never stands next to the other one.
    ctx.allow_warning("has names that one side cannot hold");
    ctx.configure_scope(&home)?;
    ctx.start_daemon()?;
    let plans = home.local.join("plans");
    let cloud_plans = home.cloud.join("plans");
    write_file(&plans.join("a.txt"), "synced\n")?;
    ctx.wait_exists(&cloud_plans.join("a.txt"), CONVERGE_TIMEOUT)?;
    // A name with a backslash is no sync path: no listing shows it, a
    // file or a folder.
    let odd = cloud_plans.join("back\\slash.txt");
    fs::write(&odd, b"stays in the cloud")?;
    let odd_folder = cloud_plans.join("odd\\folder");
    fs::create_dir(&odd_folder)?;
    fs::write(odd_folder.join("inside.txt"), b"in the odd folder")?;
    ctx.settle(CONVERGE_TIMEOUT)?;

    let cli = ctx.cli();
    let open_questions = || -> Option<Vec<serde_json::Value>> {
        let report = cli.json(&["decisions", "list", "--json"]).ok()?;
        Some(
            report["decisions"]
                .as_array()?
                .iter()
                .filter(|decision| {
                    decision["kind"] == "cloud-only-files" && decision["choice"].is_null()
                })
                .cloned()
                .collect(),
        )
    };
    let asks_about_names = || {
        let report = cli.json(&["decisions", "list", "--json"])?;
        let open = report["decisions"].as_array().cloned().unwrap_or_default();
        Ok::<_, Failure>((open.iter()).any(|one| one["kind"] == "folder-names"))
    };
    fs::remove_dir_all(&plans)?;
    wait::wait_until(
        Duration::from_secs(60),
        "a cloud-only-files decision for the removed folder",
        || open_questions().is_some_and(|open| open.len() == 1),
    )?;
    let question = open_questions()
        .and_then(|open| open.into_iter().next())
        .ok_or_else(|| Failure::new("no question"))?;
    let text = question["question"].as_str().unwrap_or_default();
    ensure!(
        text.contains("a file and a folder")
            && text.contains("\"back\\slash.txt\"")
            && text.contains("the folder \"odd\\folder\"")
            && text.contains("goes with all that it holds"),
        "the question names the file, and the folder as a folder: {question}"
    );
    let mut kinds = question["evidence"]["objects"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|object| {
            (
                object["kind"].as_str().unwrap_or_default(),
                object["name"].as_str().unwrap_or_default(),
            )
        })
        .collect::<Vec<_>>();
    kinds.sort();
    ensure!(
        kinds == [("directory", "odd\\folder"), ("file", "back\\slash.txt")],
        "the evidence gives the kind of each: {kinds:?}"
    );
    ensure!(
        question["evidence"]["folder"] == "plans",
        "the question names the cloud folder: {question}"
    );
    ctx.wait_absent(&cloud_plans.join("a.txt"), CONVERGE_TIMEOUT)?;
    ctx.wait_exists(&plans, CONVERGE_TIMEOUT)?;
    ensure!(
        fs::read_dir(&plans)?.next().is_none(),
        "the folder is back here, empty"
    );
    ensure!(
        odd.is_file() && odd_folder.join("inside.txt").is_file(),
        "what does not sync stays in the cloud"
    );

    // Removed again while the question is open: the folder comes back,
    // and no second question opens.
    vapor_platform::fs_ops::remove_empty_folder(&plans)?;
    ctx.wait_exists(&plans, CONVERGE_TIMEOUT)?;
    ctx.settle(CONVERGE_TIMEOUT)?;
    let open = open_questions().unwrap_or_default();
    ensure!(
        open.len() == 1 && open[0]["id"] == question["id"],
        "one question, the same one: {open:?}"
    );
    cli.reconcile()?;
    ctx.settle(CONVERGE_TIMEOUT)?;
    ensure!(
        !asks_about_names()?,
        "a second question asks about the same file and folder"
    );

    // Removed again after one more such file came: an answer covers
    // only what the user saw, so a new question names every file, and
    // an answer to the old one fails and moves nothing.
    let late = cloud_plans.join("late\\file.txt");
    fs::write(&late, b"came later")?;
    vapor_platform::fs_ops::remove_empty_folder(&plans)?;
    ctx.wait_exists(&plans, CONVERGE_TIMEOUT)?;
    wait::wait_until(
        Duration::from_secs(60),
        "a new question that names the file that came later",
        || open_questions().is_some_and(|open| open.len() == 1 && open[0]["id"] != question["id"]),
    )?;
    let replaced = question;
    let question = open_questions()
        .and_then(|open| open.into_iter().next())
        .ok_or_else(|| Failure::new("no question"))?;
    ensure!(
        question["evidence"]["objects"].as_array().map(Vec::len) == Some(3)
            && question["question"]
                .as_str()
                .unwrap_or_default()
                .contains("\"late\\file.txt\""),
        "the new question names every file: {question}"
    );
    let old = replaced["id"].to_string();
    let refused = cli.run(&["decisions", "resolve", &old, "--choose", "remove"])?;
    ensure!(
        !refused.success() && refused.combined().contains("changed after it was asked"),
        "the answer to the old question fails and says why: {}",
        refused.combined()
    );
    ctx.settle(CONVERGE_TIMEOUT)?;
    ensure!(
        odd.is_file() && odd_folder.join("inside.txt").is_file() && late.is_file(),
        "the answer to the old question moved nothing"
    );

    let id = question["id"].to_string();
    cli.ok(&["decisions", "resolve", &id, "--choose", "remove"])?;
    ctx.wait_until(CONVERGE_TIMEOUT, "the answer to be applied", || {
        cli.json(&["decisions", "show", &id, "--json"])
            .is_ok_and(|decision| !decision["appliedAtMs"].is_null())
    })?;
    ctx.wait_absent(&cloud_plans, CONVERGE_TIMEOUT)?;
    ctx.wait_absent(&plans, CONVERGE_TIMEOUT)?;
    let trash = vapor_providers::filesystem::cloud_trash_root(&home.cloud);
    let kept = fs::read_dir(&trash)?.flatten().any(|day| {
        fs::read(day.path().join("plans/back\\slash.txt"))
            .is_ok_and(|bytes| bytes == b"stays in the cloud")
            && fs::read(day.path().join("plans/odd\\folder/inside.txt"))
                .is_ok_and(|bytes| bytes == b"in the odd folder")
            && fs::read(day.path().join("plans/late\\file.txt"))
                .is_ok_and(|bytes| bytes == b"came later")
    });
    ensure!(
        kept,
        "the file, and the folder with what it holds, wait in the trash of the cloud folder"
    );
    ctx.settle(CONVERGE_TIMEOUT)?;
    Ok(())
}

#[cfg(not(unix))]
fn unsyncable_name_decision(_ctx: &mut Ctx) -> Result<(), Failure> {
    Err(Failure::new("non-UTF-8 names need a Unix host"))
}

/// What [`link_to_a_folder_outside`] puts where the link leads.
#[cfg(unix)]
const OUTSIDE: [(&str, &str); 2] = [
    ("mine.txt", "never part of the sync\n"),
    ("shared.txt", "outside the sync\n"),
];

/// A link `name` in the local folder that leads out of it, and a cloud
/// folder of that name. Returns the folder that the link leads to.
#[cfg(unix)]
pub(crate) fn link_to_a_folder_outside(
    ctx: &Ctx,
    name: &str,
) -> Result<std::path::PathBuf, Failure> {
    let home = &ctx.primary;
    let outside = ctx.sandbox.root.join("outside");
    for (file, content) in OUTSIDE {
        write_file(&outside.join(file), content)?;
    }
    fs::create_dir_all(&home.local)?;
    std::os::unix::fs::symlink(&outside, home.local.join(name))?;
    write_file(
        &home.cloud.join(name).join("shared.txt"),
        "of the cloud folder\n",
    )?;
    Ok(outside)
}

/// The folder that the link leads to holds what it held.
#[cfg(unix)]
pub(crate) fn ensure_outside_is_untouched(outside: &Path) -> Result<(), Failure> {
    let mut names: Vec<_> = fs::read_dir(outside)?
        .flatten()
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    ensure!(
        names == OUTSIDE.map(|(file, _)| file),
        "the folder outside the sync changed: {names:?}"
    );
    for (file, content) in OUTSIDE {
        ensure!(
            read_string(&outside.join(file))? == content,
            "a file outside the sync changed: {file}"
        );
    }
    Ok(())
}

#[cfg(not(unix))]
fn link_in_the_place_of_a_synced_folder(_ctx: &mut Ctx) -> Result<(), Failure> {
    Err(Failure::new("the scenario needs a Unix host"))
}

#[cfg(unix)]
fn link_in_the_place_of_a_synced_folder(ctx: &mut Ctx) -> Result<(), Failure> {
    let home = ctx.primary.clone();
    start_primary(ctx)?;
    let photos = home.local.join("photos");
    let in_the_cloud = home.cloud.join("photos");
    let mark = ctx.mark();
    write_file(&photos.join("a.txt"), "first\n")?;
    write_file(&photos.join("trip/b.txt"), "second\n")?;
    ctx.converge_from(&mark, 2, CONVERGE_TIMEOUT)?;
    ctx.settle(CONVERGE_TIMEOUT)?;

    // The folder goes to a larger disk, with a link in its place. The
    // folder there holds a file that the user never put in the sync.
    let larger_disk = ctx.sandbox.root.join("larger-disk");
    fs::rename(&photos, &larger_disk)?;
    write_file(&larger_disk.join("mine.txt"), "never part of the sync\n")?;
    std::os::unix::fs::symlink(&larger_disk, &photos)?;
    ctx.cli().reconcile()?;
    let cli = ctx.cli();
    let mut open = Vec::new();
    wait::wait_until(Duration::from_secs(60), "a question about the link", || {
        open = open_decisions(&cli).unwrap_or_default();
        !open.is_empty()
    })?;
    ctx.settle(Duration::from_secs(60))?;

    // The cloud folder changes while the question is open.
    write_file(&in_the_cloud.join("a.txt"), "changed in the cloud\n")?;
    write_file(&in_the_cloud.join("trip/new.txt"), "new in the cloud\n")?;
    fs::remove_file(in_the_cloud.join("trip/b.txt"))?;
    ctx.cli().reconcile()?;
    ctx.settle(Duration::from_secs(60))?;

    let outside_is_untouched = || -> Result<(), Failure> {
        ensure!(
            read_string(&larger_disk.join("a.txt"))? == "first\n"
                && read_string(&larger_disk.join("trip/b.txt"))? == "second\n"
                && read_string(&larger_disk.join("mine.txt"))? == "never part of the sync\n"
                && !larger_disk.join("trip/new.txt").exists(),
            "a file was changed, removed, or written where the link leads"
        );
        Ok(())
    };
    outside_is_untouched()?;
    ensure!(
        read_string(&in_the_cloud.join("a.txt"))? == "changed in the cloud\n"
            && in_the_cloud.join("trip/new.txt").is_file(),
        "the cloud folder lost a file while the question is open"
    );
    ensure!(
        !tree_contains_content(&home.cloud, b"never part of the sync\n"),
        "a file from outside the local folder went to the cloud"
    );
    let open = open_decisions(&cli)?;
    ensure!(open.len() == 1, "one question is open: {open:?}");
    let keys: Vec<_> = open[0]["options"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|option| option["key"].as_str())
        .collect();
    ensure!(
        open[0]["kind"] == "type-mismatch"
            && open[0]["evidence"]["local"] == "link"
            && keys == ["keep-both", "prefer-cloud"],
        "unexpected question: {}",
        open[0]
    );

    let id = open[0]["id"].as_i64().unwrap_or_default().to_string();
    cli.ok(&["decisions", "resolve", &id, "--choose", "prefer-cloud"])?;
    ctx.wait_exists(&photos.join("trip/new.txt"), Duration::from_secs(60))?;
    ctx.settle(Duration::from_secs(60))?;
    ensure!(
        fs::symlink_metadata(&photos)?.is_dir()
            && read_string(&photos.join("a.txt"))? == "changed in the cloud\n",
        "the cloud folder came down in the place of the link"
    );
    outside_is_untouched()?;
    ensure!(
        open_decisions(&cli)?.is_empty(),
        "the question closed with its answer"
    );
    ctx.allow_warning("type mismatch");
    Ok(())
}

fn type_mismatch_decision(ctx: &mut Ctx) -> Result<(), Failure> {
    let home = ctx.primary.clone();
    fs::create_dir_all(&home.local)?;
    fs::create_dir_all(home.cloud.join("notes"))?;
    write_file(&home.local.join("notes"), "the local file\n")?;
    write_file(
        &home.cloud.join("notes/inner.txt"),
        "inside the cloud folder\n",
    )?;
    ctx.configure_scope(&home)?;
    ctx.start_daemon()?;
    let cli = ctx.cli();
    let mut found = None;
    wait::wait_until(Duration::from_secs(60), "a type-mismatch decision", || {
        let Ok(report) = cli.json(&["decisions", "list", "--json"]) else {
            return false;
        };
        found = report["decisions"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|decision| decision["kind"] == "type-mismatch" && decision["choice"].is_null())
            .cloned();
        found.is_some()
    })?;
    let decision = found.ok_or_else(|| Failure::new("no decision"))?;
    ensure!(
        decision["evidence"]["local"] == "file" && decision["evidence"]["cloud"] == "directory",
        "unexpected evidence: {decision}"
    );
    ensure!(
        decision["options"]
            .as_array()
            .is_some_and(|options| options.len() == 3),
        "three answers are offered: {decision}"
    );
    ctx.settle(CONVERGE_TIMEOUT)?;
    ensure!(
        read_string(&home.local.join("notes"))? == "the local file\n"
            && home.cloud.join("notes/inner.txt").is_file(),
        "both sides stay untouched while the question is open"
    );

    let id = decision["id"].as_i64().unwrap_or_default().to_string();
    cli.ok(&["decisions", "resolve", &id, "--choose", "keep-both"])?;
    ctx.wait_exists(&home.local.join("notes/inner.txt"), Duration::from_secs(60))?;
    ctx.settle(Duration::from_secs(60))?;
    ensure!(
        conflict_copy_exists(&home.local, "notes") && conflict_copy_exists(&home.cloud, "notes"),
        "the local file lives on as a conflict copy on both sides"
    );
    ensure!(
        read_string(&home.local.join("notes/inner.txt"))? == "inside the cloud folder\n",
        "the cloud folder came down under the original name"
    );
    ctx.allow_warning("type mismatch");
    Ok(())
}

/// The key and the loss of each option of `decision`.
fn losses(decision: &serde_json::Value) -> Vec<(&str, &str)> {
    decision["options"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|option| {
            (
                option["key"].as_str().unwrap_or_default(),
                option["loss"].as_str().unwrap_or("no loss in the payload"),
            )
        })
        .collect()
}

fn options_say_what_they_lose(ctx: &mut Ctx) -> Result<(), Failure> {
    let home = ctx.primary.clone();
    let cli = ctx.cli();
    // The walk reads the cloud file at the name of a folder here, and
    // the question shows it. It lists no cloud folder at the name of a
    // file here: `prefer-local` would ask again and remove nothing.
    for name in ["first", "second"] {
        write_file(
            &home.local.join(name).join("inner.txt"),
            format!("inside the local folder {name}\n"),
        )?;
        write_file(&home.cloud.join(name), format!("the cloud file {name}\n"))?;
    }
    ctx.configure_scope(&home)?;
    ctx.start_daemon()?;
    let of_kind = |kind: &str| -> Result<Vec<serde_json::Value>, Failure> {
        let mut open = open_decisions(&cli)?;
        open.retain(|decision| decision["kind"] == kind);
        Ok(open)
    };
    let question = |name: &str| -> Result<serde_json::Value, Failure> {
        let path = serde_json::json!(home.local.join(name));
        of_kind("type-mismatch")?
            .into_iter()
            .find(|decision| decision["path"] == path)
            .ok_or_else(|| Failure::new(format!("no open question about {name}")))
    };
    ctx.wait_until(CONVERGE_TIMEOUT, "a question for each name", || {
        question("first").is_ok() && question("second").is_ok()
    })?;
    // `list` and `show` give the same options, for the same question.
    let says = |name: &str, loss: &str| -> Result<String, Failure> {
        let listed = question(name)?;
        let id = listed["id"].to_string();
        let shown = cli.json(&["decisions", "show", &id, "--json"])?;
        let wanted = [
            ("keep-both", "none"),
            ("prefer-local", loss),
            ("prefer-cloud", loss),
        ];
        ensure!(
            losses(&listed) == wanted && losses(&shown) == wanted,
            "an answer that removes a side of {name} must say {loss}: {listed} {shown}"
        );
        Ok(id)
    };
    let answer = |id: &str, name: &str| -> Result<(), Failure> {
        cli.ok(&["decisions", "resolve", id, "--choose", "prefer-local"])?;
        ctx.wait_until(
            CONVERGE_TIMEOUT,
            "the local folder to take the name in the cloud",
            || {
                read_string(&home.cloud.join(name).join("inner.txt"))
                    .is_ok_and(|text| text == format!("inside the local folder {name}\n"))
            },
        )
    };
    let first = says("first", "trash")?;
    let second = says("second", "trash")?;

    // The question stays as it was asked, and what it says follows the
    // setting. Each answer comes right after the change of the setting,
    // and the daemon applies it under the new one.
    cli.config_set("trash.enabled", "false")?;
    ensure!(
        says("first", "permanent")? == first && says("second", "permanent")? == second,
        "the questions are the same ones"
    );
    let words = cli.ok(&["decisions", "show", &first])?;
    ensure!(
        words.contains("Loses nothing.")
            && words.contains("What it removes or overwrites is gone for good."),
        "show says the same in words: {words}"
    );
    answer(&first, "first")?;
    ensure!(
        !tree_contains_content(&home.cloud, b"the cloud file first\n"),
        "the answer said permanent, and the cloud file is in no trash"
    );

    cli.config_set("trash.enabled", "true")?;
    answer(&says("second", "trash")?, "second")?;
    ctx.wait_until(
        CONVERGE_TIMEOUT,
        "the cloud file of an answer that said trash, in the trash of the cloud folder",
        || {
            let trash = vapor_providers::filesystem::cloud_trash_root(&home.cloud);
            fs::read_dir(&trash).is_ok_and(|days| {
                days.flatten().any(|day| {
                    read_string(&day.path().join("second"))
                        .is_ok_and(|text| text == "the cloud file second\n")
                })
            })
        },
    )?;
    ctx.settle(CONVERGE_TIMEOUT)?;

    // A mirror overwrites, and an overwrite has no undo.
    cli.config_set("syncMode", "push-only")?;
    ctx.wait_until(CONVERGE_TIMEOUT, "the confirmation of the mirror", || {
        of_kind("one-way-mode").is_ok_and(|open| open.len() == 1)
    })?;
    let mirror = of_kind("one-way-mode")?;
    ensure!(
        losses(&mirror[0]) == [("enable", "permanent")],
        "the confirmation of a mirror says permanent with the trash on: {mirror:?}"
    );
    cli.config_set("syncMode", "two-way")?;
    ctx.wait_until(CONVERGE_TIMEOUT, "the question to go", || {
        of_kind("one-way-mode").is_ok_and(|open| open.is_empty())
    })?;
    cli.wait_run_state("running", CONVERGE_TIMEOUT)?;
    ctx.settle(CONVERGE_TIMEOUT)?;
    ctx.allow_warning("type mismatch");
    ctx.allow_warning("A one-way mode needs the user's confirmation");
    Ok(())
}

fn trash_keeps_cloud_deletions(ctx: &mut Ctx) -> Result<(), Failure> {
    let home = ctx.primary.clone();
    start_primary(ctx)?;
    let local = home.local.join("docs/keep.txt");
    let cloud = home.cloud.join("docs/keep.txt");
    let mark = ctx.mark();
    write_file(&local, "worth keeping\n")?;
    ctx.converge_from(&mark, 1, CONVERGE_TIMEOUT)?;
    ctx.wait_exists(&cloud, CONVERGE_TIMEOUT)?;
    ctx.settle(CONVERGE_TIMEOUT)?;

    fs::remove_file(&cloud)?;
    ctx.wait_absent(&local, Duration::from_secs(90))?;
    ctx.settle(CONVERGE_TIMEOUT)?;
    let cli = ctx.cli();
    let listed = cli.json(&["trash", "list", "--json"])?;
    let entries = listed["entries"].as_array().cloned().unwrap_or_default();
    ensure!(entries.len() == 1, "expected one trash entry, got {listed}");
    ensure!(
        entries[0]["reason"] == "cloud-delete"
            && entries[0]["originalPath"].as_str() == Some(local.to_str().unwrap_or_default()),
        "unexpected trash entry: {}",
        entries[0]
    );
    ensure!(
        home.dir.join("trash").join(DEFAULT_PROFILE_ID).is_dir(),
        "the managed trash lives under the profile's vapor_dir"
    );

    let id = entries[0]["id"].as_str().unwrap_or_default().to_string();
    let mark = ctx.mark();
    let restored = cli.json(&["trash", "restore", &id, "--json"])?;
    ensure!(
        restored["restoredTo"].as_str() == Some(local.to_str().unwrap_or_default()),
        "restored somewhere else: {restored}"
    );
    ensure!(
        read_string(&local)? == "worth keeping\n",
        "restored content differs"
    );
    ctx.converge_from(&mark, 1, CONVERGE_TIMEOUT)?;
    ctx.wait_exists(&cloud, CONVERGE_TIMEOUT)?;
    ctx.settle(CONVERGE_TIMEOUT)?;
    let after = cli.json(&["trash", "list", "--json"])?;
    ensure!(
        after["entries"].as_array().is_some_and(Vec::is_empty),
        "a restored entry must leave the trash: {after}"
    );
    Ok(())
}

/// This process is the program: the daemon asks the system for the files of
/// each process of the user.
fn a_program_keeps_the_old_version_open(ctx: &mut Ctx) -> Result<(), Failure> {
    use std::io::Write as _;
    /// The daemon waits 50 times as long as its last question took before it
    /// asks again, and on a full host one question takes seconds.
    const NEXT_QUESTION: Duration = Duration::from_secs(150);
    let home = ctx.primary.clone();
    start_primary(ctx)?;
    let names = ["open.txt", "closed.txt"];
    let mark = ctx.mark();
    for name in names {
        write_file(&home.local.join(name), "version one\n")?;
    }
    ctx.converge_from(&mark, 2, CONVERGE_TIMEOUT)?;
    for name in names {
        ctx.wait_exists(&home.cloud.join(name), CONVERGE_TIMEOUT)?;
    }
    ctx.settle(CONVERGE_TIMEOUT)?;

    let cli = ctx.cli();
    let local = home.local.join("open.txt");
    let open_to_write = || fs::File::options().append(true).open(&local);
    let nothing_waits = || {
        fs::read_dir(&home.local).is_ok_and(|entries| {
            entries.flatten().all(|entry| {
                !entry
                    .file_name()
                    .to_string_lossy()
                    .starts_with(vapor_shared::constants::provider::TEMP_FILE_PREFIX)
            })
        })
    };
    let a_new_version_lands = |ctx: &Ctx, name: &str, body: &str| -> Result<(), Failure> {
        write_file(&home.cloud.join(name), body)?;
        ctx.wait_same_content(
            &home.local.join(name),
            &home.cloud.join(name),
            Duration::from_secs(90),
        )?;
        ctx.wait_until(NEXT_QUESTION, "the end of the old version", nothing_waits)
    };

    let mut program = open_to_write()?;
    a_new_version_lands(ctx, "open.txt", "version two\n")?;
    a_new_version_lands(ctx, "closed.txt", "version two\n")?;
    program.write_all(b"written after the landing\n")?;
    drop(program);
    let listed = cli.json(&["trash", "list", "--json"])?;
    let entries = listed["entries"].as_array().cloned().unwrap_or_default();
    ensure!(
        entries.len() == 1
            && entries[0]["reason"] == "replaced"
            && entries[0]["originalPath"].as_str() == local.to_str(),
        "only the version that was open is in the trash: {listed}"
    );
    let id = entries[0]["id"].as_str().unwrap_or_default();
    let kept = home
        .dir
        .join("trash")
        .join(DEFAULT_PROFILE_ID)
        .join(id)
        .join("open.txt");
    ensure!(
        read_string(&kept)? == "version one\nwritten after the landing\n",
        "the write of the program is lost"
    );
    ensure!(
        read_string(&local)? == "version two\n",
        "the new version has the name"
    );

    ctx.allow_warning("Kept both versions of a file that a program saved, or has open");
    cli.config_set("trash.enabled", "false")?;
    ctx.wait_until(CONVERGE_TIMEOUT, "the trash to be off", || {
        cli.config_get("trash.enabled")
            .is_ok_and(|value| value.trim() == "false")
    })?;
    ctx.settle(CONVERGE_TIMEOUT)?;
    let mut program = open_to_write()?;
    a_new_version_lands(ctx, "open.txt", "version three\n")?;
    ctx.wait_until(CONVERGE_TIMEOUT, "a conflict copy", || {
        conflict_copy_exists(&home.local, "open")
    })?;
    program.write_all(b"written with no trash\n")?;
    drop(program);
    ctx.wait_until(
        CONVERGE_TIMEOUT,
        "the write of the program in the cloud",
        || tree_contains_content(&home.cloud, b"version two\nwritten with no trash\n"),
    )?;
    ctx.settle(CONVERGE_TIMEOUT)
}

fn trash_on_the_sync_root_volume(ctx: &mut Ctx) -> Result<(), Failure> {
    let mut home = ctx.primary.clone();
    // The local root is a whole volume of its own, so its trash sits
    // inside the sync root; the runtime directory (and so the trash's
    // home location) stays on the sandbox's volume.
    let image = DiskImage::create(&ctx.sandbox.root, "local-volume", 64, ImageFs::Apfs)?;
    home.local = image.mount_point.clone();
    ctx.register_home(home.clone());
    ctx.configure_scope(&home)?;
    ctx.start_daemon()?;
    ctx.settle_home(&home, Duration::from_secs(3), Duration::from_secs(60))?;

    let local = home.local.join("docs/keep.txt");
    let cloud = home.cloud.join("docs/keep.txt");
    let mark = ctx.mark();
    write_file(&local, "kept on the external volume\n")?;
    ctx.converge_from(&mark, 1, CONVERGE_TIMEOUT)?;
    ctx.wait_exists(&cloud, CONVERGE_TIMEOUT)?;
    ctx.settle(CONVERGE_TIMEOUT)?;
    let inode_before = crate::scenarios::structure::inode_of(&local)?;

    fs::remove_file(&cloud)?;
    ctx.wait_absent(&local, Duration::from_secs(90))?;
    ctx.settle(CONVERGE_TIMEOUT)?;
    let cli = ctx.cli();
    let listed = cli.json(&["trash", "list", "--json"])?;
    let entries = listed["entries"].as_array().cloned().unwrap_or_default();
    ensure!(entries.len() == 1, "expected one trash entry, got {listed}");
    let id = entries[0]["id"].as_str().unwrap_or_default().to_string();
    let volume_trash = home
        .volume_trash(&image.mount_point)
        .ok_or_else(|| Failure::new("vapor.json holds no device id"))?
        .join(DEFAULT_PROFILE_ID);
    let payload = volume_trash.join(&id).join("keep.txt");
    ensure!(
        payload.is_file(),
        "the entry must live in the folder of this install on the sync root's volume at {}",
        payload.display()
    );
    ensure!(
        !image
            .mount_point
            .join(vapor_shared::constants::runtime::VAPOR_DIRECTORY_NAME)
            .join(vapor_shared::constants::runtime::TRASH_DIRECTORY_NAME)
            .exists(),
        "nothing goes to the trash folder that the volume had before installs had a folder each"
    );
    ensure!(
        crate::scenarios::structure::inode_of(&payload)? == inode_before,
        "the discard must be a rename on that volume, not a copy"
    );
    ensure!(
        !home
            .dir
            .join("trash")
            .join(DEFAULT_PROFILE_ID)
            .join(&id)
            .exists(),
        "nothing may be copied onto the runtime directory's volume"
    );
    ensure!(
        !home.cloud.join(".vapor").exists(),
        "the volume trash sits inside the sync root and must never sync"
    );

    let mark = ctx.mark();
    let restored = cli.json(&["trash", "restore", &id, "--json"])?;
    ensure!(
        restored["restoredTo"].as_str() == Some(local.to_str().unwrap_or_default()),
        "restored somewhere else: {restored}"
    );
    ensure!(
        crate::scenarios::structure::inode_of(&local)? == inode_before,
        "the restore must be a rename too"
    );
    ctx.converge_from(&mark, 1, CONVERGE_TIMEOUT)?;
    ctx.wait_exists(&cloud, CONVERGE_TIMEOUT)?;
    ctx.settle(CONVERGE_TIMEOUT)?;
    let after = cli.json(&["trash", "list", "--json"])?;
    ensure!(
        after["entries"].as_array().is_some_and(Vec::is_empty),
        "a restored entry must leave the trash: {after}"
    );
    ctx.keep_alive(Box::new(image));
    Ok(())
}

fn os_files_go_with_a_folder_by_a_copy(ctx: &mut Ctx) -> Result<(), Failure> {
    let mut home = ctx.primary.clone();
    // The local root is a folder on a volume of its own. A file holds
    // the name of the folder of Vapor at the top of that volume, so the
    // volume refuses a trash folder, and each discard is a copy to the
    // trash of the runtime directory, which only a worker makes.
    let image = DiskImage::create(&ctx.sandbox.root, "local-volume", 64, ImageFs::Apfs)?;
    let refused = image
        .mount_point
        .join(vapor_shared::constants::runtime::VAPOR_DIRECTORY_NAME);
    write_file(&refused, "not a folder\n")?;
    home.local = image.mount_point.join("local");
    fs::create_dir_all(&home.local)?;
    ctx.register_home(home.clone());
    ctx.configure_scope(&home)?;
    ctx.allow_warning("refused a trash directory");
    ctx.start_daemon()?;
    ctx.settle_home(&home, Duration::from_secs(3), Duration::from_secs(60))?;

    let inbox = home.local.join("Inbox");
    let mark = ctx.mark();
    write_file(&inbox.join("a.txt"), "synced before the cloud removed it\n")?;
    ctx.converge_from(&mark, 1, CONVERGE_TIMEOUT)?;
    ctx.wait_exists(&home.cloud.join("Inbox/a.txt"), CONVERGE_TIMEOUT)?;
    // The view of the folder, as Finder writes it. Its name never syncs.
    write_file(&inbox.join(".DS_Store"), "a view\n")?;
    ctx.settle(CONVERGE_TIMEOUT)?;

    fs::remove_dir_all(home.cloud.join("Inbox"))?;
    ctx.wait_absent(&inbox, Duration::from_secs(90))?;
    ctx.settle(CONVERGE_TIMEOUT)?;

    let listed = ctx.cli().json(&["trash", "list", "--json"])?;
    let entries = listed["entries"].as_array().cloned().unwrap_or_default();
    let mut names: Vec<String> = entries
        .iter()
        .filter_map(|entry| {
            Path::new(entry["originalPath"].as_str()?)
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
        })
        .collect();
    names.sort();
    ensure!(
        names == [".DS_Store", "a.txt"],
        "the trash must hold the synced file and the file of the OS: {listed}"
    );
    let copies = home
        .dir
        .join(vapor_shared::constants::runtime::TRASH_DIRECTORY_NAME)
        .join(DEFAULT_PROFILE_ID);
    for entry in &entries {
        let id = entry["id"].as_str().unwrap_or_default();
        ensure!(
            copies.join(id).is_dir(),
            "entry {id} must be a copy in the trash of the runtime directory"
        );
    }
    ensure!(
        refused.is_file(),
        "nothing may be made at the top of the volume"
    );
    ctx.keep_alive(Box::new(image));
    Ok(())
}

fn sync_now_after_a_full_cloud(ctx: &mut Ctx) -> Result<(), Failure> {
    use std::io::Write;

    let mut home = ctx.primary.clone();
    // The cloud folder sits on a small volume of its own, next to a
    // filler file that is not part of the sync scope.
    let image = DiskImage::create(&ctx.sandbox.root, "cloud-volume", 64, ImageFs::Apfs)?;
    home.cloud = image.mount_point.join("cloud");
    ctx.register_home(home.clone());
    ctx.configure_scope(&home)?;
    ctx.start_daemon()?;
    ctx.settle_home(&home, Duration::from_secs(3), Duration::from_secs(60))?;
    ctx.allow_warning("The cloud has no room");

    let filler = image.mount_point.join("filler.bin");
    let mut file = fs::File::create(&filler)?;
    let chunk = vec![0xA5u8; 1024 * 1024];
    let mut filled = 0usize;
    while file.write_all(&chunk).is_ok() {
        filled += 1;
        ensure!(filled < 128, "a 64 MiB volume took more than 128 MiB");
    }
    let _ = file.sync_all();
    drop(file);

    let local = home.local.join("docs/big.bin");
    let cloud = home.cloud.join("docs/big.bin");
    write_file(&local, vec![0x5Au8; 2 * 1024 * 1024])?;
    let cli = ctx.cli();
    ctx.wait_until(
        CONVERGE_TIMEOUT,
        "the profile to say that uploads wait",
        || {
            cli.status()
                .is_some_and(|status| status.run.reason.contains("uploads wait"))
        },
    )?;
    ensure!(
        !cloud.exists(),
        "an upload got through to a volume with no room"
    );
    ensure!(
        ctx.db().failed_intents().unwrap_or(0) == 0,
        "a full cloud must make the upload wait, not fail"
    );

    // Room comes back. The next automatic try is 15 minutes away; the
    // request is what brings the upload forward.
    fs::remove_file(&filler)?;
    cli.reconcile()?;
    ctx.wait_same_content(&local, &cloud, CONVERGE_TIMEOUT)?;
    cli.wait_run_state("running", CONVERGE_TIMEOUT)?;
    ctx.settle(CONVERGE_TIMEOUT)?;
    ctx.keep_alive(Box::new(image));
    Ok(())
}

fn case_collision_untouched(ctx: &mut Ctx) -> Result<(), Failure> {
    let mut home = ctx.primary.clone();
    let image = DiskImage::create(
        &ctx.sandbox.root,
        "cs-cloud",
        64,
        ImageFs::ApfsCaseSensitive,
    )?;
    home.cloud = image.mount_point.join("Vapor");
    ctx.register_home(home.clone());
    fs::create_dir_all(&home.cloud)?;
    write_file(&home.cloud.join("Readme.md"), "upper-case readme\n")?;
    write_file(&home.cloud.join("readme.md"), "lower-case readme\n")?;
    ctx.configure_scope(&home)?;
    ctx.start_daemon()?;
    ctx.settle_home(&home, Duration::from_secs(3), Duration::from_secs(60))?;
    // A second reconcile must not manufacture anything new.
    ctx.cli().reconcile()?;
    ctx.settle_home(&home, Duration::from_secs(3), Duration::from_secs(60))?;
    ensure!(
        read_string(&home.cloud.join("Readme.md"))? == "upper-case readme\n"
            && read_string(&home.cloud.join("readme.md"))? == "lower-case readme\n",
        "a cloud object was rewritten by the collision"
    );
    let cloud_names: Vec<String> = fs::read_dir(&home.cloud)?
        .flatten()
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .filter(|name| !name.starts_with('.'))
        .collect();
    ensure!(
        cloud_names.len() == 2,
        "the collision manufactured extra cloud objects: {cloud_names:?}"
    );
    let local_names: Vec<String> = fs::read_dir(&home.local)?
        .flatten()
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .filter(|name| !name.starts_with('.'))
        .collect();
    ensure!(
        local_names.len() == 2
            && local_names
                .iter()
                .filter(|name| name.contains("~conflict-"))
                .count()
                == 1,
        "expected the kept name plus one conflict copy, and nothing more after a second reconcile: {local_names:?}"
    );
    let timeline = ctx.cli().json(&["timeline", "--json"])?;
    ensure!(
        timeline.to_string().contains("\"collision\""),
        "the collision did not land on the timeline: {timeline}"
    );
    ctx.allow_warning("collides with a differently-cased local file");
    ctx.allow_warning("differ only by case");
    ctx.allow_warning("has names that one side cannot hold");
    ctx.set_oracle(OracleMode::Skip(
        "cloud root is case-sensitive and the local root is not".to_string(),
    ));
    ctx.keep_alive(Box::new(image));
    Ok(())
}

fn case_collision(ctx: &mut Ctx) -> Result<(), Failure> {
    let mut home = ctx.primary.clone();
    // The cloud root lives on a case-sensitive volume, like a real
    // cloud; the local root stays on the sandbox's case-insensitive
    // filesystem.
    let image = DiskImage::create(
        &ctx.sandbox.root,
        "cs-cloud",
        64,
        ImageFs::ApfsCaseSensitive,
    )?;
    home.cloud = image.mount_point.join("Vapor");
    ctx.register_home(home.clone());
    fs::create_dir_all(&home.cloud)?;
    write_file(&home.cloud.join("Readme.md"), "upper-case readme\n")?;
    write_file(&home.cloud.join("readme.md"), "lower-case readme\n")?;
    ensure!(
        home.cloud.join("Readme.md").exists() && home.cloud.join("readme.md").exists(),
        "the disk image is not case-sensitive"
    );
    ctx.configure_scope(&home)?;
    ctx.start_daemon()?;
    ctx.settle_home(&home, Duration::from_secs(3), Duration::from_secs(60))?;
    ensure!(
        tree_contains_content(&home.local, b"upper-case readme\n")
            && tree_contains_content(&home.local, b"lower-case readme\n"),
        "both colliding payloads must exist locally (one as a conflict copy); local has: {:?}",
        fs::read_dir(&home.local)
            .map(|entries| entries
                .flatten()
                .map(|entry| entry.file_name().to_string_lossy().into_owned())
                .collect::<Vec<_>>())
            .unwrap_or_default()
    );
    let cloud_listing: Vec<String> = fs::read_dir(&home.cloud)?
        .flatten()
        .map(|entry| {
            let name = entry.file_name().to_string_lossy().into_owned();
            let body = fs::read_to_string(entry.path()).unwrap_or_default();
            format!("{name}={body:?}")
        })
        .collect();
    ensure!(
        read_string(&home.cloud.join("Readme.md"))? == "upper-case readme\n"
            && read_string(&home.cloud.join("readme.md"))? == "lower-case readme\n",
        "the cloud objects were rewritten by the collision; cloud holds {cloud_listing:?}"
    );
    ensure!(
        conflict_copy_exists(&home.local, "Readme") || conflict_copy_exists(&home.local, "readme"),
        "the colliding payload did not become a conflict copy"
    );
    // The copy is aliased to its own cloud object: an edit to the copy
    // reaches the colliding cloud name, and the cloud gains no third file.
    let copy = crate::scenario::conflict_copies(&home.local, "Readme")
        .chain(crate::scenario::conflict_copies(&home.local, "readme"))
        .next()
        .ok_or_else(|| Failure::new("no conflict copy"))?;
    let aliased_cloud = if read_string(&copy)? == "lower-case readme\n" {
        home.cloud.join("readme.md")
    } else {
        home.cloud.join("Readme.md")
    };
    write_file(&copy, "edited on the device through the copy\n")?;
    ctx.wait_same_content(&copy, &aliased_cloud, Duration::from_secs(60))?;
    ctx.settle_home(&home, Duration::from_secs(3), Duration::from_secs(60))?;
    let cloud_names: Vec<String> = fs::read_dir(&home.cloud)?
        .flatten()
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .filter(|name| !name.starts_with('.'))
        .collect();
    ensure!(
        cloud_names.len() == 2,
        "the cloud keeps exactly its two objects, got {cloud_names:?}"
    );
    // The copy gets a number on both sides, and then the two trees are the same.
    let cli = ctx.cli_for(&home);
    let mut asked = Vec::new();
    ctx.wait_until(CONVERGE_TIMEOUT, "one question about both files", || {
        asked = open_decisions(&cli).unwrap_or_default();
        asked.len() == 1 && asked[0]["options"][0]["label"] == "Rename"
    })?;
    crate::scenarios::cli::answer_with_its_mark(
        &cli,
        &asked[0],
        vapor_shared::constants::decision::OPTION_RENAME,
    )?;
    ctx.wait_until(
        CONVERGE_TIMEOUT,
        "both files under names of their own",
        || {
            let numbered = |root: &Path| {
                let name = aliased_cloud.file_name().and_then(|name| name.to_str());
                name.is_some_and(|name| root.join(name.replace(".md", " (2).md")).is_file())
            };
            numbered(&home.local) && numbered(&home.cloud) && !copy.exists()
        },
    )?;
    ctx.settle_home(&home, Duration::from_secs(3), Duration::from_secs(60))?;
    ctx.allow_warning("has names that one side cannot hold");
    // Keep the image alive until the daemons are stopped by the
    // epilogue; then the drop detaches it.
    ctx.keep_alive(Box::new(image));
    Ok(())
}

/// How long the daemon gets to find that it can read an ignore file
/// again: when no event comes, it looks once a minute.
pub(crate) const RULES_READ_TIMEOUT: Duration =
    Duration::from_secs(IGNORE_RULES_RETRY_SECONDS + 30);

/// The line that the daemon writes when it cannot read an ignore file.
pub(crate) const RULES_NOT_KNOWN: &str = "The ignore rules of a folder are not known";

/// Takes every permission off `file`. False, with the permissions back,
/// when they do not stop this user.
pub(crate) fn make_unreadable(ctx: &mut Ctx, file: &Path) -> Result<bool, Failure> {
    crate::scenarios::sync::set_mode(file, 0o000)?;
    if fs::read(file).is_err() {
        return Ok(true);
    }
    ctx.note("permissions do not stop this user: the file can be read");
    crate::scenarios::sync::set_mode(file, 0o644)?;
    Ok(false)
}

/// Waits until `vapor status` gives `folder` as a thing that cannot sync,
/// with `file` in the reason, no try, and no time of a next one. A file of
/// the folder whose work was in the queue already is one more item, with
/// the same reason. Nothing else is in the list.
pub(crate) fn wait_for_the_held_folder(
    ctx: &Ctx,
    folder: &Path,
    file: &Path,
) -> Result<(), Failure> {
    let reason = format!("cannot read the ignore file {}: ", file.display());
    let path_of = |row: &serde_json::Value| row["path"].as_str().map(PathBuf::from);
    let waits_for_the_file = |row: &serde_json::Value| {
        path_of(row).is_some_and(|path| path.starts_with(folder))
            && row["attempts"] == 0
            && row.get("nextAttemptMs").is_none()
            && row["reason"]
                .as_str()
                .is_some_and(|given| given.starts_with(&reason))
    };
    ctx.wait_until(
        CONVERGE_TIMEOUT,
        "vapor status names the folder and its ignore file",
        || {
            ctx.cli().json(&["status", "--json"]).is_ok_and(|status| {
                status["blockedFiles"].as_array().is_some_and(|rows| {
                    status["blocked"] == rows.len()
                        && status["profiles"][0]["unreadRules"] == 1
                        && rows.iter().all(waits_for_the_file)
                        && rows
                            .iter()
                            .any(|row| path_of(row).as_deref() == Some(folder))
                })
            })
        },
    )
}

fn unread_ignore_file_holds_its_folder(ctx: &mut Ctx) -> Result<(), Failure> {
    let home = ctx.primary.clone();
    let (project, project_there) = (home.local.join("project"), home.cloud.join("project"));
    let rules = project.join(".gitignore");
    write_file(&rules, "secret.env\n")?;
    write_file(&project.join("secret.env"), "TOKEN=not-for-the-cloud\n")?;
    write_file(&project.join("notes.txt"), "notes\n")?;
    ctx.oracle_ignore("secret.env");
    let daemon = start_primary(ctx)?;
    ctx.wait_exists(&project_there.join("notes.txt"), CONVERGE_TIMEOUT)?;
    ctx.settle(CONVERGE_TIMEOUT)?;

    if !make_unreadable(ctx, &rules)? {
        return Ok(());
    }
    ctx.allow_warning(RULES_NOT_KNOWN);
    write_file(&project.join("new.txt"), "new\n")?;
    let secret = project.join("secret.env");
    let secret_is_untouched =
        || read_string(&secret).is_ok_and(|text| text == "TOKEN=not-for-the-cloud\n");
    let stays_here = |what: &str| {
        wait::hold_for(Duration::from_secs(5), what, || {
            secret_is_untouched()
                && !project_there.join("secret.env").exists()
                && !project_there.join("new.txt").exists()
        })
    };
    let elsewhere_syncs = |ctx: &Ctx, name: &str| {
        write_file(&home.local.join("other").join(name), "list\n")?;
        ctx.wait_exists(&home.cloud.join("other").join(name), CONVERGE_TIMEOUT)
    };
    elsewhere_syncs(ctx, "todo.txt")?;
    stays_here("nothing of the folder goes to the cloud")?;
    wait_for_the_held_folder(ctx, &project, &rules)?;
    let named = rules.display().to_string();
    let blocked = ctx.cli().ok(&["blocked"])?;
    ensure!(
        blocked.contains(&named) && !blocked.contains("0 tries") && !blocked.contains("next try"),
        "vapor blocked does not name the ignore file: {blocked}"
    );
    let ignored = ctx.cli().json(&["ignored", "--json"])?;
    ensure!(
        ignored["unreadRules"][0]["path"] == named.as_str(),
        "vapor ignored does not name the ignore file: {ignored}"
    );
    let ignored = ctx.cli().ok(&["ignored"])?;
    ensure!(
        !ignored.contains("No file or folder on this device is ignored."),
        "vapor ignored says that nothing is ignored, and it does not know the rules: {ignored}"
    );

    // The rules are read before anything syncs, so a start finds the
    // folder in the same state.
    ctx.stop_daemon(daemon)?;
    ctx.start_daemon()?;
    elsewhere_syncs(ctx, "after-the-restart.txt")?;
    wait_for_the_held_folder(ctx, &project, &rules)?;
    stays_here("nothing of the folder goes to the cloud after a restart")?;

    crate::scenarios::sync::set_mode(&rules, 0o644)?;
    ctx.wait_exists(&project_there.join("new.txt"), RULES_READ_TIMEOUT)?;
    ctx.settle(CONVERGE_TIMEOUT)?;
    ensure!(
        secret_is_untouched() && !project_there.join("secret.env").exists(),
        "the folder must sync by its rules when they can be read"
    );
    let ignored = ctx.cli().json(&["ignored", "--json"])?;
    ensure!(
        ignored.get("unreadRules").is_none(),
        "vapor ignored must name no ignore file when each one can be read: {ignored}"
    );
    let status = ctx.cli().json(&["status", "--json"])?;
    ensure!(
        status["blocked"] == 0 && status["profiles"][0]["unreadRules"] == 0,
        "nothing waits when the rules can be read: {status}"
    );
    Ok(())
}

fn mirror_keeps_what_unread_rules_may_hide(ctx: &mut Ctx) -> Result<(), Failure> {
    let home = ctx.primary.clone();
    let (project, project_there) = (
        home.local.join("top/project"),
        home.cloud.join("top/project"),
    );
    let (rules, private) = (project.join(".vaporignore"), project.join("private.txt"));
    // The mirror takes both from this device: one next to the folder
    // while the folder waits, one in the folder when it does not.
    let (sibling, extra) = (
        home.local.join("top/sibling.txt"),
        project.join("extra.txt"),
    );
    let fill_the_cloud = |notes: &str| {
        write_file(&project_there.join(".vaporignore"), "private.txt\n")?;
        write_file(&project_there.join("notes.txt"), notes)
    };
    write_file(&home.cloud.join("top/sibling.txt"), "sibling\n")?;
    fs::create_dir_all(&home.local)?;
    fill_the_cloud("notes\n")?;
    ctx.configure_scope(&home)?;
    ctx.cli().config_set("syncMode", "pull-only")?;
    ctx.start_daemon_confirming_one_way()?;
    ctx.wait_exists(&project.join("notes.txt"), CONVERGE_TIMEOUT)?;
    ctx.wait_exists(&rules, CONVERGE_TIMEOUT)?;
    ctx.wait_exists(&sibling, CONVERGE_TIMEOUT)?;
    ctx.settle(CONVERGE_TIMEOUT)?;

    // The rules that came down keep one file on this device alone.
    write_file(&private, "on this device only\n")?;
    ctx.oracle_ignore("private.txt");
    ctx.cli().reconcile()?;
    ctx.settle(CONVERGE_TIMEOUT)?;
    ensure!(private.exists(), "the rules keep the file");

    if !make_unreadable(ctx, &rules)? {
        return Ok(());
    }
    ctx.allow_warning(RULES_NOT_KNOWN);
    let stays_here = |what: &str| {
        wait::hold_for(Duration::from_secs(5), what, || {
            private.exists()
                && extra.exists()
                && rules.exists()
                && project.join("notes.txt").exists()
        })
    };
    write_file(&extra, "no rule hides it\n")?;
    ctx.cli().reconcile()?;
    stays_here("the mirror removes nothing in the folder")?;
    wait_for_the_held_folder(ctx, &project, &rules)?;
    fs::remove_dir_all(home.cloud.join("top"))?;
    ctx.cli().reconcile()?;
    ctx.wait_until(
        CONVERGE_TIMEOUT,
        "the removal in the cloud reaches this device: the file next to the folder is gone",
        || !sibling.exists(),
    )?;
    stays_here("the mirror does not remove the folder above it")?;

    // The folder comes back in the cloud, with other content.
    fill_the_cloud("notes, a new version\n")?;
    crate::scenarios::sync::set_mode(&rules, 0o644)?;
    ctx.wait_same_content(
        &project_there.join("notes.txt"),
        &project.join("notes.txt"),
        RULES_READ_TIMEOUT,
    )?;
    ctx.settle(CONVERGE_TIMEOUT)?;
    ensure!(
        read_string(&private)? == "on this device only\n",
        "a file that the rules hide stays as it was"
    );
    ensure!(
        !extra.exists(),
        "the mirror goes on when the rules are known: a file that no rule hides leaves this device"
    );
    Ok(())
}

#[cfg(unix)]
fn mirror_compares_before_it_downloads(ctx: &mut Ctx) -> Result<(), Failure> {
    use std::os::unix::fs::PermissionsExt;

    let home = ctx.primary.clone();
    let body = "the bytes of the cloud\n";
    fs::create_dir_all(&home.local)?;
    write_file(&home.cloud.join("same.txt"), body)?;
    write_file(&home.cloud.join("other.txt"), body)?;
    ctx.configure_scope(&home)?;
    ctx.cli().config_set("syncMode", "pull-only")?;
    ctx.start_daemon_confirming_one_way()?;
    let (same, other) = (home.local.join("same.txt"), home.local.join("other.txt"));
    ctx.wait_exists(&same, CONVERGE_TIMEOUT)?;
    ctx.wait_exists(&other, CONVERGE_TIMEOUT)?;
    ctx.settle(CONVERGE_TIMEOUT)?;

    let log = home.daemon_log();
    let compares = || {
        let line = format!("nothing to download. path={}", same.display());
        fs::read_to_string(&log)
            .unwrap_or_default()
            .lines()
            .filter(|logged| logged.contains(&line))
            .count()
    };
    // A download lands as a new file, so a new inode is a download.
    let inode = inode_of(&same)?;
    let replaced = || inode_of(&same).is_ok_and(|now| now != inode);
    let downloads_nothing = |ctx: &Ctx, seen: usize, what: &str| {
        ctx.wait_until(
            CONVERGE_TIMEOUT,
            &format!("the mirror answers {what}"),
            || compares() > seen || replaced(),
        )?;
        ensure!(
            !replaced(),
            "{what} must bring no download, and a download replaced the file"
        );
        wait::hold_for(
            Duration::from_secs(5),
            &format!("{what}: no download replaces the file later"),
            || !replaced(),
        )
    };

    // The same bytes, written in place: a new time and no new byte. A
    // worker reads the file, and the mirror downloads nothing.
    let seen = compares();
    write_file(&same, body)?;
    downloads_nothing(ctx, seen, "the same bytes written in place")?;

    // A change of mode changes no byte and no time: the index row
    // answers, with no read. It comes after the write above on purpose.
    // Right after a download, the file still has the size and the time
    // that the daemon wrote, and the record of the daemon's own writes
    // takes a change of mode in that window as its own echo, so no
    // download is asked for at all and the step would prove nothing.
    let seen = compares();
    fs::set_permissions(&same, fs::Permissions::from_mode(0o600))?;
    downloads_nothing(ctx, seen, "a change of mode")?;

    // Other bytes of the same size: the mirror brings the cloud back.
    write_file(&other, body.to_uppercase())?;
    ctx.wait_until(
        CONVERGE_TIMEOUT,
        "the mirror brings the bytes of the cloud back over an edit of the same size",
        || read_string(&other).is_ok_and(|text| text == body),
    )?;
    ctx.settle(CONVERGE_TIMEOUT)?;
    ensure!(
        read_string(&same)? == body
            && read_string(&home.cloud.join("same.txt"))? == body
            && read_string(&home.cloud.join("other.txt"))? == body,
        "the cloud and this device must hold the bytes of the cloud"
    );
    // A late download brings the same bytes back, under a new inode.
    ensure!(
        !replaced(),
        "no download may replace the file that held the bytes of the cloud"
    );
    Ok(())
}

#[cfg(not(unix))]
fn mirror_compares_before_it_downloads(_ctx: &mut Ctx) -> Result<(), Failure> {
    Err(Failure::new("the scenario needs a Unix host"))
}
