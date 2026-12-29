//! The tree oracle: do the local root and the cloud root hold the same
//! files? Compares the file set, sizes, content hashes, and (on Unix)
//! the executable bit, after removing what both sides agree never
//! syncs: ignored names and the provider's internal files. Special
//! files (FIFOs, sockets, symlinks) are skipped and listed, never
//! compared.
//!
//! Directories are not compared on their own. Vapor materializes parents
//! when it applies children, so an empty directory legitimately exists
//! on one side only; a directory with files is covered by those files.

use std::collections::BTreeMap;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};

use globset::{GlobBuilder, GlobMatcher};
use sha2::{Digest, Sha256};
use vapor_platform::fs_caps::{
    CaseSensitivity, FilesystemCapabilities, NativeFilesystemCapabilities,
};
use vapor_shared::constants;

use crate::Failure;

#[derive(Clone, Debug, Default)]
pub struct OracleOptions {
    /// Extra ignore rules on top of the product defaults, in the same
    /// gitignore-style syntax a user would put in `preIgnoreRules`.
    pub extra_ignore_rules: Vec<String>,
    /// Compare the executable bit (Unix only; skipped elsewhere).
    pub compare_mode: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Difference {
    pub relative: String,
    pub detail: String,
}

#[derive(Clone, Debug, Default)]
pub struct OracleReport {
    pub differences: Vec<Difference>,
    /// Special files skipped on either side (`side: relative`).
    pub skipped: Vec<String>,
    pub files_compared: usize,
}

impl OracleReport {
    pub fn is_clean(&self) -> bool {
        self.differences.is_empty()
    }

    pub fn summary(&self, limit: usize) -> String {
        if self.is_clean() {
            return format!("trees match ({} files)", self.files_compared);
        }
        let mut lines = vec![format!(
            "{} difference(s) between local and cloud ({} files compared):",
            self.differences.len(),
            self.files_compared
        )];
        for difference in self.differences.iter().take(limit) {
            lines.push(format!("  {}: {}", difference.relative, difference.detail));
        }
        if self.differences.len() > limit {
            lines.push(format!("  ... {} more", self.differences.len() - limit));
        }
        lines.join("\n")
    }
}

/// What the oracle knows about one regular file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileFacts {
    pub size: u64,
    pub executable: bool,
    pub sha256: String,
}

struct IgnoreRule {
    matcher: GlobMatcher,
    /// `true` for rules containing a `/`: matched against the relative
    /// path; otherwise matched against each path component.
    path_scoped: bool,
    directory_only: bool,
    /// The rule names something in the `.git` of a repository. No other
    /// rule counts there.
    names_what_is_in_git: bool,
}

/// Whether `path`, one of a file or of a rule, leads into a `.git`.
fn is_in_git(path: &str) -> bool {
    path.starts_with(".git/") || path.contains("/.git/")
}

pub struct TreeOracle {
    rules: Vec<IgnoreRule>,
    compare_mode: bool,
}

impl TreeOracle {
    pub fn new(options: &OracleOptions) -> Result<Self, Failure> {
        let mut rules = Vec::new();
        // The product compares a rule as the volume of the local folder
        // takes capitals. The harness takes the answer of the host.
        let folds_case = NativeFilesystemCapabilities::for_current_host().case_sensitivity()
            == CaseSensitivity::Insensitive;
        let defaults = constants::filtering::DEFAULT_PRE_IGNORE_RULES
            .iter()
            .map(|rule| (*rule).to_string());
        for rule in defaults.chain(options.extra_ignore_rules.iter().cloned()) {
            let trimmed = rule.trim();
            if trimmed.is_empty() || trimmed.starts_with('#') || trimmed.starts_with('!') {
                continue;
            }
            let directory_only = trimmed.ends_with('/');
            let body = trimmed.trim_end_matches('/').trim_start_matches('/');
            let path_scoped = body.contains('/');
            let glob = GlobBuilder::new(body)
                .literal_separator(path_scoped)
                .case_insensitive(folds_case)
                .build()
                .map_err(|error| Failure::new(format!("bad ignore rule {rule:?}: {error}")))?;
            rules.push(IgnoreRule {
                matcher: glob.compile_matcher(),
                path_scoped,
                directory_only,
                names_what_is_in_git: is_in_git(body),
            });
        }
        Ok(Self {
            rules,
            compare_mode: options.compare_mode,
        })
    }

