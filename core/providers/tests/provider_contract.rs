//! Provider contract suite.
//!
//! Every provider implementation must satisfy the same behavioral
//! contract behind the `Provider` trait. The suite runs each contract
//! case against:
//!
//! - the real [`FilesystemProvider`] (the reference implementation),
//! - the same provider on a filesystem WITHOUT xattr support (the
//!   side-file constraint mode of FAT/network mounts),
//! - an in-memory mock with object-store-style constraints (no op-id
//!   tags, no changes feed: the S3/R2-shaped capability profile),
//! - an in-memory mock with ids, in the shape of Google Drive: every
//!   file and folder has an id, a move keeps it, and an upload writes
//!   its content and its tag at its last step.
//!
//! Capability honesty is the core rule: a provider must implement what
//! it advertises and error loudly on what it does not, never silently
//! no-op.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use vapor_platform::fs_caps::{CaseSensitivity, InMemoryFilesystemCapabilities};
use vapor_platform::fs_watch::WatchEventKind;
use vapor_providers::filesystem::{ManualFeedHandle, hash_hex_of_bytes};
use vapor_providers::{
    ChangesPoll, DeleteOutcome, DownloadRequest, FilesystemProvider, LeftOut, LeftOutUnder,
    PlannedHash, Provider, ProviderCapabilities, ProviderError, RemoteEntry, RemoteEntryKind,
    RemoteIdentity, RemoteListing, RemotePath, RemotePrecondition, RemovalLook, RootMerge,
    TransferOutcome, TransferSession, TransferStep, UnlistedObject, UploadRequest,
};
use vapor_shared::ProviderErrorKind;

/// One provider under contract, plus the sandbox it lives in.
struct ProviderUnderTest {
    name: &'static str,
    provider: Box<dyn Provider>,
    /// Whether this provider stores the engine's op-id tag on an object
    /// and gives it back. An entry of one that does not reads `None`,
    /// and the engine then tells its own writes by their hash.
    stores_op_ids: bool,
    /// Which objects this provider gives an id ([`RemoteEntry::id`]).
    ids: Ids,
    /// For a backend whose store answers an upload with a checksum of
    /// its own: the bytes that the store holds after the next upload,
    /// in place of the bytes that it was sent. The filesystem provider
    /// writes the bytes itself, so it has no such store.
    kept_instead: Option<KeptInstead>,
    /// For a provider whose feed a test drives: its handle, and the
    /// folder where a tool that is not Vapor changes the cloud.
    manual_feed: Option<(ManualFeedHandle, PathBuf)>,
    roots: RootPlaces,
    _sandbox: Option<tempfile::TempDir>,
}

/// The objects that a provider gives an id.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Ids {
    None,
    Folders,
    All,
}

impl Ids {
    fn are_for(self, kind: RemoteEntryKind) -> bool {
        self == Self::All || (self == Self::Folders && kind == RemoteEntryKind::Directory)
    }
}

/// A cloud folder on a disk gives its folders an id where the volume tells
/// them apart.
fn ids_on_disk(sandbox: &std::path::Path) -> Ids {
    if vapor_platform::fs_ops::FolderMarks::on_the_volume_of(sandbox).is_some() {
        Ids::Folders
    } else {
        Ids::None
    }
}

/// Cloud root paths of a provider under contract.
struct RootPlaces {
    /// The root that the provider works in.
    root: String,
    /// Another folder.
    other: String,
    /// A root path with no folder, for a backend where a root is a
    /// folder that can be missing.
    missing: Option<String>,
    /// `root` written another way, for a backend where a folder has
    /// more than one spelling.
    another_spelling: Option<String>,
}

impl RootPlaces {
    /// The places of a backend with no folder for its root.
    fn without_folders() -> Self {
        Self {
            root: "/Vapor".to_string(),
            other: "/Other".to_string(),
            missing: None,
            another_spelling: None,
        }
    }

    /// The places of a filesystem provider whose root is `cloud`, in
    /// `sandbox`.
    fn on_disk(sandbox: &std::path::Path, cloud: &std::path::Path) -> Self {
        let text = |path: &std::path::Path| path.to_string_lossy().into_owned();
        #[cfg(unix)]
        let another_spelling = {
            let link = sandbox.join("link");
            std::os::unix::fs::symlink(sandbox, &link).expect("a link to the sandbox");
            Some(text(&link.join("cloud")))
        };
        #[cfg(not(unix))]
        let another_spelling = None;
        Self {
            root: text(cloud),
            other: text(&sandbox.join("other")),
            missing: Some(text(&sandbox.join("gone").join("cloud"))),
            another_spelling,
        }
    }
}

/// A fault of a store: what it holds after the next upload.
type KeptInstead = Arc<Mutex<Option<Vec<u8>>>>;

fn providers_under_test() -> Vec<ProviderUnderTest> {
    let mut providers = Vec::new();

    let sandbox = tempfile::TempDir::new().expect("sandbox");
    let cloud = sandbox.path().join("cloud");
    std::fs::create_dir_all(&cloud).expect("cloud root");
    providers.push(ProviderUnderTest {
        name: "filesystem",
        provider: Box::new(FilesystemProvider::with_root(&cloud).expect("provider")),
        stores_op_ids: true,
        ids: ids_on_disk(sandbox.path()),
        kept_instead: None,
        manual_feed: None,
        roots: RootPlaces::on_disk(sandbox.path(), &cloud),
        _sandbox: Some(sandbox),
    });

    // Constraint mode: no xattr support → op-id tags land in
    // side-files, which must stay invisible.
    let sandbox = tempfile::TempDir::new().expect("sandbox");
    let cloud = sandbox.path().join("cloud");
    std::fs::create_dir_all(&cloud).expect("cloud root");
    let no_xattr_caps = Arc::new(InMemoryFilesystemCapabilities::new(
        false,
        CaseSensitivity::Sensitive,
    ));
    let (provider, feed) =
        FilesystemProvider::with_manual_feed(&cloud, no_xattr_caps).expect("no-xattr provider");
    providers.push(ProviderUnderTest {
        name: "filesystem-no-xattr",
        provider: Box::new(provider),
        stores_op_ids: true,
        ids: ids_on_disk(sandbox.path()),
        kept_instead: None,
        // The provider watches the canonical path of its root.
        manual_feed: Some((
            feed,
            vapor_shared::paths::canonicalize(&cloud).expect("cloud root"),
        )),
        roots: RootPlaces::on_disk(sandbox.path(), &cloud),
        _sandbox: Some(sandbox),
    });

    let object_store = MockObjectStoreProvider::new();
    providers.push(ProviderUnderTest {
        name: "object-store-mock",
        kept_instead: Some(Arc::clone(&object_store.kept_instead)),
        provider: Box::new(object_store),
        stores_op_ids: false,
        ids: Ids::None,
        manual_feed: None,
        roots: RootPlaces::without_folders(),
        _sandbox: None,
    });

    let id_store = MockIdStoreProvider::new();
    providers.push(ProviderUnderTest {
        name: "id-store-mock",
        kept_instead: Some(Arc::clone(&id_store.kept_instead)),
        provider: Box::new(id_store),
        stores_op_ids: true,
        ids: Ids::All,
        manual_feed: None,
        roots: RootPlaces::without_folders(),
        _sandbox: None,
    });

    providers
}

fn drive(mut session: Box<dyn TransferSession>) -> Result<TransferOutcome, ProviderError> {
    loop {
        match session.step(64 * 1024)? {
            TransferStep::Progressed { .. } => continue,
            TransferStep::Completed(outcome) => return Ok(outcome),
        }
    }
}

/// What the engine reads from `source` before it asks for the upload:
/// the hash of what the file holds at this moment. Every provider of
/// the suite hashes with SHA-256.
fn planned_hash(source: &Path) -> PlannedHash {
    PlannedHash::new(hash_hex_of_bytes(
        &std::fs::read(source).expect("the upload source"),
    ))
    .expect("a hash")
}

/// The failure of an upload whose bytes are not the planned ones, as
/// each mock gives it.
fn not_the_planned_bytes() -> ProviderError {
    ProviderError::new(
        ProviderErrorKind::SourceChanged,
        "the file changed after the upload was planned",
    )
}

fn upload(
    provider: &dyn Provider,
    scratch: &Path,
    remote: &str,
    content: &[u8],
    precondition: RemotePrecondition,
) -> Result<TransferOutcome, ProviderError> {
    upload_into(provider, scratch, remote, content, precondition, None)
}

/// [`upload`] by an engine that knows the folder `folder_known` above
/// the object.
fn upload_into(
    provider: &dyn Provider,
    scratch: &Path,
    remote: &str,
    content: &[u8],
    precondition: RemotePrecondition,
    folder_known: Option<&str>,
) -> Result<TransferOutcome, ProviderError> {
    let source = scratch.join("upload-source.tmp");
    std::fs::write(&source, content).expect("seed source");
    let session = provider.begin_upload(UploadRequest {
        folder_known: folder_known.map(|known| RemotePath::new(known).expect("remote path")),
        planned_hash: planned_hash(&source),
        local_source: source,
        remote_path: RemotePath::new(remote).expect("remote path"),
        op_id: format!("op-{remote}"),
        precondition,
    })?;
    drive(session)
}

#[test]
fn contract_upload_stat_download_delete_round_trip() {
    for under_test in providers_under_test() {
        let scratch = tempfile::TempDir::new().expect("scratch");
        let provider = under_test.provider.as_ref();
        let name = under_test.name;

        let outcome = upload(
            provider,
            scratch.path(),
            "docs/contract.txt",
            b"contract payload",
            RemotePrecondition::Absent,
        )
        .unwrap_or_else(|error| panic!("{name}: upload failed: {error}"));
        assert_eq!(
            outcome.content_hash,
            hash_hex_of_bytes(b"contract payload"),
            "{name}: upload outcome hash"
        );

        let entry = provider
            .stat(&RemotePath::new("docs/contract.txt").expect("path"))
            .unwrap_or_else(|error| panic!("{name}: stat failed: {error}"))
            .unwrap_or_else(|| panic!("{name}: uploaded object must stat"));
        assert_eq!(entry.kind, RemoteEntryKind::File, "{name}");
        assert_eq!(entry.size_bytes, 16, "{name}");

        // Op-id honesty: a provider that stores tags gives the tag
        // back; one that does not reads `None`, never a made-up value.
        if under_test.stores_op_ids {
            assert_eq!(
                entry.op_id.as_deref(),
                Some("op-docs/contract.txt"),
                "{name}: op-id must echo through stat"
            );
        } else {
            assert_eq!(entry.op_id, None, "{name}");
        }

        // Enumeration lists the parent and hides internals.
        let listed = provider
            .enumerate(&RemotePath::new("docs").expect("path"))
            .unwrap_or_else(|error| panic!("{name}: enumerate failed: {error}"));
        assert_eq!(listed.len(), 1, "{name}: exactly the uploaded file");

        // The listing that the walk asks for holds the same entries,
        // and a folder of names that all sync reports no other name.
        let listing = provider
            .enumerate_with_unsyncable(&RemotePath::new("docs").expect("path"))
            .unwrap_or_else(|error| panic!("{name}: listing failed: {error}"));
        assert_eq!(listing.entries, listed, "{name}");
        assert!(listing.unsyncable.is_empty(), "{name}");
        let mut by_page = Vec::new();
        let ended = provider
            .enumerate_pages(&RemotePath::new("docs").expect("path"), &mut |page| {
                by_page.extend(page);
                true
            })
            .unwrap_or_else(|error| panic!("{name}: pages failed: {error}"));
        assert!(ended && by_page == listed, "{name}: {by_page:?}");

        // Download round-trips the bytes.
        let destination = scratch.path().join("downloaded.bin");
        let outcome = provider
            .begin_download(DownloadRequest {
                remote_path: RemotePath::new("docs/contract.txt").expect("path"),
                destination: destination.clone(),
            })
            .and_then(drive)
            .unwrap_or_else(|error| panic!("{name}: download failed: {error}"));
        assert_eq!(outcome.bytes_total, 16, "{name}");
        assert_eq!(
            std::fs::read(&destination).expect("download destination"),
            b"contract payload",
            "{name}"
        );

        // Delete converges; a second delete reports NotFound.
        provider
            .delete(
                &RemotePath::new("docs/contract.txt").expect("path"),
                "op-d",
                None,
            )
            .unwrap_or_else(|error| panic!("{name}: delete failed: {error}"));
        assert!(
            provider
                .stat(&RemotePath::new("docs/contract.txt").expect("path"))
                .unwrap_or_else(|error| panic!("{name}: stat failed: {error}"))
                .is_none(),
            "{name}: deleted object must not stat"
        );
        let second = provider
            .delete(
                &RemotePath::new("docs/contract.txt").expect("path"),
                "op-d2",
                None,
            )
            .expect_err("second delete must report NotFound");
        assert_eq!(second.kind, ProviderErrorKind::NotFound, "{name}");
    }
}

