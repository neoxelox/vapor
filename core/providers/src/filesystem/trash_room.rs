//! Room for an upload from the trash of the cloud folder.
//!
//! An upload that does not fit on the volume of the cloud folder takes
//! the oldest days of the trash of that folder first: whole days,
//! oldest first, the fewest that make the file fit. A day that holds
//! the file of a deletion whose comparison did not end stays, and
//! counts for nothing. When the other days together do not make the
//! file fit, nothing goes, and the upload is refused before it writes.
//!
//! A deletion holds the read side of a lock from before it opens its
//! record to the end of its comparison, and a take and the purge of
//! each day hold the write side, so a deletion that has not noted where
//! its file went yet never loses the file to a take or to the purge. A
//! take after which the file still does not fit stops the takes for a
//! while: a snapshot of the volume can keep the blocks of what went.
//!
//! The uploads of one moment share the room. Each one holds a claim on
//! the bytes that it still has to write, and a new one fits only beside
//! all of them, so two uploads never count the room of one take. The
//! claims are those of the uploads of this provider: another profile or
//! another program that writes on the volume is not counted.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, RwLock, RwLockReadGuard, RwLockWriteGuard, Weak};
use std::time::{Duration, SystemTime};

use vapor_shared::constants;

use super::cloud_trash::TrashEdge;
use super::{FilesystemProvider, cloud_full, is_a_trash_day};
use crate::{ProviderError, RemotePath, TrashGift};

/// The lock between a take, the purge, and the compared deletions, the
/// room that the uploads hold, and what the trash gave.
#[derive(Default)]
pub(super) struct TrashRoom {
    lock: RwLock<()>,
    /// The bytes that each upload that runs still has to write.
    claims: Mutex<Vec<Weak<AtomicU64>>>,
    gifts: Mutex<Vec<TrashGift>>,
    /// When a take last got back less than half of its room.
    no_room_since: Mutex<Option<SystemTime>>,
}

/// The room that an upload holds on the volume of the cloud folder: the
/// bytes that it still has to write. It holds until it drops.
#[derive(Debug)]
pub(super) struct RoomClaim(Arc<AtomicU64>);

impl RoomClaim {
    /// Says that `bytes` are still to be written.
    pub(super) fn left(&self, bytes: u64) {
        self.0.store(bytes, Ordering::SeqCst);
    }
}

/// The room that an upload did not find: what the volume has free less
/// what the other uploads hold.
struct Short {
    room: u64,
}

impl TrashRoom {
    /// Held by a deletion from before its record opens to the end of
    /// its comparison.
    pub(super) fn deletion_runs(&self) -> RwLockReadGuard<'_, ()> {
        self.lock
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Held by a take, by the purge for each day that it removes, and by
    /// a restore or an empty of the trash: no deletion runs meanwhile.
    pub(super) fn no_deletion_runs(&self) -> RwLockWriteGuard<'_, ()> {
        self.lock
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Claims `size` bytes when they fit in `free` beside the room that
    /// the other uploads hold. A volume whose room cannot be read
    /// (`None`) is not checked, and the claim still counts for the
    /// uploads whose reads work.
    fn claim(&self, free: Option<u64>, size: u64) -> Result<RoomClaim, Short> {
        let mut claims = lock(&self.claims);
        claims.retain(|claim| claim.strong_count() > 0);
        if let Some(free) = free {
            let held = claims
                .iter()
                .filter_map(Weak::upgrade)
                .map(|left| left.load(Ordering::SeqCst))
                .fold(0, u64::saturating_add);
            let room = free.saturating_sub(held);
            if size > room {
                return Err(Short { room });
            }
        }
        let left = Arc::new(AtomicU64::new(size));
        claims.push(Arc::downgrade(&left));
        Ok(RoomClaim(left))
    }

    pub(super) fn take_gifts(&self) -> Vec<TrashGift> {
        std::mem::take(&mut *lock(&self.gifts))
    }

