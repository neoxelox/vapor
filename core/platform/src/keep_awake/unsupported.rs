//! A host whose sleep Vapor cannot hold off yet: Linux and Windows.

use std::io;

use super::{AwakeHold, KeepAwake};

#[derive(Clone, Copy, Debug, Default)]
pub struct NativeKeepAwake;

impl KeepAwake for NativeKeepAwake {
    fn hold(&self) -> io::Result<AwakeHold> {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "Vapor cannot keep this device awake",
        ))
    }
}