#[test]
fn contract_a_download_makes_no_folder_on_this_device() {
    // The folder of a download can have another name on this device by
    // now. A provider that made it again would leave two folders. Only
    // the engine knows the index, so only the engine makes a folder.
    for under_test in providers_under_test() {
        let scratch = tempfile::TempDir::new().expect("scratch");
        let provider = under_test.provider.as_ref();
        let name = under_test.name;
        upload(
            provider,
            scratch.path(),
            "docs/contract.txt",
            b"contract payload",
            RemotePrecondition::Absent,
        )
        .unwrap_or_else(|error| panic!("{name}: upload failed: {error}"));

        let folder = scratch.path().join("docs");
        let download = || {
            provider
                .begin_download(DownloadRequest {
                    remote_path: RemotePath::new("docs/contract.txt").expect("path"),
                    destination: folder.join("deep").join("payload.tmp"),
                })
                .and_then(drive)
        };
        let error = match download() {
            Ok(_) => panic!("{name}: a download with no folder must fail"),
            Err(error) => error,
        };
        assert_eq!(
            error.kind,
            ProviderErrorKind::Transient,
            "{name}: a write that failed on this device, and no answer of the cloud: {error}"
        );
        assert!(!folder.exists(), "{name}: the provider made the folder");

        // With the folder there, the same request goes through.
        std::fs::create_dir_all(folder.join("deep")).expect("the folder");
        download().unwrap_or_else(|error| panic!("{name}: download failed: {error}"));
        assert_eq!(
            std::fs::read(folder.join("deep").join("payload.tmp")).expect("payload"),
            b"contract payload",
            "{name}"
        );
    }
}

/// git needs `refs/` in a repository also when it has no file.
#[test]
fn contract_a_folder_with_no_file_is_made_and_a_second_time_is_no_error() {
    for subject in providers_under_test() {
        let name = subject.name;
        let scratch = tempfile::TempDir::new().expect("scratch");
        let provider = subject.provider.as_ref();
        let refs = RemotePath::new("app/.git/refs").expect("path");
        for time in ["first", "second"] {
            let made = provider.make_folder(&refs);
            made.unwrap_or_else(|error| panic!("{name}: the {time} time: {error}"));
        }
        // An object store has no folders, and nothing to make.
        if !name.starts_with("filesystem") {
            continue;
        }
        let found = provider.stat(&refs).expect("a look").expect("the folder");
        assert_eq!(found.kind, RemoteEntryKind::Directory, "{name}");
        upload(
            provider,
            scratch.path(),
            "notes",
            b"a file",
            RemotePrecondition::Absent,
        )
        .expect("upload");
        for taken in ["notes", "notes/below"] {
            let path = RemotePath::new(taken).expect("path");
            assert!(provider.make_folder(&path).is_err(), "{name}: {taken}");
        }
        let notes = RemotePath::new("notes").expect("path");
        let found = provider.stat(&notes).expect("a look").expect("the file");
        assert_eq!(found.kind, RemoteEntryKind::File, "{name}: the file stays");
    }
}

#[test]
fn contract_delete_removes_only_the_object_that_was_seen() {
    // The engine reads an object, decides, and deletes later. A
    // provider compares what it removes with what the engine read, so
    // a write of that time is never lost to the deletion.
    for under_test in providers_under_test() {
        let scratch = tempfile::TempDir::new().expect("scratch");
        let provider = under_test.provider.as_ref();
        let name = under_test.name;
        let object = RemotePath::new("docs/seen.txt").expect("path");
        let stat = |what: &str| {
            provider
                .stat(&object)
                .unwrap_or_else(|error| panic!("{name}: stat {what}: {error}"))
        };

        upload(
            provider,
            scratch.path(),
            "docs/seen.txt",
            b"seen",
            RemotePrecondition::Absent,
        )
        .unwrap_or_else(|error| panic!("{name}: upload failed: {error}"));
        let seen = stat("before the write").expect("the object");
        // Another writer replaces the content after the look.
        upload(
            provider,
            scratch.path(),
            "docs/seen.txt",
            b"written after the look",
            RemotePrecondition::None,
        )
        .unwrap_or_else(|error| panic!("{name}: second upload failed: {error}"));

        assert_eq!(
            provider
                .delete(&object, "op-delete", Some(&seen))
                .unwrap_or_else(|error| panic!("{name}: delete failed: {error}")),
            DeleteOutcome::NotAsSeen,
            "{name}: the object is not the one that was seen"
        );
        let kept = stat("after the refusal").expect("the object is at its path");
        assert_eq!(
            provider
                .content_hash(&object)
                .unwrap_or_else(|error| panic!("{name}: hash failed: {error}")),
            hash_hex_of_bytes(b"written after the look"),
            "{name}: the write of the other device is kept"
        );

        // With the look of this moment the deletion goes.
        assert_eq!(
            provider
                .delete(&object, "op-delete", Some(&kept))
                .unwrap_or_else(|error| panic!("{name}: delete failed: {error}")),
            DeleteOutcome::Removed,
            "{name}"
        );
        assert!(stat("after the removal").is_none(), "{name}");

        // A deletion with no look removes whatever the path holds: a
        // mirror asks for that.
        upload(
            provider,
            scratch.path(),
            "docs/seen.txt",
            b"again",
            RemotePrecondition::Absent,
        )
        .unwrap_or_else(|error| panic!("{name}: third upload failed: {error}"));
        assert_eq!(
            provider
                .delete(&object, "op-delete", None)
                .unwrap_or_else(|error| panic!("{name}: delete failed: {error}")),
            DeleteOutcome::Removed,
            "{name}"
        );
        assert!(stat("after the last removal").is_none(), "{name}");
    }
}

#[test]
fn contract_delete_keeps_a_folder_that_holds_an_entry() {
    // The engine removes a folder that it saw empty. An entry that
    // came in after that look must not go with the folder.
    for under_test in providers_under_test() {
        let scratch = tempfile::TempDir::new().expect("scratch");
        let provider = under_test.provider.as_ref();
        let name = under_test.name;
        let folder = RemotePath::new("folder").expect("path");
        let file = RemotePath::new("folder/kept.txt").expect("path");
        upload(
            provider,
            scratch.path(),
            "folder/kept.txt",
            b"kept",
            RemotePrecondition::Absent,
        )
        .unwrap_or_else(|error| panic!("{name}: upload failed: {error}"));
        let Some(seen) = provider
            .stat(&folder)
            .unwrap_or_else(|error| panic!("{name}: stat failed: {error}"))
        else {
            // A store with no folder objects has no folder to remove.
            continue;
        };

        assert_eq!(
            provider
                .delete(&folder, "op-delete", Some(&seen))
                .unwrap_or_else(|error| panic!("{name}: delete failed: {error}")),
            DeleteOutcome::NotAsSeen,
            "{name}: a folder that holds an entry is not removed"
        );
        assert!(
            provider
                .stat(&file)
                .unwrap_or_else(|error| panic!("{name}: stat failed: {error}"))
                .is_some(),
            "{name}: the entry is where it was"
        );

        provider
            .delete(&file, "op-delete", None)
            .unwrap_or_else(|error| panic!("{name}: delete of the file failed: {error}"));
        assert_eq!(
            provider
                .delete(&folder, "op-delete", Some(&seen))
                .unwrap_or_else(|error| panic!("{name}: delete failed: {error}")),
            DeleteOutcome::Removed,
            "{name}: the folder is empty now"
        );
    }
}

#[test]
fn contract_a_folder_with_objects_that_no_listing_shows_goes_only_with_them_named() {
    for under_test in providers_under_test() {
        let provider = under_test.provider.as_ref();
        let name = under_test.name;
        let folder = RemotePath::new("kept").expect("path");
        if !name.starts_with("filesystem") {
            // A backend whose listings leave nothing out never names
            // such an object, and refuses to remove one.
            let error = provider
                .remove_unlisted(
                    &folder,
                    &[UnlistedObject {
                        id: "x".to_string(),
                        name: "x".to_string(),
                        modified_at_ms: 0,
                        size: None,
                        folder: false,
                    }],
                    &|| true,
                )
                .expect_err("no such object");
            assert_eq!(error.kind, ProviderErrorKind::Permanent, "{name}");
            continue;
        }
        // A name with a backslash is one that no listing shows.
        #[cfg(unix)]
        {
            let cloud = Path::new(&under_test.roots.root);
            std::fs::create_dir_all(cloud.join("kept")).expect("folder");
            std::fs::write(cloud.join("kept/odd\\name"), b"never synced").expect("seed");
            let seen = provider
                .stat(&folder)
                .unwrap_or_else(|error| panic!("{name}: stat failed: {error}"))
                .expect("the folder");
            let DeleteOutcome::KeptFor(named) = provider
                .delete(&folder, "op-delete", Some(&seen))
                .unwrap_or_else(|error| panic!("{name}: delete failed: {error}"))
            else {
                panic!("{name}: the folder is kept for what no listing shows");
            };
            assert_eq!(named.len(), 1, "{name}");
            assert!(
                cloud.join("kept/odd\\name").exists(),
                "{name}: nothing went"
            );

            let removal = provider
                .remove_unlisted(&folder, &named, &|| true)
                .unwrap_or_else(|error| panic!("{name}: removal failed: {error}"));
            assert_eq!(removal.removed, named, "{name}");
            assert_eq!(
                provider
                    .delete(&folder, "op-delete", Some(&seen))
                    .unwrap_or_else(|error| panic!("{name}: delete failed: {error}")),
                DeleteOutcome::Removed,
                "{name}: the folder is empty now"
            );
        }
    }
}

