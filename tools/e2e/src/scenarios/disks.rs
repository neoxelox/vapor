//! A disk that is mounted or unmounted inside a sync folder while the
//! daemon runs: on this device, or in a cloud folder on a disk. The
//! disks are images that the harness makes, attaches, and detaches.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use vapor_shared::constants;

use crate::cli::Cli;
use crate::diskimage::{DiskImage, ImageFs};
use crate::host::Need;
use crate::process::InTurn;
use crate::scenario::{
    CONVERGE_TIMEOUT, Ctx, Expect, OracleMode, Scenario, conflict_copies, read_string, write_file,
};
use crate::wait;
use crate::{Failure, ensure};

pub fn scenarios() -> Vec<Scenario> {
    vec![
        Scenario {
            id: "S135",
            name: "local-disk-leaves",
            proves: "the files that a disk hid in a folder of this device are in sync again when it leaves, with no vapor reconcile, after a scan that ran while the disk was there: an edit made in the cloud meanwhile comes down, nothing lands on the disk, and a file that the user removes after the disk left leaves the cloud and stays gone",
            needs: &[Need::NativeWatcher, Need::Filesystem, Need::Disk],
            expect: Expect::Pass,
            run: local_disk_leaves,
        },
        Scenario {
            id: "S136",
            name: "cloud-disk-leaves",
            proves: "a disk that leaves a folder of the cloud folder asks for a walk of that folder: an edit made on this device while the disk hid the cloud copy reaches the cloud with no vapor reconcile, and nothing lands on the disk",
            needs: &[Need::NativeWatcher, Need::Filesystem, Need::Disk],
            expect: Expect::Pass,
            run: cloud_disk_leaves,
        },
        Scenario {
            id: "S137",
            name: "upload-under-a-new-disk",
            proves: "an upload whose cloud folder gets a disk mounted over it while the bytes are sent writes nothing on the disk, and leaves no staged file behind when the disk leaves; the file lands after that",
            needs: &[Need::NativeWatcher, Need::Filesystem, Need::Disk],
            expect: Expect::Pass,
            run: upload_under_a_new_disk,
        },
        Scenario {
            id: "S257",
            name: "mirror-keeps-a-subvolume",
            proves: "a pull-only mirror whose local folder is on btrfs removes no folder while a subvolume is somewhere inside it, though no list of mounts names it: the folder that the cloud removed stays with the subvolume and its file, its removal waits with the reason in the queue, no attempt spent, and one line in the daemon log, and when the subvolume is gone the folder is removed",
            needs: &[Need::NativeWatcher, Need::Filesystem, Need::Btrfs],
            expect: Expect::Pass,
            run: mirror_keeps_a_subvolume,
        },
        Scenario {
            id: "S258",
            name: "disk-there-before-the-daemon",
            proves: "the folder under a disk that was mounted before the daemon started is watched when the disk leaves: an edit made in the cloud meanwhile comes down, and after that a new file, an edit two folders down, and a removal on this device reach the cloud, with no vapor reconcile, and nothing of the disk is sent",
            needs: &[Need::NativeWatcher, Need::Filesystem, Need::Disk],
            expect: Expect::Pass,
            run: disk_there_before_the_daemon,
        },
        Scenario {
            id: "S156",
            name: "download-waits-for-room",
            proves: "a download that the volume of the local folder cannot hold waits with its reason in vapor status --json, fails nothing, writes no payload, and lets a smaller download land; when the room is free it lands by itself, with no vapor reconcile",
            needs: &[Need::NativeWatcher, Need::Filesystem, Need::DiskImage],
            expect: Expect::Pass,
            run: download_waits_for_room,
        },
        Scenario {
            id: "S164",
            name: "smaller-version-of-a-waiting-upload",
            proves: "a file whose upload waits for room in a cloud folder on a disk, and that the user replaces with a smaller one that fits, lands at once: no upload stays queued for the next try 15 minutes later, and the status leaves uploads wait",
            needs: &[Need::NativeWatcher, Need::Filesystem, Need::DiskImage],
            expect: Expect::Pass,
            run: smaller_version_of_a_waiting_upload,
        },
        Scenario {
            id: "S165",
            name: "download-takes-room-from-the-trash",
            proves: "a download that its volume cannot hold takes the room of the oldest day of Vapor's trash on that volume and lands with no wait, and the daemon log and vapor timeline --json say how many days and bytes went",
            needs: &[Need::NativeWatcher, Need::Filesystem, Need::DiskImage],
            expect: Expect::Pass,
            run: download_takes_room_from_the_trash,
        },
        Scenario {
            id: "S174",
            name: "purge-reaches-the-trash-on-a-disk",
            proves: "a disabled profile whose local folder is on a disk loses the entries of its trash on that disk that are past the retention, at the next start of the daemon, and so does a profile that left vapor.json, in the folder of this install there; the folder of another install on that disk, with the same profile id, and the trash folder that the disk had before installs had a folder each keep their entries",
            needs: &[Need::NativeWatcher, Need::Filesystem, Need::DiskImage],
            expect: Expect::Pass,
            run: purge_reaches_the_trash_on_a_disk,
        },
        Scenario {
            id: "S255",
            name: "two-names-here-and-one-in-the-cloud",
            proves: "a case-sensitive local folder that holds a.txt and A.txt, and two folders whose names differ only in capitals, with a cloud folder that folds case: the first of each two syncs and goes on syncing, the second opens one unsyncable-name decision and no upload is tried again; another name that the user gives the file on this device closes its question, and the answer rename gives the folder a number: both sync, with no restart",
            needs: &[
                Need::NativeWatcher,
                Need::Filesystem,
                Need::DiskImage,
                Need::CaseInsensitiveFs,
            ],
            expect: Expect::Pass,
            run: two_names_here_and_one_in_the_cloud,
        },
        Scenario {
            id: "S291",
            name: "sync-folder-copied-to-a-disk-that-joins-capitals",
            proves: "A.txt and a.txt sync between two disks that keep capitals apart, and the user copies the folder of one side, with its root marker, to a disk that takes the two for one name, at the same path: the copy holds one file with the name of one and the content of the other. The profile starts from an empty index with no question about the folder itself, and asks about the name of the second file when the folder of this device holds one name. Both contents stay on both sides, and nothing goes to the trash of this device; once with the folder of this device and once with the cloud folder. Before, the missing name counted as a removal and the other content as an edit",
            needs: &[Need::NativeWatcher, Need::Filesystem, Need::DiskImage],
            expect: Expect::Pass,
            run: sync_folder_copied_to_a_disk_that_joins_capitals,
        },
        Scenario {
            id: "S268",
            name: "move-into-a-name-that-the-cloud-folder-has",
            proves: "with a case-sensitive local folder and a cloud folder that folds case, a synced file and a synced folder that move into photos here give the cloud folder Photos, which an ignore rule hides, no other name: it keeps its capitals and its files, and the hidden file does not come to this device; a synced file and a synced folder that move from Docs to docs, with both here, do not rename Docs in the cloud, and the file that stays in Docs stays on both sides; a folder renamed from Work to work gives the cloud folder its new name, also with a file from outside in it; a file of Notes that goes to notes, as Notes becomes Archive, renames nothing, and a file that is removed with Plans, as another one goes to plans, does not come back; none of the three asks anything; one unsyncable-name decision for each of photos and docs names both spellings, and what moved syncs once one of the two has another name, with no restart; a folder that gets other capitals and new content while Vapor is off, whose cloud folder a hidden file keeps, asks too, and does not wait without end",
            needs: &[
                Need::NativeWatcher,
                Need::Filesystem,
                Need::DiskImage,
                Need::CaseInsensitiveFs,
            ],
            expect: Expect::Pass,
            run: move_into_a_name_that_the_cloud_folder_has,
        },
        Scenario {
            id: "S166",
            name: "upload-takes-room-from-the-cloud-trash",
            proves: "an upload that the volume of a cloud folder on a disk cannot hold takes the room of the oldest day of the trash of that cloud folder and lands with no wait, and the daemon log and vapor timeline --json say how many days and bytes went",
            needs: &[Need::NativeWatcher, Need::Filesystem, Need::DiskImage],
            expect: Expect::Pass,
            run: upload_takes_room_from_the_cloud_trash,
        },
        Scenario {
            id: "S222",
            name: "local-root-on-a-full-disk",
            proves: "a local folder whose root marker does not fit on a full disk syncs and is known by its folder: another folder at its path asks root-replaced and no file leaves the cloud, the folder that comes back syncs on with no question, and the marker lands once the disk has room",
            needs: &[Need::NativeWatcher, Need::Filesystem, Need::DiskImage],
            expect: Expect::Pass,
            run: local_root_on_a_full_disk,
        },
        Scenario {
            id: "S233",
            name: "local-root-on-a-read-only-card",
            proves: "a local folder that is the top folder of a read-only exFAT card, which takes no root marker and keeps no creation time, syncs and is known by its volume: another card at its path asks root-replaced and no file leaves the cloud, and the card that comes back syncs on with no question",
            needs: &[Need::NativeWatcher, Need::Filesystem, Need::DiskImage],
            expect: Expect::Pass,
            run: local_root_on_a_read_only_card,
        },
        Scenario {
            id: "S274",
            name: "extended-attributes-on-a-card",
            proves: "with the local folder on an exFAT card, the ._ file in which macOS keeps the extended attributes of a file does not reach the cloud, for a file of this device and for one that came down; the removal of the file leaves no ._ file on the card; a file that the cloud renames, and one that comes back from the trash, keeps its attributes and leaves no ._ file at the old name; and a folder that the cloud removed goes from the card although only a ._ file was left in it",
            needs: &[Need::NativeWatcher, Need::Filesystem, Need::DiskImage],
            expect: Expect::Pass,
            run: extended_attributes_on_a_card,
        },
        Scenario {
            id: "S234",
            name: "local-root-on-a-full-card",
            proves: "a local folder that is the top folder of a full FAT32 card, which takes no root marker and keeps no creation time, syncs at once and is known by its volume, with no wait for room: another card at its path asks root-replaced and no file leaves the cloud, the card that comes back syncs on with no question, and the marker lands once the card has room",
            needs: &[Need::NativeWatcher, Need::Filesystem, Need::DiskImage],
            expect: Expect::Pass,
            run: local_root_on_a_full_card,
        },
        Scenario {
            id: "S244",
            name: "read-only-local-root-holds",
            proves: "a local folder that is the top folder of a read-only FAT32 card with no serial number, which nothing tells from another card, holds its profile: nothing syncs, and vapor status --json says why; connected writable one time, it syncs both ways, and read-only again it syncs on with no question; another such card at its path asks root-replaced and no file leaves the cloud",
            needs: &[Need::NativeWatcher, Need::Filesystem, Need::DiskImage],
            expect: Expect::Pass,
            run: read_only_local_root_holds,
        },
        Scenario {
            id: "S245",
            name: "held-local-root-ejected",
            proves: "a confirmed push-only profile that holds for a full card with no serial number makes no folder when the card is ejected, asks root-missing, and leaves the cloud folder as it is; when the card is back and has room, the mirror asks for its confirmation again before it runs",
            needs: &[Need::NativeWatcher, Need::Filesystem, Need::DiskImage],
            expect: Expect::Pass,
            run: held_local_root_ejected,
        },
        Scenario {
            id: "S271",
            name: "sync-root-on-a-card",
            proves: "with the cloud folder on an exFAT and on a FAT32 card, and with the local folder on each, all in one daemon: a new, a changed, a renamed, and a removed file, and a folder renamed on either side, reach the other side; a restore puts a removed file back from the trash of either side; the version that a new one from the cloud replaced is in the trash of the card; an edit on both sides keeps both versions; no file is blocked. The `._` files that macOS writes on a card are not compared",
            needs: &[Need::NativeWatcher, Need::Filesystem, Need::DiskImage],
            expect: Expect::Pass,
            run: sync_root_on_a_card,
        },
        Scenario {
            id: "S253",
            name: "hidden-folder-in-the-other-unicode-form",
            proves: "on a volume that keeps capitals apart and takes the two Unicode forms of a name for one name, a file that the cloud holds under the other form of a folder that a rule hides does not land in that folder, and stays in the cloud; a folder with other capitals is another folder there, and syncs",
            needs: &[Need::NativeWatcher, Need::Filesystem, Need::DiskImage],
            expect: Expect::Pass,
            run: hidden_folder_in_the_other_unicode_form,
        },
    ]
}