    fn ignored(&self, relative: &str, is_dir: bool) -> bool {
        let name = relative.rsplit('/').next().unwrap_or(relative);
        if is_internal_name(name) {
            return true;
        }
        let in_git = is_in_git(relative);
        for rule in &self.rules {
            if (rule.directory_only && !is_dir) || (in_git && !rule.names_what_is_in_git) {
                continue;
            }
            let hit = if rule.path_scoped {
                rule.matcher.is_match(relative)
            } else {
                rule.matcher.is_match(name)
            };
            if hit {
                return true;
            }
        }
        false
    }

    /// Walks `root`, returning every regular file keyed by its
    /// slash-separated relative path, plus the special files skipped.
    pub fn snapshot(
        &self,
        root: &Path,
    ) -> Result<(BTreeMap<String, FileFacts>, Vec<String>), Failure> {
        self.collect(root)
    }

    fn collect(&self, root: &Path) -> Result<(BTreeMap<String, FileFacts>, Vec<String>), Failure> {
        let mut files = BTreeMap::new();
        let mut skipped = Vec::new();
        if !root.exists() {
            return Ok((files, skipped));
        }
        let mut pending: Vec<(PathBuf, String)> = vec![(root.to_path_buf(), String::new())];
        while let Some((directory, prefix)) = pending.pop() {
            let entries = fs::read_dir(&directory).map_err(|error| {
                Failure::new(format!(
                    "oracle cannot read {}: {error}",
                    directory.display()
                ))
            })?;
            for entry in entries {
                let entry = entry?;
                // A name that is not UTF-8 never syncs by contract (the
                // daemon asks about it instead), so it is not part of
                // what the two trees must agree on.
                let Some(name) = entry.file_name().to_str().map(ToOwned::to_owned) else {
                    continue;
                };
                let relative = if prefix.is_empty() {
                    name.clone()
                } else {
                    format!("{prefix}/{name}")
                };
                let metadata = fs::symlink_metadata(entry.path())?;
                let file_type = metadata.file_type();
                if file_type.is_dir() {
                    if self.ignored(&relative, true) {
                        continue;
                    }
                    pending.push((entry.path(), relative));
                } else if file_type.is_file() {
                    if self.ignored(&relative, false) {
                        continue;
                    }
                    files.insert(relative, file_facts(&entry.path(), &metadata)?);
                } else {
                    skipped.push(relative);
                }
            }
        }
        Ok((files, skipped))
    }

    pub fn compare(&self, local: &Path, cloud: &Path) -> Result<OracleReport, Failure> {
        let (local_files, local_skipped) = self.collect(local)?;
        let (cloud_files, cloud_skipped) = self.collect(cloud)?;
        let mut report = OracleReport::default();
        report.skipped.extend(
            local_skipped
                .into_iter()
                .map(|path| format!("local: {path}")),
        );
        report.skipped.extend(
            cloud_skipped
                .into_iter()
                .map(|path| format!("cloud: {path}")),
        );

        for (relative, local_facts) in &local_files {
            match cloud_files.get(relative) {
                None => report.differences.push(Difference {
                    relative: relative.clone(),
                    detail: "present locally, missing in the cloud root".to_string(),
                }),
                Some(cloud_facts) => {
                    report.files_compared += 1;
                    if local_facts.size != cloud_facts.size {
                        report.differences.push(Difference {
                            relative: relative.clone(),
                            detail: format!(
                                "size differs: local {} bytes, cloud {} bytes",
                                local_facts.size, cloud_facts.size
                            ),
                        });
                    } else if local_facts.sha256 != cloud_facts.sha256 {
                        report.differences.push(Difference {
                            relative: relative.clone(),
                            detail: format!(
                                "content differs: local sha256 {}…, cloud sha256 {}…",
                                &local_facts.sha256[..12],
                                &cloud_facts.sha256[..12]
                            ),
                        });
                    }
                    if self.compare_mode && local_facts.executable != cloud_facts.executable {
                        report.differences.push(Difference {
                            relative: relative.clone(),
                            detail: format!(
                                "executable bit differs: local {}, cloud {}",
                                local_facts.executable, cloud_facts.executable
                            ),
                        });
                    }
                }
            }
        }
        for relative in cloud_files.keys() {
            if !local_files.contains_key(relative) {
                report.differences.push(Difference {
                    relative: relative.clone(),
                    detail: "present in the cloud root, missing locally".to_string(),
                });
            }
        }
        Ok(report)
    }
}

