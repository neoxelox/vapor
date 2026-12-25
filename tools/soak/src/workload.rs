//! Seeded workload: the operations a user (or another device) performs
//! on one side of the sync, and the content each version carries.
//!
//! Content is derived from `(seed, path, version)`, so the model never
//! stores bytes: any version can be regenerated to compare hashes, and
//! every file starts with a header line that names its origin, which
//! makes a preserved sandbox readable by hand.

use std::fs;
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};

use crate::Failure;
use crate::rng::Rng;

/// Which replica an operation is applied to.
#[derive(Clone, Copy, Debug, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Side {
    Local,
    Cloud,
}

impl Side {
    pub fn label(self) -> &'static str {
        match self {
            Side::Local => "local",
            Side::Cloud => "cloud",
        }
    }

    pub fn other(self) -> Side {
        match self {
            Side::Local => Side::Cloud,
            Side::Cloud => Side::Local,
        }
    }
}

/// Size class of a file the workload writes.
#[derive(Clone, Copy, Debug, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SizeClass {
    /// 64 bytes to 8 KiB: config files, notes, source.
    Small,
    /// 64 KiB to 1 MiB: documents, images.
    Medium,
    /// `large_bytes` from the load shape: a chunked transfer.
    Large,
}

/// One operation on one side. Paths are slash-separated and relative to
/// the side's root.
#[derive(Clone, Debug, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(tag = "op", rename_all = "kebab-case")]
pub enum Op {
    Create {
        path: String,
        size: SizeClass,
    },
    /// Rewrite with new content of the same class (size may change).
    Overwrite {
        path: String,
        size: SizeClass,
    },
    /// Rewrite keeping the exact byte count: invisible to a size check.
    SameSizeEdit {
        path: String,
    },
    Append {
        path: String,
        bytes: u64,
    },
    Rename {
        from: String,
        to: String,
    },
    /// Move into another (possibly new) directory.
    Move {
        from: String,
        to: String,
    },
    Delete {
        path: String,
    },
    /// Remove a whole directory subtree.
    DeleteTree {
        dir: String,
    },
    /// Remove a file and put it back after a pause, with the same bytes
    /// and the same modification time: a removal the user undoes.
    Restore {
        path: String,
        pause_ms: u64,
    },
    Mkdir {
        dir: String,
    },
    /// Flip the executable bit (Unix only; a no-op elsewhere).
    Chmod {
        path: String,
        executable: bool,
    },
    /// Give a folder with files another name in the same place, or
    /// change only the case of its name.
    RenameDir {
        from: String,
        to: String,
    },
    /// Move a folder with files into another (possibly new) folder.
    MoveDir {
        from: String,
        to: String,
    },
}

impl Op {
    pub fn kind(&self) -> &'static str {
        match self {
            Op::Create { .. } => "create",
            Op::Overwrite { .. } => "overwrite",
            Op::SameSizeEdit { .. } => "same-size-edit",
            Op::Append { .. } => "append",
            Op::Rename { from, to } if case_only(from, to) => "case-rename",
            Op::Rename { .. } => "rename",
            Op::Move { .. } => "move",
            Op::Delete { .. } => "delete",
            Op::DeleteTree { .. } => "delete-tree",
            Op::Restore { .. } => "restore",
            Op::Mkdir { .. } => "mkdir",
            Op::Chmod { .. } => "chmod",
            Op::RenameDir { from, to } if case_only(from, to) => "case-rename-dir",
            Op::RenameDir { .. } => "rename-dir",
            Op::MoveDir { .. } => "move-dir",
        }
    }
}

/// Load shape: how often each operation is picked and how big files
/// get. Percentages are relative weights.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct LoadShape {
    pub name: String,
    pub create: u32,
    pub overwrite: u32,
    pub same_size_edit: u32,
    pub append: u32,
    pub rename: u32,
    /// A rename that changes only the case of a file name.
    pub case_rename: u32,
    pub mv: u32,
    pub delete: u32,
    pub delete_tree: u32,
    pub restore: u32,
    pub mkdir: u32,
    pub chmod: u32,
    /// A folder with files gets another name in the same place.
    pub rename_dir: u32,
    /// A folder gets a name that differs in case only.
    pub case_rename_dir: u32,
    /// A folder with files moves into another folder.
    pub move_dir: u32,
    pub small: u32,
    pub medium: u32,
    pub large: u32,
    pub large_bytes: u64,
    /// Upper bound on live files the generator keeps per side; above it
    /// creates are replaced by edits and deletes.
    pub max_files: usize,
    /// Directory depth the generator nests into.
    pub max_depth: usize,
    /// Pause between operations, milliseconds (0 = burst).
    pub op_interval_ms: u64,
    /// Files of the folder that one storm of each churn phase rewrites
    /// (0 = no storm). Above the daemon's storm threshold, so the
    /// daemon takes the folder in as one scan.
    pub storm_files: usize,
}

