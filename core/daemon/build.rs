use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

fn main() {
    let manifest_dir =
        PathBuf::from(env::var("CARGO_MANIFEST_DIR").expect("missing CARGO_MANIFEST_DIR"));
    let root_dir = manifest_dir.join("../..");
    let version_path = root_dir.join("VERSION");

    println!("cargo:rerun-if-changed={}", version_path.display());
    emit_git_rerun_markers(&root_dir);

    let version = fs::read_to_string(&version_path)
        .expect("failed to read VERSION")
        .trim()
        .to_string();
    validate_version(&version).expect("invalid VERSION contents");

    let git_commit_short = git_output(&root_dir, &["rev-parse", "--short=7", "HEAD"])
        .unwrap_or_else(|| "unknown".to_string());

    let generated = format!(
        "pub const VERSION: &str = {:?};\n\
pub const GIT_COMMIT_SHORT: &str = {:?};\n\
pub const VERSION_WITH_COMMIT: &str = {:?};\n",
        version,
        git_commit_short,
        format!("{version} ({git_commit_short})"),
    );

    let out_dir = PathBuf::from(env::var("OUT_DIR").expect("missing OUT_DIR"));
    fs::write(out_dir.join("vapor_build_info.rs"), generated)
        .expect("failed to write vapor_build_info.rs");
}

// Watches the files that say which commit the checkout is at, so the
// build script runs again after a commit, a checkout, or a pack of the
// refs, and at no other time. Cargo takes a watched path that is missing
// as changed: it would run this script, and compile this crate and the
// crates that use it, at every cargo call. Cargo also reads a watched
// directory with everything under it, so no directory above
// `refs/heads` is watched: every git command would change it.
fn emit_git_rerun_markers(root_dir: &Path) {
    let Some(git_dir) = resolve_git_dir(root_dir) else {
        return;
    };

    // `git_dir` holds HEAD. In a linked worktree it is the directory of
    // the worktree under `.git/worktrees/`, and the refs, loose and
    // packed, are in the common directory, the `.git` of the main
    // checkout. In a plain checkout both are `.git`.
    let head_path = git_dir.join("HEAD");
    if !head_path.is_file() {
        return;
    }
    println!("cargo:rerun-if-changed={}", head_path.display());

    let Ok(head_contents) = fs::read_to_string(&head_path) else {
        return;
    };

    // A detached HEAD holds the commit itself.
    let Some(reference) = head_contents.trim().strip_prefix("ref: ") else {
        return;
    };

    // A loose ref is the truth for its branch, whatever packed-refs holds.
    let common_dir = resolve_common_dir(&git_dir);
    let loose_ref = common_dir.join(reference);
    if loose_ref.is_file() {
        println!("cargo:rerun-if-changed={}", loose_ref.display());
        return;
    }

    // The branch is in packed-refs, or has no commit yet. The next commit
    // writes the loose ref, so the nearest directory above it that exists
    // is watched too.
    let packed_refs = common_dir.join("packed-refs");
    if packed_refs.is_file() {
        println!("cargo:rerun-if-changed={}", packed_refs.display());
    }
    let heads = common_dir.join("refs").join("heads");
    let mut dir = loose_ref.parent();
    while let Some(candidate) = dir {
        if !candidate.starts_with(&heads) {
            break;
        }
        if candidate.is_dir() {
            println!("cargo:rerun-if-changed={}", candidate.display());
            break;
        }
        dir = candidate.parent();
    }
}

/// Resolves the common git directory for `git_dir`. A linked worktree's
/// gitdir contains a `commondir` file pointing (usually relatively) at the
/// main `.git`; a normal checkout has no such file and is its own common
/// dir.
// Build-time git metadata path, never shown to users; build scripts cannot
// use the workspace's shared canonicalize helper.
#[allow(clippy::disallowed_methods)]
fn resolve_common_dir(git_dir: &Path) -> PathBuf {
    let Ok(contents) = fs::read_to_string(git_dir.join("commondir")) else {
        return git_dir.to_path_buf();
    };
    let candidate = git_dir.join(contents.trim());
    candidate.canonicalize().unwrap_or(candidate)
}

fn resolve_git_dir(root_dir: &Path) -> Option<PathBuf> {
    let dot_git = root_dir.join(".git");

    if dot_git.is_dir() {
        return Some(dot_git);
    }

    let contents = fs::read_to_string(dot_git).ok()?;
    let git_dir = contents.trim().strip_prefix("gitdir: ")?;
    let git_dir_path = PathBuf::from(git_dir);

    if git_dir_path.is_absolute() {
        Some(git_dir_path)
    } else {
        Some(root_dir.join(git_dir_path))
    }
}

fn git_output(root_dir: &Path, args: &[&str]) -> Option<String> {
    let output = Command::new("git")
        .arg("-C")
        .arg(root_dir)
        .args(args)
        .output()
        .ok()?;

    if !output.status.success() {
        return None;
    }

    let value = String::from_utf8(output.stdout).ok()?;
    let trimmed = value.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

fn validate_version(version: &str) -> Result<(), String> {
    let (release_version, prerelease) = match version.split_once('-') {
        Some((release_version, prerelease)) => (release_version, Some(prerelease)),
        None => (version, None),
    };

    let release_parts: Vec<&str> = release_version.split('.').collect();
    if release_parts.len() != 3
        || release_parts
            .iter()
            .any(|part| part.parse::<u64>().is_err())
    {
        return Err(format!("invalid release version '{version}'"));
    }

    if let Some(value) = prerelease {
        let (label, number) = value
            .split_once('.')
            .ok_or_else(|| format!("invalid prerelease version '{version}'"))?;
        if !matches!(label, "alpha" | "beta" | "rc") {
            return Err(format!("unsupported prerelease label in '{version}'"));
        }
        let parsed_number = number
            .parse::<u64>()
            .map_err(|_| format!("invalid prerelease number in '{version}'"))?;
        if parsed_number == 0 || parsed_number > 255 {
            return Err(format!(
                "prerelease number must be between 1 and 255 in '{version}'"
            ));
        }
    }

    Ok(())
}
