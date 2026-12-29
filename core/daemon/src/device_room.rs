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
//! together, and a claim counts only on its own volume. When nobody can
//! say which volume a folder is on, it can be any of them: its claim
//! counts on each one, and each claim counts for it.
//!
//! The room is read with no lock held: a volume whose server is away
//! makes one download wait, not every download of the daemon. A reading
//! can be older than the bytes that the other downloads wrote while it
//! was taken, and those bytes are in no claim any more. So a download
//! fits only when it also fits beside them. When they alone decide, the
//! room is read again, a few times at the most, and then the download
//! waits.
//!
//! A download that does not fit takes room from Vapor's trash on its
//! volume first: the oldest days go, the fewest that make it fit. The
//! trash is the undo of the user, so the reading of the disk alone says
//! how many go. What the other downloads still have to write can only
//! make the download wait, and it never removes a day: days go only when
//! the download then starts at once. When the trash can give the room
//! once the others end, the download waits for them. One download at a
//! time takes from the trash, so two never remove days for one
//! shortfall. A take after which the volume did not get the room back
//! stops the takes on that volume for a while: a local snapshot can keep
//! the blocks of the removed files. A count of the trash on a volume
//! holds for a while too, so the downloads that wait do not read every
//! entry at each look.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant, SystemTime};

use vapor_platform::VolumeSpace;
use vapor_platform::fs_ops::{self, VolumeId};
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
    /// The trash folder of the runtime directory, which holds a trash
    /// for each profile. `None` takes no room from the trash.
    trash: Option<PathBuf>,
    /// The device id of this install: the trash folder of a volume
    /// holds a folder for each install, named after its device id.
    device_id: String,
    giving: Mutex<()>,
    /// What the trash gave, until the runtime of its profile tells it.
    gifts: Mutex<Vec<TrashGift>>,
    /// The volumes whose trash gave days and no room, and when.
    no_room_from_trash: Mutex<Vec<(VolumeId, SystemTime)>>,
    /// The bytes of each day of the trash on each volume, oldest first,
    /// at its last count, and when.
    trash_counts: Mutex<Vec<(VolumeId, Instant, Vec<u64>)>>,
}

/// The room that the trash gave to a download of one profile.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TrashGift {
    pub profile_id: String,
    pub days: usize,
    pub bytes: u64,
    /// Whether the volume got back at least half of the bytes that
    /// went. When it did not, the trash of that volume gives no room
    /// for `TRASH_ROOM_PAUSE_SECONDS`.
    pub room_came: bool,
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
    /// The bytes that the downloads wrote on each volume since the
    /// daemon started. It only grows, so it also has what a claim wrote
    /// that ended.
    written: Vec<(Option<VolumeId>, u64)>,
}

struct LiveClaim {
    id: u64,
    /// `None` when nobody can say which volume it is: it can be any.
    volume: Option<VolumeId>,
    left: Arc<AtomicU64>,
}

/// Whether two folders can be on one volume. An unknown volume can be
/// any volume.
fn can_be_one(a: Option<&VolumeId>, b: Option<&VolumeId>) -> bool {
    match (a, b) {
        (Some(a), Some(b)) => a == b,
        _ => true,
    }
}

impl Claims {
    /// The bytes that the downloads still have to write on `volume`, or
    /// may have to.
    fn held_on(&self, volume: Option<&VolumeId>) -> u64 {
        self.live
            .iter()
            .filter(|claim| can_be_one(claim.volume.as_ref(), volume))
            .map(|claim| claim.left.load(Ordering::SeqCst))
            .fold(0, u64::saturating_add)
    }

    /// The bytes that the downloads wrote on `volume` so far, or may
    /// have.
    fn written_on(&self, volume: Option<&VolumeId>) -> u64 {
        self.written
            .iter()
            .filter(|(on, _)| can_be_one(on.as_ref(), volume))
            .map(|(_, bytes)| *bytes)
            .fold(0, u64::saturating_add)
    }

    /// [`Self::written_on`] with only what is known to be there.
    fn surely_written_on(&self, volume: Option<&VolumeId>) -> u64 {
        self.written
            .iter()
            .find(|(on, _)| on.as_ref() == volume)
            .map_or(0, |(_, bytes)| *bytes)
    }

    /// The download of the claim `id` wrote `bytes` more.
    fn wrote(&mut self, id: u64, bytes: u64) {
        let Some(claim) = self.live.iter().find(|claim| claim.id == id) else {
            return;
        };
        let left = claim.left.load(Ordering::SeqCst);
        claim
            .left
            .store(left.saturating_sub(bytes), Ordering::SeqCst);
        match self.written.iter_mut().find(|(on, _)| *on == claim.volume) {
            Some((_, written)) => *written = written.saturating_add(bytes),
            None => self.written.push((claim.volume.clone(), bytes)),
        }
    }
}

/// What a look at the room says of a payload.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Look {
    /// It fits, or the trash gives the room at once.
    Fits,
    /// The trash gives the room once the other downloads end.
    FitsLater,
    /// The user has to make room.
    NoRoom,
}

/// The room that a download did not find.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct NoRoom {
    /// The size of the payload; `None` when the download does not know
    /// it, and then it waits only for the reserve.
    pub size: Option<u64>,
    /// The free bytes of the volume, as they were read.
    available: u64,
    /// The bytes that the other downloads still have to write there, or
    /// may have to, with those that they wrote while the room was read:
    /// the reading may not count them.
    claimed: u64,
    /// What the downloads surely wrote on the volume since the daemon
    /// started.
    written: u64,
    reserve: u64,
    /// The trash gives the room once the other downloads end.
    trash_gives_later: bool,
}

impl NoRoom {
    /// The bytes that have to be freed for the payload to fit beside
    /// `claimed` bytes of other downloads.
    fn lacks_beside(&self, claimed: u64) -> u64 {
        self.size
            .unwrap_or(0)
            .saturating_add(self.reserve)
            .saturating_add(claimed)
            .saturating_sub(self.available)
    }

    /// The bytes that the disk alone lacks. No claim is in it: a claim can
    /// be larger than what comes, and what is written already counts on
    /// the disk and in the claim until its step ends. A reading that is
    /// old shows more room than there is, so this is never too large.
    fn need(&self) -> u64 {
        self.lacks_beside(0)
    }

    /// The bytes that have to be freed for the payload to fit beside the
    /// other downloads.
    fn need_beside_the_others(&self) -> u64 {
        self.lacks_beside(self.claimed)
    }

    /// What the trash can do. `days` has the bytes of each day, oldest
    /// first. It gives the room at once when the oldest days, the fewest
    /// that cover what the disk alone lacks, also let the download start
    /// beside the others.
    fn with_the_trash(&self, days: &[u64]) -> Look {
        let mut given = 0_u64;
        for bytes in days {
            if given >= self.need() {
                break;
            }
            given = given.saturating_add(*bytes);
        }
        if given >= self.need_beside_the_others() {
            return Look::Fits;
        }
        let all = days.iter().copied().fold(0, u64::saturating_add);
        if all >= self.need_beside_the_others() {
            Look::FitsLater
        } else {
            Look::NoRoom
        }
    }

    /// The bytes that the volume got back since `before`. What the
    /// downloads wrote meanwhile took room that came.
    fn room_since(&self, before: &Self) -> u64 {
        self.available
            .saturating_add(self.written)
            .saturating_sub(before.available.saturating_add(before.written))
    }

