//! What the statistics say about the device itself: its model, its
//! system, and when it started. Nothing here names a person, a host, or an
//! address.
#![allow(unsafe_code)]

use std::time::SystemTime;

/// The model that the maker gives the device (`Mac15,8`). `None` where the
/// system does not say, and for an answer that does not look like one: the
/// owner of a virtual machine can write anything there.
pub fn model() -> Option<String> {
    imp::model().filter(|model| {
        (1..=32).contains(&model.len())
            && model
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b',')
    })
}

/// The version of the system (`27.2`).
pub fn system_version() -> Option<String> {
    imp::system_version().filter(|version| {
        (1..=16).contains(&version.len())
            && version
                .bytes()
                .all(|byte| byte.is_ascii_digit() || byte == b'.')
    })
}

/// When the system started. A process that ended before it did not end by
/// itself.
pub fn started_at() -> Option<SystemTime> {
    imp::started_at()
}

#[cfg(target_os = "macos")]
mod imp {
    use std::ffi::CStr;
    use std::mem;
    use std::ptr;
    use std::time::{Duration, SystemTime, UNIX_EPOCH};

    pub fn model() -> Option<String> {
        text(c"hw.model")
    }

    pub fn system_version() -> Option<String> {
        text(c"kern.osproductversion")
    }

    fn text(name: &CStr) -> Option<String> {
        let mut buffer = [0u8; 64];
        let mut len = buffer.len();
        // SAFETY: `name` is NUL-terminated, and `buffer` with `len` is a
        // valid buffer of that size, which the kernel never writes over.
        let rc = unsafe {
            libc::sysctlbyname(
                name.as_ptr(),
                buffer.as_mut_ptr().cast(),
                &mut len,
                ptr::null_mut(),
                0,
            )
        };
        if rc != 0 {
            return None;
        }
        let text = CStr::from_bytes_until_nul(&buffer).ok()?;
        text.to_str().ok().map(str::to_string)
    }

    pub fn started_at() -> Option<SystemTime> {
        let mut started = libc::timeval {
            tv_sec: 0,
            tv_usec: 0,
        };
        let mut len = mem::size_of::<libc::timeval>();
        // SAFETY: the name is a NUL-terminated literal, and `started` with
        // `len` is a `timeval`, the documented type of `kern.boottime`.
        let rc = unsafe {
            libc::sysctlbyname(
                c"kern.boottime".as_ptr(),
                ptr::addr_of_mut!(started).cast(),
                &mut len,
                ptr::null_mut(),
                0,
            )
        };
        if rc != 0 || started.tv_sec <= 0 {
            return None;
        }
        Some(UNIX_EPOCH + Duration::from_secs(u64::try_from(started.tv_sec).ok()?))
    }
}

#[cfg(target_os = "linux")]
mod imp {
    use std::fs;
    use std::time::{Duration, SystemTime, UNIX_EPOCH};

    pub fn model() -> Option<String> {
        None
    }

    pub fn system_version() -> Option<String> {
        version_of(&fs::read_to_string("/etc/os-release").ok()?)
    }

    pub fn started_at() -> Option<SystemTime> {
        start_of(&fs::read_to_string("/proc/stat").ok()?)
    }

    fn version_of(os_release: &str) -> Option<String> {
        let line = os_release
            .lines()
            .find_map(|line| line.strip_prefix("VERSION_ID="))?;
        Some(line.trim_matches('"').to_string())
    }

    fn start_of(stat: &str) -> Option<SystemTime> {
        let seconds = stat.lines().find_map(|line| line.strip_prefix("btime "))?;
        Some(UNIX_EPOCH + Duration::from_secs(seconds.trim().parse().ok()?))
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn the_files_of_linux_give_the_version_and_the_start() {
            let release = "NAME=\"Ubuntu\"\nVERSION_ID=\"26.04\"\n";
            assert_eq!(version_of(release).as_deref(), Some("26.04"));
            assert_eq!(version_of("NAME=x\n"), None);
            assert_eq!(
                start_of("cpu 1 2\nbtime 1700000000\nprocesses 3\n"),
                Some(UNIX_EPOCH + Duration::from_secs(1_700_000_000))
            );
        }
    }
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
mod imp {
    use std::time::SystemTime;

    pub fn model() -> Option<String> {
        None
    }

    pub fn system_version() -> Option<String> {
        None
    }

    pub fn started_at() -> Option<SystemTime> {
        None
    }
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use super::*;

    #[test]
    fn a_mac_says_its_model_its_system_and_its_start() {
        assert!(model().is_some());
        assert!(system_version().is_some());
        let started = started_at().expect("the start of the system");
        assert!(started < SystemTime::now());
    }
}