const MIB: usize = 1024 * 1024;

/// Fills the volume of `filler` with that file, which is outside the sync scope, and with
/// files next to it (`filler.1`, `filler.2`, ...), so that nothing fits any more.
fn fill_volume(filler: &Path) -> Result<(), Failure> {
    use std::io::Write;

    let mut file = fs::File::create(filler)?;
    let chunk = vec![0xA5u8; MIB];
    let mut filled = 0usize;
    while file.write_all(&chunk).is_ok() {
        filled += 1;
        ensure!(filled < 128, "a 64 MiB volume took more than 128 MiB");
    }
    // The last blocks too, so that no small file fits either. The
    // volume holds blocks back for writes that are not on the disk
    // yet, and gives them back at a sync.
    for _ in 0..2 {
        file.sync_all()?;
        for _ in 0..MIB / 4096 {
            if file.write_all(&chunk[..4096]).is_err() {
                break;
            }
        }
    }
    // FAT32 on macOS refuses every write to a file after one that
    // did not fit, with room left: more files next to it take that
    // room, in smaller writes, until a new file takes nothing.
    let mut part = 0;
    for size in [64 * 1024, 4096, 512] {
        loop {
            part += 1;
            let Ok(mut more) = fs::File::create(filler.with_extension(part.to_string())) else {
                break;
            };
            let mut took = 0;
            while more.write_all(&chunk[..size]).is_ok() {
                took += size;
            }
            more.sync_all()?;
            if took == 0 {
                break;
            }
        }
    }
    file.sync_all()?;
    Ok(())
}

/// Fills the volume of `filler` with that file until about `left` bytes are free. The file
/// is never made shorter for that: a small APFS volume that was full once can keep the room
/// of what was cut for minutes.
fn fill_volume_but(filler: &Path, left: u64) -> Result<(), Failure> {
    use std::io::Write;
    use vapor_platform::VolumeSpace;

    let mut file = fs::File::create(filler)?;
    let chunk = vec![0xA5u8; MIB];
    for _ in 0..128 {
        let free = vapor_platform::NativeVolumeSpace
            .reading(filler)
            .map_err(|error| Failure::new(format!("cannot read the free room: {error}")))?
            .available_bytes;
        let more = usize::try_from(free.saturating_sub(left))
            .unwrap_or(MIB)
            .min(MIB);
        if more < MIB / 4 {
            return Ok(());
        }
        file.write_all(&chunk[..more])?;
        file.sync_all()?;
    }
    Err(Failure::new("a 64 MiB volume took more than 128 MiB"))
}

/// Waits until no question of the profile is open.
fn wait_no_open_question(cli: &Cli, description: &str) -> Result<(), Failure> {
    wait::wait_until(Duration::from_secs(60), description, || {
        cli.json(&["decisions", "list", "--json"])
            .is_ok_and(|report| {
                report["decisions"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .all(|decision| !decision["choice"].is_null())
            })
    })
}

/// Takes `card` out of its path, puts `other` in at that path, and
/// checks that the profile asks about it and that the cloud keeps the
/// files of `card`. Then puts `card` back and waits for the question
/// to go.
fn swap_cards(
    ctx: &mut Ctx,
    card: &mut DiskImage,
    other: &mut DiskImage,
    read_only: bool,
    names: &[&str],
    cloud: &Path,
) -> Result<(), Failure> {
    let connect = |image: &mut DiskImage| {
        if read_only {
            image.connect_read_only()
        } else {
            image.connect()
        }
    };
    ctx.allow_warning("Sync root is missing");
    ctx.allow_warning("Local root is missing");
    ctx.allow_warning("Sync root replaced");
    ctx.allow_warning("Sync root changed while its question was open");
    card.disconnect()?;
    other.mount_point = card.mount_point.clone();
    connect(other)?;
    let cli = ctx.cli();
    crate::scenarios::resilience::wait_open_decision(
        &cli,
        constants::decision::KIND_ROOT_REPLACED,
        Duration::from_secs(60),
    )?;
    wait::hold_for(
        Duration::from_secs(5),
        "the cloud keeps the files of the first card",
        || {
            names.iter().all(|name| cloud.join(name).is_file())
                && !cloud.join("only-in-other.txt").exists()
        },
    )?;
    ensure!(
        !other
            .mount_point
            .join(constants::provider::ROOT_MARKER_FILE_NAME)
            .exists(),
        "a root marker went into a card that the profile did not adopt"
    );

    other.disconnect()?;
    connect(card)?;
    wait_no_open_question(&cli, "the question to go when the first card is back")?;
    cli.wait_run_state("running", CONVERGE_TIMEOUT)
}

fn extended_attributes_on_a_card(ctx: &mut Ctx) -> Result<(), Failure> {
    use crate::scenarios::structure::stored_names;
    let mut home = ctx.primary.clone();
    let card = DiskImage::create(&ctx.sandbox.root, "card", 40, ImageFs::ExFat)?;
    home.local = card.mount_point.join("sync");
    let (here, there) = (home.local.join("Photos"), home.cloud.join("Photos"));
    write_file(&here.join("plan.txt"), "a plan\n")?;
    give_an_attribute(&here.join("plan.txt"))?;
    ensure!(
        stored_names(&here) == ["._plan.txt", "plan.txt"],
        "macOS writes no ._ file on this card: {:?}",
        stored_names(&here)
    );
    ctx.register_home(home.clone());
    ctx.configure_scope(&home)?;
    ctx.start_daemon()?;
    ctx.wait_same_content(
        &here.join("plan.txt"),
        &there.join("plan.txt"),
        CONVERGE_TIMEOUT,
    )?;
    write_file(&there.join("from-the-cloud.txt"), "a photo\n")?;
    ctx.wait_same_content(
        &there.join("from-the-cloud.txt"),
        &here.join("from-the-cloud.txt"),
        CONVERGE_TIMEOUT,
    )?;
    give_an_attribute(&here.join("from-the-cloud.txt"))?;
    ctx.settle(CONVERGE_TIMEOUT)?;
    ensure!(
        stored_names(&there) == ["from-the-cloud.txt", "plan.txt"],
        "a ._ file reached the cloud: {:?}",
        stored_names(&there)
    );

    // The file goes with its attributes, and the folder stays.
    fs::remove_file(here.join("plan.txt"))?;
    ctx.wait_until(CONVERGE_TIMEOUT, "the removal to reach the cloud", || {
        !there.join("plan.txt").exists()
    })?;
    ctx.settle(CONVERGE_TIMEOUT)?;
    ensure!(
        stored_names(&here) == ["._from-the-cloud.txt", "from-the-cloud.txt"],
        "the removal left something: {:?}",
        stored_names(&here)
    );

    // A rename in the cloud, and a removal there that the user takes back
    // from the trash: the file on the card keeps its attributes.
    let (named, other_name) = ("from-the-cloud.txt", "named-in-the-cloud.txt");
    fs::rename(there.join(named), there.join(other_name))?;
    ctx.wait_absent(&here.join(named), CONVERGE_TIMEOUT)?;
    ctx.settle(CONVERGE_TIMEOUT)?;
    has_its_attribute_and_nothing_is_next_to_it(&here, other_name)?;
    fs::remove_file(there.join(other_name))?;
    ctx.wait_absent(&here.join(other_name), CONVERGE_TIMEOUT)?;
    ctx.settle(CONVERGE_TIMEOUT)?;
    ensure!(
        stored_names(&here).is_empty(),
        "the removal in the cloud left something: {:?}",
        stored_names(&here)
    );
    let cli = ctx.cli();
    let listed = cli.json(&["trash", "list", "--json"])?;
    let Some(entry) = in_the_trash(&listed, other_name) else {
        return Err(Failure::new(format!("not in the trash: {listed}")));
    };
    cli.ok(&["trash", "restore", entry])?;
    ctx.wait_same_content(
        &here.join(other_name),
        &there.join(other_name),
        CONVERGE_TIMEOUT,
    )?;
    ctx.settle(CONVERGE_TIMEOUT)?;
    has_its_attribute_and_nothing_is_next_to_it(&here, other_name)?;

    // A system that knows nothing of these files removed the file of one
    // of them. The cloud then removes the folder.
    write_file(&here.join("._gone.txt"), b"\x00\x05\x16\x07 attributes")?;
    fs::remove_dir_all(&there)?;
    ctx.wait_until(CONVERGE_TIMEOUT, "the folder to leave the card", || {
        !here.exists()
    })?;
    ctx.settle(CONVERGE_TIMEOUT)?;
    ensure!(!there.exists(), "the folder came back to the cloud");
    // macOS itself removes a `._` file with the folder, and then nothing is
    // in the trash.
    let listed = cli.json(&["trash", "list", "--json"])?;
    ensure!(
        in_the_trash(&listed, "._gone.txt").is_some(),
        "the ._ file is not in the trash: {listed}"
    );
    ctx.keep_alive(Box::new(card));
    Ok(())
}

/// The id of the item that `vapor trash list --json` gives for the name.
fn in_the_trash<'a>(listed: &'a serde_json::Value, name: &str) -> Option<&'a str> {
    let entry = listed["entries"].as_array()?.iter().find(|entry| {
        entry["originalPath"]
            .as_str()
            .is_some_and(|path| Path::new(path).ends_with(name))
    })?;
    entry["id"].as_str()
}

/// `folder` on the card holds the file `name` with the attribute of
/// [`give_an_attribute`], and no other file.
fn has_its_attribute_and_nothing_is_next_to_it(folder: &Path, name: &str) -> Result<(), Failure> {
    let stored = crate::scenarios::structure::stored_names(folder);
    let read = std::process::Command::new("xattr")
        .args(["-p", ATTRIBUTE])
        .arg(folder.join(name))
        .output_in_turn()?;
    ensure!(
        stored == [format!("._{name}"), name.to_string()]
            && String::from_utf8_lossy(&read.stdout).trim_end() == "a note",
        "{name} lost its attribute, or it is not alone: {stored:?}, {}",
        String::from_utf8_lossy(&read.stderr)
    );
    Ok(())
}

const ATTRIBUTE: &str = "org.example.note";

/// Gives the file an extended attribute, as Finder does with a tag.
fn give_an_attribute(path: &Path) -> Result<(), Failure> {
    let done = std::process::Command::new("xattr")
        .args(["-w", ATTRIBUTE, "a note"])
        .arg(path)
        .output_in_turn()?;
    ensure!(
        done.status.success(),
        "xattr failed: {}",
        String::from_utf8_lossy(&done.stderr)
    );
    Ok(())
}

/// A card that is not the one of the profile, with a file of its own.
fn other_card(ctx: &Ctx, fs: ImageFs) -> Result<DiskImage, Failure> {
    let mut other = DiskImage::create(&ctx.sandbox.root, "other-card", 40, fs)?;
    write_file(
        &other.mount_point.join("only-in-other.txt"),
        "another card\n",
    )?;
    other.disconnect()?;
    Ok(other)
}

fn local_root_on_a_read_only_card(ctx: &mut Ctx) -> Result<(), Failure> {
    // The local folder is the top folder of a card whose lock switch is
    // on: no root marker goes into it, and exFAT keeps no creation time
    // for it.
    let mut home = ctx.primary.clone();
    let mut card = DiskImage::create(&ctx.sandbox.root, "card", 40, ImageFs::ExFat)?;
    home.local = card.mount_point.clone();
    let names = ["a.txt", "docs/b.txt"];
    for name in names {
        write_file(&home.local.join(name), format!("{name}\n"))?;
    }
    let mut other = other_card(ctx, ImageFs::ExFat)?;
    card.disconnect()?;
    card.connect_read_only()?;
    ensure!(
        fs::write(home.local.join("probe.txt"), "probe\n").is_err(),
        "the read-only card takes a file"
    );
    ctx.register_home(home.clone());
    ctx.allow_warning("Cannot write the root marker into the local root");
    ctx.configure_scope(&home)?;
    ctx.start_daemon()?;
    for name in names {
        ctx.wait_same_content(
            &home.local.join(name),
            &home.cloud.join(name),
            CONVERGE_TIMEOUT,
        )?;
    }
    ctx.settle(CONVERGE_TIMEOUT)?;
    ensure!(
        crate::logs::contains(&home.daemon_log(), "known_by=volume mark"),
        "the daemon does not know the card by the mark of its volume"
    );

    swap_cards(ctx, &mut card, &mut other, true, &names, &home.cloud)?;
    ctx.settle(CONVERGE_TIMEOUT)?;
    ctx.keep_alive(Box::new(card));
    ctx.keep_alive(Box::new(other));
    Ok(())
}

