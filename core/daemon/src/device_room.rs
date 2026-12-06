//! Room on this device for what comes down.
//!
//! A download writes its payload in the folder of its file, next to the
//! file that it replaces, so it needs room on the volume of that folder.
//! It needs the whole size of the payload: the replaced file gives its
//! room back only when the payload lands over it. The volume also keeps
//! a reserve ([`reserve_for`]), because the OS and the other programs
//! write there too.
//!
//! The downloads of one moment share the room. Each one holds a claim
//! on the bytes that it still has to write, and a new one fits only
//! beside all of them. One `DeviceRoom` serves every profile of the
//! daemon, so two profiles on one volume never take the reserve
//! together, and a claim counts only on its own volume. The room is
//! read with no lock held: a volume whose server is away makes one
//! download wait, not every download of the daemon. So the bytes that
//! the other downloads write during that one read are the most that a
//! check can miss.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

use vapor_platform::fs_ops::{self, VolumeId};
use vapor_platform::{VolumeSpace, VolumeSpaceReading};
use vapor_providers::{ProviderError, TransferSession, TransferStep};
use vapor_shared::constants;

/// The room that a download leaves free on a volume of `capacity`
/// bytes: `DEVICE_ROOM_RESERVE_BYTES`, or a share of a small volume.
pub fn reserve_for(capacity: u64) -> u64 {
    constants::engine::DEVICE_ROOM_RESERVE_BYTES
        .min(capacity / 100 * constants::engine::DEVICE_ROOM_RESERVE_PERCENT)
}

pub struct DeviceRoom {
    space: Arc<dyn VolumeSpace>,
    claims: Mutex<Claims>,
}

impl std::fmt::Debug for DeviceRoom {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.debug_struct("DeviceRoom").finish_non_exhaustive()
    }
}

#[derive(Default)]
struct Claims {
    next_id: u64,
    live: Vec<LiveClaim>,
}

struct LiveClaim {
    id: u64,
    volume: VolumeId,
    left: Arc<AtomicU64>,
}

impl Claims {
    /// The bytes that the downloads on `volume` still have to write.
    fn held_on(&self, volume: &VolumeId) -> u64 {
        self.live
            .iter()
            .filter(|claim| claim.volume == *volume)
            .map(|claim| claim.left.load(Ordering::SeqCst))
            .fold(0, u64::saturating_add)
    }
}

/// The room that a download did not find.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct NoRoom {
    /// The size of the payload; `None` when the download does not know
    /// it, and then it waits only for the reserve.
    pub size: Option<u64>,
    /// The room of the volume, less what the other downloads on it still
    /// have to write.
    pub free: u64,
    pub reserve: u64,
}

impl NoRoom {
    /// What the status says of the download of `path`.
    pub fn describe(&self, path: &str) -> String {
        let room = format!(
            "{} is free, and {} stays free",
            vapor_shared::size_text(self.free),
            vapor_shared::size_text(self.reserve)
        );
        match self.size {
            Some(size) => format!(
                "{path} needs {} on this device; {room}",
                vapor_shared::size_text(size)
            ),
            None => format!("{path} has no room on this device; {room}"),
        }
    }
}

impl DeviceRoom {
    pub fn new(space: Arc<dyn VolumeSpace>) -> Arc<Self> {
        Arc::new(Self {
            space,
            claims: Mutex::new(Claims::default()),
        })
    }

