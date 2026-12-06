//! A host whose room Vapor does not read yet: Windows, which is not a
//! shipping surface. With no reading a download checks nothing before
//! it starts, and a write that finds no room is what makes it wait.

use std::io;
use std::path::Path;

use super::{VolumeSpace, VolumeSpaceReading};

#[derive(Clone, Copy, Debug, Default)]
pub struct NativeVolumeSpace;

impl VolumeSpace for NativeVolumeSpace {
    fn reading(&self, _path: &Path) -> io::Result<VolumeSpaceReading> {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "the room of a volume is not read on this host",
        ))
    }
}