fn two_names_here_and_one_in_the_cloud(ctx: &mut Ctx) -> Result<(), Failure> {
    use crate::scenarios::cli::answer_with_its_mark;
    use crate::scenarios::modes::{open_decisions, wait_for_a_taken_name};
    let mut home = ctx.primary.clone();
    let disk = DiskImage::create(
        &ctx.sandbox.root,
        "sensitive",
        64,
        ImageFs::ApfsCaseSensitive,
    )?;
    home.local = disk.mount_point.join("sync");
    write_file(&home.local.join("a.txt"), "the first file\n")?;
    write_file(&home.local.join("Docs/one.txt"), "the first folder\n")?;
    ctx.register_home(home.clone());
    ctx.allow_warning("cannot be synced");
    ctx.configure_scope(&home)?;
    ctx.start_daemon()?;
    for name in ["a.txt", "Docs/one.txt"] {
        ctx.wait_same_content(
            &home.local.join(name),
            &home.cloud.join(name),
            CONVERGE_TIMEOUT,
        )?;
    }
    ctx.settle(CONVERGE_TIMEOUT)?;

    write_file(&home.local.join("A.txt"), "the second file\n")?;
    for name in ["docs/two.txt", "docs/three.txt"] {
        write_file(&home.local.join(name), "the second folder\n")?;
    }
    ensure!(
        crate::scenarios::structure::stored_names(&home.local)
            == ["A.txt", "Docs", "a.txt", "docs"],
        "the disk keeps the names apart: {:?}",
        crate::scenarios::structure::stored_names(&home.local)
    );
    wait_for_a_taken_name(ctx, &home.local.join("A.txt"), "a.txt")?;
    let docs = wait_for_a_taken_name(ctx, &home.local.join("docs"), "Docs")?;

    // The first of the two goes on, and the second stays out of it.
    write_file(&home.local.join("a.txt"), "the first file, changed\n")?;
    ctx.wait_same_content(
        &home.local.join("a.txt"),
        &home.cloud.join("a.txt"),
        CONVERGE_TIMEOUT,
    )?;
    ctx.settle(CONVERGE_TIMEOUT)?;
    ensure!(
        crate::scenarios::structure::stored_names(&home.cloud) == ["Docs", "a.txt"]
            && crate::scenarios::structure::stored_names(&home.cloud.join("Docs")) == ["one.txt"],
        "the second name reached the cloud: {:?}",
        crate::scenarios::structure::stored_names(&home.cloud)
    );
    let cli = ctx.cli();
    ensure!(
        open_decisions(&cli)?.len() == 2,
        "one question for each name"
    );

    // Other names, one by hand and one by the answer: both sync, and both questions close.
    fs::rename(home.local.join("A.txt"), home.local.join("b.txt"))?;
    let answer = answer_with_its_mark(&cli, &docs, constants::decision::OPTION_RENAME)?;
    ensure!(answer.success(), "the answer was refused: {answer:?}");
    for name in ["b.txt", "docs (2)/two.txt", "docs (2)/three.txt"] {
        ctx.wait_same_content(
            &home.local.join(name),
            &home.cloud.join(name),
            CONVERGE_TIMEOUT,
        )?;
    }
    ctx.wait_until(CONVERGE_TIMEOUT, "both questions to close", || {
        open_decisions(&cli).is_ok_and(|open| open.is_empty())
    })?;
    ctx.settle(CONVERGE_TIMEOUT)?;
    ensure!(
        crate::scenarios::structure::stored_names(&home.local)
            == ["Docs", "a.txt", "b.txt", "docs (2)"],
        "the names here: {:?}",
        crate::scenarios::structure::stored_names(&home.local)
    );
    ctx.keep_alive(Box::new(disk));
    Ok(())
}

/// Whether a file under `root` that a listing shows holds `content`. The
/// trash of a cloud folder is one of the names with a dot.
fn a_file_holds(root: &Path, content: &str) -> bool {
    let Ok(entries) = fs::read_dir(root) else {
        return false;
    };
    entries.flatten().any(|entry| {
        let path = entry.path();
        !entry.file_name().to_string_lossy().starts_with('.')
            && if path.is_dir() {
                a_file_holds(&path, content)
            } else {
                read_string(&path).is_ok_and(|found| found == content)
            }
    })
}

fn sync_folder_copied_to_a_disk_that_joins_capitals(ctx: &mut Ctx) -> Result<(), Failure> {
    let files = [
        ("A.txt", "the file with a capital\n"),
        ("a.txt", "the other file\n"),
    ];
    ctx.allow_warning("cannot be synced");
    ctx.allow_warning("differ only by case");
    ctx.allow_warning("collides with a differently-cased local file");
    ctx.allow_warning("Resolved concurrent divergence by keeping both versions");
    ctx.allow_warning("has names that one side cannot hold");
    ctx.set_oracle(OracleMode::Skip(
        "one side holds two names that are one name on the other side".to_string(),
    ));
    for copied in ["local", "cloud"] {
        let mut home = ctx.new_home(&format!("copied-{copied}"))?;
        let root = ctx.sandbox.root.clone();
        let apart = |name: &str| {
            let name = format!("{copied}-{name}");
            DiskImage::create(&root, &name, 64, ImageFs::ApfsCaseSensitive)
        };
        let (mut here, mut there) = (apart("here")?, apart("there")?);
        home.local = here.mount_point.join("sync");
        home.cloud = there.mount_point.join("Vapor");
        for (name, content) in files {
            write_file(&home.local.join(name), content)?;
        }
        ctx.register_home(home.clone());
        ctx.configure_scope(&home)?;
        let daemon = ctx.start_daemon_in(&home, ctx.paths.daemon_kind, false)?;
        for (name, content) in files {
            ctx.wait_until(CONVERGE_TIMEOUT, "both files in the cloud", || {
                read_string(&home.cloud.join(name)).is_ok_and(|found| found == content)
            })?;
        }
        ctx.settle_home(&home, Duration::from_secs(3), CONVERGE_TIMEOUT)?;
        ctx.stop_daemon(daemon)?;

        let before = if copied == "local" {
            &mut here
        } else {
            &mut there
        };
        let mut joined = DiskImage::create(
            &ctx.sandbox.root,
            &format!("{copied}-joined"),
            64,
            ImageFs::Apfs,
        )?;
        let done = std::process::Command::new("cp")
            .arg("-Rp")
            .arg(format!("{}/", before.mount_point.display()))
            .arg(&joined.mount_point)
            .output_in_turn()?;
        joined.disconnect()?;
        before.disconnect()?;
        joined.mount_point = before.mount_point.clone();
        joined.connect()?;
        let folder = if copied == "local" {
            &home.local
        } else {
            &home.cloud
        };
        let names = crate::scenarios::structure::stored_names(folder);
        let marker = folder.join(constants::provider::ROOT_MARKER_FILE_NAME);
        ensure!(
            names.len() == 1 && marker.exists(),
            "the copy holds the marker and one file: {names:?}, {}",
            String::from_utf8_lossy(&done.stderr)
        );

        let daemon = ctx.start_daemon_in(&home, ctx.paths.daemon_kind, false)?;
        let both_are_on =
            |side: &Path| files.iter().all(|(_, content)| a_file_holds(side, content));
        ctx.wait_until(CONVERGE_TIMEOUT, "both contents on both sides", || {
            both_are_on(&home.local) && both_are_on(&home.cloud)
        })?;
        ctx.settle_home(&home, Duration::from_secs(3), CONVERGE_TIMEOUT)?;
        let cli = ctx.cli_for(&home);
        let open = || crate::scenarios::modes::open_decisions(&cli);
        // Questions about the two files are right: one name holds both.
        let mut about_the_files = vec![
            constants::decision::KIND_CONFLICT,
            constants::decision::KIND_UNSYNCABLE_NAME,
        ];
        if copied == "local" {
            // The second file is here as a copy, and the daemon looks for one every five seconds.
            about_the_files.push(constants::decision::KIND_FOLDER_NAMES);
            let [capital, small] = files.map(|(name, _)| name);
            let asks_about_it = |asked: &serde_json::Value| {
                let names = &asked["evidence"]["names"];
                let is_it = |name: &str, next_to: &str| {
                    let it = &names[0];
                    it["name"] == name && it["nextTo"] == next_to && it["why"] == "spelling"
                };
                asked["kind"] == constants::decision::KIND_FOLDER_NAMES
                    && names.as_array().is_some_and(|names| names.len() == 1)
                    && names[0]["side"] == "local"
                    && (is_it(capital, small) || is_it(small, capital))
            };
            ctx.wait_until(
                CONVERGE_TIMEOUT,
                "the question about the second file",
                || open().is_ok_and(|open| open.iter().any(asks_about_it)),
            )?;
        }
        ensure!(
            both_are_on(&home.local) && both_are_on(&home.cloud),
            "a content left with the {copied} folder on another disk"
        );
        let trash = cli.json(&["trash", "list", "--json"])?;
        ensure!(
            trash["entries"].as_array().is_some_and(Vec::is_empty),
            "a file of this device went to the trash: {trash}"
        );
        let asked = open()?;
        ensure!(
            asked
                .iter()
                .all(|open| about_the_files.iter().any(|kind| open["kind"] == *kind)),
            "Vapor asks about more than the two files: {asked:?}"
        );
        ctx.stop_daemon(daemon)?;
        for disk in [here, there, joined] {
            ctx.keep_alive(Box::new(disk));
        }
    }
    Ok(())
}

