//! Keep-both conflicts: the copy names, and the question a conflict
//! puts to the user.
//!
//! Copy template per `docs/architecture/data-flow.md §Conflict
//! handling`: `{stem}~conflict-{device_id}-{timestamp_ms}{ext}`, where
//! the split happens at the last `.` of the basename. When the derived
//! path already exists, `-{seq}` (starting at 2) appends before the
//! extension until a free path is found. Every input is derivable from
//! durable state (device id from `vapor.json`, timestamp from the
//! intent's event time), so the same conflict replayed on the same
//! device lands on the same conflict path across restarts.
//!
//! The cloud settles who keeps the name: the first edit to reach it
//! stays under the file's name, and each device whose edit lost the
//! race moves it to a copy named after that device. Three devices
//! editing one file leave the file plus two copies. A [`Conflict`] is
//! all the versions of one file; it is put to the user as one
//! `conflict` decision (`vapor decisions`), answered with [`keep`], and
//! closes when no copy is left, however the copies went.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use vapor_platform::fs_ops::{NodeId, node_now_at};
use vapor_shared::constants;

use crate::state_db::DecisionOption;

/// The marker every keep-both conflict copy carries in its file name.
/// The daemon recognizes copies by it through [`parse_conflict_copy_name`].
pub const CONFLICT_MARKER: &str = constants::conflict::COPY_MARKER;

/// Marks the temp name a local file gets while a download takes its
/// place. The file's own name follows the separator when it fits, so
/// a crash between the two renames leaves enough to give the bytes
/// back under a conflict name.
const ASIDE_MARKER: &str = "aside-";
const ASIDE_NAME_SEPARATOR: char = '~';
/// The longest file name the common filesystems store, in bytes.
const MAX_FILE_NAME_BYTES: usize = 255;

/// The temp path `original` is set aside under while the download with
/// `op_id` is put in its place.
pub fn aside_path(original: &Path, op_id: &str) -> PathBuf {
    let op_id: String = op_id
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '-'
            }
        })
        .collect();
    let short = format!(
        "{}{ASIDE_MARKER}{op_id}",
        constants::provider::TEMP_FILE_PREFIX
    );
    let name = match original.file_name().and_then(|name| name.to_str()) {
        Some(name) if short.len() + 1 + name.len() <= MAX_FILE_NAME_BYTES => {
            format!("{short}{ASIDE_NAME_SEPARATOR}{name}")
        }
        _ => short,
    };
    original.with_file_name(name)
}

/// For the name of a file that was set aside: the name the file had,
/// when the temp name carries it. `None` for any other name.
pub fn set_aside_original_name(name: &str) -> Option<Option<&str>> {
    let rest = name
        .strip_prefix(constants::provider::TEMP_FILE_PREFIX)?
        .strip_prefix(ASIDE_MARKER)?;
    Some(
        rest.split_once(ASIDE_NAME_SEPARATOR)
            .map(|(_, original)| original)
            .filter(|original| !original.is_empty()),
    )
}

/// Derives the keep-both conflict-copy path for `original`.
/// `path_exists` abstracts the existence probe so derivation stays
/// pure and testable.
pub fn conflict_copy_path(
    original: &Path,
    device_id: &str,
    timestamp_ms: u64,
    path_exists: impl Fn(&Path) -> bool,
) -> PathBuf {
    let file_name = original
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    let named = |sequence| {
        original.with_file_name(vapor_shared::conflict::copy_name(
            &file_name,
            device_id,
            timestamp_ms,
            sequence,
        ))
    };
    let candidate = named(None);
    if !path_exists(&candidate) {
        return candidate;
    }
    let mut sequence: u64 = 2;
    loop {
        let candidate = named(Some(sequence));
        if !path_exists(&candidate) {
            return candidate;
        }
        sequence += 1;
    }
}

/// Whether `copy`, a name for a conflict copy, is taken: something has it on
/// the disk, or the queue holds work about a file with that name, such as a
/// copy that still has to come down. The time in the name does not keep two of
/// them apart: one step of a walk gives all its rows the same time. With
/// `A.txt` in the cloud and `a.txt` here, a disk that joins capitals takes both
/// names for one.
///
/// A queue that cannot be read is no reason for another name: the rename to
/// the name replaces nothing.
pub(crate) fn is_taken(copy: &Path, queue: &crate::state_db::DurableStateDb) -> bool {
    fs::symlink_metadata(copy).is_ok() || queue.has_work_at_a_copy_name(copy).unwrap_or(false)
}

/// The path for the older version of the cloud, when `original` on this device keeps
/// the name. A landing that is done again gives the same one: it has the time at which
/// that version was `written`.
pub fn older_copy_path(
    original: &Path,
    written: SystemTime,
    path_exists: impl Fn(&Path) -> bool,
) -> PathBuf {
    let written = written.duration_since(SystemTime::UNIX_EPOCH);
    conflict_copy_path(
        original,
        constants::conflict::OLDER_VERSION,
        written.unwrap_or_default().as_millis() as u64,
        path_exists,
    )
}

/// Gives `file` the time in the name of `copy`, when that is the name of an older version.
/// The question shows when each version was written, and proposes the newest one. A landing
/// gives a file the time of its download, on each device another one. Only the first
/// landing of the copy asks for this. A later one brings an edit, which is newer.
pub(crate) fn give_an_older_version_its_time(file: &Path, copy: &Path) {
    let name = copy.file_name().and_then(|name| name.to_str());
    let written = (name.and_then(parse_conflict_copy_name))
        .filter(|name| name.device_id == constants::conflict::OLDER_VERSION)
        .and_then(|name| {
            SystemTime::UNIX_EPOCH.checked_add(Duration::from_millis(name.timestamp_ms))
        });
    let Some(written) = written else {
        return;
    };
    let set = vapor_platform::fs_ops::with_owner_write(file, || {
        (fs::File::options().write(true).open(file))?.set_modified(written)
    });
    if let Err(error) = set {
        crate::logging::warning(
            "The older version of a file has the time of its download",
            &[
                ("path", copy.display().to_string()),
                ("error", error.to_string()),
            ],
        );
    }
}

/// Whether an item that had the name of `original` waits in its folder
/// under the name that [`aside_path`] gave it. One whose name was too long
/// for the temp name can be it. An old file that nobody needs is none
/// ([`crate::files_aside`]).
pub fn waits_aside(original: &Path) -> bool {
    let (Some(folder), Some(wanted)) = (original.parent(), original.file_name()) else {
        return false;
    };
    fs::read_dir(folder).is_ok_and(|entries| {
        entries.flatten().any(|entry| {
            entry
                .file_name()
                .to_str()
                .and_then(set_aside_original_name)
                .is_some_and(|name| name.is_none_or(|name| wanted == name))
                && !crate::files_aside::waits(&entry.path())
        })
    })
}

/// Gives the item at `aside` its name `original` back, or the one of a
/// conflict copy when another item has its name by now. Returns where it
/// is.
pub fn give_its_name_back(
    aside: &Path,
    original: &Path,
    device_id: &str,
    now: SystemTime,
) -> io::Result<PathBuf> {
    match vapor_platform::fs_ops::noclobber_rename_on_this_device(aside, original) {
        Ok(()) => return Ok(original.to_path_buf()),
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
        Err(error) => return Err(error),
    }
    let copy = rename_to_a_copy(aside, original, device_id, now, None)?;
    crate::logging::warning(
        "Kept both versions of a file that a program saved, or has open, while Vapor removed one",
        &[
            ("canonical", original.display().to_string()),
            ("conflict_copy", copy.display().to_string()),
        ],
    );
    Ok(copy)
}

/// Gives the item at `from`, a file or a folder, the first name of a copy
/// of `original` that is free, and returns that name. No rename replaces:
/// a file that takes the name in the meantime keeps it, and the item gets
/// the next one. With a `queue`, a name that waits there is not free either
/// ([`is_taken`]).
pub(crate) fn rename_to_a_copy(
    from: &Path,
    original: &Path,
    device_id: &str,
    at: SystemTime,
    queue: Option<&crate::state_db::DurableStateDb>,
) -> io::Result<PathBuf> {
    let timestamp_ms = at
        .duration_since(SystemTime::UNIX_EPOCH)
        .map_or(0, |since| since.as_millis() as u64);
    let mut taken = Vec::new();
    loop {
        let name = conflict_copy_path(original, device_id, timestamp_ms, |name| {
            taken.iter().any(|taken| taken == name)
                || match queue {
                    Some(queue) => is_taken(name, queue),
                    None => fs::symlink_metadata(name).is_ok(),
                }
        });
        #[cfg(test)]
        BEFORE_THE_RENAME_TO_A_COPY.with(|hook| hook.borrow_mut().take().map(|hook| hook(&name)));
        match vapor_platform::fs_ops::noclobber_rename_on_this_device(from, &name) {
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => taken.push(name),
            renamed => return renamed.map(|()| name),
        }
    }
}

#[cfg(test)]
type CopyHook = std::cell::RefCell<Option<Box<dyn FnOnce(&Path)>>>;

#[cfg(test)]
thread_local! {
    /// Runs one time on this thread, between the look at a copy name and
    /// the rename to it, with that name.
    pub(crate) static BEFORE_THE_RENAME_TO_A_COPY: CopyHook =
        const { std::cell::RefCell::new(None) };
    /// Runs one time on this thread, after [`Conflict::with_its_question`] looked for the
    /// versions and before it reads them, with the path of the file.
    pub(crate) static AFTER_THE_LOOK_AT_A_CONFLICT: CopyHook =
        const { std::cell::RefCell::new(None) };
}

