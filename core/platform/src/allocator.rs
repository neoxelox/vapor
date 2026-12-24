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
/// stays. A person who set `MALLOC_ARENA_MAX` decided already, and the
/// allocator read it at the start. The other hosts have no such arenas.
pub fn share_arenas() {
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    if std::env::var_os("MALLOC_ARENA_MAX").is_none() {
        // SAFETY: `mallopt` takes two integers and touches no memory of the
        // caller. A value that it does not take changes nothing.
        #[allow(unsafe_code)]
        unsafe {
            libc::mallopt(libc::M_ARENA_MAX, ARENAS);
        }
    }
}