impl LoadShape {
    pub fn named(name: &str) -> Option<Self> {
        // The load of the perf gate's soak cell. Its budgets were
        // measured with exactly this stream of operations, so it keeps
        // no storm and no folder operation.
        let steady = Self {
            name: name.to_string(),
            create: 30,
            overwrite: 20,
            same_size_edit: 8,
            append: 8,
            rename: 8,
            case_rename: 3,
            mv: 6,
            delete: 10,
            delete_tree: 2,
            restore: 3,
            mkdir: 4,
            chmod: 4,
            rename_dir: 0,
            case_rename_dir: 0,
            move_dir: 0,
            small: 70,
            medium: 28,
            large: 2,
            large_bytes: 24 * 1024 * 1024,
            max_files: 400,
            max_depth: 4,
            op_interval_ms: 400,
            storm_files: 0,
        };
        // A storm folder counts against `max_files`; the cap grows by
        // its size so the rest of the tree keeps its size.
        let storm_files = 240;
        let mixed = Self {
            rename_dir: 2,
            case_rename_dir: 1,
            move_dir: 2,
            max_files: steady.max_files + storm_files,
            storm_files,
            ..steady.clone()
        };
        Some(match name {
            "steady" => steady,
            "mixed" => mixed,
            "trickle" => Self {
                op_interval_ms: 3_000,
                max_files: 120,
                storm_files: 0,
                ..mixed
            },
            "coding" => Self {
                create: 15,
                overwrite: 45,
                same_size_edit: 15,
                append: 10,
                rename: 5,
                case_rename: 2,
                mv: 2,
                delete: 6,
                delete_tree: 0,
                restore: 2,
                mkdir: 2,
                chmod: 0,
                rename_dir: 1,
                case_rename_dir: 1,
                move_dir: 1,
                small: 95,
                medium: 5,
                large: 0,
                max_files: 300 + storm_files,
                op_interval_ms: 150,
                ..mixed
            },
            "bulk" => Self {
                create: 80,
                overwrite: 5,
                same_size_edit: 0,
                append: 0,
                rename: 3,
                case_rename: 1,
                mv: 2,
                delete: 5,
                delete_tree: 1,
                restore: 1,
                mkdir: 4,
                chmod: 0,
                rename_dir: 1,
                case_rename_dir: 1,
                move_dir: 1,
                small: 100,
                medium: 0,
                large: 0,
                max_files: 5_000,
                max_depth: 5,
                op_interval_ms: 20,
                ..mixed
            },
            "large" => Self {
                create: 50,
                overwrite: 30,
                same_size_edit: 0,
                append: 5,
                rename: 5,
                case_rename: 2,
                mv: 0,
                delete: 10,
                delete_tree: 0,
                restore: 5,
                mkdir: 0,
                chmod: 0,
                rename_dir: 2,
                case_rename_dir: 1,
                move_dir: 1,
                small: 0,
                medium: 20,
                large: 80,
                large_bytes: 96 * 1024 * 1024,
                max_files: 12,
                op_interval_ms: 2_000,
                storm_files: 0,
                ..mixed
            },
            // The driver takes its rounds from `crate::person`, and none of these
            // weights.
            "person" => Self {
                op_interval_ms: 0,
                storm_files: 0,
                ..mixed
            },
            _ => return None,
        })
    }

    pub fn known_names() -> &'static [&'static str] {
        &[
            "mixed", "steady", "trickle", "coding", "bulk", "large", "person",
        ]
    }

    /// Whether the shape gives folders another name or place.
    pub fn moves_folders(&self) -> bool {
        self.rename_dir + self.case_rename_dir + self.move_dir > 0
    }

    /// The same shape restricted to creates and directories, for the
    /// seed phase that populates the tree.
    pub fn seeding(&self) -> Self {
        Self {
            name: format!("{}-seed", self.name),
            create: 90,
            overwrite: 0,
            same_size_edit: 0,
            append: 0,
            rename: 0,
            case_rename: 0,
            mv: 0,
            delete: 0,
            delete_tree: 0,
            restore: 0,
            mkdir: 10,
            chmod: 0,
            rename_dir: 0,
            case_rename_dir: 0,
            move_dir: 0,
            op_interval_ms: self.op_interval_ms.min(100),
            ..self.clone()
        }
    }

    fn pick_size(&self, rng: &mut Rng) -> SizeClass {
        let total = u64::from(self.small + self.medium + self.large);
        let roll = rng.below(total.max(1));
        if roll < u64::from(self.small) {
            SizeClass::Small
        } else if roll < u64::from(self.small + self.medium) {
            SizeClass::Medium
        } else {
            SizeClass::Large
        }
    }
}

/// Byte length for a size class, deterministic in the version.
pub fn size_for(class: SizeClass, shape: &LoadShape, rng: &mut Rng) -> u64 {
    match class {
        SizeClass::Small => 64 + rng.below(8 * 1024 - 64),
        SizeClass::Medium => 64 * 1024 + rng.below(1024 * 1024 - 64 * 1024),
        SizeClass::Large => shape.large_bytes,
    }
}

/// The bytes of `path` at `version`. The header line names the origin;
/// the rest is a keyed pseudo-random stream, so two versions never
/// share content and the file is incompressible enough to behave like
/// real data in transfer.
pub fn content_for(seed: u64, path: &str, version: u64, size: u64) -> Vec<u8> {
    let header = format!("vapor-soak seed={seed} path={path} version={version} size={size}\n");
    let mut bytes = Vec::with_capacity(size as usize);
    bytes.extend_from_slice(header.as_bytes());
    if bytes.len() as u64 > size {
        bytes.truncate(size as usize);
        return bytes;
    }
    let key = {
        let mut hasher = Sha256::new();
        hasher.update(seed.to_le_bytes());
        hasher.update(path.as_bytes());
        hasher.update(version.to_le_bytes());
        let digest = hasher.finalize();
        u64::from_le_bytes(digest[..8].try_into().expect("8 bytes"))
    };
    let mut rng = Rng::new(key);
    while (bytes.len() as u64) < size {
        let word = rng.next_u64().to_le_bytes();
        let remaining = (size as usize) - bytes.len();
        bytes.extend_from_slice(&word[..remaining.min(8)]);
    }
    bytes
}

pub fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    digest.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// An operation that did not apply.
#[derive(Debug)]
pub struct NotApplied {
    pub failure: Failure,
    /// The operation removed the file at its path before it failed: a
    /// restore whose write did not land. The tree then holds a plain
    /// deletion that the workload made. With this unset the tree is as
    /// the operation found it, so a file that is missing was missing
    /// before, and the workload did not remove it.
    pub removed_its_file: bool,
}