fn move_into_a_name_that_the_cloud_folder_has(ctx: &mut Ctx) -> Result<(), Failure> {
    use crate::scenarios::modes::{open_decisions, wait_for_a_taken_name};
    use crate::scenarios::structure::stored_names;
    let mut home = ctx.primary.clone();
    let disk = DiskImage::create(
        &ctx.sandbox.root,
        "sensitive",
        64,
        ImageFs::ApfsCaseSensitive,
    )?;
    home.local = disk.mount_point.join("sync");
    write_file(&home.local.join(".vaporignore"), "Photos/\n*.hidden\n")?;
    let synced = [
        "notes.txt",
        "Trip/plan.txt",
        "Docs/stays.txt",
        "Docs/moves.txt",
        "Docs/Plans/plan.txt",
        "todo.txt",
        "Work/report.txt",
        "Notes/one.txt",
        "Notes/two.txt",
        "Notes/three.txt",
        "Plans/keep.txt",
        "Plans/gone-for-good.txt",
        "Bills/may.txt",
        "Bills/june.txt",
    ];
    for name in synced {
        write_file(&home.local.join(name), format!("the content of {name}\n"))?;
    }
    write_file(&home.cloud.join("Photos/there.txt"), "out of sync there\n")?;
    ctx.register_home(home.clone());
    ctx.allow_warning("cannot be synced");
    ctx.configure_scope(&home)?;
    let first = ctx.start_daemon()?;
    for name in synced {
        ctx.wait_same_content(
            &home.local.join(name),
            &home.cloud.join(name),
            CONVERGE_TIMEOUT,
        )?;
    }
    ctx.settle(CONVERGE_TIMEOUT)?;

    let (photos, docs) = (home.local.join("photos"), home.local.join("docs"));
    fs::create_dir(&photos)?;
    fs::create_dir(&docs)?;
    fs::rename(home.local.join("notes.txt"), photos.join("notes.txt"))?;
    fs::rename(home.local.join("Trip"), photos.join("Trip"))?;
    fs::rename(home.local.join("Docs/moves.txt"), docs.join("moves.txt"))?;
    fs::rename(home.local.join("Docs/Plans"), docs.join("Plans"))?;
    // This folder is renamed, so the cloud folder takes the new name.
    fs::rename(home.local.join("Work"), home.local.join("work"))?;
    fs::rename(
        home.local.join("todo.txt"),
        home.local.join("work/todo.txt"),
    )?;
    // This one gets another name, and one of its files goes into a new
    // folder that has the old name in other capitals.
    fs::rename(home.local.join("Notes"), home.local.join("Archive"))?;
    fs::create_dir(home.local.join("notes"))?;
    fs::rename(
        home.local.join("Archive/one.txt"),
        home.local.join("notes/one.txt"),
    )?;
    // And this one is removed after one of its files left it.
    fs::create_dir(home.local.join("plans"))?;
    fs::rename(
        home.local.join("Plans/keep.txt"),
        home.local.join("plans/keep.txt"),
    )?;
    fs::remove_dir_all(home.local.join("Plans"))?;
    for name in ["notes.txt", "Trip/plan.txt"] {
        ctx.wait_absent(&home.cloud.join(name), CONVERGE_TIMEOUT)?;
    }
    // Work can wait without end behind a folder that lost its name, so
    // the names are looked at first.
    let settled = ctx.settle(CONVERGE_TIMEOUT);
    ensure!(
        !photos.join("there.txt").exists(),
        "a file that a rule hides in the cloud came to this device"
    );
    let names = stored_names(&home.cloud);
    ensure!(
        names.contains(&"Photos".to_string()) && names.contains(&"Docs".to_string()),
        "a cloud folder lost its name: {names:?}"
    );
    settled?;
    ctx.wait_until(
        CONVERGE_TIMEOUT,
        "what moved to leave Docs in the cloud",
        || {
            ["Docs/moves.txt", "Docs/Plans/plan.txt"]
                .iter()
                .all(|name| !home.cloud.join(name).exists())
        },
    )?;
    ensure!(
        home.cloud.join("Docs/stays.txt").is_file(),
        "the file that stayed left the cloud"
    );
    ensure!(
        stored_names(&home.cloud.join("Photos")) == ["there.txt"],
        "something moved into the hidden folder: {:?}",
        stored_names(&home.cloud.join("Photos"))
    );
    ensure!(
        home.local.join("Docs/stays.txt").is_file(),
        "the file that stayed left this device"
    );
    wait_for_a_taken_name(ctx, &photos, "Photos")?;
    wait_for_a_taken_name(ctx, &docs, "Docs")?;
    let holds = |folder: &str, files: &[&str]| {
        stored_names(&home.cloud).contains(&folder.to_string())
            && stored_names(&home.cloud.join(folder)) == files
    };
    for (folder, files) in [
        ("work", ["report.txt", "todo.txt"].as_slice()),
        ("Archive", ["three.txt", "two.txt"].as_slice()),
        ("notes", ["one.txt"].as_slice()),
        ("plans", ["keep.txt"].as_slice()),
    ] {
        ctx.wait_until(
            CONVERGE_TIMEOUT,
            &format!("{folder} to hold {files:?} and no other file in the cloud"),
            || holds(folder, files),
        )?;
    }
    ensure!(
        stored_names(&home.local.join("plans")) == ["keep.txt"],
        "a removed file came back: {:?}",
        stored_names(&home.local.join("plans"))
    );
    ensure!(
        open_decisions(&ctx.cli())?.len() == 2,
        "the folders that the user renamed ask nothing"
    );

    // One of the two names goes, on each side one: what moved syncs.
    fs::rename(home.cloud.join("Photos"), home.cloud.join("Pictures"))?;
    fs::rename(&docs, home.local.join("papers"))?;
    for name in [
        "photos/notes.txt",
        "photos/Trip/plan.txt",
        "papers/moves.txt",
        "papers/Plans/plan.txt",
    ] {
        ctx.wait_same_content(
            &home.local.join(name),
            &home.cloud.join(name),
            CONVERGE_TIMEOUT,
        )?;
    }
    ctx.wait_exists(&home.local.join("Pictures/there.txt"), CONVERGE_TIMEOUT)?;
    let cli = ctx.cli();
    ctx.wait_until(CONVERGE_TIMEOUT, "both questions to close", || {
        open_decisions(&cli).is_ok_and(|open| open.is_empty())
    })?;
    ctx.settle(CONVERGE_TIMEOUT)?;

    // While Vapor is off, a folder gets other capitals and new content
    // here, and in the cloud one of its files goes and a hidden one comes.
    // The hidden file keeps the cloud folder, so the user is asked.
    ctx.stop_daemon(first)?;
    let bills = home.local.join("bills");
    fs::rename(home.local.join("Bills"), &bills)?;
    for name in ["may.txt", "june.txt"] {
        write_file(&bills.join(name), format!("the new content of {name}\n"))?;
    }
    fs::remove_file(home.cloud.join("Bills/june.txt"))?;
    write_file(&home.cloud.join("Bills/own.hidden"), "stays there\n")?;
    ctx.start_daemon()?;
    wait_for_a_taken_name(ctx, &bills, "Bills")?;
    ensure!(
        home.cloud.join("Bills/own.hidden").is_file(),
        "the hidden file left the cloud"
    );
    fs::rename(home.cloud.join("Bills"), home.cloud.join("Old"))?;
    fs::remove_file(home.cloud.join("Old/own.hidden"))?;
    for name in ["may.txt", "june.txt"] {
        ctx.wait_same_content(
            &bills.join(name),
            &home.cloud.join("bills").join(name),
            CONVERGE_TIMEOUT,
        )?;
    }
    ctx.settle(CONVERGE_TIMEOUT)?;
    ctx.keep_alive(Box::new(disk));
    Ok(())
}

fn local_root_on_a_full_card(ctx: &mut Ctx) -> Result<(), Failure> {
    // The local folder is the top folder of a FAT32 card with no room
    // left at its first contact: no root marker fits, and FAT32 keeps
    // no creation time for the folder.
    let mut home = ctx.primary.clone();
    let mut card = DiskImage::create(&ctx.sandbox.root, "card", 40, ImageFs::Fat32)?;
    home.local = card.mount_point.clone();
    let names = ["a.txt", "docs/b.txt", "c.txt"];
    for name in names {
        write_file(&home.local.join(name), format!("{name}\n"))?;
    }
    let mut other = other_card(ctx, ImageFs::Fat32)?;
    // In the folder that Vapor keeps on a volume, which never syncs.
    let filler = home
        .local
        .join(constants::runtime::VAPOR_DIRECTORY_NAME)
        .join("filler.bin");
    fs::create_dir_all(filler.parent().expect("the filler has a folder"))?;
    fill_volume(&filler)?;
    // A write that fails can leave an empty file.
    let probe = home.local.join("probe.txt");
    let fits = fs::write(&probe, "probe\n").is_ok();
    let _ = fs::remove_file(&probe);
    ensure!(!fits, "the full card still takes a small file");
    ctx.register_home(home.clone());
    ctx.allow_warning("Cannot write the root marker into the local root");
    ctx.configure_scope(&home)?;
    ctx.start_daemon()?;
    for name in names {
        ctx.wait_same_content(
            &home.local.join(name),
            &home.cloud.join(name),
            CONVERGE_TIMEOUT,
        )?;
    }
    ctx.settle(CONVERGE_TIMEOUT)?;
    let cli = ctx.cli();
    ensure!(
        cli.status().is_some_and(|status| status
            .profiles
            .iter()
            .all(|profile| !profile.local_root_full)),
        "the profile waits for room on a card that it knows by its volume"
    );
    ensure!(
        crate::logs::contains(&home.daemon_log(), "known_by=volume mark"),
        "the daemon does not know the card by the mark of its volume"
    );
    let marker = home.local.join(constants::provider::ROOT_MARKER_FILE_NAME);
    ensure!(!marker.exists(), "a root marker fit on a full card");

    swap_cards(ctx, &mut card, &mut other, false, &names, &home.cloud)?;

    // Room comes back. The marker lands at a check, with no question.
    fs::remove_file(&filler)?;
    ctx.wait_exists(&marker, Duration::from_secs(60))?;
    let mark = ctx.mark();
    write_file(&home.local.join("after.txt"), "after the marker\n")?;
    ctx.converge_from(&mark, 1, CONVERGE_TIMEOUT)?;
    ctx.wait_exists(&home.cloud.join("after.txt"), CONVERGE_TIMEOUT)?;
    ctx.settle(CONVERGE_TIMEOUT)?;
    ctx.keep_alive(Box::new(card));
    ctx.keep_alive(Box::new(other));
    Ok(())
}

/// A profile with one of its two folders on a card.
struct OnACard {
    id: String,
    local: PathBuf,
    cloud: PathBuf,
}

/// The entry of the trash at `location` for the file `name` of the
/// profile `id`.
pub(super) fn trash_entry_of(cli: &Cli, id: &str, location: &str, name: &str) -> Option<String> {
    cli.json(&["trash", "list", "--location", location, "--json"])
        .ok()?["entries"]
        .as_array()?
        .iter()
        .find(|entry| {
            entry["profileId"] == id
                && entry["originalPath"]
                    .as_str()
                    .is_some_and(|path| Path::new(path).ends_with(name))
        })
        .and_then(|entry| entry["id"].as_str().map(str::to_string))
}

