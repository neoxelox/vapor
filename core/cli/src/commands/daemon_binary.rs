//! Finds the `vapord` executable the CLI should drive.
//!
//! One resolver for every command that needs the daemon path (`service
//! install`, `doctor`), so the bundled layout can never be recognised by
//! one and missed by another. Search order: sibling of the CLI (build
//! directory), the app bundle (`Contents/Helpers/vapor` next to
//! `Contents/MacOS/vapord`), then `PATH`.

use std::ffi::OsStr;
use std::path::{Path, PathBuf};

use vapor_shared::constants;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DaemonBinarySource {
    /// Next to the running CLI binary.
    Sibling,
    /// `Contents/MacOS/vapord` inside the app bundle that holds the CLI.
    Bundled,
    /// A directory on `PATH`.
    SearchPath,
}

impl DaemonBinarySource {
    pub fn label(self) -> &'static str {
        match self {
            Self::Sibling => "sibling of this CLI",
            Self::Bundled => "bundled in the app",
            Self::SearchPath => "on PATH",
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DaemonBinary {
    pub path: PathBuf,
    pub source: DaemonBinarySource,
}

pub fn locate() -> Option<DaemonBinary> {
    let current = cli_path();
    locate_from(current.as_deref(), std::env::var_os("PATH").as_deref())
}

/// The daemon that a command drives, with a warning about one that is not
/// next to this program.
#[cfg(any(target_os = "macos", target_os = "linux"))]
pub fn located() -> Option<PathBuf> {
    let daemon = locate()?;
    if daemon.source == DaemonBinarySource::SearchPath {
        eprintln!(
            "vapor: warning: using vapord from PATH ({}) instead of a sibling of this \
             binary; the service definition will pin this path.",
            daemon.path.display()
        );
    }
    Some(daemon.path)
}

/// The daemon of a service, or why there is none.
#[cfg(any(target_os = "macos", target_os = "linux"))]
pub fn for_a_service() -> Result<PathBuf, String> {
    located().ok_or_else(|| {
        "vapord binary not found near the running CLI; install via the macOS app or set PATH"
            .to_string()
    })
}

/// The running CLI as the file it is. An installer puts a link to the
/// CLI on the `PATH`, and on macOS a program started through a link is
/// told the path of the link: the daemon is next to the binary, not
/// next to the link, and a service definition must pin the binary.
///
/// The program of the supervisor stands for the CLI next to it: a service
/// definition names the CLI only.
pub fn cli_path() -> Option<PathBuf> {
    let program = behind_links(&std::env::current_exe().ok()?);
    let is_the_supervisor = program
        .file_stem()
        .is_some_and(|name| name == constants::runtime::SUPERVISOR_BINARY_NAME);
    if !is_the_supervisor {
        return Some(program);
    }
    Some(program.with_file_name(format!(
        "{}{}",
        constants::runtime::CLI_BINARY_NAME,
        std::env::consts::EXE_SUFFIX
    )))
}

/// `path` with every link in it followed. A path that cannot be
/// resolved stays as it is, and the search then reports what it finds.
pub fn behind_links(path: &Path) -> PathBuf {
    vapor_shared::paths::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

/// Pure resolver over an explicit CLI path and `PATH` value.
pub fn locate_from(cli_path: Option<&Path>, search_path: Option<&OsStr>) -> Option<DaemonBinary> {
    let name = format!(
        "{}{}",
        constants::runtime::DAEMON_BINARY_NAME,
        std::env::consts::EXE_SUFFIX
    );
    if let Some(parent) = cli_path.and_then(Path::parent) {
        let sibling = parent.join(&name);
        if sibling.is_file() {
            return Some(DaemonBinary {
                path: sibling,
                source: DaemonBinarySource::Sibling,
            });
        }
        if let Some(contents) = parent.parent() {
            let bundled = contents.join("MacOS").join(&name);
            if bundled.is_file() {
                return Some(DaemonBinary {
                    path: bundled,
                    source: DaemonBinarySource::Bundled,
                });
            }
        }
    }
    let search_path = search_path?;
    std::env::split_paths(search_path)
        .map(|dir| dir.join(&name))
        .find(|candidate| candidate.is_file())
        .map(|path| DaemonBinary {
            path,
            source: DaemonBinarySource::SearchPath,
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use tempfile::TempDir;

    fn touch(path: &Path) {
        fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
        fs::write(path, b"").expect("write");
    }

    fn daemon_name() -> String {
        format!(
            "{}{}",
            constants::runtime::DAEMON_BINARY_NAME,
            std::env::consts::EXE_SUFFIX
        )
    }

    #[test]
    fn prefers_the_sibling_over_bundle_and_path() {
        let temp = TempDir::new().expect("temp");
        let cli = temp.path().join("bin").join("vapor");
        touch(&cli);
        let sibling = temp.path().join("bin").join(daemon_name());
        touch(&sibling);
        let on_path = temp.path().join("path").join(daemon_name());
        touch(&on_path);
        let found =
            locate_from(Some(&cli), Some(temp.path().join("path").as_os_str())).expect("found");
        assert_eq!(found.source, DaemonBinarySource::Sibling);
        assert_eq!(found.path, sibling);
    }

    #[test]
    fn finds_the_bundled_daemon_from_the_helpers_directory() {
        let temp = TempDir::new().expect("temp");
        let contents = temp.path().join("Vapor.app").join("Contents");
        let cli = contents.join("Helpers").join("vapor");
        touch(&cli);
        let daemon = contents.join("MacOS").join(daemon_name());
        touch(&daemon);
        let found = locate_from(Some(&cli), None).expect("found");
        assert_eq!(found.source, DaemonBinarySource::Bundled);
        assert_eq!(found.path, daemon);
    }

    #[cfg(unix)]
    #[test]
    fn a_link_on_the_path_leads_to_the_daemon_next_to_the_binary() {
        let temp = TempDir::new().expect("temp");
        let contents = temp.path().join("Vapor.app").join("Contents");
        let cli = contents.join("Helpers").join("vapor");
        touch(&cli);
        let daemon = contents.join("MacOS").join(daemon_name());
        touch(&daemon);
        let link = temp.path().join("bin").join("vapor");
        fs::create_dir_all(link.parent().expect("parent")).expect("mkdir");
        std::os::unix::fs::symlink(&cli, &link).expect("symlink");

        assert!(
            locate_from(Some(&link), None).is_none(),
            "next to the link there is no daemon"
        );
        let found = locate_from(Some(&behind_links(&link)), None).expect("found");
        assert_eq!(found.source, DaemonBinarySource::Bundled);
        assert_eq!(found.path, behind_links(&daemon));
    }

    #[test]
    fn falls_back_to_path_and_reports_absence() {
        let temp = TempDir::new().expect("temp");
        let cli = temp.path().join("bin").join("vapor");
        touch(&cli);
        let on_path = temp.path().join("path").join(daemon_name());
        touch(&on_path);
        let search = std::env::join_paths([temp.path().join("empty"), temp.path().join("path")])
            .expect("join paths");
        let found = locate_from(Some(&cli), Some(&search)).expect("found");
        assert_eq!(found.source, DaemonBinarySource::SearchPath);
        assert_eq!(found.path, on_path);
        assert!(locate_from(Some(&cli), Some(temp.path().join("empty").as_os_str())).is_none());
        assert!(locate_from(None, None).is_none());
    }
}
