//! The administrator dialog of macOS, for a process with no terminal.
//!
//! Authorization Services asks in a dialog that names this program, and
//! starts the helper with the rights at once. Apple deprecated the
//! function that starts it, so it is looked up when a removal needs it
//! and never linked: on a macOS without it `vapor` still starts, and
//! only the dialog fails. Its successors install a helper that stays on
//! the device, which is no way to remove an app, and `osascript`, the
//! other way to a dialog, asks for "a script" that Apple could not
//! check for malware.

use std::ffi::{CStr, CString};
use std::os::fd::{BorrowedFd, OwnedFd};
use std::os::unix::net::UnixStream;
use std::ptr;

use security_framework_sys::authorization::{
    AuthorizationCopyRights, AuthorizationCreate, AuthorizationFlags, AuthorizationFree,
    AuthorizationItem, AuthorizationRef, AuthorizationRights, errAuthorizationCanceled,
    errAuthorizationSuccess, kAuthorizationFlagDefaults, kAuthorizationFlagDestroyRights,
    kAuthorizationFlagExtendRights, kAuthorizationFlagInteractionAllowed,
    kAuthorizationFlagPreAuthorize,
};

use super::AppInstallError;
use super::macos::{HELPER, Helper};

/// The right to run a program as root (`kAuthorizationRightExecute`).
const RUN_AS_ROOT: &CStr = c"system.privilege.admin";

/// Starts a program as root, with one socket as its standard input and
/// its standard output.
const START_AS_ROOT: &CStr = c"AuthorizationExecuteWithPrivileges";

type StartAsRoot = unsafe extern "C" fn(
    AuthorizationRef,
    *const libc::c_char,
    AuthorizationFlags,
    *const *mut libc::c_char,
    *mut *mut libc::FILE,
) -> i32;

/// The helper that runs `text`, after the dialog gave it the rights.
pub(super) fn helper(text: &str) -> Result<Helper, AppInstallError> {
    // Before the dialog: nobody types a password for nothing.
    let start = start_as_root(START_AS_ROOT)?;
    let authorization = Authorization::new()?;
    authorization.ask()?;
    let stream = authorization.run_helper(start, text)?;
    // The rights go when this function ends: the helper runs by then.
    Helper::started(stream, None).map_err(|error| AppInstallError::NoDialog(error.to_string()))
}

/// The function that starts a program as root, when this macOS has it.
fn start_as_root(symbol: &CStr) -> Result<StartAsRoot, AppInstallError> {
    // SAFETY: the name is a string that ends with a NUL byte, and the
    // lookup reads the libraries that this process loaded already.
    #[allow(unsafe_code)]
    let found = unsafe { libc::dlsym(libc::RTLD_DEFAULT, symbol.as_ptr()) };
    if found.is_null() {
        return Err(AppInstallError::NoDialog(
            "this macOS has no administrator dialog for a program like this one".to_string(),
        ));
    }
    // SAFETY: the symbol is a function of the Security framework with
    // this signature, which its public header fixes.
    #[allow(unsafe_code)]
    let start = unsafe { std::mem::transmute::<*mut libc::c_void, StartAsRoot>(found) };
    Ok(start)
}

struct Authorization(AuthorizationRef);

impl Authorization {
    fn new() -> Result<Self, AppInstallError> {
        let mut reference: AuthorizationRef = ptr::null_mut();
        // SAFETY: no rights and no environment are asked for, which null
        // says, and `reference` outlives the call.
        #[allow(unsafe_code)]
        let status = unsafe {
            AuthorizationCreate(
                ptr::null(),
                ptr::null(),
                kAuthorizationFlagDefaults,
                &mut reference,
            )
        };
        checked(status)?;
        Ok(Self(reference))
    }