#[test]
fn contract_write_preconditions_are_honored() {
    // Every provider honours them: the engine guards each overwrite with
    // one, and a provider that ignored it would overwrite in silence.
    for under_test in providers_under_test() {
        let provider = under_test.provider.as_ref();
        let scratch = tempfile::TempDir::new().expect("scratch");
        let name = under_test.name;

        upload(
            provider,
            scratch.path(),
            "guarded.txt",
            b"version-1",
            RemotePrecondition::Absent,
        )
        .unwrap_or_else(|error| panic!("{name}: initial upload failed: {error}"));

        // Absent guard on an existing object must fail.
        let error = upload(
            provider,
            scratch.path(),
            "guarded.txt",
            b"version-2",
            RemotePrecondition::Absent,
        )
        .expect_err("absent precondition must fail on existing object");
        assert_eq!(error.kind, ProviderErrorKind::PreconditionFailed, "{name}");

        // Hash guard against the wrong version must fail; against the
        // right version must succeed.
        let error = upload(
            provider,
            scratch.path(),
            "guarded.txt",
            b"version-2",
            RemotePrecondition::HashEquals(hash_hex_of_bytes(b"not the content")),
        )
        .expect_err("wrong hash precondition must fail");
        assert_eq!(error.kind, ProviderErrorKind::PreconditionFailed, "{name}");

        upload(
            provider,
            scratch.path(),
            "guarded.txt",
            b"version-2",
            RemotePrecondition::HashEquals(hash_hex_of_bytes(b"version-1")),
        )
        .unwrap_or_else(|error| panic!("{name}: guarded overwrite failed: {error}"));

        // With ids for files, the guard can name the object too. Another object with
        // the same content is not the one that the engine looked at.
        if !under_test.ids.are_for(RemoteEntryKind::File) {
            continue;
        }
        let path = RemotePath::new("guarded.txt").expect("remote path");
        let id = (provider.stat(&path).expect("stat"))
            .and_then(|entry| entry.id)
            .expect("an id");
        for (id, is_the_object) in [("an-id-of-no-object".to_string(), false), (id, true)] {
            let content_hash = hash_hex_of_bytes(b"version-2");
            let guard = RemotePrecondition::SameObject { id, content_hash };
            let sent = upload(provider, scratch.path(), "guarded.txt", b"version-3", guard);
            let refused = sent.map(|_| ()).map_err(|error| error.kind);
            let wanted = is_the_object
                .then_some(())
                .ok_or(ProviderErrorKind::PreconditionFailed);
            assert_eq!(refused, wanted, "{name}");
        }
    }
}

/// Removes `paths` from the cloud, in their order. A backend without
/// folders has none to remove.
fn remove_from_the_cloud(provider: &dyn Provider, paths: &[&str]) {
    for path in paths {
        let path = RemotePath::new(*path).expect("remote path");
        match provider.delete(&path, "op-remove", None) {
            Ok(_) => {}
            Err(error) => assert_eq!(error.kind, ProviderErrorKind::NotFound, "{path}: {error}"),
        }
        assert_eq!(provider.stat(&path).expect("stat"), None, "{path}");
    }
}

#[test]
fn contract_a_write_never_makes_a_known_folder_again() {
    // Another device gave the folder another name, and no report of it
    // came yet. A provider that made the old folder again would leave
    // one folder of the user as two.
    for under_test in providers_under_test() {
        let provider = under_test.provider.as_ref();
        let scratch = tempfile::TempDir::new().expect("scratch");
        let name = under_test.name;
        let path = |raw: &str| RemotePath::new(raw).expect("remote path");
        for file in ["trip/day/old.txt", "there/old.txt"] {
            upload(
                provider,
                scratch.path(),
                file,
                b"old",
                RemotePrecondition::None,
            )
            .unwrap_or_else(|error| panic!("{name}: {file}: {error}"));
        }
        remove_from_the_cloud(provider, &["trip/day/old.txt", "trip/day", "trip"]);

        let refused = |file: &str, known: &str, precondition: RemotePrecondition| {
            let error = upload_into(
                provider,
                scratch.path(),
                file,
                b"new",
                precondition,
                Some(known),
            )
            .expect_err("no folder, no upload");
            assert_eq!(
                error.kind,
                ProviderErrorKind::FolderGone,
                "{name}: {file} under {known}: {error}"
            );
            assert_eq!(
                provider.stat(&path("trip")).expect("stat"),
                None,
                "{name}: {file} under {known} made a folder"
            );
        };
        for precondition in [
            RemotePrecondition::None,
            RemotePrecondition::Absent,
            // Without its folder the object is gone too, and that is no
            // change of the object that the engine has to look at.
            RemotePrecondition::HashEquals(hash_hex_of_bytes(b"old")),
        ] {
            refused("trip/day/old.txt", "trip/day", precondition);
        }
        refused("trip/new.txt", "trip", RemotePrecondition::Absent);
        refused("trip/day/new.txt", "trip", RemotePrecondition::Absent);
        if provider.capabilities().supports_server_side_move {
            let error = provider
                .move_object(
                    &path("there/old.txt"),
                    &path("trip/old.txt"),
                    "op-move",
                    Some(&path("trip")),
                    None,
                )
                .expect_err("no folder, no move");
            assert_eq!(error.kind, ProviderErrorKind::FolderGone, "{name}: {error}");
            assert_eq!(provider.stat(&path("trip")).expect("stat"), None, "{name}");
            assert!(
                provider
                    .stat(&path("there/old.txt"))
                    .expect("stat")
                    .is_some(),
                "{name}: a refused move leaves its source where it is"
            );
        }

        // Below a known folder that is there, each missing folder is
        // made, and with no known folder, each folder of the path.
        for (file, known) in [
            ("there/new/a.txt", Some("there")),
            ("trip/day/new.txt", None),
        ] {
            upload_into(
                provider,
                scratch.path(),
                file,
                b"new",
                RemotePrecondition::Absent,
                known,
            )
            .unwrap_or_else(|error| panic!("{name}: {file}: {error}"));
        }
    }
}

/// Windows does not let a folder go while a file in it is open.
#[cfg(unix)]
#[test]
fn contract_an_upload_ends_when_its_known_folder_leaves() {
    for under_test in providers_under_test() {
        let provider = under_test.provider.as_ref();
        let scratch = tempfile::TempDir::new().expect("scratch");
        let name = under_test.name;
        let path = |raw: &str| RemotePath::new(raw).expect("remote path");
        upload(
            provider,
            scratch.path(),
            "trip/old.txt",
            b"old",
            RemotePrecondition::Absent,
        )
        .unwrap_or_else(|error| panic!("{name}: {error}"));
        let source = scratch.path().join("new.txt");
        std::fs::write(&source, vec![7_u8; 4096]).expect("seed source");
        let mut session = provider
            .begin_upload(UploadRequest {
                folder_known: Some(path("trip")),
                planned_hash: planned_hash(&source),
                local_source: source,
                remote_path: path("trip/new.txt"),
                op_id: "op-late".to_string(),
                precondition: RemotePrecondition::Absent,
            })
            .unwrap_or_else(|error| panic!("{name}: {error}"));
        if provider
            .stat(&path("trip/new.txt"))
            .expect("stat")
            .is_some()
        {
            // A backend that writes the whole object at the begin.
            continue;
        }
        match session.step(1024).expect("the folder is there") {
            TransferStep::Progressed { .. } => {}
            TransferStep::Completed(_) => panic!("{name}: more than one step"),
        }
        remove_from_the_cloud(provider, &["trip/old.txt", "trip"]);

        let error = drive(session).expect_err("no folder, no upload");
        assert_eq!(error.kind, ProviderErrorKind::FolderGone, "{name}: {error}");
        assert_eq!(provider.stat(&path("trip")).expect("stat"), None, "{name}");
    }
}

#[test]
fn contract_an_upload_lands_its_tag_with_its_content() {
    // The engine takes an object for an upload of this install when it
    // carries the op-id and holds the hash that the upload recorded. A
    // reader sees the tag and the content of one upload, never the tag
    // of one with the content of another.
    for under_test in providers_under_test() {
        let provider = under_test.provider.as_ref();
        let scratch = tempfile::TempDir::new().expect("scratch");
        let name = under_test.name;
        let path = RemotePath::new("tagged.bin").expect("path");
        let tag = |op_id: &str| under_test.stores_op_ids.then(|| op_id.to_string());
        let mut reads = 0;
        let mut seen = || {
            reads += 1;
            let entry = provider
                .stat(&path)
                .unwrap_or_else(|error| panic!("{name}: stat failed: {error}"))
                .unwrap_or_else(|| panic!("{name}: the object must stat"));
            let destination = scratch.path().join(format!("seen-{reads}.bin"));
            provider
                .begin_download(DownloadRequest {
                    remote_path: path.clone(),
                    destination: destination.clone(),
                })
                .and_then(drive)
                .unwrap_or_else(|error| panic!("{name}: download failed: {error}"));
            (
                entry.op_id,
                std::fs::read(&destination).expect("downloaded"),
            )
        };
        let begin = |content: &[u8], op_id: &str| {
            let source = scratch.path().join(format!("source-{op_id}.bin"));
            std::fs::write(&source, content).expect("seed source");
            provider
                .begin_upload(UploadRequest {
                    folder_known: None,
                    planned_hash: planned_hash(&source),
                    local_source: source,
                    remote_path: path.clone(),
                    op_id: op_id.to_string(),
                    precondition: RemotePrecondition::None,
                })
                .unwrap_or_else(|error| panic!("{name}: begin upload failed: {error}"))
        };

        let old = b"the first version".to_vec();
        drive(begin(&old, "op-old"))
            .unwrap_or_else(|error| panic!("{name}: first upload failed: {error}"));
        let before = (tag("op-old"), old);
        assert_eq!(seen(), before, "{name}");

        // Between the steps of an upload, and after one that stopped
        // before its end, the object is the one before it.
        let new = vec![7_u8; 200 * 1024];
        let mut session = begin(&new, "op-new");
        let mut steps = 0;
        while let TransferStep::Progressed { .. } = session
            .step(16 * 1024)
            .unwrap_or_else(|error| panic!("{name}: step failed: {error}"))
        {
            assert_eq!(seen(), before, "{name}: between the steps of an upload");
            steps += 1;
            if steps == 2 {
                session.abort();
                break;
            }
        }
        drop(session);
        if steps == 2 {
            assert_eq!(seen(), before, "{name}: after an aborted upload");
        }

        // A completed upload has its tag with its content.
        drive(begin(&new, "op-new"))
            .unwrap_or_else(|error| panic!("{name}: second upload failed: {error}"));
        assert_eq!(seen(), (tag("op-new"), new), "{name}");
    }
}