/// A conflict-copy file name decomposed back into its parts: the
/// inverse of [`conflict_copy_path`] for names that machine derived.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ConflictCopyName {
    /// The canonical file name the copy diverged from
    /// (`report~conflict-dev-17….md` → `report.md`).
    pub canonical_file_name: String,
    /// The device whose divergent version the copy preserves, or
    /// [`constants::conflict::REPLACED_VERSION`] for a version that an
    /// upload of another device replaced, or
    /// [`constants::conflict::OLDER_VERSION`].
    pub device_id: String,
    /// When the divergence was observed (the conflicting intent's
    /// event time, epoch milliseconds).
    pub timestamp_ms: u64,
    /// Collision sequence (`-2`, `-3`, …); `None` for the first copy.
    pub sequence: Option<u64>,
}

/// Epoch-millisecond timestamps are 12+ digits for any date past 2001.
/// Requiring that length is what disambiguates the timestamp segment
/// from device ids that end in digits (`mbp2`) and from the small
/// collision sequence.
const TIMESTAMP_MIN_DIGITS: usize = 12;

/// Parses a file name produced by [`conflict_copy_path`]. Returns
/// `None` for anything that does not match the machine-generated
/// grammar (`{stem}~conflict-{device_id}-{timestamp_ms}[-{seq}]{ext}`),
/// so user files that merely contain the marker text do not
/// false-positive.
pub fn parse_conflict_copy_name(file_name: &str) -> Option<ConflictCopyName> {
    readings_of_a_copy_name(file_name).next()
}

/// Each way to read `file_name` as the one of a copy, the most likely one
/// first. There can be two: `.env~conflict-nas-202412241200.local-1766000000000`
/// is a copy of `.env` from the device `nas-202412241200.local`, or one of
/// `.env.local-1766000000000` from the device `nas`.
pub fn readings_of_a_copy_name(file_name: &str) -> impl Iterator<Item = ConflictCopyName> {
    // The last marker: a copy of a copy carries two, and the original
    // of the second copy is the first copy, marker and all.
    let (stem, rest) = file_name
        .rsplit_once(CONFLICT_MARKER)
        .filter(|(stem, _)| !stem.is_empty())
        .unwrap_or_default();
    // The generator splits the original name at its last dot, so the
    // copy's extension is whatever follows the last dot after the marker.
    // A name with no extension has none, and a device id that a person set
    // can hold a dot: `.env~conflict-studio.local-1766000000000`.
    let with_an_extension = rest.rfind('.').map(|index| rest.split_at(index));
    with_an_extension
        .into_iter()
        .chain([(rest, "")])
        .filter_map(move |(meta, extension)| {
            let (device_id, timestamp_ms, sequence) = parse_conflict_copy_meta(meta)?;
            Some(ConflictCopyName {
                canonical_file_name: format!("{stem}{extension}"),
                device_id,
                timestamp_ms,
                sequence,
            })
        })
}

/// The device id, the time, and the sequence of
/// `{device_id}-{timestamp_ms}[-{seq}]`.
fn parse_conflict_copy_meta(meta: &str) -> Option<(String, u64, Option<u64>)> {
    let segments: Vec<&str> = meta.split('-').collect();
    let timestamp_index = segments
        .iter()
        .rposition(|s| s.len() >= TIMESTAMP_MIN_DIGITS && s.chars().all(|c| c.is_ascii_digit()))?;
    if timestamp_index == 0 {
        return None; // no device id segment before the timestamp
    }
    let timestamp_ms = segments[timestamp_index].parse::<u64>().ok()?;
    let device_id = segments[..timestamp_index].join("-");
    let sequence = match &segments[timestamp_index + 1..] {
        [] => None,
        [seq] => Some(seq.parse::<u64>().ok()?),
        _ => return None,
    };
    Some((device_id, timestamp_ms, sequence))
}

/// The original a conflict copy belongs to.
pub fn original_path(copy_path: &Path) -> Option<PathBuf> {
    let name = copy_path.file_name()?.to_str()?;
    let parsed = parse_conflict_copy_name(name)?;
    Some(copy_path.with_file_name(parsed.canonical_file_name))
}

fn file_name(path: &Path) -> String {
    path.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default()
}

/// The files that are here as conflict copies and are no versions of a file: each one stands in
/// for a cloud file whose name this device cannot hold next to another one. Vapor wrote that
/// down when it compared the two. The name of a copy says nothing about it.
#[derive(Clone, Debug, Default)]
pub struct SecondFiles {
    copies: std::collections::HashSet<PathBuf>,
    /// The paths that the cloud files would have here.
    names: std::collections::HashSet<PathBuf>,
}

impl SecondFiles {
    pub fn of(
        state_db: &crate::state_db::DurableStateDb,
        local_root: Option<&Path>,
    ) -> Result<Self, crate::state_db::StateDbError> {
        let mut found = Self::default();
        for (copy, remote) in state_db.every_name_alias()? {
            let name =
                local_root.and_then(|root| crate::executor::own_name_of(&remote, root, &copy));
            found.names.extend(name);
            found.copies.insert(copy);
        }
        Ok(found)
    }
}

/// Every version of one conflicted file, as found on disk.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Conflict {
    /// The path every version competes for.
    pub original: PathBuf,
    /// The same path in the capitals and the accents that the file has here now, or had last.
    pub here: PathBuf,
    /// The file under the name first, when there is one, then the
    /// copies, oldest first.
    pub versions: Vec<PathBuf>,
}

impl Conflict {
    /// The conflict over `original`, or `None` while no copy of it
    /// exists. A folder is never in conflict: a copy next to one is the
    /// `keep-both` answer to a file/folder clash, not a question. Nor is
    /// the name of one of the `second` files (a cloud `Readme.md` next to
    /// `readme.md`), and no copy that stands in for one is a version:
    /// [`crate::folder_names`] asks about them. A
    /// folder that cannot be listed (an unplugged drive, a permission
    /// error) is an error, never "no copy left". A link is no version,
    /// and a folder of `local_root` that is behind a link is not
    /// listed: its files are no part of the sync.
    ///
    /// `asked` is the question that is open about it. A copy whose name
    /// has other capitals than the file can stand for another file, and an
    /// answer would remove one of the two. So such a pair is a conflict
    /// only when that question saw both of them ([`saw`]), and never a new
    /// one.
    pub fn find_in(
        local_root: Option<&Path>,
        original: &Path,
        second: &SecondFiles,
        asked: Option<&crate::state_db::DecisionRecord>,
    ) -> io::Result<Option<Self>> {
        if let Some(root) = local_root
            && vapor_shared::paths::link_above(root, original)?.is_some()
        {
            return Ok(None);
        }
        Self::find(original, second, asked)
    }

    /// [`Self::find_in`], with the question about what it found. The name
    /// is read again at the end. A file that comes to it in other capitals
    /// during the look would give its size and its time to the one that was
    /// there, and the next look would take the two for one file.
    pub fn with_its_question(
        local_root: Option<&Path>,
        original: &Path,
        second: &SecondFiles,
        asked: Option<&crate::state_db::DecisionRecord>,
        this_device: &str,
        trash_enabled: bool,
    ) -> io::Result<Option<(Self, ConflictQuestion)>> {
        let Some(found) = Self::find_in(local_root, original, second, asked)? else {
            return Ok(None);
        };
        #[cfg(test)]
        AFTER_THE_LOOK_AT_A_CONFLICT
            .with(|hook| hook.borrow_mut().take().map(|hook| hook(&found.here)));
        let question = question(&found, this_device, trash_enabled);
        if name_here(original, asked) != found.here {
            return Err(io::Error::other("the name of the file changed"));
        }
        Ok(Some((found, question)))
    }

    fn find(
        original: &Path,
        second: &SecondFiles,
        asked: Option<&crate::state_db::DecisionRecord>,
    ) -> io::Result<Option<Self>> {
        if second.names.contains(original)
            || fs::symlink_metadata(original).is_ok_and(|metadata| metadata.is_dir())
        {
            return Ok(None);
        }
        let (Some(parent), Some(wanted)) = (
            original.parent(),
            original.file_name().and_then(|name| name.to_str()),
        ) else {
            return Ok(None);
        };
        let entries = match fs::read_dir(parent) {
            Ok(entries) => entries,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error),
        };
        let here = name_here(original, asked);
        let name_of_now = file_name(&here);
        let was_seen = |path: &Path| asked.is_some_and(|asked| saw(asked, path));
        if here != original
            && last_name(original, asked).as_ref() != Some(&here)
            && !was_seen(&here)
        {
            return Ok(None);
        }
        let folded = crate::name_collision::widest_fold(wanted);
        let is_in_other_capitals =
            |name: &str| asked.is_some() && crate::name_collision::widest_fold(name) == folded;
        let mut copies: Vec<(u64, u64, PathBuf)> = entries
            .flatten()
            .filter_map(|entry| {
                let name = entry.file_name();
                let parsed = parse_conflict_copy_name(name.to_str()?)?;
                let is_a_version = entry.file_type().is_ok_and(|kind| kind.is_file())
                    && !second.copies.contains(&entry.path());
                let name = &parsed.canonical_file_name;
                let is_of_the_file =
                    *name == name_of_now || (is_in_other_capitals(name) && was_seen(&entry.path()));
                (is_of_the_file && is_a_version).then(|| {
                    (
                        parsed.timestamp_ms,
                        parsed.sequence.unwrap_or(1),
                        entry.path(),
                    )
                })
            })
            .collect();
        if copies.is_empty() {
            return Ok(None);
        }
        copies.sort();
        let under_the_name = fs::symlink_metadata(&here)
            .is_ok_and(|metadata| metadata.is_file())
            .then(|| here.clone());
        let versions = under_the_name
            .into_iter()
            .chain(copies.into_iter().map(|(_, _, path)| path))
            .collect();
        Ok(Some(Self {
            original: original.to_path_buf(),
            here,
            versions,
        }))
    }

    fn under_the_name(&self) -> Option<&Path> {
        self.versions
            .first()
            .filter(|first| parse_conflict_copy_name(&file_name(first)).is_none())
            .map(PathBuf::as_path)
    }
}

