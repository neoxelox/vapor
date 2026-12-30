//! The model of what must survive, and the oracle that checks the two
//! real trees against it.
//!
//! The generator tells the model about every operation it performed
//! and the hash of what it wrote. Phases are separated by quiescence,
//! and inside a phase a path has one writer, so the model's "last
//! write per path" is exactly what both trees must hold once the
//! daemon has converged. The conflict phase is the deliberate
//! exception: it edits the same paths on both sides and the model
//! only demands that both payloads survive somewhere.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use vapor_e2e::oracle::{Difference, FileFacts, OracleOptions, TreeOracle};

use crate::Failure;
use crate::workload::{Op, Side, sha256_hex};

/// The sync mode the daemon under test runs in.
#[derive(Clone, Copy, Debug, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SyncMode {
    TwoWay,
    PullOnly,
    PushOnly,
}

impl SyncMode {
    pub fn label(self) -> &'static str {
        match self {
            SyncMode::TwoWay => "two-way",
            SyncMode::PullOnly => "pull-only",
            SyncMode::PushOnly => "push-only",
        }
    }

    /// The side whose writes define the truth, if the mode has one.
    pub fn authority(self) -> Option<Side> {
        match self {
            SyncMode::TwoWay => None,
            SyncMode::PullOnly => Some(Side::Cloud),
            SyncMode::PushOnly => Some(Side::Local),
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Expected {
    pub version: u64,
    pub size: u64,
    pub sha256: String,
    /// The MD5 of the same bytes: what a listing of Google Drive gives.
    /// Empty for a file the model adopted by its SHA-256.
    #[serde(default)]
    pub md5: String,
    pub executable: bool,
    /// Which side wrote this version.
    pub writer: Side,
    /// The SHA-256 of each text that the file had before, from the one at the end of the
    /// last phase that ended right.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub before: Vec<String>,
}

impl Expected {
    /// The facts of `bytes` as `writer` wrote them in `version`.
    pub fn of(version: u64, bytes: &[u8], executable: bool, writer: Side) -> Self {
        Self {
            version,
            size: bytes.len() as u64,
            sha256: sha256_hex(bytes),
            md5: vapor_providers::gdrive::md5_hex_of_bytes(bytes),
            executable,
            writer,
            before: Vec::new(),
        }
    }
}

/// What the model expects of a file that it takes as the daemon left it.
fn adopted(facts: &FileFacts) -> Expected {
    Expected {
        version: 0,
        size: facts.size,
        sha256: facts.sha256.clone(),
        md5: String::new(),
        executable: facts.executable,
        writer: Side::Local,
        before: Vec::new(),
    }
}

/// A path edited on both sides inside one conflict phase.
#[derive(Clone, Debug, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Contested {
    pub local: Expected,
    pub cloud: Expected,
}

#[derive(Clone, Debug, Default, serde::Serialize, serde::Deserialize)]
pub struct Model {
    pub seed: u64,
    pub mode: Option<SyncMode>,
    pub next_version: u64,
    /// Last write per path across both sides (single-writer phases).
    pub files: BTreeMap<String, Expected>,
    /// Paths edited on both sides in the current conflict phase.
    pub contested: BTreeMap<String, Contested>,
    /// Every content hash the generator ever produced, so a file with
    /// unknown content can be recognised as an invention.
    pub known_hashes: BTreeSet<String>,
    /// The SHA-256 of every content the generator produced, by its MD5,
    /// so a listing that gives MD5 is checked as a tree is.
    #[serde(default)]
    pub sha256_by_md5: BTreeMap<String, String>,
    /// Writes made on the non-authoritative side of a one-way mode,
    /// and the copies that side moved; the daemon must undo them. A
    /// moved copy holds the truth or a write not undone yet, so a path
    /// can have more than one.
    pub to_be_reverted: BTreeMap<String, Vec<Expected>>,
    /// The paths that left the model in `two-way`, and whether each
    /// may come back.
    #[serde(default)]
    pub removed: BTreeMap<String, Removal>,
    #[serde(skip)]
    phase: PhaseTrack,
}

/// A path that left the model in `two-way`. A deletion propagates on
/// the evidence of the sync index, so the path must stay gone on both
/// sides, unless that evidence was not certain at the removal.
#[derive(Clone, Debug, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Removal {
    /// The side whose operation removed the path.
    pub side: Side,
    /// That operation, as the op log records it.
    pub op: Op,
    /// Why the path may come back, or `None` when it may not.
    pub may_come_back: Option<String>,
}

/// A removed path that came back by right: listed for triage, never a
/// violation.
#[derive(Clone, Debug, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct CameBack {
    pub path: String,
    pub side: Side,
    pub op: Op,
    pub reason: String,
}

/// What the phase in progress did, to tell whether a removal in it
/// may be undone.
#[derive(Clone, Debug, Default)]
struct PhaseTrack {
    /// The phase before did not converge, so no path was synced for
    /// certain.
    unsettled: bool,
    /// The paths that the phase before ended with a violation on.
    unsynced: BTreeSet<String>,
    /// The paths that entered the model in this phase. The sync index
    /// may have no row for them.
    entered: BTreeSet<String>,
    /// The sides that acted on each path in this phase.
    touched: BTreeMap<String, Vec<Side>>,
}

/// The start of a content key, for a message. A key from a listing can
/// be shorter than a SHA-256.
fn short(key: &str) -> &str {
    key.get(..12).unwrap_or(key)
}

/// Every folder above the given files, sorted.
pub fn directories_of<'a>(paths: impl IntoIterator<Item = &'a String>) -> Vec<String> {
    let mut dirs = BTreeSet::new();
    for path in paths {
        let mut current = path.as_str();
        while let Some(index) = current.rfind('/') {
            current = &current[..index];
            dirs.insert(current.to_string());
        }
    }
    dirs.into_iter().collect()
}

#[derive(Clone, Debug, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Violation {
    pub kind: String,
    pub path: String,
    pub detail: String,
}

