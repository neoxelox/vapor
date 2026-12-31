//! Google Drive: the real `vapor` and `vapord` against the dedicated
//! test account. These scenarios run only with `--provider gdrive`,
//! which the default run and CI never pass.
//!
//! Each one syncs a folder of its own under the folder of the run. The
//! other device is the harness, which acts on that folder through the
//! provider crate ([`CloudSide`]). A scenario watches the daemon on
//! this machine (its queue, its status, the local folder) and asks the
//! cloud only for what it asserts, so a run costs the account few
//! requests.
//!
//! One wait of each kind notes how long it took (`measured: ...` in
//! the report). The budgets below come from those figures; the process
//! document lists them.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

use vapor_shared::{ProviderErrorKind, constants};

use crate::cloud::{CloudFile, CloudSide};
use crate::daemon::Signal;
use crate::drive::SignIn;
use crate::host::Need;
use crate::sandbox::Home;
use crate::scenario::{
    Ctx, Expect, Scenario, conflict_copies, conflict_copy_exists, tree_contains_content, write_file,
};
use crate::scenarios::modes::{RULES_NOT_KNOWN, make_unreadable, wait_for_the_held_folder};
use crate::scenarios::resilience::wait_open_decision;
use crate::scenarios::sync::{each_is_in_the_trash, timeline_of};
use crate::wait;
use crate::{Failure, ensure};

// The wait budgets. Each is three times the slowest sample of its
// kind of wait, from full runs on a Mac with three scenarios at a
// time, rounded up to 5 seconds. The harness doubles a budget at that
// width, as it does for every scenario that shares a host. The samples
// are in the process document, and one wait of each kind notes its
// time in the report, so a budget is checked against new figures at
// each run.

/// From the start of a daemon to a profile that syncs, or that says
/// that it needs a sign-in: the sign-in is read, the cloud folder is
/// found, and the place of the changes feed is read.
const STARTUP: Duration = Duration::from_secs(10);
/// A change on this device, from the write to the cloud: the quiet
/// window of the watcher, the hash, and the requests. The slowest kind
/// is five new files in two new folders.
const TO_THE_CLOUD: Duration = Duration::from_secs(35);
/// A change in the cloud, from the request of the other device to this
/// device: Google reports the change, the next poll of the feed reads
/// it, and one download or one rename follows.
const FROM_THE_CLOUD: Duration = Duration::from_secs(55);
/// The upload of [`LARGE_FILE_BYTES`] after a restart, from the start
/// of the daemon to the whole file in the cloud.
const LARGE_UPLOAD: Duration = Duration::from_secs(55);
/// From a new sign-in to a profile that syncs again: the daemon looks
/// at its cloud folder each 15 seconds.
const SIGN_IN_TAKES_EFFECT: Duration = Duration::from_secs(35);
/// From a second folder at the path of the cloud root, which Drive
/// made first, to the end of the merge: the changes feed reports the
/// folder, the daemon holds the profile, and a check of the root 15
/// seconds later lets the provider move the files. A first figure, two
/// times [`FROM_THE_CLOUD`], until runs give samples.
const TWO_ROOTS_MERGED: Duration = Duration::from_secs(110);
/// From the moment a daemon stands still with uploads on their way to a
/// file of them in the cloud: the requests are sent, and only Drive
/// works on them.
const SENT_REQUESTS_LAND: Duration = Duration::from_secs(5);
/// How often a wait asks the cloud. Each question is a request or two
/// to an account that other runs use too, so it is slower than the
/// polls of this machine.
const CLOUD_POLL: Duration = Duration::from_secs(2);
/// Larger than what Google Drive takes in one request (5 MiB), so the
/// upload is a session of several requests that a kill can land in.
const LARGE_FILE_BYTES: usize = 24 * 1024 * 1024;
const _: () = assert!(LARGE_FILE_BYTES > 5 * 1024 * 1024);

/// When an object was made that is older than all of a scenario.
const LONG_AGO: &str = "2020-01-02T03:04:05.000Z";

const NEEDS: &[Need] = &[Need::NativeWatcher, Need::Gdrive];
const NEEDS_UNIX: &[Need] = &[Need::NativeWatcher, Need::Gdrive, Need::Unix];

pub fn scenarios() -> Vec<Scenario> {
    vec![
        Scenario {
            id: "S99",
            name: "drive-changes-here-reach-the-cloud",
            proves: "with Google Drive, a new file, an edit of it, and its deletion on this device each reach the cloud folder",
            needs: NEEDS,
            expect: Expect::Pass,
            run: |ctx| with_the_cloud_in_mind(changes_here_reach_the_cloud(ctx)),
        },
        Scenario {
            id: "S100",
            name: "drive-changes-in-the-cloud-reach-this-device",
            proves: "with Google Drive, a new file, an edit of it, and its deletion in the cloud each reach this device through the changes feed, and the deleted file waits in the trash",
            needs: NEEDS,
            expect: Expect::Pass,
            run: |ctx| with_the_cloud_in_mind(changes_in_the_cloud_reach_this_device(ctx)),
        },
        Scenario {
            id: "S101",
            name: "drive-file-renamed-in-the-cloud",
            proves: "with Google Drive, a file that gets another name in the cloud is the same file under the new name on this device (same inode), with no download and nothing in the trash",
            needs: NEEDS_UNIX,
            expect: Expect::Pass,
            run: |ctx| with_the_cloud_in_mind(file_renamed_in_the_cloud(ctx)),
        },
        Scenario {
            id: "S102",
            name: "drive-folder-renamed-in-the-cloud",
            proves: "with Google Drive, a folder that gets another name in the cloud is one rename of the same folder on this device (same inode for the folder and its files), with its ignored file still in it and nothing in the trash",
            needs: NEEDS_UNIX,
            expect: Expect::Pass,
            run: |ctx| with_the_cloud_in_mind(folder_renamed_in_the_cloud(ctx)),
        },
        Scenario {
            id: "S103",
            name: "drive-conflict-keeps-both",
            proves: "with Google Drive, a file that changed on this device and in the cloud while Vapor did not run keeps both versions on both sides, and the timeline names the file",
            needs: NEEDS,
            expect: Expect::Pass,
            run: |ctx| with_the_cloud_in_mind(conflict_keeps_both(ctx)),
        },
        Scenario {
            id: "S104",
            name: "drive-kill-during-an-upload",
            proves: "with Google Drive, a daemon that is killed while a large upload is on its way sends the file again after the restart: the cloud holds it one time, byte for byte",
            needs: NEEDS_UNIX,
            expect: Expect::Pass,
            run: |ctx| with_the_cloud_in_mind(kill_during_an_upload(ctx)),
        },
        Scenario {
            id: "S105",
            name: "drive-refused-sign-in-holds-the-profile",
            proves: "a sign-in that Google refuses holds the profile with its queue intact and names the command; a new sign-in ends the hold with no restart, and the file that waited reaches the cloud",
            needs: NEEDS,
            expect: Expect::Pass,
            run: |ctx| with_the_cloud_in_mind(refused_sign_in_holds_the_profile(ctx)),
        },
        Scenario {
            id: "S265",
            name: "drive-sign-out-stops-the-profile-at-once",
            proves: "vapor auth logout in the middle of an upload stops it: the status right after the command asks for a sign-in, the cloud gets no whole file, and nothing fails; vapor auth login ends the hold within seconds, and the file arrives",
            needs: NEEDS,
            expect: Expect::Pass,
            run: |ctx| with_the_cloud_in_mind(sign_out_stops_the_profile_at_once(ctx)),
        },
        Scenario {
            id: "S106",
            name: "drive-expired-access-token-is-refreshed",
            proves: "a daemon whose access token is past its time gets a new one from Google and syncs, with no question to the user and no write into the secret store",
            needs: NEEDS,
            expect: Expect::Pass,
            run: |ctx| with_the_cloud_in_mind(expired_access_token_is_refreshed(ctx)),
        },
        Scenario {
            id: "S107",
            name: "drive-refused-access-token-is-refreshed",
            proves: "a daemon whose access token Google Drive refuses, before its time is over, gets a new one and sends the request again: sync goes on with no question to the user and no write into the secret store",
            needs: NEEDS,
            expect: Expect::Pass,
            run: |ctx| with_the_cloud_in_mind(refused_access_token_is_refreshed(ctx)),
        },
        Scenario {
            id: "S108",
            name: "drive-folder-renamed-here-is-one-move",
            proves: "with Google Drive, a synced folder that is renamed on this device is one move of the cloud folder: the folder and each file in it keep their ids, so nothing is sent again and nothing is removed; of two files with the same text, one that gets another name while the folder of the other one does, also right after a save that changed nothing, each keeps its own object",
            needs: NEEDS,
            expect: Expect::Pass,
            run: |ctx| with_the_cloud_in_mind(folder_renamed_here_is_one_move(ctx)),
        },
        Scenario {
            id: "S139",
            name: "drive-cloud-file-replaced-before-its-deletion",
            proves: "with Google Drive, a file that is deleted on this device, and that another device writes again while the deletion waits for a place to run, stays in the cloud with the content of the other device and comes back to this device: the deletion removes only the object that it compared",
            needs: NEEDS,
            expect: Expect::Pass,
            run: |ctx| with_the_cloud_in_mind(cloud_file_replaced_before_its_deletion(ctx)),
        },
        Scenario {
            id: "S146",
            name: "drive-folder-case-rename-during-an-upload",
            proves: "with Google Drive, a synced folder that gets a name in other capitals on this device while a large file in it uploads is one move of the cloud folder: the folder and the files that it held keep their ids, the large file is in the cloud one time under the new name, and nothing is kept twice or removed",
            needs: &[Need::NativeWatcher, Need::Gdrive, Need::CaseInsensitiveFs],
            expect: Expect::Pass,
            run: |ctx| with_the_cloud_in_mind(folder_case_rename_during_an_upload(ctx)),
        },
        Scenario {
            id: "S148",
            name: "drive-idle-profile-checks-its-root-through-the-feed",
            proves: "with Google Drive, an idle profile sends no request about its cloud folder between two polls of the changes feed, and the feed polls each 5 s",
            needs: NEEDS,
            expect: Expect::Pass,
            run: |ctx| with_the_cloud_in_mind(idle_profile_checks_its_root_through_the_feed(ctx)),
        },
        Scenario {
            id: "S149",
            name: "drive-cloud-folder-moved-holds-the-profile",
            proves: "with Google Drive, a cloud folder that gets another name, another place, or goes to the trash holds the profile behind a root-missing question at the report of the changes feed, the device keeps its files, a folder that is put back lifts the hold, and recreate makes a new folder with the files of the device",
            needs: NEEDS,
            expect: Expect::Pass,
            run: |ctx| with_the_cloud_in_mind(cloud_folder_moved_holds_the_profile(ctx)),
        },
        Scenario {
            id: "S160",
            name: "drive-nested-profile-held-before-it-runs",
            proves: "with Google Drive, of two profiles on one local folder whose cloud folders are one inside the other, the later one is held; after a restart it is held again before it looks at its cloud folder, and a file written while the daemon was stopped reaches the cloud folder of the first profile and never the one of the second",
            needs: NEEDS,
            expect: Expect::Pass,
            run: |ctx| with_the_cloud_in_mind(nested_profile_held_before_it_runs(ctx)),
        },
        Scenario {
            id: "S163",
            name: "drive-take-of-a-missing-root-makes-no-folder",
            proves: "with Google Drive, a take of the path of a cloud folder that went away, as the daemon takes the root that it adopted, finds no folder and makes none; the profile waits behind a root-missing question with every file on the device, and the folder that is put back is taken again and lifts the hold",
            needs: NEEDS,
            expect: Expect::Pass,
            run: |ctx| with_the_cloud_in_mind(take_of_a_missing_root_makes_no_folder(ctx)),
        },
        Scenario {
            id: "S167",
            name: "drive-folder-moved-here-and-renamed-in-the-cloud",
            proves: "with Google Drive, a folder that this device sent up has its id in the index with no scan; when this device moves it into another folder while the cloud gives it another name, both while Vapor is paused, it ends as the same cloud folder moved to the place of this device: the folder and each file in it keep their ids and their content, no second folder is left in the cloud, and nothing goes to the trash of this device",
            needs: NEEDS,
            expect: Expect::Pass,
            run: |ctx| with_the_cloud_in_mind(folder_moved_here_and_renamed_in_the_cloud(ctx)),
        },
        Scenario {
            id: "S287",
            name: "drive-removal-after-both-sides-moved-back",
            proves: "with Google Drive, a file and a folder that this device moved, and that both sides then moved back while Vapor was paused, keep the removals that the user made after that: the file, and one file of the folder, leave the cloud, and neither one comes back to this device",
            needs: NEEDS,
            expect: Expect::Pass,
            run: |ctx| with_the_cloud_in_mind(removal_after_both_sides_moved_back(ctx)),
        },
        Scenario {
            id: "S171",
            name: "drive-files-moved-behind-slow-uploads-are-moves",
            proves: "with Google Drive, synced files that this device moves into another folder while large uploads hold every place for an upload, for longer than the nine seconds that a deletion waited before, are moves of the same cloud objects: the deletion of each old name could take a place in the paced lane of small work at once, and it waits while the upload of its size waits; each file keeps its id, nothing is removed from the cloud, and nothing goes to the trash of this device",
            needs: NEEDS,
            expect: Expect::Pass,
            run: |ctx| with_the_cloud_in_mind(files_moved_behind_slow_uploads_are_moves(ctx)),
        },
        Scenario {
            id: "S175",
            name: "drive-folder-moved-in-arrives-whole",
            proves: "with Google Drive, a folder that another device made and filled outside the synced folder before this daemon first started, and then moves in, reaches this device with every file and subfolder in it",
            needs: NEEDS,
            expect: Expect::Pass,
            run: |ctx| with_the_cloud_in_mind(folder_moved_in_arrives_whole(ctx)),
        },
        Scenario {
            id: "S178",
            name: "drive-cloud-only-files-decision",
            proves: "with Google Drive, a folder removed on this device whose cloud folder holds a Google Docs file stays in the cloud with that file and comes back here empty, with one cloud-only-files decision that names the file; remove moves the file to the trash of Google Drive and the folder leaves both sides",
            needs: NEEDS,
            expect: Expect::Pass,
            run: |ctx| with_the_cloud_in_mind(cloud_only_files_decision(ctx)),
        },
        Scenario {
            id: "S288",
            name: "drive-another-folder-where-the-cloud-moved-one-away",
            proves: "with Google Drive, this device has another folder at the place of one that was moved in the cloud: a new folder, one with a file of an old name, one that came back from a backup, and one that the user makes while Vapor runs. Each keeps its files at its place on both sides, and the moved folder is on both sides with all that it held. A folder that a program saved as a whole, and that went up since, follows the cloud as one folder. Nothing goes to the trash of this device",
            needs: NEEDS_UNIX,
            expect: Expect::Pass,
            run: |ctx| with_the_cloud_in_mind(another_folder_where_the_cloud_moved_one_away(ctx)),
        },
        Scenario {
            id: "S294",
            name: "drive-packages-of-one-shape",
            proves: "with Google Drive, five packages whose files all have the date that npm gives them, the same names and sizes, and two of three files with the same text: a tool gives four of them another name and puts new ones at the places of the first two, and a new version comes next to an old one that goes. Each file is there on both sides with its own content, none has that of another package, and no file loses its cloud object to another one with the same text",
            needs: NEEDS,
            expect: Expect::Pass,
            run: |ctx| with_the_cloud_in_mind(packages_of_one_shape_keep_their_content(ctx)),
        },
        Scenario {
            id: "S300",
            name: "drive-folder-removed-in-the-cloud-during-a-save",
            proves: "with Google Drive, another device removes a synced folder while a large file that the user saved in it goes up: its other files leave this device and are in the trash, and the saved file stays and is in the cloud again, byte for byte",
            needs: NEEDS_UNIX,
            expect: Expect::Pass,
            run: |ctx| with_the_cloud_in_mind(folder_removed_during_a_save(ctx)),
        },
        Scenario {
            id: "S303",
            name: "drive-idle-while-a-check-of-a-save-waits",
            proves: "with Google Drive, saves of synced files whose uploads a kill cut off reach the cloud after the restart; and while Vapor waits to hear whether Drive still makes one of the lost uploads, it asks for the versions of no file and looks up no name",
            needs: NEEDS_UNIX,
            expect: Expect::Pass,
            run: |ctx| with_the_cloud_in_mind(idle_while_a_check_of_a_save_waits(ctx)),
        },
        Scenario {
            id: "S282",
            name: "drive-cloud-only-files-under-a-file",
            proves: "with Google Drive, a file takes the name of a synced folder here, and a folder in it holds a Google Docs file in the cloud: one question names the document, the daemon comes to rest while it waits, remove takes the document and the folders out of the cloud and sends the file up in their place, keep leaves them and asks at once whether the file or the folder stays, and when the user removes the document in Google Drive with no answer, a scan ends the question and sends the file up",
            needs: NEEDS,
            expect: Expect::Pass,
            run: |ctx| with_the_cloud_in_mind(cloud_only_files_under_a_file(ctx)),
        },
        Scenario {
            id: "S180",
            name: "drive-folder-from-the-cloud-renamed-in-the-cloud",
            proves: "with Google Drive, a folder that the changes feed brought to this device, and that then gets another name in the cloud, is one rename of the same folder on this device (same inode for the folder and its files), with its ignored file still in it and nothing in the trash",
            needs: NEEDS_UNIX,
            expect: Expect::Pass,
            run: |ctx| with_the_cloud_in_mind(folder_from_the_cloud_renamed_in_the_cloud(ctx)),
        },
        Scenario {
            id: "S182",
            name: "drive-file-over-synced-folder-asks-about-what-the-index-never-saw",
            proves: "with Google Drive, two synced folders that each hold a file sent from this device and a file that came down, and that this device replaces with files while Vapor is paused: the cloud folder that holds only what the index saw goes with no question and the file takes its name; the cloud folder where another device put a new file opens one type-mismatch question that names that file, both sides keep what they hold, nothing waits, and nothing goes to the trash of this device",
            needs: NEEDS,
            expect: Expect::Pass,
            run: |ctx| {
                with_the_cloud_in_mind(file_over_synced_folder_with_and_without_a_new_cloud_file(
                    ctx,
                ))
            },
        },
        Scenario {
            id: "S183",
            name: "drive-cloud-root-made-twice-is-merged",
            proves: "with Google Drive, a cloud folder that this device made at its first contact and filled, while another device made the same folder and Drive made that one first, is merged into the first one with no question: the profile holds while it runs and syncs with the first folder after, the files of this device move there, a file that both sent is there one time, the file of the other device comes down, the later folder is in the trash of Drive, and nothing goes to the trash of this device",
            needs: NEEDS,
            expect: Expect::Pass,
            run: |ctx| with_the_cloud_in_mind(cloud_root_made_twice_is_merged(ctx)),
        },
        Scenario {
            id: "S191",
            name: "drive-folder-case-rename-in-the-cloud-holds-the-saves-under-it",
            proves: "with Google Drive, a synced folder that gets a name in other capitals in the cloud while a large file in it uploads from this device keeps its name here until the upload ends; a file saved in it with no change, a file removed, and a new file wait for the rename with no try spent, and end under the new name: the unchanged file keeps its cloud object, the removed file is gone on both sides, the cloud holds one folder, and nothing goes to the trash of this device",
            needs: &[Need::NativeWatcher, Need::Gdrive, Need::CaseInsensitiveFs],
            expect: Expect::Pass,
            run: |ctx| {
                with_the_cloud_in_mind(folder_case_rename_in_the_cloud_holds_the_saves_under_it(
                    ctx,
                ))
            },
        },
        Scenario {
            id: "S200",
            name: "drive-saves-around-a-cloud-rename-of-their-folder-stay-in-it",
            proves: "with Google Drive, a save, a new file, and a deletion in a synced folder in the moment in which another device gives the folder another name, before the changes feed reports it, end in the same cloud folder under its new name: the cloud holds one folder, a file with no change keeps its object, the saved file keeps its object with the new bytes, the deleted file is gone on both sides, and nothing goes to the trash of this device",
            needs: NEEDS,
            expect: Expect::Pass,
            run: |ctx| {
                with_the_cloud_in_mind(saves_around_a_cloud_rename_of_their_folder_stay_in_it(ctx))
            },
        },
        Scenario {
            id: "S217",
            name: "drive-each-synced-file-has-a-row",
            proves: "with Google Drive, a file that another device makes, renames, and removes has a row in vapor timeline for each of the three, and so has a file that this device sent when the daemon was killed before it read the answer of Drive: after the restart it has one row, with no second upload",
            needs: NEEDS_UNIX,
            expect: Expect::Pass,
            run: |ctx| with_the_cloud_in_mind(each_synced_file_has_a_row(ctx)),
        },
        Scenario {
            id: "S211",
            name: "drive-folders-are-listed-before-a-profile-exists",
            proves: "with Google Drive and a sign-in for no profile, vapor folders list --json gives one level of the account: files left out, two folders of one name as one row, a folder with a slash in its name with no path, and a path on the command line with the letters that Drive stores, or refused when Drive has the name in both Unicode forms; vapor auth account names the account and keeps its picture; vapor profiles check says that the cloud folder is new and makes nothing; after the start of vapor init the daemon makes that folder and syncs into it",
            needs: NEEDS_UNIX,
            expect: Expect::Pass,
            run: |ctx| {
                with_the_cloud_in_mind(cloud_folders_are_listed_before_a_profile_exists(ctx))
            },
        },
        Scenario {
            id: "S236",
            name: "drive-mirror-compares-before-it-downloads",
            proves: "with Google Drive, a yes to a pull-only mirror that comes before the daemon runs looks into the account, and the mirror starts with no second question; it compares a file before it downloads it: the same bytes written in place, a change of mode, a new version in Drive with the same bytes, and the same bytes in place again bring no download, no request for content, and no new inode; after the new version, the md5 that the stat of Drive gives answers for it; other bytes of the same size bring the content of the cloud back with a download",
            needs: NEEDS_UNIX,
            expect: Expect::Pass,
            run: |ctx| with_the_cloud_in_mind(mirror_compares_before_it_downloads(ctx)),
        },
        Scenario {
            id: "S251",
            name: "drive-pull-only-mistyped-cloud-folder-waits",
            proves: "with Google Drive, a pull-only profile whose cloud path leads to no folder at its first contact makes none and waits behind a root-missing question, and the device keeps its file; the folder that somebody makes there is adopted, and the mirror runs after its confirmation",
            needs: NEEDS,
            expect: Expect::Pass,
            run: |ctx| with_the_cloud_in_mind(pull_only_mistyped_cloud_folder_waits(ctx)),
        },
        Scenario {
            id: "S241",
            name: "drive-a-profile-changes-its-provider",
            proves: "a profile that syncs a folder on a disk signs in to Google Drive while it syncs on, and vapor folders list, vapor auth account, and vapor profiles check answer for that sign-in; vapor profiles set then moves it to a new folder in Google Drive, which the daemon makes and fills; it moves back to a disk folder and leaves no sign-in; at a second change to Google Drive, to a folder that holds other files, the daemon asks, and the answer reattach merges the two sides; each folder that the profile left keeps every file, and nothing goes to the trash",
            needs: NEEDS,
            expect: Expect::Pass,
            run: |ctx| with_the_cloud_in_mind(a_profile_changes_its_provider(ctx)),
        },
        Scenario {
            id: "S246",
            name: "drive-move-out-of-a-folder-with-unread-rules",
            proves: "with Google Drive, a file that the cloud moves out of a folder whose ignore file this device cannot read comes down at its new place as a new file with the content of the cloud: the edit that the rules hide stays at the old place on this device and never reaches the cloud, also when the file can be read again",
            needs: NEEDS_UNIX,
            expect: Expect::Pass,
            run: |ctx| with_the_cloud_in_mind(cloud_move_out_of_a_folder_with_unread_rules(ctx)),
        },
        Scenario {
            id: "S261",
            name: "drive-removal-under-an-ignore-rule",
            proves: "with Google Drive, a synced file and a synced folder that leave the cloud while an ignore rule hides them on this device stay here, and go up again when the rule goes",
            needs: NEEDS,
            expect: Expect::Pass,
            run: |ctx| with_the_cloud_in_mind(cloud_removal_under_an_ignore_rule(ctx)),
        },
        Scenario {
            id: "S267",
            name: "drive-a-folder-takes-the-name-of-a-synced-file",
            proves: "with Google Drive, a synced file stays on this device when an older folder gets its name in the cloud, whether an ignore rule hides that folder or not, and it syncs again when the folder goes",
            needs: NEEDS,
            expect: Expect::Pass,
            run: |ctx| with_the_cloud_in_mind(folder_takes_the_name_of_a_synced_file(ctx)),
        },
        Scenario {
            id: "S358",
            name: "drive-names-that-no-device-can-hold",
            proves: "with Google Drive, a folder with a slash, a backslash, two dots, a NUL, a name of 300 letters, and a letter that the disk does not know is one question that shows each old and new name; one answer renames each object by its id, so it is the same object in the cloud, one that is taken gets a number, everything comes down, also a folder with what is in it, and no question is left",
            needs: NEEDS,
            expect: Expect::Pass,
            run: |ctx| with_the_cloud_in_mind(names_that_no_device_can_hold(ctx)),
        },
        Scenario {
            id: "S359",
            name: "drive-answers-about-two-objects-of-one-name",
            proves: "with Google Drive, two files of one name with two texts are a question that lists both; keep-both gives the second one a number by its id and brings it down, keep-1 and keep-2 keep the one that they name on both sides, and the other one is in the trash of Google Drive",
            needs: NEEDS,
            expect: Expect::Pass,
            run: |ctx| with_the_cloud_in_mind(answers_about_two_objects_of_one_name(ctx)),
        },
        Scenario {
            id: "S360",
            name: "drive-two-equal-files-become-one",
            proves: "with Google Drive, a second file with the name and the text of a synced one stands for ten minutes and then goes to the trash of Google Drive with no question; the first one stays, and so does the file here, and `vapor timeline` has one row that says why",
            needs: NEEDS,
            expect: Expect::Pass,
            run: |ctx| with_the_cloud_in_mind(two_equal_files_become_one(ctx)),
        },
        Scenario {
            id: "S361",
            name: "drive-two-names-that-differ-only-in-capitals",
            proves: "with Google Drive, a second file whose name differs from the one of a synced file only in capitals, and one with the other form of an accent, come down as copies and are one question with the answer Rename; it gives each a number on both sides, each object keeps its id, and no question is left (on a disk that takes two such names for one)",
            needs: &[Need::NativeWatcher, Need::Gdrive, Need::CaseInsensitiveFs],
            expect: Expect::Pass,
            run: |ctx| with_the_cloud_in_mind(two_names_that_differ_only_in_capitals(ctx)),
        },
        Scenario {
            id: "S310",
            name: "drive-an-older-file-takes-the-name-of-a-new-one",
            proves: "with Google Drive, a file that this device just sent stays when another file with the same content, one from years ago and one from a minute ago, gets its name in the cloud: neither object goes to the trash as a double of the other, and when the older one goes, the new one is still on both sides",
            needs: NEEDS,
            expect: Expect::Pass,
            run: |ctx| with_the_cloud_in_mind(older_file_takes_the_name_of_a_new_one(ctx)),
        },
        Scenario {
            id: "S375",
            name: "drive-the-old-name-goes-when-a-file-takes-a-new-one",
            proves: "with Google Drive and no scan, another device gives an older file the name of a file with the same content that this device sent a moment ago: the older file is not on this device under its old name any more, and the new file stays",
            needs: NEEDS,
            expect: Expect::KnownGap(
                "when another device gives an older file the name of a file with the same content that this device sent a moment ago, the old name stays on this device until the next whole scan",
            ),
            run: |ctx| with_the_cloud_in_mind(old_name_goes_when_a_file_takes_a_new_one(ctx)),
        },
        Scenario {
            id: "S313",
            name: "drive-a-save-in-a-backup-is-a-second-version",
            proves: "with Google Drive, a save of a large file that is on its way when another device puts the old file aside as a backup and writes a new one is not lost when that device removes the backup: it is one conflict copy of the file that the user saved, on both sides, with an open question, and no file has the name of the backup",
            needs: NEEDS,
            expect: Expect::Pass,
            run: |ctx| with_the_cloud_in_mind(save_in_a_backup_is_a_second_version(ctx)),
        },
        Scenario {
            id: "S281",
            name: "drive-two-folders-that-are-one-name-here",
            proves: "with Google Drive, two cloud folders that this device can hold only as one (Strasse and Straße, Photos and photos, Music and music) are not mixed: the files of one of the two come down, the other one stays in the cloud with its files, also a file with the same name and other content, and a file that another device adds to it moves nowhere; the timeline says so one time for the folder, and the folder comes down when it or the one here gets another name, or when the one here is removed, which takes only its own files out of the cloud; and a folder that gets other capitals while Vapor is off, when another device made a folder of that name, ends as one folder with the files of both",
            needs: NEEDS,
            expect: Expect::Pass,
            run: |ctx| with_the_cloud_in_mind(two_folders_that_are_one_name_here(ctx)),
        },
        Scenario {
            id: "S293",
            name: "drive-a-folder-that-would-move-into-itself",
            proves: "with Google Drive, another device takes a folder out of the folder that it is in, while the user gives that one the name of the first folder: Vapor comes to rest, both sides hold the same files with the two folders at the places of this device, and no content is lost; and the cloud refuses a move of a folder into itself for good",
            needs: NEEDS,
            expect: Expect::Pass,
            run: |ctx| with_the_cloud_in_mind(folder_that_would_move_into_itself(ctx)),
        },
        Scenario {
            id: "S308",
            name: "drive-one-name-for-two",
            proves: "with Google Drive, two folders or two files that get one name in one place take no file from this device, whether one of them gets the name, moves in from another place, or is new: the one that Drive made first has the name, what this device had of the other one stays here from the first moment, also after a whole scan and also when both have a file of one name, the scan asks one question about each pair, and when each has a name of its own again the next scan leaves the same files on both sides and no question",
            needs: NEEDS,
            expect: Expect::Pass,
            run: |ctx| with_the_cloud_in_mind(one_name_for_two(ctx)),
        },
        Scenario {
            id: "S318",
            name: "drive-a-shared-name-ends",
            proves: "with Google Drive and no scan, the end of a name that two files in one folder have: when the first file goes, the second one comes under the name; when an older file that took the name gets another one, each file is here under its own name; and when one of two files gets another name after a scan asked about the pair, both are here and the question about the name is gone",
            needs: NEEDS,
            expect: Expect::Pass,
            run: |ctx| with_the_cloud_in_mind(a_shared_name_ends(ctx)),
        },
        Scenario {
            id: "S316",
            name: "drive-first-folder-goes-in-a-join",
            proves: "with Google Drive, two devices make one new folder at the same moment, and while Vapor joins the two somebody removes the first one: every file of the later folder stays on both sides, in one live folder of that name, with no question, and no file that the join moved is in the trash of this device; also when Vapor stops after some of the moves and starts again after the removal",
            needs: NEEDS,
            expect: Expect::Pass,
            run: |ctx| with_the_cloud_in_mind(the_first_folder_goes_in_a_join(ctx)),
        },
        Scenario {
            id: "S371",
            name: "drive-folder-removed-during-a-download",
            proves: "with Google Drive, somebody puts a folder in the trash while a large file of it comes down: the other file of the folder leaves this device at once, while the large one still comes down, and the folder and the large file leave it after the end of the download, with no scan",
            needs: NEEDS,
            expect: Expect::Pass,
            run: |ctx| with_the_cloud_in_mind(folder_removed_during_a_download(ctx)),
        },
        Scenario {
            id: "S374",
            name: "drive-answer-keeps-the-file-that-took-a-folders-name",
            proves: "with Google Drive, somebody puts a synced folder in the trash and gives a synced file its name, while this device has a new file in the folder: the file stays here under its old name, one type-mismatch question asks about the new one, and keep this device's removes the file at that name and sends the folder; the file is on both sides under its old name after it, also after a scan of everything",
            needs: NEEDS,
            expect: Expect::Pass,
            run: |ctx| with_the_cloud_in_mind(answer_keeps_the_file_that_took_a_folders_name(ctx)),
        },
    ]
}