fn sync_root_on_a_card(ctx: &mut Ctx) -> Result<(), Failure> {
    const EDIT_HERE: &str = "the edit of this device\n";
    const EDIT_IN_THE_CLOUD: &str = "an edit in the cloud folder\n";
    let mut profiles = Vec::new();
    for (kind, fs) in [("exfat", ImageFs::ExFat), ("fat32", ImageFs::Fat32)] {
        let card = DiskImage::create(&ctx.sandbox.root, kind, 64, fs)?;
        for side in ["cloud", "local"] {
            let here = ctx
                .sandbox
                .root
                .join(format!("{side}-on-{kind}-other-side"));
            let on_the_card = card.mount_point.join(side);
            let (local, cloud) = if side == "cloud" {
                (here, on_the_card)
            } else {
                (on_the_card, here)
            };
            profiles.push(OnACard {
                id: format!("{side}-on-{kind}"),
                local,
                cloud,
            });
        }
        ctx.keep_alive(Box::new(card));
    }
    let entries: Vec<serde_json::Value> = profiles
        .iter()
        .map(|profile| {
            serde_json::json!({
                "id": profile.id,
                "localRoot": profile.local.to_string_lossy(),
                "cloudRoot": profile.cloud.to_string_lossy(),
            })
        })
        .collect();
    let cli = ctx.cli();
    cli.config_set("profiles", &serde_json::Value::from(entries).to_string())?;
    let first = ctx.start_daemon()?;

    // Each step is made in every profile before the first wait.
    let in_each = |step: &dyn Fn(&OnACard) -> Result<(), Failure>| -> Result<(), Failure> {
        profiles.iter().try_for_each(|profile| {
            step(profile).map_err(|failure| Failure::new(format!("{}: {failure}", profile.id)))
        })
    };
    in_each(&|p| {
        write_file(&p.local.join("changed.txt"), "one\n")?;
        write_file(&p.local.join("removed.txt"), "removed here\n")?;
        write_file(&p.local.join("docs/in.txt"), "in a folder\n")?;
        write_file(&p.local.join("album/photo.txt"), "a photo\n")
    })?;
    in_each(&|p| {
        for name in [
            "changed.txt",
            "removed.txt",
            "docs/in.txt",
            "album/photo.txt",
        ] {
            ctx.wait_same_content(&p.local.join(name), &p.cloud.join(name), CONVERGE_TIMEOUT)?;
        }
        Ok(())
    })?;
    in_each(&|p| ctx.settle_profile(&p.id, CONVERGE_TIMEOUT))?;

    // A change, a new name of a file, and a new name of a folder on
    // either side.
    in_each(&|p| {
        write_file(&p.local.join("changed.txt"), "two, and longer\n")?;
        fs::rename(p.local.join("docs"), p.local.join("papers"))?;
        fs::rename(p.cloud.join("album"), p.cloud.join("pictures"))?;
        Ok(())
    })?;
    in_each(&|p| {
        ctx.wait_same_content(
            &p.local.join("changed.txt"),
            &p.cloud.join("changed.txt"),
            CONVERGE_TIMEOUT,
        )?;
        ctx.wait_exists(&p.cloud.join("papers/in.txt"), CONVERGE_TIMEOUT)?;
        ctx.wait_absent(&p.cloud.join("docs"), CONVERGE_TIMEOUT)?;
        ctx.wait_exists(&p.local.join("pictures/photo.txt"), CONVERGE_TIMEOUT)?;
        ctx.wait_absent(&p.local.join("album"), CONVERGE_TIMEOUT)
    })?;
    in_each(&|p| ctx.settle_profile(&p.id, CONVERGE_TIMEOUT))?;
    in_each(&|p| {
        fs::rename(p.local.join("changed.txt"), p.local.join("renamed.txt"))?;
        fs::remove_file(p.local.join("removed.txt"))?;
        fs::remove_file(p.cloud.join("pictures/photo.txt"))?;
        Ok(())
    })?;
    in_each(&|p| {
        ctx.wait_exists(&p.cloud.join("renamed.txt"), CONVERGE_TIMEOUT)?;
        ctx.wait_absent(&p.cloud.join("changed.txt"), CONVERGE_TIMEOUT)?;
        ctx.wait_absent(&p.cloud.join("removed.txt"), CONVERGE_TIMEOUT)?;
        ctx.wait_absent(&p.local.join("pictures/photo.txt"), CONVERGE_TIMEOUT)
    })?;

    // Each side kept what the other one removed.
    in_each(&|p| {
        for (location, name, back) in [
            ("cloud", "removed.txt", p.local.join("removed.txt")),
            ("device", "photo.txt", p.cloud.join("pictures/photo.txt")),
        ] {
            let entry = || trash_entry_of(&cli, &p.id, location, name);
            ctx.wait_until(CONVERGE_TIMEOUT, "the trash to list the file", || {
                entry().is_some()
            })?;
            let entry = entry().ok_or_else(|| Failure::new(format!("{name} left the trash")))?;
            cli.json(&[
                "trash",
                "restore",
                &entry,
                "--profile",
                &p.id,
                "--location",
                location,
                "--json",
            ])?;
            ctx.wait_exists(&back, CONVERGE_TIMEOUT)?;
        }
        Ok(())
    })?;
    in_each(&|p| ctx.settle_profile(&p.id, CONVERGE_TIMEOUT))?;

    // A card keeps no change time of a file, so nothing says for sure that
    // no program wrote into an old version. It goes to the trash of the card.
    in_each(&|p| {
        write_file(
            &p.cloud.join("renamed.txt"),
            "three, from the cloud folder\n",
        )
    })?;
    in_each(&|p| {
        ctx.wait_same_content(
            &p.local.join("renamed.txt"),
            &p.cloud.join("renamed.txt"),
            CONVERGE_TIMEOUT,
        )?;
        ctx.settle_profile(&p.id, CONVERGE_TIMEOUT)?;
        let entry = || trash_entry_of(&cli, &p.id, "device", "renamed.txt");
        if !p.id.starts_with("local-on-") {
            ensure!(entry().is_none(), "nobody had the old version open");
            return Ok(());
        }
        ctx.wait_until(CONVERGE_TIMEOUT, "the old version in the trash", || {
            entry().is_some()
        })?;
        let entry = entry().ok_or_else(|| Failure::new("the old version left the trash"))?;
        let payload = p
            .local
            .parent()
            .and_then(|card| ctx.primary.volume_trash(card))
            .ok_or_else(|| Failure::new("the card has no trash"))?
            .join(&p.id)
            .join(entry)
            .join("renamed.txt");
        ensure!(
            read_string(&payload)? == "two, and longer\n",
            "the trash of the card holds another version"
        );
        Ok(())
    })?;

    // An edit on both sides while no daemon runs.
    ctx.stop_daemon(first)?;
    in_each(&|p| {
        write_file(&p.local.join("renamed.txt"), "the edit of this device\n")?;
        write_file(
            &p.cloud.join("renamed.txt"),
            "an edit in the cloud folder\n",
        )
    })?;
    ctx.start_daemon()?;
    in_each(&|p| {
        for root in [&p.local, &p.cloud] {
            // The name and one conflict name, each with a version of its
            // own.
            let versions = || {
                let mut found: Vec<String> = conflict_copies(root, "renamed")
                    .chain([root.join("renamed.txt")])
                    .filter_map(|path| read_string(&path).ok())
                    .collect();
                found.sort();
                found
            };
            ctx.wait_until(
                CONVERGE_TIMEOUT,
                &format!("both versions in {}", root.display()),
                || versions() == [EDIT_IN_THE_CLOUD, EDIT_HERE],
            )?;
        }
        Ok(())
    })?;
    ctx.allow_warning("Resolved concurrent divergence by keeping both versions");
    in_each(&|p| ctx.settle_profile(&p.id, CONVERGE_TIMEOUT))?;

    in_each(&|p| {
        let blocked = cli.json(&["blocked", "--profile", &p.id, "--json"])?;
        ensure!(
            blocked["blocked"] == 0 && blocked["failed"] == 0,
            "a file cannot sync: {blocked}"
        );
        // A card keeps no mode: each file on it reads as executable.
        let oracle = crate::oracle::TreeOracle::new(&crate::oracle::OracleOptions {
            extra_ignore_rules: Vec::new(),
            compare_mode: false,
        })?;
        let report = oracle.compare(&p.local, &p.cloud)?;
        ensure!(report.is_clean(), "{}", report.summary(10));
        Ok(())
    })?;
    ctx.set_oracle(crate::scenario::OracleMode::Skip(
        "profiles use their own roots; compared explicitly above".to_string(),
    ));
    Ok(())
}

/// Longer than the wait for a check of a root, so a folder that the
/// check takes has time to sync.
const PAST_A_ROOT_CHECK: Duration =
    Duration::from_secs(constants::engine::ROOT_CHECK_INTERVAL_SECONDS + 8);

/// Waits until `vapor status --json` says that the profile holds for
/// its local folder, with `flags` on its row, and why.
fn wait_held_local_root(
    ctx: &Ctx,
    local: &Path,
    flags: impl Fn(&vapor_ipc::ProfileStatus) -> bool,
) -> Result<(), Failure> {
    let local = local.display().to_string();
    let cli = ctx.cli();
    wait::wait_until(
        CONVERGE_TIMEOUT,
        "the profile to hold for its local folder",
        || {
            cli.status().is_some_and(|status| {
                status.profiles.iter().any(|profile| {
                    flags(profile)
                        && profile.run.state == "error"
                        && profile.run.reason.contains(&local)
                })
            })
        },
    )
}

fn read_only_local_root_holds(ctx: &mut Ctx) -> Result<(), Failure> {
    let mut home = ctx.primary.clone();
    let mut card = DiskImage::create(&ctx.sandbox.root, "card", 40, ImageFs::Fat32NoSerial)?;
    home.local = card.mount_point.clone();
    let names = ["a.txt", "docs/b.txt"];
    for name in names {
        write_file(&home.local.join(name), format!("{name}\n"))?;
    }
    let only_in_cloud = home.cloud.join("only-in-cloud.txt");
    write_file(&only_in_cloud, "cloud\n")?;
    // FAT32 keeps no mode: each file on the card reads as executable.
    crate::scenarios::sync::set_mode(&only_in_cloud, 0o755)?;
    let mut other = other_card(ctx, ImageFs::Fat32NoSerial)?;
    card.disconnect()?;
    card.connect_read_only()?;
    ctx.register_home(home.clone());
    ctx.allow_warning("Nothing tells the local root from another folder");
    ctx.allow_warning("Sync root is missing");
    ctx.configure_scope(&home)?;
    ctx.start_daemon_in(&home, ctx.paths.daemon_kind, false)?;
    wait::hold_for(
        PAST_A_ROOT_CHECK,
        "nothing goes from the read-only card to the cloud",
        || names.iter().all(|name| !home.cloud.join(name).exists()),
    )?;
    wait_held_local_root(ctx, &home.local, |profile| {
        profile.local_root_unknown && !profile.local_root_full
    })?;

    // The user turns the write protection off for one connection.
    let marker = home.local.join(constants::provider::ROOT_MARKER_FILE_NAME);
    card.disconnect()?;
    card.connect()?;
    ctx.wait_exists(&marker, CONVERGE_TIMEOUT)?;
    for name in names.iter().chain(&["only-in-cloud.txt"]) {
        ctx.wait_same_content(
            &home.local.join(name),
            &home.cloud.join(name),
            CONVERGE_TIMEOUT,
        )?;
    }
    let cli = ctx.cli();
    cli.wait_run_state("running", CONVERGE_TIMEOUT)?;
    ctx.settle(CONVERGE_TIMEOUT)?;

    // Read-only again, the card is known by its marker. A file that the
    // user put on it before goes up from the read-only card: the pause
    // keeps it off the cloud until then.
    cli.ok(&["pause"])?;
    write_file(&home.local.join("later.txt"), "later\n")?;
    card.disconnect()?;
    card.connect_read_only()?;
    cli.ok(&["resume"])?;
    ctx.wait_same_content(
        &home.local.join("later.txt"),
        &home.cloud.join("later.txt"),
        CONVERGE_TIMEOUT,
    )?;
    wait::hold_for(
        PAST_A_ROOT_CHECK,
        "the cloud keeps the files of the card",
        || names.iter().all(|name| home.cloud.join(name).is_file()),
    )?;
    wait_no_open_question(&cli, "no question about the card with its marker")?;
    cli.wait_run_state("running", CONVERGE_TIMEOUT)?;
    ensure!(
        cli.status().is_some_and(|status| status
            .profiles
            .iter()
            .all(|profile| !profile.local_root_unknown)),
        "the profile still holds for a card that has its marker"
    );

    swap_cards(ctx, &mut card, &mut other, true, &names, &home.cloud)?;
    ctx.settle(CONVERGE_TIMEOUT)?;
    ctx.keep_alive(Box::new(card));
    ctx.keep_alive(Box::new(other));
    Ok(())
}

fn held_local_root_ejected(ctx: &mut Ctx) -> Result<(), Failure> {
    let mut home = ctx.primary.clone();
    let mut card = DiskImage::create(&ctx.sandbox.root, "card", 40, ImageFs::Fat32NoSerial)?;
    home.local = card.mount_point.clone();
    write_file(&home.local.join("a.txt"), "a\n")?;
    let uploaded = home.cloud.join("a.txt");
    let only_in_cloud = home.cloud.join("only-in-cloud.txt");
    write_file(&only_in_cloud, "cloud\n")?;
    let cloud_is_untouched = || only_in_cloud.is_file() && !uploaded.exists();
    let filler = home
        .local
        .join(constants::runtime::VAPOR_DIRECTORY_NAME)
        .join("filler.bin");
    fs::create_dir_all(filler.parent().expect("the filler has a folder"))?;
    fill_volume(&filler)?;
    ctx.register_home(home.clone());
    ctx.allow_warning("A one-way mode needs the user's confirmation");
    ctx.allow_warning("Nothing tells the local root from another folder");
    ctx.allow_warning("Sync root is missing");
    // The folder of the mount point is there a moment before the disk.
    ctx.allow_warning("Sync root replaced");
    ctx.configure_scope(&home)?;
    let cli = ctx.cli();
    cli.config_set(
        constants::config::KEY_SYNC_MODE,
        constants::sync_mode::PUSH_ONLY,
    )?;
    ctx.start_daemon_in(&home, ctx.paths.daemon_kind, false)?;
    ctx.confirm_one_way(&home)?;
    wait_held_local_root(ctx, &home.local, |profile| profile.local_root_full)?;

    // The card is ejected. An empty folder in its place would be the
    // source of the mirror.
    card.disconnect()?;
    wait::hold_for(
        PAST_A_ROOT_CHECK,
        "the cloud keeps its file, and no folder comes in place of the card",
        || cloud_is_untouched() && !home.local.exists(),
    )?;
    crate::scenarios::resilience::wait_open_decision(
        &cli,
        constants::decision::KIND_ROOT_MISSING,
        Duration::from_secs(60),
    )?;

    // The card is back, and has room for the marker.
    card.connect()?;
    fs::remove_file(&filler)?;
    ctx.wait_exists(
        &home.local.join(constants::provider::ROOT_MARKER_FILE_NAME),
        CONVERGE_TIMEOUT,
    )?;
    crate::scenarios::resilience::wait_open_decision(
        &cli,
        constants::decision::KIND_ONE_WAY_MODE,
        Duration::from_secs(60),
    )?;
    wait::hold_for(
        Duration::from_secs(5),
        "the mirror waits for its confirmation",
        cloud_is_untouched,
    )?;
    ctx.confirm_one_way(&home)?;
    ctx.wait_absent(&only_in_cloud, CONVERGE_TIMEOUT)?;
    ctx.wait_exists(&uploaded, CONVERGE_TIMEOUT)?;
    ctx.settle(CONVERGE_TIMEOUT)?;
    ctx.keep_alive(Box::new(card));
    Ok(())
}