    /// Room for a payload of `size` bytes at `payload`, beside the
    /// downloads that run. The claim holds that room until it drops.
    /// `Ok(None)` when the volume of the path cannot be told: nothing
    /// is checked, and a write that finds no room is the guard. When
    /// the room cannot be read, the claim is taken with no check, so
    /// the downloads whose reads work still count it.
    pub fn claim(
        self: &Arc<Self>,
        payload: &Path,
        size: Option<u64>,
    ) -> Result<Option<RoomClaim>, NoRoom> {
        let Some((folder, volume)) = folder_and_volume(payload) else {
            return Ok(None);
        };
        let reading = self.space.reading(&folder);
        let mut claims = self.lock();
        if let Ok(reading) = reading {
            let short = shortfall(reading, claims.held_on(&volume), size.unwrap_or(0));
            if let Some((free, reserve)) = short {
                return Err(NoRoom {
                    size,
                    free,
                    reserve,
                });
            }
        }
        let id = claims.next_id;
        claims.next_id += 1;
        let left = Arc::new(AtomicU64::new(size.unwrap_or(0)));
        claims.live.push(LiveClaim {
            id,
            volume,
            left: Arc::clone(&left),
        });
        Ok(Some(RoomClaim {
            room: Arc::clone(self),
            id,
            left,
        }))
    }

    /// Whether the volume of `folder` holds a payload of `size` bytes
    /// beside the downloads that run, now. Blocks on the read of the
    /// room, so it runs on a worker. `folder` is the local root, and a
    /// root that is gone reads no room: the volume of a folder above it
    /// is another disk, or the one that a gone disk was mounted on.
    pub fn holds(&self, folder: &Path, size: u64) -> std::io::Result<bool> {
        if !std::fs::metadata(folder)?.is_dir() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::NotADirectory,
                "the local folder is not a folder",
            ));
        }
        let volume = fs_ops::volume_of(folder)?;
        let reading = self.space.reading(folder)?;
        Ok(shortfall(reading, self.lock().held_on(&volume), size).is_none())
    }

    fn lock(&self) -> MutexGuard<'_, Claims> {
        self.claims
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn release(&self, id: u64) {
        self.lock().live.retain(|claim| claim.id != id);
    }
}

/// The free room and the reserve, when `size` bytes do not fit beside
/// `held` bytes of other downloads.
fn shortfall(reading: VolumeSpaceReading, held: u64, size: u64) -> Option<(u64, u64)> {
    let free = reading.available_bytes.saturating_sub(held);
    let reserve = reserve_for(reading.capacity_bytes);
    (free < size.saturating_add(reserve)).then_some((free, reserve))
}

/// The nearest folder of `path` that exists, and its volume. A download
/// makes the folders of its file that the cloud has and this device
/// does not; they are on the volume of the one that exists.
fn folder_and_volume(path: &Path) -> Option<(PathBuf, VolumeId)> {
    let folder = path
        .ancestors()
        .find(|ancestor| std::fs::symlink_metadata(ancestor).is_ok_and(|meta| meta.is_dir()))?
        .to_path_buf();
    let volume = fs_ops::volume_of(&folder).ok()?;
    Some((folder, volume))
}

/// The room that one download holds while it writes.
pub struct RoomClaim {
    room: Arc<DeviceRoom>,
    id: u64,
    left: Arc<AtomicU64>,
}

impl RoomClaim {
    fn wrote(&self, bytes: u64) {
        let _ = self
            .left
            .try_update(Ordering::SeqCst, Ordering::SeqCst, |left| {
                Some(left.saturating_sub(bytes))
            });
    }

    fn finished(&self) {
        self.left.store(0, Ordering::SeqCst);
    }
}

impl std::fmt::Debug for RoomClaim {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("RoomClaim")
            .field("left", &self.left.load(Ordering::SeqCst))
            .finish_non_exhaustive()
    }
}

impl Drop for RoomClaim {
    fn drop(&mut self) {
        self.room.release(self.id);
    }
}

/// A download session with the room that it claimed: the claim counts
/// down with each step, and ends with the session, wherever the session
/// ends (it lands, it fails, it is held and then given up).
pub struct ClaimedSession {
    inner: Box<dyn TransferSession>,
    claim: RoomClaim,
}

impl ClaimedSession {
    pub fn new(inner: Box<dyn TransferSession>, claim: RoomClaim) -> Self {
        Self { inner, claim }
    }
}