    /// Whether a take got back less than half of its room in the last
    /// `TRASH_ROOM_PAUSE_SECONDS`. A clock that went back ends the
    /// pause.
    fn gave_no_room_lately(&self, now: SystemTime) -> bool {
        let pause = Duration::from_secs(constants::engine::TRASH_ROOM_PAUSE_SECONDS);
        let mut since = lock(&self.no_room_since);
        if since.is_some_and(|at| !now.duration_since(at).is_ok_and(|age| age < pause)) {
            *since = None;
        }
        since.is_some()
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// One UTC day of the trash of the cloud folder.
struct TrashDay {
    folder: PathBuf,
    bytes: u64,
}

impl FilesystemProvider {
    /// Makes room for an upload of `size` bytes to `remote_path` in the
    /// cloud folder `root`, beside the room that the other uploads of
    /// this provider hold, from the trash of that folder when the
    /// volume is short. The claim holds the room until it drops.
    /// `StorageFull` when the file does not fit and the trash cannot
    /// make it fit. `CloudRootUnavailable` when the folder at `root` is
    /// not the root that the provider took: its trash gives nothing. A
    /// volume whose room cannot be read is not checked: a write that
    /// finds no room is the guard. Runs on the worker of the upload.
    pub(super) fn make_room_for(
        &self,
        root: &Path,
        size: u64,
        remote_path: &RemotePath,
    ) -> Result<RoomClaim, ProviderError> {
        let read_free = || {
            self.space
                .reading(root)
                .ok()
                .map(|reading| reading.available_bytes)
        };
        if let Ok(claim) = self.trash_room.claim(read_free(), size) {
            return Ok(claim);
        }
        let _take = self.trash_room.no_deletion_runs();
        // Another take, or the end of another upload, can have made the
        // room since.
        let short = match self.trash_room.claim(read_free(), size) {
            Ok(claim) => return Ok(claim),
            Err(short) => short,
        };
        if !self.holds_the_root_it_took(root) {
            return Err(ProviderError::cloud_root_unavailable(format!(
                "the folder at {} is not the cloud root that the profile took; its trash gives no room for {remote_path}",
                root.display()
            )));
        }
        let need = size - short.room;
        let now = SystemTime::now();
        if self.trash_room.gave_no_room_lately(now) {
            return Err(cloud_full(remote_path));
        }
        let Some(edge) = self.trash_edge(root) else {
            return Err(cloud_full(remote_path));
        };
        let days = trash_days(&edge, &self.trash_days_in_use(root));
        let Some(count) = fewest_oldest_that_give(&days, need) else {
            return Err(cloud_full(remote_path));
        };
        let (gone, bytes) = days[..count]
            .iter()
            .filter(|day| edge.remove_counted_day(&day.folder))
            .fold((0usize, 0u64), |(gone, bytes), day| {
                (gone + 1, bytes.saturating_add(day.bytes))
            });
        let claimed = self.trash_room.claim(read_free(), size);
        // A take whose room came back starts no pause, also when another
        // writer used that room first. A volume that did not get at least
        // half of it back (a snapshot keeps the blocks) does, and so does
        // a take whose every removal failed. The room is compared, not
        // the free bytes: what the other uploads write meanwhile lowers
        // both the free bytes and their claims.
        let room_came = match &claimed {
            Ok(_) => true,
            Err(after) => {
                bytes > 0 && after.room.saturating_sub(short.room) >= (bytes.min(need) / 2).max(1)
            }
        };
        if !room_came {
            *lock(&self.trash_room.no_room_since) = Some(now);
        }
        // Each take is told, also one whose every removal failed: the
        // pause that it starts is news.
        lock(&self.trash_room.gifts).push(TrashGift {
            days: gone,
            bytes,
            room_came,
        });
        claimed.map_err(|_| cloud_full(remote_path))
    }
}

/// The days of the trash that `edge` reads, oldest first, with the
/// bytes that each holds. A day in `in_use` holds the file of a
/// deletion whose comparison did not end, and a day that holds a disk
/// is not Vapor's to give: neither is one of them.
fn trash_days(edge: &TrashEdge, in_use: &std::collections::BTreeSet<String>) -> Vec<TrashDay> {
    let Ok(entries) = fs::read_dir(edge.trash()) else {
        return Vec::new();
    };
    let mut days: Vec<(String, TrashDay)> = entries
        .flatten()
        .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()))
        .filter_map(|entry| {
            let name = entry.file_name().to_str()?.to_string();
            if !is_a_trash_day(&name) || in_use.contains(&name) {
                return None;
            }
            let folder = entry.path();
            let bytes = edge.bytes_of_day(&folder)?;
            Some((name, TrashDay { folder, bytes }))
        })
        .collect();
    days.sort_by(|a, b| a.0.cmp(&b.0));
    days.into_iter().map(|(_, day)| day).collect()
}

