//! Messages through the notification server of macOS (`man 3 notify`).
//!
//! A name that begins with `user.uid.<uid>.` belongs to the processes of
//! that user: no other user can send or hear it.

use std::ffi::{CString, c_char};
use std::io;

use super::{AppMessages, Topic};

#[allow(unsafe_code)]
unsafe extern "C" {
    fn notify_post(name: *const c_char) -> u32;
}

const NOTIFY_STATUS_OK: u32 = 0;

#[derive(Clone, Debug)]
pub struct NativeAppMessages {
    install: String,
}

impl NativeAppMessages {
    /// `install` is the short tag of the runtime directory.
    pub fn for_install(install: &str) -> Self {
        Self {
            install: install.to_string(),
        }
    }

    fn full_name(&self, topic: Topic) -> String {
        // SAFETY: the call takes nothing, changes nothing, and cannot fail.
        #[allow(unsafe_code)]
        let user = unsafe { libc::geteuid() };
        format!(
            "user.uid.{user}.sh.arn.vapor.{}.{}",
            topic.wire_name(),
            self.install
        )
    }
}

impl AppMessages for NativeAppMessages {
    fn name(&self, topic: Topic) -> Option<String> {
        Some(self.full_name(topic))
    }

    fn send(&self, topic: Topic) -> io::Result<()> {
        let name = CString::new(self.full_name(topic))
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "a name with a NUL byte"))?;
        // SAFETY: `name` is a NUL-terminated C string that lives for the
        // call, which keeps no reference to it.
        #[allow(unsafe_code)]
        let status = unsafe { notify_post(name.as_ptr()) };
        if status == NOTIFY_STATUS_OK {
            Ok(())
        } else {
            Err(io::Error::other(format!(
                "notify_post gave the status {status}"
            )))
        }
    }
}

/// Listens to `name` as another process would, through a file descriptor
/// that gets a number for each message.
#[cfg(test)]
#[allow(unsafe_code)]
pub(super) fn listen(name: &str) -> super::contract::Listener {
    use std::os::fd::{FromRawFd, OwnedFd};

    unsafe extern "C" {
        fn notify_register_file_descriptor(
            name: *const c_char,
            notify_fd: *mut i32,
            flags: i32,
            out_token: *mut i32,
        ) -> u32;
    }

    let name = CString::new(name).expect("a name");
    let (mut descriptor, mut token) = (-1, -1);
    // SAFETY: `name` is a NUL-terminated C string, and the two pointers are
    // to integers of this frame, which the call fills.
    let status =
        unsafe { notify_register_file_descriptor(name.as_ptr(), &mut descriptor, 0, &mut token) };
    assert_eq!(status, NOTIFY_STATUS_OK, "the registration");
    // SAFETY: the call made this descriptor for the caller, and nothing
    // else closes it before the end of the process.
    let mut messages = std::fs::File::from(unsafe { OwnedFd::from_raw_fd(descriptor) });
    Box::new(move |wait| {
        let mut heard = false;
        let mut wait = i32::try_from(wait.as_millis()).unwrap_or(i32::MAX);
        loop {
            let mut poll = libc::pollfd {
                fd: descriptor,
                events: libc::POLLIN,
                revents: 0,
            };
            // SAFETY: `poll` is one `pollfd` that lives for the call.
            if unsafe { libc::poll(&mut poll, 1, wait) } <= 0 {
                return heard;
            }
            let mut number = [0u8; 4];
            std::io::Read::read_exact(&mut messages, &mut number).expect("a message");
            heard = true;
            wait = 0;
        }
    })
}