/// Why an answer to a conflict could not be applied.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum KeepError {
    /// The chosen file is not a version that can be kept: it is gone.
    NotAVersion(String),
    /// A file operation failed; trying again may work.
    Io(String),
}

impl std::fmt::Display for KeepError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotAVersion(message) | Self::Io(message) => f.write_str(message),
        }
    }
}

/// Keeps the version whose file name is `choice` under the file's name
/// and hands every other version to `discard` (the trash), with the
/// path where that version stands now and the path it is recorded as.
/// Every path touched comes from [`Conflict::find_in`], the file under the
/// name and the machine-named copies of it, so an answer can never
/// reach any other file. The daemon syncs the result like any user
/// edit.
///
/// An empty name reads as a removal made on this device, and a daemon
/// would delete the cloud file. So the kept copy and the file under the
/// name change places in one exchange, and the name is never empty. The
/// replaced version then goes to the trash from the name of the kept
/// copy, recorded under the name it had. A volume with no exchange (HFS+,
/// exFAT, FAT32, a network share) leaves the name empty for the moment
/// between two renames: the file under the name is set aside under a temp
/// name that carries its name ([`aside_path`]), and the kept copy moves
/// onto the name with a rename that never replaces anything (a file that
/// appears there meanwhile stays, and the answer stops). Only then does
/// the replaced version go to the trash. A crash in that moment leaves the
/// set-aside file, which the next walk puts back at its name, or keeps as a
/// conflict copy when the name holds other bytes. A kept copy that is gone
/// stops the answer before anything moves. A step that fails undoes the steps
/// before it where it can, so the question opens again with the versions it
/// had. The other copies go last.
pub fn keep(
    conflict: &Conflict,
    choice: &str,
    discard: impl FnMut(&Path, &Path) -> io::Result<()>,
) -> Result<(), KeepError> {
    keep_with(
        conflict,
        choice,
        vapor_platform::fs_ops::atomic_swap,
        vapor_platform::fs_ops::noclobber_rename_on_this_device,
        discard,
    )
}

/// [`keep`] with the exchange and the rename that never replaces
/// anything as arguments.
fn keep_with(
    conflict: &Conflict,
    choice: &str,
    swap: impl Fn(&Path, &Path) -> io::Result<()>,
    rename: impl Fn(&Path, &Path) -> io::Result<()>,
    mut discard: impl FnMut(&Path, &Path) -> io::Result<()>,
) -> Result<(), KeepError> {
    let kept = conflict
        .versions
        .iter()
        .find(|version| file_name(version) == choice)
        .ok_or_else(|| {
            KeepError::NotAVersion(format!(
                "{choice} is not a version of {} that can be kept; choose one of {}",
                conflict.original.display(),
                conflict
                    .versions
                    .iter()
                    .map(|version| file_name(version))
                    .collect::<Vec<_>>()
                    .join(", ")
            ))
        })?;
    let destination = &conflict.here;
    let mut discard_one = |version: &Path, recorded: &Path| match discard(version, recorded) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(KeepError::Io(format!(
            "cannot move {} to the trash: {error}",
            recorded.display()
        ))),
    };
    if kept != destination {
        let replaces_a_version = conflict
            .versions
            .iter()
            .any(|version| version == destination);
        match replaces_a_version.then(|| swap(kept, destination)) {
            Some(Ok(())) => {
                let moved_in = node_now_at(destination);
                // The replaced version stands under the kept copy's
                // name now. When the trash refuses it, the exchange is
                // undone, so no copy holds bytes its name does not
                // describe.
                if let Err(error) = discard_one(kept, destination) {
                    if !is_still_at(destination, &moved_in) {
                        // A program saved a file over the kept version. That
                        // one gets no other name, and the replaced version
                        // gets the one of a new copy at the next walk.
                        return Err(match set_aside_as(kept, destination, &rename) {
                            Ok(_) => error,
                            Err(aside) => KeepError::Io(format!("{error}; {aside}")),
                        });
                    }
                    return Err(match swap(kept, destination) {
                        Ok(()) => error,
                        Err(undo) => KeepError::Io(format!(
                            "{error}; {} now holds the version that was under the name, \
                             because the exchange could not be undone: {undo}",
                            kept.display()
                        )),
                    });
                }
            }
            Some(Err(error))
                if !matches!(
                    error.kind(),
                    io::ErrorKind::Unsupported | io::ErrorKind::NotFound
                ) =>
            {
                return Err(KeepError::Io(format!(
                    "cannot exchange {} and {}: {error}",
                    kept.display(),
                    destination.display()
                )));
            }
            // No exchange on this volume, or a file that left since the
            // question was asked.
            _ => {
                if let Err(error) = fs::symlink_metadata(kept) {
                    return Err(KeepError::Io(format!(
                        "cannot move {} to {}: {error}",
                        kept.display(),
                        destination.display()
                    )));
                }
                let set_aside = if replaces_a_version {
                    set_aside(destination, &rename)?
                } else {
                    None
                };
                move_onto_the_name(kept, destination, set_aside.as_deref(), &rename)?;
                let moved_in = node_now_at(destination);
                if let Some(aside) = &set_aside
                    && let Err(error) = discard_one(aside, destination)
                {
                    // A program saved a file over the kept version. Then
                    // nothing moves back, and the replaced version waits
                    // aside until the next walk makes it a copy.
                    if !is_still_at(destination, &moved_in) {
                        return Err(error);
                    }
                    // Both versions get their names back. One that cannot
                    // waits aside, and the next walk gives it one.
                    let undone =
                        rename(destination, kept).and_then(|()| rename(aside, destination));
                    return Err(match undone {
                        Ok(()) => error,
                        Err(undo) => KeepError::Io(format!(
                            "{error}; the renames could not be undone: {undo}"
                        )),
                    });
                }
            }
        }
    }
    for version in conflict
        .versions
        .iter()
        .filter(|version| *version != kept && *version != destination)
    {
        discard_one(version, version)?;
    }
    Ok(())
}

/// Whether the file at `path` is the one that `before` found there. It stays
/// the same one after a write into it, and is another one after a save that
/// puts a new file in its place. A look that failed is no proof.
fn is_still_at(path: &Path, before: &io::Result<Option<NodeId>>) -> bool {
    match (before, node_now_at(path)) {
        (Ok(before), Ok(now)) => *before == now,
        _ => false,
    }
}

/// Moves the file under the name aside for a volume with no exchange.
/// `None` when it is gone already.
fn set_aside(
    destination: &Path,
    rename: impl Fn(&Path, &Path) -> io::Result<()>,
) -> Result<Option<PathBuf>, KeepError> {
    set_aside_as(destination, destination, rename)
}

/// [`set_aside`] for a version of `destination` that is at `from`.
fn set_aside_as(
    from: &Path,
    destination: &Path,
    rename: impl Fn(&Path, &Path) -> io::Result<()>,
) -> Result<Option<PathBuf>, KeepError> {
    let millis = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map(|age| age.as_millis())
        .unwrap_or(0);
    let aside = aside_path(
        destination,
        &format!("keep-{}-{millis}", std::process::id()),
    );
    // A scan leaves the empty name alone only while a set-aside name
    // carries it, and puts the file back only to that name.
    let carries_the_name = aside
        .file_name()
        .and_then(|name| name.to_str())
        .and_then(set_aside_original_name)
        .is_some_and(|original| original.is_some());
    if !carries_the_name {
        return Err(KeepError::Io(format!(
            "cannot set {} aside: its name is too long for a temporary name that holds it, \
             and this volume cannot exchange two files",
            destination.display()
        )));
    }
    match rename(from, &aside) {
        Ok(()) => Ok(Some(aside)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(KeepError::Io(format!(
            "cannot set {} aside: {error}",
            from.display()
        ))),
    }
}

/// Moves the kept copy onto the name. On a failure the version set
/// aside goes back to the name; when even that fails, the next walk
/// puts it back. A walk that ran in the meantime may have put it back
/// already.
fn move_onto_the_name(
    kept: &Path,
    destination: &Path,
    set_aside: Option<&Path>,
    rename: impl Fn(&Path, &Path) -> io::Result<()>,
) -> Result<(), KeepError> {
    let Err(error) = rename(kept, destination) else {
        return Ok(());
    };
    let moved = format!(
        "cannot move {} to {}: {error}",
        kept.display(),
        destination.display()
    );
    let Some(aside) = set_aside else {
        return Err(KeepError::Io(moved));
    };
    Err(match rename(aside, destination) {
        Ok(()) => KeepError::Io(moved),
        Err(back) if back.kind() == io::ErrorKind::NotFound => KeepError::Io(moved),
        Err(back) => KeepError::Io(format!(
            "{moved}; the version under the name waits at {} until the next scan \
                 puts it back: {back}",
            aside.display()
        )),
    })
}

/// What a `conflict` decision asks.
#[derive(Clone, Debug, PartialEq)]
pub struct ConflictQuestion {
    pub question: String,
    pub options: Vec<DecisionOption>,
    pub evidence: serde_json::Value,
}

/// The device in the name of the conflict copy `path`. `None` for any other file.
fn device_of(path: &Path) -> Option<String> {
    parse_conflict_copy_name(&file_name(path)).map(|name| name.device_id)
}

/// What the evidence of a question says of one version.
fn as_evidence(version: &Path) -> serde_json::Value {
    let metadata = fs::metadata(version).ok();
    serde_json::json!({
        "file": file_name(version),
        "device": device_of(version),
        "sizeBytes": metadata.as_ref().map(fs::Metadata::len),
        "modifiedAtMs": metadata
            .and_then(|metadata| metadata.modified().ok())
            .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|age| age.as_millis() as u64),
    })
}

