//! A disk that is mounted or unmounted inside a sync folder while the
//! daemon runs: on this device, or in a cloud folder on a disk. The
//! disks are images that the harness makes, attaches, and detaches.

use std::fs;
use std::path::Path;
use std::time::Duration;

use vapor_shared::constants;

use crate::diskimage::{DiskImage, ImageFs};
use crate::host::Need;
use crate::scenario::{CONVERGE_TIMEOUT, Ctx, Expect, Scenario, write_file};
use crate::wait;
use crate::{Failure, ensure};

pub fn scenarios() -> Vec<Scenario> {
    vec![
        Scenario {
            id: "S135",
            name: "local-disk-leaves",
            proves: "the files that a disk hid in a folder of this device are in sync again when it leaves, with no vapor reconcile, after a scan that ran while the disk was there: an edit made in the cloud meanwhile comes down, nothing lands on the disk, and a file that the user removes after the disk left leaves the cloud and stays gone",
            needs: &[Need::NativeWatcher, Need::Filesystem, Need::DiskImage],
            expect: Expect::Pass,
            run: local_disk_leaves,
        },
        Scenario {
            id: "S136",
            name: "cloud-disk-leaves",
            proves: "a disk that leaves a folder of the cloud folder asks for a walk of that folder: an edit made on this device while the disk hid the cloud copy reaches the cloud with no vapor reconcile, and nothing lands on the disk",
            needs: &[Need::NativeWatcher, Need::Filesystem, Need::DiskImage],
            expect: Expect::Pass,
            run: cloud_disk_leaves,
        },
        Scenario {
            id: "S137",
            name: "upload-under-a-new-disk",
            proves: "an upload whose cloud folder gets a disk mounted over it while the bytes are sent writes nothing on the disk, and leaves no staged file behind when the disk leaves; the file lands after that",
            needs: &[Need::NativeWatcher, Need::Filesystem, Need::DiskImage],
            expect: Expect::Pass,
            run: upload_under_a_new_disk,
        },
    ]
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
        ImageFs::Apfs,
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
    image.detach();
    ctx.wait_same_content(&edited, &cloud_edited, Duration::from_secs(60))?;
    ctx.settle(CONVERGE_TIMEOUT)?;

    // The files are in sync again: a removal here is a removal.
    fs::remove_file(&removed)?;
    ctx.wait_absent(&cloud_removed, Duration::from_secs(60))?;
    ctx.settle(CONVERGE_TIMEOUT)?;
    ensure!(!removed.exists(), "the removed file came back");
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
        ImageFs::Apfs,
    )?;
    write_file(&local, "edited while the disk was there\n")?;
    wait::hold_for(Duration::from_secs(8), "the edit lands on no disk", || {
        !image.mount_point.join("notes.txt").exists()
    })?;
    ctx.settle(CONVERGE_TIMEOUT)?;

    // The disk leaves. Nobody asks for a scan.
    image.detach();
    ctx.wait_same_content(&local, &cloud, Duration::from_secs(60))?;
    ctx.settle(CONVERGE_TIMEOUT)?;
    Ok(())
}

fn upload_under_a_new_disk(ctx: &mut Ctx) -> Result<(), Failure> {
    let home = ctx.primary.clone();
    write_file(&home.local.join("docs/keep.txt"), "kept\n")?;
    ctx.configure_scope(&home)?;
    // 2% of the capacity the sandbox pins: about 250 KB each second,
    // so the 4 MiB upload below is in flight for many seconds.
    let cli = ctx.cli();
    cli.config_set("resourceLimits", r#"{"bandwidthPercent": 2}"#)?;
    ctx.start_daemon()?;
    let cloud_docs = home.cloud.join("docs");
    ctx.wait_exists(&cloud_docs.join("keep.txt"), CONVERGE_TIMEOUT)?;
    ctx.settle(CONVERGE_TIMEOUT)?;

    let payload: Vec<u8> = (0..4 * 1024 * 1024u32).map(|i| (i % 251) as u8).collect();
    let local = home.local.join("docs/big.bin");
    write_file(&local, &payload)?;
    wait::wait_until(
        Duration::from_secs(60),
        "the upload to stage its file in the cloud folder",
        || staged_file_in(&cloud_docs),
    )?;

    // The disk comes over the folder of the staged file while the
    // bytes are sent.
    let mut image = DiskImage::create_at(
        &ctx.sandbox.root.join("over-docs.dmg"),
        &cloud_docs,
        "overdocs",
        16,
        ImageFs::Apfs,
    )?;
    let db = ctx.db();
    ctx.wait_until(
        Duration::from_secs(90),
        "the upload to stop for the disk",
        || {
            db.rows("SELECT last_error FROM queue_intents WHERE kind = 'upload'")
                .iter()
                .any(|reason| reason.contains("a disk was mounted over the folder"))
        },
    )?;
    ensure!(
        fs::read_dir(&image.mount_point)?
            .flatten()
            .all(|entry| { entry.file_name().to_string_lossy().starts_with('.') }),
        "the upload wrote on the disk"
    );

    // The daemon waits, so that no new try stages a file, and the disk
    // leaves.
    cli.pause()?;
    image.detach();
    ensure!(
        !staged_file_in(&cloud_docs),
        "a staged file is left in the cloud folder after the disk left"
    );

    cli.config_set("resourceLimits", r#"{"bandwidthPercent": 80}"#)?;
    cli.resume()?;
    ctx.wait_same_content(
        &local,
        &home.cloud.join("docs/big.bin"),
        Duration::from_secs(90),
    )?;
    ctx.settle(CONVERGE_TIMEOUT)?;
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
