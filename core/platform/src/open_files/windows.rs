//! A host that gives no answer yet: Windows, which is not a shipping
//! surface.

use std::path::Path;

use super::{Hold, OpenFiles};

#[derive(Clone, Copy, Debug, Default)]
pub struct NativeOpenFiles;

impl OpenFiles for NativeOpenFiles {
    fn holds(&self, files: &[&Path]) -> Vec<Hold> {
        vec![Hold::CannotAsk; files.len()]
    }
}