// ----- helpers -----

/// What a reader of a wait that ran out must know first, when the wait
/// ends with an answer of Google Drive, which this machine does not
/// control.
const A_SLOW_CLOUD: &str = "This wait depends on how fast Google Drive answers and reports a \
     change, on an account that other runs use at the same time. Its budget is three times the \
     slowest of the measured runs (docs/development/e2e-verification.md). Run the scenario \
     again by itself (--only <id> --jobs 1) before this is read as a fault of the build";

/// The waits that need nothing of the cloud: the watcher of this
/// machine puts a change in the queue.
const LOCAL_WAITS: [&str; 2] = ["intent(s) to be captured", "to reach the durable queue"];

/// Adds [`A_SLOW_CLOUD`] to the failure of a scenario whose wait on the
/// cloud ran out. Every other failure stays as it is.
fn with_the_cloud_in_mind(outcome: Result<(), Failure>) -> Result<(), Failure> {
    outcome.map_err(|failure| {
        let ran_out = failure.message.contains("timed out after")
            || failure.message.contains("did not settle within");
        if ran_out
            && !LOCAL_WAITS
                .iter()
                .any(|wait| failure.message.contains(wait))
        {
            Failure::new(format!("{}. {A_SLOW_CLOUD}", failure.message))
        } else {
            failure
        }
    })
}

/// Makes the primary home a Google Drive profile on a folder of its
/// own and writes its configuration. No daemon starts.
fn drive_profile(ctx: &mut Ctx) -> Result<(Home, Arc<CloudSide>), Failure> {
    let primary = ctx.primary.clone();
    let (home, cloud) = ctx.drive_home(&primary)?;
    ctx.configure_scope(&home)?;
    Ok((home, cloud))
}

/// Starts the daemon of `home` and waits until its profile syncs.
fn start(ctx: &mut Ctx, home: &Home) -> Result<usize, Failure> {
    let started = Instant::now();
    let daemon = ctx.start_daemon_in(home, ctx.paths.daemon_kind, false)?;
    ctx.cli_for(home)
        .wait_run_state(constants::run_state::RUNNING, STARTUP)?;
    measured(ctx, "start to running", started);
    Ok(daemon)
}

/// A signed-in profile with a running daemon: what most scenarios
/// begin with.
fn signed_in_device(ctx: &mut Ctx) -> Result<(Home, Arc<CloudSide>, usize), Failure> {
    let (home, cloud) = drive_profile(ctx)?;
    let sign_in = ctx.drive()?.sign_in()?;
    ctx.drive_sign_in(&home, &sign_in.document())?;
    let daemon = start(ctx, &home)?;
    // The daemon says at each start which store keeps its sign-ins:
    // here the program that the harness named, by its file name.
    let store = crate::logs::last_line_containing(
        &home.daemon_log(),
        crate::secret_agent::DAEMON_STORE_LINES[0],
    );
    ensure!(
        store.as_deref().is_some_and(|line| line.contains("[INFO]")
            && line.contains("external command")
            && line.contains("vapor-e2e")
            && !line.contains("secrets ")),
        "the daemon log does not name the secret store in use, or shows more than its name: \
         {store:?}"
    );
    Ok((home, cloud, daemon))
}

fn measured(ctx: &mut Ctx, what: &str, started: Instant) {
    ctx.note(format!(
        "measured: {what} {:.1}s",
        started.elapsed().as_secs_f64()
    ));
}

/// Polls the cloud until `probe` holds. Slower than a local wait: each
/// poll is a request.
fn wait_for_the_cloud(
    timeout: Duration,
    description: &str,
    mut probe: impl FnMut() -> Result<bool, Failure>,
) -> Result<(), Failure> {
    let timeout = timeout.mul_f64(f64::from(wait::deadline_scale_percent()) / 100.0);
    let deadline = Instant::now() + timeout;
    loop {
        if probe()? {
            return Ok(());
        }
        ensure!(
            !wait::stop_requested(),
            "the run was stopped while it waited for: {description}"
        );
        ensure!(
            Instant::now() < deadline,
            "timed out after {}s waiting for: {description}",
            timeout.as_secs()
        );
        std::thread::sleep(CLOUD_POLL);
    }
}

/// Waits until the daemon has taken up a local change and emptied its
/// queue, then until the cloud holds `expected` at `path` (`None`: no
/// file there). The first wait costs no request.
fn local_change_reaches_the_cloud(
    ctx: &mut Ctx,
    cloud: &CloudSide,
    mark: &crate::scenario::Mark,
    path: &str,
    expected: Option<&[u8]>,
    what: &str,
) -> Result<(), Failure> {
    let started = Instant::now();
    ctx.converge_from(mark, 1, TO_THE_CLOUD)?;
    wait_for_the_cloud(
        TO_THE_CLOUD,
        &format!("the cloud to hold {what} at {path}"),
        || Ok(cloud.read(path)?.as_deref() == expected),
    )?;
    measured(ctx, what, started);
    Ok(())
}

fn file_holds(path: &Path, expected: &[u8]) -> bool {
    fs::read(path).is_ok_and(|bytes| bytes == expected)
}

fn trash_entries(ctx: &Ctx, home: &Home) -> Result<usize, Failure> {
    let trash = ctx.cli_for(home).json(&["trash", "list", "--json"])?;
    trash["entries"]
        .as_array()
        .map(Vec::len)
        .ok_or_else(|| Failure::new(format!("vapor trash list --json has no entries: {trash}")))
}

#[cfg(unix)]
fn inode_of(path: &Path) -> Result<u64, Failure> {
    use std::os::unix::fs::MetadataExt;
    Ok(fs::metadata(path)
        .map_err(|error| Failure::new(format!("cannot stat {}: {error}", path.display())))?
        .ino())
}

#[cfg(not(unix))]
fn inode_of(_path: &Path) -> Result<u64, Failure> {
    Err(Failure::new("inode comparison needs unix"))
}

/// Text that no other scenario writes, a few kilobytes: one request up
/// and one down.
fn document(label: &str) -> Vec<u8> {
    let line = format!("{label}: a line of a document that Vapor syncs\n");
    line.repeat(60).into_bytes()
}

// ----- scenarios -----

fn changes_here_reach_the_cloud(ctx: &mut Ctx) -> Result<(), Failure> {
    let (home, cloud, _) = signed_in_device(ctx)?;
    let local = home.local.join("notes/first.txt");

    let mark = ctx.mark();
    write_file(&local, document("first"))?;
    // A second file that stays to the end, for the oracle of the
    // epilogue to compare.
    write_file(&home.local.join("notes/stays.txt"), document("stays"))?;
    local_change_reaches_the_cloud(
        ctx,
        &cloud,
        &mark,
        "notes/first.txt",
        Some(&document("first")),
        "a new file",
    )?;
    // The scan of the start can still have work for the file, and an edit
    // during it is no work of its own.
    ctx.settle(TO_THE_CLOUD)?;

    let mark = ctx.mark();
    write_file(&local, document("second, after an edit"))?;
    local_change_reaches_the_cloud(
        ctx,
        &cloud,
        &mark,
        "notes/first.txt",
        Some(&document("second, after an edit")),
        "an edit",
    )?;
    ctx.settle(TO_THE_CLOUD)?;

    let mark = ctx.mark();
    fs::remove_file(&local)?;
    local_change_reaches_the_cloud(ctx, &cloud, &mark, "notes/first.txt", None, "a deletion")?;
    ctx.settle(TO_THE_CLOUD)?;
    ensure!(
        cloud.read("notes/stays.txt")?.as_deref() == Some(&document("stays")[..]),
        "the file that nothing touched is not in the cloud as it was written"
    );
    Ok(())
}

fn changes_in_the_cloud_reach_this_device(ctx: &mut Ctx) -> Result<(), Failure> {
    let (home, cloud, _) = signed_in_device(ctx)?;
    // The scan of the start is over: what follows comes from the feed.
    ctx.settle(FROM_THE_CLOUD)?;
    let local = home.local.join("inbox/note.txt");

    let started = Instant::now();
    cloud.write("inbox/note.txt", &document("from the other device"))?;
    ctx.wait_until(FROM_THE_CLOUD, "the new cloud file on this device", || {
        file_holds(&local, &document("from the other device"))
    })?;
    measured(ctx, "a new cloud file", started);
    // A second file that stays to the end, for the oracle of the
    // epilogue to compare.
    cloud.write("inbox/stays.txt", &document("stays"))?;
    ctx.wait_until(
        FROM_THE_CLOUD,
        "the second cloud file on this device",
        || file_holds(&home.local.join("inbox/stays.txt"), &document("stays")),
    )?;

    let started = Instant::now();
    cloud.write("inbox/note.txt", &document("edited on the other device"))?;
    ctx.wait_until(FROM_THE_CLOUD, "the cloud edit on this device", || {
        file_holds(&local, &document("edited on the other device"))
    })?;
    measured(ctx, "a cloud edit", started);
    ctx.settle(FROM_THE_CLOUD)?;
    ensure!(
        !conflict_copy_exists(&home.local.join("inbox"), "note"),
        "an edit made in the cloud alone became a conflict copy"
    );

    let started = Instant::now();
    cloud.remove("inbox/note.txt")?;
    ctx.wait_absent(&local, FROM_THE_CLOUD)?;
    measured(ctx, "a cloud deletion", started);
    ctx.settle(FROM_THE_CLOUD)?;
    ensure!(
        trash_entries(ctx, &home)? == 1,
        "the file that the cloud deleted is not in the trash of this device"
    );
    Ok(())
}

fn file_renamed_in_the_cloud(ctx: &mut Ctx) -> Result<(), Failure> {
    let (home, cloud, _) = signed_in_device(ctx)?;
    let before = home.local.join("report.txt");
    let after = home.local.join("report-final.txt");
    let mark = ctx.mark();
    write_file(&before, document("report"))?;
    local_change_reaches_the_cloud(
        ctx,
        &cloud,
        &mark,
        "report.txt",
        Some(&document("report")),
        "a new file",
    )?;
    ctx.settle(TO_THE_CLOUD)?;
    let inode = inode_of(&before)?;
    let id = cloud.id_of("report.txt")?;

    let started = Instant::now();
    cloud.rename("report.txt", "report-final.txt")?;
    ctx.wait_until(
        FROM_THE_CLOUD,
        "the file under its new name on this device, and its old name gone",
        || after.exists() && !before.exists(),
    )?;
    measured(ctx, "a cloud rename of a file", started);
    ctx.settle(FROM_THE_CLOUD)?;

    ensure!(
        inode_of(&after)? == inode,
        "the file under the new name is another file: it was sent again, not renamed"
    );
    ensure!(
        file_holds(&after, &document("report")),
        "the renamed file lost its content"
    );
    ensure!(
        trash_entries(ctx, &home)? == 0,
        "a rename left something in the trash of this device"
    );
    ensure!(
        id.is_some() && cloud.id_of("report-final.txt")? == id,
        "the cloud file is another object after the rename"
    );
    ensure_one_rename_on_this_device(&home)
}

fn cloud_move_out_of_a_folder_with_unread_rules(ctx: &mut Ctx) -> Result<(), Failure> {
    let (home, cloud, _) = signed_in_device(ctx)?;
    let (rules, config) = (
        home.local.join("project/.gitignore"),
        home.local.join("project/config.txt"),
    );
    let (synced, hidden) = (document("synced"), document("not for the cloud"));
    let mark = ctx.mark();
    write_file(&config, &synced)?;
    local_change_reaches_the_cloud(
        ctx,
        &cloud,
        &mark,
        "project/config.txt",
        Some(&synced),
        "a new file",
    )?;
    // The user hides the file, then writes into it what stays here.
    write_file(&rules, "config.txt\n")?;
    wait_for_the_cloud(TO_THE_CLOUD, "the ignore file in the cloud", || {
        Ok(cloud.read("project/.gitignore")?.is_some())
    })?;
    ctx.settle(TO_THE_CLOUD)?;
    write_file(&config, &hidden)?;
    ctx.settle(TO_THE_CLOUD)?;
    ctx.oracle_ignore("project/config.txt");
    if !make_unreadable(ctx, &rules)? {
        return Ok(());
    }
    ctx.allow_warning(RULES_NOT_KNOWN);
    wait_for_the_held_folder(ctx, &home.local.join("project"), &rules)?;

    cloud.rename("project/config.txt", "config.txt")?;
    let moved = home.local.join("config.txt");
    ctx.wait_until(
        FROM_THE_CLOUD,
        "the file at its new place on this device",
        || moved.exists(),
    )?;
    // The walk of the folder stays in the queue, so the queue does not
    // drain. An edit that came along would upload in this time.
    wait::hold_for(
        Duration::from_secs(15),
        "the new place holds what the cloud has, and the old place the hidden edit",
        || file_holds(&moved, &synced) && file_holds(&config, &hidden),
    )?;
    let nothing_leaked = |when: &str| {
        ensure!(
            file_holds(&moved, &synced) && file_holds(&config, &hidden),
            "{when}: the moved file must hold what the cloud has, and the old place the hidden edit"
        );
        ensure!(
            cloud.read("config.txt")?.as_deref() == Some(synced.as_slice())
                && cloud.read("project/config.txt")?.is_none(),
            "{when}: the hidden edit must not reach the cloud"
        );
        Ok(())
    };
    nothing_leaked("while the rules cannot be read")?;

    crate::scenarios::sync::set_mode(&rules, 0o644)?;
    let budget = crate::scenarios::modes::RULES_READ_TIMEOUT;
    ctx.wait_until(budget, "nothing that cannot sync", || {
        ctx.cli()
            .json(&["status", "--json"])
            .is_ok_and(|status| status["blocked"] == 0)
    })?;
    ctx.settle(FROM_THE_CLOUD)?;
    nothing_leaked("when the rules can be read again")
}

fn cloud_removal_under_an_ignore_rule(ctx: &mut Ctx) -> Result<(), Failure> {
    let (home, cloud, _) = signed_in_device(ctx)?;
    let names = ["a.secret", "media/b.txt"];
    for name in names {
        let mark = ctx.mark();
        let content = document(name);
        write_file(&home.local.join(name), &content)?;
        local_change_reaches_the_cloud(ctx, &cloud, &mark, name, Some(&content), "a new file")?;
    }
    let rules = home.local.join(".vaporignore");
    write_file(&rules, "*.secret\nmedia/\n")?;
    wait_for_the_cloud(TO_THE_CLOUD, "the ignore file in the cloud", || {
        Ok(cloud.read(".vaporignore")?.is_some())
    })?;
    ctx.settle(TO_THE_CLOUD)?;
    cloud.remove("a.secret")?;
    cloud.remove("media")?;
    ctx.cli().reconcile()?;
    ctx.settle(FROM_THE_CLOUD)?;
    // The feed reports the removals in this time.
    wait::hold_for(
        Duration::from_secs(20),
        "the hidden files stay on this device",
        || names.iter().all(|name| home.local.join(name).exists()),
    )?;

    fs::remove_file(&rules)?;
    for name in names {
        let local = home.local.join(name);
        wait_for_the_cloud(
            TO_THE_CLOUD,
            "a file that a rule hid in the cloud again",
            || {
                ensure!(
                    local.exists(),
                    "{name}: the end of the rule removed the file from this device"
                );
                Ok(cloud.read(name)?.as_deref() == Some(document(name).as_slice()))
            },
        )?;
        ensure!(
            file_holds(&local, &document(name)),
            "{name}: other content than before the rule"
        );
    }
    ctx.settle(TO_THE_CLOUD)
}

fn folder_takes_the_name_of_a_synced_file(ctx: &mut Ctx) -> Result<(), Failure> {
    use crate::scenarios::modes::open_decisions;

    // Of two objects of one name, the name stands for the older one.
    const BEFORE_THE_FILES: &str = "2020-01-02T03:04:05.000Z";
    let (home, cloud, _) = signed_in_device(ctx)?;
    // The rules that Vapor starts with hide a folder `build`.
    let names = ["build", "notes"];
    for name in names {
        let mark = ctx.mark();
        let content = document(name);
        write_file(&home.local.join(name), &content)?;
        local_change_reaches_the_cloud(ctx, &cloud, &mark, name, Some(&content), "a new file")?;
    }
    ctx.settle(TO_THE_CLOUD)?;

    ctx.allow_warning("Two files in the cloud folder share one name");
    ctx.allow_warning("has names that more than one object has");
    ctx.allow_warning("type mismatch");
    let drive = ctx.drive()?;
    let cloud_root = home.cloud.to_string_lossy().into_owned();
    let root_id = drive
        .folder_id(&cloud_root)?
        .ok_or_else(|| Failure::new("the cloud folder of the scenario has no id"))?;
    let mut folders = Vec::new();
    for name in names {
        folders.push(drive.make_folder_of_another_device(&root_id, name, BEFORE_THE_FILES)?);
    }
    let cli = ctx.cli_for(&home);
    cli.reconcile()?;
    wait_for_the_cloud(
        FROM_THE_CLOUD,
        "a question with each name that two objects have",
        || Ok(asked_twins(&open_decisions(&cli)?).len() == names.len()),
    )?;
    ctx.settle(FROM_THE_CLOUD)?;
    wait::hold_for(
        Duration::from_secs(20),
        "the files stay on this device",
        || names.iter().all(|name| home.local.join(name).is_file()),
    )?;
    ensure!(
        trash_entries(ctx, &home)? == 0,
        "a file that is still in the cloud went to the trash of this device"
    );
    // The folder `build` is hidden: the user hears that, and an edit of
    // the file ends with the question.
    write_file(
        &home.local.join("build"),
        document("build, while the folder is there"),
    )?;
    ctx.settle(TO_THE_CLOUD)?;
    ensure!(
        open_decisions(&cli)?.iter().any(|decision| {
            decision["question"].as_str().is_some_and(|question| {
                question.contains("\"build\" (an ignore rule hides one of them)")
            })
        }),
        "the question does not name the hidden folder"
    );

    // A side of its own: the first one knows each name as the file.
    let other = drive.cloud_side(&cloud_root, &ctx.sandbox.root.join("folders-side"))?;
    for (name, id) in names.iter().zip(&folders) {
        other.remove(name)?;
        ensure!(
            drive.object_state(id)?.is_none_or(|state| state.trashed),
            "{name}: the removal took another object than the folder"
        );
    }
    cli.reconcile()?;
    wait_for_the_cloud(FROM_THE_CLOUD, "no question when the folders left", || {
        Ok(open_decisions(&cli)?.is_empty())
    })?;
    // The scan that closed the questions also sends `build` at last. An edit
    // before that upload goes out is a part of it, and no work of its own.
    ctx.settle(FROM_THE_CLOUD)?;
    for name in names {
        let mark = ctx.mark();
        let content = document(&format!("{name}, edited"));
        write_file(&home.local.join(name), &content)?;
        local_change_reaches_the_cloud(ctx, &cloud, &mark, name, Some(&content), "an edit")?;
    }
    ctx.settle(TO_THE_CLOUD)
}

/// One name of the open questions about names that more than one object has.
struct AskedTwins {
    path: PathBuf,
    name: String,
    /// "two files", "two folders", or "a folder and a file".
    what: String,
    ids: Vec<String>,
}

fn asked_twins(open: &[serde_json::Value]) -> Vec<AskedTwins> {
    let text = |value: &serde_json::Value| value.as_str().unwrap_or_default().to_string();
    let mut asked = Vec::new();
    for question in open {
        if question["kind"] != constants::decision::KIND_FOLDER_TWINS {
            continue;
        }
        for twins in question["evidence"]["twins"]
            .as_array()
            .into_iter()
            .flatten()
        {
            let objects = twins["objects"].as_array().cloned().unwrap_or_default();
            let folders = objects.iter().filter(|one| one["folder"] == true).count();
            let what = match folders {
                0 => "two files",
                1 => "a folder and a file",
                _ => "two folders",
            };
            let name = text(&twins["name"]);
            asked.push(AskedTwins {
                path: Path::new(&text(&question["path"])).join(&name),
                name,
                what: what.to_string(),
                ids: objects.iter().map(|one| text(&one["id"])).collect(),
            });
        }
    }
    asked
}

/// The three answers about two objects of one name, each in a folder of its own.
fn answers_about_two_objects_of_one_name(ctx: &mut Ctx) -> Result<(), Failure> {
    use crate::scenarios::cli::answer_with_its_mark;
    use crate::scenarios::modes::open_decisions;

    let (home, cloud, _) = signed_in_device(ctx)?;
    ctx.allow_warning("share one name");
    ctx.allow_warning("has names that more than one object has");
    let drive = ctx.drive()?;
    let (one, two) = (document("the first text"), document("the second text"));
    let answers = [
        ("Both", "keep-both"),
        ("First", "keep-1"),
        ("Second", "keep-2"),
    ];
    let mut ids = Vec::new();
    for (folder, _) in answers {
        let path = format!("{}/{folder}", home.cloud.to_string_lossy());
        drive.make_folder(&path)?;
        let folder_id = drive
            .folder_id(&path)?
            .ok_or_else(|| Failure::new("a new folder has no id"))?;
        let first = drive.make_file(&folder_id, "notes.txt", &one)?;
        let second = drive.make_file(&folder_id, "notes.txt", &two)?;
        ids.push([first, second]);
    }
    let cli = ctx.cli_for(&home);
    cli.reconcile()?;
    let mut open = Vec::new();
    wait_for_the_cloud(FROM_THE_CLOUD, "a question for each folder", || {
        open = open_decisions(&cli)?;
        let asked = asked_twins(&open);
        Ok(asked.len() == ids.len()
            && ids
                .iter()
                .all(|ids| asked.iter().any(|one| one.ids == ids[..])))
    })?;
    for (folder, choice) in answers {
        let path = home.local.join(folder);
        let question = open
            .iter()
            .find(|one| one["path"].as_str().map(Path::new) == Some(&path))
            .ok_or_else(|| Failure::new(format!("no question is about {folder}")))?;
        answer_with_its_mark(&cli, question, choice)?;
    }
    let holds = |path: &str, text: &[u8]| file_holds(&home.local.join(path), text);
    wait_for_the_cloud(FROM_THE_CLOUD, "what each answer says", || {
        Ok(holds("Both/notes.txt", &one)
            && holds("Both/notes (2).txt", &two)
            && holds("First/notes.txt", &one)
            && holds("Second/notes.txt", &two)
            && open_decisions(&cli)?.is_empty())
    })?;
    ctx.settle(FROM_THE_CLOUD)?;
    let is_trashed = |id: &str| -> Result<bool, Failure> {
        Ok(drive.object_state(id)?.is_none_or(|state| state.trashed))
    };
    let expected = [[false, false], [false, true], [true, false]];
    for ((folder, choice), (ids, expected)) in answers.iter().zip(ids.iter().zip(expected)) {
        let now = [is_trashed(&ids[0])?, is_trashed(&ids[1])?];
        ensure!(
            now == expected,
            "{choice} in {folder}: in the trash: {now:?}"
        );
    }
    ensure!(
        cloud.id_of("Both/notes (2).txt")?.as_ref() == Some(&ids[0][1]),
        "the second file got a new object in place of a new name"
    );
    Ok(())
}

/// Google Drive gives what the wait of ten minutes and the removal need.
fn two_equal_files_become_one(ctx: &mut Ctx) -> Result<(), Failure> {
    use crate::scenarios::modes::open_decisions;

    /// The wait of a pair, two polls at the slowest, and the look after the removal.
    const GONE: Duration = Duration::from_secs(16 * 60);

    let (home, cloud, _) = signed_in_device(ctx)?;
    let drive = ctx.drive()?;
    let text = document("the same text");
    let mark = ctx.mark();
    write_file(&home.local.join("notes.txt"), &text)?;
    local_change_reaches_the_cloud(ctx, &cloud, &mark, "notes.txt", Some(&text), "a file")?;
    let first = cloud
        .id_of("notes.txt")?
        .ok_or_else(|| Failure::new("the file has no id in the cloud"))?;
    let top = drive
        .folder_id(&home.cloud.to_string_lossy())?
        .ok_or_else(|| Failure::new("the cloud folder has no id"))?;
    let later = drive.make_file(&top, "notes.txt", &text)?;
    ensure!(
        later != first,
        "Google Drive made a version and no second file"
    );
    let cli = ctx.cli_for(&home);
    cli.reconcile()?;
    let started = Instant::now();
    let is_trashed = |id: &str| -> Result<bool, Failure> {
        Ok(drive.object_state(id)?.is_none_or(|state| state.trashed))
    };
    wait::hold_for(Duration::from_secs(60), "both files stand", || {
        !is_trashed(&later).unwrap_or(false) && !is_trashed(&first).unwrap_or(false)
    })?;
    wait_for_the_cloud(GONE, "the later file in the trash", || is_trashed(&later))?;
    measured(ctx, "the later of two equal files is gone", started);
    ctx.settle(FROM_THE_CLOUD)?;
    ensure!(!is_trashed(&first)?, "the first file went too");
    ensure!(
        cloud.id_of("notes.txt")?.as_ref() == Some(&first)
            && file_holds(&home.local.join("notes.txt"), &text),
        "the file is not the same on both sides"
    );
    let open = open_decisions(&cli)?;
    ensure!(
        open.is_empty(),
        "somebody is asked about equal files: {open:?}"
    );
    let mut rows = timeline_of(&cli, constants::timeline::KIND_FILE)?;
    rows.retain(|row| row["twin"] == constants::timeline::TWIN_EQUAL);
    ensure!(
        rows.len() == 1 && rows[0]["path"] == "notes.txt",
        "the timeline does not say one time that an equal file went: {rows:?}"
    );
    Ok(())
}

fn names_that_no_device_can_hold(ctx: &mut Ctx) -> Result<(), Failure> {
    use crate::scenarios::cli::answer_with_its_mark;
    use crate::scenarios::modes::{listed_names, open_decisions};

    let (home, cloud, _) = signed_in_device(ctx)?;
    ctx.allow_warning("has names that one side cannot hold");
    ctx.allow_warning("has a name that cannot be a sync path");
    let drive = ctx.drive()?;
    let folder = format!("{}/Plans", home.cloud.to_string_lossy());
    drive.make_folder(&folder)?;
    let folder_id = drive
        .folder_id(&folder)?
        .ok_or_else(|| Failure::new("the folder of the names has no id"))?;
    // APFS knows no such letter, and the other disks of a test do not look.
    let probe = ctx.sandbox.root.join("letter\u{378}");
    let knows_the_letter = fs::write(&probe, b"").is_ok();
    let _ = fs::remove_file(&probe);
    let long = "y".repeat(296) + ".txt";
    let short = "y".repeat(196) + ".txt";
    let names = [
        ("plan 3-4.pdf", "plan 3-4.pdf"),
        ("plan 3/4.pdf", "plan 3-4 (2).pdf"),
        ("back\\slash.txt", "back-slash.txt"),
        ("..", "--"),
        ("nul\u{0}here.txt", "nul-here.txt"),
        (&long, &short),
        (
            "new\u{378}letter.txt",
            match knows_the_letter {
                true => "new\u{378}letter.txt",
                false => "new-letter.txt",
            },
        ),
    ];
    let mut ids = Vec::new();
    for (name, _) in names {
        ids.push(drive.make_file(&folder_id, name, &document(name))?);
    }
    let odd = drive.make_folder_of_another_device(&folder_id, "2024/2025", LONG_AGO)?;
    drive.make_file(&odd, "inside.txt", &document("inside"))?;
    ids.push(odd);
    let names: Vec<_> = names
        .into_iter()
        .chain([("2024/2025", "2024-2025")])
        .collect();
    let cli = ctx.cli_for(&home);
    let mut asked = Vec::new();
    let mut expected: Vec<(String, String)> = (names.iter())
        .filter(|(name, new)| name != new)
        .map(|(name, new)| (name.to_string(), new.to_string()))
        .collect();
    expected.sort();
    cli.reconcile()?;
    wait_for_the_cloud(FROM_THE_CLOUD, "one question with all names", || {
        asked = open_decisions(&cli)?;
        Ok(asked.len() == 1 && listed_names(&asked[0]) == expected)
    })
    .map_err(|failure| Failure::new(format!("{}: {asked:?}", failure.message)))?;

    answer_with_its_mark(&cli, &asked[0], constants::decision::OPTION_RENAME)?;
    wait_for_the_cloud(FROM_THE_CLOUD, "each file on this device", || {
        Ok(names.iter().all(|(name, new)| {
            let here = home.local.join("Plans").join(new);
            match *name {
                "2024/2025" => file_holds(&here.join("inside.txt"), &document("inside")),
                name => file_holds(&here, &document(name)),
            }
        }))
    })?;
    ctx.settle(FROM_THE_CLOUD)?;
    for ((name, new), id) in names.iter().zip(&ids) {
        let now = cloud.id_of(&format!("Plans/{new}"))?;
        ensure!(
            now.as_ref() == Some(id),
            "{name:?} is another object in the cloud"
        );
    }
    let open = open_decisions(&cli)?;
    ensure!(open.is_empty(), "a question is left: {open:?}");
    Ok(())
}

fn two_names_that_differ_only_in_capitals(ctx: &mut Ctx) -> Result<(), Failure> {
    use crate::scenarios::cli::answer_with_its_mark;
    use crate::scenarios::modes::{listed_names, open_decisions};

    let (home, cloud, _) = signed_in_device(ctx)?;
    ctx.allow_warning("has names that one side cannot hold");
    ctx.allow_warning("collides with a differently-cased local file");
    ctx.allow_warning("differ only by case");
    // What this device has, the second name, and what that one becomes.
    let names = [
        ("Code/start.S", "start.s", "start (2).s"),
        (
            "Code/caf\u{e9}.txt",
            "cafe\u{301}.txt",
            "cafe\u{301} (2).txt",
        ),
    ];
    let mut ids = Vec::new();
    for (path, second, _) in names {
        let mark = ctx.mark();
        write_file(&home.local.join(path), document(path))?;
        let content = document(path);
        local_change_reaches_the_cloud(ctx, &cloud, &mark, path, Some(&content), "a file")?;
        let folder = format!("{}/Code", home.cloud.to_string_lossy());
        let folder = (ctx.drive()?.folder_id(&folder)?)
            .ok_or_else(|| Failure::new("the folder has no id"))?;
        let first = cloud.id_of(path)?;
        let second = ctx.drive()?.make_file(&folder, second, &document(second))?;
        ids.push((first, second));
    }
    let cli = ctx.cli_for(&home);
    let mut expected: Vec<(String, String)> = (names.iter())
        .map(|(_, second, new)| (second.to_string(), new.to_string()))
        .collect();
    expected.sort();
    let mut asked = Vec::new();
    wait_for_the_cloud(FROM_THE_CLOUD, "one question with both names", || {
        asked = open_decisions(&cli)?;
        Ok(asked.len() == 1 && listed_names(&asked[0]) == expected)
    })
    .map_err(|failure| Failure::new(format!("{}: {asked:?}", failure.message)))?;
    ensure!(
        asked[0]["options"][0]["label"] == "Rename",
        "the answer has another name: {}",
        asked[0]["options"]
    );

    answer_with_its_mark(&cli, &asked[0], constants::decision::OPTION_RENAME)?;
    wait_for_the_cloud(FROM_THE_CLOUD, "both names on this device", || {
        Ok(names.iter().all(|(path, second, new)| {
            file_holds(&home.local.join(path), &document(path))
                && file_holds(&home.local.join("Code").join(new), &document(second))
        }))
    })?;
    ctx.settle(FROM_THE_CLOUD)?;
    for ((path, _, new), (first, second)) in names.iter().zip(&ids) {
        let now = cloud.id_of(&format!("Code/{new}"))?;
        ensure!(
            cloud.id_of(path)? == *first && now.as_ref() == Some(second),
            "{new:?} is another object in the cloud"
        );
    }
    let open = open_decisions(&cli)?;
    ensure!(open.is_empty(), "a question is left: {open:?}");
    Ok(())
}