/// How many of `days`, from the oldest, together hold `need` bytes:
/// the fewest. `None` when all of them hold less, so that a file that
/// cannot fit takes nothing.
fn fewest_oldest_that_give(days: &[TrashDay], need: u64) -> Option<usize> {
    let mut sum = 0u64;
    for (index, day) in days.iter().enumerate() {
        sum = sum.saturating_add(day.bytes);
        if sum >= need {
            return Some(index + 1);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::time::UNIX_EPOCH;

    use vapor_platform::{InMemoryVolumeSpace, VolumeSpace, VolumeSpaceReading};
    use vapor_shared::ProviderErrorKind;

    use super::*;
    use crate::Provider;
    use crate::filesystem::cloud_trash_root;

    /// A volume of `capacity` bytes whose used room is what the files
    /// under `tree` hold.
    struct TreeVolume {
        tree: PathBuf,
        capacity: u64,
    }

    impl VolumeSpace for TreeVolume {
        fn reading(&self, _path: &Path) -> std::io::Result<VolumeSpaceReading> {
            Ok(VolumeSpaceReading {
                available_bytes: self.capacity.saturating_sub(tree_bytes(&self.tree)),
                capacity_bytes: self.capacity,
            })
        }
    }

    /// The bytes of the files under `folder`. A link is not followed.
    fn tree_bytes(folder: &Path) -> u64 {
        fs::read_dir(folder)
            .into_iter()
            .flatten()
            .flatten()
            .map(|entry| match fs::symlink_metadata(entry.path()) {
                Ok(metadata) if metadata.is_dir() => tree_bytes(&entry.path()),
                Ok(metadata) => metadata.len(),
                Err(_) => 0,
            })
            .fold(0, u64::saturating_add)
    }

    /// A cloud folder whose trash holds 30 000 bytes on each of `days`,
    /// and a provider that took it as an adopted root, on a volume that
    /// holds `capacity` bytes.
    fn cloud_with_trash(
        days: &[&str],
        capacity: u64,
    ) -> (tempfile::TempDir, FilesystemProvider, PathBuf) {
        let dir = tempfile::TempDir::new().expect("temp dir");
        let cloud = dir.path().join("cloud");
        fs::create_dir_all(&cloud).expect("cloud");
        let provider = FilesystemProvider::with_root(&cloud).expect("root");
        let root = provider.canonical_root().expect("canonical root");
        provider
            .take_cloud_root(&root.to_string_lossy(), Some(&adopted(&root)))
            .expect("taken");
        for day in days {
            let folder = cloud_trash_root(&root).join(day).join("docs");
            fs::create_dir_all(&folder).expect("day");
            fs::write(folder.join("f.bin"), vec![1u8; 30_000]).expect("file");
        }
        let provider = provider.with_volume_space(Arc::new(TreeVolume {
            tree: root.clone(),
            capacity,
        }));
        (dir, provider, root)
    }

    /// Writes the marker of an adopted root in `root`, and gives its
    /// identity.
    fn adopted(root: &Path) -> String {
        crate::root_marker::adopt(root, "device-test", SystemTime::now())
            .expect("adopt")
            .root_id
    }

    fn days_left(root: &Path) -> Vec<String> {
        let mut days: Vec<String> = fs::read_dir(cloud_trash_root(root))
            .into_iter()
            .flatten()
            .flatten()
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .collect();
        days.sort();
        days
    }

    /// The text that the engine stores for a deletion whose comparison
    /// did not end, with its file in the trash on `day`.
    fn open_record(root: &Path, day: &str) -> String {
        serde_json::json!({
            "deletionCheck": {
                "root": root.to_string_lossy(),
                "path": "docs/f.bin",
                "place": format!(".vapor/cloud-trash/{day}/docs/f.bin"),
                "size": 30_000,
                "modifiedS": 0,
                "modifiedNs": 0,
                "keep": true,
                "notedAtMs": SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .expect("after the epoch")
                    .as_millis() as u64,
            }
        })
        .to_string()
    }

    fn new_file() -> RemotePath {
        RemotePath::new("docs/new.bin").expect("path")
    }

    #[test]
    fn an_upload_that_does_not_fit_takes_the_fewest_oldest_days_of_the_trash() {
        // 100 000 bytes hold three days of 30 000: about 10 000 are free.
        let (_dir, provider, root) =
            cloud_with_trash(&["2026-01-01", "2026-01-02", "2026-01-03"], 100_000);

        let error = provider
            .make_room_for(&root, 200_000, &new_file())
            .expect_err("all the days do not make it fit");
        assert_eq!(error.kind, ProviderErrorKind::StorageFull);
        assert_eq!(
            days_left(&root).len(),
            3,
            "a file that cannot fit takes nothing"
        );
        assert!(provider.take_trash_gifts().is_empty());

        provider
            .make_room_for(&root, 20_000, &new_file())
            .expect("fits with the oldest day gone");
        assert_eq!(days_left(&root), vec!["2026-01-02", "2026-01-03"]);
        assert_eq!(
            provider.take_trash_gifts(),
            vec![TrashGift {
                days: 1,
                bytes: 30_000,
                room_came: true,
            }]
        );

        provider
            .make_room_for(&root, 20_000, &new_file())
            .expect("fits now");
        assert_eq!(days_left(&root).len(), 2, "a file that fits takes nothing");
        assert!(provider.take_trash_gifts().is_empty());
    }

    #[test]
    fn a_day_that_holds_the_file_of_an_open_record_stays() {
        let (_dir, provider, root) =
            cloud_with_trash(&["2026-01-01", "2026-01-02", "2026-01-03"], 100_000);
        assert!(
            provider
                .resume_follow_ups(vec![open_record(&root, "2026-01-01")])
                .is_empty()
        );

        provider
            .make_room_for(&root, 20_000, &new_file())
            .expect("fits with the oldest day that is not in use gone");
        assert_eq!(days_left(&root), vec!["2026-01-01", "2026-01-03"]);
    }

    /// The provider of `cloud_with_trash` with a disk mounted at `disk`.
    fn with_a_disk_at(provider: FilesystemProvider, disk: &Path) -> FilesystemProvider {
        fs::create_dir_all(disk).expect("the mount point");
        fs::write(disk.join("of-the-disk.bin"), vec![2u8; 30_000]).expect("a file of the disk");
        provider.with_mounts(
            Arc::new(vapor_platform::InMemoryMountTable::new([
                PathBuf::from("/"),
                disk.to_path_buf(),
            ])),
            Duration::ZERO,
        )
    }

    #[test]
    fn a_day_that_holds_a_disk_gives_no_room_and_stays() {
        let (_dir, provider, root) =
            cloud_with_trash(&["2026-01-01", "2026-01-02", "2026-01-03"], 200_000);
        let disk = cloud_trash_root(&root).join("2026-01-01/docs/disk");
        let provider = with_a_disk_at(provider, &disk);

        // About 80 000 bytes are free.
        provider
            .make_room_for(&root, 100_000, &new_file())
            .expect("fits with the oldest day that holds no disk gone");
        assert_eq!(days_left(&root), vec!["2026-01-01", "2026-01-03"]);
        // The day of the disk would make it fit; the other day alone
        // does not, so nothing goes.
        let error = provider
            .make_room_for(&root, 150_000, &new_file())
            .expect_err("the day of the disk gives nothing");
        assert_eq!(error.kind, ProviderErrorKind::StorageFull);
        assert_eq!(days_left(&root), vec!["2026-01-01", "2026-01-03"]);
        assert!(disk.join("of-the-disk.bin").is_file());
    }

    #[test]
    fn the_purge_passes_over_a_day_that_holds_a_disk() {
        let (_dir, provider, root) = cloud_with_trash(&["2026-01-01", "2026-01-02"], 1_000_000);
        let disk = cloud_trash_root(&root).join("2026-01-01/docs/disk");
        let provider = with_a_disk_at(provider, &disk);
        provider.set_deleted_retention(Some(Duration::from_secs(7 * 86_400)));
        let now = UNIX_EPOCH + Duration::from_secs(20_600 * 86_400);

        assert_eq!(provider.purge_trash(now), 1);
        assert_eq!(days_left(&root), vec!["2026-01-01"]);

        // The purge of a profile with no runtime, with the same mounts.
        let day = cloud_trash_root(&root).join("2026-01-03");
        fs::create_dir_all(&day).expect("day");
        fs::write(day.join("f.bin"), b"f").expect("file");
        let edge = crate::filesystem::cloud_trash::TrashEdge::read(
            &root,
            provider.mounts.as_ref(),
            vapor_platform::mounts::NameRule::Exact,
        )
        .expect("the trash");
        assert_eq!(
            crate::filesystem::purge_cloud_trash(
                &root,
                &edge,
                Duration::from_secs(7 * 86_400),
                now,
                &std::collections::BTreeSet::new(),
            ),
            1
        );
        assert_eq!(days_left(&root), vec!["2026-01-01"]);
        assert!(disk.join("of-the-disk.bin").is_file());
        assert!(
            cloud_trash_root(&root)
                .join("2026-01-01/docs/f.bin")
                .is_file()
        );
    }

    #[test]
    fn with_every_day_in_use_nothing_goes() {
        let (_dir, provider, root) = cloud_with_trash(&["2026-01-01", "2026-01-02"], 70_000);
        assert!(
            provider
                .resume_follow_ups(vec![
                    open_record(&root, "2026-01-01"),
                    open_record(&root, "2026-01-02"),
                ])
                .is_empty()
        );

        let error = provider
            .make_room_for(&root, 20_000, &new_file())
            .expect_err("no day can go");
        assert_eq!(error.kind, ProviderErrorKind::StorageFull);
        assert_eq!(days_left(&root).len(), 2);
        assert!(provider.take_trash_gifts().is_empty());
    }

    #[test]
    fn a_take_that_frees_no_room_does_not_repeat() {
        let (_dir, provider, root) =
            cloud_with_trash(&["2026-01-01", "2026-01-02", "2026-01-03"], 100_000);
        // The reading does not change when files go, as under a
        // snapshot.
        let provider =
            provider.with_volume_space(Arc::new(InMemoryVolumeSpace::new(VolumeSpaceReading {
                available_bytes: 10_000,
                capacity_bytes: 100_000,
            })));

        provider
            .make_room_for(&root, 20_000, &new_file())
            .expect_err("the room did not come");
        assert_eq!(days_left(&root), vec!["2026-01-02", "2026-01-03"]);
        assert_eq!(
            provider.take_trash_gifts(),
            vec![TrashGift {
                days: 1,
                bytes: 30_000,
                room_came: false,
            }]
        );

        provider
            .make_room_for(&root, 20_000, &new_file())
            .expect_err("still no room");
        assert_eq!(days_left(&root).len(), 2, "a second take emptied the trash");
        assert!(provider.take_trash_gifts().is_empty());

        // After the pause the trash gives room again.
        if let Some(since) = lock(&provider.trash_room.no_room_since).as_mut() {
            *since -= Duration::from_secs(constants::engine::TRASH_ROOM_PAUSE_SECONDS);
        }
        provider
            .make_room_for(&root, 20_000, &new_file())
            .expect_err("the room still does not come");
        assert_eq!(days_left(&root), vec!["2026-01-03"]);
    }

    /// A volume whose readings give `free` bytes, one after the other;
    /// the last one stays.
    struct ScriptedVolume(Mutex<Vec<u64>>);

    impl VolumeSpace for ScriptedVolume {
        fn reading(&self, _path: &Path) -> std::io::Result<VolumeSpaceReading> {
            let mut readings = lock(&self.0);
            let free = if readings.len() > 1 {
                readings.remove(0)
            } else {
                readings[0]
            };
            Ok(VolumeSpaceReading {
                available_bytes: free,
                capacity_bytes: 1_000_000,
            })
        }
    }

    #[test]
    fn a_take_whose_room_another_writer_used_starts_no_pause() {
        let (_dir, provider, root) =
            cloud_with_trash(&["2026-01-01", "2026-01-02", "2026-01-03"], 100_000);
        // 10 000 bytes are free, and the take gets 6 000 back of the
        // 10 000 that the file needs: another writer used the rest.
        let provider = provider.with_volume_space(Arc::new(ScriptedVolume(Mutex::new(vec![
            10_000, 10_000, 16_000,
        ]))));

        provider
            .make_room_for(&root, 20_000, &new_file())
            .expect_err("the file still does not fit");
        assert_eq!(
            provider.take_trash_gifts(),
            vec![TrashGift {
                days: 1,
                bytes: 30_000,
                room_came: true,
            }]
        );

        provider
            .make_room_for(&root, 20_000, &new_file())
            .expect_err("the file still does not fit");
        assert_eq!(
            days_left(&root),
            vec!["2026-01-03"],
            "the next try takes the next day, with no pause"
        );
    }

    #[test]
    fn a_take_for_one_byte_that_brings_no_room_starts_the_pause() {
        let (_dir, provider, root) = cloud_with_trash(&["2026-01-01", "2026-01-02"], 100_000);
        let provider =
            provider.with_volume_space(Arc::new(InMemoryVolumeSpace::new(VolumeSpaceReading {
                available_bytes: 10_000,
                capacity_bytes: 100_000,
            })));

        provider
            .make_room_for(&root, 10_001, &new_file())
            .expect_err("the room did not come");
        assert_eq!(
            provider.take_trash_gifts(),
            vec![TrashGift {
                days: 1,
                bytes: 30_000,
                room_came: false,
            }]
        );
        provider
            .make_room_for(&root, 10_001, &new_file())
            .expect_err("still no room");
        assert_eq!(days_left(&root), vec!["2026-01-02"], "the pause holds");
    }

    #[test]
    fn a_take_waits_for_a_deletion_that_runs() {
        let (_dir, provider, root) = cloud_with_trash(&["2026-01-01"], 50_000);
        // A deletion runs: its file is in the day, and its record does
        // not have the place yet.
        let deletion = provider.trash_room.deletion_runs();
        let taken = cloud_trash_root(&root).join("2026-01-01/docs/taken.bin");
        fs::write(&taken, b"the version that may go back").expect("taken out");

        std::thread::scope(|scope| {
            let (ended, take_ended) = std::sync::mpsc::channel();
            let (provider, root) = (&provider, &root);
            let take = scope.spawn(move || {
                let outcome = provider.make_room_for(root, 40_000, &new_file());
                let _ = ended.send(());
                outcome
            });
            // With the deletion running the take cannot end, however long
            // it is given: this wait does not decide the result.
            assert!(
                take_ended.recv_timeout(Duration::from_millis(200)).is_err(),
                "a take ran while a deletion ran"
            );
            // The deletion notes where its file is, and ends.
            assert!(
                provider
                    .resume_follow_ups(vec![open_record(root, "2026-01-01")])
                    .is_empty()
            );
            drop(deletion);
            let error = take
                .join()
                .expect("the take")
                .expect_err("the day is in use");
            assert_eq!(error.kind, ProviderErrorKind::StorageFull);
        });
        assert!(taken.is_file(), "the take removed the file of a deletion");
    }

    #[test]
    fn a_deletion_waits_for_a_take_that_runs() {
        let (_dir, provider, root) = cloud_with_trash(&[], 1_000_000);
        provider.set_deleted_retention(Some(Duration::from_secs(7 * 86_400)));
        fs::create_dir_all(root.join("docs")).expect("folder");
        fs::write(root.join("docs/a.txt"), b"a").expect("file");
        let take = provider
            .trash_room
            .lock
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());

        std::thread::scope(|scope| {
            let (ended, deletion_ended) = std::sync::mpsc::channel();
            let provider = &provider;
            let deletion = scope.spawn(move || {
                let outcome =
                    provider.delete(&RemotePath::new("docs/a.txt").expect("path"), "op-1", None);
                let _ = ended.send(());
                outcome
            });
            // With the take running the deletion cannot end, however long
            // it is given: this wait does not decide the result.
            assert!(
                deletion_ended
                    .recv_timeout(Duration::from_millis(200))
                    .is_err(),
                "a deletion ran while a take ran"
            );
            drop(take);
            deletion.join().expect("the deletion").expect("removed");
        });
        assert!(!root.join("docs/a.txt").exists());
    }

    #[test]
    fn an_upload_that_cannot_fit_is_refused_before_it_writes() {
        let (dir, provider, root) = cloud_with_trash(&[], 30_000);
        let source = dir.path().join("big.bin");
        fs::write(&source, vec![2u8; 40_000]).expect("source");
        let error = match provider.begin_upload(crate::UploadRequest {
            planned_hash: crate::PlannedHash::new(super::super::hash_hex_of_bytes(
                &fs::read(&source).expect("read"),
            ))
            .expect("a hash"),
            local_source: source,
            remote_path: new_file(),
            op_id: "op-1".to_string(),
            precondition: crate::RemotePrecondition::Absent,
        }) {
            Err(error) => error,
            Ok(_) => panic!("the upload began with no room for it"),
        };
        assert_eq!(error.kind, ProviderErrorKind::StorageFull);
        assert!(
            !root.join("docs").exists(),
            "the upload wrote before the check"
        );
    }

    #[test]
    fn the_purge_of_a_profile_with_no_runtime_keeps_the_days_of_its_stored_records() {
        let (_dir, _provider, root) =
            cloud_with_trash(&["2026-01-01", "2026-01-02", "2026-01-03"], 1_000_000);
        let identity = adopted(&root);
        let now = UNIX_EPOCH + Duration::from_secs(20_600 * 86_400);
        let stored = vec![
            open_record(&root, "2026-01-02"),
            // A record of another provider names no day.
            r#"{"driveVersionCheck":{"fileId":"x"}}"#.to_string(),
        ];
        let purged = crate::filesystem::purge_trash_of_stored(
            &root,
            &identity,
            Duration::from_secs(7 * 86_400),
            now,
            &stored,
        );
        assert_eq!(purged, 2);
        assert_eq!(days_left(&root), vec!["2026-01-02"]);
    }

    #[test]
    fn the_purge_of_a_profile_with_no_runtime_acts_only_in_the_folder_that_it_adopted() {
        let (_dir, _provider, root) = cloud_with_trash(&["2026-01-01", "2026-01-02"], 1_000_000);
        let now = UNIX_EPOCH + Duration::from_secs(20_600 * 86_400);
        let purge = |adopted_identity: &str| {
            crate::filesystem::purge_trash_of_stored(
                &root,
                adopted_identity,
                Duration::from_secs(7 * 86_400),
                now,
                &[],
            )
        };

        // A folder with no marker at the path of a profile that adopted
        // a folder with one.
        assert_eq!(purge("the-adopted-folder"), 0);
        // A folder whose marker holds another identity.
        let identity = adopted(&root);
        assert_eq!(purge("the-adopted-folder"), 0);
        // A root that the profile adopted with no identity: nothing
        // tells that the folder at the path is that root.
        assert_eq!(purge(""), 0);
        assert_eq!(days_left(&root), vec!["2026-01-01", "2026-01-02"]);

        assert_eq!(purge(&identity), 2);
        assert!(days_left(&root).is_empty());
    }

    #[test]
    fn the_purge_of_stored_records_knows_the_cloud_folder_under_another_spelling() {
        let (_dir, _provider, root) =
            cloud_with_trash(&["2026-01-01", "2026-01-02", "2026-01-03"], 1_000_000);
        let identity = adopted(&root);
        // Records made when the name of the cloud folder had other
        // capitals.
        let respelled = |day: &str, root_id: &str| {
            let mut json: serde_json::Value =
                serde_json::from_str(&open_record(&root, day)).expect("a record");
            json["deletionCheck"]["root"] = root.with_file_name("CLOUD").to_string_lossy().into();
            json["deletionCheck"]["rootId"] = root_id.into();
            json.to_string()
        };
        let now = UNIX_EPOCH + Duration::from_secs(20_600 * 86_400);
        let purged = crate::filesystem::purge_trash_of_stored(
            &root,
            &identity,
            Duration::from_secs(7 * 86_400),
            now,
            &[
                respelled("2026-01-01", &identity),
                respelled("2026-01-02", "another-identity"),
            ],
        );
        assert_eq!(purged, 2);
        assert_eq!(days_left(&root), vec!["2026-01-01"]);
    }

    #[test]
    fn the_purge_of_the_provider_keeps_the_days_of_its_open_records() {
        let (_dir, provider, root) =
            cloud_with_trash(&["2026-01-01", "2026-01-02", "2026-01-03"], 1_000_000);
        let now = UNIX_EPOCH + Duration::from_secs(20_600 * 86_400);
        assert_eq!(
            provider.purge_trash(now),
            0,
            "a trash that is off purges nothing"
        );
        provider.set_deleted_retention(Some(Duration::from_secs(7 * 86_400)));
        assert!(
            provider
                .resume_follow_ups(vec![open_record(&root, "2026-01-03")])
                .is_empty()
        );
        assert_eq!(provider.purge_trash(now), 2);
        assert_eq!(days_left(&root), vec!["2026-01-03"]);
    }

    /// An upload of the file at `source` to `docs/new.bin`.
    fn upload_of(source: &Path, precondition: crate::RemotePrecondition) -> crate::UploadRequest {
        crate::UploadRequest {
            planned_hash: crate::PlannedHash::new(super::super::hash_hex_of_bytes(
                &fs::read(source).expect("read"),
            ))
            .expect("a hash"),
            local_source: source.to_path_buf(),
            remote_path: new_file(),
            op_id: "op-1".to_string(),
            precondition,
        }
    }

    #[test]
    fn an_upload_finds_room_only_beside_the_room_that_another_upload_holds() {
        // 100 000 bytes hold three days of 30 000: about 10 000 are free.
        let (dir, provider, root) =
            cloud_with_trash(&["2026-01-01", "2026-01-02", "2026-01-03"], 100_000);
        let source = dir.path().join("first.bin");
        fs::write(&source, vec![2u8; 25_000]).expect("source");

        let mut first = provider
            .begin_upload(upload_of(&source, crate::RemotePrecondition::Absent))
            .expect("fits with the oldest day gone");
        assert_eq!(days_left(&root), vec!["2026-01-02", "2026-01-03"]);
        // The first upload wrote nothing yet: the room that its take
        // made is its own.
        let second = provider
            .make_room_for(&root, 25_000, &new_file())
            .expect("fits with the next day gone");
        assert_eq!(days_left(&root), vec!["2026-01-03"]);
        drop(second);

        // What the first upload wrote is on the volume, and no longer in
        // its claim: the room beside it is free.
        while !matches!(
            first.step(u64::MAX).expect("a step"),
            crate::TransferStep::Completed(_)
        ) {}
        provider
            .make_room_for(&root, 25_000, &new_file())
            .expect("fits beside what is there");
        assert_eq!(days_left(&root), vec!["2026-01-03"], "no take");
        drop(first);
    }

    #[test]
    fn an_upload_whose_precondition_fails_takes_no_day() {
        // About 20 000 bytes are free, and the day of the trash holds
        // 30 000.
        let (dir, provider, root) = cloud_with_trash(&["2026-01-01"], 50_000);
        fs::create_dir_all(root.join("docs")).expect("folder");
        fs::write(root.join("docs/new.bin"), b"there").expect("a file at the path");
        let source = dir.path().join("big.bin");
        fs::write(&source, vec![2u8; 40_000]).expect("source");

        let error =
            match provider.begin_upload(upload_of(&source, crate::RemotePrecondition::Absent)) {
                Err(error) => error,
                Ok(_) => panic!("the upload began over a file that is there"),
            };
        assert_eq!(error.kind, ProviderErrorKind::PreconditionFailed);
        assert_eq!(days_left(&root), vec!["2026-01-01"]);
        assert!(provider.take_trash_gifts().is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn a_take_whose_every_removal_fails_is_told() {
        use std::os::unix::fs::PermissionsExt;
        // About 20 000 bytes are free, and the day of the trash holds
        // 30 000.
        let (_dir, provider, root) = cloud_with_trash(&["2026-01-01"], 50_000);
        let docs = cloud_trash_root(&root).join("2026-01-01/docs");
        let writable = fs::metadata(&docs).expect("stat").permissions();
        fs::set_permissions(&docs, fs::Permissions::from_mode(0o555)).expect("lock the folder");
        // Root removes from a folder whatever its mode says: then
        // nothing fails, and there is nothing to see.
        let probe = docs.join("probe");
        let writable_anyway = fs::write(&probe, b"").is_ok();
        let _ = fs::remove_file(&probe);
        if writable_anyway {
            fs::set_permissions(&docs, writable).expect("unlock");
            return;
        }

        let outcome = provider.make_room_for(&root, 40_000, &new_file());
        fs::set_permissions(&docs, writable).expect("unlock");

        let error = outcome.expect_err("nothing went");
        assert_eq!(error.kind, ProviderErrorKind::StorageFull);
        assert_eq!(
            provider.take_trash_gifts(),
            vec![TrashGift {
                days: 0,
                bytes: 0,
                room_came: false,
            }]
        );
    }

    #[test]
    fn a_take_keeps_the_trash_of_a_folder_that_took_the_place_of_the_root() {
        for stranger_has_a_marker in [false, true] {
            // About 20 000 bytes are free.
            let (dir, provider, root) = cloud_with_trash(&[], 50_000);
            // Another folder, with an old day of its own, takes the path
            // of the root between two checks of the root.
            fs::rename(&root, dir.path().join("away")).expect("the root went away");
            let stranger_day = cloud_trash_root(&root).join("2026-01-01");
            fs::create_dir_all(&stranger_day).expect("day");
            fs::write(stranger_day.join("f.bin"), vec![1u8; 30_000]).expect("file");
            if stranger_has_a_marker {
                adopted(&root);
            }

            let error = provider
                .make_room_for(&root, 40_000, &new_file())
                .expect_err("the trash of that folder gives nothing");
            assert_eq!(error.kind, ProviderErrorKind::CloudRootUnavailable);
            assert!(
                stranger_day.join("f.bin").is_file(),
                "{stranger_has_a_marker}"
            );
            assert!(provider.take_trash_gifts().is_empty());
            assert!(
                !provider.trash_room.gave_no_room_lately(SystemTime::now()),
                "no pause"
            );
        }
    }

    #[test]
    fn a_root_taken_with_no_identity_gives_nothing_from_its_trash() {
        let dir = tempfile::TempDir::new().expect("temp dir");
        let cloud = dir.path().join("cloud");
        let day = cloud_trash_root(&cloud).join("2026-01-01");
        fs::create_dir_all(&day).expect("day");
        fs::write(day.join("f.bin"), vec![1u8; 30_000]).expect("file");
        // No marker: the provider holds the root with no identity.
        let provider = FilesystemProvider::with_root(&cloud).expect("root");
        let root = provider.canonical_root().expect("canonical root");
        let provider = provider.with_volume_space(Arc::new(TreeVolume {
            tree: root.clone(),
            capacity: 50_000,
        }));
        provider.set_deleted_retention(Some(Duration::from_secs(7 * 86_400)));
        let now = UNIX_EPOCH + Duration::from_secs(20_600 * 86_400);

        assert_eq!(provider.purge_trash(now), 0);
        let error = provider
            .make_room_for(&root, 40_000, &new_file())
            .expect_err("the trash gives nothing");
        assert_eq!(error.kind, ProviderErrorKind::CloudRootUnavailable);
        assert_eq!(days_left(&root), vec!["2026-01-01"]);
    }

    /// A volume whose readings give `free` bytes, one after the other,
    /// where a running upload writes into its claim right before the
    /// last reading: its claim then holds `left` bytes.
    struct VolumeWithAWriter {
        readings: ScriptedVolume,
        writer: Mutex<Option<Arc<std::sync::atomic::AtomicU64>>>,
        left: u64,
    }

    impl VolumeSpace for VolumeWithAWriter {
        fn reading(&self, path: &Path) -> std::io::Result<VolumeSpaceReading> {
            if lock(&self.readings.0).len() == 1
                && let Some(claim) = lock(&self.writer).take()
            {
                claim.store(self.left, std::sync::atomic::Ordering::SeqCst);
            }
            self.readings.reading(path)
        }
    }

    #[test]
    fn a_take_while_another_upload_writes_starts_no_pause() {
        let (_dir, provider, root) = cloud_with_trash(&["2026-01-01", "2026-01-02"], 1_000_000);
        // 50 000 bytes are free, and a first upload claims them all. A
        // second one of 30 000 takes the oldest day. Meanwhile the first
        // one writes 20 000, and another program 1 000: the free bytes
        // grow by 9 000 only, and the room by 29 000.
        let volume = Arc::new(VolumeWithAWriter {
            readings: ScriptedVolume(Mutex::new(vec![50_000, 50_000, 50_000, 59_000])),
            writer: Mutex::new(None),
            left: 30_000,
        });
        let provider = provider.with_volume_space(volume.clone());
        let first = provider
            .make_room_for(&root, 50_000, &new_file())
            .expect("the first upload fits");
        *lock(&volume.writer) = Some(Arc::clone(&first.0));

        provider
            .make_room_for(&root, 30_000, &new_file())
            .expect_err("the file is 1 000 short");
        assert_eq!(
            provider.take_trash_gifts(),
            vec![TrashGift {
                days: 1,
                bytes: 30_000,
                room_came: true,
            }]
        );
        assert!(
            !provider.trash_room.gave_no_room_lately(SystemTime::now()),
            "the room came: no pause"
        );
        drop(first);
    }

    #[test]
    fn an_aborted_upload_holds_no_room() {
        // About 20 000 bytes are free, and the day of the trash holds
        // 30 000.
        let (dir, provider, root) = cloud_with_trash(&["2026-01-01"], 50_000);
        let source = dir.path().join("first.bin");
        fs::write(&source, vec![2u8; 15_000]).expect("source");
        let mut first = provider
            .begin_upload(upload_of(&source, crate::RemotePrecondition::Absent))
            .expect("fits");

        first.abort();
        provider
            .make_room_for(&root, 15_000, &new_file())
            .expect("fits beside the aborted upload");
        assert_eq!(days_left(&root), vec!["2026-01-01"], "no take");
        drop(first);
    }

    #[cfg(unix)]
    #[test]
    fn neither_the_purge_nor_a_take_leaves_the_cloud_folder_through_a_link() {
        let now = UNIX_EPOCH + Duration::from_secs(20_600 * 86_400);
        for link_at in [".vapor", ".vapor/cloud-trash"] {
            let (dir, provider, root) = cloud_with_trash(&[], 50_000);
            provider.set_deleted_retention(Some(Duration::from_secs(7 * 86_400)));
            // Outside the cloud folder, a folder with the form of the
            // trash, and an old day in it.
            let outside = dir.path().join("outside");
            let outside_day = if link_at == ".vapor" {
                outside.join("cloud-trash/2026-01-01")
            } else {
                outside.join("2026-01-01")
            };
            fs::create_dir_all(&outside_day).expect("day");
            fs::write(outside_day.join("f.bin"), vec![1u8; 30_000]).expect("file");
            let link = root.join(link_at);
            fs::create_dir_all(link.parent().expect("a folder")).expect("folder");
            std::os::unix::fs::symlink(&outside, &link).expect("link");

            assert_eq!(provider.purge_trash(now), 0, "{link_at}");
            let error = provider
                .make_room_for(&root, 60_000, &new_file())
                .expect_err("the trash in the cloud folder holds nothing");
            assert_eq!(error.kind, ProviderErrorKind::StorageFull);
            assert!(outside_day.join("f.bin").is_file(), "{link_at}");
        }
    }

    /// A root that the engine took with no identity holds the marker
    /// that the folder at its path has, which can be the marker of
    /// another profile or device. Nothing in its trash goes until the
    /// engine takes the root with the identity that it adopted.
    #[test]
    fn a_root_taken_with_no_identity_gives_its_trash_to_nothing() {
        let (_dir, provider, root) = cloud_with_trash(&["2026-01-01", "2026-01-02"], 100_000);
        let identity = crate::filesystem::marker_identity(&root)
            .expect("marker")
            .expect("an identity");
        provider
            .take_cloud_root(&root.to_string_lossy(), None)
            .expect("taken");
        provider.set_deleted_retention(Some(Duration::from_secs(7 * 86_400)));
        let now = UNIX_EPOCH + Duration::from_secs(20_600 * 86_400);

        assert_eq!(provider.purge_trash(now), 0);
        assert_eq!(
            provider
                .make_room_for(&root, 50_000, &new_file())
                .expect_err("no take")
                .kind,
            ProviderErrorKind::CloudRootUnavailable
        );
        assert_eq!(
            provider.empty_trash(&|| true).expect_err("no empty").kind,
            ProviderErrorKind::CloudRootUnavailable
        );
        assert_eq!(
            provider
                .restore_from_trash("2026-01-01/docs/f.bin", &|| true)
                .expect_err("no restore")
                .kind,
            ProviderErrorKind::CloudRootUnavailable
        );
        assert_eq!(days_left(&root).len(), 2);

        provider
            .take_cloud_root(&root.to_string_lossy(), Some(&identity))
            .expect("taken");
        provider
            .make_room_for(&root, 50_000, &new_file())
            .expect("fits with the oldest day gone");
        assert_eq!(days_left(&root), vec!["2026-01-02"]);
        assert_eq!(provider.purge_trash(now), 1);
        assert!(days_left(&root).is_empty());
    }

    #[test]
    fn the_purge_waits_for_a_deletion_that_runs() {
        let (_dir, provider, root) = cloud_with_trash(&["2026-01-01"], 1_000_000);
        provider.set_deleted_retention(Some(Duration::from_secs(7 * 86_400)));
        let now = UNIX_EPOCH + Duration::from_secs(20_600 * 86_400);
        // A deletion runs: its file is in a day past the retention, and
        // its record does not have the place yet.
        let deletion = provider.trash_room.deletion_runs();
        let taken = cloud_trash_root(&root).join("2026-01-01/docs/taken.bin");
        fs::write(&taken, b"the version that may go back").expect("taken out");

        std::thread::scope(|scope| {
            let (ended, purge_ended) = std::sync::mpsc::channel();
            let (provider, root) = (&provider, &root);
            let purge = scope.spawn(move || {
                let purged = provider.purge_trash(now);
                let _ = ended.send(());
                purged
            });
            // With the deletion running the purge cannot end, however
            // long it is given: this wait does not decide the result.
            assert!(
                purge_ended
                    .recv_timeout(Duration::from_millis(200))
                    .is_err(),
                "the purge ran while a deletion ran"
            );
            // The deletion notes where its file is, and ends.
            assert!(
                provider
                    .resume_follow_ups(vec![open_record(root, "2026-01-01")])
                    .is_empty()
            );
            drop(deletion);
            assert_eq!(purge.join().expect("the purge"), 0, "the day is in use");
        });
        assert!(taken.is_file(), "the purge removed the file of a deletion");
    }

    #[test]
    fn the_purge_of_the_provider_keeps_the_trash_of_a_folder_that_took_the_place_of_the_root() {
        let (dir, provider, root) = cloud_with_trash(&["2026-01-01"], 1_000_000);
        let identity = adopted(&root);
        provider
            .take_cloud_root(&root.to_string_lossy(), Some(&identity))
            .expect("taken");
        provider.set_deleted_retention(Some(Duration::from_secs(7 * 86_400)));
        let now = UNIX_EPOCH + Duration::from_secs(20_600 * 86_400);

        // Another folder, with another identity and an old day of its
        // own, takes the path of the root.
        fs::rename(&root, dir.path().join("away")).expect("the root went away");
        let stranger_day = cloud_trash_root(&root).join("2026-01-01");
        fs::create_dir_all(&stranger_day).expect("day");
        fs::write(stranger_day.join("f.bin"), b"f").expect("file");
        adopted(&root);
        assert_eq!(provider.purge_trash(now), 0);
        assert!(stranger_day.join("f.bin").is_file());

        // The root comes back.
        fs::rename(&root, dir.path().join("stranger")).expect("the stranger went");
        fs::rename(dir.path().join("away"), &root).expect("the root is back");
        assert_eq!(provider.purge_trash(now), 1);
        assert!(days_left(&root).is_empty());
    }
}