    /// What the status says of the download of `path`.
    pub fn describe(&self, path: &str) -> String {
        let needs = match self.size {
            Some(size) => format!(
                "{path} needs {} on this device",
                vapor_shared::size_text(size)
            ),
            None => format!("{path} has no room on this device"),
        };
        // In front, so that no long path cuts it off in the queue.
        if self.trash_gives_later {
            let later = constants::engine::DEVICE_ROOM_FROM_THE_TRASH_LATER;
            return format!("{later}; {needs}");
        }
        format!(
            "{needs}; {} is free, and {} stays free",
            vapor_shared::size_text(self.available.saturating_sub(self.claimed)),
            vapor_shared::size_text(self.reserve)
        )
    }
}

impl DeviceRoom {
    pub fn new(space: Arc<dyn VolumeSpace>) -> Arc<Self> {
        Self::with_trash(space, None, "")
    }

    /// A room whose downloads take room from the trash under `trash`,
    /// the trash folder of the runtime directory, and from the folder
    /// of the install `device_id` in the trash on the volume of their
    /// folder.
    pub fn with_trash(
        space: Arc<dyn VolumeSpace>,
        trash: Option<PathBuf>,
        device_id: &str,
    ) -> Arc<Self> {
        Arc::new(Self {
            space,
            claims: Mutex::new(Claims::default()),
            trash,
            device_id: device_id.to_string(),
            giving: Mutex::new(()),
            gifts: Mutex::new(Vec::new()),
            no_room_from_trash: Mutex::new(Vec::new()),
            trash_counts: Mutex::new(Vec::new()),
        })
    }

    /// [`Self::claim`] for a download of `profile_id`. A payload that
    /// does not fit takes room from the oldest days of Vapor's trash on
    /// its volume, when it can start with them ([`NoRoom::with_the_trash`]).
    /// Removes files, so it runs on a worker.
    pub fn claim_with_the_trash(
        self: &Arc<Self>,
        profile_id: &str,
        payload: &Path,
        size: Option<u64>,
    ) -> Result<RoomClaim, NoRoom> {
        let first = self.claim(payload, size);
        let Some(home) = &self.trash else {
            return first;
        };
        if first.is_ok() {
            return first;
        }
        let _one_at_a_time = self
            .giving
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        // Another download may have taken room from the trash since.
        let mut short = match self.claim(payload, size) {
            Err(short) => short,
            fits => return fits,
        };
        // Nobody can say which trash is on an unknown volume.
        let (folder, Some(volume)) = folder_and_volume(payload) else {
            return Err(short);
        };
        let now = SystemTime::now();
        if self.trash_gave_no_room_on(&volume, now) {
            return Err(short);
        }
        // A count that still holds answers with no walk of the trash.
        if let Some(days) = self.counted_trash_on(&volume) {
            let look = short.with_the_trash(&days);
            if look != Look::Fits {
                short.trash_gives_later = look == Look::FitsLater;
                return Err(short);
            }
        }
        let days = self.count_trash(home, &folder, &volume, now);
        // The walk can take long, and the disk of this moment says how
        // many days go.
        short = match self.claim(payload, size) {
            Err(short) => short,
            fits => return fits,
        };
        let look = short.with_the_trash(&bytes_of_each(&days));
        if look != Look::Fits {
            short.trash_gives_later = look == Look::FitsLater;
            return Err(short);
        }
        let Some(giving) = crate::trash::days_that_give(&days, short.need()) else {
            return Err(short);
        };
        let (gone, bytes) = crate::trash::remove_days(giving);
        let copies = crate::trash_copies::TrashCopies::next_to(home);
        crate::trash::forget_copies(copies.as_ref(), gone, now);
        self.forget_the_count_of(&volume);
        let claimed = self.claim(payload, size);
        // A take that made the download fit needs no pause, also when a
        // sparse file or a clone gave back less than its size. Another
        // download, or another program, can take the room that came
        // before the claim: that is no reason to pause either. A volume
        // that did not get the room back is, and so is a take whose
        // every removal failed. The take was for the room beside the
        // others: against that, the bytes of a step that did not end yet
        // are too few to look like room that came. A volume that cannot
        // be read lets the claim through.
        let room_came = match &claimed {
            Ok(_) => true,
            Err(after) => {
                let expected = bytes.min(short.need_beside_the_others());
                bytes > 0 && after.room_since(&short) >= (expected / 2).max(1)
            }
        };
        if !room_came {
            self.no_room_from_trash
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .push((volume, now));
        }
        self.gifts
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .push(TrashGift {
                profile_id: profile_id.to_string(),
                days: gone,
                bytes,
                room_came,
            });
        claimed
    }

    /// The days of the trash on `volume`, read now, and their count
    /// kept for `TRASH_ROOM_RECOUNT_SECONDS`.
    fn count_trash(
        &self,
        home: &Path,
        folder: &Path,
        volume: &VolumeId,
        now: SystemTime,
    ) -> Vec<crate::trash::TrashDay> {
        let days = crate::trash::days_on_volume(home, folder, volume, &self.device_id, now);
        let mut counts = self.counts();
        counts.retain(|(on, _, _)| on != volume);
        counts.push((volume.clone(), Instant::now(), bytes_of_each(&days)));
        days
    }

    /// The bytes of each day of the trash on `volume` at a count that
    /// still holds.
    fn counted_trash_on(&self, volume: &VolumeId) -> Option<Vec<u64>> {
        let holds = Duration::from_secs(constants::engine::TRASH_ROOM_RECOUNT_SECONDS);
        let mut counts = self.counts();
        counts.retain(|(_, at, _)| at.elapsed() < holds);
        counts
            .iter()
            .find(|(on, _, _)| on == volume)
            .map(|(_, _, days)| days.clone())
    }

    fn forget_the_count_of(&self, volume: &VolumeId) {
        self.counts().retain(|(on, _, _)| on != volume);
    }

    fn counts(&self) -> MutexGuard<'_, Vec<(VolumeId, Instant, Vec<u64>)>> {
        self.trash_counts
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Whether a take from the trash of `volume` freed no room in the
    /// last `TRASH_ROOM_PAUSE_SECONDS`. A clock that went back ends the
    /// pause.
    fn trash_gave_no_room_on(&self, volume: &VolumeId, now: SystemTime) -> bool {
        let pause = Duration::from_secs(constants::engine::TRASH_ROOM_PAUSE_SECONDS);
        let mut held = self
            .no_room_from_trash
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        held.retain(|(_, since)| now.duration_since(*since).is_ok_and(|age| age < pause));
        held.iter().any(|(on, _)| on == volume)
    }

    /// What the trash gave to the downloads of `profile_id` since the
    /// last call.
    pub fn take_gifts_of(&self, profile_id: &str) -> Vec<TrashGift> {
        let mut gifts = self
            .gifts
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let (taken, kept) = std::mem::take(&mut *gifts)
            .into_iter()
            .partition(|gift| gift.profile_id == profile_id);
        *gifts = kept;
        taken
    }

    /// Room for a payload of `size` bytes at `payload`, beside the
    /// downloads that run. The claim holds that room until it drops.
    /// When the room cannot be read, the claim is taken with no check,
    /// so the downloads whose reads work still count it, and a write
    /// that finds no room is the guard.
    pub fn claim(self: &Arc<Self>, payload: &Path, size: Option<u64>) -> Result<RoomClaim, NoRoom> {
        let (folder, volume) = folder_and_volume(payload);
        self.claim_on(&folder, volume, size)
    }

    fn claim_on(
        self: &Arc<Self>,
        folder: &Path,
        volume: Option<VolumeId>,
        size: Option<u64>,
    ) -> Result<RoomClaim, NoRoom> {
        let (mut claims, short) = self.check(folder, volume.as_ref(), size);
        if let Ok(Some(short)) = short {
            return Err(short);
        }
        let id = claims.next_id;
        claims.next_id += 1;
        let left = Arc::new(AtomicU64::new(size.unwrap_or(0)));
        claims.live.push(LiveClaim {
            id,
            volume,
            left: Arc::clone(&left),
        });
        Ok(RoomClaim {
            room: Arc::clone(self),
            id,
            left,
        })
    }