fn older_file_takes_the_name_of_a_new_one(ctx: &mut Ctx) -> Result<(), Failure> {
    let (home, cloud, _) = signed_in_device(ctx)?;
    let content = document("one text in each of these files");
    let first = a_first_file(ctx, &home, &cloud, &content)?;
    ctx.allow_warning("Two files in the cloud folder share one name");
    ctx.allow_warning("has names that more than one object has");
    // The time and the first name of the one tell that nobody made it for
    // that name. The young one has only its first name.
    for (age, created_time) in [("old", Some(LONG_AGO)), ("young", None)] {
        let named = format!("{age}.txt");
        let older = an_older_file(ctx, &home, &first, (&named, &content), created_time)?;
        let (name, new) = a_new_file_that_waits_for_its_look(ctx, &home, age, &content)?;
        both_stay_when_the_older_one_gets_the_name(
            ctx,
            &home,
            &cloud,
            (&name, &content),
            [&older, &new],
        )?;
    }
    Ok(())
}

fn old_name_goes_when_a_file_takes_a_new_one(ctx: &mut Ctx) -> Result<(), Failure> {
    let (home, cloud, _) = signed_in_device(ctx)?;
    let content = document("one text in each of these files");
    let first = a_first_file(ctx, &home, &cloud, &content)?;
    ctx.allow_warning("Two files in the cloud folder share one name");
    ctx.allow_warning("has names that more than one object has");
    let older = an_older_file(ctx, &home, &first, ("old.txt", &content), Some(LONG_AGO))?;
    let (name, _) = a_new_file_that_waits_for_its_look(ctx, &home, "old", &content)?;
    the_older_one_gets_the_name(ctx, &home, &older, &name)?;
    let old_name = home.local.join("old.txt");
    wait_for_the_cloud(
        FROM_THE_CLOUD,
        "the older file gone from its old name on this device",
        || Ok(!old_name.exists()),
    )?;
    // The read of the feed comes before the next look then, and it still finds the old name.
    let log = fs::read_to_string(home.daemon_log()).unwrap_or_default();
    ensure!(
        !log.contains("Could not check a name that this device made in Google Drive"),
        "the first look at {name} failed, so the run did not have the order of this scenario"
    );
    ensure!(
        file_holds(&home.local.join(&name), &content),
        "{name} is not on this device any more"
    );
    ctx.settle(FROM_THE_CLOUD)
}

/// `first.txt` on both sides, and its id.
fn a_first_file(
    ctx: &mut Ctx,
    home: &Home,
    cloud: &CloudSide,
    content: &[u8],
) -> Result<String, Failure> {
    let mark = ctx.mark();
    write_file(&home.local.join("first.txt"), content)?;
    local_change_reaches_the_cloud(ctx, cloud, &mark, "first.txt", Some(content), "a file")?;
    cloud
        .id_of("first.txt")?
        .ok_or_else(|| Failure::new("first.txt has no id in the cloud"))
}

/// Another device puts a copy of the file `first` into the cloud, and it comes
/// down here. Its id.
fn an_older_file(
    ctx: &Ctx,
    home: &Home,
    first: &str,
    (named, content): (&str, &[u8]),
    created_time: Option<&str>,
) -> Result<String, Failure> {
    let older = ctx.drive()?.copy(first, named, created_time)?;
    let here = home.local.join(named);
    wait_for_the_cloud(FROM_THE_CLOUD, "the older file on this device", || {
        Ok(file_holds(&here, content))
    })?;
    ctx.settle(FROM_THE_CLOUD)?;
    Ok(older)
}

/// Vapor looks for a file that two devices made when it reads the changes
/// feed after the upload. A paused daemon reads no feed, so the other device
/// can give the name before that look. A look that was faster proves
/// nothing, and the next file gets a try. The daemon is paused after it. The
/// name of the file, and its id.
fn a_new_file_that_waits_for_its_look(
    ctx: &Ctx,
    home: &Home,
    beside: &str,
    content: &[u8],
) -> Result<(String, String), Failure> {
    let db = ctx.db_for(home);
    for nth in 1..=4 {
        let name = format!("new-beside-{beside}-{nth}.txt");
        write_file(&home.local.join(&name), content)?;
        let id = wait::wait_for(
            TO_THE_CLOUD,
            "the end of the upload of the new file",
            || {
                db.scalar_text(&format!(
                    "SELECT remote_id FROM sync_index WHERE path_text LIKE '%/{name}';"
                ))
            },
        )?;
        ctx.cli().pause()?;
        let the_look_is_owed = || looks_owed_for(ctx, home, &name).is_some_and(|owed| owed > 0);
        // A read of the feed that was on its way ends in this time.
        let ten_seconds = Duration::from_secs(10);
        if wait::hold_for(ten_seconds, "the look is still owed", the_look_is_owed).is_ok() {
            return Ok((name, id));
        }
        ctx.cli().resume()?;
    }
    Err(Failure::new(
        "Vapor looked at each new file before the pause",
    ))
}

/// How many looks at the file `name` are still to come, as the state
/// database has it.
fn looks_owed_for(ctx: &Ctx, home: &Home, name: &str) -> Option<i64> {
    ctx.db_for(home).scalar_i64(&format!(
        "SELECT COUNT(*) FROM state_entries WHERE key LIKE '{}%' AND value LIKE '%\"{name}\"%';",
        constants::provider::FOLLOW_UP_STATE_KEY_PREFIX
    ))
}

/// The other device gives the file `older` the name of the new file, and Vapor
/// goes on when a listing of Google Drive shows both. The look at that file is
/// over then, and the index has the older one under the name, because Google
/// Drive made that one first.
fn the_older_one_gets_the_name(
    ctx: &Ctx,
    home: &Home,
    older: &str,
    name: &str,
) -> Result<(), Failure> {
    let drive = ctx.drive()?;
    drive.give_name(older, name)?;
    let folder = (drive.folder_id(&home.cloud.to_string_lossy())?)
        .ok_or_else(|| Failure::new("the cloud folder of the scenario has no id"))?;
    wait_for_the_cloud(
        TO_THE_CLOUD,
        "a listing with both files under one name",
        || {
            let shown = drive.children(&folder)?;
            Ok(shown.iter().filter(|child| child.name == name).count() == 2)
        },
    )?;
    ctx.cli().resume()?;
    wait_for_the_cloud(
        FROM_THE_CLOUD,
        "the look of Vapor at two files with one name",
        || {
            // A look that failed comes again.
            let is_over = looks_owed_for(ctx, home, name) == Some(0);
            let under_the_name = ctx.db_for(home).scalar_text(&format!(
                "SELECT remote_id FROM sync_index WHERE path_text LIKE '%/{name}';"
            ));
            Ok(is_over && under_the_name.as_deref() == Some(older))
        },
    )
}

fn both_stay_when_the_older_one_gets_the_name(
    ctx: &Ctx,
    home: &Home,
    cloud: &CloudSide,
    (name, content): (&str, &[u8]),
    [older, new]: [&str; 2],
) -> Result<(), Failure> {
    let drive = ctx.drive()?;
    the_older_one_gets_the_name(ctx, home, older, name)?;
    let is_there = |id: &str| -> Result<bool, Failure> {
        Ok(drive.object_state(id)?.is_some_and(|state| !state.trashed))
    };
    ctx.settle(FROM_THE_CLOUD)?;
    ensure!(
        is_there(new)? && is_there(older)?,
        "{name}: one of two files with one name went to the trash as a double of the other"
    );

    drive.trash(older)?;
    ctx.cli_for(home).reconcile()?;
    ctx.settle(FROM_THE_CLOUD)?;
    wait::hold_for(
        Duration::from_secs(20),
        "the new file stays on this device when the older one goes",
        || file_holds(&home.local.join(name), content),
    )?;
    ensure!(
        is_there(new)? && cloud.read(name)?.as_deref() == Some(content),
        "{name} is not in the cloud any more"
    );
    ctx.settle(TO_THE_CLOUD)
}

fn folder_removed_during_a_download(ctx: &mut Ctx) -> Result<(), Failure> {
    const SLOW: &str = r#"{"bandwidthPercent": 1}"#;
    const FAST: &str = r#"{"bandwidthPercent": 100}"#;
    let (home, cloud, _) = signed_in_device(ctx)?;
    let cli = ctx.cli_for(&home);
    let [photo, film, stays] =
        ["trip/photo.jpg", "trip/film.mov", "stays.txt"].map(|name| home.local.join(name));
    cloud.write("trip/photo.jpg", &document("a photo"))?;
    cloud.write("stays.txt", &document("stays"))?;
    ctx.wait_until(FROM_THE_CLOUD, "both files on this device", || {
        file_holds(&photo, &document("a photo")) && file_holds(&stays, &document("stays"))
    })?;
    ctx.settle(FROM_THE_CLOUD)?;
    let folder = cloud
        .id_of("trip")?
        .ok_or_else(|| Failure::new("the folder has no id in the cloud"))?;

    cli.config_set("resourceLimits", SLOW)?;
    let large: Vec<u8> = (0..LARGE_FILE_BYTES)
        .map(|index| (index as u8).wrapping_mul(31).wrapping_add(5))
        .collect();
    cloud.write("trip/film.mov", &large)?;
    let comes_down =
        || stage_of(&cli, "film.mov").as_deref() == Some(constants::intent::STAGE_DOWNLOADING);
    ctx.wait_until(
        FROM_THE_CLOUD,
        "the large file to be on its way",
        comes_down,
    )?;

    let started = Instant::now();
    ctx.drive()?.trash(&folder)?;
    ctx.wait_absent(&photo, FROM_THE_CLOUD)?;
    measured(ctx, "a removed folder, to its other file here", started);
    ensure!(
        comes_down(),
        "the large file was down before the other one left, so the run proves nothing"
    );

    let started = Instant::now();
    cli.config_set("resourceLimits", FAST)?;
    ctx.wait_absent(&home.local.join("trip"), LARGE_UPLOAD + FROM_THE_CLOUD)?;
    measured(ctx, "the end of the download, to the folder here", started);
    ctx.settle(FROM_THE_CLOUD)?;
    ensure!(
        !film.exists() && file_holds(&stays, &document("stays")),
        "the large file is back, or a file outside of the folder is gone"
    );
    Ok(())
}

fn answer_keeps_the_file_that_took_a_folders_name(ctx: &mut Ctx) -> Result<(), Failure> {
    use crate::scenarios::modes::open_decisions;

    ctx.allow_warning("type mismatch");
    let (home, cloud, _) = signed_in_device(ctx)?;
    let cli = ctx.cli_for(&home);
    let [notes, old, new] =
        ["notes.txt", "plans/old.txt", "plans/new.txt"].map(|name| home.local.join(name));
    let [my_notes, new_plan] = ["my notes", "a new plan"].map(document);
    cloud.write("notes.txt", &my_notes)?;
    cloud.write("plans/old.txt", &document("an old plan"))?;
    ctx.wait_until(FROM_THE_CLOUD, "both files on this device", || {
        file_holds(&notes, &my_notes) && old.is_file()
    })?;
    ctx.settle(FROM_THE_CLOUD)?;
    let id_of = |name: &str| {
        (cloud.id_of(name)?).ok_or_else(|| Failure::new(format!("the cloud has no id of {name}")))
    };
    let (file, folder) = (id_of("notes.txt")?, id_of("plans")?);

    // Vapor is paused, so the changes of both sides are there before it syncs either.
    cli.pause()?;
    let drive = ctx.drive()?;
    drive.trash(&folder)?;
    drive.give_name(&file, "plans")?;
    write_file(&new, &new_plan)?;
    cli.resume()?;
    ctx.wait_until(FROM_THE_CLOUD, "the question about the name", || {
        open_decisions(&cli).is_ok_and(|open| open.len() == 1 && open[0]["kind"] == "type-mismatch")
    })?;
    ctx.settle(FROM_THE_CLOUD)?;
    ensure!(
        file_holds(&notes, &my_notes),
        "the file left its old name before the answer"
    );

    let question = open_decisions(&cli)?[0]["id"].to_string();
    cli.ok(&[
        "decisions",
        "resolve",
        &question,
        "--choose",
        "prefer-local",
    ])?;
    let is_right = || -> Result<bool, Failure> {
        Ok(
            cloud.read("plans/new.txt")?.as_deref() == Some(new_plan.as_slice())
                && cloud.read("notes.txt")?.as_deref() == Some(my_notes.as_slice()),
        )
    };
    wait_for_the_cloud(
        TO_THE_CLOUD,
        "the folder and the file in the cloud",
        is_right,
    )?;
    ctx.settle(TO_THE_CLOUD)?;
    cli.reconcile()?;
    ctx.settle(TO_THE_CLOUD)?;
    ensure!(
        file_holds(&notes, &my_notes) && file_holds(&new, &new_plan) && is_right()?,
        "after a scan of everything one of the two files is gone"
    );
    Ok(())
}

/// The save lands in the backup. Two states are right while the backup is
/// there. Mostly the save is a conflict copy at once, and the backup comes down
/// next to it. When Vapor works the new name after the save landed, and before
/// the new file, the file here takes the name of the backup: nobody can tell yet
/// that it is no new name for good. A feed that has much to tell gives that
/// order. When the other device removes the backup, both end in the same way.
fn save_in_a_backup_is_a_second_version(ctx: &mut Ctx) -> Result<(), Failure> {
    use crate::scenarios::modes::open_decisions;

    const SLOW: &str = r#"{"bandwidthPercent": 1}"#;
    const FAST: &str = r#"{"bandwidthPercent": 100}"#;
    let (home, cloud, _) = signed_in_device(ctx)?;
    let (name, backup) = ("notes.bin", "notes.bin.old");
    let [here, backup_here] = [name, backup].map(|name| home.local.join(name));
    // The other device makes the file. After a file of its own Vapor looks for a
    // second one of that name for some seconds, and a save in that time stays
    // out of the backup.
    let first = document("before the save");
    cloud.write(name, &first)?;
    ctx.wait_until(FROM_THE_CLOUD, "the file on this device", || {
        file_holds(&here, &first)
    })?;
    ctx.settle(FROM_THE_CLOUD)?;
    let object = cloud
        .id_of(name)?
        .ok_or_else(|| Failure::new(format!("{name} has no id in the cloud")))?;
    let drive = ctx.drive()?;
    let root_id = drive
        .folder_id(&home.cloud.to_string_lossy())?
        .ok_or_else(|| Failure::new("the cloud folder of the scenario has no id"))?;

    // The upload of the save or the download of the new file makes the copy,
    // whichever sees the two versions first.
    ctx.allow_warning("Resolved concurrent divergence by keeping both versions");
    // The other device needs two requests while the save goes up.
    let cli = ctx.cli_for(&home);
    cli.config_set("resourceLimits", SLOW)?;
    let save: Vec<u8> = (0..LARGE_FILE_BYTES)
        .map(|index| (index as u8).wrapping_mul(31).wrapping_add(5))
        .collect();
    write_file(&here, &save)?;
    ctx.wait_until(
        TO_THE_CLOUD,
        "the upload of the save to be on its way",
        || is_uploading(ctx, &home, name),
    )?;
    let theirs = document("from the other device");
    drive.give_name(&object, backup)?;
    drive.make_file(&root_id, name, &theirs)?;
    ensure!(
        is_uploading(ctx, &home, name),
        "the other device came too late: the upload of the save was over"
    );
    cli.config_set("resourceLimits", FAST)?;
    let expected = vapor_providers::gdrive::md5_hex_of_bytes(&save);
    let has_the_save = |name: &str| -> Result<bool, Failure> {
        let there = cloud.entry(name)?;
        Ok(there.is_some_and(|entry| entry.content_hash.as_deref() == Some(&*expected)))
    };
    let copies = || conflict_copies(&home.local, "notes").collect::<Vec<_>>();
    wait_for_the_cloud(
        LARGE_UPLOAD * 2,
        "the save in the backup, and the new file, on this device",
        || {
            Ok(has_the_save(backup)?
                && file_holds(&backup_here, &save)
                && file_holds(&here, &theirs))
        },
    )?;
    ctx.settle(LARGE_UPLOAD)?;
    ensure!(
        copies().len() <= 1 && copies().iter().all(|copy| file_holds(copy, &save)),
        "the save has more than one conflict copy, or a copy holds another text: {:?}",
        copies()
    );

    drive.trash(&object)?;
    wait_for_the_cloud(
        LARGE_UPLOAD * 2,
        "the save as one second version on both sides",
        || {
            let copies = copies();
            let [copy] = copies.as_slice() else {
                return Ok(false);
            };
            let copy = copy.file_name().unwrap_or_default().to_string_lossy();
            Ok(!backup_here.exists() && has_the_save(&copy)?)
        },
    )?;
    ctx.settle(LARGE_UPLOAD)?;
    ensure!(
        copies().iter().all(|copy| file_holds(copy, &save)) && file_holds(&here, &theirs),
        "one of the two versions has other content than its device gave it"
    );
    wait_for_the_cloud(FROM_THE_CLOUD, "a question about the two versions", || {
        Ok(open_decisions(&cli)?
            .iter()
            .any(|decision| decision["kind"] == constants::decision::KIND_CONFLICT))
    })
}

/// The daemon says one time that it renamed an entry of this device
/// as the cloud did. Two lines would be a rename file by file.
fn ensure_one_rename_on_this_device(home: &Home) -> Result<(), Failure> {
    let log = fs::read_to_string(home.daemon_log()).unwrap_or_default();
    let renames = log
        .matches("Renamed on this device what got another name or place in the cloud")
        .count();
    ensure!(
        renames == 1,
        "the daemon log records {renames} renames on this device, and the cloud made one"
    );
    Ok(())
}

/// Google Drive tells the two names of each pair apart, and the disk of
/// this device can take them for one. Where it does not, both come down.
fn two_folders_that_are_one_name_here(ctx: &mut Ctx) -> Result<(), Failure> {
    const PAIRS: [[&str; 2]; 3] = [
        ["Strasse", "Straße"],
        ["Photos", "photos"],
        ["Music", "music"],
    ];
    let body = |folder: &str, file: &str| document(&format!("{file} of {folder}"));
    let (home, cloud, daemon) = signed_in_device(ctx)?;
    ctx.settle(FROM_THE_CLOUD)?;
    ctx.stop_daemon(daemon)?;
    let mut in_the_cloud = BTreeMap::new();
    for pair in PAIRS {
        for (folder, own) in pair.into_iter().zip(["one.txt", "other.txt"]) {
            for file in ["same.txt", own] {
                cloud.write(&format!("{folder}/{file}"), &body(folder, file))?;
                in_the_cloud.insert(format!("{folder}/{file}"), body(folder, file));
            }
        }
    }
    let daemon = start(ctx, &home)?;
    ctx.wait_until(
        FROM_THE_CLOUD,
        "a folder of each pair on this device",
        || {
            PAIRS
                .iter()
                .all(|pair| home.local.join(pair[0]).join("same.txt").exists())
        },
    )?;
    ctx.settle(FROM_THE_CLOUD)?;

    // The folder of each pair that is not here, when the disk joins them.
    let names = names_in(&home.local)?;
    let missing: Vec<&str> = PAIRS
        .concat()
        .into_iter()
        .filter(|folder| !names.iter().any(|name| name == folder))
        .collect();
    let joins = |pair: &[&str; 2]| pair.iter().any(|folder| missing.contains(folder));
    ctx.note(format!("not on this device: {missing:?}"));

    // Another device adds a file to each folder that is not here, and one
    // to a folder of its own that says when the feed was read.
    for folder in &missing {
        cloud.write(&format!("{folder}/later.txt"), &body(folder, "later.txt"))?;
        in_the_cloud.insert(format!("{folder}/later.txt"), body(folder, "later.txt"));
    }
    cloud.write("after/read.txt", &document("read"))?;
    in_the_cloud.insert("after/read.txt".to_string(), document("read"));
    ctx.wait_until(FROM_THE_CLOUD, "the file that came last", || {
        file_holds(&home.local.join("after/read.txt"), &document("read"))
    })?;
    ctx.settle(FROM_THE_CLOUD)?;

    let listing = cloud.listing()?;
    ensure!(
        listing.files.keys().eq(in_the_cloud.keys()),
        "a file changed its place in the cloud: {:?}",
        listing.files.keys()
    );
    for (path, expected) in &in_the_cloud {
        ensure!(
            cloud.read(path)?.as_ref() == Some(expected),
            "{path} has another content in the cloud"
        );
        let folder = path.split('/').next().unwrap_or_default();
        if !missing.contains(&folder) {
            ensure!(
                file_holds(&home.local.join(path), expected),
                "{path} did not come down as the cloud holds it"
            );
        }
    }
    let here: usize = names
        .iter()
        .map(|name| names_in(&home.local.join(name)).map(|files| files.len()))
        .sum::<Result<usize, Failure>>()?;
    ensure!(
        here == 2 * names.len(),
        "a folder of this device holds a file of another one: {here} files in {names:?}"
    );
    let told = timeline_of(&ctx.cli_for(&home), constants::timeline::KIND_COLLISION)?;
    let expected = PAIRS.iter().filter(|pair| joins(pair)).count();
    ensure!(
        told.len() == expected && missing.len() == expected,
        "the timeline does not name each folder one time: {told:?}"
    );

    // One folder that is not here gets another name. The ones here that have
    // the names of the other two get another name, and are removed. This
    // device can hold each of the three then.
    let mut comes_down = Vec::new();
    let mut removed = None;
    for (index, folder) in missing.iter().enumerate() {
        let name = format!("other-{index}");
        if index == 0 {
            cloud.rename(folder, &name)?;
            comes_down.push((*folder, name));
        } else {
            let twin = names.iter().find(|name| name.eq_ignore_ascii_case(folder));
            let twin = twin.ok_or_else(|| Failure::new("no folder here has the name"))?;
            if index == 1 {
                fs::rename(home.local.join(twin), home.local.join(&name))?;
            } else {
                fs::remove_dir_all(home.local.join(twin))?;
                removed = Some(twin.clone());
            }
            comes_down.push((*folder, folder.to_string()));
        }
    }
    ctx.wait_until(FROM_THE_CLOUD, "each folder that was not here", || {
        comes_down.iter().all(|(folder, name)| {
            ["same.txt", "later.txt"].iter().all(|file| {
                let path = home.local.join(name).join(file);
                file_holds(&path, &body(folder, file))
            })
        })
    })?;
    ctx.settle(FROM_THE_CLOUD)?;
    if let Some(removed) = removed {
        let left = cloud.listing()?.files;
        ensure!(
            !left
                .keys()
                .any(|path| path.starts_with(&format!("{removed}/"))),
            "the cloud still holds files of the folder that was removed here: {:?}",
            left.keys()
        );
    }

    // While Vapor is off, the user gives a folder other capitals and edits a
    // file of it, and another device makes a folder of that name.
    let (plan, notes, theirs) = (document("plan"), document("notes"), document("theirs"));
    for (file, content) in [("plan.txt", &plan), ("notes.txt", &notes)] {
        write_file(&home.local.join("Trip").join(file), content)?;
    }
    ctx.settle(TO_THE_CLOUD)?;
    ctx.stop_daemon(daemon)?;
    cloud.write("trip/theirs.txt", &theirs)?;
    fs::rename(home.local.join("Trip"), home.local.join("trip"))?;
    let edited = document("notes with one more line");
    write_file(&home.local.join("trip/notes.txt"), &edited)?;
    start(ctx, &home)?;
    let trip = [
        ("trip/notes.txt", &edited),
        ("trip/plan.txt", &plan),
        ("trip/theirs.txt", &theirs),
    ];
    wait_for_the_cloud(TO_THE_CLOUD, "the renamed folder in the cloud", || {
        let listing = cloud.listing()?;
        let of_a_trip = |path: &&String| path.to_lowercase().starts_with("trip/");
        Ok(listing
            .files
            .keys()
            .filter(of_a_trip)
            .eq(trip.map(|(path, _)| path)))
    })?;
    ctx.settle(FROM_THE_CLOUD)?;
    for (path, expected) in trip {
        ensure!(
            cloud.read(path)?.as_ref() == Some(expected)
                && file_holds(&home.local.join(path), expected),
            "{path} is not the same on both sides"
        );
    }
    ensure!(
        trash_entries(ctx, &home)? == 0,
        "a clash of two folders left something in the trash of this device"
    );
    Ok(())
}

fn folder_renamed_in_the_cloud(ctx: &mut Ctx) -> Result<(), Failure> {
    let (home, cloud, _) = signed_in_device(ctx)?;
    let before = home.local.join("album");
    let after = home.local.join("album-2026");
    write_file(&before.join("one.txt"), document("one"))?;
    write_file(&before.join("two.txt"), document("two"))?;
    // A file that an ignore rule keeps out of sync. It has to move
    // with its folder.
    write_file(&before.join(".DS_Store"), b"written by the OS")?;
    // A new folder makes a number of intents that the watcher of each
    // OS decides.
    ctx.settle(TO_THE_CLOUD)?;
    wait_for_the_cloud(TO_THE_CLOUD, "the two files in the cloud folder", || {
        let listing = cloud.listing()?;
        Ok(listing.files.keys().map(String::as_str).collect::<Vec<_>>()
            == ["album/one.txt", "album/two.txt"])
    })?;
    ctx.settle(TO_THE_CLOUD)?;
    let folder_inode = inode_of(&before)?;
    let file_inode = inode_of(&before.join("one.txt"))?;

    let started = Instant::now();
    cloud.rename("album", "album-2026")?;
    ctx.wait_until(
        FROM_THE_CLOUD,
        "the folder under its new name on this device, and its old name gone",
        || after.join("two.txt").exists() && !before.exists(),
    )?;
    measured(ctx, "a cloud rename of a folder", started);
    ctx.settle(FROM_THE_CLOUD)?;

    ensure!(
        inode_of(&after)? == folder_inode,
        "the folder under the new name is another folder: this device worked file by file"
    );
    ensure!(
        inode_of(&after.join("one.txt"))? == file_inode,
        "a file of the renamed folder is another file: it was sent again"
    );
    ensure!(
        file_holds(&after.join(".DS_Store"), b"written by the OS"),
        "the ignored file did not move with its folder"
    );
    ensure!(
        trash_entries(ctx, &home)? == 0,
        "a rename of a folder left something in the trash of this device"
    );
    ensure_one_rename_on_this_device(&home)
}

fn one_name_for_two(ctx: &mut Ctx) -> Result<(), Failure> {
    use crate::scenarios::modes::open_decisions;

    // Of two folders that Vapor made within ten minutes, the question comes
    // later. These have a time long ago.
    const FIRST: &str = "2026-03-01T10:00:00.000Z";
    const SECOND: &str = "2026-03-02T10:00:00.000Z";
    const FOLDERS: [(&str, &str); 6] = [
        ("docs", FIRST),
        ("docs-2", SECOND),
        ("plans", FIRST),
        ("plans-2", SECOND),
        ("trips", SECOND),
        ("bills", FIRST),
    ];
    let (home, cloud, _) = signed_in_device(ctx)?;
    let (cli, drive) = (ctx.cli_for(&home), ctx.drive()?);
    let top = drive
        .folder_id(&home.cloud.to_string_lossy())?
        .ok_or_else(|| Failure::new("the cloud folder has no id"))?;
    let around = drive
        .object_state(&top)?
        .and_then(|state| state.parents.first().cloned())
        .ok_or_else(|| Failure::new("no folder holds the cloud folder"))?;
    let mut ids = BTreeMap::new();
    for (name, made) in FOLDERS {
        ids.insert(name, drive.make_folder_of_another_device(&top, name, made)?);
    }
    wait_for_the_cloud(TO_THE_CLOUD, "each folder in the cloud", || {
        for (name, _) in FOLDERS {
            if cloud.entry(name)?.is_none() {
                return Ok(false);
            }
        }
        Ok(true)
    })?;

    // Each folder has a file of its own. Two of them also have one of the
    // same name.
    let mut texts = BTreeMap::new();
    let own = FOLDERS.map(|(folder, _)| format!("{folder}/{folder}.txt"));
    let more = [
        "plans/note.txt",
        "plans-2/note.txt",
        "first.txt",
        "second.txt",
    ];
    for file in own.into_iter().chain(more.map(String::from)) {
        texts.insert(file.clone(), document(&file));
    }
    for (path, text) in &texts {
        write_file(&home.local.join(path), text)?;
        if path == "first.txt" {
            // Drive makes this one before the other.
            wait_for_the_cloud(TO_THE_CLOUD, "the first file in the cloud", || {
                Ok(cloud.entry(path)?.is_some())
            })?;
        }
    }
    wait_for_the_cloud(TO_THE_CLOUD, "every file in the cloud", || {
        Ok(cloud.listing()?.files.keys().eq(texts.keys()))
    })?;
    ctx.settle(TO_THE_CLOUD)?;
    for (name, id) in &ids {
        ensure!(
            cloud.id_of(name)?.as_ref() == Some(id),
            "this device made a folder {name} of its own"
        );
    }

    // The feed first brings back what this device sent, with some requests
    // for each file. When a later file is here, it has read all of that.
    let other = document("the other device");
    cloud.write("last.txt", &other)?;
    ctx.wait_until(2 * FROM_THE_CLOUD, "the last file of the setup", || {
        file_holds(&home.local.join("last.txt"), &other)
    })?;

    ctx.allow_warning("share one name");
    ctx.allow_warning("has names that more than one object has");
    ctx.allow_warning("Kept both versions");
    ctx.allow_warning("Resolved concurrent divergence by keeping both versions");
    let second = cloud
        .id_of("second.txt")?
        .ok_or_else(|| Failure::new("second.txt has no id"))?;
    let moves_in = drive.make_folder_of_another_device(&around, "trips", FIRST)?;
    drive.make_file(&moves_in, "other.txt", &other)?;
    let started = Instant::now();
    drive.give_name(&ids["docs-2"], "docs")?;
    drive.give_name(&second, "first.txt")?;
    let new = drive.make_folder_of_another_device(&top, "bills", SECOND)?;
    drive.make_file(&new, "other.txt", &other)?;
    // Only these two change what is here, so they come last: when this
    // device has them, it read the others too.
    drive.give_name(&ids["plans"], "plans-2")?;
    drive.move_between(&moves_in, &around, &top)?;

    let pairs = ["bills", "docs", "first.txt", "plans-2", "trips"];
    let asked = || -> Vec<(String, String)> {
        let open = open_decisions(&cli).unwrap_or_default();
        let mut asked: Vec<_> = (asked_twins(&open).into_iter())
            .map(|twins| (twins.name, twins.what))
            .collect();
        asked.sort();
        asked
    };
    // The older `plans` comes under its new name. Its `note.txt` finds the name
    // in use there, so it comes down, and the copy at the old place goes.
    let nothing_in_the_trash = |ctx: &Ctx| -> Result<bool, Failure> {
        let old_place = home.local.join("plans/note.txt");
        let trash = ctx.cli_for(&home).json(&["trash", "list", "--json"])?;
        let entries = trash["entries"].as_array();
        let entries = entries.ok_or_else(|| Failure::new("the trash has no entries"))?;
        Ok(entries
            .iter()
            .all(|entry| entry["originalPath"].as_str().map(Path::new) == Some(&old_place)))
    };
    let is_here = |path: &str| file_holds(&home.local.join(path), &other);
    let own_file_of = |folder: &str, own: &str| {
        let text = &texts[&format!("{own}/{own}.txt")];
        file_holds(&home.local.join(format!("{folder}/{own}.txt")), text)
    };
    wait_for_the_cloud(
        FROM_THE_CLOUD,
        "the two older folders under the names",
        || {
            ensure!(
                nothing_in_the_trash(ctx)?,
                "with one name for two, a file of this device went to the trash"
            );
            Ok(is_here("trips/other.txt") && own_file_of("plans-2", "plans"))
        },
    )?;
    ctx.settle(FROM_THE_CLOUD)?;
    let nothing_left_this_device = |when: &str| -> Result<(), Failure> {
        for (path, text) in &texts {
            ensure!(
                tree_contains_content(&home.local, text),
                "{when}, the text of {path} is not on this device"
            );
        }
        for folder in ["docs", "docs-2", "plans-2", "trips", "bills"] {
            ensure!(
                own_file_of(folder, folder),
                "{when}, {folder} here lost its own file"
            );
        }
        ensure!(
            nothing_in_the_trash(ctx)?,
            "{when}, a file of this device is in the trash"
        );
        ensure!(
            is_here("trips/other.txt") && !home.local.join("bills/other.txt").exists(),
            "{when}, a folder that Drive did not make first has the name"
        );
        Ok(())
    };
    nothing_left_this_device("with one name for two")?;
    cli.reconcile()?;
    ctx.wait_until(FROM_THE_CLOUD, "a question about each of the names", || {
        asked().iter().map(|(name, _)| name.as_str()).eq(pairs)
    })?;
    for (name, what) in asked() {
        let expected = match name.as_str() {
            "first.txt" => "two files",
            _ => "two folders",
        };
        ensure!(what == expected, "the question says that {name} is {what}");
    }
    ctx.settle(FROM_THE_CLOUD)?;
    nothing_left_this_device("after a whole scan")?;
    measured(ctx, "one name for two, to the end of the scan", started);

    drive.give_name(&ids["docs-2"], "docs-2")?;
    drive.give_name(&ids["plans"], "plans")?;
    drive.give_name(&moves_in, "trips-2")?;
    drive.give_name(&second, "second.txt")?;
    drive.give_name(&new, "bills-2")?;
    let is_here = |path: &str| file_holds(&home.local.join(path), &other);
    ctx.wait_until(
        FROM_THE_CLOUD,
        "the two other folders under new names",
        || is_here("trips-2/other.txt") && is_here("bills-2/other.txt"),
    )?;
    cli.reconcile()?;
    ctx.wait_until(FROM_THE_CLOUD, "every file at its first place", || {
        texts
            .iter()
            .all(|(path, text)| file_holds(&home.local.join(path), text))
    })?;
    ctx.wait_until(FROM_THE_CLOUD, "no question about a name", || {
        asked().is_empty()
    })?;
    ctx.settle(FROM_THE_CLOUD)
}

