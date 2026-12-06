//! What every [`VolumeSpace`] holds to. The fake and the native one run
//! this one body, each on a folder that exists.

use std::io;
use std::path::Path;

use super::VolumeSpace;

pub(super) fn run_contract(space: &dyn VolumeSpace, folder: &Path) {
    let reading = space.reading(folder).expect("the room of the folder");
    assert!(reading.capacity_bytes > 0, "{reading:?}");
    assert!(
        reading.available_bytes <= reading.capacity_bytes,
        "the room is part of the volume: {reading:?}"
    );

    // A file has the volume of its folder.
    let file = folder.join("vapor-room-probe");
    std::fs::write(&file, b"probe").expect("a file in the folder");
    let of_file = space.reading(&file).expect("the room of the file");
    assert_eq!(of_file.capacity_bytes, reading.capacity_bytes);
    std::fs::remove_file(&file).expect("the probe goes");

    // A path that does not exist has no volume. The caller asks for the
    // folder that it exists in.
    let error = space
        .reading(&folder.join("vapor-no-such-entry"))
        .expect_err("a missing path has no reading");
    assert_eq!(error.kind(), io::ErrorKind::NotFound);
}