/// One file of a cloud folder that is no directory on this machine, as
/// a listing of the cloud reports it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ListedFile {
    pub size: u64,
    /// In the algorithm the caller hashes local files with.
    pub hash: Option<String>,
}

impl TreeOracle {
    /// Whether a path of a listing never syncs: the file, or a folder
    /// above it, matches an ignore rule or is an internal name.
    pub fn listed_path_is_ignored(&self, relative: &str) -> bool {
        let mut end = 0;
        for segment in relative.split('/') {
            end += segment.len();
            let is_file = end == relative.len();
            if self.ignored(&relative[..end], !is_file) {
                return true;
            }
            end += 1;
        }
        false
    }

    /// [`Self::compare`] for a cloud folder that the harness can list
    /// and cannot walk. `hash_local` hashes a local file in the
    /// algorithm of the listing. The executable bit is not compared: a
    /// listing has none.
    pub fn compare_with_listing(
        &self,
        local: &Path,
        cloud: &BTreeMap<String, ListedFile>,
        hash_local: &dyn Fn(&Path) -> Result<String, Failure>,
    ) -> Result<OracleReport, Failure> {
        let (local_files, local_skipped) = self.collect(local)?;
        let mut report = OracleReport::default();
        report.skipped.extend(
            local_skipped
                .into_iter()
                .map(|path| format!("local: {path}")),
        );
        let cloud: BTreeMap<&String, &ListedFile> = cloud
            .iter()
            .filter(|(relative, _)| !self.listed_path_is_ignored(relative))
            .collect();
        for (relative, local_facts) in &local_files {
            let Some(listed) = cloud.get(relative) else {
                report.differences.push(Difference {
                    relative: relative.clone(),
                    detail: "present locally, missing in the cloud root".to_string(),
                });
                continue;
            };
            report.files_compared += 1;
            if local_facts.size != listed.size {
                report.differences.push(Difference {
                    relative: relative.clone(),
                    detail: format!(
                        "size differs: local {} bytes, cloud {} bytes",
                        local_facts.size, listed.size
                    ),
                });
                continue;
            }
            let local_hash = hash_local(&local.join(relative))?;
            match &listed.hash {
                Some(cloud_hash) if *cloud_hash == local_hash => {}
                Some(cloud_hash) => report.differences.push(Difference {
                    relative: relative.clone(),
                    detail: format!(
                        "content differs: local hash {}…, cloud hash {}…",
                        &local_hash[..local_hash.len().min(12)],
                        &cloud_hash[..cloud_hash.len().min(12)]
                    ),
                }),
                None => report.differences.push(Difference {
                    relative: relative.clone(),
                    detail: "the cloud reports no hash for the file".to_string(),
                }),
            }
        }
        for relative in cloud.keys() {
            if !local_files.contains_key(*relative) {
                report.differences.push(Difference {
                    relative: (*relative).clone(),
                    detail: "present in the cloud root, missing locally".to_string(),
                });
            }
        }
        Ok(report)
    }
}

pub fn is_internal_name(name: &str) -> bool {
    constants::filtering::INTERNAL_IGNORE_FILE_PREFIXES
        .iter()
        .any(|prefix| name.starts_with(prefix))
        || constants::filtering::INTERNAL_IGNORE_FILE_SUFFIXES
            .iter()
            .any(|suffix| name.ends_with(suffix))
        || constants::filtering::INTERNAL_IGNORE_FILE_NAMES.contains(&name)
        || constants::filtering::INTERNAL_IGNORE_DIRECTORY_NAMES.contains(&name)
}