impl Model {
    pub fn new(seed: u64, mode: SyncMode) -> Self {
        Self {
            seed,
            mode: Some(mode),
            next_version: 1,
            ..Self::default()
        }
    }

    pub fn allocate_version(&mut self) -> u64 {
        let version = self.next_version;
        self.next_version += 1;
        version
    }

    fn mode(&self) -> SyncMode {
        self.mode.unwrap_or(SyncMode::TwoWay)
    }

    /// Whether writes on `side` are the truth in this mode.
    fn writes_count(&self, side: Side) -> bool {
        match self.mode().authority() {
            None => true,
            Some(authority) => authority == side,
        }
    }

    /// Starts a phase. `converged` says that the phase before
    /// converged, and `unsynced` names the paths that it ended with a
    /// violation on: every other path of the model was synced.
    pub fn begin_phase(&mut self, converged: bool, unsynced: BTreeSet<String>) {
        self.phase = PhaseTrack {
            unsettled: !converged,
            unsynced,
            ..PhaseTrack::default()
        };
    }

    /// Records an operation the generator applied on `side`. `written`
    /// carries the facts of the file the operation produced, when it
    /// produced one.
    pub fn record(&mut self, side: Side, op: &Op, written: Option<Expected>) {
        if self.mode() != SyncMode::TwoWay {
            self.apply(side, op, written);
            return;
        }
        let named = self.named_paths(op);
        let held_before: Vec<bool> = named
            .iter()
            .map(|path| self.files.contains_key(path))
            .collect();
        self.apply(side, op, written);
        for (path, held) in named.into_iter().zip(held_before) {
            let sides = self.phase.touched.entry(path.clone()).or_default();
            if !sides.contains(&side) {
                sides.push(side);
            }
            match (held, self.files.contains_key(&path)) {
                (false, true) => {
                    self.phase.entered.insert(path.clone());
                    self.removed.remove(&path);
                }
                (true, false) => {
                    let may_come_back = self.may_come_back(&path, side);
                    self.removed.insert(
                        path,
                        Removal {
                            side,
                            op: op.clone(),
                            may_come_back,
                        },
                    );
                }
                _ => {}
            }
        }
    }

    /// The files that `op` acts on, under their names before and
    /// after it.
    fn named_paths(&self, op: &Op) -> Vec<String> {
        match op {
            Op::Create { path, .. }
            | Op::Overwrite { path, .. }
            | Op::SameSizeEdit { path }
            | Op::Append { path, .. }
            | Op::Chmod { path, .. }
            | Op::Delete { path }
            | Op::Restore { path, .. } => vec![path.clone()],
            Op::Rename { from, to } | Op::Move { from, to } => vec![from.clone(), to.clone()],
            Op::DeleteTree { dir } => {
                let inside = format!("{dir}/");
                self.files
                    .keys()
                    .filter(|path| path.starts_with(&inside))
                    .cloned()
                    .collect()
            }
            Op::RenameDir { from, to } | Op::MoveDir { from, to } => {
                let inside = format!("{from}/");
                self.files
                    .keys()
                    .filter(|path| path.starts_with(&inside))
                    .flat_map(|path| [path.clone(), format!("{to}/{}", &path[inside.len()..])])
                    .collect()
            }
            Op::Mkdir { .. } => Vec::new(),
        }
    }

    /// Why a path that `remover` removes now may come back: the sync
    /// index may have no row for it, or the other copy changed, and
    /// keeping data wins over a deletion (`AGENTS.md` §4).
    fn may_come_back(&self, path: &str, remover: Side) -> Option<String> {
        if self.phase.unsettled {
            return Some(
                "the phase before did not converge, so no sync of it was certain".to_string(),
            );
        }
        if self.phase.unsynced.contains(path) {
            return Some("the phase before ended with a violation on it".to_string());
        }
        if self.phase.entered.contains(path) {
            return Some(
                "it entered the model in this phase, so the sync index may have had no row for it"
                    .to_string(),
            );
        }
        let other_side_acted = self
            .phase
            .touched
            .get(path)
            .is_some_and(|sides| sides.iter().any(|side| *side != remover));
        other_side_acted.then(|| "the other side changed it in this phase".to_string())
    }

    fn apply(&mut self, side: Side, op: &Op, written: Option<Expected>) {
        let counts = self.writes_count(side);
        match op {
            Op::Create { path, .. }
            | Op::Overwrite { path, .. }
            | Op::SameSizeEdit { path }
            | Op::Append { path, .. }
            | Op::Chmod { path, .. } => {
                if let Some(mut expected) = written {
                    self.know(&expected);
                    if let Some(old) = self.files.get(path) {
                        expected.before.clone_from(&old.before);
                        expected.before.push(old.sha256.clone());
                    }
                    if counts {
                        self.files.insert(path.clone(), expected);
                    } else {
                        self.to_be_reverted.insert(path.clone(), vec![expected]);
                    }
                }
            }
            Op::Rename { from, to } | Op::Move { from, to } => {
                if counts {
                    if let Some(mut expected) = self.files.remove(from) {
                        expected.writer = side;
                        self.files.insert(to.clone(), expected);
                    }
                } else {
                    self.record_moved_copy(from, to.clone());
                }
            }
            Op::Delete { path } => {
                if counts {
                    self.files.remove(path);
                } else {
                    self.to_be_reverted.remove(path);
                }
            }
            Op::DeleteTree { dir } => {
                let prefix = format!("{dir}/");
                if counts {
                    self.files.retain(|path, _| !path.starts_with(&prefix));
                } else {
                    self.to_be_reverted
                        .retain(|path, _| !path.starts_with(&prefix));
                }
            }
            Op::RenameDir { from, to } | Op::MoveDir { from, to } => {
                self.record_folder_move(side, from, to, counts);
            }
            // The file is back with the bytes it had, on either side
            // of any mode, so nothing the model expects has changed.
            Op::Restore { .. } | Op::Mkdir { .. } => {}
        }
    }