/// Applies an operation to a real directory tree. Returns the number of
/// files touched (a tree delete counts every file it removed).
pub fn apply(
    root: &Path,
    op: &Op,
    seed: u64,
    version: u64,
    size: u64,
) -> Result<usize, NotApplied> {
    let mut removed_its_file = false;
    apply_to_tree(root, op, seed, version, size, &mut removed_its_file).map_err(|failure| {
        NotApplied {
            failure,
            removed_its_file,
        }
    })
}

fn apply_to_tree(
    root: &Path,
    op: &Op,
    seed: u64,
    version: u64,
    size: u64,
    removed_its_file: &mut bool,
) -> Result<usize, Failure> {
    let full = |relative: &str| -> PathBuf {
        let mut path = root.to_path_buf();
        for segment in relative.split('/') {
            path.push(segment);
        }
        path
    };
    match op {
        Op::Create { path, .. } | Op::Overwrite { path, .. } => {
            let target = full(path);
            if let Some(parent) = target.parent() {
                fs::create_dir_all(parent)?;
            }
            write_atomically(&target, &content_for(seed, path, version, size))?;
            Ok(1)
        }
        Op::SameSizeEdit { path } => {
            let target = full(path);
            let current = fs::metadata(&target)?.len();
            write_atomically(&target, &content_for(seed, path, version, current))?;
            Ok(1)
        }
        Op::Append { path, bytes } => {
            let target = full(path);
            let mut file = fs::OpenOptions::new().append(true).open(&target)?;
            use std::io::Write;
            let tail = content_for(seed, &format!("{path}#append"), version, *bytes);
            file.write_all(&tail)?;
            file.sync_all()?;
            Ok(1)
        }
        Op::Rename { from, to } | Op::Move { from, to } => {
            // A move can pick the folder that holds the file already.
            if from == to {
                return Err(Failure::new(format!("{to} is in that folder already")));
            }
            let destination = full(to);
            // rename(2) replaces a file at the new name, and on a volume
            // that folds case it replaces one of another spelling that
            // the model holds apart. A user's file manager asks first,
            // so the workload never replaces.
            if !case_only(from, to) && fs::symlink_metadata(&destination).is_ok() {
                return Err(Failure::new(format!("{to} exists already")));
            }
            if let Some(parent) = destination.parent() {
                fs::create_dir_all(parent)?;
            }
            fs::rename(full(from), destination)?;
            Ok(1)
        }
        Op::Delete { path } => {
            fs::remove_file(full(path))?;
            Ok(1)
        }
        Op::DeleteTree { dir } => {
            let target = full(dir);
            let count = count_files(&target);
            fs::remove_dir_all(&target)?;
            Ok(count)
        }
        Op::Restore { path, pause_ms } => {
            let target = full(path);
            let bytes = fs::read(&target)?;
            let modified = fs::metadata(&target)?.modified()?;
            fs::remove_file(&target)?;
            *removed_its_file = true;
            std::thread::sleep(std::time::Duration::from_millis(*pause_ms));
            // What a restore from the trash leaves: the old bytes under
            // the old name, with the old modification time.
            write_atomically(&target, &bytes)?;
            fs::File::options()
                .write(true)
                .open(&target)?
                .set_modified(modified)?;
            Ok(1)
        }
        Op::Mkdir { dir } => {
            fs::create_dir_all(full(dir))?;
            Ok(0)
        }
        Op::Chmod { path, executable } => {
            set_executable(&full(path), *executable)?;
            Ok(1)
        }
        Op::RenameDir { from, to } | Op::MoveDir { from, to } => {
            let source = full(from);
            let destination = full(to);
            if !source.is_dir() {
                return Err(Failure::new(format!("{from} is not a folder")));
            }
            // rename(2) replaces an empty folder at the new name. A user
            // who moves a folder onto a name that is taken is asked
            // first, so the workload never does.
            if !case_only(from, to) && fs::symlink_metadata(&destination).is_ok() {
                return Err(Failure::new(format!("{to} exists already")));
            }
            if let Some(parent) = destination.parent() {
                fs::create_dir_all(parent)?;
            }
            fs::rename(&source, &destination)?;
            Ok(count_files(&destination))
        }
    }
}

/// Writes one file of a storm: a new file of `size` bytes, or, with no
/// size, the file at `path` again with the byte count it has now.
/// Returns the bytes it wrote. The caller reads nothing back: on the
/// side that is not the truth of a one-way mode the daemon can move
/// the file away the moment it lands.
pub fn storm_write(
    root: &Path,
    path: &str,
    seed: u64,
    version: u64,
    size: Option<u64>,
) -> Result<Vec<u8>, Failure> {
    let mut target = root.to_path_buf();
    for segment in path.split('/') {
        target.push(segment);
    }
    let size = match size {
        Some(size) => {
            if let Some(parent) = target.parent() {
                fs::create_dir_all(parent)?;
            }
            size
        }
        None => fs::metadata(&target)?.len(),
    };
    let bytes = content_for(seed, path, version, size);
    write_atomically(&target, &bytes)?;
    Ok(bytes)
}

/// Writes through a temp file and a rename, like a careful editor, so
/// the watcher never sees a half-written payload. The temp name ends
/// in `.tmp`, which the daemon and the oracle both ignore by default,
/// and a write that fails (a full disk) takes its half-written temp
/// with it, so nothing the model never recorded is left for the
/// daemon to sync.
pub(crate) fn write_atomically(target: &Path, bytes: &[u8]) -> Result<(), Failure> {
    write_atomically_over(target, bytes).map(drop)
}

