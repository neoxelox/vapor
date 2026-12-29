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
    unsafe extern "C" {
        fn notify_register_file_descriptor(
            name: *const c_char,
            notify_fd: *mut i32,
            flags: i32,
            out_token: *mut i32,
        ) -> u32;
        fn notify_cancel(token: i32) -> u32;
    }

    /// The system closes the descriptor with the registration.
    struct Registration {
        descriptor: i32,
        token: i32,
    }
    impl Drop for Registration {
        fn drop(&mut self) {
            // SAFETY: the token is of a registration that this value owns.
            unsafe { notify_cancel(self.token) };
        }
    }

    let name = CString::new(name).expect("a name");
    let mut registration = Registration {
        descriptor: -1,
        token: -1,
    };
    // SAFETY: `name` is a NUL-terminated C string, and the two pointers are
    // to integers of this frame, which the call fills.
    let status = unsafe {
        notify_register_file_descriptor(
            name.as_ptr(),
            &mut registration.descriptor,
            0,
            &mut registration.token,
        )
    };
    assert_eq!(status, NOTIFY_STATUS_OK, "the registration");
    Box::new(move |wait| {
        // The closure takes the whole registration, which ends with it, and
        // not a copy of its descriptor.
        let registration = &registration;
        let mut heard = false;
        let mut wait = i32::try_from(wait.as_millis()).unwrap_or(i32::MAX);
        loop {
            let mut poll = libc::pollfd {
                fd: registration.descriptor,
                events: libc::POLLIN,
                revents: 0,
            };
            // SAFETY: `poll` is one `pollfd` that lives for the call.
            if unsafe { libc::poll(&mut poll, 1, wait) } <= 0 {
                return heard;
            }
            let mut number = [0u8; 4];
            // SAFETY: `number` has room for the four bytes, and the
            // descriptor is open for as long as the registration lives.
            let read = unsafe {
                libc::read(
                    registration.descriptor,
                    number.as_mut_ptr().cast(),
                    number.len(),
                )
            };
            assert_eq!(read, 4, "a message");
            heard = true;
            wait = 0;
        }
    })
}