fn the_first_folder_goes_in_a_join(ctx: &mut Ctx) -> Result<(), Failure> {
    use crate::scenarios::modes::open_decisions;

    const FILES: usize = 24;
    /// How long a join takes to begin at most.
    const JOIN_BEGINS: Duration = Duration::from_secs(60);
    /// Vapor looks for a second folder one time, about a second after it made
    /// its own, so the first one has to be there by then.
    const LOOK_AGAIN: Duration = Duration::from_millis(150);
    /// So many files come at one time, before the first look at the join. One
    /// after the other they are no faster than the join, and it can be over
    /// when the first folder goes.
    const AHEAD: usize = 10;
    /// Now and then Google Drive answers this test too late for one or the other.
    const TRIES: usize = 3;

    let (home, cloud, mut daemon) = signed_in_device(ctx)?;
    let (cli, drive) = (ctx.cli_for(&home), ctx.drive()?);
    let top = drive
        .folder_id(&home.cloud.to_string_lossy())?
        .ok_or_else(|| Failure::new("the cloud folder has no id"))?;
    let made = drive
        .object_state(&top)?
        .map(|state| state.created_time)
        .ok_or_else(|| Failure::new("the cloud folder has no time"))?;
    ctx.allow_warning("share one name");

    let name = |number: usize| format!("{number:02}.txt");
    let names = |id: &str| -> Result<BTreeSet<String>, Failure> {
        Ok((drive.children(id)?.into_iter())
            .map(|child| child.name)
            .collect())
    };
    // The one file of this device can go straight into the first folder, and
    // then it goes with that one. So only the others count.
    let by_this_device = name(0);
    let joined = |first: &str| -> Result<usize, Failure> {
        Ok((names(first)?.iter())
            .filter(|name| **name != by_this_device)
            .count())
    };
    for (what, stops) in [("docs", false), ("pics", true)] {
        let enough = if stops { 3 } else { 1 };
        let mut tries = 0;
        let (folder, own, first, started, next) = loop {
            tries += 1;
            let folder = format!("{what}-{tries}");
            let path = |number: usize| format!("{folder}/{}", name(number));
            write_file(&home.local.join(path(0)), document(&path(0)))?;
            let mut own = None;
            ctx.wait_until(TO_THE_CLOUD, "the folder of this device", || {
                std::thread::sleep(LOOK_AGAIN);
                own = cloud.id_of(&folder).ok().flatten();
                own.is_some()
            })?;
            let own = own.ok_or_else(|| Failure::new("the folder has no id"))?;
            // Drive made the folder of the other device a moment before.
            let first = drive.make_folder_of_another_device(&top, &folder, &made)?;
            let started = Instant::now();
            std::thread::scope(|scope| -> Result<(), Failure> {
                let makes: Vec<_> = (1..=AHEAD)
                    .map(|number| {
                        let (own, drive) = (&own, &drive);
                        let (name, text) = (name(number), document(&path(number)));
                        scope.spawn(move || drive.make_file(own, &name, &text))
                    })
                    .collect();
                for make in makes {
                    make.join()
                        .map_err(|_| Failure::new("the harness panicked"))??;
                }
                Ok(())
            })?;
            let mut next = AHEAD + 1;
            while started.elapsed() < JOIN_BEGINS && joined(&first)? < enough {
                if next < FILES {
                    drive.make_file(&own, &name(next), &document(&path(next)))?;
                    next += 1;
                }
            }
            let began = joined(&first)? >= enough;
            if began && stops {
                ctx.kill_daemon(daemon)?;
            }
            // The end of a join puts the later folder into the trash.
            let is_over = (drive.object_state(&own)?).is_none_or(|state| state.trashed);
            if began && !is_over {
                break (folder, own, first, started, next);
            }
            let why = if is_over {
                "the join was over"
            } else {
                "no join began"
            };
            ensure!(
                tries < TRIES,
                "{what}: {why} in the last of {TRIES} tries, so this run proves nothing"
            );
            ctx.note(format!("{folder}: {why}, so another folder follows"));
            if !is_over {
                drive.trash(&first)?;
            }
            if began && stops {
                daemon = start(ctx, &home)?;
            }
            ctx.settle(FROM_THE_CLOUD)?;
        };
        let folder = folder.as_str();
        let path = |number: usize| format!("{folder}/{}", name(number));
        let moved = joined(&first)?;
        drive.trash(&first)?;
        ctx.note(format!(
            "{folder}: the first folder went {:.1}s after it was made; files that another device put into the later one: {}, moved by the join by then: {moved}",
            started.elapsed().as_secs_f64(),
            next - 1
        ));
        for number in next..FILES {
            drive.make_file(&own, &name(number), &document(&path(number)))?;
        }
        if stops {
            daemon = start(ctx, &home)?;
        }

        let started = Instant::now();
        let every_name: BTreeSet<String> = (1..FILES).map(name).collect();
        let all_are_back = || -> Result<bool, Failure> {
            Ok(names(&own)?.is_superset(&every_name)
                && drive
                    .object_state(&own)?
                    .is_some_and(|state| !state.trashed)
                && cloud.id_of(folder)?.as_ref() == Some(&own))
        };
        wait_for_the_cloud(
            4 * TO_THE_CLOUD,
            "every file back in the later folder",
            all_are_back,
        )?;
        let missing = |home: &Home| -> Vec<String> {
            (1..FILES)
                .map(path)
                .filter(|path| !file_holds(&home.local.join(path), &document(path)))
                .collect()
        };
        ctx.wait_until(2 * FROM_THE_CLOUD, "every file on this device", || {
            missing(&home).is_empty()
        })?;
        measured(ctx, &format!("{folder}: every file on both sides"), started);
        ctx.settle(FROM_THE_CLOUD)?;
        cli.reconcile()?;
        cloud.write(&format!("after-{folder}.txt"), &document(folder))?;
        ctx.wait_until(2 * FROM_THE_CLOUD, "the next news of the cloud", || {
            home.local.join(format!("after-{folder}.txt")).exists()
        })?;
        ctx.settle(FROM_THE_CLOUD)?;
        ensure!(
            missing(&home).is_empty() && all_are_back()?,
            "{folder}: a file is gone after a whole scan: {:?} here, {:?} in the cloud",
            missing(&home),
            names(&own)?
        );
        let open = open_decisions(&cli)?;
        ensure!(open.is_empty(), "{folder}: a question is open: {open:?}");
    }
    let trash = cli.json(&["trash", "list", "--json"])?;
    let entries = trash["entries"].as_array();
    let entries = entries.ok_or_else(|| Failure::new("the trash has no entries"))?;
    ensure!(
        entries.iter().all(|entry| {
            (entry["originalPath"].as_str()).is_some_and(|path| path.ends_with("/00.txt"))
        }),
        "a file of the later folder is in the trash of this device: {entries:?}"
    );
    Ok(())
}

/// No step but the one that says so asks for a scan, and the daemon starts one
/// time: a scan looks at every name and hides a lost end.
fn a_shared_name_ends(ctx: &mut Ctx) -> Result<(), Failure> {
    use crate::scenarios::modes::open_decisions;

    const LONG_AGO: &str = "2026-03-01T10:00:00.000Z";
    /// How long this device takes at most from the news of the cloud to both
    /// files.
    const ENDS: Duration = Duration::from_secs(120);
    /// Drive can name a new file two times, some seconds apart. When the second
    /// news comes with the end of the shared name, the file comes down by it,
    /// and nothing had to look at the name. Two polls of the feed.
    const TOLD_AGAIN: Duration = Duration::from_secs(10);

    let (home, cloud, _) = signed_in_device(ctx)?;
    let (cli, drive) = (ctx.cli_for(&home), ctx.drive()?);
    let first = |name: &str| document(&format!("the first {name}"));
    let second = |name: &str| document(&format!("the second {name}"));
    let names = ["docs/one.txt", "docs/two.txt", "docs/three.txt"];
    for name in names {
        write_file(&home.local.join(name), first(name))?;
    }
    wait_for_the_cloud(TO_THE_CLOUD, "every file in the cloud", || {
        Ok(cloud.listing()?.files.keys().eq(BTreeSet::from(names)))
    })?;
    ctx.settle(TO_THE_CLOUD)?;
    ctx.allow_warning("share one name");
    ctx.allow_warning("has names that more than one object has");
    ctx.allow_warning("Kept both versions");
    ctx.allow_warning("Resolved concurrent divergence by keeping both versions");

    let id = |path: &str| -> Result<String, Failure> {
        cloud
            .id_of(path)?
            .ok_or_else(|| Failure::new(format!("{path} has no id")))
    };
    let docs = id("docs")?;
    let [one, two, three] = [id(names[0])?, id(names[1])?, id(names[2])?];
    // When a later file is here, this device has read all that came before it.
    let has_read = |ctx: &Ctx, marker: &str| -> Result<(), Failure> {
        cloud.write(marker, &document(marker))?;
        ctx.wait_until(2 * FROM_THE_CLOUD, "the news of the cloud", || {
            file_holds(&home.local.join(marker), &document(marker))
        })?;
        std::thread::sleep(TOLD_AGAIN);
        ctx.settle(FROM_THE_CLOUD)
    };
    let is_here = |path: &str, text: &[u8]| file_holds(&home.local.join(path), text);
    has_read(ctx, "read-1.txt")?;

    // The first file goes, and the second one is the only one of the name.
    let other = drive.make_file(&docs, "one.txt", &second(names[0]))?;
    ensure!(other != one, "Drive made a version and no second file");
    has_read(ctx, "read-2.txt")?;
    ensure!(
        is_here(names[0], &first(names[0])),
        "a younger file of the name took the place of the first one"
    );
    let started = Instant::now();
    drive.trash(&one)?;
    ctx.wait_until(ENDS, "the second file under the name of the first", || {
        is_here(names[0], &second(names[0]))
    })?;
    measured(ctx, "the first file went, the second one is here", started);
    // This device had the first text exactly as the cloud had it. Which comes
    // first here, the removal or the second file, decides if it is in the trash.
    ctx.note(format!(
        "the first text is in the trash of this device: {}",
        each_is_in_the_trash(&home, &[first(names[0])]).is_ok()
    ));

    // Drive made the second file long before the first one, so it has the name.
    let older = drive.make_file_from(LONG_AGO, &docs, "two.txt", &second(names[1]))?;
    ensure!(older != two, "Drive made a version and no second file");
    has_read(ctx, "read-3.txt")?;
    ctx.note(format!(
        "while an older file has the name: it is here: {}, the first one is here: {}",
        is_here(names[1], &second(names[1])),
        tree_contains_content(&home.local, &first(names[1]))
    ));
    let started = Instant::now();
    drive.give_name(&older, "two-old.txt")?;
    ctx.wait_until(ENDS, "the first file under its name again", || {
        is_here(names[1], &first(names[1])) && is_here("docs/two-old.txt", &second(names[1]))
    })?;
    measured(
        ctx,
        "the older file has another name, both are here",
        started,
    );

    // The one scan asks about the name.
    let other = drive.make_file(&docs, "three.txt", &second(names[2]))?;
    ensure!(other != three, "Drive made a version and no second file");
    has_read(ctx, "read-4.txt")?;
    cli.reconcile()?;
    let asked = || -> Result<bool, Failure> {
        let path = home.local.join(names[2]);
        let asked = asked_twins(&open_decisions(&cli)?);
        Ok(asked.iter().any(|twins| twins.path == path))
    };
    ctx.wait_until(FROM_THE_CLOUD, "the question about the name", || {
        asked().unwrap_or(false)
    })?;
    ctx.settle(FROM_THE_CLOUD)?;
    let started = Instant::now();
    drive.give_name(&other, "three-new.txt")?;
    ctx.wait_until(ENDS, "both files, each under its own name", || {
        is_here(names[2], &first(names[2])) && is_here("docs/three-new.txt", &second(names[2]))
    })?;
    measured(ctx, "one file has another name, both are here", started);
    ctx.wait_until(ENDS, "the question about the name to go", || {
        asked().is_ok_and(|asked| !asked)
    })?;
    measured(
        ctx,
        "one file has another name, the question is gone",
        started,
    );
    ctx.settle(FROM_THE_CLOUD)
}

fn conflict_keeps_both(ctx: &mut Ctx) -> Result<(), Failure> {
    let (home, cloud, first) = signed_in_device(ctx)?;
    let local = home.local.join("doc.txt");
    let mark = ctx.mark();
    write_file(&local, document("the version both sides had"))?;
    local_change_reaches_the_cloud(
        ctx,
        &cloud,
        &mark,
        "doc.txt",
        Some(&document("the version both sides had")),
        "a new file",
    )?;
    ctx.settle(TO_THE_CLOUD)?;
    ctx.stop_daemon(first)?;

    let here = document("edited on this device while Vapor did not run");
    let there = document("edited on the other device meanwhile");
    write_file(&local, &here)?;
    cloud.write("doc.txt", &there)?;

    let started = Instant::now();
    start(ctx, &home)?;
    ctx.wait_until(
        FROM_THE_CLOUD,
        "a keep-both copy of doc.txt on this device",
        || conflict_copy_exists(&home.local, "doc"),
    )?;
    ctx.settle(FROM_THE_CLOUD)?;
    measured(
        ctx,
        "a conflict found at the start, both versions kept",
        started,
    );

    let copy = conflict_copies(&home.local, "doc")
        .next()
        .ok_or_else(|| Failure::new("no conflict copy on this device"))?;
    let kept = [fs::read(&local)?, fs::read(&copy)?];
    ensure!(
        kept.contains(&here),
        "the edit of this device is in neither file"
    );
    ensure!(
        kept.contains(&there),
        "the edit of the other device is in neither file"
    );
    // The oracle of the epilogue compares both files with the cloud;
    // this says that the cloud has two.
    wait_for_the_cloud(TO_THE_CLOUD, "both versions in the cloud folder", || {
        Ok(cloud.listing()?.files.len() == 2)
    })?;
    let timeline = ctx.cli_for(&home).json(&["timeline", "--json"])?;
    let named = timeline["entries"]
        .as_array()
        .into_iter()
        .flatten()
        .any(|entry| {
            entry["kind"] == constants::timeline::KIND_CONFLICT
                && entry["message"]
                    .as_str()
                    .is_some_and(|message| message.ends_with("doc.txt"))
        });
    ensure!(
        named,
        "no conflict entry on the timeline names doc.txt: {timeline}"
    );
    ctx.allow_warning("Resolved concurrent divergence by keeping both versions");
    Ok(())
}

/// Whether the daemon sends the file `name` now.
fn is_uploading(ctx: &Ctx, home: &Home, name: &str) -> bool {
    let report = ctx.cli_for(home).json(&["diagnostics", "--json"]);
    report.is_ok_and(|report| {
        report["items"].as_array().is_some_and(|items| {
            items.iter().any(|item| {
                item["path"]
                    .as_str()
                    .is_some_and(|path| path.ends_with(name))
                    && item["stage"] == constants::intent::STAGE_UPLOADING
            })
        })
    })
}

fn folder_removed_during_a_save(ctx: &mut Ctx) -> Result<(), Failure> {
    let (home, cloud, _) = signed_in_device(ctx)?;
    let removed = ["trip/plan.txt", "trip/days/one.txt", "trip/days/two.txt"];
    let names = [removed[0], removed[1], removed[2], "stays.txt"];
    for name in names {
        write_file(&home.local.join(name), document(name))?;
    }
    wait_for_the_cloud(TO_THE_CLOUD, "the files in the cloud", || {
        Ok(cloud.listing()?.files.len() == names.len())
    })?;
    ctx.settle(TO_THE_CLOUD)?;

    let film = home.local.join("trip/film.bin");
    let payload: Vec<u8> = (0..LARGE_FILE_BYTES)
        .map(|index| (index as u8).wrapping_mul(29).wrapping_add(3))
        .collect();
    write_file(&film, &payload)?;
    ctx.wait_until(
        TO_THE_CLOUD,
        "the upload of film.bin to be on its way",
        || is_uploading(ctx, &home, "film.bin"),
    )?;
    let started = Instant::now();
    cloud.remove("trip")?;
    ensure!(
        is_uploading(ctx, &home, "film.bin"),
        "the removal of the folder came too late: the upload of film.bin was over"
    );

    ctx.wait_until(
        FROM_THE_CLOUD,
        "the files of the folder to leave this device",
        || removed.iter().all(|name| !home.local.join(name).exists()),
    )?;
    measured(ctx, "a cloud removal of a folder", started);
    let expected = vapor_providers::gdrive::md5_hex_of_bytes(&payload);
    // It can go up two times: the first one can end in the folder in the trash.
    wait_for_the_cloud(LARGE_UPLOAD * 2, "the saved file in the cloud", || {
        ensure!(film.exists(), "the saved file left this device");
        Ok(cloud
            .entry("trip/film.bin")?
            .is_some_and(|entry| entry.content_hash.as_deref() == Some(expected.as_str())))
    })?;
    measured(ctx, "a save in it back in the cloud", started);
    ctx.settle(LARGE_UPLOAD)?;
    ensure!(
        fs::read(&film)? == payload,
        "the saved file has other content than the user gave it"
    );
    let listing = cloud.listing()?;
    ensure!(
        listing.files.keys().eq(["stays.txt", "trip/film.bin"]),
        "the cloud holds other files than the two that stay: {:?}",
        listing.files.keys().collect::<Vec<_>>()
    );
    each_is_in_the_trash(&home, &removed.map(document))
}

fn kill_during_an_upload(ctx: &mut Ctx) -> Result<(), Failure> {
    let (home, cloud, daemon) = signed_in_device(ctx)?;
    ctx.settle(TO_THE_CLOUD)?;
    let local = home.local.join("footage.bin");
    let payload: Vec<u8> = (0..LARGE_FILE_BYTES)
        .map(|index| (index as u8).wrapping_mul(31).wrapping_add(7))
        .collect();
    let started = Instant::now();
    write_file(&local, &payload)?;

    // The daemon has taken the upload of this file. The intent is held
    // by a worker (the next start says that it took it back), and the
    // cloud has no whole file yet (checked after the kill).
    ctx.wait_until(
        TO_THE_CLOUD,
        "the upload of footage.bin to be on its way",
        || is_uploading(ctx, &home, "footage.bin"),
    )?;
    measured(ctx, "a large file to its upload on its way", started);
    ctx.kill_daemon(daemon)?;
    ensure!(
        cloud.entry("footage.bin")?.is_none(),
        "the cloud held the whole file when the daemon was killed: the kill came too late to \
         land in the upload"
    );

    let started = Instant::now();
    start(ctx, &home)?;
    // The start after the kill says that it took back the work that
    // the dead daemon held.
    let recovered =
        crate::logs::last_line_containing(&home.daemon_log(), "Durable queue/state DB is ready");
    ensure!(
        recovered
            .as_deref()
            .is_some_and(|line| line.contains("recovered_leased_intents=1")),
        "the daemon that started after the kill did not take back the upload in work"
    );
    let expected = vapor_providers::gdrive::md5_hex_of_bytes(&payload);
    wait_for_the_cloud(
        LARGE_UPLOAD,
        "the whole file in the cloud after the restart",
        || {
            Ok(cloud
                .entry("footage.bin")?
                .is_some_and(|entry| entry.content_hash.as_deref() == Some(expected.as_str())))
        },
    )?;
    measured(ctx, "a 24 MiB upload again after a kill", started);
    ctx.settle(LARGE_UPLOAD)?;
    ensure!(
        fs::read(&local)? == payload,
        "the local file changed during the recovery"
    );
    // Two files of one name would show in the oracle of the epilogue;
    // this names the case.
    let listing = cloud.listing()?;
    ensure!(
        listing.files.len() == 1 && listing.unsyncable.is_empty(),
        "the cloud folder holds more than the one upload: {:?} {:?}",
        listing.files.keys().collect::<Vec<_>>(),
        listing.unsyncable
    );
    Ok(())
}

/// The names of the queued items that wait for their folder to take
/// the capitals of the cloud, with no try spent.
fn waiting_for_their_folder(cli: &crate::cli::Cli) -> Vec<String> {
    let Ok(report) = cli.json(&["diagnostics", "--json"]) else {
        return Vec::new();
    };
    let mut names: Vec<String> = report["items"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|item| {
            item["error"] == constants::engine::SPELLING_WAIT_REASON && item["attempts"] == 0
        })
        .filter_map(|item| {
            Some(
                Path::new(item["path"].as_str()?)
                    .file_name()?
                    .to_string_lossy()
                    .into_owned(),
            )
        })
        .collect();
    names.sort();
    names
}

/// The names in a folder, in the spelling that the volume stores, with
/// no name that Vapor keeps for itself (the marker of a sync root).
fn names_in(folder: &Path) -> Result<Vec<String>, Failure> {
    let mut names: Vec<String> = fs::read_dir(folder)?
        .flatten()
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .filter(|name| !crate::oracle::is_internal_name(name))
        .collect();
    names.sort();
    Ok(names)
}

/// The stage that `vapor diagnostics` shows for the work on the file
/// whose path ends with `name`, when the daemon holds such work.
pub(crate) fn stage_of(cli: &crate::cli::Cli, name: &str) -> Option<String> {
    let report = cli.json(&["diagnostics", "--json"]).ok()?;
    report["items"].as_array()?.iter().find_map(|item| {
        item["path"]
            .as_str()
            .is_some_and(|path| path.ends_with(name))
            .then(|| item["stage"].as_str().map(str::to_string))
            .flatten()
    })
}

fn cloud_file_replaced_before_its_deletion(ctx: &mut Ctx) -> Result<(), Failure> {
    const ONE_SLOW_TRANSFER: &str = r#"{"concurrentTransfers": 1, "bandwidthPercent": 1}"#;
    const ONE_FAST_TRANSFER: &str = r#"{"concurrentTransfers": 1, "bandwidthPercent": 100}"#;

    let (home, cloud, _) = signed_in_device(ctx)?;
    let cli = ctx.cli_for(&home);
    let local = home.local.join("doc.txt");
    let synced = document("the version that this device synced");
    let written = document("the version that the other device wrote");
    let mark = ctx.mark();
    write_file(&local, &synced)?;
    local_change_reaches_the_cloud(ctx, &cloud, &mark, "doc.txt", Some(&synced), "a new file")?;
    ctx.settle(TO_THE_CLOUD)?;

    // One transfer at a time, and a slow one. With Google Drive a
    // deletion runs in the same places as an upload, so the large
    // upload keeps the one place while the deletion waits for it, with
    // the answer of the cloud about doc.txt already in hand.
    cli.config_set("resourceLimits", ONE_SLOW_TRANSFER)?;
    let payload: Vec<u8> = (0..LARGE_FILE_BYTES)
        .map(|index| (index as u8).wrapping_mul(29).wrapping_add(3))
        .collect();
    write_file(&home.local.join("footage.bin"), &payload)?;
    ctx.wait_until(
        TO_THE_CLOUD,
        "the upload of footage.bin to be on its way",
        || stage_of(&cli, "footage.bin").as_deref() == Some(constants::intent::STAGE_UPLOADING),
    )?;
    let started = Instant::now();
    fs::remove_file(&local)?;
    ctx.wait_until(
        TO_THE_CLOUD,
        "the deletion of doc.txt to wait for a place to run, after the cloud was asked",
        || stage_of(&cli, "doc.txt").as_deref() == Some(constants::intent::STAGE_WAITING_TO_UPLOAD),
    )?;
    measured(ctx, "a deletion to its wait behind an upload", started);

    cloud.write("doc.txt", &written)?;
    ensure!(
        cloud.entry("footage.bin")?.is_none()
            && stage_of(&cli, "doc.txt").as_deref()
                == Some(constants::intent::STAGE_WAITING_TO_UPLOAD),
        "the large upload ended before the other device wrote doc.txt: the deletion did not \
         wait with an old answer, so this run proves nothing. Run the scenario again"
    );

    let started = Instant::now();
    cli.config_set("resourceLimits", ONE_FAST_TRANSFER)?;
    let expected = vapor_providers::gdrive::md5_hex_of_bytes(&payload);
    wait_for_the_cloud(LARGE_UPLOAD, "the large file in the cloud", || {
        Ok(cloud
            .entry("footage.bin")?
            .is_some_and(|entry| entry.content_hash.as_deref() == Some(expected.as_str())))
    })?;
    measured(ctx, "the rest of a 24 MiB upload", started);
    // The deletion has its place now. The queue is empty when it is
    // over, with or without the file.
    ctx.settle(FROM_THE_CLOUD)?;
    ensure!(
        cloud.read("doc.txt")?.as_deref() == Some(&written[..]),
        "the cloud does not hold the version that the other device wrote: it went with the \
         deletion of the version that this device compared"
    );
    ctx.wait_until(
        FROM_THE_CLOUD,
        "the version of the other device on this device",
        || file_holds(&local, &written),
    )?;
    ctx.settle(FROM_THE_CLOUD)?;
    ensure!(
        trash_entries(ctx, &home)? == 0,
        "a file of this device went to the trash"
    );
    // Both orders keep the data. When the feed reports the write of the
    // other device first, the deletion ends with no word. When the
    // deletion reaches Drive first, Drive gives back the object that it
    // did not compare, and the next plan of the deletion keeps the
    // cloud file with a warning: the deletion of the user did not win.
    // Only that order allows the warning, and only for this file.
    let held = format!("path={} ", local.display());
    let reached_drive_first = fs::read_to_string(home.daemon_log())
        .unwrap_or_default()
        .lines()
        .any(|line| line.contains("Held a cloud deletion") && line.contains(&held));
    if reached_drive_first {
        ctx.note("the deletion reached Google Drive before the feed reported the other write");
        ctx.allow_warning(&format!(
            "Remote changed since last sync; preserving it over a local deletion. path={}",
            local.display()
        ));
    }
    Ok(())
}

fn refused_sign_in_holds_the_profile(ctx: &mut Ctx) -> Result<(), Failure> {
    let (home, cloud) = drive_profile(ctx)?;
    ctx.drive_sign_in(&home, &SignIn::that_the_cloud_refuses())?;
    ctx.start_daemon_in(&home, ctx.paths.daemon_kind, false)?;
    let cli = ctx.cli_for(&home);

    let started = Instant::now();
    ctx.wait_until(
        STARTUP,
        "the profile to say that it needs a sign-in",
        || {
            cli.status().is_some_and(|status| {
                status.profiles.iter().any(|profile| {
                    profile.sign_in_required
                        && profile.run.state == constants::run_state::ERROR
                        && profile.run.reason
                            == "Vapor needs to sign in to Google Drive: sync is on hold until then"
                })
            })
        },
    )?;
    measured(ctx, "start to the sign-in hold", started);
    let command = format!(
        "(vapor auth login --profile {})",
        constants::profile::DEFAULT_PROFILE_ID
    );
    let text = cli.ok(&["status"])?;
    ensure!(
        text.contains(&command),
        "vapor status does not name the command {command}: {text}"
    );

    // A change made during the hold waits. Nothing fails.
    write_file(
        &home.local.join("held.txt"),
        document("written during the hold"),
    )?;
    let db = ctx.db_for(&home);
    ctx.wait_until(
        TO_THE_CLOUD,
        "the change to reach the durable queue",
        || db.pending_intents().is_some_and(|pending| pending >= 1),
    )?;
    wait::hold_for(
        Duration::from_secs(5),
        "the change stays queued and nothing fails",
        || {
            db.failed_intents() == Some(0)
                && db.pending_intents().is_some_and(|pending| pending >= 1)
        },
    )?;
    ensure!(
        cloud.listing()?.files.is_empty(),
        "a profile with a refused sign-in wrote to the cloud"
    );

    // The user signs in again. No restart.
    let sign_in = ctx.drive()?.sign_in()?;
    let started = Instant::now();
    ctx.drive_sign_in(&home, &sign_in.document())?;
    cli.wait_run_state(constants::run_state::RUNNING, SIGN_IN_TAKES_EFFECT)?;
    measured(ctx, "a new sign-in to running", started);
    wait_for_the_cloud(TO_THE_CLOUD, "the file that waited in the cloud", || {
        Ok(cloud.read("held.txt")?.as_deref() == Some(&document("written during the hold")[..]))
    })?;
    measured(ctx, "a new sign-in to the held file in the cloud", started);
    ctx.settle(TO_THE_CLOUD)?;
    ensure!(
        cli.status().is_some_and(|status| status
            .profiles
            .iter()
            .all(|profile| !profile.sign_in_required)),
        "the profile still asks for a sign-in after one was given"
    );
    ctx.allow_warning("OAuth token request rejected");
    ctx.allow_warning(
        "The provider refused the sign-in; sync is on hold until the user signs in again",
    );
    Ok(())
}