    /// What a payload of `size` bytes lacks on the volume of `folder`
    /// beside the downloads that run, or `None` when it fits. The claims
    /// come back locked, as they were for the answer.
    ///
    /// What the downloads wrote during the read can be missing in the
    /// reading, and it is in no claim any more. The payload has to fit
    /// beside those bytes too. When they alone say that it does not, the
    /// reading may count them already, so the room is read again. After
    /// `DEVICE_ROOM_READS` reads there is no room.
    fn check(
        &self,
        folder: &Path,
        volume: Option<&VolumeId>,
        size: Option<u64>,
    ) -> (MutexGuard<'_, Claims>, std::io::Result<Option<NoRoom>>) {
        let mut reads = 0;
        loop {
            let written_before = self.lock().written_on(volume);
            let reading = self.space.reading(folder);
            reads += 1;
            let claims = self.lock();
            let reading = match reading {
                Ok(reading) => reading,
                Err(error) => return (claims, Err(error)),
            };
            let held = claims.held_on(volume);
            let written = claims.written_on(volume);
            let short = NoRoom {
                size,
                available: reading.available_bytes,
                claimed: held.saturating_add(written.saturating_sub(written_before)),
                written: claims.surely_written_on(volume),
                reserve: reserve_for(reading.capacity_bytes),
                trash_gives_later: false,
            };
            if short.need_beside_the_others() == 0 {
                return (claims, Ok(None));
            }
            if short.lacks_beside(held) > 0 || reads == constants::engine::DEVICE_ROOM_READS {
                return (claims, Ok(Some(short)));
            }
        }
    }