/// The path of the file that `original` names, in the capitals that it has here. While no file
/// has the name, as when Vapor took one aside and the next one is on its way, it is the one that
/// the open question `asked` saw last.
fn name_here(original: &Path, asked: Option<&crate::state_db::DecisionRecord>) -> PathBuf {
    let is_away = || fs::symlink_metadata(original).is_err();
    crate::name_collision::colliding_local_path(original)
        .or_else(|| last_name(original, asked).filter(|_| is_away()))
        .unwrap_or_else(|| original.to_path_buf())
}

/// The path with other capitals than `original` that the question `asked` has as the one of its
/// file.
fn last_name(original: &Path, asked: Option<&crate::state_db::DecisionRecord>) -> Option<PathBuf> {
    let name = asked?.evidence["name"].as_str()?;
    Some(original.with_file_name(name))
}

/// The paths that a question about `original` with this `evidence` covers: that one in each
/// spelling that the file has here and that a copy has in its own name. Nobody asks about one of
/// them at the same time.
pub fn paths_covered(original: &Path, evidence: &serde_json::Value) -> Vec<PathBuf> {
    use crate::name_collision::{colliding_local_path, folded_path};
    let folded = folded_path(original);
    let versions = evidence["versions"].as_array().into_iter().flatten();
    let copies = versions.filter_map(|version| version["file"].as_str());
    copies
        .filter_map(|file| original_path(&original.with_file_name(file)))
        // The file itself can be a copy of another one, which has its own question.
        .filter(|of_the_copy| folded_path(of_the_copy) == folded)
        .chain(colliding_local_path(original))
        .chain([original.to_path_buf()])
        .collect()
}

/// Whether the open question `asked` saw the file at `path`: under this name, or under one that
/// the disk takes for it, with the same size and the same time, which a rename keeps. A question
/// of `1.0.0-alpha.2` about two different files has one answer for all that it lists, so it is no
/// evidence.
fn saw(asked: &crate::state_db::DecisionRecord, path: &Path) -> bool {
    let now = as_evidence(path);
    let is_it = |seen: &serde_json::Value| {
        let has_the_same = |key: &str| !now[key].is_null() && seen[key] == now[key];
        let was_under = |name: &str| {
            let before = crate::name_collision::colliding_local_path(&path.with_file_name(name));
            before.as_deref() == Some(path)
        };
        has_the_same("file")
            || (has_the_same("sizeBytes")
                && has_the_same("modifiedAtMs")
                && seen["file"].as_str().is_some_and(was_under))
    };
    (asked.evidence["versions"].as_array())
        .is_some_and(|seen| seen.len() == asked.options.len() && seen.iter().any(is_it))
}