    /// A folder got another name or place: every file under `from`
    /// is under `to` now, at the same place inside it. On the side of
    /// the truth the model moves with it. On the other side of a
    /// one-way mode the truth stays under `from` and every moved copy
    /// must disappear again, as for a file rename.
    fn record_folder_move(&mut self, side: Side, from: &str, to: &str, counts: bool) {
        let inside = format!("{from}/");
        let moved_to = |path: &str| format!("{to}/{}", &path[inside.len()..]);
        let under = |map: &BTreeMap<String, Expected>| -> Vec<String> {
            map.keys()
                .filter(|path| path.starts_with(&inside))
                .cloned()
                .collect()
        };
        if counts {
            for path in under(&self.files) {
                if let Some(mut expected) = self.files.remove(&path) {
                    expected.writer = side;
                    self.files.insert(moved_to(&path), expected);
                }
            }
            return;
        }
        let mut paths: Vec<String> = self
            .files
            .keys()
            .chain(self.to_be_reverted.keys())
            .filter(|path| path.starts_with(&inside))
            .cloned()
            .collect();
        paths.sort();
        paths.dedup();
        for path in paths {
            self.record_moved_copy(&path, moved_to(&path));
        }
    }

    /// The side without the truth moved its file at `from` to `to`.
    /// The copy at `to` must disappear again, whatever it holds: the
    /// truth, or a write of that side that the daemon has not undone
    /// yet. Where the truth has a file at `from`, the daemon puts it
    /// back there, and the write must stay gone from `from` too.
    fn record_moved_copy(&mut self, from: &str, to: String) {
        let truth = self.files.get(from).cloned();
        let pending = if truth.is_some() {
            self.to_be_reverted.get(from).cloned()
        } else {
            self.to_be_reverted.remove(from)
        };
        let copies: Vec<Expected> = truth
            .into_iter()
            .chain(pending.into_iter().flatten())
            .collect();
        if !copies.is_empty() {
            self.to_be_reverted.entry(to).or_default().extend(copies);
        }
    }

    /// Records an operation that failed on `side`. A failed operation
    /// changed nothing, so the model stays as it was: to record it
    /// would invent a loss (a move that never happened leaves the file
    /// where it was) or hide one (a delete that found no file says the
    /// file was missing already). Two operations can fail after a part
    /// of their work, and `went_away` names the files that part
    /// removed: a restore that could not write its file back, and a
    /// subtree removal that stopped part of the way.
    pub fn record_failed(&mut self, side: Side, went_away: &[String]) {
        for path in went_away {
            self.record(side, &Op::Delete { path: path.clone() }, None);
        }
    }

    /// Remembers a content that the generator produced.
    fn know(&mut self, expected: &Expected) {
        self.known_hashes.insert(expected.sha256.clone());
        if !expected.md5.is_empty() {
            self.sha256_by_md5
                .insert(expected.md5.clone(), expected.sha256.clone());
        }
    }

    /// The SHA-256 of a content the generator produced, by its MD5.
    pub fn sha256_of_md5(&self, md5: &str) -> Option<&str> {
        self.sha256_by_md5.get(md5).map(String::as_str)
    }

    /// Records a deliberate same-path edit on both sides.
    pub fn record_contested(&mut self, path: &str, local: Expected, cloud: Expected) {
        self.know(&local);
        self.know(&cloud);
        self.files.remove(path);
        self.contested
            .insert(path.to_string(), Contested { local, cloud });
    }

    /// Paths the generator currently owns on `side` (files it may
    /// edit). In two-way both sides share the set; in a one-way mode
    /// the non-authoritative side edits and expects reverts.
    pub fn owned_paths(&self) -> Vec<String> {
        self.files.keys().cloned().collect()
    }

    pub fn directories(&self) -> Vec<String> {
        directories_of(self.files.keys())
    }

    pub fn live_files(&self) -> usize {
        self.files.len()
    }

    /// What the model expects at `path`.
    pub fn expected(&self, path: &str) -> Option<&Expected> {
        self.files.get(path)
    }

    /// A phase ended right: both sides have the newest text of each file, so no text from
    /// before can be right at its name any more.
    pub fn forget_the_texts_before(&mut self) {
        for file in self.files.values_mut() {
            file.before.clear();
        }
    }

    /// The file at `path` keeps what it holds now. A known fault of the product put it
    /// there, and the newest text is in another file.
    pub fn take_as_it_is(&mut self, path: &str, facts: &FileFacts) {
        self.files.insert(path.to_string(), adopted(facts));
    }

    /// After the daemon has converged and every conflict copy has
    /// replicated, promotes the contested paths back into the plain
    /// model: whichever version holds the canonical name is the model's
    /// version from now on; the conflict copies are ordinary files.
    pub fn absorb_conflicts(&mut self, local_tree: &BTreeMap<String, FileFacts>) {
        let contested = std::mem::take(&mut self.contested);
        for (path, versions) in contested {
            let Some(actual) = local_tree.get(&path) else {
                continue;
            };
            let winner = if actual.sha256 == versions.local.sha256 {
                versions.local
            } else {
                versions.cloud
            };
            self.files.insert(path, winner);
        }
        // Conflict copies now exist as files the generator did not
        // write; adopt them so later phases can edit or delete them.
        for (path, facts) in local_tree {
            if path.contains("~conflict-")
                && !self.files.contains_key(path)
                && self.known_hashes.contains(&facts.sha256)
            {
                self.files.insert(path.clone(), adopted(facts));
            }
        }
    }

    /// Adopts files the daemon created that the model does not know by
    /// path but does know by content: a restored file at a moved path,
    /// a conflict copy. Called after convergence so the generator's
    /// owned set stays truthful.
    pub fn adopt_known_content(&mut self, local_tree: &BTreeMap<String, FileFacts>) {
        for (path, facts) in local_tree {
            if !self.files.contains_key(path) && self.known_hashes.contains(&facts.sha256) {
                self.files.insert(path.clone(), adopted(facts));
            }
        }
    }

    /// The oracle. Compares both real trees against the model.
    pub fn check(&self, local_root: &Path, cloud_root: &Path) -> Result<Vec<Violation>, Failure> {
        Ok(self.check_and_list(local_root, cloud_root)?.0)
    }