fn local_root_on_a_full_disk(ctx: &mut Ctx) -> Result<(), Failure> {
    // The local folder is on a disk with no room left at its first
    // contact, so its root marker cannot be written.
    let mut home = ctx.primary.clone();
    let mut image = DiskImage::create(&ctx.sandbox.root, "local-volume", 64, ImageFs::Apfs)?;
    home.local = image.mount_point.join("local");
    let names = ["a.txt", "docs/b.txt", "c.txt"];
    for name in names {
        write_file(&home.local.join(name), format!("{name}\n"))?;
    }
    ctx.register_home(home.clone());
    let filler = image.mount_point.join("filler.bin");
    fill_volume(&filler)?;
    let probe = image.mount_point.join("probe.txt");
    if fs::write(&probe, "probe\n").is_ok() {
        let _ = fs::remove_file(&probe);
        return Err(Failure::new("the full disk image still takes a small file"));
    }
    ctx.allow_warning("Cannot write the root marker into the local root");
    ctx.configure_scope(&home)?;
    ctx.start_daemon()?;
    for name in names {
        ctx.wait_same_content(
            &home.local.join(name),
            &home.cloud.join(name),
            CONVERGE_TIMEOUT,
        )?;
    }
    ctx.settle(CONVERGE_TIMEOUT)?;
    let marker = home.local.join(constants::provider::ROOT_MARKER_FILE_NAME);
    ensure!(!marker.exists(), "a root marker fit on a full disk");

    // The disk goes, and another folder takes its place at the path.
    ctx.allow_warning("Sync root is missing");
    ctx.allow_warning("Local root is missing");
    ctx.allow_warning("Sync root replaced");
    ctx.allow_warning("Sync root changed while its question was open");
    image.disconnect()?;
    write_file(&home.local.join("only-in-second.txt"), "another folder\n")?;
    let cli = ctx.cli();
    crate::scenarios::resilience::wait_open_decision(
        &cli,
        constants::decision::KIND_ROOT_REPLACED,
        Duration::from_secs(60),
    )?;
    wait::hold_for(
        Duration::from_secs(5),
        "the cloud keeps the files of the first folder",
        || {
            names.iter().all(|name| home.cloud.join(name).is_file())
                && !home.cloud.join("only-in-second.txt").exists()
        },
    )?;
    ensure!(
        !marker.exists(),
        "a root marker went into a folder that the profile did not adopt"
    );

    // The folder comes back, on a disk that is still full: the question
    // goes, and sync goes on with no marker.
    fs::remove_dir_all(&home.local)?;
    image.connect()?;
    wait_no_open_question(&cli, "the question to go when the folder is back")?;
    cli.wait_run_state("running", CONVERGE_TIMEOUT)?;

    // Room comes back. The marker lands at a check, with no question.
    fs::remove_file(&filler)?;
    ctx.wait_exists(&marker, Duration::from_secs(60))?;
    let mark = ctx.mark();
    write_file(&home.local.join("after.txt"), "after the marker\n")?;
    ctx.converge_from(&mark, 1, CONVERGE_TIMEOUT)?;
    ctx.wait_exists(&home.cloud.join("after.txt"), CONVERGE_TIMEOUT)?;
    ctx.settle(CONVERGE_TIMEOUT)?;
    ctx.keep_alive(Box::new(image));
    Ok(())
}

fn local_disk_leaves(ctx: &mut Ctx) -> Result<(), Failure> {
    let home = ctx.primary.clone();
    let edited = home.local.join("docs/edited.txt");
    let removed = home.local.join("docs/removed.txt");
    write_file(&edited, "the first version\n")?;
    write_file(&removed, "to be removed\n")?;
    ctx.configure_scope(&home)?;
    ctx.start_daemon()?;
    let cloud_edited = home.cloud.join("docs/edited.txt");
    let cloud_removed = home.cloud.join("docs/removed.txt");
    ctx.wait_same_content(&edited, &cloud_edited, CONVERGE_TIMEOUT)?;
    ctx.wait_same_content(&removed, &cloud_removed, CONVERGE_TIMEOUT)?;
    ctx.settle(CONVERGE_TIMEOUT)?;

    // A disk is mounted at `docs` of this device, over the synced
    // files. An edit in the cloud has no copy here to go to.
    let mut image = DiskImage::create_at(
        &ctx.sandbox.root.join("over-docs.dmg"),
        &home.local.join("docs"),
        "overdocs",
        16,
        ImageFs::Plain,
    )?;
    write_file(&cloud_edited, "edited while the disk was there\n")?;
    wait::hold_for(Duration::from_secs(8), "the edit lands on no disk", || {
        !image.mount_point.join("edited.txt").exists()
    })?;
    ctx.settle(CONVERGE_TIMEOUT)?;
    // A scan of everything while the disk is there, as the daily one:
    // it marks the rows of the hidden files as no evidence of a
    // deletion.
    ctx.cli().reconcile()?;
    ctx.settle(CONVERGE_TIMEOUT)?;
    ensure!(
        !image.mount_point.join("edited.txt").exists(),
        "the scan wrote on the disk"
    );

    // The disk leaves. Nobody asks for a scan.
    image.detach()?;
    ctx.wait_same_content(&edited, &cloud_edited, Duration::from_secs(60))?;
    ctx.settle(CONVERGE_TIMEOUT)?;

    // The files are in sync again: a removal here is a removal.
    fs::remove_file(&removed)?;
    ctx.wait_absent(&cloud_removed, Duration::from_secs(60))?;
    ctx.settle(CONVERGE_TIMEOUT)?;
    ensure!(!removed.exists(), "the removed file came back");
    Ok(())
}

fn disk_there_before_the_daemon(ctx: &mut Ctx) -> Result<(), Failure> {
    let home = ctx.primary.clone();
    let docs = home.local.join("docs");
    let cloud_docs = home.cloud.join("docs");
    for name in ["edited.txt", "removed.txt", "sub/deep.txt"] {
        write_file(&docs.join(name), format!("the first version of {name}\n"))?;
    }
    ctx.configure_scope(&home)?;
    let first = ctx.start_daemon()?;
    for name in ["edited.txt", "removed.txt", "sub/deep.txt"] {
        ctx.wait_same_content(&docs.join(name), &cloud_docs.join(name), CONVERGE_TIMEOUT)?;
    }
    ctx.settle(CONVERGE_TIMEOUT)?;
    ctx.stop_daemon(first)?;

    // A disk is mounted at `docs` while no daemon runs, as one that is
    // there before the user signs in. The daemon that starts now finds
    // the disk at the path, so the folder under it gets no watch.
    let mut image = DiskImage::create_at(
        &ctx.sandbox.root.join("over-docs.dmg"),
        &docs,
        "overdocs",
        16,
        ImageFs::Plain,
    )?;
    write_file(&docs.join("of-the-disk.txt"), "disk\n")?;
    ctx.start_daemon()?;
    write_file(
        &cloud_docs.join("edited.txt"),
        "edited while the disk was there\n",
    )?;
    wait::hold_for(Duration::from_secs(8), "the edit lands on no disk", || {
        !docs.join("edited.txt").exists()
    })?;
    ctx.settle(CONVERGE_TIMEOUT)?;

    // The disk leaves. Nobody asks for a scan.
    image.detach()?;
    ctx.wait_same_content(
        &docs.join("edited.txt"),
        &cloud_docs.join("edited.txt"),
        Duration::from_secs(60),
    )?;
    ctx.settle(CONVERGE_TIMEOUT)?;

    // The walk that brought the edit is over. What happens now, only the
    // watcher reports.
    for name in ["new.txt", "sub/deep.txt"] {
        write_file(&docs.join(name), format!("{name} after the disk left\n"))?;
        ctx.wait_same_content(&docs.join(name), &cloud_docs.join(name), CONVERGE_TIMEOUT)?;
    }
    fs::remove_file(docs.join("removed.txt"))?;
    ctx.wait_absent(&cloud_docs.join("removed.txt"), CONVERGE_TIMEOUT)?;
    ctx.settle(CONVERGE_TIMEOUT)?;
    ensure!(
        !docs.join("removed.txt").exists(),
        "the removed file came back"
    );
    ensure!(
        !cloud_docs.join("of-the-disk.txt").exists(),
        "a file of the disk went to the cloud"
    );
    Ok(())
}

fn mirror_keeps_a_subvolume(ctx: &mut Ctx) -> Result<(), Failure> {
    let mut home = ctx.primary.clone();
    let image = DiskImage::create(&ctx.sandbox.root, "local-volume", 256, ImageFs::Btrfs)?;
    home.local = image.mount_point.join("local");
    fs::create_dir_all(&home.local)?;
    ctx.register_home(home.clone());
    write_file(&home.cloud.join("photos/a.txt"), "a photo\n")?;
    write_file(
        &home.cloud.join("photos/album/b.txt"),
        "a photo in an album\n",
    )?;
    write_file(&home.cloud.join("stays.txt"), "stays\n")?;
    ctx.configure_scope(&home)?;
    ctx.cli().config_set("syncMode", "pull-only")?;
    ctx.start_daemon_confirming_one_way()?;
    let cli = ctx.cli();
    let photos = home.local.join("photos");
    ctx.wait_exists(&photos.join("album/b.txt"), CONVERGE_TIMEOUT)?;
    ctx.wait_exists(&home.local.join("stays.txt"), CONVERGE_TIMEOUT)?;
    ctx.settle(CONVERGE_TIMEOUT)?;

    // The user makes a subvolume two folders below `photos`. The daemon
    // is paused, so the mirror does not remove an empty folder that only
    // this device has.
    cli.pause()?;
    let subvolume = photos.join("album/own");
    let made = std::process::Command::new("btrfs")
        .args(["subvolume", "create"])
        .arg(&subvolume)
        .output_in_turn()?;
    ensure!(
        made.status.success(),
        "btrfs subvolume create failed: {}",
        String::from_utf8_lossy(&made.stderr)
    );
    let mine = subvolume.join("mine.txt");
    write_file(&mine, "mine\n")?;
    let mounts = fs::read_to_string("/proc/self/mountinfo")?;
    ensure!(
        !mounts.contains("photos/album/own"),
        "the list of the mounts names the subvolume, so this proves nothing"
    );
    cli.resume()?;

    // The cloud removes the folder. The files that are on the volume of
    // the root go, and the folder that holds the subvolume waits.
    fs::remove_dir_all(home.cloud.join("photos"))?;
    cli.ok(&["reconcile"])?;
    ctx.wait_absent(&photos.join("a.txt"), CONVERGE_TIMEOUT)?;
    ctx.wait_absent(&photos.join("album/b.txt"), CONVERGE_TIMEOUT)?;
    let db = ctx.db();
    ctx.wait_until(
        CONVERGE_TIMEOUT,
        "the removal of the folder to say that it waits",
        || {
            db.rows("SELECT last_error FROM queue_intents WHERE kind = 'apply_remote_delete'")
                .iter()
                .any(|reason| reason.contains("holds a disk that is mounted inside it"))
        },
    )?;
    // Four looks at the least: a wait is 2 seconds.
    wait::hold_for(
        Duration::from_secs(10),
        "the folder stays, with the file of the subvolume",
        || mine.is_file(),
    )?;
    ensure!(
        db.scalar_i64("SELECT COALESCE(MAX(attempt_count), 0) FROM queue_intents") == Some(0),
        "a wait spent an attempt"
    );
    let log = fs::read_to_string(home.daemon_log())?;
    let mut said: Vec<&str> = log
        .lines()
        .filter_map(|line| line.split_once("the removal waits for the disk to leave"))
        .map(|(_, folder)| folder)
        .collect();
    let lines = said.len();
    said.sort_unstable();
    said.dedup();
    ensure!(
        lines > 0 && lines == said.len(),
        "the log says {lines} times that {} folder(s) wait",
        said.len()
    );

    // The subvolume goes, and the folder with it.
    fs::remove_file(&mine)?;
    vapor_platform::fs_ops::remove_empty_folder(&subvolume)?;
    cli.ok(&["reconcile"])?;
    ctx.wait_absent(&photos, Duration::from_secs(90))?;
    ctx.settle(CONVERGE_TIMEOUT)?;
    ensure!(
        home.local.join("stays.txt").is_file(),
        "a file that the cloud still holds was removed"
    );
    ctx.keep_alive(Box::new(image));
    Ok(())
}