    /// Shows the dialog and waits for the answer.
    fn ask(&self) -> Result<(), AppInstallError> {
        let mut right = AuthorizationItem {
            name: RUN_AS_ROOT.as_ptr(),
            valueLength: 0,
            value: ptr::null_mut(),
            flags: 0,
        };
        let rights = AuthorizationRights {
            count: 1,
            items: &mut right,
        };
        // SAFETY: `self.0` is a live reference, `rights` holds one item
        // whose name is a static string, both outlive the call, and null
        // stands for no environment and for no copy of the rights.
        #[allow(unsafe_code)]
        let status = unsafe {
            AuthorizationCopyRights(
                self.0,
                &rights,
                ptr::null(),
                kAuthorizationFlagInteractionAllowed
                    | kAuthorizationFlagPreAuthorize
                    | kAuthorizationFlagExtendRights,
                ptr::null_mut(),
            )
        };
        checked(status)
    }

    /// Starts the helper as root, and returns the socket to it.
    fn run_helper(&self, start: StartAsRoot, text: &str) -> Result<UnixStream, AppInstallError> {
        let words: Vec<CString> = HELPER
            .into_iter()
            .chain([text])
            .map(|word| CString::new(word).expect("the helper's text has no NUL byte"))
            .collect();
        let mut arguments: Vec<*mut libc::c_char> = words[1..]
            .iter()
            .map(|word| word.as_ptr().cast_mut())
            .collect();
        arguments.push(ptr::null_mut());
        let mut pipe: *mut libc::FILE = ptr::null_mut();
        // SAFETY: `self.0` is a live reference, the program and each
        // argument are strings that end with a NUL byte and outlive the
        // call, which does not write to them, the list of arguments ends
        // with null, and `pipe` outlives the call.
        #[allow(unsafe_code)]
        let status = unsafe {
            start(
                self.0,
                words[0].as_ptr(),
                kAuthorizationFlagDefaults,
                arguments.as_ptr(),
                &mut pipe,
            )
        };
        checked(status)?;
        if pipe.is_null() {
            return Err(AppInstallError::NoDialog(
                "macOS gave no way to speak to the helper with administrator rights".to_string(),
            ));
        }
        // SAFETY: `pipe` is not null, so it is an open stream that this
        // function owns. Its descriptor is borrowed only until the copy
        // is made, and the stream is closed one time, after that.
        #[allow(unsafe_code)]
        let socket: std::io::Result<OwnedFd> = unsafe {
            let copy = BorrowedFd::borrow_raw(libc::fileno(pipe)).try_clone_to_owned();
            libc::fclose(pipe);
            copy
        };
        socket
            .map(UnixStream::from)
            .map_err(|error| AppInstallError::NoDialog(error.to_string()))
    }
}

impl Drop for Authorization {
    fn drop(&mut self) {
        // SAFETY: the reference is live, and nothing uses it after this.
        #[allow(unsafe_code)]
        unsafe {
            AuthorizationFree(self.0, kAuthorizationFlagDestroyRights);
        }
    }
}

fn checked(status: i32) -> Result<(), AppInstallError> {
    #[allow(non_upper_case_globals)]
    match status {
        errAuthorizationSuccess => Ok(()),
        errAuthorizationCanceled => Err(AppInstallError::Cancelled),
        _ => Err(AppInstallError::NoDialog(format!(
            "the administrator dialog of macOS gave no rights (error {status})"
        ))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// No test calls the function that is found: it would ask the
    /// person at this Mac for a password.
    #[test]
    fn a_macos_without_the_function_has_no_dialog() {
        assert!(start_as_root(START_AS_ROOT).is_ok());
        assert!(matches!(
            start_as_root(c"VaporHasNoSuchFunction"),
            Err(AppInstallError::NoDialog(_))
        ));
    }

    #[test]
    fn a_cancel_is_not_a_dialog_that_failed() {
        assert_eq!(checked(0), Ok(()));
        assert_eq!(checked(-60006), Err(AppInstallError::Cancelled));
        for status in [-60005, -60007, -60031] {
            assert!(matches!(checked(status), Err(AppInstallError::NoDialog(_))));
        }
    }
}