    /// The oracle, and the removed paths that came back by right, for
    /// the report.
    pub fn check_and_list(
        &self,
        local_root: &Path,
        cloud_root: &Path,
    ) -> Result<(Vec<Violation>, Vec<CameBack>), Failure> {
        // Modes carry over on transfers but a permissions-only change
        // does not propagate (`data-flow.md`), so the executable bit is
        // not part of the convergence contract here.
        let oracle = TreeOracle::new(&OracleOptions {
            extra_ignore_rules: Vec::new(),
            compare_mode: false,
        })?;
        let (local, local_skipped) = oracle.snapshot(local_root)?;
        let (cloud, cloud_skipped) = oracle.snapshot(cloud_root)?;
        let comparison = oracle.compare(local_root, cloud_root)?;
        Ok(self.check_trees(
            &local,
            &cloud,
            comparison.differences,
            local_skipped.into_iter().chain(cloud_skipped).collect(),
        ))
    }

    /// The checks of the oracle on the two trees as read: `local` and
    /// `cloud` by path, the `differences` that a comparison of the two
    /// found, and the special files that a read `skipped`.
    pub fn check_trees(
        &self,
        local: &BTreeMap<String, FileFacts>,
        cloud: &BTreeMap<String, FileFacts>,
        differences: Vec<Difference>,
        skipped: Vec<String>,
    ) -> (Vec<Violation>, Vec<CameBack>) {
        let mut violations = Vec::new();
        for skipped in skipped {
            violations.push(Violation {
                kind: "special-file".to_string(),
                path: skipped,
                detail:
                    "a special file appeared in a tree the workload only writes regular files to"
                        .to_string(),
            });
        }

        // 1. Convergence: both trees hold the same files.
        for difference in differences {
            violations.push(Violation {
                kind: "divergence".to_string(),
                path: difference.relative,
                detail: difference.detail,
            });
        }

        // 2. Every expected file exists with the expected content on
        //    both sides. A path the model no longer holds is not
        //    checked here.
        for (path, expected) in &self.files {
            for (side, tree) in [("local", local), ("cloud", cloud)] {
                match tree.get(path) {
                    None => violations.push(Violation {
                        kind: "loss".to_string(),
                        path: path.clone(),
                        detail: format!(
                            "missing on the {side} side; version {} ({} bytes) written by the {} side",
                            expected.version,
                            expected.size,
                            expected.writer.label()
                        ),
                    }),
                    Some(facts) if facts.sha256 != expected.sha256 => violations.push(Violation {
                        kind: "wrong-content".to_string(),
                        path: path.clone(),
                        detail: format!(
                            "{side} side holds {} bytes (sha256 {}…) but version {} written by the {} side has {} bytes (sha256 {}…)",
                            facts.size,
                            short(&facts.sha256),
                            expected.version,
                            expected.writer.label(),
                            expected.size,
                            short(&expected.sha256)
                        ),
                    }),
                    Some(_) => {}
                }
            }
        }

        // 3. Contested paths: both payloads survive somewhere; the
        //    canonical is one of them.
        let all_hashes: BTreeSet<&str> = local
            .values()
            .chain(cloud.values())
            .map(|facts| facts.sha256.as_str())
            .collect();
        for (path, versions) in &self.contested {
            for (label, expected) in [
                ("local edit", &versions.local),
                ("cloud edit", &versions.cloud),
            ] {
                if !all_hashes.contains(expected.sha256.as_str()) {
                    violations.push(Violation {
                        kind: "loss".to_string(),
                        path: path.clone(),
                        detail: format!(
                            "the {label} (version {}, {} bytes) survives nowhere, neither canonical nor as a conflict copy",
                            expected.version, expected.size
                        ),
                    });
                }
            }
            match local.get(path) {
                Some(facts)
                    if facts.sha256 == versions.local.sha256
                        || facts.sha256 == versions.cloud.sha256 => {}
                Some(facts) => violations.push(Violation {
                    kind: "wrong-content".to_string(),
                    path: path.clone(),
                    detail: format!(
                        "the canonical holds neither contested version (sha256 {}…)",
                        short(&facts.sha256)
                    ),
                }),
                None => violations.push(Violation {
                    kind: "loss".to_string(),
                    path: path.clone(),
                    detail: "the contested path has no canonical file locally".to_string(),
                }),
            }
        }

        // 4. Reverts: writes on the non-authoritative side are undone.
        for (path, expected) in self
            .to_be_reverted
            .iter()
            .flat_map(|(path, writes)| writes.iter().map(move |expected| (path, expected)))
        {
            for (side, tree) in [("local", local), ("cloud", cloud)] {
                if let Some(facts) = tree.get(path)
                    && facts.sha256 == expected.sha256
                    && self
                        .files
                        .get(path)
                        .is_none_or(|truth| truth.sha256 != expected.sha256)
                {
                    violations.push(Violation {
                        kind: "not-reverted".to_string(),
                        path: path.clone(),
                        detail: format!(
                            "the {side} side still holds a write the {} mode must undo",
                            self.mode().label()
                        ),
                    });
                }
            }
        }

        // 5. No invention: every file's content was written by the
        //    workload at some point (conflict copies included).
        for (side, tree) in [("local", local), ("cloud", cloud)] {
            for (path, facts) in tree {
                if !self.known_hashes.contains(&facts.sha256) {
                    violations.push(Violation {
                        kind: "invention".to_string(),
                        path: path.clone(),
                        detail: format!(
                            "{side} side holds {} bytes (sha256 {}…) the workload never wrote: a truncated or corrupted payload",
                            facts.size,
                            short(&facts.sha256)
                        ),
                    });
                }
            }
        }

        // 6. A removed path stays removed when the sync index had it
        //    and the other copy did not change.
        let mut by_right = Vec::new();
        for (path, removal) in self.came_back(local, cloud) {
            if let Some(reason) = &removal.may_come_back {
                by_right.push(CameBack {
                    path: path.clone(),
                    side: removal.side,
                    op: removal.op.clone(),
                    reason: reason.clone(),
                });
                continue;
            }
            let sides: Vec<&str> = [("local", local), ("cloud", cloud)]
                .into_iter()
                .filter(|(_, tree)| tree.contains_key(path))
                .map(|(side, _)| side)
                .collect();
            violations.push(Violation {
                kind: "came-back".to_string(),
                path: path.clone(),
                detail: format!(
                    "on the {} side after a {} on the {} side removed it; both sides had synced it, and the other side did not change it",
                    sides.join(" and "),
                    removal.op.kind(),
                    removal.side.label()
                ),
            });
        }
        (violations, by_right)
    }