fn cloud_disk_leaves(ctx: &mut Ctx) -> Result<(), Failure> {
    let home = ctx.primary.clone();
    let local = home.local.join("docs/notes.txt");
    let cloud = home.cloud.join("docs/notes.txt");
    write_file(&local, "the first version\n")?;
    write_file(&home.local.join("beside.txt"), "beside\n")?;
    ctx.configure_scope(&home)?;
    ctx.start_daemon()?;
    ctx.wait_same_content(&local, &cloud, CONVERGE_TIMEOUT)?;
    ctx.settle(CONVERGE_TIMEOUT)?;

    // A disk is mounted at `docs` of the cloud folder, over the synced
    // copy. An edit on this device has no cloud copy to go to.
    let mut image = DiskImage::create_at(
        &ctx.sandbox.root.join("over-docs.dmg"),
        &home.cloud.join("docs"),
        "overdocs",
        16,
        ImageFs::Plain,
    )?;
    write_file(&local, "edited while the disk was there\n")?;
    wait::hold_for(Duration::from_secs(8), "the edit lands on no disk", || {
        !image.mount_point.join("notes.txt").exists()
    })?;
    ctx.settle(CONVERGE_TIMEOUT)?;

    // The disk leaves. Nobody asks for a scan.
    image.detach()?;
    ctx.wait_same_content(&local, &cloud, Duration::from_secs(60))?;
    ctx.settle(CONVERGE_TIMEOUT)?;
    Ok(())
}

