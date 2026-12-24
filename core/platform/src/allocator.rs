//! What the daemon asks of the memory allocator of the host.

/// The most arenas that the allocator of glibc makes for the daemon.
#[cfg(all(target_os = "linux", target_env = "gnu"))]
const ARENAS: libc::c_int = 2;

/// Has the allocator share a few arenas between all threads. On its own
/// glibc makes up to eight for each core, and each one keeps what was
/// freed in it, so a daemon with many worker threads held several times
/// the memory that it used.
///
/// Call it before the process starts a thread: an arena that is there
/// stays. A person who set the number in the environment decided already,
/// and the allocator read it at the start. The other hosts have no such
/// arenas.
pub fn share_arenas() {
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    if !the_environment_says_a_number() {
        // SAFETY: `mallopt` takes two integers and touches no memory of the
        // caller. A value that it does not take changes nothing.
        #[allow(unsafe_code)]
        unsafe {
            libc::mallopt(libc::M_ARENA_MAX, ARENAS);
        }
    }
}

/// Whether one of the two variables that glibc reads names the arenas. An
/// empty one names nothing.
#[cfg(all(target_os = "linux", target_env = "gnu"))]
fn the_environment_says_a_number() -> bool {
    let value = |name| std::env::var_os(name).unwrap_or_default();
    !value("MALLOC_ARENA_MAX").is_empty()
        || value("GLIBC_TUNABLES")
            .to_string_lossy()
            .contains("glibc.malloc.arena_max")
}