/// Gives the file that had the name when the new one took it.
pub(crate) fn write_atomically_over(
    target: &Path,
    bytes: &[u8],
) -> Result<Option<fs::File>, Failure> {
    let parent = target
        .parent()
        .ok_or_else(|| Failure::new("target has no parent"))?;
    let name = target
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| Failure::new("target has no name"))?;
    let temp = parent.join(format!(".soak-write-{name}.tmp"));
    let written = fs::write(&temp, bytes).and_then(|()| {
        let before = fs::File::open(target).ok();
        fs::rename(&temp, target).map(|()| before)
    });
    written.map_err(|error| {
        let _ = fs::remove_file(&temp);
        error.into()
    })
}

fn count_files(root: &Path) -> usize {
    let mut count = 0;
    let mut pending = vec![root.to_path_buf()];
    while let Some(directory) = pending.pop() {
        let Ok(entries) = fs::read_dir(&directory) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                pending.push(path);
            } else {
                count += 1;
            }
        }
    }
    count
}

pub fn set_executable(path: &Path, executable: bool) -> Result<(), Failure> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut permissions = fs::metadata(path)?.permissions();
        let mode = permissions.mode() & 0o777;
        let new_mode = if executable {
            mode | 0o111
        } else {
            mode & !0o111
        };
        permissions.set_mode(new_mode);
        fs::set_permissions(path, permissions)?;
    }
    #[cfg(not(unix))]
    {
        let _ = (path, executable);
    }
    Ok(())
}

/// Picks the next operation for a side given the files it currently
/// owns. `owned` are the relative paths of files the generator may
/// touch on this side; `dirs` the directories it may move into, and
/// the folders it may rename, move, or remove.
pub fn next_op(
    rng: &mut Rng,
    shape: &LoadShape,
    owned: &[String],
    dirs: &[String],
    live_files: usize,
) -> Op {
    let total = shape.create
        + shape.overwrite
        + shape.same_size_edit
        + shape.append
        + shape.rename
        + shape.case_rename
        + shape.mv
        + shape.delete
        + shape.delete_tree
        + shape.restore
        + shape.mkdir
        + shape.chmod
        + shape.rename_dir
        + shape.case_rename_dir
        + shape.move_dir;
    let mut roll = rng.below(u64::from(total.max(1))) as u32;
    let weights = [
        ("create", shape.create),
        ("overwrite", shape.overwrite),
        ("same-size-edit", shape.same_size_edit),
        ("append", shape.append),
        ("rename", shape.rename),
        ("case-rename", shape.case_rename),
        ("move", shape.mv),
        ("delete", shape.delete),
        ("delete-tree", shape.delete_tree),
        ("restore", shape.restore),
        ("mkdir", shape.mkdir),
        ("chmod", shape.chmod),
        // Last, so a shape that gives them no weight draws the stream
        // it drew before they existed.
        ("rename-dir", shape.rename_dir),
        ("case-rename-dir", shape.case_rename_dir),
        ("move-dir", shape.move_dir),
    ];
    let mut chosen = "create";
    for (name, weight) in weights {
        if roll < weight {
            chosen = name;
            break;
        }
        roll -= weight;
    }
    // Without files to edit, or above the file cap, the choice is forced.
    if owned.is_empty() && chosen != "mkdir" {
        chosen = "create";
    }
    if chosen == "create" && live_files >= shape.max_files && !owned.is_empty() {
        chosen = "overwrite";
    }
    match chosen {
        "create" => Op::Create {
            path: new_path(rng, dirs, shape.max_depth),
            size: shape.pick_size(rng),
        },
        "overwrite" => Op::Overwrite {
            path: rng.pick(owned).clone(),
            size: shape.pick_size(rng),
        },
        "same-size-edit" => Op::SameSizeEdit {
            path: rng.pick(owned).clone(),
        },
        "append" => Op::Append {
            path: rng.pick(owned).clone(),
            bytes: 16 + rng.below(4096),
        },
        "rename" => {
            let from = rng.pick(owned).clone();
            let parent = parent_of(&from);
            let to = with_extension_of(&join(&parent, &rng.name("renamed")), &from);
            Op::Rename { from, to }
        }
        "case-rename" => {
            let from = rng.pick(owned).clone();
            let to = case_toggled(&from);
            Op::Rename { from, to }
        }
        "restore" => Op::Restore {
            path: rng.pick(owned).clone(),
            // From inside the daemon's debounce window to well past it.
            pause_ms: 500 + rng.below(3_500),
        },
        "move" => {
            let from = rng.pick(owned).clone();
            let target_dir = if dirs.is_empty() || rng.chance(30) {
                rng.name("moved-dir")
            } else {
                rng.pick(dirs).clone()
            };
            let name = from.rsplit('/').next().unwrap_or(&from).to_string();
            Op::Move {
                from,
                to: join(&target_dir, &name),
            }
        }
        "delete" => Op::Delete {
            path: rng.pick(owned).clone(),
        },
        "delete-tree" => {
            // Only a directory the generator owns entirely.
            let candidates: Vec<&String> = dirs.iter().filter(|dir| !dir.is_empty()).collect();
            if candidates.is_empty() {
                Op::Delete {
                    path: rng.pick(owned).clone(),
                }
            } else {
                Op::DeleteTree {
                    dir: (*rng.pick(&candidates)).clone(),
                }
            }
        }
        "mkdir" => {
            let parent = if dirs.is_empty() || rng.chance(50) {
                String::new()
            } else {
                rng.pick(dirs).clone()
            };
            Op::Mkdir {
                dir: join(&parent, &rng.name("dir")),
            }
        }
        "rename-dir" | "case-rename-dir" | "move-dir" => folder_op(rng, chosen, owned, dirs),
        _ => Op::Chmod {
            path: rng.pick(owned).clone(),
            executable: rng.chance(50),
        },
    }
}