    /// Whether the volume of `folder` holds a payload of `size` bytes
    /// beside the downloads that run, now, with the room that the trash
    /// on it gives. Blocks on the read of the room, so it runs on a
    /// worker. `folder` is the local root, and a root that is gone
    /// reads no room: the volume of a folder above it is another disk,
    /// or the one that a gone disk was mounted on.
    pub fn look(&self, folder: &Path, size: u64) -> std::io::Result<Look> {
        if !std::fs::metadata(folder)?.is_dir() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::NotADirectory,
                "the local folder is not a folder",
            ));
        }
        self.look_on(folder, fs_ops::volume_of(folder).ok(), size)
    }

    fn look_on(&self, folder: &Path, volume: Option<VolumeId>, size: u64) -> std::io::Result<Look> {
        let (claims, short) = self.check(folder, volume.as_ref(), Some(size));
        drop(claims);
        let Some(short) = short? else {
            return Ok(Look::Fits);
        };
        let (Some(home), Some(volume)) = (&self.trash, volume) else {
            return Ok(Look::NoRoom);
        };
        if self.trash_gave_no_room_on(&volume, SystemTime::now()) {
            return Ok(Look::NoRoom);
        }
        let days = match self.counted_trash_on(&volume) {
            Some(days) => days,
            None => bytes_of_each(&self.count_trash(home, folder, &volume, SystemTime::now())),
        };
        Ok(short.with_the_trash(&days))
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

fn bytes_of_each(days: &[crate::trash::TrashDay]) -> Vec<u64> {
    days.iter().map(|day| day.bytes).collect()
}

/// The nearest folder of `path` that exists, and its volume when the
/// system can say it. A download makes the folders of its file that the
/// cloud has and this device does not; they are on the volume of the one
/// that exists. With no such folder it is `path`, which reads no room.
fn folder_and_volume(path: &Path) -> (PathBuf, Option<VolumeId>) {
    let folder = path
        .ancestors()
        .find(|ancestor| std::fs::symlink_metadata(ancestor).is_ok_and(|meta| meta.is_dir()))
        .unwrap_or(path)
        .to_path_buf();
    let volume = fs_ops::volume_of(&folder).ok();
    (folder, volume)
}

/// The room that one download holds while it writes.
pub struct RoomClaim {
    room: Arc<DeviceRoom>,
    id: u64,
    left: Arc<AtomicU64>,
}

impl RoomClaim {
    fn wrote(&self, bytes: u64) {
        self.room.lock().wrote(self.id, bytes);
    }

    fn has_left(&self, bytes: u64) {
        self.left.store(bytes, Ordering::SeqCst);
    }

    /// The download writes nothing more, and its payload is gone.
    fn gave_up(&self) {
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
    /// The bytes that the steps wrote so far.
    written: u64,
}

impl ClaimedSession {
    pub fn new(inner: Box<dyn TransferSession>, claim: RoomClaim) -> Self {
        // The session read the size of the remote file when it began, so
        // it knows better than the claim, which has the size of the probe
        // or none.
        if let Some(left) = inner.remaining_bytes() {
            claim.has_left(left);
        }
        Self {
            inner,
            claim,
            written: 0,
        }
    }
}

impl TransferSession for ClaimedSession {
    fn step(&mut self, max_bytes: u64) -> Result<TransferStep, ProviderError> {
        let step = self.inner.step(max_bytes);
        match &step {
            Ok(TransferStep::Progressed { bytes_transferred }) => {
                self.written = self.written.saturating_add(*bytes_transferred);
                self.claim.wrote(*bytes_transferred);
            }
            // The payload is on the volume. The step that ends it says
            // only the size of the whole.
            Ok(TransferStep::Completed(outcome)) => {
                let left = self.claim.left.load(Ordering::SeqCst);
                let last = outcome.bytes_total.saturating_sub(self.written);
                self.claim.wrote(last.max(left));
            }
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
        self.claim.gave_up();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use vapor_platform::{InMemoryVolumeSpace, VolumeSpaceReading};

    const MIB: u64 = 1024 * 1024;

    impl NoRoom {
        /// The free bytes less what the others still write.
        fn free(&self) -> u64 {
            self.available.saturating_sub(self.claimed)
        }
    }

    impl DeviceRoom {
        fn holds(&self, folder: &Path, size: u64) -> std::io::Result<bool> {
            Ok(self.look(folder, size)? == Look::Fits)
        }
    }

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
            .expect("the first fits alone");
        let second = room.claim(&payload, Some(30 * MIB));
        let short = second.expect_err("the second does not fit beside the first");
        assert_eq!(short.free(), 10 * MIB, "the first still writes 30 MiB");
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
        assert_eq!(short.free(), 10 * MIB);
        let small = room
            .claim(&payload, Some(6 * MIB))
            .expect("6 MiB fit beside what the first has left to write");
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
        drop(alone);
    }

    /// A volume where another download writes `step` bytes during each
    /// reading, until it wrote its whole payload: after the free bytes
    /// were read, or before that with `seen`.
    struct BusyVolume {
        free: AtomicU64,
        capacity: u64,
        step: u64,
        seen: bool,
        other: Mutex<Option<RoomClaim>>,
        reads: AtomicU64,
    }

    impl VolumeSpace for BusyVolume {
        fn reading(&self, _path: &Path) -> std::io::Result<VolumeSpaceReading> {
            self.reads.fetch_add(1, Ordering::SeqCst);
            let before = self.free.load(Ordering::SeqCst);
            if let Some(other) = self.other.lock().expect("not poisoned").as_ref() {
                let bytes = self.step.min(other.left.load(Ordering::SeqCst));
                self.free.fetch_sub(bytes, Ordering::SeqCst);
                other.wrote(bytes);
            }
            Ok(VolumeSpaceReading {
                available_bytes: if self.seen {
                    self.free.load(Ordering::SeqCst)
                } else {
                    before
                },
                capacity_bytes: self.capacity,
            })
        }
    }

    /// Room on a volume with 60 000 of 100 000 bytes free, where another
    /// download has a claim on `payload` bytes. 5 000 bytes stay free.
    /// The trash is the folder `trash` of the folder.
    fn room_beside_a_download_of(
        payload: u64,
        step: u64,
        seen: bool,
    ) -> (tempfile::TempDir, Arc<DeviceRoom>, Arc<BusyVolume>) {
        let folder = tempfile::TempDir::new().expect("temp dir");
        let volume = Arc::new(BusyVolume {
            free: AtomicU64::new(60_000),
            capacity: 100_000,
            step,
            seen,
            other: Mutex::new(None),
            reads: AtomicU64::new(0),
        });
        let trash = folder.path().join("trash");
        let room = DeviceRoom::with_trash(volume.clone(), Some(trash), "this-device");
        let other = room
            .claim(&folder.path().join("other.bin"), Some(payload))
            .expect("fits");
        *volume.other.lock().expect("not poisoned") = Some(other);
        volume.reads.store(0, Ordering::SeqCst);
        (folder, room, volume)
    }

    #[test]
    fn a_download_that_ends_while_another_reads_the_room_still_counts() {
        let (folder, room, _volume) = room_beside_a_download_of(40_000, 40_000, false);
        let short = room
            .claim(&folder.path().join("new.bin"), Some(40_000))
            .expect_err("the other download took the room of the reading");
        assert_eq!(short.free(), 20_000);
    }

    #[test]
    fn bytes_that_the_reading_counts_already_keep_no_download_away() {
        // The other download ends before the free bytes are read, so
        // 40 000 are free. That holds 30 000 and the reserve.
        let (folder, room, volume) = room_beside_a_download_of(20_000, 20_000, true);
        room.claim(&folder.path().join("new.bin"), Some(30_000))
            .expect("fits");
        assert_eq!(volume.reads.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn a_download_beside_one_that_never_stops_writing_waits_after_a_few_reads() {
        // Each reading is 1 000 bytes old: 31 000 seem free beside the
        // other download, and 30 000 are.
        let (folder, room, volume) = room_beside_a_download_of(30_000, 1_000, false);
        let short = room
            .claim(&folder.path().join("new.bin"), Some(26_000))
            .expect_err("1 000 bytes short");
        assert_eq!(short.free(), 30_000);
        assert_eq!(volume.reads.load(Ordering::SeqCst), 3);
    }

    /// The trash of the profile `p` in `home`, with one file on each of
    /// the days 3, 4, and so on, of these sizes.
    fn a_trash_of(home: &Path, days: &[usize]) -> crate::trash::LocalTrash {
        let trash = crate::trash::LocalTrash::new(
            "p",
            home.join("p"),
            crate::trash::TrashSettings::default(),
            Arc::new(vapor_platform::InMemoryTrashBin::unsupported()),
        );
        for (day, bytes) in (3..).zip(days) {
            let file = home.with_file_name(format!("old-{day}.bin"));
            std::fs::write(&file, vec![1u8; *bytes]).expect("seed");
            let discarded = std::time::UNIX_EPOCH + Duration::from_secs(day * 24 * 60 * 60);
            trash
                .discard(&file, "cloud-delete", discarded, &|| true)
                .expect("discard");
        }
        trash
    }

    #[test]
    fn a_download_that_only_the_others_keep_away_takes_nothing_from_the_trash() {
        let (folder, room, _volume) = room_beside_a_download_of(30_000, 1_000, false);
        let folder = folder.path();
        let trash = a_trash_of(&folder.join("trash"), &[30_000]);
        let payload = folder.join("new.bin");

        // The other download writes during each read, and what it wrote
        // decides.
        let short = room
            .claim_with_the_trash("p", &payload, Some(26_000))
            .expect_err("no room beside the other download");
        assert!(short.need() == 0 && short.trash_gives_later, "{short:?}");
        assert!(!room.holds(folder, 26_000).expect("a reading"));

        // A claim that can be on this volume or on another one.
        let unknown = room
            .claim_on(folder, None, Some(20_000))
            .expect("fits beside the other download");
        let short = room
            .claim_with_the_trash("p", &payload, Some(10_000))
            .expect_err("the claim can be on this volume");
        assert!(short.need() == 0 && short.trash_gives_later, "{short:?}");
        assert!(!room.holds(folder, 10_000).expect("a reading"));
        drop(unknown);

        assert_eq!(trash.list().len(), 1, "the day stays");
        assert!(room.take_gifts_of("p").is_empty());
    }

    /// A volume of `capacity` bytes whose used room is what the files
    /// under `tree` hold.
    struct TreeVolume {
        tree: PathBuf,
        capacity: u64,
    }

    impl VolumeSpace for TreeVolume {
        fn reading(&self, _path: &Path) -> std::io::Result<VolumeSpaceReading> {
            fn used(folder: &Path) -> u64 {
                std::fs::read_dir(folder)
                    .into_iter()
                    .flatten()
                    .flatten()
                    .map(|entry| match entry.metadata() {
                        Ok(meta) if meta.is_dir() => used(&entry.path()),
                        Ok(meta) => meta.len(),
                        Err(_) => 0,
                    })
                    .sum()
            }
            Ok(VolumeSpaceReading {
                available_bytes: self.capacity.saturating_sub(used(&self.tree)),
                capacity_bytes: self.capacity,
            })
        }
    }

    /// A folder that holds a trash with one file on each of the days 3,
    /// 4, and so on, of these sizes, and `others` bytes of other files,
    /// on a volume of 100 000 bytes. 5 000 of them stay free.
    fn a_volume_with_a_trash(
        days: &[usize],
        others: usize,
    ) -> (tempfile::TempDir, Arc<DeviceRoom>, crate::trash::LocalTrash) {
        let temp = tempfile::TempDir::new().expect("temp dir");
        let home = temp.path().join("trash");
        let trash = a_trash_of(&home, days);
        std::fs::write(temp.path().join("others.bin"), vec![1u8; others]).expect("others");
        let volume = TreeVolume {
            tree: temp.path().to_path_buf(),
            capacity: 100_000,
        };
        let room = DeviceRoom::with_trash(Arc::new(volume), Some(home), "this-device");
        (temp, room, trash)
    }

    #[test]
    fn days_go_only_when_the_download_then_starts_at_once() {
        let (temp, room, trash) = a_volume_with_a_trash(&[20_000, 20_000], 20_000);
        let folder = temp.path();
        let payload = folder.join("new.bin");
        // Less than 40 000 bytes are free, and another download has
        // 30 000 left, on this volume or on an unknown one. The disk alone
        // lacks a little over 5 000 bytes for the payload, which one day
        // gives. With the other download it is 35 000, so the payload
        // would still not fit.
        let mut counted = None;
        for volume in [fs_ops::volume_of(folder).ok(), None] {
            let other = room
                .claim_on(folder, volume, Some(30_000))
                .expect("fits alone");
            let short = room
                .claim_with_the_trash("p", &payload, Some(40_000))
                .expect_err("no room beside the other download");
            assert!((5_000..10_000).contains(&short.need()), "{short:?}");
            assert!(short.trash_gives_later, "{short:?}");
            assert_eq!(
                short.describe("new.bin"),
                format!(
                    "the trash gives the room when the other downloads end; new.bin needs {} \
                     on this device",
                    vapor_shared::size_text(40_000)
                )
            );
            assert_eq!(room.look(folder, 40_000).expect("read"), Look::FitsLater);
            assert_eq!(trash.list().len(), 2, "the days stay");
            let at = room.trash_counts.lock().expect("not poisoned")[0].1;
            assert!(
                counted.is_none_or(|earlier| earlier == at),
                "a refusal walked the trash again"
            );
            counted = Some(at);
            drop(other);
        }

        // Next to a small one it starts at once, and one day is enough.
        let small = room
            .claim(&folder.join("small.bin"), Some(5_000))
            .expect("fits");
        assert!(room.holds(folder, 40_000).expect("a reading"));
        room.claim_with_the_trash("p", &payload, Some(40_000))
            .expect("the oldest day gives the room");
        assert_eq!(trash.list().len(), 1);
        drop(small);
    }

    #[test]
    fn a_claim_beyond_the_free_room_removes_no_day() {
        let (temp, room, trash) = a_volume_with_a_trash(&[20_000], 40_000);
        let folder = temp.path();
        let payload = folder.join("new.bin");
        // Less than 40 000 bytes are free. A download of no known size
        // began, and 60 000 bytes are left of it.
        let grown = room
            .claim(&folder.join("grown.bin"), None)
            .expect("the reserve is free");
        grown.has_left(60_000);

        let short = room
            .claim_with_the_trash("p", &payload, Some(10_000))
            .expect_err("no room beside the other download");
        // The other one needs more than the trash has: the user has to
        // make room.
        assert!(!short.trash_gives_later, "{short:?}");
        assert_eq!(room.look(folder, 10_000).expect("read"), Look::NoRoom);
        assert_eq!(trash.list().len(), 1, "the day stays");
        assert!(room.take_gifts_of("p").is_empty());
        assert!(room.no_room_from_trash.lock().expect("held").is_empty());

        drop(grown);
        room.claim_with_the_trash("p", &payload, Some(10_000))
            .expect("fits once the other one ended");
        assert_eq!(trash.list().len(), 1);
    }

    /// A volume of 100 000 bytes that reads as the numbers of `free` say,
    /// one after the other, and then as the last of them. While the last
    /// one is read, the step of the other download ends, with 8 000 bytes.
    struct NumberedVolume {
        free: Vec<u64>,
        reads: AtomicU64,
        other: Mutex<Option<RoomClaim>>,
    }

    impl VolumeSpace for NumberedVolume {
        fn reading(&self, _path: &Path) -> std::io::Result<VolumeSpaceReading> {
            let last = self.free.len() - 1;
            let read = (self.reads.fetch_add(1, Ordering::SeqCst) as usize).min(last);
            if read == last
                && let Some(other) = self.other.lock().expect("not poisoned").as_ref()
            {
                other.wrote(8_000);
            }
            Ok(VolumeSpaceReading {
                available_bytes: self.free[read],
                capacity_bytes: 100_000,
            })
        }
    }

    /// Room on such a volume, with a trash of one day of 30 000 bytes.
    fn a_numbered_volume(
        free: &[u64],
    ) -> (
        tempfile::TempDir,
        Arc<DeviceRoom>,
        Arc<NumberedVolume>,
        crate::trash::LocalTrash,
    ) {
        let temp = tempfile::TempDir::new().expect("temp dir");
        let home = temp.path().join("trash");
        let trash = a_trash_of(&home, &[30_000]);
        let volume = Arc::new(NumberedVolume {
            free: free.to_vec(),
            reads: AtomicU64::new(0),
            other: Mutex::new(None),
        });
        let room = DeviceRoom::with_trash(volume.clone(), Some(home), "this-device");
        (temp, room, volume, trash)
    }

    #[test]
    fn the_bytes_of_a_step_that_runs_remove_no_day() {
        // The other download has 30 000 bytes left. Its step wrote 8 000
        // of them and did not end yet: they are in the reading and in the
        // claim, and the payload fits beside the rest.
        let (temp, room, _volume, trash) = a_numbered_volume(&[52_000]);
        let other = room
            .claim(&temp.path().join("other.bin"), Some(30_000))
            .expect("fits");
        let payload = temp.path().join("new.bin");
        room.claim_with_the_trash("p", &payload, Some(21_000))
            .expect_err("the step did not end");
        assert_eq!(trash.list().len(), 1, "the day stays");

        other.wrote(8_000);
        room.claim_with_the_trash("p", &payload, Some(21_000))
            .expect("fits once the step ended");
        assert_eq!(trash.list().len(), 1);
    }

    #[test]
    fn room_that_comes_while_the_trash_is_counted_saves_the_day() {
        // No room at the two looks before the walk of the trash, and
        // enough after it.
        let (temp, room, _volume, trash) = a_numbered_volume(&[10_000, 10_000, 90_000]);
        room.claim_with_the_trash("p", &temp.path().join("new.bin"), Some(20_000))
            .expect("another program freed the room");
        assert_eq!(trash.list().len(), 1, "the day stays");
    }

    #[test]
    fn the_bytes_of_a_step_do_not_look_like_room_that_came() {
        // The blocks of the day do not come back, as under a snapshot. The
        // step of the other download has 6 000 bytes on the disk before
        // the take, in no count, and it ends during the take: 8 000 bytes
        // are written, and only 2 000 leave the free room.
        let (temp, room, volume, trash) =
            a_numbered_volume(&[40_000, 40_000, 40_000, 40_000, 38_000]);
        let other = room
            .claim(&temp.path().join("other.bin"), Some(20_000))
            .expect("fits");
        *volume.other.lock().expect("not poisoned") = Some(other);

        // The disk alone lacks 1 000 bytes. The take is for the 21 000
        // that the payload lacks beside the other download.
        room.claim_with_the_trash("p", &temp.path().join("new.bin"), Some(36_000))
            .expect_err("no room came");
        assert!(trash.list().is_empty(), "the day went");
        let gifts = room.take_gifts_of("p");
        assert!(gifts.len() == 1 && !gifts[0].room_came, "{gifts:?}");
        assert_eq!(
            room.no_room_from_trash.lock().expect("not poisoned").len(),
            1,
            "the next look takes no other day"
        );
    }

    #[test]
    fn a_download_that_does_not_fit_takes_the_oldest_days_of_the_trash_and_no_more() {
        const DAY: u64 = 24 * 60 * 60;
        let temp = tempfile::TempDir::new().expect("temp dir");
        let home = temp.path().join("trash");
        let local = temp.path().join("local");
        std::fs::create_dir_all(&local).expect("local");
        // 100 000 bytes keep 5 000 free. Three days of the trash hold
        // 30 000 bytes each, so less than 10 000 are free: the metadata
        // of each entry takes some room too.
        let room = DeviceRoom::with_trash(
            Arc::new(TreeVolume {
                tree: temp.path().to_path_buf(),
                capacity: 100_000,
            }),
            Some(home.clone()),
            "this-device",
        );
        let trash = crate::trash::LocalTrash::new(
            "p",
            home.join("p"),
            crate::trash::TrashSettings::default(),
            Arc::new(vapor_platform::InMemoryTrashBin::unsupported()),
        );
        for (name, day) in [("a.bin", 3), ("b.bin", 4), ("c.bin", 5)] {
            let file = local.join(name);
            std::fs::write(&file, vec![1u8; 30_000]).expect("seed");
            trash
                .discard(
                    &file,
                    "cloud-delete",
                    std::time::UNIX_EPOCH + std::time::Duration::from_secs(day * DAY),
                    &|| true,
                )
                .expect("discard");
        }
        let payload = local.join(".vapor-tmp-dl-p-op1");

        // 200 000 bytes do not fit with the whole trash gone: the trash
        // keeps every day.
        let short = room
            .claim_with_the_trash("p", &payload, Some(200_000))
            .expect_err("does not fit");
        assert!(short.free() < 10_000, "{short:?}");
        assert_eq!(trash.list().len(), 3);
        assert!(room.take_gifts_of("p").is_empty());

        // 20 000 bytes need 15 000 more: the oldest day gives them.
        let claim = room
            .claim_with_the_trash("p", &payload, Some(20_000))
            .expect("fits with the oldest day gone");
        let left: Vec<String> = trash
            .list()
            .into_iter()
            .map(|entry| entry.file_name)
            .collect();
        assert_eq!(left, vec!["c.bin", "b.bin"]);
        assert_eq!(
            room.take_gifts_of("p"),
            vec![TrashGift {
                profile_id: "p".to_string(),
                days: 1,
                bytes: 30_000,
                room_came: true,
            }]
        );
        assert!(room.take_gifts_of("p").is_empty());
        drop(claim);

        // The read of a wait counts what the trash can give, and takes
        // nothing.
        assert!(room.holds(&local, 90_000).expect("a reading"));
        assert!(!room.holds(&local, 100_000).expect("a reading"));
        assert_eq!(trash.list().len(), 2);
    }

    #[test]
    fn a_take_from_the_trash_that_frees_no_room_does_not_repeat() {
        const DAY: u64 = 24 * 60 * 60;
        let temp = tempfile::TempDir::new().expect("temp dir");
        let home = temp.path().join("trash");
        let local = temp.path().join("local");
        std::fs::create_dir_all(&local).expect("local");
        // The reading does not change when files go, as under a local
        // snapshot: 10 000 bytes stay free of 100 000, and 5 000 of
        // them are the reserve.
        let space = Arc::new(InMemoryVolumeSpace::new(VolumeSpaceReading {
            available_bytes: 10_000,
            capacity_bytes: 100_000,
        }));
        let room = DeviceRoom::with_trash(space.clone(), Some(home.clone()), "this-device");
        let trash = crate::trash::LocalTrash::new(
            "p",
            home.join("p"),
            crate::trash::TrashSettings::default(),
            Arc::new(vapor_platform::InMemoryTrashBin::unsupported()),
        );
        for (name, day) in [("a.bin", 3), ("b.bin", 4), ("c.bin", 5)] {
            let file = local.join(name);
            std::fs::write(&file, vec![1u8; 30_000]).expect("seed");
            trash
                .discard(
                    &file,
                    "cloud-delete",
                    std::time::UNIX_EPOCH + Duration::from_secs(day * DAY),
                    &|| true,
                )
                .expect("discard");
        }
        let payload = local.join(".vapor-tmp-dl-p-op1");

        // One take: the oldest day goes, and the room does not come.
        room.claim_with_the_trash("p", &payload, Some(20_000))
            .expect_err("the room did not come");
        assert_eq!(trash.list().len(), 2);
        assert_eq!(
            room.take_gifts_of("p"),
            vec![TrashGift {
                profile_id: "p".to_string(),
                days: 1,
                bytes: 30_000,
                room_came: false,
            }]
        );

        // Then none, and the read of a wait counts no room from it.
        room.claim_with_the_trash("p", &payload, Some(20_000))
            .expect_err("still no room");
        assert_eq!(trash.list().len(), 2, "a second take emptied the trash");
        assert!(room.take_gifts_of("p").is_empty());
        assert!(!room.holds(&local, 20_000).expect("a reading"));

        // A room that comes late fits with no take.
        space.set(VolumeSpaceReading {
            available_bytes: 40_000,
            capacity_bytes: 100_000,
        });
        room.claim_with_the_trash("p", &payload, Some(20_000))
            .expect("fits");
        assert_eq!(trash.list().len(), 2);

        // After the pause the trash of the volume gives room again.
        space.set(VolumeSpaceReading {
            available_bytes: 10_000,
            capacity_bytes: 100_000,
        });
        for (_, since) in room
            .no_room_from_trash
            .lock()
            .expect("not poisoned")
            .iter_mut()
        {
            *since -= Duration::from_secs(constants::engine::TRASH_ROOM_PAUSE_SECONDS);
        }
        assert!(room.holds(&local, 20_000).expect("a reading"));
    }

    #[test]
    fn a_take_for_one_byte_that_brings_no_room_starts_the_pause() {
        let temp = tempfile::TempDir::new().expect("temp dir");
        let home = temp.path().join("trash");
        let local = temp.path().join("local");
        std::fs::create_dir_all(&local).expect("local");
        // A reading that does not change: 10 000 bytes free, 5 000 of
        // them the reserve.
        let space = Arc::new(InMemoryVolumeSpace::new(VolumeSpaceReading {
            available_bytes: 10_000,
            capacity_bytes: 100_000,
        }));
        let room = DeviceRoom::with_trash(space, Some(home.clone()), "this-device");
        let trash = crate::trash::LocalTrash::new(
            "p",
            home.join("p"),
            crate::trash::TrashSettings::default(),
            Arc::new(vapor_platform::InMemoryTrashBin::unsupported()),
        );
        let file = local.join("a.bin");
        std::fs::write(&file, vec![1u8; 30_000]).expect("seed");
        trash
            .discard(
                &file,
                "cloud-delete",
                std::time::UNIX_EPOCH + Duration::from_secs(3 * 24 * 60 * 60),
                &|| true,
            )
            .expect("discard");

        // 5 001 bytes need one byte more than the volume gives. Half of
        // one byte is no byte, and no byte came back.
        room.claim_with_the_trash("p", &local.join(".vapor-tmp-dl-p-op1"), Some(5_001))
            .expect_err("the room did not come");
        assert_eq!(
            room.take_gifts_of("p"),
            vec![TrashGift {
                profile_id: "p".to_string(),
                days: 1,
                bytes: 30_000,
                room_came: false,
            }]
        );
    }

    /// A volume as [`TreeVolume`] reads it, where another writer takes
    /// up to `steal` bytes of the room that the files under the tree
    /// give back: a download that started on another worker.
    struct TakenVolume {
        tree: TreeVolume,
        used_at_start: u64,
        steal: u64,
    }

    impl VolumeSpace for TakenVolume {
        fn reading(&self, path: &Path) -> std::io::Result<VolumeSpaceReading> {
            let reading = self.tree.reading(path)?;
            let used = reading.capacity_bytes - reading.available_bytes;
            let given_back = self.used_at_start.saturating_sub(used);
            Ok(VolumeSpaceReading {
                available_bytes: reading.available_bytes - given_back.min(self.steal),
                capacity_bytes: reading.capacity_bytes,
            })
        }
    }

    #[test]
    fn a_take_whose_room_another_download_took_starts_no_pause() {
        const DAY: u64 = 24 * 60 * 60;
        let temp = tempfile::TempDir::new().expect("temp dir");
        let home = temp.path().join("trash");
        let local = temp.path().join("local");
        std::fs::create_dir_all(&local).expect("local");
        let trash = crate::trash::LocalTrash::new(
            "p",
            home.join("p"),
            crate::trash::TrashSettings::default(),
            Arc::new(vapor_platform::InMemoryTrashBin::unsupported()),
        );
        for (name, day) in [("a.bin", 3), ("b.bin", 4), ("c.bin", 5)] {
            let file = local.join(name);
            std::fs::write(&file, vec![1u8; 20_000]).expect("seed");
            trash
                .discard(
                    &file,
                    "cloud-delete",
                    std::time::UNIX_EPOCH + Duration::from_secs(day * DAY),
                    &|| true,
                )
                .expect("discard");
        }
        // About 39 000 bytes are free of 100 000, and 5 000 stay free.
        // Of what the trash gives back, another download takes 8 000.
        let tree = TreeVolume {
            tree: temp.path().to_path_buf(),
            capacity: 100_000,
        };
        let start = tree.reading(temp.path()).expect("a reading");
        let room = DeviceRoom::with_trash(
            Arc::new(TakenVolume {
                tree,
                used_at_start: start.capacity_bytes - start.available_bytes,
                steal: 8_000,
            }),
            Some(home.clone()),
            "this-device",
        );
        let payload = local.join(".vapor-tmp-dl-p-op1");

        // The oldest day gives its room, and the other download takes
        // part of it before the claim: no fit, and no pause.
        room.claim_with_the_trash("p", &payload, Some(50_000))
            .expect_err("the other download took the room");
        assert_eq!(trash.list().len(), 2);
        let gifts = room.take_gifts_of("p");
        assert_eq!(gifts.len(), 1);
        assert!(gifts[0].room_came, "{gifts:?}");

        // So the next try takes the next day, and fits.
        room.claim_with_the_trash("p", &payload, Some(50_000))
            .expect("fits with the next day gone");
        assert_eq!(trash.list().len(), 1);
        assert!(room.take_gifts_of("p").iter().all(|gift| gift.room_came));
    }

    /// A volume as [`TreeVolume`] reads it, where a download that holds
    /// a claim writes `written` bytes into it once the trash gave back
    /// room, and then has `left` bytes left. Another program writes
    /// `others` bytes at the same time.
    struct WrittenVolume {
        tree: TreeVolume,
        used_at_start: u64,
        written: u64,
        left: u64,
        others: u64,
        claim: Mutex<Option<RoomClaim>>,
        counted: AtomicU64,
    }

    impl VolumeSpace for WrittenVolume {
        fn reading(&self, path: &Path) -> std::io::Result<VolumeSpaceReading> {
            let reading = self.tree.reading(path)?;
            let used = reading.capacity_bytes - reading.available_bytes;
            if self.used_at_start.saturating_sub(used) == 0 {
                return Ok(reading);
            }
            if let Some(claim) = self.claim.lock().expect("not poisoned").as_ref() {
                claim.wrote(self.written - self.counted.swap(self.written, Ordering::SeqCst));
                claim.has_left(self.left);
            }
            Ok(VolumeSpaceReading {
                available_bytes: reading.available_bytes - self.written - self.others,
                capacity_bytes: reading.capacity_bytes,
            })
        }
    }

    #[test]
    fn a_take_while_another_download_writes_or_grows_starts_no_pause() {
        // While the oldest day goes for a second download, the first one
        // writes its last 9 000 bytes and another program 14 000: the free
        // bytes grow by a quarter of what the take was for, and with what
        // the first one wrote by more than half. Or the remote file of the
        // first one grew, and 50 000 bytes are left of it.
        for (written, left, others) in [(9_000, 0, 14_000), (0, 50_000, 0)] {
            let temp = tempfile::TempDir::new().expect("temp dir");
            let home = temp.path().join("trash");
            let trash = a_trash_of(&home, &[30_000]);
            let tree = TreeVolume {
                tree: temp.path().to_path_buf(),
                capacity: 100_000,
            };
            let start = tree.reading(temp.path()).expect("a reading");
            let volume = Arc::new(WrittenVolume {
                tree,
                used_at_start: start.capacity_bytes - start.available_bytes,
                written,
                left,
                others,
                claim: Mutex::new(None),
                counted: AtomicU64::new(0),
            });
            let room = DeviceRoom::with_trash(volume.clone(), Some(home), "this-device");
            let first = room
                .claim(&temp.path().join("first.bin"), Some(9_000))
                .expect("the first download fits");
            *volume.claim.lock().expect("not poisoned") = Some(first);

            // The disk alone lacks 20 000 bytes for the second one, and
            // the day covers them and the 9 000 of the first one.
            let size = start.available_bytes - 5_000 + 20_000;
            room.claim_with_the_trash("p", &temp.path().join("second.bin"), Some(size))
                .expect_err("the room went to the others");
            assert!(trash.list().is_empty(), "the day went");
            assert_eq!(
                room.take_gifts_of("p"),
                vec![TrashGift {
                    profile_id: "p".to_string(),
                    days: 1,
                    bytes: 30_000,
                    room_came: true,
                }],
                "{written} written, {left} left"
            );
            assert!(
                room.no_room_from_trash
                    .lock()
                    .expect("not poisoned")
                    .is_empty(),
                "no pause"
            );
        }
    }

    #[test]
    fn a_take_that_makes_the_download_fit_starts_no_pause() {
        const DAY: u64 = 24 * 60 * 60;
        let temp = tempfile::TempDir::new().expect("temp dir");
        let home = temp.path().join("trash");
        let local = temp.path().join("local");
        std::fs::create_dir_all(&local).expect("local");
        let trash = crate::trash::LocalTrash::new(
            "p",
            home.join("p"),
            crate::trash::TrashSettings::default(),
            Arc::new(vapor_platform::InMemoryTrashBin::unsupported()),
        );
        let file = local.join("a.bin");
        std::fs::write(&file, vec![1u8; 60_000]).expect("seed");
        trash
            .discard(
                &file,
                "cloud-delete",
                std::time::UNIX_EPOCH + Duration::from_secs(3 * DAY),
                &|| true,
            )
            .expect("discard");
        // About 39 000 bytes are free of 100 000, and 5 000 stay free.
        // The day gives back 20 000 of its 60 000 bytes, as a sparse
        // file or a clone does.
        let tree = TreeVolume {
            tree: temp.path().to_path_buf(),
            capacity: 100_000,
        };
        let start = tree.reading(temp.path()).expect("a reading");
        let room = DeviceRoom::with_trash(
            Arc::new(TakenVolume {
                tree,
                used_at_start: start.capacity_bytes - start.available_bytes,
                steal: 40_000,
            }),
            Some(home.clone()),
            "this-device",
        );
        let payload = local.join(".vapor-tmp-dl-p-op1");

        room.claim_with_the_trash("p", &payload, Some(40_000))
            .expect("fits with the day gone");
        assert_eq!(
            room.take_gifts_of("p"),
            vec![TrashGift {
                profile_id: "p".to_string(),
                days: 1,
                bytes: 60_000,
                room_came: true,
            }]
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_take_that_removes_nothing_starts_the_pause() {
        use std::os::unix::fs::PermissionsExt;
        const DAY: u64 = 24 * 60 * 60;
        let temp = tempfile::TempDir::new().expect("temp dir");
        let home = temp.path().join("trash");
        let local = temp.path().join("local");
        std::fs::create_dir_all(&local).expect("local");
        // 10 000 bytes stay free of 100 000, and 5 000 of them are the
        // reserve.
        let space = Arc::new(InMemoryVolumeSpace::new(VolumeSpaceReading {
            available_bytes: 10_000,
            capacity_bytes: 100_000,
        }));
        let room = DeviceRoom::with_trash(space, Some(home.clone()), "this-device");
        let trash = crate::trash::LocalTrash::new(
            "p",
            home.join("p"),
            crate::trash::TrashSettings::default(),
            Arc::new(vapor_platform::InMemoryTrashBin::unsupported()),
        );
        let mut entries = Vec::new();
        for (name, day) in [("a.bin", 3), ("b.bin", 4)] {
            let file = local.join(name);
            std::fs::write(&file, vec![1u8; 30_000]).expect("seed");
            let crate::trash::Disposition::Managed(id) = trash
                .discard(
                    &file,
                    "cloud-delete",
                    std::time::UNIX_EPOCH + Duration::from_secs(day * DAY),
                    &|| true,
                )
                .expect("discard")
            else {
                panic!("the managed trash holds it");
            };
            entries.push(home.join("p").join(id));
        }
        // Nothing can be removed from an entry.
        let lock = |mode: u32| {
            for entry in &entries {
                std::fs::set_permissions(entry, std::fs::Permissions::from_mode(mode)).ok();
            }
        };
        lock(0o555);
        let payload = local.join(".vapor-tmp-dl-p-op1");

        let first = room.claim_with_the_trash("p", &payload, Some(20_000));
        let left = trash.list().len();
        let gifts = room.take_gifts_of("p");
        let second = room.claim_with_the_trash("p", &payload, Some(20_000));
        let gifts_after = room.take_gifts_of("p");
        lock(0o755);
        if left < 2 {
            // Running as a user that permissions do not stop.
            return;
        }
        assert!(first.is_err());
        assert_eq!(
            gifts,
            vec![TrashGift {
                profile_id: "p".to_string(),
                days: 0,
                bytes: 0,
                room_came: false,
            }]
        );
        assert!(second.is_err());
        assert!(
            gifts_after.is_empty(),
            "a take that removed nothing repeats"
        );
    }

    #[test]
    fn a_count_of_the_trash_holds_for_a_while() {
        const DAY: u64 = 24 * 60 * 60;
        let temp = tempfile::TempDir::new().expect("temp dir");
        let home = temp.path().join("trash");
        let local = temp.path().join("local");
        std::fs::create_dir_all(&local).expect("local");
        // 10 000 bytes stay free of 100 000, and 5 000 of them are the
        // reserve.
        let space = Arc::new(InMemoryVolumeSpace::new(VolumeSpaceReading {
            available_bytes: 10_000,
            capacity_bytes: 100_000,
        }));
        let room = DeviceRoom::with_trash(space, Some(home.clone()), "this-device");
        let trash = crate::trash::LocalTrash::new(
            "p",
            home.join("p"),
            crate::trash::TrashSettings::default(),
            Arc::new(vapor_platform::InMemoryTrashBin::unsupported()),
        );
        let discard = |name: &str, day: u64| {
            let file = local.join(name);
            std::fs::write(&file, vec![1u8; 30_000]).expect("seed");
            trash
                .discard(
                    &file,
                    "cloud-delete",
                    std::time::UNIX_EPOCH + Duration::from_secs(day * DAY),
                    &|| true,
                )
                .expect("discard");
        };
        discard("a.bin", 3);
        assert!(room.holds(&local, 20_000).expect("a reading"));

        // A second day in the trash is not counted before the count's
        // time is over: a download that needs both takes nothing.
        discard("b.bin", 4);
        assert!(!room.holds(&local, 50_000).expect("a reading"));
        let payload = local.join(".vapor-tmp-dl-p-op1");
        room.claim_with_the_trash("p", &payload, Some(50_000))
            .expect_err("more than the count");
        assert_eq!(trash.list().len(), 2);

        for (_, at, _) in room.trash_counts.lock().expect("not poisoned").iter_mut() {
            *at = at
                .checked_sub(Duration::from_secs(
                    constants::engine::TRASH_ROOM_RECOUNT_SECONDS,
                ))
                .expect("an earlier instant");
        }
        assert!(room.holds(&local, 50_000).expect("a reading"));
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
    fn a_download_on_an_unknown_volume_shares_the_room_with_every_other_one() {
        let folder = tempfile::TempDir::new().expect("temp dir");
        let folder = folder.path();
        let known = fs_ops::volume_of(folder).expect("volume");
        // 64 MiB keep 3.2 MiB, and 40 MiB are free.
        let (room, _) = room_of(40 * MIB, 64 * MIB);
        let first = room
            .claim_on(folder, Some(known.clone()), Some(30 * MIB))
            .expect("the first fits alone");
        let short = room
            .claim_on(folder, None, Some(30 * MIB))
            .expect_err("the two can be on one volume");
        assert_eq!((short.need(), short.free()), (0, 10 * MIB));
        let look = room.look_on(folder, None, 30 * MIB).expect("a reading");
        assert_eq!(look, Look::NoRoom);

        // The first look after the other download ends finds the room.
        drop(first);
        let look = room.look_on(folder, None, 30 * MIB).expect("a reading");
        assert_eq!(look, Look::Fits);
        let unknown = room
            .claim_on(folder, None, Some(30 * MIB))
            .expect("fits alone");
        room.claim_on(folder, Some(known.clone()), Some(30 * MIB))
            .expect_err("the claim on an unknown volume counts on this one");
        // So does what it wrote, also after its claim ended.
        unknown.wrote(20 * MIB);
        drop(unknown);
        assert_eq!(room.lock().written_on(Some(&known)), 20 * MIB);
        assert_eq!(room.lock().written_on(None), 20 * MIB);
    }

    #[test]
    fn a_download_of_no_known_size_waits_only_under_the_reserve() {
        let folder = tempfile::TempDir::new().expect("temp dir");
        let payload = folder.path().join(".vapor-tmp-dl-a-op1");
        let reserve = reserve_for(64 * MIB);
        let (room, space) = room_of(reserve, 64 * MIB);
        room.claim(&payload, None).expect("the reserve is free");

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
            .expect("no reading, no check");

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
                        folder_ids: Vec::new(),
                        left_its_name: false,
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
        let claim = room.claim(&payload, Some(30 * MIB)).expect("fits");
        let mut session = ClaimedSession::new(Box::new(Steps(30 * MIB)), claim);
        let held = || {
            room.lock()
                .held_on(Some(&fs_ops::volume_of(folder.path()).expect("volume")))
        };

        session.step(10 * MIB).expect("a step");
        assert_eq!(held(), 20 * MIB);
        session.step(20 * MIB).expect("a step");
        session.step(MIB).expect("the end");
        assert_eq!(held(), 0);
        drop(session);
        assert!(room.lock().live.is_empty());
    }

    #[test]
    fn a_claim_follows_what_the_session_says_is_left() {
        /// Writes its payload of 30 MiB in one step.
        struct Whole {
            says_what_is_left: bool,
        }
        impl TransferSession for Whole {
            fn remaining_bytes(&self) -> Option<u64> {
                self.says_what_is_left.then_some(30 * MIB)
            }
            fn step(&mut self, _max_bytes: u64) -> Result<TransferStep, ProviderError> {
                Ok(TransferStep::Completed(vapor_providers::TransferOutcome {
                    bytes_total: 30 * MIB,
                    content_hash: String::new(),
                    remote_modified_at: None,
                    remote_id: None,
                    folder_ids: Vec::new(),
                    left_its_name: false,
                }))
            }
            fn abort(&mut self) {}
        }
        let folder = tempfile::TempDir::new().expect("temp dir");
        let volume = fs_ops::volume_of(folder.path()).expect("volume");
        // The size of the probe: none, one from before the file grew, and
        // one from before it shrank.
        for (probed, says_what_is_left) in [
            (None, false),
            (None, true),
            (Some(20 * MIB), true),
            (Some(35 * MIB), true),
        ] {
            let (room, _) = room_of(40 * MIB, 64 * MIB);
            let claim = room
                .claim(&folder.path().join(".vapor-tmp-dl-a-op1"), probed)
                .expect("fits");
            let mut session = ClaimedSession::new(Box::new(Whole { says_what_is_left }), claim);
            let left = if says_what_is_left { 30 * MIB } else { 0 };
            assert_eq!(room.lock().held_on(Some(&volume)), left, "{probed:?}");

            session.step(8 * MIB).expect("the end");
            // The claim that ended takes nothing back from the count.
            drop(session);
            assert_eq!(room.lock().written_on(Some(&volume)), 30 * MIB);
        }
    }
}
