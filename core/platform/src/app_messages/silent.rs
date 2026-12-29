//! A host that has no app of Vapor yet: Linux and Windows. Nobody would
//! listen, so there is no name, and nothing is sent.

use std::io;

use super::{AppMessages, Topic};

#[derive(Clone, Debug)]
pub struct NativeAppMessages;

impl NativeAppMessages {
    pub fn for_install(_install: &str) -> Self {
        Self
    }
}

impl AppMessages for NativeAppMessages {
    fn name(&self, _topic: Topic) -> Option<String> {
        None
    }

    fn send(&self, _topic: Topic) -> io::Result<()> {
        Ok(())
    }
}
