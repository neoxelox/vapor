//! The home folder of the account that runs this process, from the user
//! database. launchd and the systemd user manager read the login jobs of
//! an account under that folder, whatever `HOME` says. An installer that
//! followed another `HOME` would write a definition that the service
//! manager never loads, under a label that the service manager does act
//! on: it would stop and replace the job of the real install.

use std::ffi::{CStr, OsStr};
use std::os::unix::ffi::OsStrExt;
use std::path::PathBuf;

use super::ServiceInstallError;

/// The largest buffer that a lookup of the user database gets.
const MAX_ENTRY_BYTES: usize = 1 << 20;

/// The home folder of this account, or why the user database gives none.
pub fn account_home() -> Result<PathBuf, String> {
    // SAFETY: `getuid` never fails and takes no argument.
    #[allow(unsafe_code)]
    let uid = unsafe { libc::getuid() };
    let mut buffer: Vec<libc::c_char> = vec![0; 1024];
    loop {
        // SAFETY: `passwd` is a plain C struct of pointers and integers,
        // for which all zeros is a valid value; `getpwuid_r` fills it.
        #[allow(unsafe_code)]
        let mut entry: libc::passwd = unsafe { std::mem::zeroed() };
        let mut found: *mut libc::passwd = std::ptr::null_mut();
        // SAFETY: every pointer points at memory that this frame owns and
        // that outlives the call, and the length is the length of
        // `buffer`. The strings of `entry` point into `buffer`.
        #[allow(unsafe_code)]
        let code = unsafe {
            libc::getpwuid_r(
                uid,
                &mut entry,
                buffer.as_mut_ptr(),
                buffer.len(),
                &mut found,
            )
        };
        if code == libc::ERANGE && buffer.len() < MAX_ENTRY_BYTES {
            let longer = buffer.len() * 2;
            buffer.resize(longer, 0);
            continue;
        }
        if code != 0 {
            return Err(format!(
                "the user database gave no answer for this account: {}",
                std::io::Error::from_raw_os_error(code)
            ));
        }
        if found.is_null() || entry.pw_dir.is_null() {
            return Err(
                "this account has no entry in the user database, so Vapor cannot tell where \
                 the service manager reads login jobs"
                    .to_string(),
            );
        }
        // SAFETY: `pw_dir` is not null, and `getpwuid_r` wrote it into
        // `buffer` as a string that ends with a NUL byte.
        #[allow(unsafe_code)]
        let folder = unsafe { CStr::from_ptr(entry.pw_dir) };
        return Ok(PathBuf::from(OsStr::from_bytes(folder.to_bytes())));
    }
}

/// `home` when the service manager reads the login jobs of this account
/// under it. `reads` says what the service manager reads, before the
/// folder: "launchd reads login jobs only under".
pub fn reached_home(
    home: Option<&OsStr>,
    account: Result<PathBuf, String>,
    reads: &str,
) -> Result<PathBuf, ServiceInstallError> {
    let home = home
        .filter(|home| !home.is_empty())
        .map(PathBuf::from)
        .ok_or_else(|| ServiceInstallError::NotReached("HOME is not set".to_string()))?;
    let account = account.map_err(ServiceInstallError::NotReached)?;
    if vapor_shared::runtime_paths::same_directory(&home, &account) {
        return Ok(home);
    }
    Err(ServiceInstallError::NotReached(format!(
        "HOME is {}, and {reads} {}",
        home.display(),
        account.display()
    )))
}

#[cfg(test)]
mod tests {
    use super::*;

    const READS: &str = "launchd reads login jobs only under";

    fn reason(result: Result<PathBuf, ServiceInstallError>) -> String {
        match result {
            Err(ServiceInstallError::NotReached(reason)) => reason,
            other => panic!("not a NotReached: {other:?}"),
        }
    }

    #[test]
    fn the_service_manager_is_reached_only_from_the_home_of_the_account() {
        let temp = tempfile::TempDir::new().expect("temp");
        let account = vapor_shared::paths::canonicalize(temp.path()).expect("canonical");
        let real = account.join("real");
        std::fs::create_dir_all(&real).expect("real");
        std::os::unix::fs::symlink(&real, account.join("link")).expect("link");

        // The home of the account, in any spelling.
        let reached = reached_home(Some(real.as_os_str()), Ok(real.clone()), READS);
        assert_eq!(reached.expect("reached"), real);
        assert!(
            reached_home(
                Some(account.join("link").as_os_str()),
                Ok(real.clone()),
                READS
            )
            .is_ok()
        );

        // Another folder, one that does not exist, and no HOME at all.
        let elsewhere = account.join("sandbox");
        assert_eq!(
            reason(reached_home(
                Some(elsewhere.as_os_str()),
                Ok(real.clone()),
                READS
            )),
            format!(
                "HOME is {}, and {READS} {}",
                elsewhere.display(),
                real.display()
            )
        );
        assert_eq!(
            reason(reached_home(None, Ok(real.clone()), READS)),
            "HOME is not set"
        );
        assert_eq!(
            reason(reached_home(Some(OsStr::new("")), Ok(real.clone()), READS)),
            "HOME is not set"
        );

        // An account with no entry in the user database is a reason too.
        assert_eq!(
            reason(reached_home(
                Some(real.as_os_str()),
                Err("no entry".to_string()),
                READS
            )),
            "no entry"
        );
    }

    #[test]
    fn the_account_of_this_process_has_a_home() {
        assert!(account_home().expect("an entry").is_absolute());
    }
}
