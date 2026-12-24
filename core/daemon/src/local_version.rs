//! Which version of a file is on this device, as far as a look says it.

use std::fs::Metadata;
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
}

impl LocalVersion {
    /// `None` for a file with no time.
    pub fn of(metadata: &Metadata) -> Option<Self> {
        Some(Self {
            modified_at: metadata.modified().ok()?,
            number: fs_ops::number_of_a_file(metadata),
        })
    }
}