/// An upload commits the bytes that the engine planned to send, and no
/// others. A file that was saved again after its hash was read lands
/// nothing: the path holds what it held, with the tag it had, and the
/// upload fails as one whose file changed.
#[test]
fn contract_an_upload_lands_only_the_bytes_that_were_planned() {
    for under_test in providers_under_test() {
        let scratch = tempfile::TempDir::new().expect("scratch");
        let provider = under_test.provider.as_ref();
        let name = under_test.name;
        let source = scratch.path().join("source.bin");
        // A save of the same size, so the size tells nothing.
        let (planned, saved_later) = (
            b"the planned bytes".as_slice(),
            b"saved again later".as_slice(),
        );
        assert_eq!(planned.len(), saved_later.len());
        let request =
            |remote: &str, precondition: RemotePrecondition, planned_hash| UploadRequest {
                folder_known: None,
                local_source: source.clone(),
                remote_path: RemotePath::new(remote).expect("remote path"),
                op_id: "op-changed".to_string(),
                precondition,
                planned_hash,
            };

        // A new file: nothing is made.
        std::fs::write(&source, planned).expect("the planned version");
        let planned_hash = planned_hash(&source);
        std::fs::write(&source, saved_later).expect("the later save");
        let error = provider
            .begin_upload(request(
                "docs/new.bin",
                RemotePrecondition::Absent,
                planned_hash.clone(),
            ))
            .and_then(drive)
            .expect_err(&format!(
                "{name}: other bytes than the planned ones land nothing"
            ));
        assert_eq!(error.kind, ProviderErrorKind::SourceChanged, "{name}");
        let new = RemotePath::new("docs/new.bin").expect("path");
        assert_eq!(provider.stat(&new).expect("stat"), None, "{name}");
        assert!(
            provider
                .enumerate(&RemotePath::new("docs").expect("path"))
                .unwrap_or_default()
                .is_empty(),
            "{name}: no file of the refused upload is in a listing"
        );

        // A file that is there: it keeps its content and its tag.
        upload(
            provider,
            scratch.path(),
            "docs/kept.bin",
            b"version one",
            RemotePrecondition::Absent,
        )
        .unwrap_or_else(|error| panic!("{name}: seed failed: {error}"));
        let kept = RemotePath::new("docs/kept.bin").expect("path");
        let before = provider.stat(&kept).expect("stat").expect("the seed");
        for precondition in [
            RemotePrecondition::None,
            RemotePrecondition::HashEquals(hash_hex_of_bytes(b"version one")),
        ] {
            let error = provider
                .begin_upload(request("docs/kept.bin", precondition, planned_hash.clone()))
                .and_then(drive)
                .expect_err(&format!(
                    "{name}: other bytes than the planned ones land nothing"
                ));
            assert_eq!(error.kind, ProviderErrorKind::SourceChanged, "{name}");
            assert_eq!(
                provider.content_hash(&kept).expect("hash"),
                hash_hex_of_bytes(b"version one"),
                "{name}: the object holds what it held"
            );
            assert_eq!(
                provider
                    .stat(&kept)
                    .expect("stat")
                    .expect("the object")
                    .op_id,
                before.op_id,
                "{name}: the object keeps its tag"
            );
        }

        // The file as it was planned goes up.
        std::fs::write(&source, planned).expect("the planned version again");
        provider
            .begin_upload(request(
                "docs/kept.bin",
                RemotePrecondition::HashEquals(hash_hex_of_bytes(b"version one")),
                planned_hash,
            ))
            .and_then(drive)
            .unwrap_or_else(|error| panic!("{name}: the planned bytes failed to land: {error}"));
        assert_eq!(
            provider.content_hash(&kept).expect("hash"),
            hash_hex_of_bytes(planned),
            "{name}"
        );
    }
}

/// Only this answer tells the engine that the local file was gone. `NotFound`
/// is about the cloud.
#[test]
fn contract_an_upload_whose_file_is_gone_says_so_and_lands_nothing() {
    let scratch = tempfile::TempDir::new().expect("scratch");
    let source = scratch.path().join("gone.txt");
    std::fs::write(&source, b"planned").expect("the file");
    let planned_hash = planned_hash(&source);
    std::fs::remove_file(&source).expect("the file leaves");
    for case in providers_under_test() {
        let provider = case.provider.as_ref();
        let path = RemotePath::new("gone.txt").expect("remote path");
        let refused = provider.begin_upload(UploadRequest {
            folder_known: None,
            planned_hash: planned_hash.clone(),
            local_source: source.clone(),
            remote_path: path.clone(),
            op_id: "op-gone".to_string(),
            precondition: RemotePrecondition::Absent,
        });
        let error = refused.err().expect("nothing to send");
        assert_eq!(
            error.kind,
            ProviderErrorKind::SourceChanged,
            "{}",
            case.name
        );
        let there = provider.stat(&path).expect("a look");
        assert!(there.is_none(), "{}", case.name);
    }
}

/// The hash of a completed upload is the hash of what the backend
/// holds. The engine compares it with the hash that it planned, because
/// the engine holds the record of the upload. So a backend does not
/// answer with the hash that it was asked to send, and it does not fail
/// an upload whose bytes its store holds in another form.
#[test]
fn contract_a_completed_upload_reports_the_hash_of_what_the_backend_holds() {
    for under_test in providers_under_test() {
        let scratch = tempfile::TempDir::new().expect("scratch");
        let provider = under_test.provider.as_ref();
        let name = under_test.name;
        let path = RemotePath::new("docs/held.bin").expect("path");

        let outcome = upload(
            provider,
            scratch.path(),
            "docs/held.bin",
            b"what was sent",
            RemotePrecondition::Absent,
        )
        .unwrap_or_else(|error| panic!("{name}: the upload failed: {error}"));
        assert_eq!(
            outcome.content_hash,
            provider.content_hash(&path).expect("hash"),
            "{name}: the outcome and the object have one hash"
        );
        assert_eq!(
            outcome.content_hash,
            hash_hex_of_bytes(b"what was sent"),
            "{name}"
        );

        // A store that holds other bytes than it was sent says so in
        // the outcome, and the upload completes.
        let Some(kept_instead) = &under_test.kept_instead else {
            continue;
        };
        *kept_instead.lock().expect("store fault mutex") = Some(b"what the store kept".to_vec());
        let outcome = upload(
            provider,
            scratch.path(),
            "docs/held.bin",
            b"sent a second time",
            RemotePrecondition::HashEquals(hash_hex_of_bytes(b"what was sent")),
        )
        .unwrap_or_else(|error| panic!("{name}: the backend failed the upload: {error}"));
        assert_eq!(
            outcome.content_hash,
            hash_hex_of_bytes(b"what the store kept"),
            "{name}: the hash of what the store holds, not of what was sent"
        );
        assert_eq!(
            outcome.bytes_total,
            b"what the store kept".len() as u64,
            "{name}"
        );
        assert_eq!(
            outcome.content_hash,
            provider.content_hash(&path).expect("hash"),
            "{name}: the outcome and the object have one hash"
        );
    }
}

/// A provider that owes nothing after a create takes the note of a
/// create with no recorded outcome and starts no work for it.
#[test]
fn contract_a_look_for_a_removal_answers_as_stat_where_the_backend_hides_nothing() {
    for under_test in providers_under_test() {
        let scratch = tempfile::TempDir::new().expect("scratch");
        let provider = under_test.provider.as_ref();
        let name = under_test.name;
        upload(
            provider,
            scratch.path(),
            "docs/there.txt",
            b"there",
            RemotePrecondition::Absent,
        )
        .unwrap_or_else(|error| panic!("{name}: upload failed: {error}"));
        let there = RemotePath::new("docs/there.txt").expect("path");
        let gone = RemotePath::new("docs/gone.txt").expect("path");

        let entry = provider
            .stat(&there)
            .expect("stat")
            .unwrap_or_else(|| panic!("{name}: the file is there"));
        assert_eq!(
            provider.look_for_removal(&there, None).expect("look"),
            RemovalLook::Present(entry),
            "{name}"
        );
        assert_eq!(
            provider.look_for_removal(&gone, None).expect("look"),
            RemovalLook::Absent,
            "{name}"
        );
        for path in [&there, &gone] {
            let refused = provider
                .restore_hidden(path)
                .expect_err("nothing is hidden, so nothing comes back");
            assert_eq!(refused.kind, ProviderErrorKind::Permanent, "{name}: {path}");
        }
    }
}

#[test]
fn contract_a_provider_that_owes_no_work_after_a_create_takes_the_note_of_one() {
    for under_test in providers_under_test() {
        let provider = under_test.provider.as_ref();
        let name = under_test.name;
        let path = RemotePath::new("docs/made.bin").expect("path");
        provider.note_unrecorded_create(&path, &hash_hex_of_bytes(b"made"), "op-made");
        assert!(
            provider.take_follow_up_changes().is_empty(),
            "{name}: no work is owed for the create"
        );
        assert_eq!(
            provider.stat(&path).expect("stat"),
            None,
            "{name}: the note writes nothing"
        );
    }
}

/// A provider that owes nothing after a write takes the note of a
/// write with no recorded outcome, with the time after which it left
/// or without one, starts no work for it, and owes no transfer.
#[test]
fn contract_a_provider_that_owes_no_work_after_a_write_takes_the_note_of_one() {
    for under_test in providers_under_test() {
        let ProviderUnderTest {
            name,
            provider,
            _sandbox,
            ..
        } = under_test;
        let provider: Arc<dyn Provider> = Arc::from(provider);
        let scratch = tempfile::TempDir::new().expect("scratch");
        let landed = upload(
            provider.as_ref(),
            scratch.path(),
            "notes/noted.txt",
            b"our edit",
            RemotePrecondition::Absent,
        )
        .unwrap_or_else(|error| panic!("{name}: upload failed: {error}"));
        let path = RemotePath::new("notes/noted.txt").expect("path");
        let before = provider.stat(&path).expect("stat");
        for sent_after in [
            None,
            Some(SystemTime::now() - std::time::Duration::from_secs(60)),
        ] {
            provider.note_unrecorded_write(
                &path,
                None,
                &hash_hex_of_bytes(b"base"),
                &landed.content_hash,
                "op-noted",
                sent_after,
            );
            assert!(
                provider.take_follow_up_changes().is_empty(),
                "{name}: no work is owed for the write ({sent_after:?})"
            );
            assert!(
                Arc::clone(&provider).take_owed_transfer().is_none(),
                "{name}: no transfer is owed for the write ({sent_after:?})"
            );
        }
        assert_eq!(
            provider.stat(&path).expect("stat"),
            before,
            "{name}: the note writes nothing"
        );
    }
}

#[test]
fn contract_changes_feed_reports_new_writes_or_is_unadvertised() {
    for under_test in providers_under_test() {
        let provider = under_test.provider.as_ref();
        let name = under_test.name;
        if !provider.capabilities().supports_remote_changes_feed {
            assert!(
                provider.poll_changes(None, 10).is_err(),
                "{name}: unadvertised feed must error"
            );
            continue;
        }
        // Feed correctness for the filesystem provider is covered by
        // its own suite (native watcher + manual feed); here we assert
        // the baseline poll shape only.
        match provider.poll_changes(None, 10) {
            Ok(ChangesPoll::Page(page)) => {
                assert!(page.changes.is_empty(), "{name}: baseline must be empty");
                assert!(!page.next_cursor.is_empty(), "{name}");
            }
            Ok(ChangesPoll::CursorExpired) => {
                panic!("{name}: a baseline poll must never expire")
            }
            Err(error) => panic!("{name}: baseline poll failed: {error}"),
        }
    }
}