/// A rename or a move of a folder that holds files. `dirs` are the
/// folders of the files the side owns. With no folder, a file moves
/// into a new folder, which gives the next folder operation one.
fn folder_op(rng: &mut Rng, chosen: &str, owned: &[String], dirs: &[String]) -> Op {
    let candidates: Vec<&String> = dirs.iter().filter(|dir| !dir.is_empty()).collect();
    if candidates.is_empty() {
        let from = rng.pick(owned).clone();
        let name = from.rsplit('/').next().unwrap_or(&from).to_string();
        return Op::Move {
            from,
            to: join(&rng.name("moved-dir"), &name),
        };
    }
    let from = (*rng.pick(&candidates)).clone();
    match chosen {
        "rename-dir" => {
            let to = join(&parent_of(&from), &rng.name("renamed-dir"));
            Op::RenameDir { from, to }
        }
        "case-rename-dir" => {
            let to = case_toggled(&from);
            Op::RenameDir { from, to }
        }
        _ => {
            // Never into itself, into a folder under it, or into the
            // folder that holds it already.
            let parent = parent_of(&from);
            let inside = format!("{from}/");
            let targets: Vec<&String> = candidates
                .iter()
                .copied()
                .filter(|dir| **dir != from && !dir.starts_with(&inside) && **dir != parent)
                .collect();
            let target = if targets.is_empty() || rng.chance(30) {
                rng.name("moved-dir")
            } else {
                (*rng.pick(&targets)).clone()
            };
            let name = from.rsplit('/').next().unwrap_or(&from).to_string();
            Op::MoveDir {
                to: join(&target, &name),
                from,
            }
        }
    }
}

/// Whether two paths differ in the case of their letters only.
pub fn case_only(from: &str, to: &str) -> bool {
    from != to && from.to_lowercase() == to.to_lowercase()
}

/// One storm: a folder of files that the side writes again and again,
/// in passes, so that the daemon takes the folder in as one scan while
/// the transfers of its files run.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Storm {
    pub dir: String,
    /// The files of the folder, in the order each pass writes them.
    pub files: Vec<String>,
    /// The sizes of the files that pass 0 creates. Empty when the
    /// folder exists and pass 0 rewrites its files.
    pub sizes: Vec<u64>,
    /// The passes after pass 0. Each rewrites every file and keeps its
    /// byte count.
    pub passes: u32,
    /// The pause between two of those passes, milliseconds.
    pub gap_ms: u64,
}

impl Storm {
    pub fn fresh(&self) -> bool {
        !self.sizes.is_empty()
    }
}

/// Plans the storm of a phase. A folder of the side that holds enough
/// files for the daemon's storm threshold takes the storm again;
/// otherwise the storm makes a new folder of `storm_files` small files.
/// Every draw happens here, before the storm writes anything, so the
/// moment the daemon sets for a pass changes no draw.
pub fn plan_storm(rng: &mut Rng, shape: &LoadShape, owned: &[String]) -> Storm {
    let threshold = vapor_shared::constants::engine::STORM_DIRECTORY_UNIQUE_PATHS_THRESHOLD;
    let mut by_folder: std::collections::BTreeMap<String, Vec<String>> =
        std::collections::BTreeMap::new();
    for path in owned {
        let parent = parent_of(path);
        // The daemon compacts folders below the root only.
        if !parent.is_empty() {
            by_folder.entry(parent).or_default().push(path.clone());
        }
    }
    let mut reuse: Option<(String, Vec<String>)> = None;
    for (dir, files) in by_folder {
        let larger = reuse
            .as_ref()
            .is_none_or(|(_, best)| files.len() > best.len());
        if files.len() >= threshold && larger {
            reuse = Some((dir, files));
        }
    }
    let (dir, files, sizes) = match reuse {
        Some((dir, files)) => (dir, files, Vec::new()),
        None => {
            let dir = rng.name("storm");
            // The folder's tag in each name keeps the files of two
            // storms apart when a move brings them into one folder.
            let tag = dir.trim_start_matches("storm-");
            let files: Vec<String> = (0..shape.storm_files)
                .map(|index| format!("{dir}/gen-{tag}-{index:03}.txt"))
                .collect();
            let sizes = files
                .iter()
                .map(|_| size_for(SizeClass::Small, shape, rng))
                .collect();
            (dir, files, sizes)
        }
    };
    Storm {
        dir,
        files,
        sizes,
        passes: 3 + rng.below(4) as u32,
        gap_ms: 100 + rng.below(300),
    }
}

fn new_path(rng: &mut Rng, dirs: &[String], max_depth: usize) -> String {
    let extensions = [
        "txt", "md", "rs", "json", "yaml", "csv", "png", "pdf", "bin", "log2", "dat",
    ];
    let name = format!("{}.{}", rng.name("file"), rng.pick(&extensions));
    if dirs.is_empty() || rng.chance(25) {
        return name;
    }
    let dir = rng.pick(dirs);
    if dir.matches('/').count() + 1 >= max_depth {
        return name;
    }
    join(dir, &name)
}

/// The path with the case of the first letter of its file name
/// swapped. On a volume that folds case the result names the same
/// file, so a rename to it changes the spelling and nothing else.
fn case_toggled(path: &str) -> String {
    let name_start = path.rfind('/').map_or(0, |index| index + 1);
    let mut toggled = String::with_capacity(path.len());
    toggled.push_str(&path[..name_start]);
    let mut swapped = false;
    for character in path[name_start..].chars() {
        if !swapped && character.is_ascii_alphabetic() {
            swapped = true;
            toggled.push(if character.is_ascii_lowercase() {
                character.to_ascii_uppercase()
            } else {
                character.to_ascii_lowercase()
            });
        } else {
            toggled.push(character);
        }
    }
    toggled
}