fn sign_out_stops_the_profile_at_once(ctx: &mut Ctx) -> Result<(), Failure> {
    let (home, cloud, _) = signed_in_device(ctx)?;
    ctx.settle(TO_THE_CLOUD)?;
    let payload: Vec<u8> = (0..LARGE_FILE_BYTES)
        .map(|index| (index as u8).wrapping_mul(29).wrapping_add(11))
        .collect();
    write_file(&home.local.join("footage.bin"), &payload)?;
    let cli = ctx.cli_for(&home);
    let is_uploading = |report: &serde_json::Value| {
        report["items"].as_array().is_some_and(|items| {
            items.iter().any(|item| {
                item["path"]
                    .as_str()
                    .is_some_and(|path| path.ends_with("footage.bin"))
                    && item["stage"] == constants::intent::STAGE_UPLOADING
            })
        })
    };
    ctx.wait_until(
        TO_THE_CLOUD,
        "the upload of footage.bin to be on its way",
        || {
            cli.json(&["diagnostics", "--json"])
                .is_ok_and(|report| is_uploading(&report))
        },
    )?;

    // One look right after the command, with no wait: the command ends
    // when the daemon holds the profile.
    let started = Instant::now();
    cli.ok(&["auth", "logout"])?;
    measured(ctx, "the sign-out", started);
    let waits = |status: &vapor_ipc::StatusResponse| {
        status.profiles.iter().any(|profile| {
            profile.sign_in_required && profile.run.state == constants::run_state::ERROR
        })
    };
    ensure!(
        cli.status().is_some_and(|status| waits(&status)),
        "the profile still runs right after the sign-out"
    );
    let db = ctx.db_for(&home);
    wait::hold_for(
        Duration::from_secs(5),
        "the upload waits in the queue and nothing fails",
        || {
            db.failed_intents() == Some(0)
                && db.pending_intents().is_some_and(|pending| pending >= 1)
                && cli.status().is_some_and(|status| waits(&status))
        },
    )?;
    ensure!(
        cloud.entry("footage.bin")?.is_none(),
        "the file reached the cloud after the sign-out, or before it: then the sign-out came \
         too late to land in the upload"
    );

    let sign_in = ctx.drive()?.sign_in()?;
    let started = Instant::now();
    ctx.drive_sign_in(&home, &sign_in.document())?;
    cli.wait_run_state(constants::run_state::RUNNING, SIGN_IN_TAKES_EFFECT)?;
    measured(ctx, "a new sign-in to running", started);
    // A daemon that nobody told finds the sign-in by itself some seconds
    // later, and Drive can be slow: the log says what ended the hold.
    let told = std::fs::read_to_string(home.daemon_log())
        .unwrap_or_default()
        .matches("The sign-in of the profile changed; asking the cloud again now")
        .count();
    ensure!(
        told == 2,
        "the daemon was told of {told} changes of the sign-in: the sign-out and the new sign-in \
         are two"
    );
    let expected = vapor_providers::gdrive::md5_hex_of_bytes(&payload);
    wait_for_the_cloud(LARGE_UPLOAD, "the whole file in the cloud", || {
        Ok(cloud
            .entry("footage.bin")?
            .is_some_and(|entry| entry.content_hash.as_deref() == Some(expected.as_str())))
    })?;
    ctx.settle(LARGE_UPLOAD)?;
    ctx.allow_warning(
        "The provider refused the sign-in; sync is on hold until the user signs in again",
    );
    Ok(())
}

fn folder_renamed_here_is_one_move(ctx: &mut Ctx) -> Result<(), Failure> {
    let (home, cloud, _) = signed_in_device(ctx)?;
    let files = [
        "library/a.txt",
        "library/b.txt",
        "library/c.txt",
        "library/photos/p1.txt",
        "library/photos/p2.txt",
    ];
    let started = Instant::now();
    for file in files {
        write_file(&home.local.join(file), document(file))?;
    }
    // New folders make a number of intents that the watcher of each OS
    // decides.
    ctx.settle(TO_THE_CLOUD)?;
    let mut before = crate::cloud::CloudListing::default();
    wait_for_the_cloud(
        TO_THE_CLOUD,
        "every file of the folder in the cloud",
        || {
            before = cloud.listing()?;
            Ok(before.files.keys().map(String::as_str).collect::<Vec<_>>() == files)
        },
    )?;
    measured(ctx, "five new files in two folders", started);
    ctx.settle(TO_THE_CLOUD)?;
    let folder_id = before.folders.get("library").cloned().flatten();
    ensure!(
        folder_id.is_some(),
        "the cloud gives the folder no id to compare"
    );

    let started = Instant::now();
    fs::rename(home.local.join("library"), home.local.join("archive"))?;
    let mut after = crate::cloud::CloudListing::default();
    wait_for_the_cloud(
        TO_THE_CLOUD,
        "the folder under its new name in the cloud, and its old name gone",
        || {
            after = cloud.listing()?;
            Ok(after.files.len() == files.len()
                && after.files.keys().all(|path| path.starts_with("archive/"))
                && !after.folders.contains_key("library"))
        },
    )?;
    measured(ctx, "a folder renamed on this device", started);
    ctx.settle(TO_THE_CLOUD)?;

    ensure!(
        after.folders.get("archive").cloned().flatten() == folder_id,
        "the cloud folder under the new name is another folder: it was made again, not moved"
    );
    for file in files {
        let moved = file.replacen("library/", "archive/", 1);
        let (was, is) = (before.files.get(file), after.files.get(&moved));
        ensure!(
            is.map(|entry| &entry.id) == was.map(|entry| &entry.id),
            "{moved} is another object than {file} was: the file was sent again"
        );
        // An upload of the same bytes to the same object keeps its id
        // and changes its time.
        ensure!(
            is.map(|entry| entry.modified) == was.map(|entry| entry.modified),
            "the content of {moved} changed in the cloud: the file was sent again"
        );
    }
    let log = fs::read_to_string(home.daemon_log()).unwrap_or_default();
    ensure!(
        log.matches("Moved the cloud object to the name that this device has for it")
            .count()
            == 1,
        "the daemon log does not record one move of the folder"
    );
    ensure!(
        trash_entries(ctx, &home)? == 0,
        "a rename of a folder put something in the trash of this device"
    );
    equal_files_keep_their_objects(ctx, &home, &cloud)
}

/// Three pairs of files with one text for each pair, one file in `archive` and one in
/// `archive/photos`. The first ones get another name, and at once the folder of the
/// second ones does. On Google Drive the versions, the comments, and the sharing of a
/// file belong to its object, so no two files may swap theirs.
fn equal_files_keep_their_objects(
    ctx: &mut Ctx,
    home: &Home,
    cloud: &CloudSide,
) -> Result<(), Failure> {
    let ids_at = |paths: Vec<&String>| -> Result<Vec<Option<String>>, Failure> {
        let files = cloud.listing()?.files;
        let id = |path| files.get(path).and_then(|file: &CloudFile| file.id.clone());
        Ok(paths.into_iter().map(|path| id(path.as_str())).collect())
    };
    let mut moves = Vec::new();
    let mut before = Vec::new();
    // The files of the folder come first: the oldest row of a text is the first that
    // a renamed file could take.
    for folder in ["photos/", ""] {
        for pair in ["one", "two", "three"] {
            let from = format!("archive/{folder}{pair}.txt");
            let to = match folder {
                "" => format!("archive/{pair}-renamed.txt"),
                _ => format!("pictures/{pair}.txt"),
            };
            write_file(&home.local.join(&from), document(pair))?;
            moves.push((from, to));
        }
        wait_for_the_cloud(TO_THE_CLOUD, "equal files in the cloud", || {
            before = ids_at(moves.iter().map(|(from, _)| from).collect())?;
            Ok(before.iter().all(Option::is_some))
        })?;
        ctx.settle(TO_THE_CLOUD)?;
    }
    for (from, to) in moves.iter().filter(|(_, to)| to.starts_with("archive/")) {
        let from = home.local.join(from);
        // A save that changes nothing, right before the rename: the watcher reports the
        // old name as written.
        if from.ends_with("one.txt") {
            write_file(&from, document("one"))?;
        }
        fs::rename(from, home.local.join(to))?;
    }
    fs::rename(
        home.local.join("archive/photos"),
        home.local.join("pictures"),
    )?;
    let mut after = Vec::new();
    wait_for_the_cloud(
        TO_THE_CLOUD,
        "each file under its new name in the cloud",
        || {
            after = ids_at(moves.iter().map(|(_, to)| to).collect())?;
            Ok(after.iter().all(Option::is_some))
        },
    )?;
    ctx.settle(TO_THE_CLOUD)?;
    // Read again at rest: a swap can come after the last name.
    after = ids_at(moves.iter().map(|(_, to)| to).collect())?;
    for ((from, to), (was, is)) in moves.iter().zip(before.iter().zip(&after)) {
        ensure!(is == was, "{to} has another cloud object than {from} had");
    }
    Ok(())
}

fn folder_moved_here_and_renamed_in_the_cloud(ctx: &mut Ctx) -> Result<(), Failure> {
    let (home, cloud, _) = signed_in_device(ctx)?;
    // In the order of the listing: `2` sorts before `a`.
    let files = ["photos/2026/b.txt", "photos/a.txt"];
    for file in files {
        write_file(&home.local.join(file), document(file))?;
    }
    ctx.settle(TO_THE_CLOUD)?;
    let mut sent = crate::cloud::CloudListing::default();
    wait_for_the_cloud(
        TO_THE_CLOUD,
        "every file of the folder in the cloud",
        || {
            sent = cloud.listing()?;
            Ok(sent.files.keys().map(String::as_str).collect::<Vec<_>>() == files)
        },
    )?;
    ctx.settle(TO_THE_CLOUD)?;
    let folder_id = sent.folders.get("photos").cloned().flatten();
    let Some(id) = folder_id.clone() else {
        return Err(Failure::new("the cloud gives the folder no id to compare"));
    };

    // The pairing compares the id of the cloud folder with the id that
    // the index holds for the folder. The uploads that made the folder
    // gave the index that id, with no scan.
    let in_the_index = ctx.db_for(&home).scalar_i64(&format!(
        "SELECT COUNT(*) FROM sync_folders WHERE remote_id = '{}'",
        id.replace('\'', "''")
    ));
    ensure!(
        in_the_index == Some(1),
        "the index holds no id for the folder that this device sent up"
    );
    let before = sent;

    // Vapor is paused, so both changes are in its hands before it syncs
    // either: the move of this device in its queue, the rename of the
    // cloud in the changes feed.
    ctx.cli().pause()?;
    cloud.rename("photos", "pictures")?;
    fs::create_dir(home.local.join("albums"))?;
    fs::rename(home.local.join("photos"), home.local.join("albums/pics"))?;
    let local = home.local.clone();
    wait::hold_for(
        Duration::from_secs(10),
        "a paused Vapor leaves the folder of this device where it is",
        || local.join("albums/pics/a.txt").exists() && !local.join("pictures").exists(),
    )?;
    let started = Instant::now();
    ctx.cli().resume()?;

    let moved = ["albums/pics/2026/b.txt", "albums/pics/a.txt"];
    let mut after = crate::cloud::CloudListing::default();
    wait_for_the_cloud(
        FROM_THE_CLOUD,
        "the cloud folder at the place of this device, and no folder under either old name",
        || {
            after = cloud.listing()?;
            Ok(after
                .files
                .keys()
                .filter(|path| path.starts_with("albums/pics/"))
                .map(String::as_str)
                .collect::<Vec<_>>()
                == moved
                && !after.folders.contains_key("photos")
                && !after.folders.contains_key("pictures"))
        },
    )?;
    measured(ctx, "a folder moved here and renamed in the cloud", started);
    ctx.settle(TO_THE_CLOUD)?;

    ensure!(
        after.folders.get("albums/pics").cloned().flatten() == folder_id,
        "the cloud folder at the place of this device is another folder: it was made again, not moved"
    );
    for (file, now_at) in files.into_iter().zip(moved) {
        let (was, is) = (before.files.get(file), after.files.get(now_at));
        ensure!(
            is.map(|entry| &entry.id) == was.map(|entry| &entry.id),
            "{now_at} is another object than {file} was: the file was sent again"
        );
        ensure!(
            is.map(|entry| entry.modified) == was.map(|entry| entry.modified),
            "the content of {now_at} changed in the cloud: the file was sent again"
        );
        ensure!(
            file_holds(&home.local.join(now_at), &document(file)),
            "{now_at} on this device does not hold what {file} held"
        );
    }
    ensure!(
        !home.local.join("pictures").exists() && !home.local.join("photos").exists(),
        "this device holds the folder under an old name too"
    );
    ensure!(
        trash_entries(ctx, &home)? == 0,
        "a rename of a folder put something in the trash of this device"
    );
    Ok(())
}

fn another_folder_where_the_cloud_moved_one_away(ctx: &mut Ctx) -> Result<(), Failure> {
    let (home, cloud, _) = signed_in_device(ctx)?;
    let here = |path: &str| home.local.join(path);
    let mut wanted = std::collections::BTreeMap::new();
    for folder in ["back", "live", "new", "same", "saved"] {
        for name in ["a.txt", "x.txt"] {
            let body = document(&format!("{folder}/{name}"));
            write_file(&here(&format!("{folder}/{name}")), &body)?;
            wanted.insert(format!("kept/{folder}/{name}"), body);
        }
    }
    write_file(&here("kept/stays.txt"), document("stays"))?;
    wanted.insert("kept/stays.txt".to_string(), document("stays"));
    let cloud_has =
        |count: usize| -> Result<bool, Failure> { Ok(cloud.listing()?.files.len() == count) };
    ctx.settle(TO_THE_CLOUD)?;
    wait_for_the_cloud(TO_THE_CLOUD, "the first files in the cloud", || {
        cloud_has(11)
    })?;

    // Another folder with the files of `from`, each with its time.
    let copy = |from: &str, to: &std::path::Path| -> Result<(), Failure> {
        fs::create_dir_all(to)?;
        for name in ["a.txt", "x.txt"] {
            let file = here(from).join(name);
            fs::write(to.join(name), fs::read(&file)?)?;
            fs::File::options()
                .write(true)
                .open(to.join(name))?
                .set_modified(fs::metadata(&file)?.modified()?)?;
        }
        Ok(())
    };
    // A program saves a folder: a new one takes its name.
    let next_to_it = home.local.with_file_name("saved-as-a-whole");
    copy("saved", &next_to_it)?;
    write_file(&next_to_it.join("a.txt"), document("saved again"))?;
    fs::remove_dir_all(here("saved"))?;
    fs::rename(&next_to_it, here("saved"))?;
    wanted.insert("kept/saved/a.txt".to_string(), document("saved again"));
    wait_for_the_cloud(TO_THE_CLOUD, "the changed file of that folder", || {
        Ok(cloud.read("saved/a.txt")? == Some(document("saved again")))
    })?;
    ctx.settle(TO_THE_CLOUD)?;
    let saved_inode = inode_of(&here("saved"))?;

    // Both sides change before Vapor reads any of it.
    let backup = home.local.with_file_name("backup");
    copy("back", &backup)?;
    ctx.cli().pause()?;
    for folder in ["back", "new", "same", "saved"] {
        cloud.rename(folder, &format!("kept/{folder}"))?;
    }
    for (folder, file) in [("new", "later.txt"), ("same", "a.txt")] {
        fs::remove_dir_all(here(folder))?;
        let path = format!("{folder}/{file}");
        let body = document(&format!("the user's new {path}"));
        write_file(&here(&path), &body)?;
        wanted.insert(path, body);
    }
    fs::remove_dir_all(here("back"))?;
    fs::rename(&backup, here("back"))?;
    for name in ["back/a.txt", "back/x.txt"] {
        wanted.insert(name.to_string(), document(name));
    }
    let started = Instant::now();
    ctx.cli().resume()?;
    // And one while it runs. Vapor can have followed the cloud by now. One
    // rename out of the folder takes the old one whole, or finds none.
    cloud.rename("live", "kept/live")?;
    match fs::rename(here("live"), home.local.with_file_name("live-removed")) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        removed => removed?,
    }
    write_file(&here("live/later.txt"), document("live/later.txt"))?;
    wanted.insert("live/later.txt".to_string(), document("live/later.txt"));

    let is_right_here = || {
        wanted
            .iter()
            .all(|(path, body)| file_holds(&here(path), body))
    };
    ctx.wait_until(FROM_THE_CLOUD, "each folder on this device", is_right_here)?;
    wait_for_the_cloud(TO_THE_CLOUD, "each folder in the cloud", || {
        cloud_has(wanted.len())
    })?;
    measured(ctx, "another folder at the place of a moved one", started);
    ctx.settle(TO_THE_CLOUD)?;
    ctx.cli().reconcile()?;
    ctx.settle(TO_THE_CLOUD)?;

    ensure!(is_right_here(), "a folder on this device is not whole");
    let there = cloud.listing()?;
    let names: Vec<&String> = there.files.keys().collect();
    ensure!(
        names == wanted.keys().collect::<Vec<_>>(),
        "the cloud holds {names:?}"
    );
    for (path, body) in &wanted {
        ensure!(
            cloud.read(path)?.as_ref() == Some(body),
            "the cloud holds something else at {path}"
        );
    }
    ensure!(
        inode_of(&here("kept/saved"))? == saved_inode && !here("saved").exists(),
        "the folder that a program saved as a whole did not follow the cloud"
    );
    ensure!(
        trash_entries(ctx, &home)? == 0,
        "a file went to the trash of this device"
    );
    Ok(())
}
fn removal_after_both_sides_moved_back(ctx: &mut Ctx) -> Result<(), Failure> {
    let (home, cloud, _) = signed_in_device(ctx)?;
    for file in ["in/a.txt", "in/x.txt", "one.txt", "pics/keep.txt"] {
        write_file(&home.local.join(file), document(file))?;
    }
    let cloud_holds = |files: &[&str]| -> Result<bool, Failure> {
        let listing = cloud.listing()?;
        Ok(listing.files.keys().map(String::as_str).collect::<Vec<_>>() == files)
    };
    ctx.settle(TO_THE_CLOUD)?;
    wait_for_the_cloud(TO_THE_CLOUD, "the first files in the cloud", || {
        cloud_holds(&["in/a.txt", "in/x.txt", "one.txt", "pics/keep.txt"])
    })?;

    for name in ["in", "one.txt"] {
        fs::rename(home.local.join(name), home.local.join("pics").join(name))?;
    }
    wait_for_the_cloud(TO_THE_CLOUD, "the two moves of this device", || {
        cloud_holds(&[
            "pics/in/a.txt",
            "pics/in/x.txt",
            "pics/keep.txt",
            "pics/one.txt",
        ])
    })?;
    ctx.settle(TO_THE_CLOUD)?;

    // Vapor is paused, so the moves back of both sides and the removals are
    // in its hands before it reads any of them.
    ctx.cli().pause()?;
    for name in ["in", "one.txt"] {
        cloud.rename(&format!("pics/{name}"), name)?;
        fs::rename(home.local.join("pics").join(name), home.local.join(name))?;
    }
    fs::remove_file(home.local.join("in/x.txt"))?;
    fs::remove_file(home.local.join("one.txt"))?;
    let started = Instant::now();
    ctx.cli().resume()?;

    let left = ["in/a.txt", "pics/keep.txt"];
    wait_for_the_cloud(FROM_THE_CLOUD, "both removals in the cloud", || {
        cloud_holds(&left)
    })?;
    measured(ctx, "removals after both sides moved back", started);
    ctx.settle(TO_THE_CLOUD)?;
    ctx.cli().reconcile()?;
    ctx.settle(TO_THE_CLOUD)?;
    ensure!(cloud_holds(&left)?, "a removed file is in the cloud again");
    ensure!(
        !home.local.join("in/x.txt").exists() && !home.local.join("one.txt").exists(),
        "a removed file came back to this device"
    );
    ensure!(
        file_holds(&home.local.join("in/a.txt"), &document("in/a.txt")),
        "the file next to the removed one does not hold what it held"
    );
    Ok(())
}

fn packages_of_one_shape_keep_their_content(ctx: &mut Ctx) -> Result<(), Failure> {
    let (home, cloud, _) = signed_in_device(ctx)?;
    let here = |path: &str| home.local.join(path);
    // The date that npm gives each file. The files of all packages have the
    // same names and sizes, and two of the three have the same text too.
    let time = SystemTime::UNIX_EPOCH + Duration::from_secs(499_162_500);
    let files_of = |label: &str| {
        [
            ("LICENSE", "the same for all".to_string()),
            ("index.js", format!("module.exports = '{label}';")),
            ("package.json", "{\"private\": true}".to_string()),
        ]
    };
    // A tool writes a package next to the root and renames it into place.
    let staged = home.local.with_file_name("staged packages");
    let write = |folder: &str, label: &str| -> Result<(), Failure> {
        for (name, body) in files_of(label) {
            let file = staged.join(folder).join(name);
            write_file(&file, &body)?;
            fs::File::options()
                .write(true)
                .open(&file)?
                .set_modified(time)?;
        }
        Ok(())
    };
    let put = |folder: &str| fs::rename(staged.join(folder), here(folder));
    let packages = ["a", "b", "c", "d"];
    for package in packages {
        write(package, &format!("{package}-1"))?;
        put(package)?;
    }
    write("lib-1.0", "l-0")?;
    put("lib-1.0")?;
    write_file(&here("stays.txt"), document("stays"))?;
    let synced = 3 * (packages.len() + 1) + 1;
    ctx.settle(TO_THE_CLOUD)?;
    wait_for_the_cloud(TO_THE_CLOUD, "the first files in the cloud", || {
        Ok(cloud.listing()?.files.len() == synced)
    })?;
    ctx.cli().reconcile()?;
    ctx.settle(TO_THE_CLOUD)?;

    // The tool keeps each old package under another name, and puts new ones at
    // the places of the first two. And a new version comes next to an old one,
    // which goes.
    let mut wanted = vec![("stays.txt".to_string(), document("stays"))];
    let mut now_there = vec![("lib-1.1".to_string(), "l-1".to_string())];
    for package in packages {
        now_there.push((format!("{package}.old"), format!("{package}-1")));
    }
    for package in &packages[..2] {
        now_there.push((package.to_string(), format!("{package}-2")));
        write(package, &format!("{package}-2"))?;
    }
    for (folder, label) in &now_there {
        for (name, body) in files_of(label) {
            wanted.push((format!("{folder}/{name}"), body.into_bytes()));
        }
    }
    write("lib-1.1", "l-1")?;
    let started = Instant::now();
    for package in packages {
        fs::rename(here(package), here(&format!("{package}.old")))?;
    }
    for package in &packages[..2] {
        put(package)?;
    }
    put("lib-1.1")?;
    fs::remove_dir_all(here("lib-1.0"))?;
    // The one file of each package that no other one has the text of.
    wait_for_the_cloud(TO_THE_CLOUD, "a file of each package in the cloud", || {
        let there = cloud.listing()?.files;
        let mut folders = now_there.iter();
        Ok(folders.all(|(folder, _)| there.contains_key(&format!("{folder}/index.js"))))
    })?;
    ctx.settle(TO_THE_CLOUD)?;
    ctx.cli().reconcile()?;
    ctx.settle(TO_THE_CLOUD)?;
    measured(ctx, "packages of one shape", started);

    let there = cloud.listing()?;
    for (path, body) in &wanted {
        ensure!(
            file_holds(&here(path), body),
            "{path} changed or left on this device"
        );
        ensure!(
            there.files.contains_key(path),
            "{path} left the cloud, which holds {:?}",
            there.files.keys().collect::<Vec<_>>()
        );
        ensure!(
            cloud.read(path)?.as_ref() == Some(body),
            "the cloud holds the content of another file at {path}"
        );
    }
    ensure!(
        there.files.len() == wanted.len(),
        "the cloud holds more: {:?}",
        there.files.keys().collect::<Vec<_>>()
    );
    Ok(())
}

fn folder_that_would_move_into_itself(ctx: &mut Ctx) -> Result<(), Failure> {
    let (home, cloud, _) = signed_in_device(ctx)?;
    // Both folders hold a file of one name, so a mix of the two shows.
    let files = ["in/a.txt", "in/deep/b.txt", "pics/a.txt", "pics/c.txt"];
    for file in files {
        write_file(&home.local.join(file), document(file))?;
    }
    ctx.settle(TO_THE_CLOUD)?;
    wait_for_the_cloud(
        TO_THE_CLOUD,
        "every file of the two folders in the cloud",
        || {
            let there = cloud.listing()?;
            Ok(there.files.keys().map(String::as_str).eq(files))
        },
    )?;
    // Another device moves `in` into `pics`, and this device follows.
    cloud.rename("in", "pics/in")?;
    let local = home.local.clone();
    wait::wait_until(
        FROM_THE_CLOUD,
        "the folder at its new place on this device",
        || local.join("pics/in/deep/b.txt").exists() && !local.join("in").exists(),
    )?;
    ctx.settle(TO_THE_CLOUD)?;

    // The folder itself, and a folder in it, as the new parent.
    for to in ["pics/pics", "pics/in/pics"] {
        let Some((kind, message)) = cloud.refusal_of_a_move("pics", to)? else {
            return Err(Failure::new(format!("the cloud moved pics to {to}")));
        };
        ctx.note(format!(
            "the cloud refuses a move of pics to {to} as {kind:?}: {message}"
        ));
        ensure!(
            matches!(
                kind,
                ProviderErrorKind::Permanent | ProviderErrorKind::PreconditionFailed
            ),
            "a move of pics to {to} is no refusal for good, but {kind:?}: {message}"
        );
    }

    // Vapor is paused, so it knows neither change when the other one is made:
    // the cloud has `in` at its old place again, and `pics` takes that name.
    // Google reports the first one some seconds later. Until then `in/a.txt` is
    // another file on each side, and both versions stay.
    ctx.allow_warning("Resolved concurrent divergence by keeping both versions");
    ctx.cli().pause()?;
    cloud.rename("pics/in", "in")?;
    fs::rename(home.local.join("pics"), home.local.join("in"))?;
    let started = Instant::now();
    ctx.cli().resume()?;

    let here = ["in/in/a.txt", "in/in/deep/b.txt", "in/c.txt"];
    wait_for_the_cloud(
        FROM_THE_CLOUD * 2,
        "the files at the places of this device, and nothing under the old name",
        || {
            let there = cloud.listing()?;
            Ok(here.iter().all(|file| there.files.contains_key(*file))
                && !there.folders.contains_key("pics"))
        },
    )?;
    measured(ctx, "a folder that would move into itself", started);
    ctx.settle(FROM_THE_CLOUD)?;
    for (now_at, written_as) in here
        .into_iter()
        .zip(["in/a.txt", "in/deep/b.txt", "pics/c.txt"])
    {
        ensure!(
            file_holds(&home.local.join(now_at), &document(written_as)),
            "{now_at} on this device does not hold what {written_as} held"
        );
    }
    ensure!(
        tree_contains_content(&home.local.join("in"), &document("pics/a.txt")),
        "what pics/a.txt held is lost"
    );
    Ok(())
}

fn files_moved_behind_slow_uploads_are_moves(ctx: &mut Ctx) -> Result<(), Failure> {
    // More than a small transfer, so that the upload of each moved file
    // waits for a place that the large uploads hold.
    const CLIP_BYTES: usize = 300 * 1024;
    const CLIPS: usize = 6;
    // More than Google Drive takes in one request, so that each large
    // upload is a session of steps that the bandwidth paces, and holds
    // its place between them.
    const FOOTAGE_BYTES: usize = 6 * 1024 * 1024;
    const _: () = assert!(FOOTAGE_BYTES > 5 * 1024 * 1024);
    // The footage is twice the file of `LARGE_UPLOAD`, and the moves
    // come after it.
    const EVERY_UPLOAD: Duration = Duration::from_secs(LARGE_UPLOAD.as_secs() * 3);
    const SLOW: &str = r#"{"bandwidthPercent": 1}"#;
    const FAST: &str = r#"{"bandwidthPercent": 100}"#;

    let (home, cloud, _) = signed_in_device(ctx)?;
    let cli = ctx.cli_for(&home);
    let names: Vec<String> = (0..CLIPS)
        .map(|number| format!("clip{number}.bin"))
        .collect();
    for (number, name) in names.iter().enumerate() {
        let clip: Vec<u8> = (0..CLIP_BYTES)
            .map(|index| (index as u8).wrapping_mul(7).wrapping_add(number as u8))
            .collect();
        write_file(&home.local.join("inbox").join(name), clip)?;
    }
    write_file(
        &home.local.join("archive/keep.txt"),
        document("the archive"),
    )?;
    ctx.settle(TO_THE_CLOUD)?;
    let mut before = crate::cloud::CloudListing::default();
    wait_for_the_cloud(TO_THE_CLOUD, "every clip in the cloud", || {
        before = cloud.listing()?;
        Ok(names
            .iter()
            .all(|name| before.files.contains_key(&format!("inbox/{name}"))))
    })?;
    ctx.settle(TO_THE_CLOUD)?;

    // Large and slow uploads hold every place for an upload. A
    // deletion moves no bytes, so on Google Drive it can take a place
    // in the paced lane of small work at once. Only its wait for the
    // upload of its size keeps it from removing the cloud object before
    // that upload finds the move.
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
        let stages: Vec<Option<String>> = footage.iter().map(|name| stage_of(&cli, name)).collect();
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
        TO_THE_CLOUD,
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
    let started = Instant::now();
    let mut after = crate::cloud::CloudListing::default();
    wait_for_the_cloud(
        EVERY_UPLOAD,
        "the clips in their new folder and the large files in the cloud",
        || {
            after = cloud.listing()?;
            Ok(names.iter().all(|name| {
                after.files.contains_key(&format!("archive/{name}"))
                    && !after.files.contains_key(&format!("inbox/{name}"))
            }) && footage.iter().all(|name| after.files.contains_key(name)))
        },
    )?;
    measured(ctx, "large uploads and the moves behind them", started);
    ctx.settle(TO_THE_CLOUD)?;

    for name in &names {
        let (was, is) = (
            before.files.get(&format!("inbox/{name}")),
            after.files.get(&format!("archive/{name}")),
        );
        ensure!(
            is.map(|entry| &entry.id) == was.map(|entry| &entry.id),
            "archive/{name} is another object than inbox/{name} was: the file was sent again"
        );
    }
    let log = fs::read_to_string(home.daemon_log()).unwrap_or_default();
    ensure!(
        log.matches("Moved the cloud object instead of re-uploading a renamed file")
            .count()
            == names.len(),
        "the daemon log must record one move for each clip"
    );
    ensure!(
        log.matches("Removed from the cloud").count() == 0,
        "the moves must remove nothing from the cloud"
    );
    ensure!(
        trash_entries(ctx, &home)? == 0,
        "the moves put something in the trash of this device"
    );
    Ok(())
}