/// A folder that a tool renamed in the cloud, and that the provider
/// listed before, comes as one move that names both of its paths and
/// nothing of what is in it. It has the id of the folder, and none from a
/// backend without ids: the move needs no id on the entries.
#[test]
fn contract_a_listed_folder_that_gets_another_name_is_one_move_with_both_paths() {
    // The filesystem provider knows a folder by its node, which Windows
    // does not read yet.
    if !cfg!(unix) {
        return;
    }
    for under_test in providers_under_test() {
        let Some((feed, cloud)) = under_test.manual_feed.as_ref() else {
            continue;
        };
        let provider = under_test.provider.as_ref();
        let name = under_test.name;
        let scratch = tempfile::TempDir::new().expect("scratch");
        let path = |text: &str| RemotePath::new(text).expect("path");
        upload(
            provider,
            scratch.path(),
            "album/cover.jpg",
            b"cover",
            RemotePrecondition::Absent,
        )
        .unwrap_or_else(|error| panic!("{name}: upload failed: {error}"));
        let start = SystemTime::now();
        feed.set_poll_time(start);
        let cursor = match provider.poll_changes(None, 100) {
            Ok(ChangesPoll::Page(page)) => page.next_cursor,
            other => panic!("{name}: baseline poll: {other:?}"),
        };
        // The engine lists after the baseline poll.
        provider
            .enumerate(&path("album"))
            .unwrap_or_else(|error| panic!("{name}: listing failed: {error}"));

        let id = provider
            .stat(&path("album"))
            .unwrap_or_else(|error| panic!("{name}: stat failed: {error}"))
            .and_then(|entry| entry.id);
        assert_eq!(
            id.is_some(),
            under_test.ids.are_for(RemoteEntryKind::Directory)
        );

        std::fs::rename(cloud.join("album"), cloud.join("pictures")).expect("rename");
        let renamed_at = start + Duration::from_millis(100);
        feed.emit(cloud.join("album"), WatchEventKind::Renamed, renamed_at);
        feed.emit(cloud.join("pictures"), WatchEventKind::Renamed, renamed_at);
        feed.set_poll_time(renamed_at);
        let page = match provider.poll_changes(Some(&cursor), 100) {
            Ok(ChangesPoll::Page(page)) => page,
            other => panic!("{name}: poll: {other:?}"),
        };
        let changes: Vec<_> = page
            .changes
            .iter()
            .map(|change| (change.path.clone(), change.kind.clone(), change.id.clone()))
            .collect();
        assert_eq!(
            changes,
            vec![(
                path("pictures"),
                vapor_providers::RemoteChangeKind::Moved {
                    from: path("album"),
                    entry_kind: RemoteEntryKind::Directory,
                },
                id
            )],
            "{name}"
        );
        feed.set_poll_time(renamed_at + Duration::from_secs(10));
        match provider.poll_changes(Some(&page.next_cursor), 100) {
            Ok(ChangesPoll::Page(page)) => {
                assert!(page.changes.is_empty(), "{name}: {:?}", page.changes)
            }
            other => panic!("{name}: later poll: {other:?}"),
        }
    }
}

#[test]
fn contract_a_provider_that_owes_no_work_after_a_write_reports_none_and_takes_no_record() {
    for under_test in providers_under_test() {
        let provider = under_test.provider.as_ref();
        let name = under_test.name;
        let scratch = tempfile::TempDir::new().expect("scratch");

        // A fresh write and a guarded overwrite: each of these backends
        // makes the check and the write one step, or holds the replaced
        // file in its hands at once, so nothing is left to do later.
        let first = upload(
            provider,
            scratch.path(),
            "notes/owed.txt",
            b"first",
            RemotePrecondition::Absent,
        )
        .unwrap_or_else(|error| panic!("{name}: upload failed: {error}"));
        upload(
            provider,
            scratch.path(),
            "notes/owed.txt",
            b"second",
            RemotePrecondition::HashEquals(first.content_hash),
        )
        .unwrap_or_else(|error| panic!("{name}: guarded overwrite failed: {error}"));
        assert!(
            provider.take_follow_up_changes().is_empty(),
            "{name}: no work is owed after a write"
        );

        // A record that another backend stored is not kept: the engine
        // forgets what the provider does not take.
        let records = vec!["a record of another backend".to_string()];
        assert_eq!(
            provider.resume_follow_ups(records.clone()),
            records,
            "{name}: a record it cannot do is handed straight back"
        );
    }
}

/// The engine asks for the object of a file by its id, whatever has its name by then.
#[test]
fn contract_a_file_with_an_id_is_there_under_each_name_until_it_is_removed() {
    for under_test in providers_under_test() {
        let provider = under_test.provider.as_ref();
        let name = under_test.name;
        let scratch = tempfile::TempDir::new().expect("scratch");
        let path = |text: &str| RemotePath::new(text).expect("path");
        let text = "object/one.txt";
        let written = upload(
            provider,
            scratch.path(),
            text,
            b"1",
            RemotePrecondition::Absent,
        )
        .unwrap_or_else(|error| panic!("{name}: upload failed: {error}"));
        let Some(id) = written.remote_id else {
            continue;
        };
        let is_there = || (provider.has_object(&id)).unwrap_or_else(|why| panic!("{name}: {why}"));
        assert!(is_there(), "{name}: it went up");
        let mut last = path(text);
        if provider.capabilities().supports_server_side_move {
            last = path("object/two.txt");
            (provider.move_object(&path(text), &last, "op-move", None, None))
                .unwrap_or_else(|error| panic!("{name}: move failed: {error}"));
            assert!(is_there(), "{name}: it has another name");
        }
        let again = upload(
            provider,
            scratch.path(),
            "object/three.txt",
            b"1",
            RemotePrecondition::Absent,
        );
        again.unwrap_or_else(|error| panic!("{name}: upload failed: {error}"));
        (provider.delete(&last, "op-delete", None))
            .unwrap_or_else(|error| panic!("{name}: delete failed: {error}"));
        assert!(!is_there(), "{name}: an equal file is another object");
    }
}

#[test]
fn contract_object_ids_are_for_each_object_of_a_kind_and_stay_with_a_moved_object() {
    for under_test in providers_under_test() {
        let provider = under_test.provider.as_ref();
        let name = under_test.name;
        let scratch = tempfile::TempDir::new().expect("scratch");
        let path = |text: &str| RemotePath::new(text).expect("path");

        let written = upload(
            provider,
            scratch.path(),
            "ids/first.txt",
            b"first",
            RemotePrecondition::Absent,
        )
        .unwrap_or_else(|error| panic!("{name}: upload failed: {error}"));
        let second = upload(
            provider,
            scratch.path(),
            "ids/second.txt",
            b"second",
            RemotePrecondition::Absent,
        )
        .unwrap_or_else(|error| panic!("{name}: upload failed: {error}"));

        // A folder and two files: a backend has ids for each of them, for
        // the folder and no file, or for none. The engine pairs a renamed
        // entry by its id, so an id on some files only would pair some
        // renames and not others.
        let listed = |folder: &str| {
            let folder = if folder.is_empty() {
                RemotePath::root()
            } else {
                path(folder)
            };
            provider
                .enumerate(&folder)
                .unwrap_or_else(|error| panic!("{name}: enumerate failed: {error}"))
        };
        let mut entries = listed("");
        entries.extend(listed("ids"));
        assert_eq!(entries.len(), 3, "{name}: {entries:?}");
        let ids: Vec<&str> = entries
            .iter()
            .filter_map(|entry| entry.id.as_deref())
            .collect();
        for entry in &entries {
            assert_eq!(
                entry.id.is_some(),
                under_test.ids.are_for(entry.kind),
                "{name}: an id for each entry of a kind, or for none: {entries:?}"
            );
        }
        let unique: std::collections::BTreeSet<&str> = ids.iter().copied().collect();
        assert_eq!(unique.len(), ids.len(), "{name}: one id, one object");

        // One object, one id, in every call that names it: the listing,
        // a lookup, and the transfers that wrote and read it.
        let stat_id = |text: &str| {
            provider
                .stat(&path(text))
                .unwrap_or_else(|error| panic!("{name}: stat failed: {error}"))
                .and_then(|entry| entry.id)
        };
        let listed_id = |entries: &[RemoteEntry], text: &str| {
            entries
                .iter()
                .find(|entry| entry.path.as_str() == text)
                .unwrap_or_else(|| panic!("{name}: {text} is not listed: {entries:?}"))
                .id
                .clone()
        };
        for (text, transfer) in [("ids/first.txt", &written), ("ids/second.txt", &second)] {
            assert_eq!(
                listed_id(&entries, text),
                transfer.remote_id,
                "{name}: the listing and the upload name {text} by one id"
            );
            assert_eq!(
                stat_id(text),
                transfer.remote_id,
                "{name}: a lookup and the upload name {text} by one id"
            );
        }
        assert_eq!(
            stat_id("ids"),
            listed_id(&entries, "ids"),
            "{name}: a lookup and the listing name the folder by one id"
        );
        let downloaded = provider
            .begin_download(DownloadRequest {
                remote_path: path("ids/first.txt"),
                destination: scratch.path().join("first.bin"),
            })
            .and_then(drive)
            .unwrap_or_else(|error| panic!("{name}: download failed: {error}"));
        assert_eq!(
            downloaded.remote_id, written.remote_id,
            "{name}: a download names the object it read by the id of its upload"
        );
        // A transfer names the folder that holds its object by the id
        // that the listing gives the folder.
        let folder = listed_id(&entries, "ids")
            .map(|id| (path("ids"), id))
            .into_iter()
            .collect::<Vec<_>>();
        for (what, transfer) in [("upload", &written), ("download", &downloaded)] {
            assert_eq!(
                transfer.folder_ids, folder,
                "{name}: the folders of the {what}"
            );
        }

        // An overwrite writes the same object: its id stays.
        let overwritten = upload(
            provider,
            scratch.path(),
            "ids/first.txt",
            b"first, again",
            RemotePrecondition::HashEquals(written.content_hash.clone()),
        )
        .unwrap_or_else(|error| panic!("{name}: overwrite failed: {error}"));
        assert_eq!(overwritten.remote_id, written.remote_id, "{name}");
        assert_eq!(stat_id("ids/first.txt"), written.remote_id, "{name}");

        // The id is the object's, not the path's: it stays under a new
        // name, in a lookup and in the listing.
        let moved = provider.capabilities().supports_server_side_move;
        // A move that names an object takes that one and no other: the
        // engine looked before, and another object can have the name now.
        let look = |text: &str| {
            let entry = provider.stat(&path(text));
            entry
                .ok()
                .flatten()
                .unwrap_or_else(|| panic!("{name}: no {text}"))
        };
        let no_other_moves = |from: &str| {
            let before = stat_id(from);
            // The object that the engine saw had another id. A backend with no
            // id for the entry can be unable to tell the two apart.
            let there = look(from);
            if there.id.is_none() {
                return;
            }
            let seen = RemoteEntry {
                id: Some("an-id-of-no-object".to_string()),
                ..there
            };
            let error = provider
                .move_object(
                    &path(from),
                    &path("ids-elsewhere"),
                    "op-other",
                    None,
                    Some(&seen),
                )
                .expect_err("another object is there");
            assert_eq!(
                error.kind,
                vapor_shared::ProviderErrorKind::NotFound,
                "{name}: {from}"
            );
            assert_eq!(stat_id(from), before, "{name}: {from} stays");
            assert!(
                provider
                    .stat(&path("ids-elsewhere"))
                    .is_ok_and(|entry| entry.is_none()),
                "{name}: {from} did not move"
            );
        };
        if moved {
            no_other_moves("ids/first.txt");
            provider
                .move_object(
                    &path("ids/first.txt"),
                    &path("ids/moved.txt"),
                    "op-move",
                    None,
                    Some(&look("ids/first.txt")),
                )
                .unwrap_or_else(|error| panic!("{name}: move failed: {error}"));
            assert_eq!(stat_id("ids/moved.txt"), written.remote_id, "{name}");
            assert_eq!(
                listed_id(&listed("ids"), "ids/moved.txt"),
                written.remote_id,
                "{name}"
            );
        }

        // The same for a folder, and one that is made at the free name is
        // another folder. The mock with ids moves files only.
        if moved && under_test.ids == Ids::Folders {
            let before = stat_id("ids");
            no_other_moves("ids");
            provider
                .move_object(
                    &path("ids"),
                    &path("named"),
                    "op-folder",
                    None,
                    Some(&look("ids")),
                )
                .unwrap_or_else(|error| panic!("{name}: move failed: {error}"));
            assert_eq!(stat_id("named"), before, "{name}");
            let made_again = upload(
                provider,
                scratch.path(),
                "ids/new.txt",
                b"in a new folder",
                RemotePrecondition::Absent,
            )
            .unwrap_or_else(|error| panic!("{name}: upload failed: {error}"));
            let new = stat_id("ids");
            assert!(new.is_some() && new != before, "{name}: {new:?}");
            assert_eq!(
                made_again.folder_ids,
                [(path("ids"), new.expect("an id"))],
                "{name}: the upload names the folder that it made"
            );
            // Back as it was, for the rest of the test.
            provider
                .delete(&path("ids/new.txt"), "op-delete", None)
                .and_then(|_| provider.delete(&path("ids"), "op-delete", None))
                .and_then(|_| {
                    provider.move_object(&path("named"), &path("ids"), "op-back", None, None)
                })
                .unwrap_or_else(|error| panic!("{name}: the way back failed: {error}"));
            assert_eq!(stat_id("ids"), before, "{name}");
        }

        // The ids that the engine stored come back at a start. They
        // are what the engine believed: an id for a path makes no
        // object, and a backend without ids keeps nothing.
        provider.restore_remote_ids(vec![RemoteIdentity {
            path: path("ids/never-there.txt"),
            kind: RemoteEntryKind::File,
            id: "an-id-of-no-object".to_string(),
        }]);
        assert!(
            provider
                .stat(&path("ids/never-there.txt"))
                .is_ok_and(|entry| entry.is_none()),
            "{name}: a path that came back is no object"
        );
        assert_eq!(
            listed("ids").len(),
            2,
            "{name}: the listing is what the backend holds"
        );

        // A name that is free again, after a removal or a move, holds a
        // new object, with an id that no object had before.
        if under_test.ids == Ids::All {
            provider
                .delete(&path("ids/second.txt"), "op-delete", None)
                .unwrap_or_else(|error| panic!("{name}: delete failed: {error}"));
            let mut freed = vec![("ids/second.txt", &second)];
            if moved {
                freed.push(("ids/first.txt", &written));
            }
            for (text, before) in freed {
                let again = upload(
                    provider,
                    scratch.path(),
                    text,
                    b"a new object",
                    RemotePrecondition::Absent,
                )
                .unwrap_or_else(|error| panic!("{name}: upload failed: {error}"));
                assert!(
                    again.remote_id.is_some() && again.remote_id != before.remote_id,
                    "{name}: {text} holds a new object: {again:?}"
                );
                assert_eq!(stat_id(text), again.remote_id, "{name}");
            }
            let now = listed("ids");
            let unique: std::collections::BTreeSet<Option<&str>> =
                now.iter().map(|entry| entry.id.as_deref()).collect();
            assert_eq!(
                unique.len(),
                now.len(),
                "{name}: one id, one object: {now:?}"
            );
        }
    }
}