fn upload_under_a_new_disk(ctx: &mut Ctx) -> Result<(), Failure> {
    let home = ctx.primary.clone();
    write_file(&home.local.join("docs/keep.txt"), "kept\n")?;
    ctx.configure_scope(&home)?;
    // 2% of the capacity the sandbox pins: about 250 KB each second. The
    // upload below is in flight for more than a minute then, because a busy
    // Mac can take half a minute to mount a disk.
    let cli = ctx.cli();
    cli.slow_link(r#"{"bandwidthPercent": 2}"#)?;
    // To make a disk can take even longer.
    let mut image = DiskImage::create(&ctx.sandbox.root, "over-docs", 16, ImageFs::Plain)?;
    image.disconnect()?;
    ctx.start_daemon()?;
    let cloud_docs = home.cloud.join("docs");
    ctx.wait_exists(&cloud_docs.join("keep.txt"), CONVERGE_TIMEOUT)?;
    ctx.settle(CONVERGE_TIMEOUT)?;

    let payload: Vec<u8> = (0..24 * MIB).map(|i| (i % 251) as u8).collect();
    let local = home.local.join("docs/big.bin");
    write_file(&local, &payload)?;
    wait::wait_until(
        Duration::from_secs(60),
        "the upload to stage its file in the cloud folder",
        || staged_file_in(&cloud_docs),
    )?;

    // The disk comes over the folder of the staged file while the
    // bytes are sent.
    image.mount_point = cloud_docs.clone();
    image.connect()?;
    // The upload looks for a disk when its last byte is sent, so the rest
    // goes fast now. The queue has the reason for about two seconds, until
    // the next try, so the look for it does not wait for the command.
    let db = ctx.db();
    std::thread::scope(|scope| {
        let faster =
            scope.spawn(|| cli.config_set("resourceLimits", r#"{"bandwidthPercent": 80}"#));
        ctx.wait_until(
            Duration::from_secs(90),
            "the upload to stop for the disk",
            || {
                db.rows("SELECT last_error FROM queue_intents WHERE kind = 'upload'")
                    .iter()
                    .any(|reason| reason.contains("a disk was mounted over the folder"))
            },
        )?;
        faster.join().expect("the command does not panic")
    })?;
    ensure!(
        fs::read_dir(&image.mount_point)?
            .flatten()
            .all(|entry| { entry.file_name().to_string_lossy().starts_with('.') }),
        "the upload wrote on the disk"
    );

    // The daemon waits, so that no new try stages a file, and the disk
    // leaves.
    cli.pause()?;
    cli.wait_run_state("paused", CONVERGE_TIMEOUT)?;
    image.detach()?;
    ensure!(
        !staged_file_in(&cloud_docs),
        "a staged file is left in the cloud folder after the disk left"
    );

    cli.resume()?;
    ctx.wait_same_content(
        &local,
        &home.cloud.join("docs/big.bin"),
        Duration::from_secs(90),
    )?;
    ctx.settle(CONVERGE_TIMEOUT)?;
    Ok(())
}

fn download_waits_for_room(ctx: &mut Ctx) -> Result<(), Failure> {
    // The local folder is on a volume of 64 MiB, so a download leaves a
    // twentieth of it free, about 3.2 MiB. A filler next to the folder,
    // outside the sync scope, takes all but about 12 MiB of the rest.
    let mut home = ctx.primary.clone();
    let image = DiskImage::create(&ctx.sandbox.root, "local-volume", 64, ImageFs::Apfs)?;
    home.local = image.mount_point.join("local");
    fs::create_dir_all(&home.local)?;
    ctx.register_home(home.clone());
    ctx.configure_scope(&home)?;
    ctx.start_daemon()?;
    ctx.settle_home(&home, Duration::from_secs(3), Duration::from_secs(60))?;
    ctx.allow_warning("This device has no room");

    let filler = image.mount_point.join("filler.bin");
    fill_volume_but(&filler, 12 * MIB as u64)?;

    let big_cloud = home.cloud.join("docs/big.bin");
    let small_cloud = home.cloud.join("docs/small.bin");
    let big = home.local.join("docs/big.bin");
    let small = home.local.join("docs/small.bin");
    write_file(&big_cloud, vec![0x5Au8; 16 * MIB])?;
    write_file(&small_cloud, vec![0x3Cu8; MIB])?;

    // The small file fits beside the reserve and comes down.
    ctx.wait_same_content(&small_cloud, &small, CONVERGE_TIMEOUT)?;
    let cli = ctx.cli();
    ctx.wait_until(
        CONVERGE_TIMEOUT,
        "the status to say that the big download waits for room",
        || {
            cli.status().is_some_and(|status| {
                status.run.state == "error"
                    && status.run.reason.starts_with("downloads wait: ")
                    && status.run.reason.contains("docs/big.bin")
            })
        },
    )?;
    let status = cli.status().ok_or("the daemon answers the status")?;
    ensure!(
        status.blocked == 0,
        "a download that waits for room is not a blocked file: {:?}",
        status.blocked_files
    );
    ensure!(!big.exists(), "a download came down with no room for it");
    ensure!(
        !staged_file_in(&home.local.join("docs")),
        "a download that waits for room keeps no payload"
    );
    ensure!(
        ctx.db().failed_intents().unwrap_or(0) == 0,
        "no room on this device must make the download wait, not fail"
    );

    // Room comes back. Nothing asks for a sync: the daemon sees the room.
    fs::remove_file(&filler)?;
    ctx.wait_same_content(&big_cloud, &big, CONVERGE_TIMEOUT)?;
    cli.wait_run_state("running", CONVERGE_TIMEOUT)?;
    ctx.settle(CONVERGE_TIMEOUT)?;
    ctx.keep_alive(Box::new(image));
    Ok(())
}

fn smaller_version_of_a_waiting_upload(ctx: &mut Ctx) -> Result<(), Failure> {
    // The cloud folder is on a volume of 64 MiB, and a filler next to
    // it takes all but about 12 MiB.
    let mut home = ctx.primary.clone();
    let image = DiskImage::create(&ctx.sandbox.root, "cloud-volume", 64, ImageFs::Apfs)?;
    home.cloud = image.mount_point.join("cloud");
    ctx.register_home(home.clone());
    ctx.configure_scope(&home)?;
    ctx.start_daemon()?;
    ctx.settle_home(&home, Duration::from_secs(3), Duration::from_secs(60))?;
    ctx.allow_warning("The cloud has no room");
    fill_volume_but(&image.mount_point.join("filler.bin"), 12 * MIB as u64)?;

    let local = home.local.join("docs/movie.bin");
    let cloud = home.cloud.join("docs/movie.bin");
    write_file(&local, vec![0x5Au8; 24 * MIB])?;
    let cli = ctx.cli();
    ctx.wait_until(
        CONVERGE_TIMEOUT,
        "the status to say that uploads wait",
        || {
            cli.status().is_some_and(|status| {
                status.run.state == "error" && status.run.reason.contains("uploads wait")
            })
        },
    )?;
    ensure!(!cloud.exists(), "an upload got through with no room");

    // The file is removed and a smaller one takes its name. The next
    // try of the wait is 15 minutes away, and nothing asks for a sync.
    fs::remove_file(&local)?;
    write_file(&local, vec![0x3Cu8; 2 * MIB])?;
    let landed = ctx
        .wait_same_content(&local, &cloud, Duration::from_secs(60))
        .and_then(|()| cli.wait_run_state("running", Duration::from_secs(30)));
    if let Err(failure) = landed {
        // The free room of the cloud volume at the end shows whether
        // the volume kept the room of a removed file. The queue rows of
        // the diagnostics show which upload waits, and until when.
        use vapor_platform::VolumeSpace;
        let free = vapor_platform::NativeVolumeSpace
            .reading(&image.mount_point)
            .map_or_else(
                |error| format!("an unread number of bytes ({error})"),
                |reading| format!("{} bytes", reading.available_bytes),
            );
        return Err(Failure::new(format!(
            "{failure}; the cloud volume had {free} free"
        )));
    }
    let db = ctx.db();
    let waiting = db
        .rows("SELECT last_error FROM queue_intents WHERE last_error IS NOT NULL")
        .into_iter()
        .filter(|reason| reason.starts_with(constants::engine::CLOUD_FULL_WAIT_PREFIX))
        .collect::<Vec<_>>();
    ensure!(
        waiting.is_empty(),
        "an upload still waits for room after the file that fits landed: {waiting:?}"
    );
    ensure!(
        db.failed_intents().unwrap_or(0) == 0,
        "a full cloud must make the upload wait, not fail"
    );
    ctx.settle(CONVERGE_TIMEOUT)?;
    ctx.keep_alive(Box::new(image));
    Ok(())
}

fn download_takes_room_from_the_trash(ctx: &mut Ctx) -> Result<(), Failure> {
    // The local folder is on a volume of 64 MiB, so its trash is on
    // that volume too, and a download leaves about 3.2 MiB free.
    let mut home = ctx.primary.clone();
    let image = DiskImage::create(&ctx.sandbox.root, "local-volume", 64, ImageFs::Apfs)?;
    home.local = image.mount_point.join("local");
    fs::create_dir_all(&home.local)?;
    ctx.register_home(home.clone());
    ctx.configure_scope(&home)?;
    ctx.start_daemon()?;
    ctx.settle_home(&home, Duration::from_secs(3), Duration::from_secs(60))?;

    // A file comes down and is removed in the cloud, so its copy on
    // this device goes to the trash and keeps its room.
    let old_cloud = home.cloud.join("docs/old.bin");
    let old = home.local.join("docs/old.bin");
    write_file(&old_cloud, vec![0x11u8; 24 * MIB])?;
    ctx.wait_same_content(&old_cloud, &old, CONVERGE_TIMEOUT)?;
    ctx.settle(CONVERGE_TIMEOUT)?;
    fs::remove_file(&old_cloud)?;
    ctx.wait_absent(&old, CONVERGE_TIMEOUT)?;
    ctx.settle(CONVERGE_TIMEOUT)?;
    let cli = ctx.cli();
    let listed = cli.json(&["trash", "list", "--json"])?;
    ensure!(
        listed["entries"]
            .as_array()
            .is_some_and(|entries| entries.len() == 1),
        "expected one trash entry, got {listed}"
    );

    // About 6 MiB stay free: a 12 MiB download
    // with its reserve fits only with the room of the trash.
    fill_volume_but(&image.mount_point.join("filler.bin"), 6 * MIB as u64)?;
    let new_cloud = home.cloud.join("docs/new.bin");
    let new = home.local.join("docs/new.bin");
    write_file(&new_cloud, vec![0x22u8; 12 * MIB])?;
    ctx.wait_same_content(&new_cloud, &new, CONVERGE_TIMEOUT)?;
    ctx.settle(CONVERGE_TIMEOUT)?;
    cli.wait_run_state("running", CONVERGE_TIMEOUT)?;

    let listed = cli.json(&["trash", "list", "--json"])?;
    ensure!(
        listed["entries"].as_array().is_some_and(Vec::is_empty),
        "the oldest day of the trash must go to make room: {listed}"
    );
    let timeline = cli.json(&["timeline", "--json"])?;
    let gave = timeline["entries"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|entry| entry["kind"] == constants::timeline::KIND_TRASH_ROOM)
        .map(|entry| entry["message"].as_str().unwrap_or_default().to_string())
        .collect::<Vec<_>>();
    ensure!(
        gave.len() == 1 && gave[0].contains("oldest day (24.0 MiB)"),
        "expected one trash-room entry that names one day and its bytes: {gave:?}"
    );
    ensure!(
        !timeline
            .to_string()
            .contains(constants::timeline::KIND_DEVICE_FULL),
        "the download waited for room that the trash had: {timeline}"
    );
    let log = fs::read_to_string(home.daemon_log()).unwrap_or_default();
    ensure!(
        log.lines().any(|line| {
            line.contains("Removed the oldest days of the trash")
                && line.contains("days=1")
                && line.contains(&format!("bytes={}", 24 * MIB))
        }),
        "the daemon log must name the days and the bytes that the trash gave"
    );
    ensure!(
        ctx.db().failed_intents().unwrap_or(0) == 0,
        "no room on this device must not fail a download"
    );
    ctx.keep_alive(Box::new(image));
    Ok(())
}

fn purge_reaches_the_trash_on_a_disk(ctx: &mut Ctx) -> Result<(), Failure> {
    // The local folder is on a disk, so its trash is on that disk.
    let mut home = ctx.primary.clone();
    let image = DiskImage::create(&ctx.sandbox.root, "local-volume", 64, ImageFs::Apfs)?;
    home.local = image.mount_point.join("local");
    fs::create_dir_all(&home.local)?;
    ctx.register_home(home.clone());
    ctx.configure_scope(&home)?;
    let daemon = ctx.start_daemon()?;
    ctx.settle_home(&home, Duration::from_secs(3), Duration::from_secs(60))?;

    let old_cloud = home.cloud.join("docs/old.txt");
    let old = home.local.join("docs/old.txt");
    write_file(&old_cloud, "removed in the cloud\n")?;
    ctx.wait_same_content(&old_cloud, &old, CONVERGE_TIMEOUT)?;
    ctx.settle(CONVERGE_TIMEOUT)?;
    fs::remove_file(&old_cloud)?;
    ctx.wait_absent(&old, CONVERGE_TIMEOUT)?;
    ctx.settle(CONVERGE_TIMEOUT)?;

    let on_disk = home
        .volume_trash(&image.mount_point)
        .ok_or_else(|| Failure::new("vapor.json holds no device id"))?;
    // Each entry is a folder, with its lock file next to it.
    let mine: Vec<PathBuf> = fs::read_dir(on_disk.join(constants::profile::DEFAULT_PROFILE_ID))?
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.is_dir())
        .collect();
    ensure!(
        mine.len() == 1,
        "expected one entry in the folder of this install in the trash on the disk, got {mine:?}"
    );
    let entry = mine[0].clone();
    let copy_of_the_entry = |folder: &Path| -> Result<PathBuf, Failure> {
        let copy = folder.join(entry.file_name().unwrap_or_default());
        fs::create_dir_all(&copy)?;
        for file in fs::read_dir(&entry)?.flatten() {
            fs::copy(file.path(), copy.join(file.file_name()))?;
        }
        Ok(copy)
    };
    // A profile of this install that left vapor.json.
    let gone = copy_of_the_entry(&on_disk.join("gone"))?;
    // The folder of the same profile id of another install on the disk.
    let volume_trash = image
        .mount_point
        .join(constants::runtime::VAPOR_DIRECTORY_NAME)
        .join(constants::runtime::VOLUME_TRASH_DIRECTORY_NAME);
    let other_install = vapor_shared::runtime_paths::volume_trash_scope("another-device")
        .ok_or_else(|| Failure::new("no scope for a device id"))?;
    let theirs = copy_of_the_entry(
        &volume_trash
            .join(other_install)
            .join(constants::profile::DEFAULT_PROFILE_ID),
    )?;
    // The trash folder that the disk had before installs had a folder
    // each: no install reads it.
    let before = copy_of_the_entry(
        &image
            .mount_point
            .join(constants::runtime::VAPOR_DIRECTORY_NAME)
            .join(constants::runtime::TRASH_DIRECTORY_NAME)
            .join(constants::profile::DEFAULT_PROFILE_ID),
    )?;

    // Every entry is past the retention, and the profile does not
    // run, so no runtime of its own purges its trash.
    ctx.stop_daemon(daemon)?;
    let month_ago = SystemTime::now() - Duration::from_secs(30 * 24 * 60 * 60);
    let month_ago_ms = month_ago
        .duration_since(UNIX_EPOCH)
        .map_err(|error| Failure::new(error.to_string()))?
        .as_millis() as u64;
    for folder in [&entry, &gone, &theirs, &before] {
        let meta = folder.join(constants::runtime::TRASH_ENTRY_META_FILE_NAME);
        let mut fields: serde_json::Value = serde_json::from_slice(&fs::read(&meta)?)?;
        fields["discardedAtMs"] = month_ago_ms.into();
        fs::write(&meta, serde_json::to_vec(&fields)?)?;
    }
    let cli = ctx.cli();
    cli.ok(&[
        "profiles",
        "disable",
        constants::profile::DEFAULT_PROFILE_ID,
    ])?;
    let kind = ctx.paths.daemon_kind;
    ctx.start_daemon_in(&home, kind, false)?;

    ctx.wait_absent(&entry, CONVERGE_TIMEOUT)?;
    let mut lock = entry.clone().into_os_string();
    lock.push(".lock");
    ensure!(
        !PathBuf::from(&lock).exists(),
        "the lock file of a purged entry stayed"
    );
    ctx.wait_absent(&gone, CONVERGE_TIMEOUT)?;
    for (kept, whose) in [
        (&theirs, "another install"),
        (&before, "the folder that the disk had before"),
    ] {
        ensure!(
            kept.join(constants::runtime::TRASH_ENTRY_META_FILE_NAME)
                .is_file(),
            "the trash of {whose} lost its entry"
        );
    }
    // The line comes after the last removal.
    ctx.wait_until(
        CONVERGE_TIMEOUT,
        "the daemon log to say that the purge removed two entries",
        || {
            crate::logs::has_line(
                &home.daemon_log(),
                &[
                    "Purged expired trash entries of profiles that do not run",
                    "purged=2",
                ],
            )
        },
    )?;
    ctx.keep_alive(Box::new(image));
    Ok(())
}

fn upload_takes_room_from_the_cloud_trash(ctx: &mut Ctx) -> Result<(), Failure> {
    // The cloud folder is on a volume of 64 MiB, so the trash of the
    // cloud folder is on that volume too.
    let mut home = ctx.primary.clone();
    let image = DiskImage::create(&ctx.sandbox.root, "cloud-volume", 64, ImageFs::Apfs)?;
    home.cloud = image.mount_point.join("cloud");
    ctx.register_home(home.clone());
    ctx.configure_scope(&home)?;
    ctx.start_daemon()?;
    ctx.settle_home(&home, Duration::from_secs(3), Duration::from_secs(60))?;

    // A file goes up and is removed on this device, so the cloud copy
    // goes to the trash of the cloud folder and keeps its room.
    let old = home.local.join("docs/old.bin");
    let old_cloud = home.cloud.join("docs/old.bin");
    write_file(&old, vec![0x11u8; 24 * MIB])?;
    ctx.wait_same_content(&old, &old_cloud, CONVERGE_TIMEOUT)?;
    ctx.settle(CONVERGE_TIMEOUT)?;
    fs::remove_file(&old)?;
    ctx.wait_absent(&old_cloud, CONVERGE_TIMEOUT)?;
    ctx.settle(CONVERGE_TIMEOUT)?;
    let trash = vapor_providers::filesystem::cloud_trash_root(&home.cloud);
    let days = || -> Vec<String> {
        fs::read_dir(&trash)
            .into_iter()
            .flatten()
            .flatten()
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .collect()
    };
    ensure!(
        days().len() == 1,
        "expected one day in the trash of the cloud folder, got {:?}",
        days()
    );

    // About 6 MiB stay free: a 12 MiB upload
    // fits only with the room of the trash.
    fill_volume_but(&image.mount_point.join("filler.bin"), 6 * MIB as u64)?;
    let new = home.local.join("docs/new.bin");
    let new_cloud = home.cloud.join("docs/new.bin");
    write_file(&new, vec![0x22u8; 12 * MIB])?;
    ctx.wait_same_content(&new, &new_cloud, CONVERGE_TIMEOUT)?;
    ctx.settle(CONVERGE_TIMEOUT)?;
    let cli = ctx.cli();
    cli.wait_run_state("running", CONVERGE_TIMEOUT)?;

    ensure!(
        days().is_empty(),
        "the oldest day of the trash of the cloud folder must go to make room: {:?}",
        days()
    );
    let timeline = cli.json(&["timeline", "--json"])?;
    let gave = timeline["entries"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|entry| entry["kind"] == constants::timeline::KIND_TRASH_ROOM)
        .map(|entry| entry["message"].as_str().unwrap_or_default().to_string())
        .collect::<Vec<_>>();
    ensure!(
        gave.len() == 1
            && gave[0]
                == "The trash of the cloud folder gave its oldest day (24.0 MiB) to make room for an upload",
        "expected one trash-room entry that names one day and its bytes: {gave:?}"
    );
    let log = fs::read_to_string(home.daemon_log()).unwrap_or_default();
    ensure!(
        log.lines().any(|line| {
            line.contains("Removed the oldest days of the trash of the cloud folder")
                && line.contains("days=1")
                && line.contains(&format!("bytes={}", 24 * MIB))
        }),
        "the daemon log must name the days and the bytes that the trash of the cloud folder gave"
    );
    ensure!(
        ctx.db().failed_intents().unwrap_or(0) == 0,
        "no room in the cloud must not fail an upload"
    );
    ctx.keep_alive(Box::new(image));
    Ok(())
}

pub(crate) fn staged_file_in(directory: &Path) -> bool {
    fs::read_dir(directory)
        .into_iter()
        .flatten()
        .flatten()
        .any(|entry| {
            entry
                .file_name()
                .to_string_lossy()
                .starts_with(constants::provider::TEMP_FILE_PREFIX)
        })
}

fn hidden_folder_in_the_other_unicode_form(ctx: &mut Ctx) -> Result<(), Failure> {
    const COMPOSED: &str = "caf\u{e9}";
    const DECOMPOSED: &str = "cafe\u{301}";
    let mut home = ctx.primary.clone();
    let image = DiskImage::create(
        &ctx.sandbox.root,
        "cs-device",
        64,
        ImageFs::ApfsCaseSensitive,
    )?;
    home.local = image.mount_point.join("Vapor");
    ctx.register_home(home.clone());
    let hidden = home.local.join(COMPOSED);
    write_file(
        &home.local.join(".vaporignore"),
        format!("{COMPOSED}/\ndocs/\n"),
    )?;
    write_file(&hidden.join("private.txt"), "of this device\n")?;
    write_file(&home.local.join("docs/private.txt"), "of this device\n")?;
    ensure!(
        home.local.join(DECOMPOSED).exists() && !home.local.join("DOCS").exists(),
        "the volume has to fold the Unicode forms and keep capitals apart"
    );
    ctx.configure_scope(&home)?;
    ctx.start_daemon()?;
    ctx.settle_home(&home, Duration::from_secs(3), Duration::from_secs(60))?;

    write_file(
        &home.cloud.join(DECOMPOSED).join("from-the-cloud.txt"),
        "of the cloud\n",
    )?;
    write_file(&home.cloud.join("Docs/a.txt"), "another folder\n")?;
    ctx.wait_same_content(
        &home.cloud.join("Docs/a.txt"),
        &home.local.join("Docs/a.txt"),
        CONVERGE_TIMEOUT,
    )?;
    ctx.cli().ok(&["reconcile"])?;
    ctx.settle_home(&home, Duration::from_secs(3), Duration::from_secs(60))?;

    let names = |folder: &std::path::Path| -> Result<Vec<String>, Failure> {
        let mut names: Vec<String> = fs::read_dir(folder)?
            .flatten()
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        Ok(names)
    };
    ensure!(
        names(&hidden)? == ["private.txt"],
        "something landed in the hidden folder: {:?}",
        names(&hidden)?
    );
    ensure!(
        names(&home.cloud.join(DECOMPOSED))? == ["from-the-cloud.txt"],
        "the cloud folder does not hold its one file: {:?}",
        names(&home.cloud.join(DECOMPOSED))?
    );
    ensure!(
        names(&home.cloud.join("Docs"))? == ["a.txt"],
        "a file of the hidden folder reached the cloud: {:?}",
        names(&home.cloud.join("Docs"))?
    );
    ctx.skip_oracle("a rule hides a folder here that the cloud holds in the other Unicode form");
    ctx.keep_alive(Box::new(image));
    Ok(())
}