    /// The removed paths that are on one side or both, and that the
    /// model does not hold again.
    fn came_back<'a>(
        &'a self,
        local: &'a BTreeMap<String, FileFacts>,
        cloud: &'a BTreeMap<String, FileFacts>,
    ) -> impl Iterator<Item = (&'a String, &'a Removal)> {
        self.removed.iter().filter(|(path, _)| {
            !self.files.contains_key(*path)
                && !self.contested.contains_key(*path)
                && (local.contains_key(*path) || cloud.contains_key(*path))
        })
    }

    /// After a clean phase, with `tree` equal on both sides: a removed
    /// path that the model holds again is no removal, and one that is
    /// in neither tree is gone for good, so a later return of it is a
    /// violation whatever let it come back before.
    pub fn settle_removals(&mut self, tree: &BTreeMap<String, FileFacts>) {
        let files = &self.files;
        self.removed.retain(|path, _| !files.contains_key(path));
        for (path, removal) in &mut self.removed {
            if !tree.contains_key(path) {
                removal.may_come_back = None;
            }
        }
    }

    pub fn save(&self, path: &Path) -> Result<(), Failure> {
        std::fs::write(path, serde_json::to_string_pretty(self)?)?;
        Ok(())
    }

    pub fn load(path: &Path) -> Result<Self, Failure> {
        let text = std::fs::read_to_string(path)?;
        Ok(serde_json::from_str(&text)?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::workload::{SizeClass, content_for};
    use std::fs;
    use tempfile::TempDir;

    fn expected(path: &str, version: u64, size: u64, writer: Side) -> (Vec<u8>, Expected) {
        let bytes = content_for(1, path, version, size);
        let facts = Expected::of(version, &bytes, false, writer);
        (bytes, facts)
    }

    fn write(root: &Path, path: &str, bytes: &[u8]) {
        let full = root.join(path);
        fs::create_dir_all(full.parent().unwrap()).unwrap();
        fs::write(full, bytes).unwrap();
    }

    #[test]
    fn an_operation_that_failed_leaves_the_model_as_it_was() {
        let mut model = Model::new(1, SyncMode::TwoWay);
        for path in ["a.txt", "tree/b.txt", "tree/c.txt"] {
            let (_, facts) = expected(path, 1, 100, Side::Local);
            model.record(
                Side::Local,
                &Op::Create {
                    path: path.to_string(),
                    size: SizeClass::Small,
                },
                Some(facts),
            );
        }

        // A move the disk refused, and a delete that found no file:
        // neither happened, so the model expects what it expected.
        model.record_failed(Side::Cloud, &[]);
        assert!(model.files.contains_key("a.txt"));
        assert_eq!(model.files.len(), 3);

        // A subtree removal that stopped after one file removed that
        // file and no other.
        model.record_failed(Side::Cloud, &["tree/b.txt".to_string()]);
        assert!(!model.files.contains_key("tree/b.txt"));
        assert!(model.files.contains_key("tree/c.txt"));
        assert!(model.files.contains_key("a.txt"));
    }

    #[test]
    fn converged_trees_matching_the_model_are_clean() {
        let temp = TempDir::new().unwrap();
        let (local, cloud) = (temp.path().join("l"), temp.path().join("c"));
        let mut model = Model::new(1, SyncMode::TwoWay);
        let (bytes, facts) = expected("a/one.txt", 1, 200, Side::Local);
        write(&local, "a/one.txt", &bytes);
        write(&cloud, "a/one.txt", &bytes);
        model.record(
            Side::Local,
            &Op::Create {
                path: "a/one.txt".into(),
                size: SizeClass::Small,
            },
            Some(facts),
        );
        assert!(model.check(&local, &cloud).unwrap().is_empty());
    }

    #[test]
    fn every_kind_of_violation_is_named() {
        let temp = TempDir::new().unwrap();
        let (local, cloud) = (temp.path().join("l"), temp.path().join("c"));
        let mut model = Model::new(1, SyncMode::TwoWay);
        // Lost on the cloud side.
        let (bytes, facts) = expected("lost.txt", 1, 100, Side::Local);
        write(&local, "lost.txt", &bytes);
        model.record(
            Side::Local,
            &Op::Create {
                path: "lost.txt".into(),
                size: SizeClass::Small,
            },
            Some(facts),
        );
        // Wrong content on the local side (an older version).
        let (old, old_facts) = expected("edited.txt", 1, 100, Side::Local);
        let (new, new_facts) = expected("edited.txt", 2, 100, Side::Local);
        model.record(
            Side::Local,
            &Op::Create {
                path: "edited.txt".into(),
                size: SizeClass::Small,
            },
            Some(old_facts),
        );
        model.record(
            Side::Local,
            &Op::Overwrite {
                path: "edited.txt".into(),
                size: SizeClass::Small,
            },
            Some(new_facts),
        );
        write(&local, "edited.txt", &old);
        write(&cloud, "edited.txt", &new);
        // Invented content.
        write(&cloud, "ghost.txt", b"never written by the workload");
        let violations = model.check(&local, &cloud).unwrap();
        let kinds: Vec<(&str, &str)> = violations
            .iter()
            .map(|v| (v.kind.as_str(), v.path.as_str()))
            .collect();
        assert!(kinds.contains(&("loss", "lost.txt")), "{kinds:?}");
        assert!(
            kinds.contains(&("wrong-content", "edited.txt")),
            "{kinds:?}"
        );
        assert!(kinds.contains(&("invention", "ghost.txt")), "{kinds:?}");
        assert!(kinds.contains(&("divergence", "lost.txt")), "{kinds:?}");
    }

    #[test]
    fn contested_paths_need_both_payloads_somewhere() {
        let temp = TempDir::new().unwrap();
        let (local, cloud) = (temp.path().join("l"), temp.path().join("c"));
        let mut model = Model::new(1, SyncMode::TwoWay);
        let (local_bytes, local_facts) = expected("doc.txt", 5, 100, Side::Local);
        let (cloud_bytes, cloud_facts) = expected("doc.txt", 6, 100, Side::Cloud);
        model.record_contested("doc.txt", local_facts, cloud_facts);
        // Keep-both outcome: canonical carries the cloud edit, the local
        // edit survives as a replicated conflict copy.
        for root in [&local, &cloud] {
            write(root, "doc.txt", &cloud_bytes);
            write(root, "doc~conflict-dev-1.txt", &local_bytes);
        }
        assert!(model.check(&local, &cloud).unwrap().is_empty());
        // Losing the conflict copy on both sides is a loss.
        fs::remove_file(local.join("doc~conflict-dev-1.txt")).unwrap();
        fs::remove_file(cloud.join("doc~conflict-dev-1.txt")).unwrap();
        let violations = model.check(&local, &cloud).unwrap();
        assert!(violations.iter().any(|v| v.kind == "loss"));
    }

    fn create(model: &mut Model, side: Side, path: &str, version: u64) -> Vec<u8> {
        let (bytes, facts) = expected(path, version, 100, side);
        model.record(
            side,
            &Op::Create {
                path: path.to_string(),
                size: SizeClass::Small,
            },
            Some(facts),
        );
        bytes
    }

    #[test]
    fn a_file_keeps_its_texts_since_the_last_phase_that_ended_right() {
        let mut model = Model::new(1, SyncMode::TwoWay);
        let texts = |versions: &[u64]| -> Vec<String> {
            let of = |version: &u64| expected("a.txt", *version, 100, Side::Local).1.sha256;
            versions.iter().map(of).collect()
        };
        let before = |model: &Model| model.expected("a.txt").expect("a file").before.clone();
        create(&mut model, Side::Local, "a.txt", 1);
        assert!(before(&model).is_empty());
        let save = |model: &mut Model, version: u64| {
            let path = "a.txt".to_string();
            let (_, facts) = expected("a.txt", version, 100, Side::Local);
            model.record(Side::Local, &Op::SameSizeEdit { path }, Some(facts));
        };
        for version in 2..=8 {
            save(&mut model, version);
        }
        assert_eq!(before(&model), texts(&[1, 2, 3, 4, 5, 6, 7]));
        model.forget_the_texts_before();
        assert!(before(&model).is_empty());
        save(&mut model, 9);
        assert_eq!(before(&model), texts(&[8]));
        let path = "a.txt".to_string();
        model.record(Side::Local, &Op::Delete { path }, None);
        create(&mut model, Side::Local, "a.txt", 10);
        assert!(before(&model).is_empty(), "another file has the name");
    }

    #[test]
    fn a_folder_rename_takes_every_file_under_it_and_nothing_else() {
        let mut model = Model::new(1, SyncMode::TwoWay);
        for (index, path) in ["a/x.txt", "a/sub/y.txt", "ab/z.txt", "b.txt"]
            .into_iter()
            .enumerate()
        {
            create(&mut model, Side::Local, path, index as u64 + 1);
        }
        let before = model.files.clone();
        model.record(
            Side::Cloud,
            &Op::RenameDir {
                from: "a".into(),
                to: "c".into(),
            },
            None,
        );
        let paths: Vec<&str> = model.files.keys().map(String::as_str).collect();
        assert_eq!(paths, ["ab/z.txt", "b.txt", "c/sub/y.txt", "c/x.txt"]);
        // Each file keeps its content, and the side that moved it is
        // its writer now.
        assert_eq!(
            model.files["c/sub/y.txt"].sha256,
            before["a/sub/y.txt"].sha256
        );
        assert_eq!(model.files["c/x.txt"].writer, Side::Cloud);
        assert_eq!(model.files["ab/z.txt"].writer, Side::Local);

        // A move into another folder, then a change of case only.
        model.record(
            Side::Local,
            &Op::MoveDir {
                from: "c/sub".into(),
                to: "ab/sub".into(),
            },
            None,
        );
        model.record(
            Side::Local,
            &Op::RenameDir {
                from: "ab".into(),
                to: "Ab".into(),
            },
            None,
        );
        let paths: Vec<&str> = model.files.keys().map(String::as_str).collect();
        assert_eq!(paths, ["Ab/sub/y.txt", "Ab/z.txt", "b.txt", "c/x.txt"]);
    }

    #[test]
    fn the_oracle_expects_the_files_of_a_renamed_folder_under_the_new_name() {
        let temp = TempDir::new().unwrap();
        let (local, cloud) = (temp.path().join("l"), temp.path().join("c"));
        let mut model = Model::new(1, SyncMode::TwoWay);
        let bytes = create(&mut model, Side::Local, "a/x.txt", 1);
        model.record(
            Side::Local,
            &Op::RenameDir {
                from: "a".into(),
                to: "c".into(),
            },
            None,
        );
        for root in [&local, &cloud] {
            write(root, "c/x.txt", &bytes);
        }
        assert!(model.check(&local, &cloud).unwrap().is_empty());

        // The cloud kept the old name: the file is lost there under the
        // new one, and the trees differ.
        fs::remove_dir_all(cloud.join("c")).unwrap();
        write(&cloud, "a/x.txt", &bytes);
        let violations = model.check(&local, &cloud).unwrap();
        let kinds: Vec<(&str, &str)> = violations
            .iter()
            .map(|v| (v.kind.as_str(), v.path.as_str()))
            .collect();
        assert!(kinds.contains(&("loss", "c/x.txt")), "{kinds:?}");
        assert!(kinds.contains(&("divergence", "a/x.txt")), "{kinds:?}");
    }

    #[test]
    fn a_folder_that_the_side_without_the_truth_moves_must_come_back() {
        let temp = TempDir::new().unwrap();
        let (local, cloud) = (temp.path().join("l"), temp.path().join("c"));
        let mut model = Model::new(1, SyncMode::PullOnly);
        let truth = create(&mut model, Side::Cloud, "a/x.txt", 1);
        // A local file that the mirror has to remove, in the same
        // folder.
        let extra = create(&mut model, Side::Local, "a/extra.txt", 2);
        model.record(
            Side::Local,
            &Op::MoveDir {
                from: "a".into(),
                to: "d/a".into(),
            },
            None,
        );
        let paths: Vec<&str> = model.files.keys().map(String::as_str).collect();
        assert_eq!(paths, ["a/x.txt"], "the truth stays where it was");
        let reverted: Vec<&str> = model.to_be_reverted.keys().map(String::as_str).collect();
        assert_eq!(reverted, ["d/a/extra.txt", "d/a/x.txt"]);

        // The daemon left the move on this device.
        write(&cloud, "a/x.txt", &truth);
        write(&local, "d/a/x.txt", &truth);
        write(&local, "d/a/extra.txt", &extra);
        let violations = model.check(&local, &cloud).unwrap();
        let kinds: Vec<(&str, &str)> = violations
            .iter()
            .map(|v| (v.kind.as_str(), v.path.as_str()))
            .collect();
        assert!(kinds.contains(&("not-reverted", "d/a/x.txt")), "{kinds:?}");
        assert!(
            kinds.contains(&("not-reverted", "d/a/extra.txt")),
            "{kinds:?}"
        );
        assert!(kinds.contains(&("loss", "a/x.txt")), "{kinds:?}");

        // The daemon put the folder back.
        fs::remove_dir_all(local.join("d")).unwrap();
        write(&local, "a/x.txt", &truth);
        assert!(model.check(&local, &cloud).unwrap().is_empty());
    }

    #[test]
    fn a_moved_copy_must_go_whether_it_holds_the_truth_or_a_write_not_undone() {
        let temp = TempDir::new().unwrap();
        let (local, cloud) = (temp.path().join("l"), temp.path().join("c"));
        let mut model = Model::new(1, SyncMode::PullOnly);
        let truth = create(&mut model, Side::Cloud, "a/x.txt", 1);
        // A local write over the truth that the daemon has not undone
        // when the folder moves.
        let write_back = create(&mut model, Side::Local, "a/x.txt", 2);
        model.record(
            Side::Local,
            &Op::RenameDir {
                from: "a".into(),
                to: "b".into(),
            },
            None,
        );

        // The daemon put the truth back and sent the moved copy to the
        // cloud: whichever content the copy holds, it must go.
        for copy in [&write_back, &truth] {
            for root in [&local, &cloud] {
                write(root, "a/x.txt", &truth);
                write(root, "b/x.txt", copy);
            }
            let violations = model.check(&local, &cloud).unwrap();
            assert!(
                violations
                    .iter()
                    .any(|v| v.kind == "not-reverted" && v.path == "b/x.txt"),
                "{violations:?}"
            );
        }

        // The write must stay gone from the old path too.
        fs::remove_dir_all(local.join("b")).unwrap();
        fs::remove_dir_all(cloud.join("b")).unwrap();
        assert!(model.check(&local, &cloud).unwrap().is_empty());
        write(&local, "a/x.txt", &write_back);
        assert!(
            model
                .check(&local, &cloud)
                .unwrap()
                .iter()
                .any(|v| v.kind == "not-reverted" && v.path == "a/x.txt")
        );
    }

    #[test]
    fn one_way_mode_expects_the_non_authoritative_write_to_be_undone() {
        let temp = TempDir::new().unwrap();
        let (local, cloud) = (temp.path().join("l"), temp.path().join("c"));
        let mut model = Model::new(1, SyncMode::PullOnly);
        let (truth, truth_facts) = expected("doc.txt", 1, 100, Side::Cloud);
        model.record(
            Side::Cloud,
            &Op::Create {
                path: "doc.txt".into(),
                size: SizeClass::Small,
            },
            Some(truth_facts),
        );
        let (edit, edit_facts) = expected("doc.txt", 2, 100, Side::Local);
        model.record(
            Side::Local,
            &Op::Overwrite {
                path: "doc.txt".into(),
                size: SizeClass::Small,
            },
            Some(edit_facts),
        );
        write(&cloud, "doc.txt", &truth);
        write(&local, "doc.txt", &edit);
        let violations = model.check(&local, &cloud).unwrap();
        assert!(
            violations.iter().any(|v| v.kind == "not-reverted"),
            "{violations:?}"
        );
        write(&local, "doc.txt", &truth);
        assert!(model.check(&local, &cloud).unwrap().is_empty());
    }

    /// A model whose file `a.txt` both sides hold, at the start of a
    /// phase after a clean one.
    fn synced_file(temp: &TempDir) -> (Model, std::path::PathBuf, std::path::PathBuf) {
        let (local, cloud) = (temp.path().join("l"), temp.path().join("c"));
        let mut model = Model::new(1, SyncMode::TwoWay);
        let (bytes, facts) = expected("a.txt", 1, 100, Side::Local);
        model.record(
            Side::Local,
            &Op::Create {
                path: "a.txt".into(),
                size: SizeClass::Small,
            },
            Some(facts),
        );
        write(&local, "a.txt", &bytes);
        write(&cloud, "a.txt", &bytes);
        model.begin_phase(true, BTreeSet::new());
        (model, local, cloud)
    }

    fn named(violations: &[Violation]) -> Vec<(&str, &str)> {
        violations
            .iter()
            .map(|v| (v.kind.as_str(), v.path.as_str()))
            .collect()
    }

    fn tree_of(root: &Path) -> BTreeMap<String, FileFacts> {
        let oracle = TreeOracle::new(&OracleOptions {
            extra_ignore_rules: Vec::new(),
            compare_mode: false,
        })
        .unwrap();
        oracle.snapshot(root).unwrap().0
    }

    #[test]
    fn a_synced_file_that_comes_back_after_its_removal_is_a_violation() {
        let temp = TempDir::new().unwrap();

        // A delete on the local side, and the file back on both sides.
        let (mut model, local, cloud) = synced_file(&temp);
        model.record(
            Side::Local,
            &Op::Delete {
                path: "a.txt".into(),
            },
            None,
        );
        let violations = model.check(&local, &cloud).unwrap();
        assert_eq!(named(&violations), [("came-back", "a.txt")]);
        assert!(model.check_and_list(&local, &cloud).unwrap().1.is_empty());
        fs::remove_file(local.join("a.txt")).unwrap();
        fs::remove_file(cloud.join("a.txt")).unwrap();
        assert!(model.check(&local, &cloud).unwrap().is_empty());

        // The workload makes the path again: the file is the model's.
        let (bytes, facts) = expected("a.txt", 2, 100, Side::Cloud);
        model.record(
            Side::Cloud,
            &Op::Create {
                path: "a.txt".into(),
                size: SizeClass::Small,
            },
            Some(facts),
        );
        write(&local, "a.txt", &bytes);
        write(&cloud, "a.txt", &bytes);
        assert!(model.check(&local, &cloud).unwrap().is_empty());

        // The old name of a renamed file, back on the cloud side only.
        let temp = TempDir::new().unwrap();
        let (mut model, local, cloud) = synced_file(&temp);
        model.record(
            Side::Local,
            &Op::Rename {
                from: "a.txt".into(),
                to: "b.txt".into(),
            },
            None,
        );
        fs::rename(local.join("a.txt"), local.join("b.txt")).unwrap();
        fs::copy(cloud.join("a.txt"), cloud.join("b.txt")).unwrap();
        let violations = model.check(&local, &cloud).unwrap();
        assert!(
            named(&violations).contains(&("came-back", "a.txt")),
            "{violations:?}"
        );
    }

    #[test]
    fn a_removal_that_the_sync_index_could_not_prove_may_be_undone() {
        // The file entered the model in this phase.
        let temp = TempDir::new().unwrap();
        let (mut model, local, cloud) = synced_file(&temp);
        let (bytes, facts) = expected("new.txt", 2, 100, Side::Local);
        model.record(
            Side::Local,
            &Op::Create {
                path: "new.txt".into(),
                size: SizeClass::Small,
            },
            Some(facts),
        );
        model.record(
            Side::Local,
            &Op::Delete {
                path: "new.txt".into(),
            },
            None,
        );
        write(&local, "new.txt", &bytes);
        write(&cloud, "new.txt", &bytes);
        assert!(model.check(&local, &cloud).unwrap().is_empty());
        let listed = model.check_and_list(&local, &cloud).unwrap().1;
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].path, "new.txt");
        assert!(listed[0].reason.contains("entered the model"));
        // Listed from the side that holds it, also when the trees differ.
        fs::remove_file(local.join("new.txt")).unwrap();
        let (violations, listed) = model.check_and_list(&local, &cloud).unwrap();
        assert_eq!(named(&violations), [("divergence", "new.txt")]);
        assert_eq!(listed.len(), 1);

        // The phase before did not converge clean.
        let temp = TempDir::new().unwrap();
        let (mut model, local, cloud) = synced_file(&temp);
        model.begin_phase(false, BTreeSet::new());
        model.record(
            Side::Local,
            &Op::Delete {
                path: "a.txt".into(),
            },
            None,
        );
        assert!(model.check(&local, &cloud).unwrap().is_empty());
        assert!(
            model.check_and_list(&local, &cloud).unwrap().1[0]
                .reason
                .contains("did not converge")
        );

        // The phase before ended with a violation on this path, and on
        // no other.
        let temp = TempDir::new().unwrap();
        let (mut model, local, cloud) = synced_file(&temp);
        model.begin_phase(true, BTreeSet::from(["a.txt".to_string()]));
        model.record(
            Side::Local,
            &Op::Delete {
                path: "a.txt".into(),
            },
            None,
        );
        assert!(model.check(&local, &cloud).unwrap().is_empty());
        assert!(
            model.check_and_list(&local, &cloud).unwrap().1[0]
                .reason
                .contains("violation on it")
        );

        // The other side changed the file before this side removed it.
        let temp = TempDir::new().unwrap();
        let (mut model, local, cloud) = synced_file(&temp);
        let (bytes, facts) = expected("a.txt", 2, 120, Side::Cloud);
        model.record(
            Side::Cloud,
            &Op::Overwrite {
                path: "a.txt".into(),
                size: SizeClass::Small,
            },
            Some(facts),
        );
        model.record(
            Side::Local,
            &Op::Delete {
                path: "a.txt".into(),
            },
            None,
        );
        write(&local, "a.txt", &bytes);
        write(&cloud, "a.txt", &bytes);
        assert!(model.check(&local, &cloud).unwrap().is_empty());
        assert!(
            model.check_and_list(&local, &cloud).unwrap().1[0]
                .reason
                .contains("other side")
        );
    }

    #[test]
    fn a_removal_that_converged_must_never_come_back() {
        let temp = TempDir::new().unwrap();
        let (mut model, local, cloud) = synced_file(&temp);
        let (bytes, facts) = expected("new.txt", 2, 100, Side::Local);
        model.record(
            Side::Local,
            &Op::Create {
                path: "new.txt".into(),
                size: SizeClass::Small,
            },
            Some(facts),
        );
        model.record(
            Side::Local,
            &Op::Delete {
                path: "new.txt".into(),
            },
            None,
        );

        // The phase ends with the file gone on both sides.
        model.settle_removals(&tree_of(&local));
        model.begin_phase(true, BTreeSet::new());
        write(&local, "new.txt", &bytes);
        write(&cloud, "new.txt", &bytes);
        let violations = model.check(&local, &cloud).unwrap();
        assert_eq!(named(&violations), [("came-back", "new.txt")]);
    }
}