impl TransferSession for ClaimedSession {
    fn step(&mut self, max_bytes: u64) -> Result<TransferStep, ProviderError> {
        let step = self.inner.step(max_bytes);
        match &step {
            Ok(TransferStep::Progressed { bytes_transferred }) => {
                self.claim.wrote(*bytes_transferred)
            }
            // The payload is on the volume, and the reading says so.
            Ok(TransferStep::Completed(_)) => self.claim.finished(),
            Err(_) => {}
        }
        step
    }

    fn step_bytes(&self) -> u64 {
        self.inner.step_bytes()
    }

    fn remaining_bytes(&self) -> Option<u64> {
        self.inner.remaining_bytes()
    }

    fn abort(&mut self) {
        self.inner.abort();
        self.claim.finished();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use vapor_platform::InMemoryVolumeSpace;

    const MIB: u64 = 1024 * 1024;

    fn room_of(available: u64, capacity: u64) -> (Arc<DeviceRoom>, Arc<InMemoryVolumeSpace>) {
        let space = Arc::new(InMemoryVolumeSpace::new(VolumeSpaceReading {
            available_bytes: available,
            capacity_bytes: capacity,
        }));
        (DeviceRoom::new(space.clone()), space)
    }

    #[test]
    fn the_reserve_is_a_gigabyte_or_a_twentieth_of_a_small_volume() {
        assert_eq!(reserve_for(500 * 1024 * MIB), 1024 * MIB);
        assert_eq!(reserve_for(64 * MIB), 64 * MIB / 100 * 5);
        assert_eq!(reserve_for(0), 0);
    }

    #[test]
    fn two_downloads_that_fit_alone_and_not_together_take_turns() {
        let folder = tempfile::TempDir::new().expect("temp dir");
        let payload = folder.path().join("docs/.vapor-tmp-dl-a-op1");
        // 64 MiB keep 3.2 MiB; 40 MiB are free.
        let (room, space) = room_of(40 * MIB, 64 * MIB);
        let reserve = reserve_for(64 * MIB);

        let first = room
            .claim(&payload, Some(30 * MIB))
            .expect("the first fits alone")
            .expect("a claim");
        let second = room.claim(&payload, Some(30 * MIB));
        let short = second.expect_err("the second does not fit beside the first");
        assert_eq!(short.free, 10 * MIB, "the first still writes 30 MiB");
        assert_eq!(short.reserve, reserve);

        // The first writes 20 MiB. They leave the room of the disk and
        // the claim alike, so 10 MiB stay free beside it: 6 MiB and the
        // reserve fit, and 30 MiB still do not.
        first.wrote(20 * MIB);
        space.set(VolumeSpaceReading {
            available_bytes: 20 * MIB,
            capacity_bytes: 64 * MIB,
        });
        let short = room
            .claim(&payload, Some(30 * MIB))
            .expect_err("10 MiB are free beside the first");
        assert_eq!(short.free, 10 * MIB);
        let small = room
            .claim(&payload, Some(6 * MIB))
            .expect("6 MiB fit beside what the first has left to write");
        assert!(small.is_some());
        drop(small);

        // The first stops, and its payload goes: its room is free again.
        drop(first);
        space.set(VolumeSpaceReading {
            available_bytes: 40 * MIB,
            capacity_bytes: 64 * MIB,
        });
        let alone = room
            .claim(&payload, Some(30 * MIB))
            .expect("with the first gone, the second fits");
        assert!(alone.is_some());
    }

    #[test]
    fn a_local_folder_that_is_gone_reads_no_room() {
        let parent = tempfile::TempDir::new().expect("temp dir");
        let root = parent.path().join("Sync");
        let (room, _) = room_of(40 * MIB, 64 * MIB);
        assert!(
            room.holds(parent.path(), MIB).expect("the parent reads"),
            "the folder above has room"
        );
        let error = room
            .holds(&root, MIB)
            .expect_err("the volume above a gone root is not the root's");
        assert_eq!(error.kind(), std::io::ErrorKind::NotFound);
        std::fs::write(&root, b"a file").expect("a file in its place");
        assert!(room.holds(&root, MIB).is_err(), "a file is no folder");
        std::fs::remove_file(&root).expect("remove");
        std::fs::create_dir(&root).expect("the root is back");
        assert!(room.holds(&root, MIB).expect("the root reads"));
    }

    #[test]
    fn a_download_of_no_known_size_waits_only_under_the_reserve() {
        let folder = tempfile::TempDir::new().expect("temp dir");
        let payload = folder.path().join(".vapor-tmp-dl-a-op1");
        let reserve = reserve_for(64 * MIB);
        let (room, space) = room_of(reserve, 64 * MIB);
        assert!(
            room.claim(&payload, None)
                .expect("the reserve is free")
                .is_some()
        );

        space.set(VolumeSpaceReading {
            available_bytes: reserve - 1,
            capacity_bytes: 64 * MIB,
        });
        let short = room.claim(&payload, None).expect_err("under the reserve");
        assert_eq!(short.size, None);
        assert_eq!(
            short.describe("docs/unknown.bin"),
            format!(
                "docs/unknown.bin has no room on this device; {} is free, and {} stays free",
                vapor_shared::size_text(reserve - 1),
                vapor_shared::size_text(reserve)
            )
        );
    }

    #[test]
    fn a_room_that_cannot_be_read_checks_nothing_and_still_counts_the_claim() {
        let folder = tempfile::TempDir::new().expect("temp dir");
        let payload = folder.path().join(".vapor-tmp-dl-a-op1");
        let (room, space) = room_of(40 * MIB, 64 * MIB);
        space.set_unreadable();
        let blind = room
            .claim(&payload, Some(100 * MIB))
            .expect("no reading, no check")
            .expect("a claim");

        space.set(VolumeSpaceReading {
            available_bytes: 140 * MIB,
            capacity_bytes: 1024 * MIB,
        });
        assert!(
            room.claim(&payload, Some(40 * MIB)).is_err(),
            "the claim taken blind holds its 100 MiB"
        );
        assert!(!room.holds(folder.path(), 40 * MIB).expect("a reading"));
        drop(blind);
        assert!(room.holds(folder.path(), 40 * MIB).expect("a reading"));
    }

    #[test]
    fn a_session_gives_back_its_room_as_it_writes_and_when_it_ends() {
        struct Steps(u64);
        impl TransferSession for Steps {
            fn step(&mut self, max_bytes: u64) -> Result<TransferStep, ProviderError> {
                if self.0 == 0 {
                    return Ok(TransferStep::Completed(vapor_providers::TransferOutcome {
                        bytes_total: 0,
                        content_hash: String::new(),
                        remote_modified_at: None,
                        remote_id: None,
                    }));
                }
                let moved = max_bytes.min(self.0);
                self.0 -= moved;
                Ok(TransferStep::Progressed {
                    bytes_transferred: moved,
                })
            }
            fn abort(&mut self) {}
        }
        let folder = tempfile::TempDir::new().expect("temp dir");
        let payload = folder.path().join(".vapor-tmp-dl-a-op1");
        let (room, _) = room_of(40 * MIB, 64 * MIB);
        let claim = room
            .claim(&payload, Some(30 * MIB))
            .expect("fits")
            .expect("a claim");
        let mut session = ClaimedSession::new(Box::new(Steps(30 * MIB)), claim);
        let held = || {
            room.lock()
                .held_on(&fs_ops::volume_of(folder.path()).expect("volume"))
        };

        session.step(10 * MIB).expect("a step");
        assert_eq!(held(), 20 * MIB);
        session.step(20 * MIB).expect("a step");
        session.step(MIB).expect("the end");
        assert_eq!(held(), 0);
        drop(session);
        assert!(room.lock().live.is_empty());
    }
}