#[test]
fn contract_a_take_never_makes_a_root_and_two_spellings_of_one_are_one_place() {
    for under_test in providers_under_test() {
        let name = under_test.name;
        let provider = under_test.provider.as_ref();
        let roots = &under_test.roots;
        let same = |left: &str, right: &str| {
            provider
                .same_cloud_place(left, right)
                .unwrap_or_else(|error| panic!("{name}: {error:?}"))
        };
        assert!(same(&roots.root, &roots.root), "{name}");
        assert!(same(&roots.root, &format!("{}/", roots.root)), "{name}");
        assert!(!same(&roots.root, &roots.other), "{name}");
        if let Some(another) = &roots.another_spelling {
            assert!(same(&roots.root, another), "{name}");
        }
        if let Some(missing) = &roots.missing {
            assert!(!same(&roots.root, missing), "{name}");
            // A second take finds no folder either: the first one made
            // none.
            for _ in 0..2 {
                let error = provider
                    .take_cloud_root(missing, None)
                    .expect_err("no folder to take");
                assert_eq!(error.kind, ProviderErrorKind::NotFound, "{name}");
            }
        }

        // A take of the root that is there: the provider works in it,
        // and answers with the identity that the root carries.
        let adopted = provider
            .adopt_root(&roots.root, "contract-device")
            .unwrap_or_else(|error| panic!("{name}: {error:?}"));
        let taken = provider
            .take_cloud_root(&roots.root, adopted.as_deref())
            .unwrap_or_else(|error| panic!("{name}: {error:?}"));
        assert_eq!(taken, adopted, "{name}");
        // A take that asks for another identity answers with the one
        // that the folder at the path carries.
        if adopted.is_some() {
            let taken = provider
                .take_cloud_root(&roots.root, Some("another folder"))
                .unwrap_or_else(|error| panic!("{name}: {error:?}"));
            assert_eq!(taken, adopted, "{name}");
        }
        let scratch = tempfile::TempDir::new().expect("scratch");
        upload(
            provider,
            scratch.path(),
            "taken.txt",
            b"taken",
            RemotePrecondition::None,
        )
        .unwrap_or_else(|error| panic!("{name}: {error:?}"));
        let path = RemotePath::new("taken.txt").expect("path");
        assert!(
            provider.stat(&path).expect("stat").is_some(),
            "{name}: an upload after the take lands in the root"
        );
    }
}

#[test]
fn contract_a_backend_with_one_object_for_a_name_merges_no_root() {
    // None of these backends holds two folders of one name in one
    // folder: no root is the later one of two, and the answer changes
    // nothing, whatever the engine allows.
    for under_test in providers_under_test() {
        let name = under_test.name;
        let provider = under_test.provider.as_ref();
        let adopted = provider
            .adopt_root(&under_test.roots.root, "contract-device")
            .unwrap_or_else(|error| panic!("{name}: {error:?}"))
            .unwrap_or_default();
        let scratch = tempfile::TempDir::new().expect("scratch");
        upload(
            provider,
            scratch.path(),
            "kept.txt",
            b"kept",
            RemotePrecondition::None,
        )
        .unwrap_or_else(|error| panic!("{name}: {error:?}"));
        for may_act in [false, true] {
            let answer = provider
                .root_merge(&adopted, "another folder", may_act)
                .unwrap_or_else(|error| panic!("{name}: {error:?}"));
            assert_eq!(answer, RootMerge::None, "{name}");
        }
        let path = RemotePath::new("kept.txt").expect("path");
        assert!(
            provider.stat(&path).expect("stat").is_some(),
            "{name}: the root keeps what it holds"
        );
    }
}

#[test]
fn contract_scope_rejects_traversal_shapes_at_the_type_boundary() {
    // RemotePath is the shared scope-safety gate: no provider can even
    // be asked to touch a traversal path.
    assert!(RemotePath::new("../escape").is_err());
    assert!(RemotePath::new("a/../../b").is_err());
    assert!(RemotePath::new("/absolute").is_err());
}

/// Cheap adapter-overhead guard: a hundred small uploads through the
/// full session machinery must complete well inside a budget sized
/// for a regression, not for a slow disk. Each upload fsyncs, and a
/// Windows CI runner spends about 50 ms on that alone, so the budget
/// is an order of magnitude above a slow host's normal: it catches
/// "someone made every session step allocate/copy quadratically",
/// not SLO-grade measurement (that is Tier 2).
#[test]
fn timing_guardrail_session_overhead_stays_under_budget() {
    let sandbox = tempfile::TempDir::new().expect("sandbox");
    let cloud = sandbox.path().join("cloud");
    std::fs::create_dir_all(&cloud).expect("cloud root");
    let provider = FilesystemProvider::with_root(&cloud).expect("provider");
    let scratch = tempfile::TempDir::new().expect("scratch");

    let started = std::time::Instant::now();
    for index in 0..100 {
        upload(
            &provider,
            scratch.path(),
            &format!("perf/file-{index}.txt"),
            format!("payload {index}").as_bytes(),
            RemotePrecondition::None,
        )
        .expect("upload");
    }
    let elapsed = started.elapsed();
    assert!(
        elapsed < std::time::Duration::from_secs(60),
        "100 small uploads took {elapsed:?}; the adapter overhead regressed"
    );
}

// ---------------------------------------------------------------------
// Object-store-style mock: content-addressed blobs, no rename, no tags,
// no changes feed (S3/R2-shaped capability profile).
// ---------------------------------------------------------------------

struct MockObjectStoreProvider {
    objects: Mutex<BTreeMap<String, Vec<u8>>>,
    kept_instead: KeptInstead,
}