fn file_facts(path: &Path, metadata: &fs::Metadata) -> Result<FileFacts, Failure> {
    let mut file = fs::File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buffer = vec![0u8; 64 * 1024];
    loop {
        let read = file.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    let digest = hasher.finalize();
    let sha256 = digest.iter().map(|byte| format!("{byte:02x}")).collect();
    Ok(FileFacts {
        size: metadata.len(),
        executable: is_executable(metadata),
        sha256,
    })
}

#[cfg(unix)]
fn is_executable(metadata: &fs::Metadata) -> bool {
    use std::os::unix::fs::PermissionsExt;
    metadata.permissions().mode() & 0o111 != 0
}

#[cfg(not(unix))]
fn is_executable(_metadata: &fs::Metadata) -> bool {
    false
}

/// SHA-256 of a file, hex. Shared with scenarios that pin content.
pub fn sha256_of(path: &Path) -> Result<String, Failure> {
    let metadata = fs::metadata(path)?;
    Ok(file_facts(path, &metadata)?.sha256)
}

/// Convenience for the CLI: compare two roots with the default rules.
pub fn verify_trees(
    local: &Path,
    cloud: &Path,
    options: &OracleOptions,
) -> Result<OracleReport, Failure> {
    TreeOracle::new(options)?.compare(local, cloud)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    fn oracle() -> TreeOracle {
        TreeOracle::new(&OracleOptions {
            extra_ignore_rules: vec!["*.skipme".to_string(), "junk/".to_string()],
            compare_mode: true,
        })
        .expect("oracle")
    }

    #[test]
    fn matching_trees_are_clean_and_ignored_names_do_not_count() {
        let temp = TempDir::new().expect("temp");
        let local = temp.path().join("local");
        let cloud = temp.path().join("cloud");
        fs::create_dir_all(local.join("sub")).unwrap();
        fs::create_dir_all(cloud.join("sub")).unwrap();
        fs::write(local.join("a.txt"), b"same").unwrap();
        fs::write(cloud.join("a.txt"), b"same").unwrap();
        fs::write(local.join("sub/b.txt"), b"nested").unwrap();
        fs::write(cloud.join("sub/b.txt"), b"nested").unwrap();
        // Ignored on both sides with divergent content.
        fs::write(local.join(".DS_Store"), b"l").unwrap();
        fs::write(cloud.join(".DS_Store"), b"c").unwrap();
        fs::write(local.join("x.skipme"), b"only local").unwrap();
        fs::create_dir_all(cloud.join("junk")).unwrap();
        fs::write(cloud.join("junk/inside.txt"), b"only cloud").unwrap();
        // Provider internals.
        fs::write(
            cloud.join(format!("{}stage", constants::provider::TEMP_FILE_PREFIX)),
            b"tmp",
        )
        .unwrap();
        let report = oracle().compare(&local, &cloud).expect("compare");
        assert!(report.is_clean(), "{}", report.summary(10));
        assert_eq!(report.files_compared, 2);
    }

    /// A copy of a repository that misses a part is no clean copy, also
    /// when the part has a name that a rule hides elsewhere.
    #[test]
    fn a_rule_hides_a_part_of_a_repository_only_when_it_names_the_folder_of_it() {
        let temp = TempDir::new().expect("temp");
        let (local, cloud) = (temp.path().join("local"), temp.path().join("cloud"));
        fs::create_dir_all(&cloud).unwrap();
        for file in ["build/x", "p/.git/refs/heads/build/x", "p/.git/hooks/x"] {
            let file = local.join(file);
            fs::create_dir_all(file.parent().unwrap()).unwrap();
            fs::write(file, b"x").unwrap();
        }
        let oracle = TreeOracle::new(&OracleOptions {
            extra_ignore_rules: vec!["**/.git/hooks/".to_string()],
            compare_mode: true,
        })
        .expect("oracle");
        let report = oracle.compare(&local, &cloud).expect("compare");
        let missing: Vec<&str> = report
            .differences
            .iter()
            .map(|difference| difference.relative.as_str())
            .collect();
        assert_eq!(missing, ["p/.git/refs/heads/build/x"]);
    }

    #[test]
    fn every_kind_of_divergence_is_named() {
        let temp = TempDir::new().expect("temp");
        let local = temp.path().join("local");
        let cloud = temp.path().join("cloud");
        fs::create_dir_all(&local).unwrap();
        fs::create_dir_all(&cloud).unwrap();
        fs::write(local.join("only-local.txt"), b"l").unwrap();
        fs::write(cloud.join("only-cloud.txt"), b"c").unwrap();
        fs::write(local.join("size.txt"), b"1234").unwrap();
        fs::write(cloud.join("size.txt"), b"12").unwrap();
        fs::write(local.join("content.txt"), b"aaaa").unwrap();
        fs::write(cloud.join("content.txt"), b"bbbb").unwrap();
        let report = oracle().compare(&local, &cloud).expect("compare");
        let details: Vec<String> = report
            .differences
            .iter()
            .map(|d| format!("{}: {}", d.relative, d.detail))
            .collect();
        assert_eq!(report.differences.len(), 4, "{details:?}");
        assert!(
            details
                .iter()
                .any(|d| d.starts_with("only-local.txt: present locally"))
        );
        assert!(
            details
                .iter()
                .any(|d| d.starts_with("only-cloud.txt: present in the cloud"))
        );
        assert!(
            details
                .iter()
                .any(|d| d.starts_with("size.txt: size differs"))
        );
        assert!(
            details
                .iter()
                .any(|d| d.starts_with("content.txt: content differs"))
        );
    }

    #[test]
    fn a_listing_is_compared_like_a_tree_by_size_and_hash_with_the_same_ignore_rules() {
        let temp = TempDir::new().expect("temp");
        let local = temp.path().join("local");
        fs::create_dir_all(local.join("sub")).unwrap();
        fs::create_dir_all(local.join("junk")).unwrap();
        fs::write(local.join("same.txt"), b"same").unwrap();
        fs::write(local.join("sub/content.txt"), b"aaaa").unwrap();
        fs::write(local.join("size.txt"), b"1234").unwrap();
        fs::write(local.join("only-local.txt"), b"l").unwrap();
        fs::write(local.join("junk/ignored.txt"), b"never syncs").unwrap();
        let hash = |bytes: &[u8]| format!("h{}", String::from_utf8_lossy(bytes));
        let listed = |bytes: &[u8]| ListedFile {
            size: bytes.len() as u64,
            hash: Some(hash(bytes)),
        };
        let cloud = BTreeMap::from([
            ("same.txt".to_string(), listed(b"same")),
            ("sub/content.txt".to_string(), listed(b"bbbb")),
            ("size.txt".to_string(), listed(b"12")),
            ("only-cloud.txt".to_string(), listed(b"c")),
            // Under an ignored folder, and an ignored name.
            ("junk/other.txt".to_string(), listed(b"x")),
            ("deep/x.skipme".to_string(), listed(b"x")),
        ]);
        let report = oracle()
            .compare_with_listing(&local, &cloud, &|path| Ok(hash(&fs::read(path)?)))
            .expect("compare");
        let details: Vec<String> = report
            .differences
            .iter()
            .map(|d| format!("{}: {}", d.relative, d.detail))
            .collect();
        assert_eq!(report.files_compared, 3, "{details:?}");
        assert_eq!(report.differences.len(), 4, "{details:?}");
        for expected in [
            "only-local.txt: present locally",
            "only-cloud.txt: present in the cloud",
            "size.txt: size differs",
            "sub/content.txt: content differs",
        ] {
            assert!(
                details.iter().any(|d| d.starts_with(expected)),
                "{expected} missing in {details:?}"
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn executable_bit_is_compared_when_asked() {
        use std::os::unix::fs::PermissionsExt;
        let temp = TempDir::new().expect("temp");
        let local = temp.path().join("local");
        let cloud = temp.path().join("cloud");
        fs::create_dir_all(&local).unwrap();
        fs::create_dir_all(&cloud).unwrap();
        fs::write(local.join("run.sh"), b"#!/bin/sh\n").unwrap();
        fs::write(cloud.join("run.sh"), b"#!/bin/sh\n").unwrap();
        fs::set_permissions(local.join("run.sh"), fs::Permissions::from_mode(0o755)).unwrap();
        let report = oracle().compare(&local, &cloud).expect("compare");
        assert_eq!(report.differences.len(), 1);
        assert!(report.differences[0].detail.contains("executable bit"));
    }
}