fn folder_from_the_cloud_renamed_in_the_cloud(ctx: &mut Ctx) -> Result<(), Failure> {
    let (home, cloud, _) = signed_in_device(ctx)?;
    // The scan of the start is over: what follows comes from the feed.
    ctx.settle(FROM_THE_CLOUD)?;
    let before = home.local.join("inbox");
    let after = home.local.join("inbox-2026");
    cloud.write("inbox/one.txt", &document("one"))?;
    cloud.write("inbox/two.txt", &document("two"))?;
    ctx.wait_until(FROM_THE_CLOUD, "the two cloud files on this device", || {
        file_holds(&before.join("one.txt"), &document("one"))
            && file_holds(&before.join("two.txt"), &document("two"))
    })?;
    ctx.settle(FROM_THE_CLOUD)?;
    // A file that an ignore rule keeps out of sync. It has to move
    // with its folder.
    write_file(&before.join(".DS_Store"), b"written by the OS")?;
    ctx.settle(TO_THE_CLOUD)?;
    let folder_inode = inode_of(&before)?;
    let file_inode = inode_of(&before.join("one.txt"))?;

    let started = Instant::now();
    cloud.rename("inbox", "inbox-2026")?;
    ctx.wait_until(
        FROM_THE_CLOUD,
        "the folder under its new name on this device, and its old name gone",
        || after.join("two.txt").exists() && !before.exists(),
    )?;
    measured(ctx, "a cloud rename of a folder", started);
    ctx.settle(FROM_THE_CLOUD)?;

    ensure!(
        inode_of(&after)? == folder_inode,
        "the folder under the new name is another folder: this device worked file by file"
    );
    ensure!(
        inode_of(&after.join("one.txt"))? == file_inode,
        "a file of the renamed folder is another file: it was fetched again"
    );
    ensure!(
        file_holds(&after.join(".DS_Store"), b"written by the OS"),
        "the ignored file did not move with its folder"
    );
    ensure!(
        trash_entries(ctx, &home)? == 0,
        "a rename of a folder left something in the trash of this device"
    );
    ensure_one_rename_on_this_device(&home)
}

fn folder_case_rename_during_an_upload(ctx: &mut Ctx) -> Result<(), Failure> {
    let (home, cloud, _) = signed_in_device(ctx)?;
    let notes = ["docs/note-1.txt", "docs/note-2.txt", "docs/note-3.txt"];
    let started = Instant::now();
    for note in notes {
        write_file(&home.local.join(note), document(note))?;
    }
    ctx.settle(TO_THE_CLOUD)?;
    let mut before = crate::cloud::CloudListing::default();
    wait_for_the_cloud(
        TO_THE_CLOUD,
        "every file of the folder in the cloud",
        || {
            before = cloud.listing()?;
            Ok(before.files.keys().map(String::as_str).collect::<Vec<_>>() == notes)
        },
    )?;
    measured(ctx, "three new files in one folder", started);
    ctx.settle(TO_THE_CLOUD)?;
    let folder_id = before.folders.get("docs").cloned().flatten();
    ensure!(
        folder_id.is_some(),
        "the cloud gives the folder no id to compare"
    );

    let payload: Vec<u8> = (0..LARGE_FILE_BYTES)
        .map(|index| (index as u8).wrapping_mul(29).wrapping_add(3))
        .collect();
    write_file(&home.local.join("docs/big.bin"), &payload)?;
    let cli = ctx.cli_for(&home);
    ctx.wait_until(
        TO_THE_CLOUD,
        "the upload of big.bin to be on its way",
        || {
            cli.json(&["diagnostics", "--json"]).is_ok_and(|report| {
                report["items"].as_array().is_some_and(|items| {
                    items.iter().any(|item| {
                        item["path"]
                            .as_str()
                            .is_some_and(|path| path.ends_with("big.bin"))
                            && item["stage"] == constants::intent::STAGE_UPLOADING
                    })
                })
            })
        },
    )?;
    let started = Instant::now();
    fs::rename(home.local.join("docs"), home.local.join("Docs"))?;
    ensure!(
        cloud.entry("docs/big.bin")?.is_none(),
        "the cloud held the whole file when the folder got its new name, so the run proves \
         nothing"
    );

    let expected_hash = vapor_providers::gdrive::md5_hex_of_bytes(&payload);
    let expected_files = [
        "Docs/big.bin",
        "Docs/note-1.txt",
        "Docs/note-2.txt",
        "Docs/note-3.txt",
    ];
    let mut after = crate::cloud::CloudListing::default();
    wait_for_the_cloud(
        LARGE_UPLOAD,
        "each file one time under Docs in the cloud, and the name docs gone",
        || {
            after = cloud.listing()?;
            Ok(
                after.files.keys().map(String::as_str).collect::<Vec<_>>() == expected_files
                    && !after.folders.contains_key("docs")
                    && after.unsyncable.is_empty()
                    && after.files["Docs/big.bin"].hash.as_deref() == Some(expected_hash.as_str()),
            )
        },
    )?;
    measured(
        ctx,
        "a folder renamed in other capitals during an upload",
        started,
    );
    ctx.settle(LARGE_UPLOAD)?;
    // The queue is empty now, so this listing is the end state.
    after = cloud.listing()?;

    ensure!(
        after.files.keys().map(String::as_str).collect::<Vec<_>>() == expected_files
            && after.unsyncable.is_empty(),
        "the cloud must hold each file one time under Docs: {:?}, not syncable: {:?}",
        after.files.keys().collect::<Vec<_>>(),
        after.unsyncable
    );
    ensure!(
        after.folders.keys().map(String::as_str).collect::<Vec<_>>() == ["Docs"]
            && after.folders.get("Docs").cloned().flatten() == folder_id,
        "the cloud must hold the same folder under the name Docs and no other folder: {:?}",
        after.folders
    );
    for note in notes {
        let moved = note.replacen("docs/", "Docs/", 1);
        let (was, is) = (before.files.get(note), after.files.get(&moved));
        ensure!(
            is.map(|entry| &entry.id) == was.map(|entry| &entry.id)
                && is.map(|entry| entry.modified) == was.map(|entry| entry.modified),
            "{moved} is not the object that {note} was: the file was sent again"
        );
    }
    ensure!(
        after.files["Docs/big.bin"].hash.as_deref() == Some(expected_hash.as_str()),
        "the cloud holds other bytes for big.bin than this device wrote"
    );
    let mut local_names: Vec<String> = fs::read_dir(home.local.join("Docs"))?
        .flatten()
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .collect();
    local_names.sort();
    ensure!(
        local_names == ["big.bin", "note-1.txt", "note-2.txt", "note-3.txt"],
        "the folder on this device must hold each file one time, with no conflict copy: \
         {local_names:?}"
    );
    ensure!(
        file_holds(&home.local.join("Docs/big.bin"), &payload),
        "big.bin changed on this device"
    );
    crate::scenarios::structure::ensure_the_index_names_the_folder_one_way(
        &ctx.db_for(&home),
        "docs",
        "Docs",
        &local_names,
    )?;
    crate::scenarios::structure::ensure_the_move_waited_for_the_upload(&home)?;
    let log = fs::read_to_string(home.daemon_log()).unwrap_or_default();
    ensure!(
        log.matches("Moved the cloud object to the name that this device has for it")
            .count()
            == 1,
        "the daemon log does not record one move of the folder"
    );
    ensure!(
        !log.contains("Removed from the cloud"),
        "the rename removed something from the cloud"
    );
    ensure!(
        trash_entries(ctx, &home)? == 0,
        "the rename put something in the trash of this device"
    );
    Ok(())
}

fn folder_case_rename_in_the_cloud_holds_the_saves_under_it(ctx: &mut Ctx) -> Result<(), Failure> {
    // The upload is slow, so that it still runs when the walk sees the
    // new capitals and when the user saves in the folder.
    const SLOW: &str = r#"{"bandwidthPercent": 1}"#;
    const FAST: &str = r#"{"bandwidthPercent": 100}"#;
    // The rest of the upload when the link is free again, and the walk
    // that renames the folder after it. That walk is due after as long
    // as the upload had been due, so the wait has the room of S171.
    const UPLOAD_AND_RENAME: Duration = Duration::from_secs(LARGE_UPLOAD.as_secs() * 3);
    const WAITS_HERE: &str =
        "A rename to the cloud's spelling of a name waits for the work that runs under it";

    let (home, cloud, _) = signed_in_device(ctx)?;
    let cli = ctx.cli_for(&home);
    let notes = ["docs/note-1.txt", "docs/note-2.txt"];
    for note in notes {
        write_file(&home.local.join(note), document(note))?;
    }
    ctx.settle(TO_THE_CLOUD)?;
    let mut before = crate::cloud::CloudListing::default();
    wait_for_the_cloud(TO_THE_CLOUD, "both notes in the cloud folder", || {
        before = cloud.listing()?;
        Ok(before.files.keys().map(String::as_str).collect::<Vec<_>>() == notes)
    })?;
    ctx.settle(TO_THE_CLOUD)?;
    let folder_id = before.folders.get("docs").cloned().flatten();
    ensure!(
        folder_id.is_some(),
        "the cloud gives the folder no id to compare"
    );

    cli.config_set("resourceLimits", SLOW)?;
    let payload: Vec<u8> = (0..LARGE_FILE_BYTES)
        .map(|index| (index as u8).wrapping_mul(31).wrapping_add(5))
        .collect();
    write_file(&home.local.join("docs/big.bin"), &payload)?;
    ctx.wait_until(
        TO_THE_CLOUD,
        "the upload of big.bin to be on its way",
        || stage_of(&cli, "big.bin").as_deref() == Some(constants::intent::STAGE_UPLOADING),
    )?;

    // The other device gives the folder other capitals. The walk that
    // the changes feed asks for leaves the folder under its name here,
    // because the upload runs under it.
    let started = Instant::now();
    cloud.rename("docs", "Docs")?;
    ctx.wait_until(
        FROM_THE_CLOUD,
        "the walk to leave the folder under its name while the upload runs",
        || fs::read_to_string(home.daemon_log()).is_ok_and(|log| log.contains(WAITS_HERE)),
    )?;
    measured(
        ctx,
        "a folder renamed in other capitals in the cloud, to the wait of its rename here",
        started,
    );
    // The daemon takes in what the walk decided when the walk ends.
    ctx.wait_until(
        FROM_THE_CLOUD,
        "the walk that left the folder under its name to end",
        || {
            cli.status()
                .is_some_and(|status| status.reconcile.state != constants::reconcile_state::RUNNING)
        },
    )?;
    ensure!(
        names_in(&home.local)? == ["docs"],
        "the folder took the new capitals before the saves, so the run proves nothing"
    );

    // The user saves in the folder under the name that this device
    // still shows: one file with no change, one removed, one new. The
    // cloud has nothing under that name: without the wait, the first
    // reads as a file that the cloud removed, and the third makes a
    // second folder.
    write_file(
        &home.local.join("docs/note-1.txt"),
        document("docs/note-1.txt"),
    )?;
    fs::remove_file(home.local.join("docs/note-2.txt"))?;
    write_file(
        &home.local.join("docs/note-3.txt"),
        document("docs/note-3.txt"),
    )?;
    let (mut waiting, mut trashed, mut folders) = (Vec::new(), 0, Vec::new());
    wait_for_the_cloud(
        TO_THE_CLOUD,
        "the three saves to wait for the rename of their folder",
        || {
            waiting = waiting_for_their_folder(&cli);
            trashed = trash_entries(ctx, &home)?;
            folders = cloud.listing()?.folders.into_keys().collect::<Vec<_>>();
            Ok(waiting.len() == 3 || trashed > 0 || folders.len() > 1)
        },
    )?;
    ensure!(
        folders == ["Docs"],
        "a save under the old name made a second folder in the cloud: {folders:?}"
    );
    ensure!(
        trashed == 0,
        "a save under the old name went to the trash of this device"
    );
    ensure!(
        waiting == ["note-1.txt", "note-2.txt", "note-3.txt"],
        "each save must wait for its folder with no try spent: {waiting:?}"
    );
    ensure!(
        stage_of(&cli, "big.bin").as_deref() == Some(constants::intent::STAGE_UPLOADING),
        "the upload of big.bin ended before the saves waited, so the run proves nothing"
    );

    let started = Instant::now();
    cli.config_set("resourceLimits", FAST)?;
    let expected_files = ["Docs/big.bin", "Docs/note-1.txt", "Docs/note-3.txt"];
    let mut after = crate::cloud::CloudListing::default();
    wait_for_the_cloud(
        UPLOAD_AND_RENAME,
        "each file one time under Docs in the cloud, note-2 gone, and Docs on this device",
        || {
            after = cloud.listing()?;
            Ok(
                after.files.keys().map(String::as_str).collect::<Vec<_>>() == expected_files
                    && names_in(&home.local).is_ok_and(|names| names == ["Docs"]),
            )
        },
    )?;
    measured(
        ctx,
        "the rest of a slow upload and the rename of its folder after it",
        started,
    );
    ctx.settle(UPLOAD_AND_RENAME)?;
    // The queue is empty now, so this listing is the end state.
    after = cloud.listing()?;

    ensure!(
        after.files.keys().map(String::as_str).collect::<Vec<_>>() == expected_files
            && after.unsyncable.is_empty(),
        "the cloud must hold each file one time under Docs, and not note-2: {:?}, not \
         syncable: {:?}",
        after.files.keys().collect::<Vec<_>>(),
        after.unsyncable
    );
    ensure!(
        after.folders.keys().map(String::as_str).collect::<Vec<_>>() == ["Docs"]
            && after.folders.get("Docs").cloned().flatten() == folder_id,
        "the cloud must hold the same folder under the name Docs and no other folder: {:?}",
        after.folders
    );
    let (was, is) = (
        before.files.get("docs/note-1.txt"),
        after.files.get("Docs/note-1.txt"),
    );
    ensure!(
        is.map(|entry| &entry.id) == was.map(|entry| &entry.id)
            && is.map(|entry| entry.modified) == was.map(|entry| entry.modified),
        "note-1.txt is not the object that it was: the save with no change was sent again"
    );
    ensure!(
        cloud.read("Docs/note-3.txt")?.as_deref() == Some(document("docs/note-3.txt").as_slice()),
        "the cloud holds other bytes for note-3.txt than this device wrote"
    );
    let expected_hash = vapor_providers::gdrive::md5_hex_of_bytes(&payload);
    ensure!(
        after.files["Docs/big.bin"].hash.as_deref() == Some(expected_hash.as_str()),
        "the cloud holds other bytes for big.bin than this device wrote"
    );
    let local_names = names_in(&home.local.join("Docs"))?;
    ensure!(
        local_names == ["big.bin", "note-1.txt", "note-3.txt"],
        "the folder on this device must hold each file one time, with no conflict copy and \
         no note-2.txt: {local_names:?}"
    );
    ensure!(
        file_holds(&home.local.join("Docs/big.bin"), &payload),
        "big.bin changed on this device"
    );
    crate::scenarios::structure::ensure_the_index_names_the_folder_one_way(
        &ctx.db_for(&home),
        "docs",
        "Docs",
        &local_names,
    )?;
    ensure!(
        trash_entries(ctx, &home)? == 0,
        "the rename put something in the trash of this device"
    );
    Ok(())
}

fn saves_around_a_cloud_rename_of_their_folder_stay_in_it(ctx: &mut Ctx) -> Result<(), Failure> {
    let (home, cloud, _) = signed_in_device(ctx)?;
    let here = home.local.join("docs");
    let notes = ["docs/note-1.txt", "docs/note-2.txt", "docs/note-3.txt"];
    for note in notes {
        write_file(&home.local.join(note), document(note))?;
    }
    ctx.settle(TO_THE_CLOUD)?;
    let mut before = crate::cloud::CloudListing::default();
    wait_for_the_cloud(TO_THE_CLOUD, "the three notes in the cloud folder", || {
        before = cloud.listing()?;
        Ok(before.files.keys().map(String::as_str).collect::<Vec<_>>() == notes)
    })?;
    ctx.settle(TO_THE_CLOUD)?;
    let folder_id = before.folders.get("docs").cloned().flatten();
    ensure!(
        folder_id.is_some(),
        "the cloud gives the folder no id to compare"
    );

    // The saves come first: with the rename first, its report could
    // rename the folder here in between, and a save under the old name
    // would be a folder that the user made. They wait to settle, so they
    // go up after the rename and, in most runs, before its report.
    write_file(&here.join("note-1.txt"), document("saved again"))?;
    write_file(&here.join("note-4.txt"), document("new"))?;
    fs::remove_file(here.join("note-2.txt"))?;
    let started = Instant::now();
    cloud.rename("docs", "papers")?;

    let expected = [
        "papers/note-1.txt",
        "papers/note-3.txt",
        "papers/note-4.txt",
    ];
    let mut after = crate::cloud::CloudListing::default();
    wait_for_the_cloud(
        TO_THE_CLOUD + FROM_THE_CLOUD,
        "each act of the user under the new name in the cloud, and the new name on this device",
        || {
            after = cloud.listing()?;
            Ok(
                after.files.keys().map(String::as_str).collect::<Vec<_>>() == expected
                    && cloud.read("papers/note-1.txt")?.as_deref()
                        == Some(document("saved again").as_slice())
                    && names_in(&home.local).is_ok_and(|names| names == ["papers"]),
            )
        },
    )?;
    measured(
        ctx,
        "saves around a cloud rename of their folder, to one folder on both sides",
        started,
    );
    ctx.settle(TO_THE_CLOUD)?;
    // The queue is empty now, so this listing is the end state.
    after = cloud.listing()?;

    ensure!(
        after.files.keys().map(String::as_str).collect::<Vec<_>>() == expected
            && after.unsyncable.is_empty(),
        "the cloud must hold each file one time under papers: {:?}, not syncable: {:?}",
        after.files.keys().collect::<Vec<_>>(),
        after.unsyncable
    );
    ensure!(
        after.folders.keys().map(String::as_str).collect::<Vec<_>>() == ["papers"]
            && after.folders.get("papers").cloned().flatten() == folder_id,
        "the cloud must hold the same folder under its new name and no other folder: {:?}",
        after.folders
    );
    for note in ["note-1.txt", "note-3.txt"] {
        ensure!(
            after
                .files
                .get(&format!("papers/{note}"))
                .map(|entry| &entry.id)
                == before
                    .files
                    .get(&format!("docs/{note}"))
                    .map(|entry| &entry.id),
            "{note} is not the object that it was before the rename"
        );
    }
    let local_names = names_in(&home.local.join("papers"))?;
    ensure!(
        local_names == ["note-1.txt", "note-3.txt", "note-4.txt"],
        "the folder on this device must hold each file one time: {local_names:?}"
    );
    ensure!(
        trash_entries(ctx, &home)? == 0,
        "the rename put something in the trash of this device"
    );
    let waited = fs::read_to_string(home.daemon_log())
        .is_ok_and(|log| log.contains("the work under it waits for news of the folder"));
    ctx.note(format!(
        "the saves met the rename before its report: {waited}"
    ));
    Ok(())
}

/// Starts a daemon whose stored access token is no token, and proves
/// that it syncs: only a refresh gives it one that Google takes.
fn syncs_after_a_refresh(ctx: &mut Ctx, stored: &str, what: &str) -> Result<(), Failure> {
    let (home, cloud) = drive_profile(ctx)?;
    ctx.drive_sign_in(&home, stored)?;
    ensure!(
        ctx.stored_sign_in(&home).as_deref() == Some(stored),
        "the store of the sandbox does not hold the sign-in that was given"
    );
    start(ctx, &home)?;
    let mark = ctx.mark();
    write_file(&home.local.join("after-refresh.txt"), document(what))?;
    local_change_reaches_the_cloud(
        ctx,
        &cloud,
        &mark,
        "after-refresh.txt",
        Some(&document(what)),
        what,
    )?;
    ctx.settle(TO_THE_CLOUD)?;
    let status = ctx
        .cli_for(&home)
        .status()
        .ok_or_else(|| Failure::new("the daemon does not answer status"))?;
    ensure!(
        status
            .profiles
            .iter()
            .all(|profile| !profile.sign_in_required),
        "the profile asks the user for a sign-in, and a refresh was enough"
    );
    // A write of the refresh could undo a sign-out of that moment.
    ensure!(
        ctx.stored_sign_in(&home).as_deref() == Some(stored),
        "the refresh wrote into the store of the sandbox"
    );
    Ok(())
}

fn expired_access_token_is_refreshed(ctx: &mut Ctx) -> Result<(), Failure> {
    let stored = ctx.drive()?.sign_in()?.with_an_expired_access_token();
    syncs_after_a_refresh(ctx, &stored, "a new file after the token expired")
}

fn refused_access_token_is_refreshed(ctx: &mut Ctx) -> Result<(), Failure> {
    let stored = ctx
        .drive()?
        .sign_in()?
        .with_an_access_token_the_cloud_refuses();
    syncs_after_a_refresh(ctx, &stored, "a new file after Drive refused the token")
}

/// How long S148 watches an idle profile: eight checks of the root on
/// the short timer, and less than the long one.
const IDLE_WINDOW: Duration = Duration::from_secs(120);
/// How many of them the scenario tries, when the account is busy.
const IDLE_WINDOWS: usize = 3;
const _: () =
    assert!(IDLE_WINDOW.as_secs() * 2 < constants::engine::CLOUD_ROOT_CHECK_FALLBACK_SECONDS);

fn idle_profile_checks_its_root_through_the_feed(ctx: &mut Ctx) -> Result<(), Failure> {
    let (home, _, _) = signed_in_device(ctx)?;
    ctx.settle(TO_THE_CLOUD)?;
    // The check of the root at the start comes before the cursor of the
    // feed; the feed vouches for the root after the check that follows.
    std::thread::sleep(Duration::from_secs(
        constants::engine::ROOT_CHECK_INTERVAL_SECONDS + 5,
    ));
    // Other scenarios work in the same account, and the feed names what they do
    // too. A window in which it had much to tell shows little of an idle
    // profile, so another one follows.
    let least = IDLE_WINDOW.as_secs() / constants::engine::REMOTE_POLL_IDLE_SECONDS / 2;
    let log = home.daemon_log();
    for _ in 0..IDLE_WINDOWS {
        let before = requests_to_drive(&log)?.len();
        std::thread::sleep(IDLE_WINDOW);
        let requests = requests_to_drive(&log)?.split_off(before);
        let (idle_polls, lookups) = what_an_idle_profile_asks(&requests);
        let polls = requests.iter().filter(|(_, what)| what == POLL).count();
        ctx.note(format!(
            "measured: an idle profile in {}s: {} requests, {polls} polls of the feed, {idle_polls} of them with nothing left to read before, {} for files with nothing left to read",
            IDLE_WINDOW.as_secs(),
            requests.len(),
            lookups.len()
        ));
        ensure!(
            lookups.is_empty(),
            "an idle profile looked up files in Google Drive: {lookups:?}"
        );
        ensure!(
            polls as u64 >= least,
            "the feed was polled {polls} times in {}s",
            IDLE_WINDOW.as_secs()
        );
        if idle_polls as u64 >= least {
            return Ok(());
        }
    }
    Err(Failure::new(format!(
        "the changes feed of the account was never quiet for half of {}s, in {IDLE_WINDOWS} tries: run this scenario when nothing else works in the account",
        IDLE_WINDOW.as_secs()
    )))
}

/// A poll of the changes feed, and a look at a folder by its name.
const POLL: &str = "GET drive/v3/changes";
const LOOKUP: &str = "GET drive/v3/files";
/// A look at the root is one request for each folder on the way to it, the
/// folder of the run and the one of the scenario. They come one after the
/// other, within this time.
const REQUESTS_OF_ONE_LOOK: usize = 2;
const ONE_LOOK_MS: u64 = 1_000;
/// A new file on its way up.
const UPLOAD: &str = "POST upload/drive/v3/files";

/// How many polls of `requests` came at the cadence of an idle profile, and
/// when it looked up files between two such polls. While a page of the feed is
/// left to read, the next poll comes at once. The feed says nothing sure about
/// the cloud root then, so a look at the root is right. Such a look is one
/// request for each folder on the way, and a page of the feed can come between
/// two of them: the rest of it belongs to the time in which it began.
fn what_an_idle_profile_asks(requests: &[(u64, String)]) -> (usize, Vec<u64>) {
    let (mut idle_polls, mut lookups) = (0, Vec::new());
    let (mut last_poll, mut since) = (None, Vec::new());
    // When the last request of a look came that a page of the feed cut in two.
    let mut cut: Option<u64> = None;
    for (at, what) in requests {
        if what == LOOKUP {
            let is_the_rest = cut
                .take()
                .is_some_and(|began| at.saturating_sub(began) < ONE_LOOK_MS);
            if !is_the_rest {
                since.push(*at);
            }
        } else if what == POLL {
            let had_nothing_left = last_poll.map(|last| {
                at.saturating_sub(last) >= constants::engine::REMOTE_POLL_IDLE_SECONDS * 1_000
            });
            // The first poll does not say what the feed held before it.
            if had_nothing_left == Some(true) {
                idle_polls += 1;
                cut = None;
                lookups.append(&mut since);
            } else if since.len() % REQUESTS_OF_ONE_LOOK != 0 {
                cut = since.last().copied();
            }
            since.clear();
            last_poll = Some(*at);
        }
    }
    // No poll says yet what the feed held at the end.
    (idle_polls, lookups)
}

/// The question of the provider for the versions of a file.
const LIST_OF_VERSIONS: &str = "GET drive/v3/files/{id}/revisions";
/// How long after its last save a check that waits has asked for the last time.
/// The feed names the save, and the check asks one time, 60 seconds after that.
const A_CHECK_ONLY_WAITS_AFTER: Duration = Duration::from_secs(150);

fn idle_while_a_check_of_a_save_waits(ctx: &mut Ctx) -> Result<(), Failure> {
    const FILES: usize = 12;
    const ROUNDS: usize = 3;
    /// A dozen polls of the feed.
    const WINDOW: Duration = Duration::from_secs(60);

    let (home, cloud, mut daemon) = signed_in_device(ctx)?;
    let db = ctx.db_for(&home);
    // Only a check that waits has the field `late`.
    let checks = || {
        db.scalar_i64(
            "SELECT COUNT(*) FROM state_entries \
             WHERE key LIKE 'provider.follow_up.%' AND value LIKE '{\"replacedCheck\":{%' \
             AND value LIKE '%\"late\":{%'",
        )
        .unwrap_or(0)
    };
    let saves = |round: usize| -> BTreeMap<String, Vec<u8>> {
        (0..FILES)
            .map(|index| {
                let name = format!("save-{index:02}.txt");
                let text = document(&format!("save {round} of {name}"));
                (name, text)
            })
            .collect()
    };
    let write_all = |round: usize| -> Result<(), Failure> {
        saves(round)
            .iter()
            .try_for_each(|(name, text)| write_file(&home.local.join(name), text))
    };
    write_all(0)?;
    wait_for_the_cloud(TO_THE_CLOUD, "the files in the cloud", || {
        Ok(cloud.listing()?.files.len() == FILES)
    })?;
    ctx.settle(FROM_THE_CLOUD)?;

    // A check waits only for an upload that the kill cut off before Drive made it.
    // That is chance, so there are many uploads, and more than one round. The stage
    // is the right moment: the engine has the upload on record when it begins.
    let mut round = 0;
    loop {
        round += 1;
        ensure!(
            round <= ROUNDS,
            "after {ROUNDS} kills no check of a lost upload waited, so this run proves nothing"
        );
        write_all(round)?;
        ctx.wait_until(TO_THE_CLOUD, "an upload to be on its way", || {
            is_uploading(ctx, &home, ".txt")
        })?;
        ctx.kill_daemon(daemon)?;
        daemon = start(ctx, &home)?;
        ctx.settle(LARGE_UPLOAD)?;
        std::thread::sleep(A_CHECK_ONLY_WAITS_AFTER);
        if checks() > 0 {
            break;
        }
    }

    let log = home.daemon_log();
    let before = requests_to_drive(&log)?.len();
    let waited_from = checks();
    std::thread::sleep(WINDOW);
    let waited_to = checks();
    let requests = requests_to_drive(&log)?.split_off(before);
    let (idle_polls, lookups) = what_an_idle_profile_asks(&requests);
    let of_versions = requests
        .iter()
        .filter(|(_, what)| what == LIST_OF_VERSIONS)
        .count();
    ctx.note(format!(
        "measured: {}s with {waited_from} checks that wait: {} requests, {idle_polls} polls of the feed, {of_versions} for the versions of a file",
        WINDOW.as_secs(),
        requests.len()
    ));
    ensure!(
        waited_to > 0,
        "the last check ended while the scenario looked, so this run proves nothing"
    );
    ensure!(
        idle_polls > 0,
        "no poll of the feed came in {}s",
        WINDOW.as_secs()
    );
    ensure!(
        of_versions == 0 && lookups.is_empty(),
        "a check that waits asked Google Drive: {of_versions} requests for the versions of a \
         file, and lookups at {lookups:?}"
    );

    let expected = saves(round);
    let listing = cloud.listing()?;
    ensure!(
        listing.files.keys().eq(expected.keys()),
        "the cloud holds other files than the ones that were saved: {:?}",
        listing.files.keys().collect::<Vec<_>>()
    );
    for (name, text) in &expected {
        ensure!(
            cloud.read(name)?.as_ref() == Some(text) && file_holds(&home.local.join(name), text),
            "{name} does not hold the last save on both sides"
        );
    }
    Ok(())
}

/// How many times the daemon checked its cloud root because the
/// changes feed reported a change of it, from its log.
fn root_reports(log: &Path) -> Result<usize, Failure> {
    Ok(fs::read_to_string(log)?
        .lines()
        .filter(|line| line.contains("The changes feed reported a change of the cloud root"))
        .count())
}

/// Each request that the daemon sent to Google Drive, in order, from its log:
/// the time in milliseconds, then the method and the endpoint.
fn requests_to_drive(log: &Path) -> Result<Vec<(u64, String)>, Failure> {
    Ok(fs::read_to_string(log)?
        .lines()
        .filter(|line| line.contains("Sending a request to Google Drive"))
        .filter_map(|line| {
            let field = |key: &str| line.split(' ').find_map(|word| word.strip_prefix(key));
            let at = line.split(' ').next()?.parse().ok()?;
            Some((at, format!("{} {}", field("method=")?, field("endpoint=")?)))
        })
        .collect())
}