impl MockObjectStoreProvider {
    fn new() -> Self {
        Self {
            objects: Mutex::new(BTreeMap::new()),
            kept_instead: KeptInstead::default(),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, BTreeMap<String, Vec<u8>>> {
        self.objects.lock().expect("mock store mutex")
    }
}

impl Provider for MockObjectStoreProvider {
    fn name(&self) -> &'static str {
        "object_store_mock"
    }

    fn capabilities(&self) -> ProviderCapabilities {
        ProviderCapabilities {
            supports_remote_changes_feed: false,
            supports_server_side_move: false,
            changes_feed_is_watched: false,
            small_transfers_share_a_commit: false,
            paced_small_lanes: false,
            changes_feed_reports_the_root: false,
            cloud_on_device: false,
        }
    }

    fn ensure_cloud_root(&self, _cloud_root: &str) -> Result<(), ProviderError> {
        Ok(())
    }
    fn take_cloud_root(
        &self,
        _cloud_root: &str,
        _identity: Option<&str>,
    ) -> Result<Option<String>, ProviderError> {
        Ok(None)
    }

    fn enumerate(&self, directory: &RemotePath) -> Result<Vec<RemoteEntry>, ProviderError> {
        let prefix = if directory.is_root() {
            String::new()
        } else {
            format!("{}/", directory.as_str())
        };
        let objects = self.lock();
        let mut entries = Vec::new();
        let mut seen_dirs = std::collections::BTreeSet::new();
        for (key, content) in objects.iter() {
            let Some(rest) = key.strip_prefix(&prefix) else {
                continue;
            };
            match rest.split_once('/') {
                Some((child_dir, _)) => {
                    if seen_dirs.insert(child_dir.to_string()) {
                        entries.push(RemoteEntry {
                            path: directory.join(child_dir).expect("child dir"),
                            kind: RemoteEntryKind::Directory,
                            size_bytes: 0,
                            modified_at: SystemTime::UNIX_EPOCH,
                            content_hash: None,
                            op_id: None,
                            id: None,
                            tag_is_of_a_move: false,
                        });
                    }
                }
                None => entries.push(RemoteEntry {
                    path: directory.join(rest).expect("child file"),
                    kind: RemoteEntryKind::File,
                    size_bytes: content.len() as u64,
                    modified_at: SystemTime::UNIX_EPOCH,
                    content_hash: Some(hash_hex_of_bytes(content)),
                    op_id: None,
                    id: None,
                    tag_is_of_a_move: false,
                }),
            }
        }
        Ok(entries)
    }

    fn stat(&self, path: &RemotePath) -> Result<Option<RemoteEntry>, ProviderError> {
        Ok(self.lock().get(path.as_str()).map(|content| RemoteEntry {
            path: path.clone(),
            kind: RemoteEntryKind::File,
            size_bytes: content.len() as u64,
            modified_at: SystemTime::UNIX_EPOCH,
            content_hash: Some(hash_hex_of_bytes(content)),
            op_id: None,
            id: None,
            tag_is_of_a_move: false,
        }))
    }

    fn content_hash(&self, path: &RemotePath) -> Result<String, ProviderError> {
        self.lock()
            .get(path.as_str())
            .map(|content| hash_hex_of_bytes(content))
            .ok_or_else(|| ProviderError::not_found(format!("no object at {path}")))
    }

    fn begin_upload(
        &self,
        request: UploadRequest,
    ) -> Result<Box<dyn TransferSession>, ProviderError> {
        let content = std::fs::read(&request.local_source)
            .map_err(|error| ProviderError::upload_source(&request.local_source, &error))?;
        let mut objects = self.lock();
        // A folder is there for as long as an object is under it.
        if let Some(known) = &request.folder_known {
            let under = format!("{known}/");
            if !objects.keys().any(|key| key.starts_with(&under)) {
                return Err(ProviderError::folder_gone(known, &request.remote_path));
            }
        }
        match &request.precondition {
            RemotePrecondition::None => {}
            RemotePrecondition::Absent => {
                if objects.contains_key(request.remote_path.as_str()) {
                    return Err(ProviderError::precondition_failed("object exists"));
                }
            }
            RemotePrecondition::HashEquals(expected)
            | RemotePrecondition::SameObject {
                content_hash: expected,
                ..
            } => {
                let current = objects
                    .get(request.remote_path.as_str())
                    .map(|content| hash_hex_of_bytes(content));
                if current.as_ref() != Some(expected) {
                    return Err(ProviderError::precondition_failed("object diverged"));
                }
            }
        }
        if !request.planned_hash.is(&hash_hex_of_bytes(&content)) {
            return Err(not_the_planned_bytes());
        }
        // The outcome carries the checksum of what the store holds.
        let content = self
            .kept_instead
            .lock()
            .expect("store fault mutex")
            .take()
            .unwrap_or(content);
        let hash = hash_hex_of_bytes(&content);
        let bytes = content.len() as u64;
        objects.insert(request.remote_path.as_str().to_string(), content);
        Ok(Box::new(ImmediateSession {
            outcome: Some(TransferOutcome {
                bytes_total: bytes,
                content_hash: hash,
                remote_modified_at: None,
                remote_id: None,
                folder_ids: Vec::new(),
                left_its_name: false,
            }),
        }))
    }

    fn begin_download(
        &self,
        request: DownloadRequest,
    ) -> Result<Box<dyn TransferSession>, ProviderError> {
        let content = self
            .lock()
            .get(request.remote_path.as_str())
            .cloned()
            .ok_or_else(|| {
                ProviderError::not_found(format!("no object at {}", request.remote_path))
            })?;
        std::fs::write(&request.destination, &content).map_err(|error| {
            ProviderError::download_write("write", &request.destination, &error)
        })?;
        Ok(Box::new(ImmediateSession {
            outcome: Some(TransferOutcome {
                bytes_total: content.len() as u64,
                content_hash: hash_hex_of_bytes(&content),
                remote_modified_at: None,
                remote_id: None,
                folder_ids: Vec::new(),
                left_its_name: false,
            }),
        }))
    }

    fn delete(
        &self,
        path: &RemotePath,
        _op_id: &str,
        seen: Option<&RemoteEntry>,
    ) -> Result<DeleteOutcome, ProviderError> {
        // One lock for the comparison and the removal, so no write lands
        // between the two.
        let mut objects = self.lock();
        let Some(content) = objects.get(path.as_str()) else {
            return Err(ProviderError::not_found(format!("no object at {path}")));
        };
        let as_seen = seen.is_none_or(|seen| {
            seen.kind == RemoteEntryKind::File
                && seen.content_hash.as_deref() == Some(hash_hex_of_bytes(content).as_str())
        });
        if !as_seen {
            return Ok(DeleteOutcome::NotAsSeen);
        }
        objects.remove(path.as_str());
        Ok(DeleteOutcome::Removed)
    }

    fn poll_changes(
        &self,
        _cursor: Option<&str>,
        _max_changes: usize,
    ) -> Result<ChangesPoll, ProviderError> {
        Err(ProviderError::permanent("no changes feed"))
    }
}

struct ImmediateSession {
    outcome: Option<TransferOutcome>,
}

impl TransferSession for ImmediateSession {
    fn step(&mut self, _max_bytes: u64) -> Result<TransferStep, ProviderError> {
        Ok(TransferStep::Completed(
            self.outcome
                .take()
                .expect("session stepped past completion"),
        ))
    }

    fn abort(&mut self) {}
}

// ---------------------------------------------------------------------
// Mock with ids, in the shape of Google Drive: every file and folder
// has an id that no object under the root had before, a move and an
// overwrite keep it, and an upload writes its content and its op-id tag
// together at its last step, so one that is given up writes nothing. No
// changes feed.
// ---------------------------------------------------------------------

struct MockIdStoreProvider {
    store: Arc<Mutex<IdStore>>,
    kept_instead: KeptInstead,
}

#[derive(Default)]
struct IdStore {
    /// How many ids were given out. An id is never given out twice.
    issued: u64,
    /// How many writes landed: the clock of the modification times.
    writes: u64,
    objects: BTreeMap<String, IdObject>,
}

struct IdObject {
    id: String,
    /// `None` for a folder.
    file: Option<IdFile>,
}

struct IdFile {
    content: Vec<u8>,
    op_id: String,
    modified_at: SystemTime,
}

impl IdStore {
    fn new_id(&mut self) -> String {
        self.issued += 1;
        format!("id-{}", self.issued)
    }

    fn entry(&self, path: &RemotePath) -> Option<RemoteEntry> {
        let object = self.objects.get(path.as_str())?;
        Some(match &object.file {
            Some(file) => RemoteEntry {
                path: path.clone(),
                kind: RemoteEntryKind::File,
                size_bytes: file.content.len() as u64,
                modified_at: file.modified_at,
                content_hash: Some(hash_hex_of_bytes(&file.content)),
                op_id: Some(file.op_id.clone()),
                id: Some(object.id.clone()),
                tag_is_of_a_move: false,
            },
            None => RemoteEntry {
                path: path.clone(),
                kind: RemoteEntryKind::Directory,
                size_bytes: 0,
                modified_at: SystemTime::UNIX_EPOCH,
                content_hash: None,
                op_id: None,
                id: Some(object.id.clone()),
                tag_is_of_a_move: false,
            },
        })
    }

    fn file(&self, path: &RemotePath) -> Result<(&str, &IdFile), ProviderError> {
        match self.objects.get(path.as_str()) {
            Some(IdObject {
                id,
                file: Some(file),
            }) => Ok((id, file)),
            _ => Err(ProviderError::not_found(format!("no file at {path}"))),
        }
    }

    fn check(
        &self,
        path: &RemotePath,
        precondition: &RemotePrecondition,
    ) -> Result<(), ProviderError> {
        let current = self.objects.get(path.as_str());
        if current.is_some_and(|object| object.file.is_none()) {
            return Err(ProviderError::precondition_failed("a folder has the name"));
        }
        let current_hash = current
            .and_then(|object| object.file.as_ref())
            .map(|file| hash_hex_of_bytes(&file.content));
        match precondition {
            RemotePrecondition::None => Ok(()),
            RemotePrecondition::Absent if current.is_none() => Ok(()),
            RemotePrecondition::HashEquals(expected) if current_hash.as_ref() == Some(expected) => {
                Ok(())
            }
            RemotePrecondition::SameObject { id, content_hash }
                if current.is_some_and(|object| object.id == *id)
                    && current_hash.as_ref() == Some(content_hash) =>
            {
                Ok(())
            }
            _ => Err(ProviderError::precondition_failed("object diverged")),
        }
    }

    /// The refusal of a write to `path` when nothing is at `known`.
    fn holds_the_known_folder(
        &self,
        known: Option<&RemotePath>,
        path: &RemotePath,
    ) -> Result<(), ProviderError> {
        match known {
            Some(known) if !self.objects.contains_key(known.as_str()) => {
                Err(ProviderError::folder_gone(known, path))
            }
            _ => Ok(()),
        }
    }

    /// Makes the folders on the way to `path` that are not there yet.
    fn make_parents(&mut self, path: &RemotePath) -> Result<(), ProviderError> {
        let mut missing = Vec::new();
        let mut parent = path.parent();
        while let Some(folder) = parent.filter(|folder| !folder.is_root()) {
            match self.objects.get(folder.as_str()) {
                Some(object) if object.file.is_some() => {
                    return Err(ProviderError::permanent(format!(
                        "a file has the name of the folder {folder}"
                    )));
                }
                Some(_) => break,
                None => missing.push(folder.as_str().to_string()),
            }
            parent = folder.parent();
        }
        for folder in missing.into_iter().rev() {
            let id = self.new_id();
            self.objects.insert(folder, IdObject { id, file: None });
        }
        Ok(())
    }