/// The question for `conflict`. One option per version that can be
/// kept, keyed by its file name. `this_device` is the local
/// `deviceId`, so a label can say "this device's edit";
/// `trash_enabled` says where the other versions go.
pub fn question(conflict: &Conflict, this_device: &str, trash_enabled: bool) -> ConflictQuestion {
    let versions = conflict.versions.iter().map(|version| as_evidence(version));
    let mut evidence = serde_json::json!({ "versions": versions.collect::<Vec<_>>() });
    if conflict.here != conflict.original {
        evidence["name"] = file_name(&conflict.here).into();
    }
    let is_older = |device: Option<&str>| device == Some(constants::conflict::OLDER_VERSION);
    // Any device can have made the newer version, so its age is what is true on each of
    // them. With a third version the two words say too little.
    let are_newer_and_older = conflict.under_the_name().is_some()
        && conflict.versions.len() == 2
        && (conflict.versions.iter()).any(|version| is_older(device_of(version).as_deref()));
    let options = conflict
        .versions
        .iter()
        .map(|version| DecisionOption {
            key: file_name(version),
            label: match device_of(version) {
                None if are_newer_and_older => "Keep the Newer Version".to_string(),
                None => "Keep the Cloud's Version".to_string(),
                device if is_older(device.as_deref()) => match are_newer_and_older {
                    true => "Keep the Older Version".to_string(),
                    false => format!("Keep Only {}", file_name(version)),
                },
                Some(device) if device == this_device => "Keep This Device's Version".to_string(),
                Some(device) if device == constants::conflict::REPLACED_VERSION => {
                    "Keep the Replaced Version".to_string()
                }
                Some(device) => format!("Keep the Version from {device}"),
            },
        })
        .collect();
    let original = conflict.here.display();
    let total = conflict.versions.len();
    let others = if trash_enabled {
        "The others go to the trash."
    } else {
        "The others are deleted (the trash is turned off)."
    };
    let question = match (conflict.under_the_name(), conflict.versions.as_slice()) {
        (Some(_), _) => format!(
            "{original} was changed in more than one place before the changes synced, so Vapor \
             kept all {total} versions. Which one stays? {others}"
        ),
        (None, [only]) => format!(
            "{original} is gone, but its conflict copy {} is still here. Keep it under the name?",
            file_name(only)
        ),
        (None, _) => format!(
            "{original} is gone, and Vapor kept {total} conflicting versions of it. Which one \
             takes the name? {others}"
        ),
    };
    ConflictQuestion {
        question,
        options,
        evidence,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    const MINE: &str = "report~conflict-this-mac-1750000000123.md";
    const THEIRS: &str = "report~conflict-other-mac-1750000000456.md";

    /// `report.md` plus one copy per name in `copies`, each holding its
    /// own name as content.
    fn seed(root: &Path, copies: &[&str]) -> PathBuf {
        let original = root.join("docs").join("report.md");
        fs::create_dir_all(original.parent().expect("parent")).expect("dirs");
        fs::write(&original, b"report.md").expect("seed original");
        for copy in copies {
            fs::write(original.with_file_name(copy), copy.as_bytes()).expect("seed copy");
        }
        original
    }

    /// Moves each discarded version into `bin` under the name it is
    /// recorded as, as the trash records it.
    fn trash_into(bin: &Path) -> impl FnMut(&Path, &Path) -> io::Result<()> + '_ {
        move |path: &Path, recorded: &Path| {
            fs::create_dir_all(bin)?;
            fs::rename(path, bin.join(recorded.file_name().expect("name")))
        }
    }

    fn names(paths: &[PathBuf]) -> Vec<String> {
        paths.iter().map(|path| file_name(path)).collect()
    }

    #[test]
    fn a_set_aside_name_gives_the_original_name_back() {
        let original = Path::new("/sync/notes/Plan 2026.md");
        let aside = aside_path(original, "mac-1750000000000-7");
        let name = aside.file_name().unwrap().to_str().unwrap();
        assert!(name.starts_with(constants::provider::TEMP_FILE_PREFIX));
        assert_eq!(aside.parent(), original.parent());
        assert_eq!(set_aside_original_name(name), Some(Some("Plan 2026.md")));

        // A name too long to carry keeps the short temp name.
        let long = "x".repeat(250);
        let aside = aside_path(&Path::new("/sync").join(&long), "mac-1750000000000-7");
        let name = aside.file_name().unwrap().to_str().unwrap();
        assert!(name.len() <= MAX_FILE_NAME_BYTES);
        assert_eq!(set_aside_original_name(name), Some(None));

        assert_eq!(set_aside_original_name(".vapor-tmp-mac-1"), None);
        assert_eq!(set_aside_original_name("notes.md"), None);
    }

    #[test]
    fn every_copy_of_a_file_belongs_to_one_conflict() {
        let temp = TempDir::new().expect("temp");
        let original = seed(
            temp.path(),
            &[THEIRS, MINE, "notes~conflict-x-1750000000999.md"],
        );

        let conflict = Conflict::find(&original, &SecondFiles::default(), None)
            .expect("listable")
            .expect("a conflict");
        assert_eq!(names(&conflict.versions), vec!["report.md", MINE, THEIRS]);
        assert!(
            Conflict::find(
                &original.with_file_name("plain.md"),
                &SecondFiles::default(),
                None
            )
            .expect("listable")
            .is_none()
        );

        fs::remove_file(original.with_file_name(MINE)).expect("resolve by hand");
        fs::remove_file(original.with_file_name(THEIRS)).expect("resolve by hand");
        assert!(
            Conflict::find(&original, &SecondFiles::default(), None)
                .expect("listable")
                .is_none(),
            "no copy, no conflict"
        );
    }

    #[test]
    fn the_question_offers_every_version_and_says_whose_edit_each_holds() {
        let temp = TempDir::new().expect("temp");
        let original = seed(temp.path(), &[MINE, THEIRS]);
        let conflict = Conflict::find(&original, &SecondFiles::default(), None)
            .expect("listable")
            .expect("a conflict");

        let asked = question(&conflict, "this-mac", true);
        assert!(
            asked.question.contains("all 3 versions"),
            "{}",
            asked.question
        );
        assert!(
            asked.question.contains("go to the trash"),
            "{}",
            asked.question
        );
        let options: Vec<_> = asked
            .options
            .iter()
            .map(|option| (option.key.as_str(), option.label.as_str()))
            .collect();
        assert_eq!(
            options,
            vec![
                ("report.md", "Keep the Cloud's Version"),
                (MINE, "Keep This Device's Version"),
                (THEIRS, "Keep the Version from other-mac"),
            ]
        );
        let versions = asked.evidence["versions"].as_array().expect("versions");
        assert_eq!(versions[0]["device"], serde_json::Value::Null);
        assert_eq!(versions[1]["device"], "this-mac");
        assert_eq!(versions[2]["sizeBytes"], THEIRS.len() as u64);
    }

    /// Any device can have made the newer version, so "the version of the cloud" would name
    /// the wrong one.
    #[test]
    fn with_an_older_version_next_to_it_the_file_is_the_newer_one() {
        const OLDER: &str = "report~conflict-older-1750000000123.md";
        let temp = TempDir::new().expect("temp");
        let original = seed(temp.path(), &[OLDER]);
        let copy = original.with_file_name(OLDER);
        give_an_older_version_its_time(&copy, &copy);
        let conflict = Conflict::find(&original, &SecondFiles::default(), None).expect("listable");
        let asked = question(&conflict.expect("a conflict"), "this-mac", true);
        let options = asked.options.iter();
        let options: Vec<_> = options
            .map(|one| (one.key.as_str(), one.label.as_str()))
            .collect();
        assert_eq!(
            options,
            [
                ("report.md", "Keep the Newer Version"),
                (OLDER, "Keep the Older Version"),
            ]
        );
        // On another device each other file has the time of its download.
        let versions = &asked.evidence["versions"];
        assert_eq!(versions[1]["modifiedAtMs"], 1_750_000_000_123u64);
        assert!(versions[0]["modifiedAtMs"].as_u64() > versions[1]["modifiedAtMs"].as_u64());

        // Later two devices edited the file at one time.
        fs::write(original.with_file_name(MINE), "mine").expect("write");
        let conflict = Conflict::find(&original, &SecondFiles::default(), None).expect("listable");
        let asked = question(&conflict.expect("a conflict"), "this-mac", true);
        let labels: Vec<_> = (asked.options.iter())
            .map(|one| one.label.as_str())
            .collect();
        assert!(labels.contains(&"Keep the Cloud's Version"), "{labels:?}");
        assert!(
            labels.contains(&format!("Keep Only {OLDER}").as_str()),
            "{labels:?}"
        );
    }

    #[test]
    fn keeping_a_copy_moves_it_under_the_name_and_trashes_the_rest() {
        let temp = TempDir::new().expect("temp");
        let original = seed(temp.path(), &[MINE, THEIRS]);
        let bin = temp.path().join("bin");
        let conflict = Conflict::find(&original, &SecondFiles::default(), None)
            .expect("listable")
            .expect("a conflict");

        keep(&conflict, THEIRS, trash_into(&bin)).expect("keep");

        assert_eq!(fs::read(&original).expect("read"), THEIRS.as_bytes());
        assert!(
            Conflict::find(&original, &SecondFiles::default(), None)
                .expect("listable")
                .is_none()
        );
        let mut trashed: Vec<_> = fs::read_dir(&bin)
            .expect("bin")
            .flatten()
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .collect();
        trashed.sort();
        assert_eq!(trashed, vec!["report.md", MINE]);
    }

    /// An exchange for the tests that works on every volume.
    fn exchange(a: &Path, b: &Path) -> io::Result<()> {
        let between = a.with_file_name("exchange-in-progress");
        fs::rename(a, &between)?;
        fs::rename(b, a)?;
        fs::rename(&between, b)
    }

    fn no_exchange(_: &Path, _: &Path) -> io::Result<()> {
        Err(io::Error::from(io::ErrorKind::Unsupported))
    }

    fn no_clobber(from: &Path, to: &Path) -> io::Result<()> {
        vapor_platform::fs_ops::atomic_noclobber_rename(from, to)
    }

    type Swap = fn(&Path, &Path) -> io::Result<()>;
    const BOTH_VOLUMES: [(&str, Swap); 2] =
        [("an exchange", exchange), ("no exchange", no_exchange)];

    fn names_in(folder: &Path) -> Vec<String> {
        let mut names: Vec<_> = fs::read_dir(folder)
            .expect("folder")
            .flatten()
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }

    #[test]
    fn the_replaced_version_goes_to_the_trash_under_its_name_once_the_kept_one_holds_it() {
        for (volume, swap) in BOTH_VOLUMES {
            let temp = TempDir::new().expect("temp");
            let original = seed(temp.path(), &[MINE, THEIRS]);
            let folder = original.parent().expect("folder").to_path_buf();
            let bin = temp.path().join("bin");
            let conflict = Conflict::find(&original, &SecondFiles::default(), None)
                .expect("listable")
                .expect("a conflict");
            let mut into_the_bin = trash_into(&bin);

            keep_with(&conflict, THEIRS, swap, no_clobber, |path, recorded| {
                assert_eq!(
                    fs::read(&original).expect("the name is never empty"),
                    THEIRS.as_bytes(),
                    "{volume}: the kept version holds the name before anything goes"
                );
                into_the_bin(path, recorded)
            })
            .expect("keep");

            assert_eq!(names_in(&folder), vec!["report.md"], "{volume}");
            assert_eq!(names_in(&bin), vec!["report.md", MINE], "{volume}");
            assert_eq!(
                fs::read(bin.join("report.md")).expect("trashed"),
                b"report.md",
                "{volume}: the trash names the replaced version as it was"
            );
        }
    }

    #[test]
    fn a_kept_copy_that_is_gone_leaves_the_file_under_the_name_in_place() {
        for (volume, swap) in BOTH_VOLUMES {
            let temp = TempDir::new().expect("temp");
            let original = seed(temp.path(), &[MINE, THEIRS]);
            let folder = original.parent().expect("folder").to_path_buf();
            let conflict = Conflict::find(&original, &SecondFiles::default(), None)
                .expect("listable")
                .expect("a conflict");
            fs::remove_file(original.with_file_name(THEIRS)).expect("the copy leaves");

            let refused = keep_with(
                &conflict,
                THEIRS,
                swap,
                |from: &Path, _: &Path| -> io::Result<()> {
                    panic!("{volume}: nothing moves, {} included", from.display())
                },
                |_, _| panic!("nothing is discarded"),
            );

            assert!(
                matches!(refused, Err(KeepError::Io(_))),
                "{volume}: {refused:?}"
            );
            assert_eq!(fs::read(&original).expect("read"), b"report.md", "{volume}");
            assert_eq!(names_in(&folder), vec!["report.md", MINE], "{volume}");
        }
    }

    #[test]
    fn a_kept_copy_that_cannot_take_the_name_gives_it_back_to_the_file_that_had_it() {
        let temp = TempDir::new().expect("temp");
        let original = seed(temp.path(), &[MINE, THEIRS]);
        let folder = original.parent().expect("folder").to_path_buf();
        let kept = original.with_file_name(THEIRS);
        let conflict = Conflict::find(&original, &SecondFiles::default(), None)
            .expect("listable")
            .expect("a conflict");

        let refused = keep_with(
            &conflict,
            THEIRS,
            no_exchange,
            |from: &Path, to: &Path| {
                if from == kept {
                    return Err(io::Error::from(io::ErrorKind::PermissionDenied));
                }
                no_clobber(from, to)
            },
            |_, _| panic!("nothing is discarded"),
        );

        assert!(matches!(refused, Err(KeepError::Io(_))), "{refused:?}");
        assert_eq!(fs::read(&original).expect("read"), b"report.md");
        assert_eq!(names_in(&folder), vec!["report.md", THEIRS, MINE]);
    }

    #[test]
    fn a_name_too_long_to_wait_aside_stops_the_answer_on_a_volume_with_no_exchange() {
        let temp = TempDir::new().expect("temp");
        let folder = temp.path().join("docs");
        fs::create_dir_all(&folder).expect("folder");
        let stem = "a".repeat(217);
        let original = folder.join(format!("{stem}.md"));
        let theirs = folder.join(format!("{stem}~conflict-other-mac-1750000000456.md"));
        fs::write(&original, b"mine").expect("seed");
        fs::write(&theirs, b"theirs").expect("seed");
        let conflict = Conflict::find(&original, &SecondFiles::default(), None)
            .expect("listable")
            .expect("a conflict");
        let kept = theirs
            .file_name()
            .and_then(|name| name.to_str())
            .expect("name");

        let refused = keep_with(
            &conflict,
            kept,
            no_exchange,
            |from: &Path, _: &Path| -> io::Result<()> {
                panic!("nothing moves, {} included", from.display())
            },
            |_, _| panic!("nothing is discarded"),
        );

        assert!(matches!(refused, Err(KeepError::Io(_))), "{refused:?}");
        assert_eq!(fs::read(&original).expect("read"), b"mine");
        assert_eq!(fs::read(&theirs).expect("read"), b"theirs");

        let bin = temp.path().join("bin");
        keep_with(&conflict, kept, exchange, no_clobber, trash_into(&bin))
            .expect("an exchange needs no temporary name");
        assert_eq!(fs::read(&original).expect("read"), b"theirs");
    }

    #[test]
    fn a_trash_that_refuses_the_replaced_version_leaves_no_copy_with_a_false_label() {
        let refuse = |_: &Path, _: &Path| -> io::Result<()> {
            Err(io::Error::from(io::ErrorKind::PermissionDenied))
        };

        // With an exchange, the exchange is undone.
        let temp = TempDir::new().expect("temp");
        let original = seed(temp.path(), &[THEIRS]);
        let conflict = Conflict::find(&original, &SecondFiles::default(), None)
            .expect("listable")
            .expect("a conflict");
        let refused = keep_with(&conflict, THEIRS, exchange, no_clobber, refuse);
        assert!(matches!(refused, Err(KeepError::Io(_))), "{refused:?}");
        assert_eq!(fs::read(&original).expect("read"), b"report.md");
        assert_eq!(
            fs::read(original.with_file_name(THEIRS)).expect("read"),
            THEIRS.as_bytes()
        );

        // With no exchange, both renames are undone.
        let temp = TempDir::new().expect("temp");
        let original = seed(temp.path(), &[THEIRS]);
        let folder = original.parent().expect("folder").to_path_buf();
        let conflict = Conflict::find(&original, &SecondFiles::default(), None)
            .expect("listable")
            .expect("a conflict");
        let refused = keep_with(&conflict, THEIRS, no_exchange, no_clobber, refuse);
        assert!(matches!(refused, Err(KeepError::Io(_))), "{refused:?}");
        assert_eq!(names_in(&folder), ["report.md", THEIRS]);
        assert_eq!(fs::read(&original).expect("read"), b"report.md");
        assert_eq!(
            fs::read(original.with_file_name(THEIRS)).expect("read"),
            THEIRS.as_bytes()
        );

        // A file that takes the name in that moment keeps it, and the
        // replaced version waits under a name that the next walk reads.
        let conflict = Conflict::find(&original, &SecondFiles::default(), None)
            .expect("listable")
            .expect("a conflict");
        let saves = std::cell::Cell::new(0);
        let a_save_comes = |from: &Path, to: &Path| {
            no_clobber(from, to)?;
            saves.set(saves.get() + 1);
            if saves.get() == 3 {
                fs::write(from, b"a later save")?;
            }
            Ok(())
        };
        let refused = keep_with(&conflict, THEIRS, no_exchange, a_save_comes, refuse);
        assert!(matches!(refused, Err(KeepError::Io(_))), "{refused:?}");
        assert_eq!(fs::read(&original).expect("read"), b"a later save");
        let names = names_in(&folder);
        let [aside] = names
            .iter()
            .filter(|name| set_aside_original_name(name) == Some(Some("report.md")))
            .collect::<Vec<_>>()[..]
        else {
            panic!("one file set aside, got {names:?}");
        };
        assert_eq!(fs::read(folder.join(aside)).expect("read"), b"report.md");
    }

    /// A share of a Mac exchanges no two files and has no rename that refuses
    /// a taken name.
    #[cfg(target_os = "macos")]
    #[test]
    fn an_answer_on_a_share_keeps_each_version() {
        vapor_platform::fs_ops::a_share::pretend();
        for kept in ["report.md", THEIRS] {
            let temp = TempDir::new().expect("temp");
            let original = seed(temp.path(), &[THEIRS]);
            let conflict = Conflict::find(&original, &SecondFiles::default(), None)
                .expect("listable")
                .expect("a conflict");

            let bin = temp.path().join("bin");
            keep(&conflict, kept, trash_into(&bin)).expect("an answer");

            let folder = original.parent().expect("folder");
            assert_eq!(names_in(folder), ["report.md"], "{kept}");
            assert_eq!(fs::read(&original).expect("read"), kept.as_bytes());
            assert_eq!(names_in(&bin).len(), 1, "{kept}");
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn an_answer_on_a_share_that_the_trash_stops_is_undone() {
        vapor_platform::fs_ops::a_share::pretend();
        let temp = TempDir::new().expect("temp");
        let original = seed(temp.path(), &[THEIRS]);
        let conflict = Conflict::find(&original, &SecondFiles::default(), None)
            .expect("listable")
            .expect("a conflict");

        let refused = keep(&conflict, THEIRS, |_, _| {
            Err(io::Error::from(io::ErrorKind::PermissionDenied))
        });

        assert!(matches!(refused, Err(KeepError::Io(_))), "{refused:?}");
        let folder = original.parent().expect("folder");
        assert_eq!(names_in(folder), ["report.md", THEIRS]);
        for name in ["report.md", THEIRS] {
            assert_eq!(
                fs::read(folder.join(name)).expect("read"),
                name.as_bytes(),
                "each version has its own name back"
            );
        }
    }

    /// The trash can take long to refuse a file, and the name of the kept
    /// version is free all that time.
    #[cfg(target_os = "macos")]
    #[test]
    fn an_undo_on_a_share_replaces_no_file_of_another_device() {
        use vapor_platform::fs_ops::a_share;
        a_share::pretend();
        let temp = TempDir::new().expect("temp");
        let original = seed(temp.path(), &[THEIRS]);
        let folder = original.parent().expect("folder");
        let conflict = Conflict::find(&original, &SecondFiles::default(), None)
            .expect("listable")
            .expect("a conflict");

        let refused = keep(&conflict, THEIRS, |_, _| {
            a_share::another_device_saves(&folder.join(THEIRS), b"another file");
            Err(io::Error::from(io::ErrorKind::PermissionDenied))
        });

        assert!(matches!(refused, Err(KeepError::Io(_))), "{refused:?}");
        assert_eq!(fs::read(&original).expect("read"), THEIRS.as_bytes());
        assert_eq!(
            fs::read(folder.join(THEIRS)).expect("read"),
            b"another file"
        );
        let names = names_in(folder);
        let aside = names
            .iter()
            .find(|name| set_aside_original_name(name) == Some(Some("report.md")))
            .expect("the next walk finds the replaced version");
        assert_eq!(fs::read(folder.join(aside)).expect("read"), b"report.md");
        assert_eq!(names.len(), 3, "{names:?}");
    }

    /// The trash can take long to refuse a file, and another device saves over
    /// the kept version in that time. This device still sees the old one.
    #[cfg(target_os = "macos")]
    #[test]
    fn an_undo_on_a_share_moves_no_file_of_another_device() {
        use vapor_platform::fs_ops::a_share;
        a_share::pretend();
        let temp = TempDir::new().expect("temp");
        let original = seed(temp.path(), &[THEIRS]);
        let folder = original.parent().expect("folder");
        let conflict = Conflict::find(&original, &SecondFiles::default(), None)
            .expect("listable")
            .expect("a conflict");

        let refused = keep(&conflict, THEIRS, |_, _| {
            a_share::another_device_saves(&original, b"another file");
            Err(io::Error::from(io::ErrorKind::PermissionDenied))
        });

        assert!(matches!(refused, Err(KeepError::Io(_))), "{refused:?}");
        assert_eq!(fs::read(&original).expect("read"), b"another file");
        assert!(!folder.join(THEIRS).exists(), "{:?}", names_in(folder));
        assert!(waits_aside(&original), "the next walk makes it a copy");
    }

    /// The user removed the file under the name, and another device can save
    /// one there of which this device has no word yet.
    #[cfg(target_os = "macos")]
    #[test]
    fn an_answer_on_a_share_takes_a_free_name_and_no_other() {
        use vapor_platform::fs_ops::a_share;
        a_share::pretend();
        for is_taken in [false, true] {
            let temp = TempDir::new().expect("temp");
            let original = seed(temp.path(), &[THEIRS]);
            let folder = original.parent().expect("folder");
            fs::remove_file(&original).expect("the user removed it");
            let conflict = Conflict::find(&original, &SecondFiles::default(), None)
                .expect("listable")
                .expect("a conflict");
            if is_taken {
                a_share::another_device_saves(&original, b"another file");
            }

            let answer = keep(&conflict, THEIRS, |_, _| panic!("nothing is discarded"));

            if is_taken {
                assert!(matches!(answer, Err(KeepError::Io(_))), "{answer:?}");
                assert_eq!(names_in(folder), ["report.md", THEIRS]);
                assert_eq!(fs::read(&original).expect("read"), b"another file");
            } else {
                answer.expect("the name is free");
                assert_eq!(names_in(folder), ["report.md"]);
                assert_eq!(fs::read(&original).expect("read"), THEIRS.as_bytes());
            }
        }
    }

    /// The temp name of a file with a very long name holds no part of it.
    #[test]
    fn a_file_with_a_long_name_that_waits_aside_is_found() {
        let temp = TempDir::new().expect("temp");
        let long = temp.path().join(format!("{}.md", "n".repeat(250)));
        let short = temp.path().join("report.md");
        assert!(!waits_aside(&long) && !waits_aside(&short));

        fs::write(aside_path(&short, "one-1"), b"aside").expect("a file aside");
        assert!(waits_aside(&short) && !waits_aside(&long));
        fs::write(aside_path(&long, "one-2"), b"aside").expect("a file aside");
        assert!(waits_aside(&long));
    }

    /// The kept version is under the name, a program saves a new file over
    /// it, and only then the trash refuses the replaced version.
    #[cfg(unix)]
    #[test]
    fn a_save_over_the_kept_version_never_gets_the_name_of_that_version() {
        for with_an_exchange in [true, false] {
            let temp = TempDir::new().expect("temp");
            let original = seed(temp.path(), &[THEIRS]);
            let folder = original.parent().expect("folder").to_path_buf();
            let conflict = Conflict::find(&original, &SecondFiles::default(), None)
                .expect("listable")
                .expect("a conflict");
            let refuse_after_a_save = |_: &Path, _: &Path| -> io::Result<()> {
                let new = folder.join("new");
                fs::write(&new, b"saved")?;
                fs::rename(&new, &original)?;
                Err(io::Error::from(io::ErrorKind::PermissionDenied))
            };

            let refused = if with_an_exchange {
                keep_with(&conflict, THEIRS, exchange, no_clobber, refuse_after_a_save)
            } else {
                keep_with(
                    &conflict,
                    THEIRS,
                    no_exchange,
                    no_clobber,
                    refuse_after_a_save,
                )
            };

            assert!(matches!(refused, Err(KeepError::Io(_))), "{refused:?}");
            assert_eq!(fs::read(&original).expect("read"), b"saved");
            assert!(
                !folder.join(THEIRS).exists(),
                "an exchange: {with_an_exchange}"
            );
            assert!(waits_aside(&original), "the next walk makes it a copy");
            let names = names_in(&folder);
            assert_eq!(names.len(), 2, "{names:?}");
            let aside = names
                .iter()
                .find(|name| set_aside_original_name(name).is_some())
                .expect("the replaced version");
            assert_eq!(fs::read(folder.join(aside)).expect("read"), b"report.md");
        }
    }

    /// A volume with no exchange of two files, such as an exFAT card, and
    /// a program that has a version open. It writes into it after the last
    /// look, right before the replaced version goes to the trash.
    #[test]
    fn with_no_exchange_a_later_save_into_either_version_stays() {
        use crate::trash::{Disposition, LocalTrash, Takes, TrashSettings, size_and_time};
        use std::io::Write as _;
        for into_the_kept_one in [true, false] {
            let temp = TempDir::new().expect("temp");
            let original = seed(temp.path(), &[THEIRS]);
            let folder = original.parent().expect("folder").to_path_buf();
            let conflict = Conflict::find(&original, &SecondFiles::default(), None)
                .expect("listable")
                .expect("a conflict");
            let replaced = size_and_time(&original).expect("the replaced version");
            let trash = LocalTrash::new(
                "default",
                temp.path().join("trash"),
                TrashSettings::default(),
                std::sync::Arc::new(vapor_platform::InMemoryTrashBin::unsupported()),
            );
            let open = if into_the_kept_one {
                original.with_file_name(THEIRS)
            } else {
                original.clone()
            };
            let mut program = fs::File::options()
                .append(true)
                .open(open)
                .expect("a program has it open");

            let answer = keep_with(
                &conflict,
                THEIRS,
                no_exchange,
                no_clobber,
                |path, recorded| {
                    program.write_all(b", a later save").expect("it saves");
                    match trash.discard_recorded_as(
                        path,
                        recorded,
                        Takes::TheJudged(replaced),
                        "conflict",
                        SystemTime::UNIX_EPOCH,
                        &|| true,
                    )? {
                        Disposition::Kept { .. } => Err(io::Error::other("a program saved it")),
                        _ => Ok(()),
                    }
                },
            );
            drop(program);

            let body = |path: &Path| fs::read_to_string(path).expect("a version");
            if into_the_kept_one {
                // The save has the name, and the trash has the other one.
                answer.expect("the replaced version is as it was");
                assert_eq!(body(&original), format!("{THEIRS}, a later save"));
                assert_eq!(names_in(&folder), ["report.md"]);
                assert_eq!(trash.list().len(), 1);
            } else {
                // Both versions are back, and the trash has nothing.
                assert!(matches!(answer, Err(KeepError::Io(_))), "{answer:?}");
                assert_eq!(names_in(&folder), ["report.md", THEIRS]);
                assert_eq!(body(&original), "report.md, a later save");
                assert_eq!(body(&original.with_file_name(THEIRS)), THEIRS);
                assert!(trash.list().is_empty());
            }
        }
    }

    #[test]
    fn keeping_the_file_under_the_name_trashes_every_copy() {
        let temp = TempDir::new().expect("temp");
        let original = seed(temp.path(), &[MINE, THEIRS]);
        let bin = temp.path().join("bin");
        let conflict = Conflict::find(&original, &SecondFiles::default(), None)
            .expect("listable")
            .expect("a conflict");

        keep(&conflict, "report.md", trash_into(&bin)).expect("keep");

        assert_eq!(fs::read(&original).expect("read"), b"report.md");
        assert_eq!(fs::read_dir(&bin).expect("bin").count(), 2);
    }

    #[test]
    fn an_answer_never_reaches_a_file_outside_the_conflict() {
        let temp = TempDir::new().expect("temp");
        let original = seed(temp.path(), &[MINE]);
        let bystander = original.with_file_name("precious.md");
        fs::write(&bystander, b"do not touch").expect("seed");
        let conflict = Conflict::find(&original, &SecondFiles::default(), None)
            .expect("listable")
            .expect("a conflict");

        let refused = keep(&conflict, "precious.md", |_, _| {
            panic!("nothing is discarded")
        });
        assert!(
            matches!(refused, Err(KeepError::NotAVersion(_))),
            "{refused:?}"
        );
        assert!(bystander.exists());
        assert!(original.with_file_name(MINE).exists());
    }

    #[test]
    fn a_lone_copy_of_a_deleted_file_is_offered_the_name() {
        let temp = TempDir::new().expect("temp");
        let original = seed(temp.path(), &[THEIRS]);
        fs::remove_file(&original).expect("delete the original");
        let conflict = Conflict::find(&original, &SecondFiles::default(), None)
            .expect("listable")
            .expect("a conflict");

        let asked = question(&conflict, "this-mac", true);
        assert!(asked.question.contains("is gone"), "{}", asked.question);
        assert_eq!(asked.options.len(), 1);
        keep(&conflict, THEIRS, |_, _| panic!("nothing else to discard")).expect("keep");
        assert_eq!(fs::read(&original).expect("read"), THEIRS.as_bytes());
    }

    #[test]
    fn a_copy_next_to_a_folder_is_not_a_conflict() {
        let temp = TempDir::new().expect("temp");
        let folder = temp.path().join("report.md");
        fs::create_dir_all(&folder).expect("folder");
        fs::write(temp.path().join(MINE), b"file").expect("copy");
        assert!(
            Conflict::find(&folder, &SecondFiles::default(), None)
                .expect("listable")
                .is_none()
        );
    }

    #[test]
    fn a_file_that_appears_under_the_name_mid_answer_is_never_replaced() {
        let temp = TempDir::new().expect("temp");
        let original = seed(temp.path(), &[THEIRS]);
        fs::remove_file(&original).expect("the name is free when asked");
        let conflict = Conflict::find(&original, &SecondFiles::default(), None)
            .expect("listable")
            .expect("a conflict");
        fs::write(&original, b"a download that just landed").expect("lands");

        let refused = keep(&conflict, THEIRS, |_, _| panic!("nothing is discarded"));
        assert!(matches!(refused, Err(KeepError::Io(_))), "{refused:?}");
        assert_eq!(
            fs::read(&original).expect("read"),
            b"a download that just landed"
        );
        assert!(original.with_file_name(THEIRS).exists());
    }

    /// The copy stands for another file of the cloud, so no answer about versions can remove
    /// it. The names of the folder are asked about. Only the record of the copy says that.
    #[test]
    fn a_copy_that_stands_for_a_second_file_is_no_version() {
        let temp = TempDir::new().expect("temp");
        fs::write(temp.path().join("readme.md"), b"local readme").expect("seed");
        if !temp.path().join("README.MD").exists() {
            return; // a case-sensitive volume holds both names
        }
        let copy = "Readme~conflict-dev-1750000000123.md";
        fs::write(temp.path().join(copy), b"the cloud's other Readme").expect("seed");
        let original = temp.path().join("Readme.md");
        let mut state_db = crate::state_db::DurableStateDb::open_in_memory().expect("open");
        state_db
            .record_name_alias(
                "Readme.md",
                &temp.path().join(copy),
                "hash",
                SystemTime::UNIX_EPOCH,
            )
            .expect("the record");
        let second = SecondFiles::of(&state_db, Some(temp.path())).expect("the record");
        assert_eq!(
            Conflict::find(&original, &second, None).expect("listable"),
            None
        );

        let name = || "Readme.md".to_string();
        let bad = crate::folder_names::BadName::of_a_copy(temp.path(), copy.as_ref(), name());
        let bad = bad.expect("a second spelling");
        assert_eq!(bad.name, "Readme.md");
        assert_eq!(bad.next_to.as_deref(), Some("readme.md"));

        fs::remove_file(temp.path().join("readme.md")).expect("the other one goes");
        let alone = Conflict::find(&original, &second, None).expect("listable");
        assert_eq!(alone, None, "it is no version of a file that is gone");
        let bad = crate::folder_names::BadName::of_a_copy(temp.path(), copy.as_ref(), name());
        assert_eq!(bad, None);
    }

    /// The open question `asked` about `original`.
    fn as_open(asked: ConflictQuestion, original: &Path) -> crate::state_db::DecisionRecord {
        crate::state_db::DecisionRecord {
            id: 1,
            kind: constants::decision::KIND_CONFLICT.to_string(),
            scope: crate::state_db::DecisionScope::Path,
            path: Some(original.to_path_buf()),
            question: asked.question,
            options: asked.options,
            evidence: asked.evidence,
            created_at: SystemTime::UNIX_EPOCH,
            resolved_at: None,
            choice: None,
            applied_at: None,
        }
    }

    /// The file goes, and another one comes under its name in other capitals, before the question
    /// about them has its evidence. None gets the size and the time of that one under the old name.
    #[test]
    fn a_file_that_comes_in_other_capitals_during_the_look_is_no_version() {
        let temp = TempDir::new().expect("temp");
        let original = seed(temp.path(), &[MINE]);
        let other = original.with_file_name("REPORT.md");
        let comes = other.clone();
        AFTER_THE_LOOK_AT_A_CONFLICT.with(|hook| {
            *hook.borrow_mut() = Some(Box::new(move |here: &Path| {
                fs::remove_file(here).expect("it goes");
                fs::write(comes, b"a file of its own").expect("another file");
            }));
        });
        let second = SecondFiles::default();
        let look = || Conflict::with_its_question(None, &original, &second, None, "this-mac", true);
        let found = look();
        if !original.exists() {
            return; // a case-sensitive volume holds both names
        }
        found.expect_err("the next look decides");
        assert_eq!(look().expect("listable").map(|(found, _)| found), None);
        assert!(other.is_file());
    }

    /// The file goes, and one with other capitals has the size and the time of the copy. The
    /// question saw that size and that time under another name, so it is no proof.
    #[test]
    fn a_file_that_equals_only_the_copy_is_not_the_one_that_was_seen() {
        let temp = TempDir::new().expect("temp");
        let original = seed(temp.path(), &[MINE]);
        let copy = original.with_file_name(MINE);
        let found = Conflict::find(&original, &SecondFiles::default(), None);
        let found = found.expect("listable").expect("a conflict");
        let asked = as_open(question(&found, "this-mac", true), &original);
        fs::remove_file(&original).expect("it goes");
        let other = original.with_file_name("REPORT.md");
        fs::write(&other, fs::read(&copy).expect("read")).expect("another file");
        let time = fs::metadata(&copy).and_then(|copy| copy.modified());
        let opened = fs::File::options().write(true).open(&other);
        (opened.expect("open").set_modified(time.expect("a time"))).expect("the same time");
        if !original.exists() {
            return; // a case-sensitive volume holds both names
        }
        let [now, of_the_copy] = [&other, &copy].map(|path| as_evidence(path));
        assert_eq!(now["modifiedAtMs"], of_the_copy["modifiedAtMs"]);
        let found = Conflict::find(&original, &SecondFiles::default(), Some(&asked));
        assert_eq!(found.expect("listable"), None);
    }

    /// The file got other capitals after the copy was made. Both are versions, and the one that
    /// stays has the name of now.
    #[test]
    fn a_file_with_other_capitals_than_its_copy_is_a_version() {
        for choice in ["Report.md", MINE] {
            let temp = TempDir::new().expect("temp");
            let original = seed(temp.path(), &[MINE]);
            let folder = original.parent().expect("parent");
            let before = Conflict::find(&original, &SecondFiles::default(), None);
            let before = before.expect("listable").expect("a conflict");
            let asked = as_open(question(&before, "this-mac", true), &original);
            let renamed = folder.join("Report.md");
            fs::rename(&original, &renamed).expect("other capitals");
            if !original.exists() {
                return; // a case-sensitive volume holds both names
            }
            let none = SecondFiles::default();
            let new = Conflict::find(&original, &none, None).expect("listable");
            assert_eq!(new, None, "nobody saw the two together");
            let conflict = Conflict::find(&original, &none, Some(&asked))
                .expect("listable")
                .expect("a conflict");
            assert_eq!(conflict.original, original);
            let asked = question(&conflict, "this-mac", true);
            let keys: Vec<_> = asked.options.iter().map(|option| &*option.key).collect();
            assert_eq!(keys, ["Report.md", MINE]);
            assert!(
                asked.question.contains("Report.md was changed"),
                "{asked:?}"
            );

            let text = fs::read(folder.join(choice)).expect("the version");
            let bin = temp.path().join("bin");
            keep(&conflict, choice, trash_into(&bin)).expect("keep");
            let left: Vec<_> = fs::read_dir(folder)
                .expect("list")
                .map(|entry| entry.expect("an entry").file_name())
                .collect();
            assert_eq!(left, ["Report.md"], "{choice}");
            assert_eq!(fs::read(&renamed).expect("read"), text, "{choice}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn an_unreadable_folder_is_an_error_not_an_empty_conflict() {
        use std::os::unix::fs::PermissionsExt;
        let temp = TempDir::new().expect("temp");
        let original = seed(temp.path(), &[MINE]);
        let folder = original.parent().expect("parent").to_path_buf();
        fs::set_permissions(&folder, fs::Permissions::from_mode(0o000)).expect("lock");
        let listable = fs::read_dir(&folder).is_ok(); // true for root
        let found = Conflict::find(&original, &SecondFiles::default(), None);
        fs::set_permissions(&folder, fs::Permissions::from_mode(0o755)).expect("unlock");
        if !listable {
            assert!(found.is_err(), "{found:?}");
        }
    }

    /// A link is no version of a file, and the folder that a link in the
    /// sync root leads to is not listed: an answer about a conflict
    /// renames and removes what is found here.
    #[cfg(unix)]
    #[test]
    fn a_conflict_takes_no_link_and_nothing_from_behind_one() {
        use std::os::unix::fs::symlink;
        let temp = TempDir::new().expect("temp");
        let root = temp.path().join("root");
        let original = seed(&root, &[MINE]);
        assert!(
            Conflict::find_in(Some(&root), &original, &SecondFiles::default(), None)
                .expect("listable")
                .is_some()
        );

        symlink(root.join("docs"), root.join("linked")).expect("a link to the folder");
        let behind = root.join("linked").join("report.md");
        assert!(
            Conflict::find_in(Some(&root), &behind, &SecondFiles::default(), None)
                .expect("listable")
                .is_none()
        );

        let copy = original.with_file_name(MINE);
        fs::remove_file(&copy).expect("the copy goes");
        symlink(&original, &copy).expect("a link with the name of a copy");
        assert!(
            Conflict::find_in(Some(&root), &original, &SecondFiles::default(), None)
                .expect("listable")
                .is_none()
        );

        fs::remove_file(&copy).expect("the link goes");
        fs::rename(&original, &copy).expect("only the copy is left");
        symlink(&copy, &original).expect("a link with the name of the file");
        let found = Conflict::find_in(Some(&root), &original, &SecondFiles::default(), None)
            .expect("listable")
            .expect("the copy is in conflict");
        assert_eq!(found.versions, [copy], "the link is no version");
    }

    fn never_exists(_: &Path) -> bool {
        false
    }

    #[test]
    fn suffix_lands_between_stem_and_extension() {
        let derived = conflict_copy_path(
            Path::new("/root/docs/report.md"),
            "alexs-mbp",
            1_750_000_000_123,
            never_exists,
        );
        assert_eq!(
            derived,
            PathBuf::from("/root/docs/report~conflict-alexs-mbp-1750000000123.md")
        );
    }

    #[test]
    fn extensionless_and_hidden_files_append_the_suffix() {
        assert_eq!(
            conflict_copy_path(Path::new("/r/Makefile"), "dev", 5, never_exists),
            PathBuf::from("/r/Makefile~conflict-dev-5")
        );
        assert_eq!(
            conflict_copy_path(Path::new("/r/.env"), "dev", 5, never_exists),
            PathBuf::from("/r/.env~conflict-dev-5")
        );
    }

    #[test]
    fn multi_dot_names_split_at_the_last_dot() {
        assert_eq!(
            conflict_copy_path(Path::new("/r/archive.tar.gz"), "dev", 7, never_exists),
            PathBuf::from("/r/archive.tar~conflict-dev-7.gz")
        );
    }

    #[test]
    fn collisions_walk_the_sequence_from_two() {
        let taken = [
            PathBuf::from("/r/a~conflict-dev-9.txt"),
            PathBuf::from("/r/a~conflict-dev-9-2.txt"),
        ];
        let derived = conflict_copy_path(Path::new("/r/a.txt"), "dev", 9, |candidate| {
            taken.iter().any(|t| t == candidate)
        });
        assert_eq!(derived, PathBuf::from("/r/a~conflict-dev-9-3.txt"));
    }

    #[test]
    fn parse_round_trips_generated_names() {
        // Realistic epoch-ms timestamps: the parser requires 12+ digits
        // to tell the timestamp apart from digit-suffixed device ids.
        let cases = [
            ("report.md", "alexs-mbp", 1_750_000_000_123_u64),
            ("Makefile", "dev", 1_750_000_000_123),
            (".env", "mbp2", 1_750_000_000_123),
            ("archive.tar.gz", "work-mac-2", 1_750_000_000_123),
            // An id that a person set.
            (".env", "studio.local", 1_750_000_000_123),
            ("notes.txt", "studio.local-2", 1_750_000_000_123),
        ];
        for (original, device_id, timestamp_ms) in cases {
            let derived = conflict_copy_path(
                &PathBuf::from("/r").join(original),
                device_id,
                timestamp_ms,
                never_exists,
            );
            let name = derived.file_name().unwrap().to_str().unwrap();
            let parsed = parse_conflict_copy_name(name)
                .unwrap_or_else(|| panic!("generated name must parse: {name}"));
            // Multi-dot originals lose their inner stem dots to the
            // canonical reconstruction only when the generator split
            // them: round-trip must restore the full original name.
            assert_eq!(parsed.canonical_file_name, original, "for {name}");
            assert_eq!(parsed.device_id, device_id, "for {name}");
            assert_eq!(parsed.timestamp_ms, timestamp_ms, "for {name}");
            assert_eq!(parsed.sequence, None, "for {name}");
        }
    }

    #[test]
    fn a_copy_of_a_copy_names_the_first_copy_as_its_original() {
        let first = conflict_copy_path(
            Path::new("/sync/report.md"),
            "sams-mac-k3x9",
            1_700_000_000_000,
            |_| false,
        );
        let second = conflict_copy_path(&first, "work-pc-7q2m", 1_700_000_000_500, |_| false);
        let parsed = parse_conflict_copy_name(&file_name(&second)).expect("a conflict copy");
        assert_eq!(parsed.canonical_file_name, file_name(&first));
        assert_eq!(parsed.device_id, "work-pc-7q2m");
        assert_eq!(parsed.timestamp_ms, 1_700_000_000_500);
        assert_eq!(original_path(&second), Some(first));
    }

    #[test]
    fn parse_recovers_the_collision_sequence() {
        let parsed = parse_conflict_copy_name("a~conflict-dev-1750000000123-3.txt").expect("parse");
        assert_eq!(parsed.canonical_file_name, "a.txt");
        assert_eq!(parsed.device_id, "dev");
        assert_eq!(parsed.timestamp_ms, 1_750_000_000_123);
        assert_eq!(parsed.sequence, Some(3));
    }

    #[test]
    fn parse_rejects_names_that_only_look_conflicted() {
        // User files containing the marker text but not the generated
        // grammar must not be treated as conflict copies.
        for name in [
            "notes~conflict-resolution.md",         // no timestamp segment
            "~conflict-dev-1750000000123.md",       // empty stem
            "a~conflict-1750000000123.txt",         // no device id segment
            "a~conflict-dev-1750000000123-2-9.txt", // trailing garbage
            "plain.txt",
        ] {
            assert_eq!(parse_conflict_copy_name(name), None, "{name}");
        }
    }

    #[test]
    fn derivation_is_deterministic_for_identical_inputs() {
        // The determinism contract: same device + same event timestamp
        // → same conflict path across daemon restarts.
        let a = conflict_copy_path(Path::new("/r/f.rs"), "dev-1", 42, never_exists);
        let b = conflict_copy_path(Path::new("/r/f.rs"), "dev-1", 42, never_exists);
        assert_eq!(a, b);
        let c = conflict_copy_path(Path::new("/r/f.rs"), "dev-2", 42, never_exists);
        assert_ne!(a, c, "different devices must not collide");
    }
}
