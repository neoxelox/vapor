//! Which version of a file is on this device, as far as a look says it.

use std::fs::Metadata;
use std::path::Path;
use std::time::SystemTime;

use vapor_platform::fs_ops;

/// What a look at a file says of its version, next to its size, with no read
/// of its content. Both come from one look: the time of one file with the
/// number of another one would say that the second one synced.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct LocalVersion {
    pub modified_at: SystemTime,
    /// What tells the file from another one with its size and its time: a
    /// package tool and an archive give each file one fixed time. `None`
    /// where the system gives no such number. The state database keeps it
    /// only for a volume that keeps it too.
    pub number: Option<u64>,
    /// When anything of the file changed last: its content, its own name, its
    /// permissions, or a tag. The system sets this time, and no program can set
    /// it back. So it shows a write that kept the size and the time. The name of
    /// a folder above does not move it, and neither does a read. The state
    /// database keeps it only for a volume that keeps it too. `None` for a file
    /// whose content is not on this disk ([`fs_ops::content_is_away`]): the time
    /// moved when it left, and a look at the content would fetch it again.
    pub changed_at: Option<SystemTime>,
}

impl LocalVersion {
    /// `None` for a file with no time.
    pub fn of(metadata: &Metadata) -> Option<Self> {
        Some(Self {
            modified_at: metadata.modified().ok()?,
            number: fs_ops::number_of_a_file(metadata),
            changed_at: (!content_is_away(metadata))
                .then(|| fs_ops::change_time(metadata))
                .flatten(),
        })
    }

    /// Whether `other` is this file with the same time, whatever moved the time
    /// of its last change.
    fn is_the_same_file_as(self, other: Self) -> bool {
        (self.modified_at, self.number) == (other.modified_at, other.number)
    }

    /// The version of the file at `path` after Vapor gave it a name or a tag,
    /// which moves the time of its last change and no content. When the file
    /// there is not the one of this version, with `size_bytes` bytes, this
    /// version stays as it is, and the next look sees the difference. So does the
    /// version of a file whose content was away: when it is back, nobody knows
    /// what changed before.
    pub fn as_left_at(self, path: &Path, size_bytes: u64) -> Self {
        if self.changed_at.is_none() {
            return self;
        }
        let left = std::fs::symlink_metadata(path)
            .ok()
            .filter(|metadata| metadata.is_file() && metadata.len() == size_bytes)
            .and_then(|metadata| Self::of(&metadata));
        left.filter(|left| self.is_the_same_file_as(*left))
            .unwrap_or(self)
    }

    /// This version, when a file that Vapor just moved away from its path is
    /// still the file of it: `moved` is the version of that file now.
    pub fn before_the_move_to(self, moved: Option<Self>) -> Option<Self> {
        moved
            .is_some_and(|moved| self.is_the_same_file_as(moved))
            .then_some(self)
    }
}

fn content_is_away(metadata: &Metadata) -> bool {
    #[cfg(test)]
    if let Some(number) = fs_ops::number_of_a_file(metadata)
        && CONTENT_IS_AWAY.with_borrow_mut(|away| {
            let looks = away.get_mut(&number).filter(|looks| **looks > 0);
            looks.map(|looks| *looks -= 1).is_some()
        })
    {
        return true;
    }
    fs_ops::content_is_away(metadata)
}

#[cfg(test)]
thread_local! {
    /// The numbers of the files whose content a test takes off the disk, and how
    /// many looks find it away before it is back. No program can set the flag of
    /// the system.
    pub(crate) static CONTENT_IS_AWAY: std::cell::RefCell<std::collections::BTreeMap<u64, u32>> =
        const { std::cell::RefCell::new(std::collections::BTreeMap::new()) };
}