    /// The folders above `path`, from the top down, with their ids.
    fn folder_ids_above(&self, path: &RemotePath) -> Vec<(RemotePath, String)> {
        let mut folders = Vec::new();
        let mut parent = path.parent();
        while let Some(folder) = parent.filter(|folder| !folder.is_root()) {
            if let Some(object) = self.objects.get(folder.as_str()) {
                folders.push((folder.clone(), object.id.clone()));
            }
            parent = folder.parent();
        }
        folders.reverse();
        folders
    }
}

impl MockIdStoreProvider {
    fn new() -> Self {
        Self {
            store: Arc::new(Mutex::new(IdStore::default())),
            kept_instead: KeptInstead::default(),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, IdStore> {
        self.store.lock().expect("id store mutex")
    }
}

impl Provider for MockIdStoreProvider {
    fn name(&self) -> &'static str {
        "id_store_mock"
    }

    fn capabilities(&self) -> ProviderCapabilities {
        ProviderCapabilities {
            supports_remote_changes_feed: false,
            supports_server_side_move: true,
            changes_feed_is_watched: false,
            small_transfers_share_a_commit: false,
            paced_small_lanes: false,
            changes_feed_reports_the_root: false,
            cloud_on_device: false,
        }
    }

    fn ensure_cloud_root(&self, _cloud_root: &str) -> Result<(), ProviderError> {
        Ok(())
    }
    fn take_cloud_root(
        &self,
        _cloud_root: &str,
        _identity: Option<&str>,
    ) -> Result<Option<String>, ProviderError> {
        Ok(None)
    }

    fn enumerate(&self, directory: &RemotePath) -> Result<Vec<RemoteEntry>, ProviderError> {
        let store = self.lock();
        if !directory.is_root()
            && store.entry(directory).map(|entry| entry.kind) != Some(RemoteEntryKind::Directory)
        {
            return Err(ProviderError::not_found(format!(
                "no folder at {directory}"
            )));
        }
        let mut entries = Vec::new();
        for key in store.objects.keys() {
            let path = RemotePath::new(key.as_str()).expect("stored path");
            if path.parent().as_ref() == Some(directory) {
                entries.extend(store.entry(&path));
            }
        }
        Ok(entries)
    }

    fn stat(&self, path: &RemotePath) -> Result<Option<RemoteEntry>, ProviderError> {
        Ok(self.lock().entry(path))
    }

    fn has_object(&self, id: &str) -> Result<bool, ProviderError> {
        Ok(self.lock().objects.values().any(|object| object.id == id))
    }

    fn content_hash(&self, path: &RemotePath) -> Result<String, ProviderError> {
        let store = self.lock();
        let (_, file) = store.file(path)?;
        Ok(hash_hex_of_bytes(&file.content))
    }

    fn begin_upload(
        &self,
        request: UploadRequest,
    ) -> Result<Box<dyn TransferSession>, ProviderError> {
        let content = std::fs::read(&request.local_source)
            .map_err(|error| ProviderError::upload_source(&request.local_source, &error))?;
        {
            let store = self.lock();
            store.holds_the_known_folder(request.folder_known.as_ref(), &request.remote_path)?;
            store.check(&request.remote_path, &request.precondition)?;
        }
        Ok(Box::new(IdUploadSession {
            store: Arc::clone(&self.store),
            kept_instead: Arc::clone(&self.kept_instead),
            request,
            content,
            sent: 0,
            finished: false,
        }))
    }

    fn begin_download(
        &self,
        request: DownloadRequest,
    ) -> Result<Box<dyn TransferSession>, ProviderError> {
        let store = self.lock();
        let (id, file) = store.file(&request.remote_path)?;
        std::fs::write(&request.destination, &file.content).map_err(|error| {
            ProviderError::download_write("write", &request.destination, &error)
        })?;
        Ok(Box::new(ImmediateSession {
            outcome: Some(TransferOutcome {
                bytes_total: file.content.len() as u64,
                content_hash: hash_hex_of_bytes(&file.content),
                remote_modified_at: Some(file.modified_at),
                remote_id: Some(id.to_string()),
                folder_ids: store.folder_ids_above(&request.remote_path),
                left_its_name: false,
            }),
        }))
    }

    /// Removes a file, or a folder that holds nothing, as the
    /// filesystem provider does.
    fn delete(
        &self,
        path: &RemotePath,
        _op_id: &str,
        seen: Option<&RemoteEntry>,
    ) -> Result<DeleteOutcome, ProviderError> {
        // One lock for the comparison and the removal, so no write lands
        // between the two.
        let mut store = self.lock();
        let Some(now) = store.entry(path) else {
            return Err(ProviderError::not_found(format!("no object at {path}")));
        };
        let as_seen = seen.is_none_or(|seen| {
            seen.kind == now.kind && seen.id == now.id && seen.content_hash == now.content_hash
        });
        if !as_seen {
            return Ok(DeleteOutcome::NotAsSeen);
        }
        let under = format!("{}/", path.as_str());
        if store.objects.keys().any(|key| key.starts_with(&under)) {
            return Ok(DeleteOutcome::NotAsSeen);
        }
        store.objects.remove(path.as_str());
        Ok(DeleteOutcome::Removed)
    }

    fn move_object(
        &self,
        from: &RemotePath,
        to: &RemotePath,
        op_id: &str,
        folder_known: Option<&RemotePath>,
        seen: Option<&RemoteEntry>,
    ) -> Result<(), ProviderError> {
        let mut store = self.lock();
        let (id, _) = store.file(from)?;
        if seen.is_some_and(|seen| seen.id.as_deref() != Some(id)) {
            return Err(ProviderError::move_source_is_another(from));
        }
        store.holds_the_known_folder(folder_known, to)?;
        if store.objects.contains_key(to.as_str()) {
            return Err(ProviderError::precondition_failed(
                "the destination is taken",
            ));
        }
        store.make_parents(to)?;
        let mut object = store.objects.remove(from.as_str()).expect("checked above");
        if let Some(file) = object.file.as_mut() {
            file.op_id = op_id.to_string();
        }
        store.objects.insert(to.as_str().to_string(), object);
        Ok(())
    }

    fn poll_changes(
        &self,
        _cursor: Option<&str>,
        _max_changes: usize,
    ) -> Result<ChangesPoll, ProviderError> {
        Err(ProviderError::permanent("no changes feed"))
    }
}

/// An upload that holds its bytes until its last step, which checks the
/// precondition again and writes the content with its tag in one go.
struct IdUploadSession {
    store: Arc<Mutex<IdStore>>,
    kept_instead: KeptInstead,
    request: UploadRequest,
    content: Vec<u8>,
    sent: u64,
    finished: bool,
}

impl IdUploadSession {
    fn commit(&mut self) -> Result<TransferOutcome, ProviderError> {
        if !self
            .request
            .planned_hash
            .is(&hash_hex_of_bytes(&self.content))
        {
            self.finished = true;
            return Err(not_the_planned_bytes());
        }
        let mut store = self.store.lock().expect("id store mutex");
        let path = &self.request.remote_path;
        store.holds_the_known_folder(self.request.folder_known.as_ref(), path)?;
        store.check(path, &self.request.precondition)?;
        store.make_parents(path)?;
        let id = match store.objects.get(path.as_str()) {
            Some(object) => object.id.clone(),
            None => store.new_id(),
        };
        store.writes += 1;
        let modified_at = SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(store.writes);
        // The outcome carries the checksum of what the store holds.
        let sent = std::mem::take(&mut self.content);
        let content = self
            .kept_instead
            .lock()
            .expect("store fault mutex")
            .take()
            .unwrap_or(sent);
        let outcome = TransferOutcome {
            bytes_total: content.len() as u64,
            content_hash: hash_hex_of_bytes(&content),
            remote_modified_at: Some(modified_at),
            remote_id: Some(id.clone()),
            folder_ids: store.folder_ids_above(path),
            left_its_name: false,
        };
        store.objects.insert(
            path.as_str().to_string(),
            IdObject {
                id,
                file: Some(IdFile {
                    content,
                    op_id: self.request.op_id.clone(),
                    modified_at,
                }),
            },
        );
        self.finished = true;
        Ok(outcome)
    }
}

impl TransferSession for IdUploadSession {
    fn remaining_bytes(&self) -> Option<u64> {
        Some((self.content.len() as u64).saturating_sub(self.sent).max(1))
    }

    /// Moves `max_bytes` at most, and the step that finds the end
    /// writes the object, as the step of the filesystem provider does.
    fn step(&mut self, max_bytes: u64) -> Result<TransferStep, ProviderError> {
        assert!(!self.finished, "session stepped past its end");
        let left = self.content.len() as u64 - self.sent;
        if left < max_bytes {
            return self.commit().map(TransferStep::Completed);
        }
        self.sent += max_bytes;
        Ok(TransferStep::Progressed {
            bytes_transferred: max_bytes,
        })
    }

    fn abort(&mut self) {
        self.finished = true;
        self.content.clear();
    }
}

/// What a provider leaves out of sync is never an entry, and never a
/// name that is gone: a listing names it apart, in the same answer.
#[test]
fn contract_a_listing_names_what_it_leaves_out_and_lists_nothing_of_it() {
    for under_test in providers_under_test() {
        let scratch = tempfile::TempDir::new().expect("scratch");
        let provider = under_test.provider.as_ref();
        let name = under_test.name;
        upload(
            provider,
            scratch.path(),
            "docs/listed.txt",
            b"listed",
            RemotePrecondition::None,
        )
        .unwrap_or_else(|error| panic!("{name}: upload failed: {error}"));

        for directory in [RemotePath::root(), RemotePath::new("docs").expect("path")] {
            let (listing, left_out) = provider
                .enumerate_with_left_out(&directory)
                .unwrap_or_else(|error| panic!("{name}: listing failed: {error}"));
            assert_eq!(
                listing,
                provider
                    .enumerate_with_unsyncable(&directory)
                    .unwrap_or_else(|error| panic!("{name}: listing failed: {error}")),
                "{name}: the two listings are one answer"
            );
            assert!(!left_out.directory, "{name}: {directory} is in sync");
            assert!(!listing.entries.is_empty(), "{name}: {directory}");
            for entry in &listing.entries {
                let entry_name = entry.path.file_name().expect("entry name");
                assert!(
                    !left_out.names.iter().any(|left| left == entry_name),
                    "{name}: {entry_name} is an entry and is left out"
                );
                assert!(
                    !provider.leaves_out(&entry.path),
                    "{name}: {} is listed and is left out",
                    entry.path
                );
            }
            assert_eq!(
                provider.leaves_out_under(&directory),
                LeftOutUnder::Nothing,
                "{name}: {directory} holds nothing that is left out"
            );
        }
    }
}

/// The filesystem provider leaves out a folder of the cloud folder
/// that a disk is mounted at, with what the disk holds and hides.
#[test]
fn contract_a_disk_mounted_inside_the_cloud_folder_is_left_out_and_not_gone() {
    let sandbox = tempfile::TempDir::new().expect("sandbox");
    std::fs::create_dir_all(sandbox.path().join("cloud")).expect("cloud root");
    let cloud = vapor_shared::paths::canonicalize(&sandbox.path().join("cloud")).expect("cloud");
    let mounts = Arc::new(vapor_platform::InMemoryMountTable::new([
        std::path::PathBuf::from("/"),
    ]));
    let provider = FilesystemProvider::with_root(&cloud)
        .expect("provider")
        .with_mounts(mounts.clone(), std::time::Duration::ZERO);
    let scratch = tempfile::TempDir::new().expect("scratch");
    for path in ["disk/hidden.txt", "docs/listed.txt"] {
        upload(
            &provider,
            scratch.path(),
            path,
            b"synced before the disk came",
            RemotePrecondition::None,
        )
        .expect("upload");
    }
    let hidden = RemotePath::new("disk/hidden.txt").expect("path");
    let disk = RemotePath::new("disk").expect("path");
    let entry_names = |listing: &RemoteListing| -> Vec<String> {
        listing
            .entries
            .iter()
            .map(|entry| entry.path.as_str().to_string())
            .collect()
    };

    mounts.mount(cloud.join("disk"));

    let (listing, left_out) = provider
        .enumerate_with_left_out(&RemotePath::root())
        .expect("root listing");
    assert_eq!(entry_names(&listing), ["docs"]);
    // How the folder compares two spellings is the volume's own, so
    // the test does not name it.
    assert_eq!(left_out.names, ["disk"]);
    assert!(!left_out.directory);
    assert!(provider.leaves_out(&disk));
    assert!(provider.leaves_out(&hidden));
    assert!(!provider.leaves_out(&RemotePath::new("docs/listed.txt").expect("path")));
    assert_eq!(provider.leaves_out_under(&disk), LeftOutUnder::Something);
    assert_eq!(
        provider.leaves_out_under(&RemotePath::root()),
        LeftOutUnder::Something
    );
    assert_eq!(
        provider.leaves_out_under(&RemotePath::new("docs").expect("path")),
        LeftOutUnder::Nothing
    );

    // The folder itself: an answer that holds nothing and says why.
    let (listing, left_out) = provider
        .enumerate_with_left_out(&disk)
        .expect("disk listing");
    assert_eq!(listing, RemoteListing::default());
    assert!(left_out.directory);

    // No call says "no such object" about what the disk hides, and no
    // call writes onto the disk.
    let stat = provider.stat(&hidden).expect_err("stat is refused");
    assert_eq!(stat.kind, ProviderErrorKind::Transient, "{stat}");
    let delete = provider
        .delete(&hidden, "op-delete", None)
        .expect_err("delete is refused");
    assert_eq!(delete.kind, ProviderErrorKind::Transient, "{delete}");
    let written = upload(
        &provider,
        scratch.path(),
        "disk/new.txt",
        b"from this device",
        RemotePrecondition::None,
    )
    .expect_err("upload is refused");
    assert_eq!(written.kind, ProviderErrorKind::Transient, "{written}");
    assert!(!cloud.join("disk/new.txt").exists());

    // The disk leaves: what it hid is there, as it was.
    mounts.unmount(&cloud.join("disk"));
    let (listing, left_out) = provider
        .enumerate_with_left_out(&RemotePath::root())
        .expect("root listing");
    assert_eq!(entry_names(&listing), ["disk", "docs"]);
    assert_eq!(left_out, LeftOut::default());
    assert!(!provider.leaves_out(&hidden));
    assert_eq!(
        provider.leaves_out_under(&RemotePath::root()),
        LeftOutUnder::Nothing
    );
    let entry = provider
        .stat(&hidden)
        .expect("stat")
        .expect("the hidden file");
    assert_eq!(entry.size_bytes, 27);
}