fn parent_of(path: &str) -> String {
    match path.rfind('/') {
        Some(index) => path[..index].to_string(),
        None => String::new(),
    }
}

fn join(dir: &str, name: &str) -> String {
    if dir.is_empty() {
        name.to_string()
    } else {
        format!("{dir}/{name}")
    }
}

fn with_extension_of(path: &str, source: &str) -> String {
    match source.rsplit_once('.') {
        Some((_, extension)) if !extension.contains('/') => format!("{path}.{extension}"),
        _ => path.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn content_is_deterministic_per_seed_path_and_version() {
        let a = content_for(1, "a/b.txt", 3, 5000);
        let b = content_for(1, "a/b.txt", 3, 5000);
        let c = content_for(1, "a/b.txt", 4, 5000);
        assert_eq!(a, b);
        assert_ne!(a, c);
        assert_eq!(a.len(), 5000);
        assert!(a.starts_with(b"vapor-soak seed=1 path=a/b.txt version=3 size=5000\n"));
    }

    #[test]
    fn tiny_sizes_truncate_the_header_instead_of_overflowing() {
        assert_eq!(content_for(9, "x", 1, 10).len(), 10);
    }

    #[test]
    fn generator_only_edits_files_it_owns() {
        let shape = LoadShape::named("mixed").expect("shape");
        let mut rng = Rng::new(5);
        let owned = vec!["a.txt".to_string(), "d/b.txt".to_string()];
        let dirs = vec!["d".to_string()];
        for _ in 0..500 {
            let op = next_op(&mut rng, &shape, &owned, &dirs, 2);
            match &op {
                Op::Overwrite { path, .. }
                | Op::SameSizeEdit { path }
                | Op::Append { path, .. }
                | Op::Delete { path }
                | Op::Restore { path, .. }
                | Op::Chmod { path, .. } => assert!(owned.contains(path), "{op:?}"),
                Op::Rename { from, .. } | Op::Move { from, .. } => assert!(owned.contains(from)),
                Op::DeleteTree { dir } | Op::RenameDir { from: dir, .. } => assert_eq!(dir, "d"),
                Op::MoveDir { from, to } => {
                    assert_eq!(from, "d");
                    assert!(to.starts_with("moved-dir-"), "{op:?}");
                }
                Op::Create { .. } | Op::Mkdir { .. } => {}
            }
        }
    }

    /// A digest of the stream of operations and sizes that a shape
    /// draws for a side that owns every file it made.
    fn stream_digest(shape: &LoadShape, seed: u64, steps: usize) -> String {
        let mut rng = Rng::new(seed);
        let mut paths = std::collections::BTreeSet::new();
        let mut hasher = Sha256::new();
        for _ in 0..steps {
            let owned: Vec<String> = paths.iter().cloned().collect();
            let dirs = crate::model::directories_of(&owned);
            let op = next_op(&mut rng, shape, &owned, &dirs, paths.len());
            let size = match &op {
                Op::Create { size, .. } | Op::Overwrite { size, .. } => {
                    size_for(*size, shape, &mut rng)
                }
                _ => 0,
            };
            hasher.update(serde_json::to_string(&op).expect("json").as_bytes());
            hasher.update(size.to_le_bytes());
            match &op {
                Op::Create { path, .. } => {
                    paths.insert(path.clone());
                }
                Op::Rename { from, to } | Op::Move { from, to } => {
                    paths.remove(from);
                    paths.insert(to.clone());
                }
                Op::Delete { path } => {
                    paths.remove(path);
                }
                Op::DeleteTree { dir: from }
                | Op::RenameDir { from, .. }
                | Op::MoveDir { from, .. } => {
                    let inside = format!("{from}/");
                    let under: Vec<String> = paths
                        .iter()
                        .filter(|path| path.starts_with(&inside))
                        .cloned()
                        .collect();
                    for path in under {
                        paths.remove(&path);
                        match &op {
                            Op::RenameDir { to, .. } | Op::MoveDir { to, .. } => {
                                paths.insert(format!("{to}/{}", &path[inside.len()..]));
                            }
                            _ => {}
                        }
                    }
                }
                _ => {}
            }
        }
        hasher
            .finalize()
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect()
    }

    #[test]
    fn the_steady_load_draws_the_stream_the_mixed_load_drew_before_storms() {
        // The digests of the `mixed` load and of its seed phase, taken
        // before the folder operations and the storm existed. The perf
        // gate's soak cell runs `steady`, and its budgets were measured
        // with this stream.
        let steady = LoadShape::named("steady").expect("shape");
        assert_eq!(
            stream_digest(&steady, 7, 3_000),
            "29326c7dfe2bad34934b9f65d0c2b637b9e4ad7f30dfbcb92d70bc523769cfd8"
        );
        let seed_phase = "a8f7f9e9a728213a7c9255d341610cc2ea1e3018b935410d3b643714d45fbac5";
        assert_eq!(stream_digest(&steady.seeding(), 7, 3_000), seed_phase);
        // The seed phase of `mixed` (120 operations, under either cap
        // on files) makes the same tree as before.
        let mixed = LoadShape::named("mixed").expect("shape");
        assert_eq!(
            stream_digest(&mixed.seeding(), 7, 120),
            stream_digest(&steady.seeding(), 7, 120)
        );
        assert!(!steady.moves_folders() && steady.storm_files == 0);
        assert!(mixed.moves_folders() && mixed.storm_files > 0);
    }

    #[test]
    fn a_folder_operation_takes_a_folder_and_never_moves_it_into_itself() {
        let owned = vec![
            "a/one.txt".to_string(),
            "a/b/two.txt".to_string(),
            "a/b/c/three.txt".to_string(),
            "d/four.txt".to_string(),
        ];
        let dirs = crate::model::directories_of(&owned);
        let mut seen = std::collections::BTreeSet::new();
        for kind in ["rename-dir", "case-rename-dir", "move-dir"] {
            let shape = LoadShape {
                rename_dir: u32::from(kind == "rename-dir"),
                case_rename_dir: u32::from(kind == "case-rename-dir"),
                move_dir: u32::from(kind == "move-dir"),
                ..LoadShape::named("steady").expect("shape")
            };
            let shape = LoadShape {
                create: 0,
                overwrite: 0,
                same_size_edit: 0,
                append: 0,
                rename: 0,
                case_rename: 0,
                mv: 0,
                delete: 0,
                delete_tree: 0,
                restore: 0,
                mkdir: 0,
                chmod: 0,
                ..shape
            };
            let mut rng = Rng::new(3);
            for _ in 0..300 {
                let op = next_op(&mut rng, &shape, &owned, &dirs, owned.len());
                let (from, to) = match &op {
                    Op::RenameDir { from, to } | Op::MoveDir { from, to } => (from, to),
                    other => panic!("{kind} drew {other:?}"),
                };
                assert!(dirs.contains(from), "{op:?}");
                assert_ne!(from, to);
                assert!(!to.starts_with(&format!("{from}/")), "{op:?}");
                match kind {
                    "rename-dir" => assert_eq!(parent_of(from), parent_of(to), "{op:?}"),
                    "case-rename-dir" => assert!(case_only(from, to), "{op:?}"),
                    _ => assert_ne!(parent_of(from), parent_of(to), "{op:?}"),
                }
                assert_eq!(op.kind(), kind, "{op:?}");
                seen.insert(kind);
            }
        }
        assert_eq!(seen.len(), 3, "{seen:?}");

        // With no folder to take, a file moves into a new one.
        let shape = LoadShape {
            create: 0,
            move_dir: 1_000_000,
            ..LoadShape::named("mixed").expect("shape")
        };
        let mut rng = Rng::new(9);
        let op = next_op(&mut rng, &shape, &["top.txt".to_string()], &[], 1);
        assert!(
            matches!(&op, Op::Move { from, to } if from == "top.txt" && to.starts_with("moved-dir-")),
            "{op:?}"
        );
    }

    #[test]
    fn a_folder_rename_or_move_takes_every_file_and_refuses_a_taken_name() {
        let dir = tempfile::TempDir::new().expect("dir");
        for (path, version) in [("a/one.txt", 1), ("a/b/two.txt", 2), ("c/three.txt", 3)] {
            let create = Op::Create {
                path: path.to_string(),
                size: SizeClass::Small,
            };
            apply(dir.path(), &create, 7, version, 100).expect("create");
        }
        let rename = Op::RenameDir {
            from: "a".to_string(),
            to: "renamed".to_string(),
        };
        assert_eq!(apply(dir.path(), &rename, 7, 4, 0).expect("rename"), 2);
        assert_eq!(
            fs::read(dir.path().join("renamed/b/two.txt")).expect("read"),
            content_for(7, "a/b/two.txt", 2, 100)
        );
        assert!(!dir.path().join("a").exists());

        let move_into = Op::MoveDir {
            from: "renamed/b".to_string(),
            to: "c/b".to_string(),
        };
        assert_eq!(apply(dir.path(), &move_into, 7, 5, 0).expect("move"), 1);
        assert!(dir.path().join("c/b/two.txt").is_file());

        // An empty folder at the new name stays: the move is refused.
        fs::create_dir_all(dir.path().join("empty")).expect("mkdir");
        let onto = Op::RenameDir {
            from: "c".to_string(),
            to: "empty".to_string(),
        };
        let refused = apply(dir.path(), &onto, 7, 6, 0).expect_err("taken");
        assert!(!refused.removed_its_file);
        assert!(dir.path().join("c/three.txt").is_file());

        // A file moved onto a file that exists is refused as well, and
        // both keep their content.
        let onto_file = Op::Move {
            from: "c/three.txt".to_string(),
            to: "c/b/two.txt".to_string(),
        };
        let refused = apply(dir.path(), &onto_file, 7, 6, 0).expect_err("taken");
        assert!(!refused.removed_its_file);
        assert_eq!(
            fs::read(dir.path().join("c/b/two.txt")).expect("read"),
            content_for(7, "a/b/two.txt", 2, 100)
        );
        assert!(dir.path().join("c/three.txt").is_file());

        // A change of case only is a rename on every volume.
        let case = Op::RenameDir {
            from: "c".to_string(),
            to: "C".to_string(),
        };
        apply(dir.path(), &case, 7, 7, 0).expect("case");
        let names: Vec<String> = fs::read_dir(dir.path())
            .expect("list")
            .map(|entry| {
                entry
                    .expect("entry")
                    .file_name()
                    .to_string_lossy()
                    .into_owned()
            })
            .collect();
        assert!(names.contains(&"C".to_string()), "{names:?}");
        assert!(!names.contains(&"c".to_string()), "{names:?}");
    }

    #[test]
    fn a_storm_takes_a_folder_above_the_threshold_or_makes_one() {
        let shape = LoadShape::named("mixed").expect("shape");
        let threshold = vapor_shared::constants::engine::STORM_DIRECTORY_UNIQUE_PATHS_THRESHOLD;
        let folder = |dir: &str, count: usize| -> Vec<String> {
            (0..count)
                .map(|index| format!("{dir}/f{index:04}.txt"))
                .collect()
        };

        // Below the threshold: a new folder of new files, every size
        // drawn from the seed.
        let mut owned = folder("small", threshold - 1);
        owned.push("top.txt".to_string());
        let storm = plan_storm(&mut Rng::new(4), &shape, &owned);
        assert!(storm.fresh());
        assert!(storm.dir.starts_with("storm-"), "{}", storm.dir);
        assert_eq!(storm.files.len(), shape.storm_files);
        assert_eq!(storm.sizes.len(), shape.storm_files);
        assert!(
            storm
                .files
                .iter()
                .all(|path| path.starts_with(&format!("{}/", storm.dir)))
        );
        assert!((3..=6).contains(&storm.passes));
        assert_eq!(
            storm,
            plan_storm(&mut Rng::new(4), &shape, &owned),
            "replayable"
        );

        // The largest folder at the threshold or above takes it again,
        // with its own files and no new one. The root never does.
        let mut owned = folder("a", threshold);
        owned.extend(folder("b", threshold + 5));
        owned.extend(folder("b/deeper", 3));
        let storm = plan_storm(&mut Rng::new(4), &shape, &owned);
        assert!(!storm.fresh());
        assert_eq!(storm.dir, "b");
        assert_eq!(storm.files, folder("b", threshold + 5));
        let root_only: Vec<String> = (0..threshold + 1)
            .map(|index| format!("f{index}.txt"))
            .collect();
        assert!(plan_storm(&mut Rng::new(4), &shape, &root_only).fresh());
    }

    #[test]
    fn a_storm_write_keeps_the_byte_count_of_the_file_it_rewrites() {
        let dir = tempfile::TempDir::new().expect("dir");
        let first = storm_write(dir.path(), "s/gen-000.txt", 7, 1, Some(333)).expect("create");
        assert_eq!(first, content_for(7, "s/gen-000.txt", 1, 333));
        let again = storm_write(dir.path(), "s/gen-000.txt", 7, 2, None).expect("rewrite");
        assert_eq!(again.len(), 333);
        assert_ne!(again, first);
        assert_eq!(
            fs::read(dir.path().join("s/gen-000.txt")).expect("read"),
            again
        );
        assert!(storm_write(dir.path(), "s/missing.txt", 7, 3, None).is_err());
    }

    #[test]
    fn a_case_rename_changes_the_spelling_of_the_file_name_only() {
        assert_eq!(case_toggled("d/Sub/file-1a.txt"), "d/Sub/File-1a.txt");
        assert_eq!(case_toggled("File-1a.txt"), "file-1a.txt");
        assert_eq!(case_toggled("d/42-notes.md"), "d/42-Notes.md");
        // Twice gives the first spelling back.
        assert_eq!(case_toggled(&case_toggled("a/b.txt")), "a/b.txt");

        let shape = LoadShape {
            case_rename: 1_000_000,
            ..LoadShape::named("mixed").expect("shape")
        };
        let mut rng = Rng::new(11);
        let owned = vec!["d/file-1a.txt".to_string()];
        let op = next_op(&mut rng, &shape, &owned, &["d".to_string()], 1);
        assert_eq!(
            op,
            Op::Rename {
                from: "d/file-1a.txt".to_string(),
                to: "d/File-1a.txt".to_string(),
            }
        );
    }

    #[test]
    fn a_restore_puts_the_same_bytes_and_time_back() {
        let dir = tempfile::TempDir::new().expect("dir");
        let create = Op::Create {
            path: "sub/one.txt".to_string(),
            size: SizeClass::Small,
        };
        apply(dir.path(), &create, 7, 1, 300).expect("create");
        let file = dir.path().join("sub/one.txt");
        let old = std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_000);
        fs::File::options()
            .write(true)
            .open(&file)
            .expect("open")
            .set_modified(old)
            .expect("set time");

        let restore = Op::Restore {
            path: "sub/one.txt".to_string(),
            pause_ms: 0,
        };
        apply(dir.path(), &restore, 7, 2, 0).expect("restore");

        assert_eq!(
            fs::read(&file).expect("read"),
            content_for(7, "sub/one.txt", 1, 300),
            "the bytes of the version before the removal"
        );

        // A restore of a file that is not there removed nothing: when
        // the daemon lost the file, the model must keep expecting it.
        let missing = Op::Restore {
            path: "sub/never-there.txt".to_string(),
            pause_ms: 0,
        };
        let not_applied = apply(dir.path(), &missing, 7, 3, 0).expect_err("nothing to restore");
        assert!(!not_applied.removed_its_file);
        assert_eq!(
            fs::metadata(&file).expect("stat").modified().expect("time"),
            old
        );
    }

    #[test]
    fn apply_round_trips_through_the_filesystem() {
        let dir = tempfile::TempDir::new().expect("dir");
        let create = Op::Create {
            path: "sub/one.txt".to_string(),
            size: SizeClass::Small,
        };
        apply(dir.path(), &create, 7, 1, 300).expect("create");
        assert_eq!(
            fs::read(dir.path().join("sub/one.txt")).expect("read"),
            content_for(7, "sub/one.txt", 1, 300)
        );
        let rename = Op::Rename {
            from: "sub/one.txt".to_string(),
            to: "sub/two.txt".to_string(),
        };
        apply(dir.path(), &rename, 7, 2, 0).expect("rename");
        assert!(dir.path().join("sub/two.txt").is_file());
        let removed = apply(
            dir.path(),
            &Op::DeleteTree {
                dir: "sub".to_string(),
            },
            7,
            3,
            0,
        )
        .expect("tree");
        assert_eq!(removed, 1);
        assert!(!dir.path().join("sub").exists());
    }
}