fn cloud_folder_moved_holds_the_profile(ctx: &mut Ctx) -> Result<(), Failure> {
    use crate::scenarios::modes::open_decisions;

    let (home, cloud, _) = signed_in_device(ctx)?;
    let mark = ctx.mark();
    write_file(&home.local.join("kept.txt"), document("kept"))?;
    local_change_reaches_the_cloud(
        ctx,
        &cloud,
        &mark,
        "kept.txt",
        Some(&document("kept")),
        "a new file",
    )?;
    ctx.settle(TO_THE_CLOUD)?;

    // The other device acts on the folder of the run, which holds the
    // cloud folder of this profile.
    let drive = ctx.drive()?;
    let cloud_root = home.cloud.to_string_lossy().into_owned();
    let root = home
        .cloud
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .ok_or_else(|| Failure::new("the cloud folder has no name"))?;
    let run_folder = drive.cloud_side(
        &format!("/{}", drive.folder()),
        &ctx.sandbox.root.join("run-folder-side"),
    )?;
    let elsewhere = format!("{root}-elsewhere");
    drive.cloud_side(
        &format!("/{}/{elsewhere}", drive.folder()),
        &ctx.sandbox.root.join("elsewhere-side"),
    )?;
    let cli = ctx.cli_for(&home);
    let log = home.daemon_log();
    let keeps_its_file = |what: &str| {
        ensure!(
            home.local.join("kept.txt").is_file(),
            "{what}: a file left this device"
        );
        Ok::<(), Failure>(())
    };
    // The check of the root after a start or a hold has the feed vouch
    // for the root. From then on the feed alone finds a change of the
    // root before the long timer.
    let feed_vouches = || {
        std::thread::sleep(Duration::from_secs(
            2 * constants::engine::ROOT_CHECK_INTERVAL_SECONDS,
        ));
        root_reports(&log)
    };
    let reported = |what: &str, before: usize| {
        ensure!(
            root_reports(&log)? > before,
            "{what}: the hold came from the check on its timer, and not from the changes feed"
        );
        Ok::<(), Failure>(())
    };

    for (what, away) in [
        ("a rename", format!("{root}-renamed")),
        ("a move", format!("{elsewhere}/{root}")),
    ] {
        let reports = feed_vouches()?;
        let started = Instant::now();
        run_folder.rename(&root, &away)?;
        wait_open_decision(&cli, "root-missing", FROM_THE_CLOUD)?;
        measured(
            ctx,
            &format!("{what} of the cloud folder, to the hold"),
            started,
        );
        reported(what, reports)?;
        keeps_its_file(what)?;

        // The folder is put back: the hold and the question go.
        run_folder.rename(&away, &root)?;
        cli.wait_run_state(constants::run_state::RUNNING, FROM_THE_CLOUD)?;
        let open = open_decisions(&cli)?;
        ensure!(
            open.is_empty(),
            "{what}: the question stays once the folder is back: {open:?}"
        );
        keeps_its_file(what)?;
    }

    let reports = feed_vouches()?;
    let started = Instant::now();
    run_folder.remove(&root)?;
    let decision = wait_open_decision(&cli, "root-missing", FROM_THE_CLOUD)?;
    measured(ctx, "the cloud folder in the trash, to the hold", started);
    reported("the trash", reports)?;
    keeps_its_file("the trash")?;

    let id = decision["id"].as_i64().unwrap_or_default().to_string();
    cli.ok(&["decisions", "resolve", &id, "--choose", "recreate"])?;
    cli.wait_run_state(constants::run_state::RUNNING, FROM_THE_CLOUD)?;
    // The other device works in the new folder from now on, and so does
    // the comparison at the end.
    cloud.take_the_root(&cloud_root)?;
    wait_for_the_cloud(FROM_THE_CLOUD, "kept.txt in the new cloud folder", || {
        Ok(cloud.read("kept.txt")?.as_deref() == Some(document("kept").as_slice()))
    })?;
    ctx.settle(TO_THE_CLOUD)?;
    ctx.allow_warning("Sync root is missing");
    ctx.allow_warning("cloud root");
    Ok(())
}

fn nested_profile_held_before_it_runs(ctx: &mut Ctx) -> Result<(), Failure> {
    let primary = ctx.primary.clone();
    let (home, cloud) = ctx.drive_home(&primary)?;
    let outer = home.cloud.to_string_lossy().into_owned();
    let inner = format!("{outer}/inner");
    let profiles = serde_json::json!([
        {
            "id": "outer",
            "provider": constants::provider::GDRIVE,
            "localRoot": home.local.to_string_lossy(),
            "cloudRoot": outer,
        },
        {
            "id": "inner",
            "provider": constants::provider::GDRIVE,
            "localRoot": home.local.to_string_lossy(),
            "cloudRoot": inner,
        },
    ]);
    let cli = ctx.cli_for(&home);
    cli.config_set("profiles", &profiles.to_string())?;
    cli.config_set(
        "resourceLimits",
        &format!(
            "{{\"concurrentTransfers\": {}}}",
            crate::scenario::SANDBOX_CONCURRENT_TRANSFERS
        ),
    )?;
    let sign_in = ctx.drive()?.sign_in()?;
    for profile in ["outer", "inner"] {
        ctx.drive_sign_in_as(&home, Some(profile), &sign_in.document())?;
    }
    let outer_db = crate::db::StateDb::at(&home.profile_state_db("outer"));
    let held = || {
        cli.status().is_some_and(|status| {
            let run_of = |id: &str| {
                status
                    .profiles
                    .iter()
                    .find(|profile| profile.id == id)
                    .map(|profile| (profile.run.state.clone(), profile.run.reason.clone()))
            };
            run_of("outer").is_some_and(|(state, _)| state == constants::run_state::RUNNING)
                && run_of("inner").is_some_and(|(state, reason)| {
                    state == constants::run_state::ERROR && reason.contains("profile `outer`")
                })
        })
    };
    // A start of the daemon makes the cloud folder of the second profile
    // inside the one of the first, and the ids of the folders on the
    // way show it.
    let daemon = ctx.start_daemon_in(&home, ctx.paths.daemon_kind, false)?;
    let started = Instant::now();
    ctx.wait_until(
        FROM_THE_CLOUD,
        "the later profile to be held for the cloud folder of the first one",
        held,
    )?;
    measured(ctx, "start to the hold of the later profile", started);
    write_file(&home.local.join("before.txt"), document("before"))?;
    wait_for_the_cloud(TO_THE_CLOUD, "before.txt in the first cloud folder", || {
        Ok(cloud.read("before.txt")?.as_deref() == Some(document("before").as_slice()))
    })?;
    ctx.wait_until(
        TO_THE_CLOUD,
        "the queue of the first profile to drain",
        || outer_db.queue_drained(),
    )?;

    // A restart, with a file written while the daemon was stopped. The
    // later profile is held from what it recorded, before it looks at
    // its cloud folder: the take of a cloud folder logs that it is
    // ready, and no such line names the cloud folder of the later
    // profile after the restart.
    ctx.stop_daemon(daemon)?;
    write_file(&home.local.join("while-off.txt"), document("while off"))?;
    let log = home.daemon_log();
    let inner_ready = format!("cloud_root={inner}");
    let inner_takes = || {
        fs::read_to_string(&log).map_or(0, |text| {
            text.lines()
                .filter(|line| {
                    line.contains("Google Drive sync root is ready")
                        && line
                            .split_whitespace()
                            .any(|field| field == inner_ready.as_str())
                })
                .count()
        })
    };
    let takes_before = inner_takes();
    ensure!(
        takes_before > 0,
        "the first start did not take the cloud folder of the later profile"
    );
    ctx.start_daemon_in(&home, ctx.paths.daemon_kind, false)?;
    ctx.wait_until(STARTUP, "the later profile to be held again", held)?;
    wait_for_the_cloud(
        FROM_THE_CLOUD,
        "while-off.txt in the first cloud folder",
        || Ok(cloud.read("while-off.txt")?.as_deref() == Some(document("while off").as_slice())),
    )?;
    ctx.wait_until(
        TO_THE_CLOUD,
        "the queue of the first profile to drain",
        || outer_db.queue_drained(),
    )?;
    ensure!(
        inner_takes() == takes_before,
        "the held profile took its cloud folder after the restart"
    );
    let inner_side = ctx
        .drive()?
        .cloud_side(&inner, &ctx.sandbox.root.join("inner-side"))?;
    for name in ["before.txt", "while-off.txt"] {
        ensure!(
            inner_side.entry(name)?.is_none(),
            "{name} reached the cloud folder of the held profile"
        );
    }
    ctx.allow_warning("Holding a profile whose cloud folder holds, or is inside");
    Ok(())
}

fn take_of_a_missing_root_makes_no_folder(ctx: &mut Ctx) -> Result<(), Failure> {
    use crate::scenarios::modes::open_decisions;
    use crate::scenarios::resilience::wait_open_decision;

    let (home, cloud, _) = signed_in_device(ctx)?;
    let mark = ctx.mark();
    write_file(&home.local.join("kept.txt"), document("kept"))?;
    local_change_reaches_the_cloud(
        ctx,
        &cloud,
        &mark,
        "kept.txt",
        Some(&document("kept")),
        "a new file",
    )?;
    ctx.settle(TO_THE_CLOUD)?;

    let drive = ctx.drive()?;
    let cloud_root = home.cloud.to_string_lossy().into_owned();
    let root = home
        .cloud
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .ok_or_else(|| Failure::new("the cloud folder has no name"))?;
    let run_folder = drive.cloud_side(
        &format!("/{}", drive.folder()),
        &ctx.sandbox.root.join("run-folder-side"),
    )?;
    let cli = ctx.cli_for(&home);

    // The folder goes away: the profile waits and asks.
    let away = format!("{root}-away");
    run_folder.rename(&root, &away)?;
    let decision = wait_open_decision(&cli, "root-missing", FROM_THE_CLOUD)?;
    ensure!(
        decision["evidence"]["side"] == "cloud",
        "wrong side: {decision}"
    );
    ensure!(
        home.local.join("kept.txt").is_file(),
        "a file left this device while the cloud folder was away"
    );

    // A take of the path, as the daemon takes the root that it
    // adopted, finds no folder and makes none.
    ensure!(
        !run_folder.takes_without_making(&cloud_root)?,
        "a take found a folder at the path of the cloud folder that went away"
    );
    ensure!(
        run_folder.entry(&root)?.is_none(),
        "a take made a folder where the adopted cloud folder was"
    );

    // The folder is put back: the daemon takes it again, and the hold
    // and the question go.
    run_folder.rename(&away, &root)?;
    cli.wait_run_state(constants::run_state::RUNNING, FROM_THE_CLOUD)?;
    let open = open_decisions(&cli)?;
    ensure!(
        open.is_empty(),
        "the question stays once the folder is back: {open:?}"
    );
    ensure!(
        run_folder.takes_without_making(&cloud_root)?,
        "a take does not find the folder that is back"
    );
    ctx.settle(TO_THE_CLOUD)?;
    ctx.allow_warning("Sync root is missing");
    ctx.allow_warning("cloud root");
    Ok(())
}

fn folder_moved_in_arrives_whole(ctx: &mut Ctx) -> Result<(), Failure> {
    const FILES: [(&str, &str); 3] = [
        ("Trip/a.txt", "a"),
        ("Trip/b.txt", "b"),
        ("Trip/Day1/c.txt", "c"),
    ];
    let (home, _) = drive_profile(ctx)?;
    let drive = ctx.drive()?;
    let synced = home
        .cloud
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .ok_or_else(|| Failure::new("the cloud folder of the scenario has no name"))?;
    // The other device works in the folder of the run, which holds the
    // synced folder and a folder next to it.
    let run_folder = drive.cloud_side(
        &format!("/{}", drive.folder()),
        &ctx.sandbox.root.join("run-folder-side"),
    )?;
    let outside = format!("{synced}-outside");
    // Made before the first start of the daemon: its feed starts after
    // these entries, so it never saw the folder outside. The folder is
    // young when it moves in.
    for (path, label) in FILES {
        run_folder.write(&format!("{outside}/{path}"), &document(label))?;
    }

    let sign_in = drive.sign_in()?;
    ctx.drive_sign_in(&home, &sign_in.document())?;
    start(ctx, &home)?;
    ctx.settle(FROM_THE_CLOUD)?;

    let started = Instant::now();
    run_folder.rename(&format!("{outside}/Trip"), &format!("{synced}/Trip"))?;
    ctx.wait_until(
        FROM_THE_CLOUD,
        "every file of the folder that moved in, on this device",
        || {
            FILES
                .iter()
                .all(|(path, label)| file_holds(&home.local.join(path), &document(label)))
        },
    )?;
    measured(ctx, "a folder moved in from outside", started);
    ctx.settle(FROM_THE_CLOUD)?;
    ensure!(
        trash_entries(ctx, &home)? == 0,
        "a folder that moved in left something in the trash of this device"
    );
    Ok(())
}

fn file_over_synced_folder_with_and_without_a_new_cloud_file(ctx: &mut Ctx) -> Result<(), Failure> {
    const FOLDERS: [&str; 2] = ["Plain", "Top"];
    let (home, cloud, _) = signed_in_device(ctx)?;
    // Each folder holds a file that this device sent up and a file that
    // came down, so the index holds both kinds of row for it.
    for folder in FOLDERS {
        let here = format!("{folder}/here.txt");
        write_file(&home.local.join(folder).join("here.txt"), document(&here))?;
    }
    ctx.settle(TO_THE_CLOUD)?;
    wait_for_the_cloud(
        TO_THE_CLOUD,
        "the files of this device in the cloud",
        || {
            let listing = cloud.listing()?;
            Ok(FOLDERS
                .iter()
                .all(|folder| listing.files.contains_key(&format!("{folder}/here.txt"))))
        },
    )?;
    for folder in FOLDERS {
        let there = format!("{folder}/there.txt");
        cloud.write(&there, &document(&there))?;
    }
    ctx.wait_until(
        FROM_THE_CLOUD,
        "the files of the other device on this device",
        || {
            FOLDERS.iter().all(|folder| {
                file_holds(
                    &home.local.join(folder).join("there.txt"),
                    &document(&format!("{folder}/there.txt")),
                )
            })
        },
    )?;
    ctx.settle(FROM_THE_CLOUD)?;

    // Vapor is paused, so both changes are in its hands before it syncs
    // either: another device puts a file in one cloud folder, and this
    // device replaces both folders with files.
    ctx.cli().pause()?;
    cloud.write("Top/new.txt", &document("Top/new.txt"))?;
    for folder in FOLDERS {
        fs::remove_dir_all(home.local.join(folder))?;
        write_file(&home.local.join(folder), document(folder))?;
    }
    let local = home.local.clone();
    wait::hold_for(
        Duration::from_secs(5),
        "a paused Vapor leaves the files of this device as they are",
        || FOLDERS.iter().all(|folder| local.join(folder).is_file()),
    )?;
    let started = Instant::now();
    ctx.cli().resume()?;

    let cli = ctx.cli();
    let named = home.local.join("Top").join("new.txt").display().to_string();
    let mut found = None;
    ctx.wait_until(
        FROM_THE_CLOUD,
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
    wait_for_the_cloud(
        TO_THE_CLOUD,
        "the file of this device in the place of the cloud folder Plain",
        || {
            let listing = cloud.listing()?;
            Ok(!listing.folders.contains_key("Plain")
                && !listing.files.keys().any(|path| path.starts_with("Plain/"))
                && listing.files.contains_key("Plain"))
        },
    )?;
    measured(ctx, "a synced folder replaced with a file", started);
    // Nothing waits on the question.
    ctx.settle(TO_THE_CLOUD)?;

    let decisions = cli.json(&["decisions", "list", "--json"])?;
    let open = decisions["decisions"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|decision| decision["choice"].is_null())
        .count();
    ensure!(open == 1, "one question, asked one time: {decisions}");
    ensure!(
        cloud.read("Plain")?.as_deref() == Some(document("Plain").as_slice()),
        "the cloud does not hold the file of this device in the place of the folder Plain"
    );
    let after = cloud.listing()?;
    ensure!(
        !after.files.contains_key("Top")
            && ["Top/here.txt", "Top/there.txt", "Top/new.txt"]
                .iter()
                .all(|path| after.files.contains_key(*path)),
        "the cloud folder Top does not keep what it held, or the file of this device went up: {:?}",
        after.files.keys().collect::<Vec<_>>()
    );
    ensure!(
        file_holds(&home.local.join("Top"), &document("Top"))
            && file_holds(&home.local.join("Plain"), &document("Plain")),
        "this device does not keep the files that took the names of the folders"
    );
    ensure!(
        trash_entries(ctx, &home)? == 0,
        "a file over a synced folder put something in the trash of this device"
    );
    ctx.allow_warning("type mismatch");
    // The two sides differ at Top until the user answers.
    ctx.oracle_ignore("/Top");
    Ok(())
}

fn cloud_only_files_decision(ctx: &mut Ctx) -> Result<(), Failure> {
    ctx.allow_warning("holds files in the cloud that do not sync");
    let (home, cloud, _) = signed_in_device(ctx)?;
    let mark = ctx.mark();
    write_file(&home.local.join("plans/a.txt"), document("synced"))?;
    local_change_reaches_the_cloud(
        ctx,
        &cloud,
        &mark,
        "plans/a.txt",
        Some(&document("synced")),
        "a file in a folder",
    )?;
    ctx.settle(TO_THE_CLOUD)?;
    let drive = ctx.drive()?;
    let plans_path = format!("{}/plans", home.cloud.to_string_lossy());
    let plans_id = drive
        .folder_id(&plans_path)?
        .ok_or_else(|| Failure::new("the cloud has no folder plans"))?;
    let doc = drive.make_google_doc(&plans_id, "Plan")?;
    ctx.settle(TO_THE_CLOUD)?;

    let cli = ctx.cli_for(&home);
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
    let started = Instant::now();
    fs::remove_dir_all(home.local.join("plans"))?;
    wait_for_the_cloud(
        TO_THE_CLOUD,
        "a cloud-only-files decision for the removed folder",
        || Ok(open_questions().is_some_and(|open| open.len() == 1)),
    )?;
    measured(ctx, "removal to question", started);
    let question = open_questions()
        .and_then(|open| open.into_iter().next())
        .ok_or_else(|| Failure::new("no question"))?;
    ensure!(
        question["question"]
            .as_str()
            .is_some_and(|text| text.contains("\"Plan\"")),
        "the question names the file: {question}"
    );
    ensure!(
        cloud.read("plans/a.txt")?.is_none(),
        "the synced file left the cloud"
    );
    let state = drive
        .object_state(&doc)?
        .ok_or_else(|| Failure::new("the document is gone"))?;
    ensure!(
        !state.trashed && state.parents.contains(&plans_id),
        "the document stays in its folder: {state:?}"
    );
    ctx.wait_exists(&home.local.join("plans"), TO_THE_CLOUD)?;
    ensure!(
        fs::read_dir(home.local.join("plans"))?.next().is_none(),
        "the folder is back here, empty"
    );

    let id = question["id"].to_string();
    let started = Instant::now();
    cli.ok(&["decisions", "resolve", &id, "--choose", "remove"])?;
    wait_for_the_cloud(TO_THE_CLOUD, "the document in the trash", || {
        Ok(drive.object_state(&doc)?.is_some_and(|state| state.trashed))
    })?;
    wait_for_the_cloud(TO_THE_CLOUD, "the folder to leave the cloud", || {
        Ok(drive.folder_id(&plans_path)?.is_none())
    })?;
    ctx.wait_absent(&home.local.join("plans"), TO_THE_CLOUD)?;
    measured(ctx, "answer to both sides", started);
    ensure!(
        open_questions().is_some_and(|open| open.is_empty()),
        "no question is open: a document that changed would have one"
    );
    ctx.settle(TO_THE_CLOUD)?;
    Ok(())
}

fn cloud_only_files_under_a_file(ctx: &mut Ctx) -> Result<(), Failure> {
    use crate::scenarios::modes::open_decisions;

    ctx.allow_warning("holds files in the cloud that do not sync");
    ctx.allow_warning("type mismatch");
    let (home, cloud, _) = signed_in_device(ctx)?;
    let drive = ctx.drive()?;
    let mut documents = Vec::new();
    for folder in ["Remove", "Keep", "Gone"] {
        let mark = ctx.mark();
        let name = format!("{folder}/plans/a.txt");
        write_file(&home.local.join(&name), document(&name))?;
        local_change_reaches_the_cloud(
            ctx,
            &cloud,
            &mark,
            &name,
            Some(&document(&name)),
            "a file in a folder",
        )?;
        let plans = drive
            .folder_id(&format!("{}/{folder}/plans", home.cloud.to_string_lossy()))?
            .ok_or_else(|| Failure::new(format!("the cloud has no folder {folder}/plans")))?;
        documents.push(drive.make_google_doc(&plans, "Plan")?);
    }
    ctx.settle(TO_THE_CLOUD)?;

    let cli = ctx.cli_for(&home);
    let open = |kind: &str, path: &str| -> Result<Vec<serde_json::Value>, Failure> {
        let path = home.local.join(path).display().to_string();
        let mut open = open_decisions(&cli)?;
        open.retain(|decision| decision["kind"] == kind && decision["path"] == path.as_str());
        Ok(open)
    };
    for (folder, choice, doc) in [
        ("Remove", "remove", &documents[0]),
        ("Keep", "keep", &documents[1]),
        ("Gone", "no answer", &documents[2]),
    ] {
        let here = home.local.join(folder);
        fs::remove_dir_all(&here)?;
        write_file(&here, document("a file now"))?;
        let plans = format!("{folder}/plans");
        wait_for_the_cloud(TO_THE_CLOUD, "a question about the document", || {
            Ok(open("cloud-only-files", &plans)?.len() == 1)
        })?;
        // A removal that lists the folder again and again never settles.
        ctx.settle(TO_THE_CLOUD)?;
        ensure!(
            open("type-mismatch", folder)?.is_empty(),
            "{folder}: one question at a time"
        );
        let question = open("cloud-only-files", &plans)?.remove(0);
        let started = Instant::now();
        if folder == "Gone" {
            // The user does it in Google Drive. The next scan finds it.
            drive.trash(doc)?;
            cli.reconcile()?;
        } else {
            let id = question["id"].to_string();
            cli.ok(&["decisions", "resolve", &id, "--choose", choice])?;
        }
        if folder != "Keep" {
            wait_for_the_cloud(TO_THE_CLOUD, "the file in the place of the folder", || {
                Ok(cloud.read(folder)?.as_deref() == Some(document("a file now").as_slice()))
            })?;
            ensure!(
                drive.object_state(doc)?.is_some_and(|state| state.trashed),
                "the document is in the trash of Google Drive"
            );
        } else {
            wait_for_the_cloud(TO_THE_CLOUD, "the question about the file", || {
                Ok(open("type-mismatch", folder)?.len() == 1)
            })?;
            ensure!(
                drive.object_state(doc)?.is_some_and(|state| !state.trashed),
                "the document stays"
            );
        }
        measured(ctx, &format!("{choice} to its end"), started);
        ensure!(
            open("cloud-only-files", &plans)?.is_empty(),
            "{folder}: the question ended"
        );
        ensure!(
            fs::read(&here)? == document("a file now"),
            "{folder}: the file here stays as it is"
        );
        ctx.settle(TO_THE_CLOUD)?;
    }
    // The two sides differ at Keep until the user answers.
    ctx.oracle_ignore("/Keep");
    Ok(())
}

fn cloud_root_made_twice_is_merged(ctx: &mut Ctx) -> Result<(), Failure> {
    use crate::scenarios::modes::open_decisions;

    const HELD: &str = "holding the profile while the provider merges it into the first one";
    const ENDED: &str = "The merge of the two cloud folders of the cloud root ended";

    let (home, _) = drive_profile(ctx)?;
    let drive = ctx.drive()?;
    let cloud_root = home.cloud.to_string_lossy().into_owned();
    let root = home
        .cloud
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .ok_or_else(|| Failure::new("the cloud folder has no name"))?;
    let run_path = format!("/{}", drive.folder());
    let run_folder = drive.cloud_side(&run_path, &ctx.sandbox.root.join("run-folder-side"))?;
    let run_folder_id = drive
        .folder_id(&run_path)?
        .ok_or_else(|| Failure::new("the folder of the run has no id"))?;
    // The harness made the cloud folder of the scenario. It goes, so
    // that the daemon makes the cloud root itself at its first contact.
    // Its time stays: a moment before the folder of the daemon.
    let a_moment_before = drive
        .folder_id(&cloud_root)?
        .map(|id| drive.object_state(&id))
        .transpose()?
        .flatten()
        .map(|state| state.created_time)
        .filter(|time| !time.is_empty())
        .ok_or_else(|| Failure::new("the cloud folder of the scenario has no time"))?;
    run_folder.remove(&root)?;

    write_file(&home.local.join("mine.txt"), document("mine"))?;
    write_file(&home.local.join("notes/inner.txt"), document("inner"))?;
    write_file(&home.local.join("both.txt"), document("both"))?;
    let sign_in = drive.sign_in()?;
    ctx.drive_sign_in(&home, &sign_in.document())?;
    start(ctx, &home)?;
    let own = drive
        .folder_id(&cloud_root)?
        .ok_or_else(|| Failure::new("the daemon made no cloud folder at its first contact"))?;
    let started = Instant::now();
    wait_for_the_cloud(
        TO_THE_CLOUD,
        "the files of this device in the cloud folder that it made",
        || {
            let children = drive.children(&own)?;
            let Some(notes) = children.iter().find(|child| child.folder) else {
                return Ok(false);
            };
            Ok(children.len() == 3 && drive.children(&notes.id)?.len() == 1)
        },
    )?;
    measured(ctx, "a new cloud root filled", started);

    // The other device made the same folder in the same moment, and
    // Drive made its folder first: it carries an earlier time. It holds
    // a file of its own, and the file that both sent.
    let first = drive.make_folder_of_another_device(&run_folder_id, &root, &a_moment_before)?;
    let other =
        Arc::new(drive.cloud_side(&cloud_root, &ctx.sandbox.root.join("first-folder-side"))?);
    ensure!(
        drive.folder_id(&cloud_root)?.as_deref() == Some(first.as_str()),
        "the path of the cloud folder does not name the folder that Drive made first"
    );
    other.write("theirs.txt", &document("theirs"))?;
    other.write("both.txt", &document("both"))?;

    let started = Instant::now();
    let log = home.daemon_log();
    ctx.wait_until(
        TWO_ROOTS_MERGED,
        "the hold for the merge, in the daemon log",
        || crate::logs::last_line_containing(&log, HELD).is_some(),
    )?;
    ctx.wait_until(
        TWO_ROOTS_MERGED,
        "the end of the merge, in the daemon log",
        || crate::logs::last_line_containing(&log, ENDED).is_some(),
    )?;
    let cli = ctx.cli_for(&home);
    cli.wait_run_state(constants::run_state::RUNNING, FROM_THE_CLOUD)?;
    ctx.wait_until(
        FROM_THE_CLOUD,
        "the file of the other device on this device",
        || file_holds(&home.local.join("theirs.txt"), &document("theirs")),
    )?;
    measured(ctx, "two cloud roots of one path merged", started);
    ctx.settle(FROM_THE_CLOUD)?;

    ensure!(
        drive.folder_id(&cloud_root)?.as_deref() == Some(first.as_str()),
        "the path of the cloud folder names another folder than the one that Drive made first"
    );
    ensure!(
        drive.object_state(&own)?.is_some_and(|state| state.trashed),
        "the cloud folder that this device made later is not in the trash of Google Drive"
    );
    let mut names: Vec<String> = drive
        .children(&first)?
        .into_iter()
        .map(|child| child.name)
        .collect();
    names.sort();
    ensure!(
        names == ["both.txt", "mine.txt", "notes", "theirs.txt"],
        "the folder that Drive made first holds {names:?}"
    );
    let open = open_decisions(&cli)?;
    ensure!(open.is_empty(), "the merge left a question: {open:?}");
    ensure!(
        trash_entries(ctx, &home)? == 0,
        "the merge put something in the trash of this device"
    );
    for (path, label) in [
        ("mine.txt", "mine"),
        ("notes/inner.txt", "inner"),
        ("both.txt", "both"),
    ] {
        ensure!(
            file_holds(&home.local.join(path), &document(label)),
            "{path} changed on this device"
        );
    }
    // The oracle compares the device with the folder that it syncs now.
    ctx.replace_cloud_side(&home, other);
    Ok(())
}

fn each_synced_file_has_a_row(ctx: &mut Ctx) -> Result<(), Failure> {
    use constants::timeline::{
        ACTION_ADDED, ACTION_MOVED, ACTION_REMOVED, DIRECTION_DOWN, DIRECTION_UP, KIND_FILE,
    };
    const SAVES: usize = 12;
    const ROUNDS: usize = 5;

    let (home, cloud, daemon) = signed_in_device(ctx)?;
    ctx.settle(TO_THE_CLOUD)?;
    let cli = ctx.cli_for(&home);
    let wait_row = |message: &str, action: &str| {
        wait::wait_until(
            FROM_THE_CLOUD,
            &format!("the timeline to have the row '{message}'"),
            || {
                timeline_of(&cli, KIND_FILE).is_ok_and(|rows| {
                    rows.iter().any(|row| {
                        row["message"] == message
                            && row["direction"] == DIRECTION_DOWN
                            && row["action"] == action
                    })
                })
            },
        )
    };
    cloud.write("from-cloud.txt", &document("born in the cloud"))?;
    wait_row("downloaded from-cloud.txt", ACTION_ADDED)?;
    cloud.rename("from-cloud.txt", "renamed.txt")?;
    wait_row(
        "renamed from-cloud.txt to renamed.txt on this device",
        ACTION_MOVED,
    )?;
    cloud.remove("renamed.txt")?;
    wait_row(
        "removed renamed.txt from this device: it was deleted in the cloud",
        ACTION_REMOVED,
    )?;

    // The daemon stands still with uploads on their way: Drive takes a
    // file, and nobody reads its answer. Which upload is at that point
    // is chance, so there are many, and more than one round.
    let db = ctx.db_for(&home);
    let recorded = || -> BTreeSet<String> {
        db.rows("SELECT path_text FROM sync_index")
            .iter()
            .filter_map(|path| Some(Path::new(path).file_name()?.to_string_lossy().into_owned()))
            .collect()
    };
    let mut saved = BTreeSet::new();
    let mut lost = BTreeMap::new();
    let log = home.daemon_log();
    for round in 0..ROUNDS {
        let before = requests_to_drive(&log)?.len();
        for index in 0..SAVES {
            let name = format!("save-{round}-{index:02}.txt");
            write_file(&home.local.join(&name), document(&name))?;
            saved.insert(name);
        }
        // The stage of an upload begins with lookups, which nothing in the cloud
        // follows. The log says when a file goes out.
        ctx.wait_until(TO_THE_CLOUD, "an upload to go out", || {
            requests_to_drive(&log)
                .is_ok_and(|sent| sent.iter().skip(before).any(|(_, what)| what == UPLOAD))
        })?;
        ctx.daemon(daemon).signal(Signal::Stop)?;
        let known = recorded();
        let deadline = Instant::now() + SENT_REQUESTS_LAND;
        while lost.is_empty() && Instant::now() < deadline {
            lost = cloud.listing()?.files;
            lost.retain(|name, _| !known.contains(name));
        }
        if !lost.is_empty() {
            break;
        }
        ctx.daemon(daemon).signal(Signal::Cont)?;
        ctx.settle(TO_THE_CLOUD)?;
    }
    ensure!(
        !lost.is_empty(),
        "in {ROUNDS} rounds the daemon never stood still between an upload and its answer"
    );
    ctx.kill_daemon(daemon)?;
    let known = recorded();
    let open: Vec<String> = saved.difference(&known).cloned().collect();
    ctx.note(format!(
        "{} uploads were not recorded at the kill, and {} of them are in the cloud",
        open.len(),
        lost.len()
    ));

    start(ctx, &home)?;
    let rows = || -> Vec<String> {
        let mut paths: Vec<String> = timeline_of(&cli, KIND_FILE)
            .unwrap_or_default()
            .iter()
            .filter(|row| row["direction"] == DIRECTION_UP && row["action"] == ACTION_ADDED)
            .filter_map(|row| row["path"].as_str().map(str::to_string))
            .collect();
        paths.sort();
        paths
    };
    ctx.wait_until(
        TO_THE_CLOUD,
        "a row for each upload that the killed daemon did not record",
        || open.iter().all(|name| rows().contains(name)),
    )?;
    ctx.settle(TO_THE_CLOUD)?;
    let rows = rows();
    ensure!(
        rows == open,
        "the uploads that the killed daemon did not record are {open:?}, and the rows are of \
         {rows:?}"
    );
    let after = cloud.listing()?.files;
    for (name, sent) in &lost {
        ensure!(
            after.get(name) == Some(sent),
            "{name} went to the cloud a second time: {:?}, and {sent:?} before the kill",
            after.get(name)
        );
    }
    Ok(())
}

/// Signs in to Google Drive for no profile, or for a profile of another
/// provider that `arguments` names. The document goes on stdin alone,
/// and into the store of the sandbox, which holds no other sign-in.
fn sign_in_to_drive(ctx: &Ctx, home: &Home, arguments: &[&str]) -> Result<(), Failure> {
    let cli = ctx.cli_for(home);
    crate::secret_agent::ensure_in_use(&cli)?;
    let mut login = std::process::Command::new(&cli.bin);
    login
        .args(["auth", "login", "--provider", "gdrive", "--token", "-"])
        .args(arguments);
    home.apply_env(&mut login);
    let sign_in = format!("{}\n", ctx.drive()?.sign_in()?.document());
    let finished = crate::process::run_bounded(
        login,
        Some(sign_in.as_bytes()),
        crate::scenario::SIGN_IN_LIMIT,
        "vapor auth login --provider gdrive --token -",
    )?;
    ensure!(
        finished.status.success() && ctx.stored_names(home).len() == 1,
        "the sign-in must land in the store of the sandbox: {}",
        finished.stderr.trim()
    );
    Ok(())
}

/// S211.
fn cloud_folders_are_listed_before_a_profile_exists(ctx: &mut Ctx) -> Result<(), Failure> {
    use crate::scenarios::cli::refusal_code;
    use crate::scenarios::folders::{ONE_LETTER, TWO_LETTERS, contents_of};
    use serde_json::json;

    let primary = ctx.primary.clone();
    let (home, _) = ctx.drive_home(&primary)?;
    let drive = ctx.drive()?;
    let cloud_root = home.cloud.to_string_lossy().into_owned();
    let root = home
        .cloud
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .ok_or_else(|| Failure::new("the cloud folder has no name"))?;
    let run_path = format!("/{}", drive.folder());
    // The harness made the cloud folder of the profile. It goes, so that
    // the profile gets a new folder, which only the daemon makes.
    drive
        .cloud_side(&run_path, &ctx.sandbox.root.join("run-folder-side"))?
        .remove(&root)?;

    // The folders to choose from, in a folder of their own.
    let shelf = format!("{cloud_root}-shelf");
    let at = |name: &str| format!("{shelf}/{name}");
    drive.make_folder(&at("Photos/2024"))?;
    drive.make_folder(&at(ONE_LETTER))?;
    let shelf_id = drive
        .folder_id(&shelf)?
        .ok_or_else(|| Failure::new("the folder to choose from has no id"))?;
    const MADE: &str = "2026-01-02T03:04:05.000Z";
    for name in ["Twins", "Twins", "a/b"] {
        drive.make_folder_of_another_device(&shelf_id, name, MADE)?;
    }
    drive
        .cloud_side(&shelf, &ctx.sandbox.root.join("shelf-side"))?
        .write("notes.txt", b"notes")?;

    // The onboarding signs in first.
    let cli = ctx.cli_for(&home);
    sign_in_to_drive(ctx, &home, &[])?;
    // A look may write its lines in the log, and no other file.
    let logs = home.dir.join(constants::runtime::LOGS_DIRECTORY_NAME);
    let written = || -> Result<_, Failure> {
        let mut found = contents_of(&home.dir)?;
        found.retain(|path, _| !path.starts_with(&logs));
        Ok(found)
    };
    let before = written()?;

    // An argument can bring the accent in another Unicode form. The
    // list is of the folder that Drive has.
    let typed = cli.json(&[
        "folders",
        "list",
        "--provider",
        "gdrive",
        "--path",
        &at(TWO_LETTERS),
        "--json",
    ])?;
    ensure!(
        typed["path"] == at(ONE_LETTER),
        "a typed accent is the one of the folder in Drive: {typed}"
    );
    drive.make_folder_of_another_device(&shelf_id, TWO_LETTERS, MADE)?;

    let level = cli.json(&[
        "folders",
        "list",
        "--provider",
        "gdrive",
        "--path",
        &shelf,
        "--json",
    ])?;
    let row = |name: &str, path: Option<String>, same: usize| json!({ "name": name, "path": path, "sameName": same });
    let expected = json!({
        "provider": "gdrive",
        "path": shelf,
        "parent": run_path,
        "folders": [
            row("a/b", None, 1),
            row(TWO_LETTERS, Some(at(TWO_LETTERS)), 1),
            row(ONE_LETTER, Some(at(ONE_LETTER)), 1),
            row("Photos", Some(at("Photos")), 1),
            row("Twins", Some(at("Twins")), 2),
        ],
        "truncated": false,
    });
    ensure!(
        level == expected,
        "folders list must give each name of the level one time, with no file: {level}"
    );
    let ambiguous = cli.run(&[
        "folders",
        "list",
        "--provider",
        "gdrive",
        "--path",
        &at(ONE_LETTER),
        "--json",
    ])?;
    ensure!(
        refusal_code(&ambiguous)? == constants::folders::REFUSAL_TWO_NAMES,
        "a typed name that Drive has in two forms must be refused: {ambiguous:?}"
    );
    let exact = cli.json_given(
        &["folders", "list", "--stdin", "--json"],
        &json!({ "provider": "gdrive", "path": at(TWO_LETTERS) }),
    )?;
    ensure!(
        exact["path"] == at(TWO_LETTERS) && exact["folders"] == json!([]),
        "a path on stdin keeps its letters: {exact}"
    );

    ensure!(
        written()? == before,
        "a look at the folders wrote on this device"
    );
    let account = cli.json(&["auth", "account", "--json"])?;
    // The picture of the account stays on this device.
    let before = written()?;
    ensure!(
        account["profileId"] == constants::profile::DEFAULT_PROFILE_ID
            && account["provider"] == constants::provider::GDRIVE
            && account["email"]
                .as_str()
                .is_some_and(|email| email.contains('@'))
            && account["picture"]
                .as_str()
                .is_some_and(|picture| Path::new(picture).is_file()),
        "auth account must name the account of the sign-in with no profile (fields: {:?})",
        account
            .as_object()
            .map(|fields| fields.keys().collect::<Vec<_>>())
    );

    let local = home.local.to_string_lossy().into_owned();
    let checked = cli.json(&[
        "profiles",
        "check",
        "--provider",
        "gdrive",
        "--local",
        &local,
        "--cloud",
        &cloud_root,
        "--json",
    ])?;
    ensure!(
        checked["local"]["state"] == constants::folders::STATE_NEW
            && checked["cloud"]["state"] == constants::folders::STATE_NEW
            && checked["problems"] == json!([]),
        "profiles check must find two new folders and no problem: {checked}"
    );
    let photos = cli.json(&[
        "profiles",
        "check",
        "--provider",
        "gdrive",
        "--cloud",
        &at("Photos"),
        "--json",
    ])?;
    ensure!(
        photos["cloud"]["state"] == constants::folders::STATE_EXISTS,
        "profiles check must find the folder that Drive has: {photos}"
    );
    ensure!(
        written()? == before && !home.local.exists(),
        "a check of the folders wrote on this device"
    );
    ensure!(
        drive.folder_id(&cloud_root)?.is_none(),
        "a look at the folders made the cloud folder before the start"
    );

    // The start. The daemon is the harness's own, so `--auto-launch off`.
    let kind = ctx.paths.daemon_kind;
    ctx.start_daemon_in(&home, kind, false)?;
    cli.wait_run_state(
        constants::run_state::UNCONFIGURED,
        crate::scenario::STARTUP_TIMEOUT,
    )?;
    let started = cli.json(&[
        "init",
        "--provider",
        "gdrive",
        "--local",
        &local,
        "--cloud",
        &cloud_root,
        "--auto-launch",
        "off",
        "--json",
    ])?;
    ensure!(
        started["steps"][1] == json!({ "step": "sign-in", "state": "done" }),
        "init must take the sign-in that was made before it: {started}"
    );
    let begun = Instant::now();
    cli.wait_run_state(constants::run_state::RUNNING, TO_THE_CLOUD)?;
    measured(ctx, "init to running with a new cloud folder", begun);
    ensure!(
        drive.folder_id(&cloud_root)?.is_some(),
        "the daemon did not make the cloud folder at its first contact"
    );
    let side = Arc::new(drive.cloud_side(&cloud_root, &ctx.sandbox.root.join("new-folder-side"))?);
    ctx.replace_cloud_side(&home, side.clone());
    write_file(&home.local.join("kept.txt"), document("kept"))?;
    wait_for_the_cloud(TO_THE_CLOUD, "kept.txt in the new cloud folder", || {
        Ok(side.read("kept.txt")?.as_deref() == Some(document("kept").as_slice()))
    })
}

/// S241.
fn a_profile_changes_its_provider(ctx: &mut Ctx) -> Result<(), Failure> {
    use crate::scenario::CONVERGE_TIMEOUT;
    use crate::scenarios::modes::open_decisions;
    use serde_json::json;
    use vapor_shared::constants::profile::DEFAULT_PROFILE_ID;

    // The profile syncs with a folder on this disk.
    let on_disk = ctx.primary.clone();
    crate::scenarios::sync::start_primary(ctx)?;
    let mark = ctx.mark();
    write_file(&on_disk.local.join("kept.txt"), document("kept"))?;
    write_file(&on_disk.local.join("album/photo.txt"), document("photo"))?;
    ctx.converge_from(&mark, 2, CONVERGE_TIMEOUT)?;
    ctx.wait_exists(&on_disk.cloud.join("album/photo.txt"), CONVERGE_TIMEOUT)?;
    ctx.settle(CONVERGE_TIMEOUT)?;

    let drive = ctx.drive()?;
    let (home, taken) = ctx.drive_home(&on_disk)?;
    let taken_root = home.cloud.to_string_lossy().into_owned();
    let new_root = format!("{taken_root}-new");
    let cli = ctx.cli_for(&home);
    let local = home.local.to_string_lossy().into_owned();
    let set = |provider: &str, cloud: &str| {
        let answer = cli.json_given(
            &["profiles", "set", DEFAULT_PROFILE_ID, "--stdin", "--json"],
            &json!({ "provider": provider, "cloud": cloud }),
        )?;
        ensure!(
            answer["profile"]["provider"] == provider && answer["profile"]["cloudRoot"] == cloud,
            "set did not change the provider and its folder: {answer}"
        );
        Ok(())
    };
    // A folder on a disk that the profile left holds `names` and not
    // `other`, which came after.
    let keeps = |root: &Path, names: &[&str], other: &str| {
        for name in names {
            let bytes = document(match *name {
                "album/photo.txt" => "photo",
                name => name.trim_end_matches(".txt"),
            });
            ensure!(
                file_holds(&root.join(name), &bytes),
                "the folder that the profile left lost {name}"
            );
        }
        ensure!(
            !root.join(other).exists(),
            "{other} reached a folder that the profile left"
        );
        Ok(())
    };

    // The sign-in that waits answers for its account and its folders,
    // and the profile syncs on.
    sign_in_to_drive(ctx, &home, &["--profile", DEFAULT_PROFILE_ID])?;
    let of_drive = [
        "--profile",
        DEFAULT_PROFILE_ID,
        "--provider",
        "gdrive",
        "--json",
    ];
    let account = cli.json(&[&["auth", "account"], &of_drive[..]].concat())?;
    ensure!(
        account["provider"] == constants::provider::GDRIVE
            && account["email"]
                .as_str()
                .is_some_and(|email| email.contains('@')),
        "auth account must name the account of the sign-in that waits"
    );
    let folders = cli.json_given(
        &["folders", "list", "--stdin", "--json"],
        &json!({ "profile": DEFAULT_PROFILE_ID, "provider": "gdrive", "path": format!("/{}", drive.folder()) }),
    )?;
    ensure!(
        folders["folders"]
            .as_array()
            .into_iter()
            .flatten()
            .any(|folder| folder["path"] == taken_root.as_str()),
        "folders list does not list the folders of the sign-in that waits: {folders}"
    );
    for (cloud, state) in [
        (&new_root, constants::folders::STATE_NEW),
        (&taken_root, constants::folders::STATE_EXISTS),
    ] {
        let checked = cli.json_given(
            &["profiles", "check", "--stdin", "--json"],
            &json!({ "id": DEFAULT_PROFILE_ID, "provider": "gdrive", "local": local, "cloud": cloud }),
        )?;
        ensure!(
            checked["cloud"]["state"] == state && checked["problems"] == json!([]),
            "profiles check for the change of the provider: {checked}"
        );
    }

    // A new folder in Google Drive: it is made and filled.
    set(constants::provider::GDRIVE, &new_root)?;
    let begun = Instant::now();
    wait_for_the_cloud(TO_THE_CLOUD, "the daemon to make the new folder", || {
        Ok(drive.folder_id(&new_root)?.is_some())
    })?;
    let made = drive.cloud_side(&new_root, &ctx.sandbox.root.join("made-side"))?;
    wait_for_the_cloud(TO_THE_CLOUD, "the files in the new folder", || {
        let files = made.listing()?.files;
        Ok(files.len() == 2
            && files.contains_key("kept.txt")
            && files.contains_key("album/photo.txt"))
    })?;
    measured(ctx, "change of the provider to a filled folder", begun);
    cli.wait_run_state(constants::run_state::RUNNING, TO_THE_CLOUD)?;
    let mark = ctx.mark();
    write_file(&home.local.join("later.txt"), document("later"))?;
    local_change_reaches_the_cloud(
        ctx,
        &made,
        &mark,
        "later.txt",
        Some(&document("later")),
        "a file after the change of the provider",
    )?;
    ctx.settle(TO_THE_CLOUD)?;
    let first = ["kept.txt", "album/photo.txt"];
    keeps(&on_disk.cloud, &first, "later.txt")?;

    // Back to a folder on this disk. Google Drive still owes a look at
    // what it just made, and nobody carries that out now.
    ctx.allow_warning("The profile syncs with another provider now");
    let third = ctx.sandbox.root.join("cloud-third");
    set(constants::provider::FILESYSTEM, &third.to_string_lossy())?;
    ensure!(
        ctx.stored_names(&home).is_empty(),
        "the sign-in to the provider before is still in the store"
    );
    for name in ["kept.txt", "album/photo.txt", "later.txt"] {
        ctx.wait_exists(&third.join(name), CONVERGE_TIMEOUT)?;
    }
    cli.wait_run_state(constants::run_state::RUNNING, CONVERGE_TIMEOUT)?;
    ctx.settle(CONVERGE_TIMEOUT)?;
    ensure!(
        made.listing()?.files.len() == 3,
        "the change of the provider removed a file from Google Drive"
    );

    // A folder in Google Drive that holds other files: the daemon asks.
    taken.write("theirs.txt", &document("theirs"))?;
    sign_in_to_drive(ctx, &home, &["--profile", DEFAULT_PROFILE_ID])?;
    set(constants::provider::GDRIVE, &taken_root)?;
    ctx.allow_warning("Sync root replaced");
    let question =
        crate::scenarios::resilience::wait_open_decision(&cli, "root-replaced", TO_THE_CLOUD)?;
    ensure!(
        !home.local.join("theirs.txt").exists() && taken.listing()?.files.len() == 1,
        "something synced with a folder that was not adopted"
    );
    cli.json(&[
        "decisions",
        "resolve",
        &question["id"].to_string(),
        "--profile",
        DEFAULT_PROFILE_ID,
        "--choose",
        constants::decision::OPTION_REATTACH,
        "--json",
    ])?;
    ctx.wait_exists(&home.local.join("theirs.txt"), FROM_THE_CLOUD)?;
    cli.wait_run_state(constants::run_state::RUNNING, TO_THE_CLOUD)?;
    ctx.settle(TO_THE_CLOUD)?;
    let merged = taken.listing()?.files;
    ensure!(
        merged.len() == 4 && open_decisions(&cli)?.is_empty(),
        "the two sides did not merge: {:?}",
        merged.keys().collect::<Vec<_>>()
    );
    keeps(&on_disk.cloud, &first, "later.txt")?;
    keeps(
        &third,
        &["kept.txt", "album/photo.txt", "later.txt"],
        "theirs.txt",
    )?;
    ensure!(
        made.listing()?.files.len() == 3,
        "the change of the provider removed a file from Google Drive"
    );
    ensure!(
        trash_entries(ctx, &home)? == 0,
        "a change of the provider put a file in the trash"
    );
    Ok(())
}

/// S251.
fn pull_only_mistyped_cloud_folder_waits(ctx: &mut Ctx) -> Result<(), Failure> {
    let (home, _) = drive_profile(ctx)?;
    let mistyped = format!("{}/fotos", home.cloud.display());
    let kept = home.local.join("kept.txt");
    write_file(&kept, document("kept"))?;
    let cli = ctx.cli_for(&home);
    cli.config_set("cloudRoot", &mistyped)?;
    cli.config_set("syncMode", "pull-only")?;
    let drive = ctx.drive()?;
    let sign_in = drive.sign_in()?;
    ctx.drive_sign_in(&home, &sign_in.document())?;
    ctx.start_daemon_in(&home, ctx.paths.daemon_kind, false)?;

    let missing = constants::decision::KIND_ROOT_MISSING;
    wait_open_decision(&cli, missing, FROM_THE_CLOUD)?;
    // Longer than one check of the cloud root.
    std::thread::sleep(Duration::from_secs(
        constants::engine::ROOT_CHECK_INTERVAL_SECONDS + 8,
    ));
    ensure!(
        drive.folder_id(&mistyped)?.is_none() && kept.is_file(),
        "a pull-only profile made its cloud folder, or removed a file of this device"
    );

    drive.make_folder(&mistyped)?;
    let side = Arc::new(drive.cloud_side(&mistyped, &ctx.sandbox.root.join("fotos-side"))?);
    ctx.replace_cloud_side(&home, side.clone());
    side.write("theirs.txt", &document("theirs"))?;
    let mirror = constants::decision::KIND_ONE_WAY_MODE;
    wait_open_decision(&cli, mirror, FROM_THE_CLOUD)?;
    ensure!(kept.is_file(), "the mirror ran before its confirmation");
    ctx.confirm_one_way(&home)?;
    ctx.wait_exists(&home.local.join("theirs.txt"), FROM_THE_CLOUD)?;
    ctx.wait_until(FROM_THE_CLOUD, "the mirror to remove kept.txt here", || {
        !kept.exists()
    })?;
    ctx.settle(FROM_THE_CLOUD)?;
    ctx.allow_warning("cloud root");
    ctx.allow_warning("Sync root is missing");
    Ok(())
}

#[cfg(unix)]
fn mirror_compares_before_it_downloads(ctx: &mut Ctx) -> Result<(), Failure> {
    use std::os::unix::fs::PermissionsExt;

    let (home, cloud) = drive_profile(ctx)?;
    let body = "the bytes of the cloud\n";
    cloud.write("same.txt", body.as_bytes())?;
    cloud.write("other.txt", body.as_bytes())?;
    let sign_in = ctx.drive()?.sign_in()?;
    ctx.drive_sign_in(&home, &sign_in.document())?;
    // The yes comes before the daemon saw the cloud folder. The command
    // looks into the account, so the mirror asks nothing at its start.
    let cli = ctx.cli_for(&home);
    let set = ["profiles", "set", constants::profile::DEFAULT_PROFILE_ID];
    let set = cli.json(&[&set[..], &["--mode", "pull-only", "--json"]].concat())?;
    cli.ok(&[
        "decisions",
        "resolve",
        &set["question"]["id"].to_string(),
        "--choose",
        constants::decision::OPTION_ENABLE,
    ])?;
    ctx.start_daemon_in(&home, ctx.paths.daemon_kind, false)?;
    cli.wait_run_state(constants::run_state::RUNNING, STARTUP)?;
    ensure!(
        super::modes::open_decisions(&cli)?.is_empty(),
        "the mirror asks again for the folder that the user confirmed"
    );
    let (same, other) = (home.local.join("same.txt"), home.local.join("other.txt"));
    ctx.wait_exists(&same, FROM_THE_CLOUD)?;
    ctx.wait_exists(&other, FROM_THE_CLOUD)?;
    ctx.settle(FROM_THE_CLOUD)?;

    let log = home.daemon_log();
    let logged = |parts: &[&str]| {
        fs::read_to_string(&log)
            .unwrap_or_default()
            .lines()
            .filter(|logged| parts.iter().all(|part| logged.contains(part)))
            .count()
    };
    let compare_line = format!("nothing to download. path={} read=", same.display());
    let compares = || logged(&[compare_line.as_str()]);
    // The requests that the daemon sent, by kind, as status shows them:
    // a snapshot that the daemon publishes at the tick after its work
    // ends, so a count can trail a file that just landed.
    let counts = |ctx: &Ctx| -> Result<Vec<(String, u64)>, Failure> {
        let status = ctx
            .cli_for(&home)
            .status()
            .ok_or_else(|| Failure::new("the daemon gave no status"))?;
        Ok(status
            .profiles
            .iter()
            .flat_map(|profile| &profile.requests)
            .map(|count| (count.kind.clone(), count.sent))
            .collect())
    };
    let downloads_in = |counts: &[(String, u64)]| -> u64 {
        counts
            .iter()
            .filter(|(kind, _)| kind == constants::request_kind::DOWNLOAD)
            .map(|(_, sent)| sent)
            .sum()
    };
    // The requests for the content of a file that the daemon sent.
    let downloads = |ctx: &Ctx| counts(ctx).map(|counts| downloads_in(&counts));
    let listed = |counts: &[(String, u64)]| {
        counts
            .iter()
            .map(|(kind, sent)| format!("{kind}={sent}"))
            .collect::<Vec<_>>()
            .join(" ")
    };
    // A download lands as a new file, so a new inode is a download.
    let inode = inode_of(&same)?;
    let replaced = || inode_of(&same).is_ok_and(|now| now != inode);
    let downloads_nothing = |ctx: &Ctx, answered: &dyn Fn() -> bool, what: &str| {
        let requested = downloads(ctx)?;
        ctx.wait_until(
            FROM_THE_CLOUD,
            &format!("the mirror answers {what}"),
            || answered() || replaced(),
        )?;
        ensure!(
            !replaced(),
            "{what} must bring no download, and a download replaced the file"
        );
        wait::hold_for(
            Duration::from_secs(5),
            &format!("{what}: no download replaces the file later"),
            || !replaced(),
        )?;
        ensure!(
            fs::read_to_string(&same)? == body,
            "{what} must leave the bytes of the file as they are"
        );
        let after = downloads(ctx)?;
        ensure!(
            after == requested,
            "{what} must ask Drive for no content: {requested} requests for content before, {after} after"
        );
        Ok(())
    };

    // The two downloads of the first sync are in the counts: a read of
    // the counts that sees none would make each check of no request for
    // content below an empty one.
    let first = ctx.wait_until(
        FROM_THE_CLOUD,
        "status counts the two downloads of the first sync",
        || downloads(ctx).is_ok_and(|sent| sent >= 2),
    );
    let at_the_start = counts(ctx)?;
    ctx.note(format!(
        "requests after the first sync: {}",
        listed(&at_the_start)
    ));
    first.map_err(|failure| {
        Failure::new(format!(
            "{}; status counts {}",
            failure.message,
            listed(&at_the_start)
        ))
    })?;

    // The same bytes, written in place: a new time and no new byte. The
    // stat of the Drive object has the size and the time of the row,
    // and a worker reads the file here.
    let seen = compares();
    write_file(&same, body)?;
    downloads_nothing(
        ctx,
        &|| compares() > seen,
        "the same bytes written in place",
    )?;

    // A change of mode changes no byte and no time. It comes after the
    // write above on purpose: right after a download, the record of the
    // daemon's own writes takes such a change as its own echo, so no
    // download is asked for at all and the step would prove nothing.
    let seen = compares();
    fs::set_permissions(&same, fs::Permissions::from_mode(0o600))?;
    downloads_nothing(ctx, &|| compares() > seen, "a change of mode")?;

    // Another device writes the same bytes to Drive: the object gets a
    // new time and keeps its md5. The feed finds the md5 of the row and
    // asks for nothing, so the row keeps the old time of the cloud.
    let feed_line =
        "Suppressed remote change as an echo of the daemon's own write. remote_path=same.txt";
    let (fed, seen) = (logged(&[feed_line]), compares());
    cloud.write("same.txt", body.as_bytes())?;
    downloads_nothing(
        ctx,
        &|| logged(&[feed_line]) > fed || compares() > seen,
        "a new version in Drive with the same bytes",
    )?;

    // The same bytes in place again. The stat of the Drive object has a
    // time that the row does not, so only the md5 that the stat gives
    // tells the mirror that the object holds what this device has.
    let by_the_md5 = || logged(&[compare_line.as_str(), "cloud_hash_compared=true"]);
    let seen = by_the_md5();
    write_file(&same, body)?;
    downloads_nothing(
        ctx,
        &|| by_the_md5() > seen,
        "the same bytes in place, with a row of an older version in Drive",
    )?;

    // Other bytes of the same size: the mirror brings the cloud back,
    // with a download.
    let requested = downloads(ctx)?;
    write_file(&other, body.to_uppercase())?;
    ctx.wait_until(
        FROM_THE_CLOUD,
        "the mirror brings the bytes of the cloud back over an edit of the same size",
        || fs::read_to_string(&other).is_ok_and(|text| text == body),
    )?;
    ctx.wait_until(
        FROM_THE_CLOUD,
        "status counts the download that brought the bytes of the cloud back",
        || downloads(ctx).is_ok_and(|sent| sent > requested),
    )
    .map_err(|failure| {
        let now = counts(ctx)
            .map(|counts| listed(&counts))
            .unwrap_or_default();
        Failure::new(format!(
            "{}; status counts {now}, and {requested} downloads before the edit",
            failure.message
        ))
    })?;
    ctx.settle(FROM_THE_CLOUD)?;
    ensure!(
        fs::read_to_string(&same)? == body
            && cloud.read("same.txt")?.as_deref() == Some(body.as_bytes())
            && cloud.read("other.txt")?.as_deref() == Some(body.as_bytes()),
        "the cloud and this device must hold the bytes of the cloud"
    );
    Ok(())
}

#[cfg(not(unix))]
fn mirror_compares_before_it_downloads(_ctx: &mut Ctx) -> Result<(), Failure> {
    Err(Failure::new("the scenario needs a Unix host"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_wait_on_the_cloud_that_ran_out_says_that_it_depends_on_google_and_no_other_failure_does() {
        let slow = with_the_cloud_in_mind(Err(Failure::new(
            "timed out after 120s waiting for: the new cloud file on this device",
        )))
        .expect_err("still a failure");
        assert!(slow.message.starts_with("timed out after 120s"), "{slow}");
        assert!(
            slow.message
                .contains("depends on how fast Google Drive answers")
        );
        assert!(slow.message.contains("--only <id> --jobs 1"));
        let quiet = with_the_cloud_in_mind(Err(Failure::new(
            "home 'primary' did not settle within 40s (queue Some(1), enqueued Some(3))",
        )))
        .expect_err("still a failure");
        assert!(
            quiet
                .message
                .contains("depends on how fast Google Drive answers")
        );

        // A wait of this machine alone is a fault to read at once.
        for local in [
            "timed out after 70s waiting for: 2 durable intent(s) to be captured on home 'primary'",
            "timed out after 70s waiting for: the change to reach the durable queue",
        ] {
            let failure =
                with_the_cloud_in_mind(Err(Failure::new(local))).expect_err("still a failure");
            assert_eq!(failure.message, local);
        }

        let wrong = with_the_cloud_in_mind(Err(Failure::new(
            "the folder under the new name is another folder",
        )))
        .expect_err("still a failure");
        assert_eq!(
            wrong.message,
            "the folder under the new name is another folder"
        );
        assert!(with_the_cloud_in_mind(Ok(())).is_ok());
    }

    #[test]
    fn a_lookup_counts_unless_a_page_of_the_feed_was_left_to_read() {
        let asks = |requests: &[(u64, &str)]| {
            let requests: Vec<_> = requests
                .iter()
                .map(|(at, what)| (*at, what.to_string()))
                .collect();
            what_an_idle_profile_asks(&requests)
        };
        // Pages of the feed, one after the other, with the root looked up.
        let busy = [
            (10_000, POLL),
            (11_260, LOOKUP),
            (11_260, POLL),
            (11_505, LOOKUP),
            (11_771, POLL),
            (17_040, POLL),
        ];
        assert_eq!(asks(&busy), (1, Vec::new()));
        // A look that began before the last page and ended after it, while the
        // feed told of 904 objects of other runs that were removed for good.
        let across_a_page = [
            (8_873, POLL),
            (10_115, LOOKUP),
            (10_115, POLL),
            (10_356, LOOKUP),
            (15_628, POLL),
        ];
        assert_eq!(asks(&across_a_page), (1, Vec::new()));
        // Two pages in one look, and a look that began before the first poll.
        let across_two_pages = [
            (9_900, LOOKUP),
            (10_000, POLL),
            (10_050, LOOKUP),
            (11_000, POLL),
            (11_100, LOOKUP),
            (11_200, POLL),
            (11_400, POLL),
            (11_500, LOOKUP),
            (16_500, POLL),
        ];
        assert_eq!(asks(&across_two_pages), (1, Vec::new()));
        // The same looks of a profile that has nothing left to read.
        let idle = [
            (10_000, POLL),
            (12_000, "GET drive/v3/files/{id}"),
            (13_000, LOOKUP),
            (15_240, POLL),
        ];
        assert_eq!(asks(&idle), (1, vec![13_000]));
        // A look that began with nothing left to read counts, whatever comes
        // between its requests.
        let idle_across_a_poll = [
            (10_000, POLL),
            (15_200, LOOKUP),
            (15_240, POLL),
            (15_400, LOOKUP),
            (20_500, POLL),
        ];
        assert_eq!(asks(&idle_across_a_poll), (2, vec![15_200, 15_400]));
        // A whole look while pages were left, and a new one right after them.
        let a_new_look = [
            (10_000, POLL),
            (10_200, LOOKUP),
            (10_450, LOOKUP),
            (10_800, POLL),
            (11_200, LOOKUP),
            (11_450, LOOKUP),
            (15_800, POLL),
        ];
        assert_eq!(asks(&a_new_look), (1, vec![11_200, 11_450]));
        // A device that never stops looking: only the rest of the one look
        // that a page cut in two is left out.
        let never_stops = [
            (10_000, POLL),
            (11_000, LOOKUP),
            (11_200, POLL),
            (11_800, LOOKUP),
            (12_500, LOOKUP),
            (13_200, LOOKUP),
            (16_200, POLL),
        ];
        assert_eq!(asks(&never_stops), (1, vec![12_500, 13_200]));
    }

    #[test]
    fn every_drive_scenario_runs_only_with_the_drive_provider() {
        for scenario in scenarios() {
            assert!(
                scenario.needs.contains(&Need::Gdrive),
                "{} would run in the default mode and reach the network",
                scenario.id
            );
            assert!(
                !scenario.needs.contains(&Need::Filesystem),
                "{} can never run: it needs both providers",
                scenario.id
            );
        }
    }
}
