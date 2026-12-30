//! Incremental reconcile comparison walk.
//!
//! Reconcile compares the local tree with the provider's remote tree
//! and enqueues the durable intents that make the two converge under
//! the scope's [`SyncMode`]. The walk is deliberately incremental: a
//! bounded number of directories per checkpoint, so the reconcile
//! controller's slice/throttle discipline (`AGENTS.md §3`) applies to
//! real comparison work: the runtime holds the walker across slice
//! pauses and resumes where it left off.
//!
//! Divergence handling per mode (`docs/architecture/sync-modes.md`):
//! - `two-way`: local-only → upload; remote-only → download; content
//!   divergence routes through the conflict machinery via an
//!   upload whose planner consults the conflict policy.
//! - `pull-only` (strict mirror, cloud authoritative): remote-only and
//!   divergent entries → download; local-only entries → local removal.
//! - `push-only` (strict mirror, local authoritative): local-only and
//!   divergent entries → upload; remote-only entries → remote delete.
//!
//! Equality is a quick check, never a hash: files whose sizes differ
//! diverge; files of equal size diverge when the sync index shows the
//! local copy was touched since the last transfer (a different mtime at
//! the millisecond the index stores, the rsync quick check). That catches
//! an edit made while the daemon was not running, which the watcher
//! cannot see and which a size-only comparison missed. A pair the index
//! has no row for (first sync of two pre-populated roots, a lost state
//! DB) is unverified rather than converged: it is routed the same way,
//! and the transfer planner hashes it once, converges silently when the
//! content matches, and records the row so the quick check works from
//! then on. A whole-tree hash pass stays out of the walk's budget on
//! purpose.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::SystemTime;

use vapor_providers::{
    LeftOutUnder, Provider, ProviderError, RemoteEntry, RemoteEntryKind, RemotePath,
};
use vapor_shared::{ProviderErrorKind, SyncMode};

use crate::event_intents::PendingIntentKind;
use crate::folder_names::{BadName, Side, Why};
use crate::fs_events::SharedEventPathFilter;
use crate::local_hash::{SetAsideFile, SetAsideVerdict};
use crate::local_version::LocalVersion;
use crate::path_filter::{UnknownRules, ignore_file_state};
use crate::provider_jobs::{ProviderCall, ProviderCallMode};
use crate::state_db::{DurableStateDb, HiddenBy, HiddenRows, StateDbError};
use crate::volumes::DiskSide;

/// How many files under a mounted disk one step of a walk asks the ignore
/// rules for: a step is on the tick thread.
const FILES_ASKED_IN_ONE_STEP: usize = 500;

#[derive(Debug)]
pub enum WalkError {
    Provider(ProviderError),
    StateDb(StateDbError),
    /// Another folder was at the path of the local root, so what the
    /// walk saw is no statement about the profile.
    RootInDoubt,
}

/// The walk stopped at a listing that failed for the provider, not for
/// its folder. The folder, and the folders whose listings were on their
/// way, go back in the queue of the walk, and the walk goes on from
/// there after a wait.
#[derive(Debug)]
pub struct WalkStop {
    pub error: ProviderError,
    /// The walk compared a folder since it started or last stopped.
    pub after_progress: bool,
}

impl From<StateDbError> for WalkError {
    fn from(error: StateDbError) -> Self {
        Self::StateDb(error)
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct WalkStats {
    pub directories_compared: usize,
    pub intents_enqueued: usize,
    /// Strict-mirror removals scheduled by this walk.
    pub mirror_deletes: usize,
    /// Strict-mirror overwrites scheduled by this walk: the cloud
    /// entries that `push-only` moves back to their name on this
    /// device. A transfer of a mirror counts where it lands, in the
    /// executor.
    pub mirror_reverts: usize,
    /// Entries on this device that an ignore rule kept out of the walk:
    /// a file, or a folder with everything under it, counted one time.
    pub ignored_local_entries: u64,
}

/// One local/remote entry pair keyed by name inside a directory.
#[derive(Debug, Default)]
struct EntryPair {
    local: Option<LocalEntry>,
    remote: Option<RemoteEntry>,
}

#[derive(Debug)]
struct LocalEntry {
    path: PathBuf,
    is_dir: bool,
    size_bytes: u64,
    version: Option<LocalVersion>,
}

/// What a name of a folder is on each side, as the two listings read
/// it. An entry here that is not a folder (a link too) is a file.
#[derive(Debug, Default)]
struct NameSides {
    file_here: bool,
    folder_here: bool,
    link_here: bool,
    file_there: bool,
    folder_there: bool,
}

/// The names that one comparison of a folder did not look at.
struct OutOfSight<'a> {
    /// Out of sight on this device: an ignore rule, or a disk mounted
    /// at the name. A file that is gone from here under such a name
    /// was not removed here, so the rows get the mark of a row that is
    /// no evidence for a deletion.
    hidden: &'a std::collections::BTreeSet<String>,
    /// Out of sight in the cloud only: the provider leaves the name
    /// out (a disk mounted at that folder of the cloud folder). The
    /// rows stay as they are.
    left_out: &'a std::collections::BTreeSet<String>,
}

/// What the cloud says about one folder.
struct CloudFolder {
    entries: Vec<RemoteEntry>,
    /// The entries whose name cannot be a sync path.
    unsyncable: Vec<vapor_providers::UnsyncableRemoteName>,
    /// The names in the folder that the provider leaves out of sync (a
    /// disk mounted at that folder of the cloud folder). Not an entry,
    /// and not a name that is gone.
    left_out: Vec<String>,
    /// The cloud folder holds two names that differ in case only as
    /// one name (`LeftOut::folds_names`).
    left_out_folds_names: bool,
    /// The names under which the folder holds more than the listing shows:
    /// Google Drive permits two objects of one name.
    twins: Vec<vapor_providers::RemoteTwins>,
    /// The order ticket of the moment the listing was asked for.
    listed: u64,
}

/// A remote listing that was asked for and is not compared yet: its
/// round trip is in progress, or its turn has not come.
struct PendingEnumeration {
    directory: PathBuf,
    call: ProviderCall<
        Result<(vapor_providers::RemoteListing, vapor_providers::LeftOut), ProviderError>,
    >,
    /// When the listing was asked for. A sync index row written after
    /// this is newer than what the listing shows.
    requested_at: SystemTime,
    /// The order ticket of the moment the listing was asked for.
    requested_ticket: u64,
}

pub struct ReconcileWalker {
    /// The scope's local root (remote paths derive relative to it).
    scope_root: PathBuf,
    /// The subtree being reconciled (== scope_root for whole-scope).
    subtree_root: PathBuf,
    /// The listings asked for, in the order the folders are compared.
    pending_enumerations: VecDeque<PendingEnumeration>,
    /// How many listings the walk asks for at one time when a listing
    /// runs on its own thread.
    listings_in_flight: usize,
    /// The last step ended because the listing of the next folder was
    /// not in yet.
    waits_for_a_listing: bool,
    /// Files the directory just compared holds under a set-aside name.
    set_aside_found: Vec<SetAsideFile>,
    /// The cloud size of each file that this walk queued a download
    /// for and this device has no file at, until the runtime takes them.
    download_sizes: Vec<(PathBuf, u64)>,
    /// The comparison of those files with their originals, on its own
    /// thread: the walk reads no file content on the tick thread.
    pending_set_aside: Option<ProviderCall<Vec<SetAsideVerdict>>>,
    /// Two-way file/directory type mismatches found by this walk, each
    /// with the cloud file that synced and changed since when the
    /// folder is here; the runtime asks the user about them.
    type_mismatches: Vec<(PathBuf, Vec<crate::type_mismatch::Unvouched>)>,
    /// Links and special files here that have the name of a cloud entry
    /// in `two-way`, each with whether that entry is a folder.
    links_in_the_way: Vec<(PathBuf, bool)>,
    /// The open questions, by id, that this walk found to be about nothing
    /// more: a `type-mismatch` whose name is no longer a file against a
    /// folder, and a `cloud-only-files` whose folder left the cloud. The
    /// runtime withdraws them.
    questions_gone: Vec<i64>,
    /// Local names this walk could not carry to the other side; the
    /// runtime asks about each once.
    unsyncable_names: Vec<crate::unsyncable::UnsyncableName>,
    /// The folders that were compared whole and have names which one of the two
    /// sides cannot hold, and those of `folders_asked_about` with none left.
    folder_names: Vec<crate::folder_names::NamesOfAFolder>,
    /// The folders with an open question about such names.
    folders_asked_about: std::collections::HashSet<PathBuf>,
    /// What this walk found of names that more than one object of the cloud has, for
    /// each folder with some, and for those of `folders_with_twins`.
    twins_found: Vec<crate::folder_twins::TwinsOfAFolder>,
    /// The folders that the runtime knows with such names, and those names of each that
    /// no question lists.
    folders_with_twins: std::collections::HashMap<PathBuf, Vec<String>>,
    /// The names here that the cloud folder refused because it holds
    /// another spelling of them.
    names_taken: BTreeMap<PathBuf, crate::unsyncable::TakenHere>,
    /// What the walk found of the names of `names_taken` that it
    /// compared, and which names of the cloud nobody has to be asked
    /// about any more.
    name_verdicts: Vec<(PathBuf, crate::unsyncable::NameVerdict)>,
    /// Staging folders of restores that stopped part way, found stale.
    /// The walk removes none: a removal walks the folder, and the
    /// runtime runs it on a worker.
    stale_temp_folders: Vec<PathBuf>,
    /// Remote names that would alias an existing, differently-cased
    /// local file (`(wanted local path, existing local path)`); left
    /// untouched on both sides and surfaced on the timeline.
    name_collisions: Vec<(PathBuf, PathBuf)>,
    /// The same for a cloud folder: the path that it has no place at, and
    /// the folder that has the name, here or in the cloud.
    folder_clashes: Vec<(PathBuf, PathBuf)>,
    /// The cloud folders that wait no more for the removal of another folder
    /// of their name, although the index still has rows of that one.
    waited_long_enough: BTreeSet<PathBuf>,
    /// Local entries this walk renamed, as (old path, new path, whether
    /// it is a folder): the cloud gave the entry another name or place,
    /// or another spelling of its name.
    renamed: Vec<(PathBuf, PathBuf, bool)>,
    /// The store of the op-id tags on this device. A tag that is a
    /// file next to its file has to follow a renamed file.
    tags: Option<vapor_providers::tags::OpIdTagStore>,
    /// Folders this walk skipped because it could not read them. A
    /// folder that was not compared is not converged; the runtime
    /// walks each again later.
    unreadable_dirs: Vec<(PathBuf, String)>,
    /// Folders this walk set aside because their cloud listing failed,
    /// with the error. A listing that failed says nothing about what
    /// the folder holds, so nothing at or under one was compared on
    /// either side; the runtime walks each again later.
    unlisted_dirs: Vec<(PathBuf, ProviderError)>,
    /// The last listing the walk took failed with a network fault. A
    /// second one in a row stops the walk: the device is likely
    /// offline, and every folder would be set aside.
    transient_failure_before: bool,
    /// Why the last step ended, when the walk stopped for the provider.
    stop: Option<WalkStop>,
    /// The walk compared a folder since it started or last stopped.
    compared_since_stop: bool,
    /// Folders that hold an ignore file whose rules are not in force
    /// yet. They were not compared: with the old rules, a file that the
    /// new ones hide would upload. A reload was asked for, and the
    /// runtime walks them again when it lands.
    dirs_waiting_for_rules: Vec<PathBuf>,
    /// Folders whose ignore rules are not known. The walk did not enter
    /// them; the runtime keeps a walk of each in the queue.
    dirs_with_unknown_rules: Vec<UnknownRules>,
    /// Entries that this walk met and did not compare: a rename to the
    /// cloud's spelling, or of a folder to its path in the cloud, that
    /// waits for work under the name, a move that is still owed, and a
    /// folder under a file here. Nothing under them was looked at.
    entries_left_out: Vec<PathBuf>,
    /// The changes of spelling that wait for work under the entry in
    /// the folder that the walk compares now, each by the path under
    /// the cloud's spelling.
    spelling_waits_here: Vec<(PathBuf, SystemTime)>,
    /// What the walk decided about the changes of spelling in each
    /// folder that it compared.
    spelling_verdicts: Vec<crate::spelling_waits::SpellingVerdict>,
    /// The two paths of each folder that the cloud renamed and whose
    /// rename on this device waits for work. Nothing at or under them is
    /// compared: the folder would read as two, and a file that the user
    /// removed here as one that left both sides.
    waiting_renames: Vec<[PathBuf; 2]>,
    /// The names that this device changed and whose move in the cloud is
    /// out. Both sides can have the new name before the answer is here.
    /// The rows are under the old one until then, and go to the new one.
    names_on_their_way: Vec<PathBuf>,
    /// The renames that this walk found and that wait for work, until
    /// the runtime takes them.
    renames_to_wait_for: Vec<WaitingRename>,
    /// The folders that this walk found in the cloud, each with the time
    /// at which its listing was asked for, until the runtime takes them.
    found_in_the_cloud: Vec<(PathBuf, SystemTime)>,
    /// Cloud folders that earlier walks set aside. Each one that this
    /// walk lists with no error moves to `set_aside_dirs_listed`.
    set_aside_before: std::collections::BTreeSet<PathBuf>,
    set_aside_dirs_listed: Vec<PathBuf>,
    /// The files that a stop left under a temp name and whose bytes are at
    /// their name too, until the runtime takes them.
    old_files: Vec<crate::files_aside::FileAside>,
    /// The old files that wait and are at another path than the one that
    /// they wait under, until the runtime takes them.
    moved_old_files: Vec<PathBuf>,
    /// Folders this walk left out because of a disk: they are on
    /// another volume than the local root (a disk mounted inside it),
    /// or the provider leaves their place in the cloud out (a disk
    /// mounted inside the cloud folder). Each is a path of this device.
    other_volume_dirs: Vec<(PathBuf, DiskSide)>,
    /// Which entries are on the volume of the local root. An entry on
    /// another volume is left out in both directions, as an ignored
    /// name is.
    volumes: crate::volumes::VolumeBoundary,
    /// Ignore rules, applied symmetrically: local entries and remote
    /// entries (via their local-equivalent path) that match never
    /// produce intents and are never descended into. Without this the
    /// walk would pull ignored names (`.DS_Store`, `node_modules/`)
    /// down from the cloud side, and manufacture keep-both conflicts
    /// against local counterparts the watcher rightly never uploaded.
    path_filter: Option<Arc<SharedEventPathFilter>>,
    pending_dirs: VecDeque<PathBuf>,
    stats: WalkStats,
    /// A reattached or re-created root is merged: a file present on
    /// one side only is transferred, never treated as a deletion to
    /// propagate, whatever the index says.
    merge_without_deletions: bool,
    /// Names the conflict copies this walk materializes colliding
    /// remote names as.
    device_id: String,
    /// The cloud entries that the first look of a whole-scope walk left
    /// out of the comparison, by folder. The index holds the id of each
    /// at a path that is gone from this device, and the entry of this
    /// device that it may be can be in a folder that the walk has not
    /// compared yet. When the walk has compared every folder, it lists
    /// these folders again and compares the held names, and no other.
    held_entries: BTreeMap<PathBuf, BTreeSet<String>>,
    /// The folders that a disk covers, with the last file under each one
    /// that the ignore rules were asked for.
    folders_under_a_disk: VecDeque<(PathBuf, Option<PathBuf>)>,
    /// The names that left both sides and whose index rows hold an id.
    /// Those rows pair a held entry, and a whole-scope walk forgets them
    /// when it ends. A walk of one folder did not look at the other places
    /// that the cloud can have for the entry, so it hands them over
    /// ([`Self::take_names_that_left`]).
    held_forgets: Vec<NameThatLeft>,
    /// The names of the rows of each held entry, until the step that
    /// holds the names that left both sides reaches them. Each has its
    /// place in the bound from the moment its entry is held.
    rows_of_held_entries: BTreeSet<PathBuf>,
    /// The objects in the rows of files that changed here or have another date, and whose
    /// name another cloud object has. Such a row still names the object that had the name,
    /// and that one can show under a new name in this walk. The file does not follow it.
    objects_left_by_a_save: BTreeSet<String>,
    /// The walk compares the held folders again, and holds nothing more.
    second_look: bool,
    /// The walk of a folder that moved in the cloud compares the name
    /// of that folder in the folder that holds it first.
    holder_pass: Option<HolderPass>,
}

/// Puts `folder` on the list of a walk. One of a git repository goes first, so the
/// walk finds what a repository has in one go: a branch waits until its commits are
/// found, and not until all other folders are listed too.
fn list_later(folders: &mut VecDeque<PathBuf>, folder: PathBuf) {
    if crate::repository_order::is_of_a_repository(&folder) {
        folders.push_front(folder);
    } else {
        folders.push_back(folder);
    }
}

/// A folder that has another path in the cloud, found by its id, whose
/// rename on this device waits for the work that runs under it.
#[derive(Debug)]
pub(crate) struct WaitingRename {
    pub from: PathBuf,
    pub to: PathBuf,
    pub id: String,
}

/// The first step of the walk of a folder that moved in the cloud: the
/// folder that holds it, listed one level. There the walk compares the
/// name of the folder, under each spelling, and nothing else. Another
/// name is not compared, not entered, and its index rows stay: the walk
/// did not look at what is under it.
struct HolderPass {
    holder: PathBuf,
    /// The name of the folder, folded.
    folded: String,
    /// The names, folded, that had several objects in the cloud and have one now. The end of
    /// that is the end of a question or of a wait, so the pass compares them too.
    freed: BTreeSet<String>,
}

impl ReconcileWalker {
    pub fn new(
        scope_root: &Path,
        subtree_root: &Path,
        path_filter: Option<Arc<SharedEventPathFilter>>,
    ) -> Self {
        Self {
            scope_root: scope_root.to_path_buf(),
            subtree_root: subtree_root.to_path_buf(),
            path_filter,
            pending_enumerations: VecDeque::new(),
            listings_in_flight: 1,
            waits_for_a_listing: false,
            set_aside_found: Vec::new(),
            download_sizes: Vec::new(),
            pending_set_aside: None,
            type_mismatches: Vec::new(),
            links_in_the_way: Vec::new(),
            questions_gone: Vec::new(),
            unsyncable_names: Vec::new(),
            folder_names: Vec::new(),
            folders_asked_about: Default::default(),
            twins_found: Vec::new(),
            folders_with_twins: Default::default(),
            names_taken: BTreeMap::new(),
            name_verdicts: Vec::new(),
            stale_temp_folders: Vec::new(),
            name_collisions: Vec::new(),
            folder_clashes: Vec::new(),
            waited_long_enough: BTreeSet::new(),
            renamed: Vec::new(),
            tags: None,
            unreadable_dirs: Vec::new(),
            unlisted_dirs: Vec::new(),
            transient_failure_before: false,
            stop: None,
            compared_since_stop: false,
            dirs_waiting_for_rules: Vec::new(),
            dirs_with_unknown_rules: Vec::new(),
            entries_left_out: Vec::new(),
            spelling_waits_here: Vec::new(),
            spelling_verdicts: Vec::new(),
            waiting_renames: Vec::new(),
            names_on_their_way: Vec::new(),
            found_in_the_cloud: Vec::new(),
            renames_to_wait_for: Vec::new(),
            set_aside_before: std::collections::BTreeSet::new(),
            set_aside_dirs_listed: Vec::new(),
            old_files: Vec::new(),
            moved_old_files: Vec::new(),
            other_volume_dirs: Vec::new(),
            volumes: crate::volumes::VolumeBoundary::new(scope_root),
            pending_dirs: VecDeque::from([subtree_root.to_path_buf()]),
            stats: WalkStats::default(),
            merge_without_deletions: false,
            device_id: String::new(),
            held_entries: BTreeMap::new(),
            folders_under_a_disk: VecDeque::new(),
            held_forgets: Vec::new(),
            rows_of_held_entries: BTreeSet::new(),
            objects_left_by_a_save: BTreeSet::new(),
            second_look: false,
            holder_pass: None,
        }
    }

    /// Starts the walk in the folder that holds the subtree, with the
    /// holder pass: the subtree is a folder that moved in the cloud,
    /// and its name there can pair with an entry by its id or by
    /// another spelling.
    pub fn with_holder_pass(self) -> Self {
        let folder = self.subtree_root.clone();
        self.with_holder_pass_for(&folder)
    }

    /// [`Self::with_holder_pass`] for `folder`, the root of the subtree or a
    /// folder above it. The walk then covers all of `folder`.
    pub fn with_holder_pass_for(mut self, folder: &Path) -> Self {
        let Some(holder) = folder.parent() else {
            return self;
        };
        let Some(name) = folder.file_name().and_then(|name| name.to_str()) else {
            return self;
        };
        if folder == self.scope_root || !holder.starts_with(&self.scope_root) {
            return self;
        }
        self.holder_pass = Some(HolderPass {
            holder: holder.to_path_buf(),
            folded: crate::name_collision::widest_fold(name),
            freed: BTreeSet::new(),
        });
        self.pending_dirs = VecDeque::from([holder.to_path_buf()]);
        self
    }

    /// Whether the walk lists `folder` when it goes on: a folder that
    /// it has still to list holds it, or is it. A listing on its way
    /// counts when it was asked for after the order ticket `since`, the
    /// landing of the page that named the folder: one asked before can
    /// read the cloud before the change. The holder pass compares one
    /// name of its folder, and the second look the held names: no other
    /// name counts there.
    pub fn will_list(&self, folder: &Path, since: u64) -> bool {
        let covers = |directory: &Path| {
            let Ok(rest) = folder.strip_prefix(directory) else {
                return false;
            };
            let name = rest
                .components()
                .next()
                .and_then(|first| first.as_os_str().to_str());
            if self.second_look
                && let Some(held) = self.held_entries.get(directory)
            {
                return name.is_some_and(|name| held.contains(name));
            }
            match self.pass_in(directory) {
                None => true,
                Some(folded) => {
                    name.is_some_and(|name| crate::name_collision::widest_fold(name) == folded)
                }
            }
        };
        self.pending_dirs.iter().any(|pending| covers(pending))
            || self
                .pending_enumerations
                .iter()
                .any(|listing| listing.requested_ticket > since && covers(&listing.directory))
    }

    /// The folded name that the holder pass compares in `directory`,
    /// when `directory` is the folder of that pass.
    fn pass_in(&self, directory: &Path) -> Option<&str> {
        self.holder_pass
            .as_ref()
            .filter(|pass| pass.holder == directory)
            .map(|pass| pass.folded.as_str())
    }

    /// Whether the holder pass leaves `name` in `directory` out.
    fn outside_the_pass(&self, directory: &Path, name: &str) -> bool {
        (self.holder_pass.as_ref())
            .filter(|pass| pass.holder == directory)
            .is_some_and(|pass| {
                let name = crate::name_collision::widest_fold(name);
                name != pass.folded && !pass.freed.contains(&name)
            })
    }

    /// The cloud size of each file that this walk queued a download
    /// for since the last call, where this device had no file.
    pub(crate) fn take_download_sizes(&mut self) -> Vec<(PathBuf, u64)> {
        std::mem::take(&mut self.download_sizes)
    }

    pub fn with_folders_that_waited(mut self, folders: BTreeSet<PathBuf>) -> Self {
        self.waited_long_enough = folders;
        self
    }

    pub fn with_merge_without_deletions(mut self, merge: bool) -> Self {
        self.merge_without_deletions = merge;
        self
    }

    /// The names that the cloud folder refused as taken. Only the
    /// provider knows which names its folder tells apart, so the walk
    /// judges no other name this way.
    pub fn with_names_taken(
        mut self,
        names: BTreeMap<PathBuf, crate::unsyncable::TakenHere>,
    ) -> Self {
        self.names_taken = names;
        self
    }

    pub fn with_device_id(mut self, device_id: &str) -> Self {
        self.device_id = device_id.to_string();
        self
    }

    pub fn with_volumes(mut self, volumes: crate::volumes::VolumeBoundary) -> Self {
        self.volumes = volumes;
        self
    }

    pub fn with_tags(mut self, tags: vapor_providers::tags::OpIdTagStore) -> Self {
        self.tags = Some(tags);
        self
    }

    /// The cloud folders that earlier walks set aside. The walk says
    /// which of them it lists with no error.
    pub fn with_cloud_dirs_set_aside(
        mut self,
        folders: std::collections::BTreeSet<PathBuf>,
    ) -> Self {
        self.set_aside_before = folders;
        self
    }

    /// A remote name this filesystem cannot hold next to an existing
    /// local name is materialized under a conflict-copy name, and the
    /// alias between the two is recorded so the copy keeps syncing with
    /// its own cloud object from then on.
    fn materialize_colliding_remote(
        &mut self,
        state_db: &mut DurableStateDb,
        wanted: &Path,
        existing: &Path,
        remote: &RemoteEntry,
        now: SystemTime,
    ) -> Result<(), WalkError> {
        if remote.kind != RemoteEntryKind::File {
            // A colliding directory has no copy to make.
            self.folder_clashes
                .push((wanted.to_path_buf(), existing.to_path_buf()));
            return Ok(());
        }
        let millis = now
            .duration_since(SystemTime::UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0);
        let copy = crate::conflict::conflict_copy_path(wanted, &self.device_id, millis, |copy| {
            crate::conflict::is_taken(copy, state_db)
        });
        // The local file that holds the name was seen in this slice. In a
        // root that is another folder now, it is no file of the profile. A
        // program can also have written the marker again, and no worker read
        // it yet. The name is left out, and its folder is walked once more.
        if !crate::root_identity::local_root_is_adopted(state_db, &self.scope_root) {
            let later = std::time::Duration::from_secs(
                vapor_shared::constants::engine::RECONCILE_UNREADABLE_RETRY_SECONDS,
            );
            let folder = wanted.parent().unwrap_or(&self.scope_root).to_path_buf();
            state_db.enqueue_intents_coalesced(
                &[(folder, PendingIntentKind::ReconcileSubtree, now + later)],
                crate::safeguards::IntentSource::ReconcileBacklog,
            )?;
            return Ok(());
        }
        state_db.record_name_alias(
            remote.path.as_str(),
            &copy,
            remote.content_hash.as_deref().unwrap_or(""),
            now,
        )?;
        state_db.enqueue_download_from(&copy, remote.path.as_str(), now)?;
        crate::logging::info(
            "Remote name collides with a local file; materializing it as a conflict copy",
            &[
                ("remote", remote.path.as_str().to_string()),
                ("existing", existing.display().to_string()),
                ("copy", copy.display().to_string()),
            ],
        );
        self.name_collisions.push((wanted.to_path_buf(), copy));
        Ok(())
    }

    /// Whether the ignore rules take the entry at `local_path` out of
    /// scope. The walk knows what it just listed, so it says whether
    /// the entry is a folder: a folder rule hides folders only.
    fn ignores(&self, local_path: &Path, is_folder: bool) -> bool {
        self.path_filter
            .as_ref()
            .map(|filter| filter.should_ignore_kind(local_path, is_folder))
            .unwrap_or(false)
    }

    pub fn subtree_root(&self) -> &Path {
        &self.subtree_root
    }

    pub fn stats(&self) -> WalkStats {
        self.stats
    }

    /// Drains the per-walk stat deltas accumulated since the last call
    /// (the runtime folds them into its cumulative mirror counters).
    /// Drains the two-way type mismatches found since the last call.
    pub fn take_type_mismatches(&mut self) -> Vec<(PathBuf, Vec<crate::type_mismatch::Unvouched>)> {
        std::mem::take(&mut self.type_mismatches)
    }

    /// The links and special files here that have the name of a cloud
    /// entry, each with whether that entry is a folder.
    pub fn take_links_in_the_way(&mut self) -> Vec<(PathBuf, bool)> {
        std::mem::take(&mut self.links_in_the_way)
    }

    /// Drains the ids of the open questions that are about nothing more.
    pub fn take_questions_gone(&mut self) -> Vec<i64> {
        std::mem::take(&mut self.questions_gone)
    }

    pub fn take_name_verdicts(&mut self) -> Vec<(PathBuf, crate::unsyncable::NameVerdict)> {
        std::mem::take(&mut self.name_verdicts)
    }

    /// Says which folders have names that more than one object of the cloud has, each with
    /// the names of its equal files: the walk tells of each folder, also when no such name
    /// is left.
    pub fn note_folders_with_twins(
        &mut self,
        folders: std::collections::HashMap<PathBuf, Vec<String>>,
    ) {
        self.folders_with_twins = folders;
    }

    pub fn take_twins(&mut self) -> Vec<crate::folder_twins::TwinsOfAFolder> {
        std::mem::take(&mut self.twins_found)
    }

    /// Says which folders have an open question about their names: the walk tells of
    /// each of them, also when no such name is left.
    pub fn note_folders_asked_about(&mut self, folders: std::collections::HashSet<PathBuf>) {
        self.folders_asked_about = folders;
    }

    pub fn take_folder_names(&mut self) -> Vec<crate::folder_names::NamesOfAFolder> {
        std::mem::take(&mut self.folder_names)
    }

    pub fn take_unsyncable_names(&mut self) -> Vec<crate::unsyncable::UnsyncableName> {
        std::mem::take(&mut self.unsyncable_names)
    }

    /// How many cloud listings the walk asks for at one time. A listing
    /// is one request, and a walk that waits for each answer before it
    /// asks for the next folder spends its time waiting. The folders
    /// are still compared one by one, in the order of the walk.
    pub fn set_listings_in_flight(&mut self, listings: usize) {
        self.listings_in_flight = listings.max(1);
    }

    /// Whether the walk compared a folder since it started or last stopped.
    pub(crate) fn compared_since_stop(&self) -> bool {
        self.compared_since_stop
    }

    /// Whether the last step ended because the listing of the next
    /// folder was not in yet: the walk waits for the cloud, and has
    /// nothing to do on the calling thread until the answer wakes it.
    pub fn waits_for_a_listing(&self) -> bool {
        self.waits_for_a_listing
    }

    /// Waits until each listing on its way is in, so the next step reads
    /// it.
    #[cfg(test)]
    pub(crate) fn wait_for_the_listings(&mut self) {
        for pending in &mut self.pending_enumerations {
            pending.call.wait();
        }
    }

    /// Whether this walk covers the whole scope, so what it did not
    /// report is known to be gone.
    pub fn is_whole_scope(&self) -> bool {
        self.subtree_root == self.scope_root
    }

    /// The stale staging folders this walk found since the last call.
    pub fn take_stale_temp_folders(&mut self) -> Vec<PathBuf> {
        std::mem::take(&mut self.stale_temp_folders)
    }

    pub fn take_name_collisions(&mut self) -> Vec<(PathBuf, PathBuf)> {
        std::mem::take(&mut self.name_collisions)
    }

    pub fn take_folder_clashes(&mut self) -> Vec<(PathBuf, PathBuf)> {
        std::mem::take(&mut self.folder_clashes)
    }

    /// The renames this walk made on this device since the last call,
    /// as (old path, new path, whether it is a folder).
    pub fn take_renamed(&mut self) -> Vec<(PathBuf, PathBuf, bool)> {
        std::mem::take(&mut self.renamed)
    }

    pub fn take_unreadable_dirs(&mut self) -> Vec<(PathBuf, String)> {
        std::mem::take(&mut self.unreadable_dirs)
    }

    pub fn take_unlisted_dirs(&mut self) -> Vec<(PathBuf, ProviderError)> {
        std::mem::take(&mut self.unlisted_dirs)
    }

    /// The stop of the last step, taken once.
    pub fn take_stop(&mut self) -> Option<WalkStop> {
        self.stop.take()
    }

    /// The folders this walk left out so far because a disk keeps them
    /// out of sync, each with the side of the disk.
    pub fn take_other_volume_dirs(&mut self) -> Vec<(PathBuf, DiskSide)> {
        std::mem::take(&mut self.other_volume_dirs)
    }

    pub fn take_dirs_waiting_for_rules(&mut self) -> Vec<PathBuf> {
        std::mem::take(&mut self.dirs_waiting_for_rules)
    }

    pub fn take_dirs_with_unknown_rules(&mut self) -> Vec<UnknownRules> {
        std::mem::take(&mut self.dirs_with_unknown_rules)
    }

    /// The order ticket of the oldest list that is asked for and not compared yet.
    pub(crate) fn oldest_list(&self) -> Option<u64> {
        let oldest = self.pending_enumerations.front()?;
        Some(oldest.requested_ticket)
    }

    /// What `holds` says first about a folder that the walk has still to list, or
    /// whose list is not compared yet, and that is in `git_folder`; with `above`, also
    /// about one that `git_folder` is in.
    pub(crate) fn first_folder_to_list<T>(
        &self,
        git_folder: &Path,
        above: bool,
        holds: &dyn Fn(&Path) -> Option<T>,
    ) -> Option<T> {
        // What is left of a repository is in front ([`list_later`]).
        let of_repositories = (self.pending_dirs.iter())
            .take_while(|folder| crate::repository_order::is_of_a_repository(folder));
        let asked = self.pending_enumerations.iter();
        let found = (asked.map(|list| &list.directory))
            .chain(of_repositories)
            .filter(|folder| folder.starts_with(git_folder))
            .find_map(|folder| holds(folder));
        found.or_else(|| {
            let asked = self.pending_enumerations.iter();
            let mut all = asked
                .map(|list| &list.directory)
                .chain(&self.pending_dirs)
                .filter(|_| above);
            all.find(|folder| git_folder.starts_with(folder))
                .and_then(|folder| holds(folder))
        })
    }

    /// Whether the walk misses the folder that goes from `from` to `to`. It has still to
    /// compare something in it, or a folder that the entry leaves: it finds nothing
    /// there, and it can have been at the new place already.
    pub(crate) fn misses(&self, from: &Path, to: &Path) -> bool {
        let waiting = self.pending_dirs.iter().chain(self.held_entries.keys());
        let asked = self.pending_enumerations.iter();
        waiting
            .chain(asked.map(|list| &list.directory))
            .any(|directory| directory.starts_with(from) || leaves(from, to, directory))
    }

    pub fn take_entries_left_out(&mut self) -> Vec<PathBuf> {
        std::mem::take(&mut self.entries_left_out)
    }

    pub fn take_spelling_verdicts(&mut self) -> Vec<crate::spelling_waits::SpellingVerdict> {
        std::mem::take(&mut self.spelling_verdicts)
    }

    /// The renames of folders that wait for work, for the next step of
    /// the walk.
    pub(crate) fn set_waiting_renames(&mut self, renames: Vec<[PathBuf; 2]>) {
        self.waiting_renames = renames;
    }

    /// The names whose rows stay in the next step of the walk, also when
    /// neither side has them.
    pub(crate) fn keep_the_rows_of(&mut self, names: Vec<PathBuf>) {
        self.names_on_their_way = names;
    }

    /// The renames that this walk found and that wait for the work under
    /// the folder.
    pub(crate) fn take_renames_to_wait_for(&mut self) -> Vec<WaitingRename> {
        std::mem::take(&mut self.renames_to_wait_for)
    }

    /// The folders that this walk found in the cloud since the last
    /// call, each with the time at which its listing was asked for.
    pub(crate) fn take_found_in_the_cloud(&mut self) -> Vec<(PathBuf, SystemTime)> {
        std::mem::take(&mut self.found_in_the_cloud)
    }

    /// The old files that wait and whose folder got another name.
    pub(crate) fn take_moved_old_files(&mut self) -> Vec<PathBuf> {
        std::mem::take(&mut self.moved_old_files)
    }

    /// The old files that go when no program has them open.
    pub(crate) fn take_old_files(&mut self) -> Vec<crate::files_aside::FileAside> {
        std::mem::take(&mut self.old_files)
    }

    /// The cloud folders that earlier walks set aside and this walk
    /// listed with no error so far.
    pub fn take_set_aside_dirs_listed(&mut self) -> Vec<PathBuf> {
        std::mem::take(&mut self.set_aside_dirs_listed)
    }

    /// A local file is set aside under a temp name for a moment: while
    /// a download takes its place, on the thread that also runs this
    /// walk, and while an answer to a conflict puts the kept copy at
    /// its name on a volume with no exchange. With the trash off, a file
    /// or a folder that Vapor removes is set aside too, for the look that
    /// comes before the removal. One that the walk finds
    /// was left by a crash or a failed step, and it may hold an edit
    /// that exists nowhere else. The walk can also meet the file of an
    /// answer that runs right then in another process: no rename on
    /// either side replaces a file, so the file goes back or becomes a
    /// copy, and the answer stops or leaves a copy to ask about. With
    /// nothing at its name, the download never put its own file there:
    /// the file goes back to its name and is compared again. The
    /// comparison of its folder did not judge the empty name, so it is
    /// never read as a removal made on this device. With other bytes at
    /// its name, it comes back as a conflict copy and uploads like one.
    /// So does every such file of a `pull-only` profile: a copy is
    /// local-only content, which the mirror moves to the trash, where
    /// it can be restored. One whose name is not known gets the name of a
    /// copy too, and stays on this device in each mode. Bytes that equal
    /// the file now at the original name are dropped instead, when no
    /// program has them open ([`crate::files_aside`]); `verdict` is that
    /// comparison, made off the tick thread.
    fn recover_set_aside_file(
        &mut self,
        sync_mode: SyncMode,
        state_db: &mut DurableStateDb,
        verdict: &SetAsideVerdict,
        now: SystemTime,
    ) -> Result<(), WalkError> {
        // The comparison was made on a worker, a moment ago. In a root
        // that is another folder now, the file is no file of the
        // profile: it stays as it is.
        if !crate::root_identity::local_root_is_adopted(state_db, &self.scope_root) {
            return Ok(());
        }
        let aside = verdict.file.aside.as_path();
        // The rules of its folder can have become unknown since the walk
        // met it. It stays aside, and the walk after that wait meets it
        // again.
        if self
            .path_filter
            .as_ref()
            .is_some_and(|filter| !filter.may_touch(aside, PendingIntentKind::Upload))
        {
            return Ok(());
        }
        // A worker of this process has it in hand and gives it its name
        // back itself when it stays.
        if crate::trash::is_in_removal(aside) || crate::files_aside::waits(aside) {
            return Ok(());
        }
        let Ok(metadata) = crate::executor::entry_here(Some(&self.scope_root), aside) else {
            return Ok(());
        };
        if !metadata.is_file() && !metadata.is_dir() {
            return Ok(());
        }
        let original = crate::local_hash::set_aside_original_path(&verdict.file);
        // This look comes before the comparison, so a change after it shows
        // in the next look.
        let file = crate::files_aside::FileAside::at(
            aside,
            &original,
            vapor_shared::constants::trash::REASON_REPLACED,
        );
        // A stop came right after a new version took the name of a file that git reads,
        // and before its row was written. The row says that this is the version of before.
        let is_the_version_of_before = crate::repository_order::is_read_by_git(&original)
            && original.symlink_metadata().is_ok()
            && state_db.synced_row(&original)?.is_some_and(|row| {
                row.has_the_size_and_the_time(metadata.len(), LocalVersion::of(&metadata))
            });
        if verdict.still_same_as(&original) || is_the_version_of_before {
            self.old_files.extend(file.ok().flatten());
            return Ok(());
        }
        // An answer that removed it when Vapor stopped does not go on.
        reopen_the_answer_about(state_db, &original, now)?;
        if verdict.file.original_name.is_some() && sync_mode != SyncMode::PullOnly {
            match vapor_platform::fs_ops::noclobber_rename_on_this_device(aside, &original) {
                Ok(()) => {
                    state_db.enqueue_intents_coalesced(
                        &[(original.clone(), PendingIntentKind::Upload, now)],
                        crate::safeguards::IntentSource::Fresh,
                    )?;
                    crate::logging::info(
                        "Put a local item that was set aside before a crash back at its name",
                        &[("path", original.display().to_string())],
                    );
                    return Ok(());
                }
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
                Err(error) => {
                    crate::logging::warning(
                        "Could not put a local item that was set aside before a crash back at its name",
                        &[
                            ("path", aside.display().to_string()),
                            ("error", error.to_string()),
                        ],
                    );
                    return Ok(());
                }
            }
        }
        let copy = match crate::conflict::rename_to_a_copy(
            aside,
            &original,
            &self.device_id,
            now,
            Some(&*state_db),
        ) {
            Ok(copy) => copy,
            Err(error) => {
                crate::logging::warning(
                    "Could not recover a local item that was set aside before a crash",
                    &[
                        ("path", aside.display().to_string()),
                        ("error", error.to_string()),
                    ],
                );
                return Ok(());
            }
        };
        if verdict.file.original_name.is_none() {
            // A rule can hide the file that it was.
            crate::logging::warning(
                "Recovered a local item that was left under a temporary name, and its name is not known; it stays on this device until you give it another name",
                &[("path", copy.display().to_string())],
            );
            return Ok(());
        }
        state_db.enqueue_intents_coalesced(
            &[(copy.clone(), PendingIntentKind::Upload, now)],
            crate::safeguards::IntentSource::Fresh,
        )?;
        crate::logging::info(
            "Recovered a local item that was set aside before a crash as a conflict copy",
            &[("conflict_copy", copy.display().to_string())],
        );
        Ok(())
    }

    /// One name, two spellings. On a filesystem that folds names, a
    /// local-only entry and a cloud-only entry that fold together are
    /// one file (or folder) whose name changed spelling on one side:
    /// a rename, carried to the other side as a move. It is never two
    /// files that collide, and never a deletion.
    ///
    /// The sync index says which side made the change: its rows carry
    /// the spelling that was last synced. No time is compared.
    ///
    /// - Rows under the cloud's spelling and none under the local one:
    ///   this device renamed the entry, and the cloud follows as one
    ///   move of the cloud object.
    /// - Rows under the local spelling: the cloud renamed the entry,
    ///   and the local entry is renamed to the cloud's spelling here.
    /// - Rows under a third spelling: both sides renamed it. In
    ///   `two-way` the spelling of this device stays and goes to the
    ///   cloud. The rows move to the cloud's spelling first, because
    ///   that is where the cloud object is, and the case is then the
    ///   first one.
    /// - No row at all: the pair never synced, so no side changed the
    ///   name. The cloud's spelling stays. The same holds for the
    ///   merge after an answer about a root. Two names that differ in
    ///   more than capitals (`Masse` and `Maße`) can be two words, and
    ///   with no row nothing says that one was renamed: they are left to
    ///   the collision path.
    ///
    /// A one-way mode has one side that decides: `push-only` keeps the
    /// spelling of this device, `pull-only` the cloud's.
    ///
    /// A change of spelling waits while work runs under the spelling of
    /// its rows. The names of rows that wait under a spelling that is on
    /// neither side come back, so that they are not taken for the rows
    /// of a name that left both sides.
    ///
    /// Two cloud entries that fold together are left to the collision
    /// path, and so is a pair of different kinds, with one exception in a
    /// git repository. A synced folder here, with each file as it synced,
    /// and one file in the cloud that has its name: the cloud put the file
    /// in place of the folder, as with the same capitals. A branch under
    /// another name would be none for git.
    fn settle_spellings(
        &mut self,
        (sync_mode, shown_in_part): (SyncMode, &BTreeSet<String>),
        state_db: &mut DurableStateDb,
        directory: &Path,
        pairs: &mut BTreeMap<String, EntryPair>,
        batch: &mut Vec<(PathBuf, PendingIntentKind, SystemTime)>,
        now: SystemTime,
    ) -> Result<Vec<String>, WalkError> {
        let mut rows_kept = Vec::new();
        let mut by_fold: BTreeMap<String, (Vec<String>, Vec<String>)> = BTreeMap::new();
        for (name, pair) in pairs.iter() {
            let group = by_fold
                .entry(crate::name_collision::fold(name))
                .or_default();
            match (pair.local.is_some(), pair.remote.is_some()) {
                (true, false) => group.0.push(name.clone()),
                (false, true) => group.1.push(name.clone()),
                // A pair under one spelling makes any other spelling
                // of the name a second object.
                _ => group.1.push(String::new()),
            }
        }
        // A step to lower case does not join `Strasse` and `Straße`. A name
        // that found no other one so is looked at by the widest key. That
        // key can join two names of two entries: the disk decides below.
        let mut by_the_widest_key: BTreeMap<String, (Vec<String>, Vec<String>)> = BTreeMap::new();
        for (local_names, remote_names) in by_fold.values() {
            let (name, is_here) = match (local_names.as_slice(), remote_names.as_slice()) {
                ([name], []) => (name, true),
                ([], [name]) if !name.is_empty() => (name, false),
                _ => continue,
            };
            let group = by_the_widest_key
                .entry(crate::name_collision::widest_fold(name))
                .or_default();
            match is_here {
                true => group.0.push(name.clone()),
                false => group.1.push(name.clone()),
            }
        }
        let groups = (by_fold.into_values().map(|names| (names, true)))
            .chain(by_the_widest_key.into_values().map(|names| (names, false)));
        for ((local_names, remote_names), only_capitals_differ) in groups {
            let ([local_name], [remote_name]) = (local_names.as_slice(), remote_names.as_slice())
            else {
                continue;
            };
            if remote_name.is_empty() {
                continue;
            }
            let local_path = directory.join(local_name);
            let cloud_spelled = directory.join(remote_name);
            // A filesystem that keeps the spellings apart holds two
            // entries; they are what they look like.
            if crate::name_collision::colliding_local_path(&cloud_spelled).as_deref()
                != Some(local_path.as_path())
            {
                continue;
            }
            let (Some(local), Some(remote)) = (
                pairs.get(local_name).and_then(|pair| pair.local.as_ref()),
                pairs.get(remote_name).and_then(|pair| pair.remote.as_ref()),
            ) else {
                continue;
            };
            let is_dir = local.is_dir;
            if is_dir != (remote.kind == RemoteEntryKind::Directory) {
                if !is_dir
                    || !crate::repository_order::is_of_a_repository(&local_path)
                    || sync_mode != SyncMode::TwoWay
                    || self.merge_without_deletions
                    || shown_in_part.contains(remote_name)
                {
                    continue;
                }
                // The user is asked about the name, so nothing is decided for it.
                let kind = crate::type_mismatch::DECISION_KIND;
                if state_db
                    .open_decision_question(kind, &local_path)?
                    .is_some()
                    || state_db
                        .open_decision_question(kind, &cloud_spelled)?
                        .is_some()
                {
                    pairs.remove(local_name);
                    pairs.remove(remote_name);
                    rows_kept.push(local_name.clone());
                    continue;
                }
                let is_hidden = |path: &Path, is_folder| self.ignores(path, is_folder);
                let swap = swap_made_by_one_side(state_db, &local_path, local, remote, &is_hidden)?;
                // git leaves the folder of a removed branch behind.
                let is_left_over = crate::executor::is_empty_folder(&local_path);
                let children = match swap {
                    Some(OneSidedSwap::FileInCloudOverSyncedFolder(children)) => children,
                    _ if is_left_over => Vec::new(),
                    _ => continue,
                };
                let removal = PendingIntentKind::ApplyRemoteDelete;
                batch.extend(children.into_iter().map(|child| (child, removal, now)));
                batch.push((cloud_spelled, PendingIntentKind::Download, now));
                pairs.remove(local_name);
                pairs.remove(remote_name);
                rows_kept.push(local_name.clone());
                continue;
            }
            let (synced_as_cloud_spells, synced_as_local_spells) = if is_dir {
                (
                    state_db.sync_index_has_rows_under(&cloud_spelled)?,
                    state_db.sync_index_has_rows_under(&local_path)?,
                )
            } else {
                (
                    state_db.sync_index(&cloud_spelled)?.is_some(),
                    state_db.sync_index(&local_path)?.is_some(),
                )
            };
            let this_device_renamed = match sync_mode {
                SyncMode::PushOnly => true,
                SyncMode::PullOnly => false,
                SyncMode::TwoWay if synced_as_local_spells => false,
                // A merge queues no deletion, so it carries no rename.
                SyncMode::TwoWay if self.merge_without_deletions => {
                    if !only_capitals_differ && !synced_as_cloud_spells {
                        continue;
                    }
                    false
                }
                SyncMode::TwoWay if synced_as_cloud_spells => true,
                SyncMode::TwoWay => {
                    // The index finds a row by a step to lower case: the
                    // third spelling can be next to either of the two.
                    let third =
                        match synced_under_a_third_spelling(state_db, directory, &local_path)? {
                            None => {
                                synced_under_a_third_spelling(state_db, directory, &cloud_spelled)?
                            }
                            found => found,
                        };
                    match third {
                        Some(third) => {
                            // Work that runs under the spelling of the
                            // rows writes its row there when it ends:
                            // the rows move after it.
                            if let Some(since) =
                                state_db.work_in_progress_since_at_or_under(&third)?
                            {
                                self.wait_for_the_work_under(
                                    directory,
                                    (local_name.as_str(), remote_name.as_str()),
                                    since,
                                    pairs,
                                    batch,
                                    now,
                                );
                                // The spelling of the rows is on
                                // neither side, and its rows are not
                                // the rows of a name that left both.
                                if let Some(name) = third.file_name().and_then(|name| name.to_str())
                                {
                                    rows_kept.push(name.to_string());
                                }
                                self.entries_left_out.push(third);
                                continue;
                            }
                            // Both sides renamed the entry. The cloud
                            // object is under the cloud's spelling
                            // now, so the rows are too; the spelling
                            // of this device then goes to the cloud.
                            if is_dir {
                                state_db.rekey_sync_index_under(&third, &cloud_spelled)?;
                            } else {
                                state_db.rekey_sync_index(&third, &cloud_spelled)?;
                            }
                            crate::type_mismatch::after_rows_moved(
                                state_db,
                                &third,
                                &cloud_spelled,
                            )?;
                            true
                        }
                        None if only_capitals_differ => false,
                        None => continue,
                    }
                }
            };
            if this_device_renamed {
                // What the watcher delivers for a live rename: the old
                // name leaves, the new one arrives. The upload of the
                // new name finds the old row and moves the cloud
                // object; a folder goes child by child.
                crate::logging::info(
                    "A name changed spelling on this device; carrying the rename to the cloud",
                    &[
                        ("from", cloud_spelled.display().to_string()),
                        ("to", local_path.display().to_string()),
                    ],
                );
                batch.push((cloud_spelled, PendingIntentKind::Delete, now));
                pairs.remove(remote_name);
                if !is_dir {
                    batch.push((local_path, PendingIntentKind::Rename, now));
                    pairs.remove(local_name);
                }
                continue;
            }
            // Work that runs under the spelling of this device was
            // planned by it, and writes its index row and its echo by
            // it when it ends. A rename made now would leave that row
            // under a name that is gone.
            if let Some(since) = state_db.work_in_progress_since_at_or_under(&local_path)? {
                self.wait_for_the_work_under(
                    directory,
                    (local_name.as_str(), remote_name.as_str()),
                    since,
                    pairs,
                    batch,
                    now,
                );
                continue;
            }
            // The listings are of an earlier tick. An entry of another
            // folder at the path of the root keeps its name.
            if !crate::root_identity::local_root_is_adopted(state_db, &self.scope_root) {
                continue;
            }
            if let Err(error) = fs::rename(&local_path, &cloud_spelled) {
                crate::logging::warning(
                    "Could not rename a local entry to the cloud's spelling of its name",
                    &[
                        ("from", local_path.display().to_string()),
                        ("to", cloud_spelled.display().to_string()),
                        ("error", error.to_string()),
                    ],
                );
                continue;
            }
            if is_dir {
                if let Some(filter) = &self.path_filter {
                    filter.note_own_rename(&local_path, &cloud_spelled);
                }
                state_db.rekey_sync_index_under(&local_path, &cloud_spelled)?;
            } else {
                state_db.rekey_sync_index(&local_path, &cloud_spelled)?;
            }
            crate::type_mismatch::after_rows_moved(state_db, &local_path, &cloud_spelled)?;
            crate::logging::info(
                "Renamed a local entry to the cloud's spelling of its name",
                &[
                    ("from", local_path.display().to_string()),
                    ("to", cloud_spelled.display().to_string()),
                ],
            );
            if let Some(mut local) = pairs.remove(local_name).and_then(|pair| pair.local) {
                local.path = cloud_spelled.clone();
                pairs.entry(remote_name.clone()).or_default().local = Some(local);
            }
            self.renamed.push((local_path, cloud_spelled, is_dir));
        }
        Ok(rows_kept)
    }

    /// A change of spelling of the entry `names` (the name of this
    /// device, the cloud's) in `directory` waits for work that has run
    /// since `since` under the spelling of its rows. The entry is in no
    /// comparison until then, and the folder is walked again after as
    /// long as that work has been due so far: a long transfer is not
    /// asked about each second. A clock that went back gives no such
    /// time, and the longest wait.
    fn wait_for_the_work_under(
        &mut self,
        directory: &Path,
        (local_name, remote_name): (&str, &str),
        since: SystemTime,
        pairs: &mut BTreeMap<String, EntryPair>,
        batch: &mut Vec<(PathBuf, PendingIntentKind, SystemTime)>,
        now: SystemTime,
    ) {
        let (local_path, cloud_spelled) = (directory.join(local_name), directory.join(remote_name));
        let wait = now
            .duration_since(since)
            .unwrap_or(SPELLING_WAIT_LONGEST)
            .clamp(SPELLING_WAIT_SHORTEST, SPELLING_WAIT_LONGEST);
        crate::logging::info(
            "A rename to the cloud's spelling of a name waits for the work that runs under it",
            &[
                ("from", local_path.display().to_string()),
                ("to", cloud_spelled.display().to_string()),
                ("walk_again_in_ms", wait.as_millis().to_string()),
            ],
        );
        batch.push((
            directory.to_path_buf(),
            PendingIntentKind::ReconcileSubtree,
            now + wait,
        ));
        pairs.remove(local_name);
        pairs.remove(remote_name);
        self.spelling_waits_here
            .push((cloud_spelled.clone(), now + wait));
        self.entries_left_out.extend([local_path, cloud_spelled]);
    }

    /// A name of this device that still has to go to the cloud as one
    /// move is between two places: the cloud object is under the name
    /// the cloud gave it, the entry of this device is under its own
    /// name, and the index rows are under a third path. None of the
    /// three is compared until the move is made: compared now, the two
    /// names would read as two entries, and the rows as rows of a name
    /// that left both sides. The comparison of the folder follows the
    /// move.
    ///
    /// The intent that makes the move is queued again here. It is in
    /// the queue already, unless something dropped it.
    fn leave_out_what_is_owed_a_move(
        &mut self,
        state_db: &mut DurableStateDb,
        directory: &Path,
        pairs: &mut BTreeMap<String, EntryPair>,
        listed: &mut std::collections::BTreeSet<String>,
        now: SystemTime,
    ) -> Result<(), WalkError> {
        for carry in state_db.name_carries()? {
            let outside_the_pass = self.pass_in(directory).is_some()
                && [&carry.new, &carry.cloud_at, &carry.rows_at]
                    .into_iter()
                    .filter(|path| path.parent() == Some(directory))
                    .filter_map(|path| path.file_name().and_then(|name| name.to_str()))
                    .all(|name| self.outside_the_pass(directory, name));
            if outside_the_pass {
                continue;
            }
            let mut here = false;
            for path in [&carry.new, &carry.cloud_at, &carry.rows_at] {
                if path.parent() == Some(directory)
                    && let Some(name) = path.file_name().and_then(|name| name.to_str())
                {
                    here = true;
                    pairs.remove(name);
                    listed.insert(name.to_string());
                    self.entries_left_out.push(path.clone());
                }
            }
            if here {
                state_db.enqueue_intents_coalesced(
                    &[(carry.new, PendingIntentKind::Rename, now)],
                    crate::safeguards::IntentSource::ReconcileBacklog,
                )?;
            }
        }
        Ok(())
    }

    /// A folder that waits for its rename is under its old path on this
    /// device and under its new one in the cloud. Neither is compared
    /// until the rename is made, or is given up. The comparison of the
    /// folder follows.
    fn leave_out_what_waits_for_its_rename(
        &mut self,
        directory: &Path,
        pairs: &mut BTreeMap<String, EntryPair>,
        listed: &mut std::collections::BTreeSet<String>,
    ) {
        for path in self.waiting_renames.iter().flatten() {
            if path.parent() == Some(directory)
                && let Some(name) = path.file_name().and_then(|name| name.to_str())
            {
                pairs.remove(name);
                listed.insert(name.to_string());
                self.entries_left_out.push(path.clone());
            }
        }
    }

    /// Whether `directory`, or a folder above it, got another name or place after its
    /// list was asked for (`asked`). The list is one of the old place, or of a place that
    /// had nothing yet, so nothing is compared by it. The folder is walked again where it
    /// is now, and so is another folder at the old place.
    fn the_folder_moved_since_the_list(
        &mut self,
        state_db: &mut DurableStateDb,
        directory: &Path,
        asked: u64,
        remote_entries: &[RemoteEntry],
        now: SystemTime,
    ) -> Result<bool, StateDbError> {
        let moves = state_db.moves_made();
        let is_now_at = match moves.place_now(directory, asked) {
            Some(place) => place,
            None if moves.is_in_what_came(directory, asked) => directory.to_path_buf(),
            None => return Ok(false),
        };
        self.entries_left_out.push(directory.to_path_buf());
        let mut has_another_folder = crate::remote_move::is_at(directory, true);
        for id in remote_entries
            .iter()
            .filter_map(|entry| entry.id.as_deref())
        {
            let known = state_db.path_of_remote_id(id)?;
            has_another_folder |= known.is_none_or(|(at, _)| !at.starts_with(&is_now_at));
        }
        let mut walks = BTreeSet::new();
        if has_another_folder {
            walks.insert(directory.to_path_buf());
        }
        if crate::remote_move::is_at(&is_now_at, true) {
            walks.insert(is_now_at);
        }
        for folder in walks {
            state_db.enqueue_intents_coalesced(
                &[(folder, PendingIntentKind::ReconcileSubtree, now)],
                crate::safeguards::IntentSource::Fresh,
            )?;
        }
        Ok(true)
    }

    /// An entry that got another name or place after the list of `directory` was asked
    /// for (`asked`) is at a place that it left in the list, or at none. Read as it is,
    /// that would be a rename by another device, and the entry would get its old name
    /// back on this device. So the list compares neither the name that it shows for the
    /// entry nor the one that the entry has. Another entry at the old name is compared.
    /// A folder is walked under its new name, because this walk does not enter it. What
    /// another device did to the entry since comes with the feed, or with the next scan.
    fn leave_out_what_moved_since_the_list(
        &mut self,
        state_db: &mut DurableStateDb,
        directory: &Path,
        asked: u64,
        pairs: &mut BTreeMap<String, EntryPair>,
        listed: &mut std::collections::BTreeSet<String>,
        now: SystemTime,
    ) -> Result<(), StateDbError> {
        let moves = state_db.moves_made();
        if moves.is_empty() {
            return Ok(());
        }
        // The user can have removed the entry since. The list says nothing about its
        // row, which the removal needs.
        listed.extend(moves.names_that_came_to(directory, asked));
        let mut left_out = Vec::new();
        for (name, pair) in pairs.iter() {
            let here = directory.join(name);
            let went_to = moves.place_now(&here, asked);
            let came_here = moves.came_to(&here, asked);
            if pair.local.is_some() && went_to.is_none() && !came_here {
                continue;
            }
            // Where the index has the entry that the list shows here.
            let known_at = match &pair.remote {
                None => None,
                Some(remote) => match remote.id.as_deref() {
                    Some(id) => state_db.path_of_remote_id(id)?.map(|(at, _)| at),
                    None => match went_to.or(came_here.then(|| here.clone())) {
                        Some(at) if is_like_the_entry_of(state_db, &at, remote)? => Some(at),
                        _ => None,
                    },
                },
            };
            let is_elsewhere =
                (known_at.as_ref()).is_some_and(|at| *at != here && moves.came_to(at, asked));
            if is_elsewhere || came_here && known_at.as_ref() != Some(&here) {
                left_out.push(name.clone());
            }
        }
        for name in left_out {
            let path = directory.join(&name);
            pairs.remove(&name);
            listed.insert(name);
            if crate::remote_move::is_at(&path, true) {
                state_db.enqueue_intents_coalesced(
                    &[(path.clone(), PendingIntentKind::ReconcileSubtree, now)],
                    crate::safeguards::IntentSource::Fresh,
                )?;
            }
            self.entries_left_out.push(path);
        }
        Ok(())
    }

    /// Records the id of each entry that both sides hold, and settles
    /// the entries that got another name or place in the cloud while no
    /// changes feed said so.
    ///
    /// A cloud-only entry whose id the index holds under another path
    /// is that synced file or folder under a new name. It is renamed on
    /// this device in one step, or the cloud is owed a move to the name
    /// on this device, by the sync mode
    /// ([`crate::remote_move::DeviceRenames::settle`]). An entry that
    /// is not paired stays as it is, and the rest of the comparison
    /// works on it file by file.
    fn settle_moves(
        &mut self,
        sync_mode: SyncMode,
        state_db: &mut DurableStateDb,
        directory: &Path,
        pairs: &mut BTreeMap<String, EntryPair>,
        listed: &mut std::collections::BTreeSet<String>,
        (listed_at, now): (SystemTime, SystemTime),
    ) -> Result<(), WalkError> {
        let mut moved = Vec::new();
        let a_move_can_be_late = sync_mode == SyncMode::TwoWay && state_db.any_move_asked()?;
        let a_removal_can_be_open =
            sync_mode == SyncMode::TwoWay && state_db.any_removal_asked()?;
        let an_upload_can_be_late = sync_mode == SyncMode::TwoWay && state_db.any_upload_asked()?;
        let another_folder_since = state_db.another_folder_in_a_list_since(directory, listed_at)?;
        for (name, pair) in pairs.iter() {
            let Some(remote) = pair.remote.as_ref() else {
                continue;
            };
            let here = directory.join(name);
            let is_folder = remote.kind == RemoteEntryKind::Directory;
            if let Some(since) = another_folder_since
                && !is_folder
                && pair.local.as_ref().is_some_and(|local| !local.is_dir)
            {
                state_db.renew_a_row_from_before(&here, since, now)?;
            }
            let Some(id) = remote.id.as_deref() else {
                if is_folder
                    && pair.local.as_ref().is_some_and(|local| local.is_dir)
                    && let Some(told) = crate::root_identity::what_tells_a_folder_inside(&here)
                {
                    state_db.record_synced_folder_with_no_id(&here, &told, now)?;
                }
                continue;
            };
            if a_move_can_be_late && !is_folder {
                crate::executor::send_again_after_a_late_move(
                    state_db,
                    self.path_filter.as_deref(),
                    (Some(id), remote.op_id.as_deref()),
                    &here,
                    now,
                )?;
            }
            match &pair.local {
                // On both sides under one name: the id is the id of
                // this synced entry from now on.
                Some(local) if local.is_dir == is_folder => {
                    if is_folder {
                        state_db.record_synced_folder(&here, id, now)?;
                    } else if sync_mode == SyncMode::TwoWay
                        && crate::executor::a_save_meets_another_object(state_db, &here, Some(id))?
                    {
                        // The upload of the save asks whether the object of the row is there.
                        state_db.compare_another_cloud_object(&here, id)?;
                        let row = state_db.synced_row(&here)?;
                        self.objects_left_by_a_save
                            .extend(row.and_then(|row| row.remote_id));
                    } else if !(a_removal_can_be_open
                        || an_upload_can_be_late
                        || a_move_can_be_late)
                        || !crate::executor::send_again_what_loses_its_object(
                            state_db,
                            &here,
                            Some(id),
                            now,
                        )?
                    {
                        state_db.compare_another_cloud_object(&here, id)?;
                        state_db.set_sync_index_remote_id(&here, id)?;
                    }
                }
                Some(_) => {}
                None if self.merge_without_deletions => {}
                None => {
                    if let Some((known_at, known_as_folder)) = state_db.path_of_remote_id(id)?
                        && known_at != here
                        && known_as_folder == is_folder
                        && known_at.starts_with(&self.scope_root)
                        && !self.ignores(&known_at, is_folder)
                        // It can hold an edit that a rule hides, and at
                        // its new place the edit would go to the cloud.
                        && !self
                            .path_filter
                            .as_ref()
                            .is_some_and(|filter| filter.unknown_rules_above(&known_at).is_some())
                    {
                        moved.push((name.clone(), known_at, is_folder, id.to_string()));
                    }
                }
            }
            if an_upload_can_be_late
                && let Some(hash) = remote.content_hash.as_deref()
                && let Some(row) = state_db.sync_index(&here)?
                && row.remote_id.as_deref() == Some(id)
                && row.content_hash == hash
            {
                state_db.end_uploads_that_are_not_in(id, listed_at)?;
            }
            if (a_move_can_be_late || a_removal_can_be_open) && !is_folder {
                state_db.end_requests_that_an_object_outlived(id, &here, listed_at)?;
            }
        }
        for (name, known_at, is_folder, id) in moved {
            if self.objects_left_by_a_save.contains(&id) {
                continue;
            }
            let here = directory.join(&name);
            let mut renamed = Vec::new();
            // A folder whose rename waits can have one more name in the
            // cloud by now. The feed says so, and that rename follows
            // the one that waits.
            let waits_already = is_folder
                && self
                    .waiting_renames
                    .iter()
                    .flatten()
                    .any(|path| known_at.starts_with(path) || path.starts_with(&known_at));
            let settled = if waits_already {
                crate::remote_move::CloudMove::WaitsForWork
            } else {
                crate::remote_move::DeviceRenames {
                    state_db: &mut *state_db,
                    renamed: &mut renamed,
                    tags: self.tags.as_ref(),
                    local_root: &self.scope_root,
                    sync_mode,
                    now,
                    volumes: Some(&self.volumes),
                    path_filter: self.path_filter.as_deref(),
                }
                .settle(&known_at, &here, is_folder, Some(&id))?
            };
            // An entry of this folder that was renamed away is no entry
            // of the comparison any more.
            let leaves_the_comparison = |pairs: &mut BTreeMap<String, EntryPair>, path: &Path| {
                if path.parent() == Some(directory)
                    && let Some(old_name) = path.file_name().and_then(|name| name.to_str())
                    && old_name != name
                {
                    pairs.remove(old_name);
                }
            };
            match settled {
                crate::remote_move::CloudMove::RenamedOnDevice
                | crate::remote_move::CloudMove::AlreadyThere => {
                    for (old_path, _) in &renamed {
                        leaves_the_comparison(pairs, old_path);
                    }
                    leaves_the_comparison(pairs, &known_at);
                    // The entry is on both sides under this name now.
                    if let Ok(metadata) = fs::symlink_metadata(&here)
                        && let Some(pair) = pairs.get_mut(&name)
                    {
                        pair.local = Some(LocalEntry {
                            path: here.clone(),
                            is_dir: metadata.is_dir(),
                            size_bytes: metadata.len(),
                            version: LocalVersion::of(&metadata),
                        });
                    }
                }
                crate::remote_move::CloudMove::OwedToCloud(device_path) => {
                    // The cloud entry goes to the name on this device.
                    // Neither of the two is compared until it is there.
                    pairs.remove(&name);
                    leaves_the_comparison(pairs, &device_path);
                    // The index rows are still under the old name, and
                    // they follow the entry when the move is made. The
                    // old name is on neither side, and its rows are not
                    // the rows of a name that left both.
                    if known_at.parent() == Some(directory)
                        && let Some(old_name) = known_at.file_name().and_then(|name| name.to_str())
                    {
                        listed.insert(old_name.to_string());
                    }
                    for path in [here, device_path, known_at] {
                        if !self.entries_left_out.contains(&path) {
                            self.entries_left_out.push(path);
                        }
                    }
                    if sync_mode == SyncMode::PushOnly {
                        self.stats.mirror_reverts += 1;
                    }
                }
                crate::remote_move::CloudMove::WaitsForWork => {
                    pairs.remove(&name);
                    leaves_the_comparison(pairs, &known_at);
                    if known_at.parent() == Some(directory)
                        && let Some(old_name) = known_at.file_name().and_then(|name| name.to_str())
                    {
                        listed.insert(old_name.to_string());
                    }
                    self.entries_left_out
                        .extend([here.clone(), known_at.clone()]);
                    if !waits_already {
                        self.waiting_renames.push([known_at.clone(), here.clone()]);
                        self.renames_to_wait_for.push(WaitingRename {
                            from: known_at,
                            to: here,
                            id,
                        });
                    }
                }
                crate::remote_move::CloudMove::FileByFile(_)
                    if self.may_be_moved_into_a_folder_not_compared_yet(
                        sync_mode, &known_at, &here,
                    ) =>
                {
                    // This device may have moved the entry into a folder
                    // that the walk compares later. The name waits for
                    // the second look, when the queue names that folder.
                    // Its rows are those of a name that left both sides,
                    // and the step below holds them too.
                    pairs.remove(&name);
                    self.held_entries
                        .entry(directory.to_path_buf())
                        .or_default()
                        .insert(name);
                    self.rows_of_held_entries.insert(known_at);
                }
                crate::remote_move::CloudMove::FileByFile(reason) => {
                    crate::logging::info(
                        "A move in the cloud is not applied as one rename on this device; working file by file",
                        &[
                            ("from", known_at.display().to_string()),
                            ("to", here.display().to_string()),
                            ("reason", reason),
                        ],
                    );
                    // Another spelling of the old path is the same folder here, and
                    // it follows in this scan, or after the work that runs under it.
                    let spelled = crate::name_collision::local_spelling(&here);
                    let is_the_same_folder = matches!(spelled,
                        crate::name_collision::LocalSpelling::Other(stored) if stored == known_at);
                    if is_folder && !is_the_same_folder {
                        state_db.the_cloud_folder_is_at(&here, &id, now)?;
                    }
                }
            }
            self.renamed
                .extend(renamed.into_iter().map(|(old, new)| (old, new, is_folder)));
        }
        Ok(())
    }

    /// Removes the sync index rows of names that neither side holds any
    /// more: a file that left both sides while no daemon watched, or
    /// the old spelling of a name that both sides respelled. Such a row
    /// would later vouch for a deletion that never happened: the file
    /// put back on this device would read as "deleted in the cloud" and
    /// go to the trash. With no row, the file is new and is kept. The
    /// record of an upload of such a name goes too, for the same
    /// reason: a cloud file put back would read as "deleted here".
    ///
    /// A row written after the cloud listing was asked for stays: the
    /// listing is older than the transfer that wrote it. So does the
    /// row of a name that an ignore rule hides (`hidden`): the walk did
    /// not look at that name, on either side, and the row is what says
    /// that an edit made under the rule is this device's change when
    /// the rule goes. Such a row is marked, because it is no evidence
    /// for a deletion: a file removed under the rule was not removed
    /// from sync, and the cloud copy comes back. Its records of uploads
    /// go, as no evidence either. The row of a name
    /// that the provider leaves out of the cloud listing (`left_out`)
    /// stays too, with no mark.
    #[allow(clippy::too_many_arguments)]
    fn forget_names_that_left_both_sides(
        &mut self,
        sync_mode: SyncMode,
        state_db: &mut DurableStateDb,
        directory: &Path,
        listed: &std::collections::BTreeSet<String>,
        out_of_sight: OutOfSight<'_>,
        pairs: &BTreeMap<String, EntryPair>,
        listed_at: SystemTime,
    ) -> Result<(), WalkError> {
        let OutOfSight { hidden, left_out } = out_of_sight;
        // A file that is here with no rule on it is watched again: its
        // row says what this device did to it from now on. When a rule hid
        // it, and this listing shows no file of the name in the cloud, the
        // cloud lost it in that time. For the sync it is a new file, so
        // its row goes, and the comparison below sends it. Where one side
        // has a folder of the name by now, the row goes too: which of the
        // two stays is for the user. A walk under another spelling of the
        // folder than the one of the disk can ask the cloud for a name that
        // is gone there, and its empty answer is no evidence. A rule with a
        // wildcard can hide the names of the folder only as the disk spells
        // it, too. So the marks and the rows stay there.
        let hidden_files = state_db.sync_index_hidden_files_in(directory)?;
        let spelled_as_listed = hidden_files.is_empty()
            || !matches!(
                crate::name_collision::local_spelling(directory),
                crate::name_collision::LocalSpelling::Other(_)
            );
        for name in hidden_files {
            if !spelled_as_listed
                || hidden.contains(&name)
                || self.outside_the_pass(directory, &name)
            {
                continue;
            }
            let Some(pair) = pairs.get(&name).filter(|pair| pair.local.is_some()) else {
                continue;
            };
            let path = directory.join(&name);
            let is_a_file_on_both_sides = pair.local.as_ref().is_some_and(|local| !local.is_dir)
                && pair
                    .remote
                    .as_ref()
                    .is_some_and(|remote| remote.kind == RemoteEntryKind::File);
            // The row of a name that left both sides describes neither of the
            // files that are there now.
            let left_before = state_db.row_that_left_both_sides(&path)?.is_some();
            if !left_before
                && (is_a_file_on_both_sides
                    || left_out.contains(&name)
                    || !state_db.sync_index_was_hidden_by_a_rule(&path)?)
            {
                state_db.clear_sync_index_hidden(&path)?;
            } else {
                state_db.remove_sync_index_of_file(&path)?;
            }
        }
        let mut removed = 0usize;
        let mut move_hints = crate::executor::MoveHints::default();
        // A synced folder with no synced file under it has only its
        // folder row. A file whose first upload has no outcome yet has
        // only the record of that upload.
        let mut names = state_db.sync_index_names_in(directory)?;
        for folder in state_db.synced_folder_names_in(directory)? {
            names.insert(folder, true);
        }
        for name in state_db.upload_record_names_in(directory)? {
            names.entry(name).or_insert(false);
        }
        for (name, known_as_folder) in names {
            if self.outside_the_pass(directory, &name) {
                continue;
            }
            if hidden.contains(&name) {
                // A rule can hide one kind only: `build/` hides a folder in
                // the cloud and not the file of that name here. The rows of
                // the entry that this walk compares stay evidence.
                let compares_a_folder = pairs.get(&name).map(|pair| {
                    pair.local.as_ref().is_some_and(|local| local.is_dir)
                        || pair
                            .remote
                            .as_ref()
                            .is_some_and(|remote| remote.kind == RemoteEntryKind::Directory)
                });
                let rows = match compares_a_folder {
                    None => HiddenRows::AtAndUnder,
                    Some(true) => HiddenRows::At,
                    Some(false) => HiddenRows::Under,
                };
                let path = directory.join(&name);
                if self.ignores(&path, true) || self.ignores(&path, false) {
                    state_db.mark_hidden_rows(&path, rows, HiddenBy::IgnoreRule, listed_at)?;
                    continue;
                }
                // What no rule hides here is under a disk. The walk does
                // not go there, so it asks the rules for each file in it.
                state_db.mark_hidden_rows(&path, rows, HiddenBy::MountedDisk, listed_at)?;
                self.folders_under_a_disk.push_back((path, None));
                continue;
            }
            // The rows of a name that the provider leaves out stay as
            // they are. They get no mark: this device sees its own
            // files under the name, so a file that is gone from here
            // was removed here.
            if left_out.contains(&name) {
                continue;
            }
            // A file has nothing under it. The rows under a name that
            // is a file here, and no folder in the cloud, are those of
            // a folder that left both sides, and no walk goes under the
            // file to forget them.
            let a_file_has_the_name = pairs.get(&name).is_some_and(|pair| {
                pair.local.as_ref().is_some_and(|local| !local.is_dir)
                    && pair
                        .remote
                        .as_ref()
                        .is_none_or(|remote| remote.kind != RemoteEntryKind::Directory)
            });
            let a_folder_became_a_file = known_as_folder && a_file_has_the_name;
            if !a_folder_became_a_file && (listed.contains(&name) || pairs.contains_key(&name)) {
                continue;
            }
            // This device may have moved the entry while the cloud gave
            // it another name. Its rows pair the two when the rename in
            // the cloud is reported, and a later walk forgets them.
            let path = directory.join(&name);
            if self.names_on_their_way.contains(&path)
                || crate::executor::rows_may_have_moved(state_db, &mut move_hints, &path)?
            {
                continue;
            }
            // Rows with an id pair the cloud entry of that id, which can
            // be in a folder that the walk compares later. They stay
            // until the walk ends. The rows that a held entry needs, at
            // or under the name, have their place in the bound already.
            let held_before = self.rows_of_held_entries.len();
            self.rows_of_held_entries
                .retain(|rows| !rows.starts_with(&path));
            let reserved = self.rows_of_held_entries.len() < held_before;
            let holds = self.can_hold(sync_mode, 1) || self.can_hand_over(sync_mode);
            if reserved || (holds && rows_hold_an_id(state_db, &path)?) {
                if !self.is_whole_scope() {
                    // They stay past the end of this walk.
                    state_db.mark_rows_that_left_both_sides(
                        &path,
                        listed_at,
                        a_folder_became_a_file,
                    )?;
                }
                self.held_forgets.push(NameThatLeft {
                    path,
                    listed_at,
                    a_file_had_the_name: a_folder_became_a_file,
                });
                continue;
            }
            removed += state_db.remove_sync_index_tree_written_before(
                &path,
                listed_at,
                a_folder_became_a_file,
            )?;
        }
        if removed > 0 {
            crate::logging::info(
                "Forgot the sync index rows of names that left both sides",
                &[
                    ("directory", directory.display().to_string()),
                    ("rows", removed.to_string()),
                ],
            );
        }
        Ok(())
    }

    /// What the provider leaves out at or under the cloud folder of
    /// `local_path`. A folder that holds what is left out (a disk is
    /// mounted there) cannot leave the cloud.
    fn left_out_under_cloud_folder(&self, local_path: &Path) -> LeftOutUnder {
        self.volumes
            .look()
            .cloud_folder_holds_what_is_left_out(local_path)
    }

    /// The user hears of the file at `local_path`, whose name a cloud
    /// folder has that a rule hides. This is the reason that counts, also
    /// when the listing named the file for another one.
    fn name_is_taken_by_a_hidden_folder(&mut self, local_path: &Path) {
        self.unsyncable_names
            .retain(|name| name.shown_path != local_path);
        self.unsyncable_names
            .push(crate::unsyncable::UnsyncableName::taken_by_a_hidden_folder(
                local_path,
            ));
    }

    /// The entries on this device that an ignore rule hid from this
    /// walk so far; the count starts again from zero.
    pub fn take_ignored_local_entries(&mut self) -> u64 {
        std::mem::take(&mut self.stats.ignored_local_entries)
    }

    pub fn take_mirror_deltas(&mut self) -> (usize, usize) {
        let deltas = (self.stats.mirror_reverts, self.stats.mirror_deletes);
        self.stats.mirror_reverts = 0;
        self.stats.mirror_deletes = 0;
        deltas
    }

    /// Compares up to `max_directories` directories and durably
    /// enqueues the resulting convergence intents. Returns `Ok(true)`
    /// when the walk has no work left.
    ///
    /// Each directory's remote listing is a provider call; in threaded
    /// mode it runs on its own thread and the walk resumes on the slice
    /// that finds the listing ready, so a slow `enumerate` never holds
    /// the tick thread. The listings of the next folders are asked for
    /// while this one is compared. `should_continue` is consulted after
    /// each compared directory so the caller can bound the chunk by a
    /// wall-clock slice as well as by the directory budget.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn process(
        &mut self,
        provider: Arc<dyn Provider>,
        mode: &ProviderCallMode,
        sync_mode: SyncMode,
        state_db: &mut DurableStateDb,
        max_directories: usize,
        now: SystemTime,
        should_continue: &dyn Fn() -> bool,
    ) -> Result<bool, WalkError> {
        self.waits_for_a_listing = false;
        for _ in 0..max_directories {
            if self.ask_the_rules_under_a_disk(state_db, now)? {
                if !should_continue() {
                    break;
                }
                continue;
            }
            if self.pending_set_aside.is_some()
                && self
                    .path_filter
                    .as_ref()
                    .is_some_and(|filter| filter.rebuild_pending())
            {
                // A file goes back by rules that are read again now.
                return Ok(false);
            }
            if let Some(call) = self.pending_set_aside.as_mut() {
                let Some(result) = call.take() else {
                    // Still comparing on its thread.
                    return Ok(false);
                };
                self.pending_set_aside = None;
                // A comparison that panicked leaves the files where
                // they are; the next walk meets them again.
                for verdict in result.unwrap_or_default() {
                    self.recover_set_aside_file(sync_mode, state_db, &verdict, now)?;
                }
            }
            self.request_listings(&provider, mode, now);
            let Some(pending) = self.pending_enumerations.front_mut() else {
                if self.look_again_at_the_held_folders() {
                    continue;
                }
                self.forget_what_the_walk_held(state_db)?;
                return Ok(true);
            };
            let Some(result) = pending.call.take() else {
                // Still listing on the provider thread. The folders are
                // compared in order, so nothing else can progress until
                // it lands.
                self.waits_for_a_listing = true;
                return Ok(false);
            };
            let PendingEnumeration {
                directory,
                requested_at,
                requested_ticket,
                ..
            } = self
                .pending_enumerations
                .pop_front()
                .expect("pending listing");
            let listed = match result {
                Ok(Ok(listing)) => Ok(listing),
                Ok(Err(error)) if error.kind == ProviderErrorKind::NotFound => {
                    Ok(Default::default())
                }
                Ok(Err(error)) => Err(error),
                Err(panic) => Err(ProviderError::permanent(format!(
                    "enumerate panicked: {panic}"
                ))),
            };
            let (listing, left_out) = match listed {
                Ok(listing) => {
                    self.transient_failure_before = false;
                    listing
                }
                Err(error) => {
                    if self.set_aside_or_stop(directory, error)? {
                        return Ok(false);
                    }
                    if !should_continue() {
                        break;
                    }
                    continue;
                }
            };
            if left_out.directory {
                // The provider leaves the cloud folder itself out (a
                // disk was mounted over it, or above it, since the
                // walk asked). The listing says nothing about what the
                // folder holds, so nothing in it is compared: an empty
                // answer would read as a folder that the cloud
                // emptied.
                self.other_volume_dirs.push((directory, DiskSide::Cloud));
                if !should_continue() {
                    break;
                }
                continue;
            }
            if let Some(folder) = self.set_aside_before.take(&directory) {
                self.set_aside_dirs_listed.push(folder);
            }
            // An empty listing can stand for no folder.
            if !listing.entries.is_empty() {
                self.found_in_the_cloud
                    .push((directory.clone(), requested_at));
            }
            self.compare_directory(
                sync_mode,
                state_db,
                &directory,
                CloudFolder {
                    entries: listing.entries,
                    unsyncable: listing.unsyncable,
                    left_out_folds_names: left_out.folds_names,
                    left_out: left_out.names,
                    twins: listing.twins,
                    listed: requested_ticket,
                },
                requested_at,
                now,
            )?;
            self.stats.directories_compared += 1;
            self.compared_since_stop = true;
            if !self.set_aside_found.is_empty() {
                let found = std::mem::take(&mut self.set_aside_found);
                self.pending_set_aside = Some(ProviderCall::start(mode, "set-aside", move || {
                    crate::local_hash::compare_set_aside_files(found)
                }));
            }
            if !should_continue() {
                break;
            }
        }
        // The folders the last comparison found are asked for now, so
        // their listings travel while the walk waits for its next slice.
        self.request_listings(&provider, mode, now);
        let done = self.pending_dirs.is_empty()
            && self.pending_enumerations.is_empty()
            && self.pending_set_aside.is_none()
            && self.folders_under_a_disk.is_empty();
        if done && self.look_again_at_the_held_folders() {
            self.request_listings(&provider, mode, now);
            return Ok(false);
        }
        if done {
            self.forget_what_the_walk_held(state_db)?;
        }
        Ok(done)
    }

    /// Asks the rules for the next files of a folder that a disk covers,
    /// [`FILES_ASKED_IN_ONE_STEP`] at most. A rule decides over a disk, so
    /// the row of a file that one hides gets the mark of a rule. `false`
    /// when no such folder is left.
    fn ask_the_rules_under_a_disk(
        &mut self,
        state_db: &mut DurableStateDb,
        now: SystemTime,
    ) -> Result<bool, WalkError> {
        let Some((folder, after)) = self.folders_under_a_disk.pop_front() else {
            return Ok(false);
        };
        let files =
            state_db.files_under_a_disk(&folder, after.as_deref(), FILES_ASKED_IN_ONE_STEP)?;
        for file in &files {
            if self.ignores(file, false) {
                state_db.mark_hidden_rows(file, HiddenRows::At, HiddenBy::IgnoreRule, now)?;
            }
        }
        if files.len() == FILES_ASKED_IN_ONE_STEP {
            self.folders_under_a_disk
                .push_front((folder, files.last().cloned()));
        }
        Ok(true)
    }

    /// Starts the second look at the folders whose entries the walk
    /// held, when it holds any and has not looked again yet. Their
    /// listings are asked for again, as for any folder of the walk.
    fn look_again_at_the_held_folders(&mut self) -> bool {
        if self.second_look || self.held_entries.is_empty() {
            return false;
        }
        self.second_look = true;
        self.list_first(self.held_entries.keys().cloned().collect());
        true
    }

    /// Forgets the rows of the names that left both sides and that a
    /// whole-scope walk held ([`forget_names_that_left`]).
    fn forget_what_the_walk_held(
        &mut self,
        state_db: &mut DurableStateDb,
    ) -> Result<(), StateDbError> {
        if !self.is_whole_scope() {
            return Ok(());
        }
        forget_names_that_left(state_db, std::mem::take(&mut self.held_forgets))
    }

    /// The names that a walk of one folder found on neither side, and whose
    /// rows can be those of an entry that the cloud has at another place.
    /// Empty for a whole-scope walk, which looks at every place.
    pub(crate) fn take_names_that_left(&mut self) -> Vec<NameThatLeft> {
        if self.is_whole_scope() {
            return Vec::new();
        }
        std::mem::take(&mut self.held_forgets)
    }

    /// Whether a walk of one folder can hand over one more name that left
    /// both sides. Only `two-way` asks its rows for evidence of a removal.
    fn can_hand_over(&self, sync_mode: SyncMode) -> bool {
        sync_mode == SyncMode::TwoWay
            && !self.is_whole_scope()
            && self.held_forgets.len() < vapor_shared::constants::engine::RECONCILE_HELD_NAMES
    }

    /// Whether a cloud entry that is not paired with its index rows at
    /// `known_at` may still be an entry that this device moved, into a
    /// folder that the walk has not compared yet. The entry is not on
    /// this device at `known_at`, this device has no entry at `here`
    /// under any spelling (the comparison of the two goes now, with the
    /// spellings settled), and the walk has room to hold it and those
    /// rows.
    fn may_be_moved_into_a_folder_not_compared_yet(
        &self,
        sync_mode: SyncMode,
        known_at: &Path,
        here: &Path,
    ) -> bool {
        let look = self.volumes.look();
        // The entry and the name of its rows.
        self.can_hold(sync_mode, 2)
            && fs::symlink_metadata(known_at).is_err()
            && fs::symlink_metadata(here).is_err()
            && !look.path_is_outside(known_at)
            && !look.path_is_outside(here)
    }

    /// Whether the walk can hold `names` more names for its second
    /// look. Only a whole-scope walk holds, since only it compares every
    /// folder that the moved entry can be in, and only a profile that
    /// sends the moves of this device to the cloud.
    fn can_hold(&self, sync_mode: SyncMode, names: usize) -> bool {
        sync_mode.allows_local_to_remote()
            && !self.second_look
            && !self.merge_without_deletions
            && self.is_whole_scope()
            && self.held_entries.values().map(BTreeSet::len).sum::<usize>()
                + self.held_forgets.len()
                + self.rows_of_held_entries.len()
                + names
                <= vapor_shared::constants::engine::RECONCILE_HELD_NAMES
    }

    /// A listing that was on its way when the walk stopped, or when the
    /// cloud was away, is asked for again when the walk goes on: its answer
    /// is old by then, and a failure in it says nothing about that moment.
    pub fn ask_again_for_listings_on_their_way(&mut self) {
        self.transient_failure_before = false;
        let asked = std::mem::take(&mut self.pending_enumerations);
        self.list_first(asked.into_iter().map(|asked| asked.directory).collect());
    }

    /// What a listing that failed does to the walk. A fault of the
    /// folder (no permission, a folder the provider refuses) sets the
    /// folder aside, and the walk goes on with the others. A fault of
    /// the provider stops the walk, which keeps its place: a rate limit,
    /// a second network fault in a row, and a store of secrets that is
    /// locked. The count of network faults starts again after a stop, so
    /// the walk passes each folder at its second visit. The folder that
    /// the walk is about cannot be set aside: the walk ends with its
    /// error. Returns whether the walk stopped.
    fn set_aside_or_stop(
        &mut self,
        directory: PathBuf,
        error: ProviderError,
    ) -> Result<bool, WalkError> {
        let stops = match error.kind {
            ProviderErrorKind::Authentication | ProviderErrorKind::CloudRootUnavailable => {
                return Err(WalkError::Provider(error));
            }
            ProviderErrorKind::RateLimited { .. } | ProviderErrorKind::StoreUnavailable => true,
            ProviderErrorKind::Transient => {
                std::mem::replace(&mut self.transient_failure_before, true)
            }
            _ => {
                self.transient_failure_before = false;
                false
            }
        };
        if directory == self.subtree_root || self.pass_in(&directory).is_some() {
            return Err(WalkError::Provider(error));
        }
        if stops {
            self.ask_again_for_listings_on_their_way();
            self.list_first(vec![directory]);
            self.stop = Some(WalkStop {
                error,
                after_progress: std::mem::replace(&mut self.compared_since_stop, false),
            });
            return Ok(true);
        }
        self.unlisted_dirs.push((directory, error));
        Ok(false)
    }

    #[cfg(test)]
    pub(crate) fn with_nothing_left(mut self) -> Self {
        self.pending_dirs.clear();
        self
    }

    /// Puts `folders` in front of the others in the list of the walk. Those of a git
    /// repository stay before all ([`list_later`]).
    fn list_first(&mut self, folders: Vec<PathBuf>) {
        let is_of_a_repository =
            |folder: &PathBuf| crate::repository_order::is_of_a_repository(folder);
        let (of_repositories, others): (Vec<_>, Vec<_>) =
            folders.into_iter().partition(is_of_a_repository);
        let first = self
            .pending_dirs
            .iter()
            .take_while(|folder| is_of_a_repository(folder));
        let place = first.count();
        for folder in others.into_iter().rev() {
            self.pending_dirs.insert(place, folder);
        }
        for folder in of_repositories.into_iter().rev() {
            self.pending_dirs.push_front(folder);
        }
    }

    /// Asks for the listings of the next folders of the walk, up to the
    /// number the walk keeps in flight. A listing that runs on the
    /// calling thread is asked for when its folder is next: it would
    /// hold the tick for every folder asked ahead.
    fn request_listings(
        &mut self,
        provider: &Arc<dyn Provider>,
        mode: &ProviderCallMode,
        now: SystemTime,
    ) {
        let wanted = match mode {
            ProviderCallMode::Inline => 1,
            ProviderCallMode::Threaded { .. } => self.listings_in_flight,
        };
        while self.pending_enumerations.len() < wanted {
            let Some(directory) = self.pending_dirs.pop_front() else {
                return;
            };
            // A folder on a disk that is mounted inside the root, or
            // whose cloud folder is on a disk that is mounted inside
            // the cloud folder, is not compared, so its cloud folder
            // is not listed either.
            if let Some(side) = self.volumes.look().side_of_the_disk(&directory) {
                self.other_volume_dirs.push((directory, side));
                continue;
            }
            // Nor is a folder that a rule hides since the walk found it.
            if directory != self.subtree_root && self.ignores(&directory, true) {
                self.entries_left_out.push(directory);
                continue;
            }
            let remote_dir = if directory == self.scope_root {
                RemotePath::root()
            } else {
                match RemotePath::from_local(&self.scope_root, &directory) {
                    Some(path) => path,
                    None => {
                        crate::logging::warning(
                            "Reconcile walk skipped a directory outside the scope root",
                            &[("directory", directory.display().to_string())],
                        );
                        continue;
                    }
                }
            };
            let provider = provider.clone();
            let requested_ticket = crate::provider_jobs::order_ticket();
            let call = ProviderCall::start(mode, "enumerate", move || {
                provider.enumerate_with_left_out(&remote_dir)
            });
            self.pending_enumerations.push_back(PendingEnumeration {
                directory,
                call,
                requested_at: now,
                requested_ticket,
            });
        }
    }

    /// The names of `directory` that had several objects in the cloud until this listing,
    /// folded.
    fn freed_names(
        &self,
        state_db: &DurableStateDb,
        directory: &Path,
        twins: &[vapor_providers::RemoteTwins],
    ) -> Result<BTreeSet<String>, StateDbError> {
        let Some(known) = self.folders_with_twins.get(directory) else {
            return Ok(BTreeSet::new());
        };
        let mut names = crate::folder_twins::names_asked_about(state_db, directory)?;
        names.extend(known.iter().cloned());
        names.retain(|name| twins.iter().all(|twins| twins.name != *name));
        let folded = |name: &String| crate::name_collision::widest_fold(name);
        Ok(names.iter().map(folded).collect())
    }

    /// The names of `directory` that more than one object of the cloud has, also none for a
    /// folder that the runtime knows with some. A name that a rule hides for each of its
    /// objects is no business of the user. Each listing shows all of them, and a pass that
    /// compares one name of the folder is no exception.
    fn twins_to_tell(
        &self,
        directory: &Path,
        twins: &[vapor_providers::RemoteTwins],
        entries: &[RemoteEntry],
    ) -> Option<crate::folder_twins::TwinsOfAFolder> {
        let mut hidden = std::collections::HashSet::new();
        let mut seen = Vec::new();
        for twins in twins {
            let path = directory.join(&twins.name);
            let (out, shown): (Vec<_>, Vec<_>) =
                (twins.objects.iter()).partition(|object| self.ignores(&path, object.folder));
            if !shown.is_empty() {
                hidden.extend(out.into_iter().map(|object| object.id.clone()));
                seen.push(twins.clone());
            }
        }
        let twins = seen;
        if twins.is_empty() && !self.folders_with_twins.contains_key(directory) {
            return None;
        }
        let mut others = Vec::new();
        if !twins.is_empty() {
            let there = entries.iter().filter_map(|entry| entry.path.file_name());
            others.extend(there.map(str::to_string));
            let here = fs::read_dir(directory).into_iter().flatten().flatten();
            others.extend(here.map(|entry| entry.file_name().to_string_lossy().into_owned()));
        }
        Some(crate::folder_twins::TwinsOfAFolder {
            folder: directory.to_path_buf(),
            twins,
            hidden,
            others,
        })
    }

    /// The entry here, when no sync path can carry its name and no rule hides it.
    fn bad_name_here(&self, entry: &fs::DirEntry) -> Option<BadName> {
        let name = entry.file_name();
        let why = match name.to_str() {
            None => Why::NotText,
            Some(text) if text.contains('\\') => Why::Sign,
            Some(_) => return None,
        };
        let is_folder = entry.file_type().is_ok_and(|kind| kind.is_dir());
        (!self.ignores(&entry.path(), is_folder)).then(|| BadName::here(&name, is_folder, why))
    }

    /// The names of the cloud that no sync path can carry and no rule hides. A rule
    /// reads such a name as it would show here.
    fn bad_names_there(
        &self,
        directory: &Path,
        there: &[vapor_providers::UnsyncableRemoteName],
    ) -> Vec<BadName> {
        let bad = there.iter().filter_map(|there| {
            let why = match there.name.contains(char::REPLACEMENT_CHARACTER) {
                true => Why::NotText,
                false => Why::Sign,
            };
            let shown = crate::unsyncable::shown_in(directory, &there.name);
            (!self.ignores(&shown, there.folder)).then(|| {
                let (name, id) = (there.name.clone(), there.id.clone());
                BadName::new(name, Side::Cloud, there.folder, why, id)
            })
        });
        bad.collect()
    }

    /// The names of `directory` in a pass that compares one name of it. The listing has
    /// all of them, so a question about the folder opens, changes, and ends with no walk
    /// of what is under it.
    fn names_in_the_pass(
        &self,
        sync_mode: SyncMode,
        directory: &Path,
        entries: &[RemoteEntry],
        unsyncable_there: &[vapor_providers::UnsyncableRemoteName],
        second_spellings: &[BadName],
    ) -> Option<crate::folder_names::NamesOfAFolder> {
        // A pass over the name of nothing is a look at all names.
        let nothing = crate::name_collision::widest_fold(vapor_shared::new_name::NAME_OF_NOTHING);
        if unsyncable_there.is_empty()
            && !self.folders_asked_about.contains(directory)
            && self.pass_in(directory) != Some(&nothing)
        {
            return None;
        }
        // A folder that nobody can read says nothing about its names.
        let here: Vec<fs::DirEntry> = match fs::read_dir(directory) {
            Ok(entries) => entries.flatten().collect(),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Vec::new(),
            Err(_) => return None,
        };
        let mut bad: Vec<BadName> = here
            .iter()
            .filter_map(|one| self.bad_name_here(one))
            .collect();
        bad.extend_from_slice(second_spellings);
        bad.extend(self.bad_names_there(directory, unsyncable_there));
        if sync_mode != SyncMode::PushOnly {
            bad.extend(entries.iter().filter_map(|entry| {
                let name = entry.path.file_name()?;
                let is_folder = entry.kind == RemoteEntryKind::Directory;
                let is_refused = crate::folder_names::the_disk_refuses(&self.scope_root, name)
                    && !self.ignores(&directory.join(name), is_folder);
                is_refused.then(|| self.refused_by_the_disk(name, is_folder, entry.id.as_deref()))
            }));
        }
        self.names_to_tell(sync_mode, directory, bad, || {
            let there = entries.iter().filter_map(|entry| entry.path.file_name());
            let here = here
                .iter()
                .map(|entry| entry.file_name().to_string_lossy().into_owned());
            there.map(str::to_string).chain(here).collect()
        })
    }

    /// A name of the cloud that the disk here refuses. A backend with no id for a file
    /// finds it by its name.
    fn refused_by_the_disk(&self, name: &str, is_folder: bool, id: Option<&str>) -> BadName {
        let id = id.map_or_else(
            || crate::folder_names::key_of(name.as_ref()),
            str::to_string,
        );
        BadName::new(name.to_string(), Side::Cloud, is_folder, Why::Disk, id)
    }

    /// The files that are here as conflict copies because `directory` cannot hold their names
    /// next to the ones of others, without those that a rule hides.
    fn second_spellings(
        &self,
        directory: &Path,
        aliases: &BTreeMap<String, String>,
    ) -> Vec<BadName> {
        let bad = aliases.iter().filter_map(|(name, copy)| {
            let bad = BadName::of_a_copy(directory, copy.as_ref(), name.clone())?;
            // A rule can hide the copies alone.
            let hidden = self.ignores(&directory.join(&bad.name), false)
                || self.ignores(&directory.join(copy), false);
            (!hidden).then_some(bad)
        });
        bad.collect()
    }

    /// The names of `directory` that one of the two sides cannot hold, each with a new name
    /// that none of `others` has. A folder with an open question and no such name any more
    /// is told of too.
    fn names_to_tell(
        &self,
        sync_mode: SyncMode,
        directory: &Path,
        mut names: Vec<BadName>,
        others: impl FnOnce() -> Vec<String>,
    ) -> Option<crate::folder_names::NamesOfAFolder> {
        if names.is_empty() {
            if !self.folders_asked_about.contains(directory) {
                return None;
            }
        } else {
            names.sort_by(|a, b| (&a.name, &a.id).cmp(&(&b.name, &b.id)));
            let hides =
                |name: &str, is_folder: bool| self.ignores(&directory.join(name), is_folder);
            let root = &self.scope_root;
            crate::folder_names::with_new_names(&mut names, root, sync_mode, others(), &hides);
        }
        Some(crate::folder_names::NamesOfAFolder {
            folder: directory.to_path_buf(),
            names,
        })
    }

    /// Judges the name `path`, which the cloud folder refused because it
    /// holds another spelling of it. While both names are there and
    /// neither goes by itself, the user is asked and the name takes no
    /// part in the comparison: nothing under it can go up. In `pull-only`
    /// nothing goes up at all, so each name is free, and the comparison
    /// removes what the cloud does not hold. A name that an earlier step
    /// left out of `pairs` (a rename that waits, a mounted disk) gets no
    /// verdict.
    fn judge_a_taken_name(
        &mut self,
        sync_mode: SyncMode,
        state_db: &DurableStateDb,
        (path, here): (&Path, &crate::unsyncable::TakenHere),
        names_in_the_cloud: &[String],
        hidden: &BTreeSet<String>,
        pairs: &mut BTreeMap<String, EntryPair>,
    ) -> Result<(), WalkError> {
        use crate::unsyncable::{NameVerdict, UnsyncableName};
        let (Some(directory), Some(name)) = (
            path.parent(),
            path.file_name().and_then(|name| name.to_str()),
        ) else {
            return Ok(());
        };
        if self.outside_the_pass(directory, name) {
            return Ok(());
        }
        let folded = crate::name_collision::fold(name);
        let other = names_in_the_cloud.iter().find(|other| {
            other.as_str() != name
                && (**other == here.stored || crate::name_collision::fold(other) == folded)
        });
        let verdict = match (pairs.get(name), other) {
            _ if sync_mode == SyncMode::PullOnly
                || hidden.contains(name)
                || !crate::name_collision::exactly_present(path) =>
            {
                NameVerdict::Free
            }
            (
                Some(EntryPair {
                    remote: Some(_), ..
                }),
                _,
            )
            | (Some(_), None) => NameVerdict::Free,
            (None, _) => return Ok(()),
            (Some(_), Some(other)) => {
                let stored = directory.join(other);
                // A cloud folder that a disk is mounted in never goes.
                let goes = !hidden.contains(other)
                    && !crate::name_collision::exactly_present(&stored)
                    && (sync_mode == SyncMode::PushOnly
                        || state_db.sync_index_has_unhidden_rows_at_or_under(&stored)?)
                    && self.left_out_under_cloud_folder(&stored) == LeftOutUnder::Nothing;
                if goes {
                    NameVerdict::Free
                } else if !here.compared
                    && state_db.sync_index_has_unhidden_rows_at_or_under(path)?
                {
                    NameVerdict::Compared
                } else if !here.compared
                    && !crate::root_identity::local_root_is_adopted(state_db, &self.scope_root)
                {
                    // The walk renames nothing in such a root, so the
                    // two names can be one rename that is still to come.
                    return Ok(());
                } else {
                    self.unsyncable_names
                        .push(UnsyncableName::taken(path, other));
                    pairs.remove(name);
                    NameVerdict::Taken
                }
            }
        };
        self.name_verdicts.push((path.to_path_buf(), verdict));
        Ok(())
    }

    fn compare_directory(
        &mut self,
        sync_mode: SyncMode,
        state_db: &mut DurableStateDb,
        directory: &Path,
        cloud: CloudFolder,
        listed_at: SystemTime,
        now: SystemTime,
    ) -> Result<(), WalkError> {
        let CloudFolder {
            entries: remote_entries,
            unsyncable: unsyncable_there,
            left_out: left_out_in_the_cloud,
            left_out_folds_names,
            twins,
            listed: listing_ticket,
        } = cloud;
        // Every name that the cloud folder holds, whatever the steps
        // below leave out: a name that a rule hides takes the place of
        // another spelling too.
        let refused_here: Vec<(PathBuf, crate::unsyncable::TakenHere)> = self
            .names_taken
            .iter()
            .filter(|(path, _)| path.parent() == Some(directory))
            .map(|(path, here)| (path.clone(), here.clone()))
            .collect();
        let names_in_the_cloud: Vec<String> = if refused_here.is_empty() {
            Vec::new()
        } else {
            remote_entries
                .iter()
                .filter_map(|entry| entry.path.file_name().map(ToOwned::to_owned))
                .chain(left_out_in_the_cloud.iter().cloned())
                .collect()
        };
        let mut pairs: BTreeMap<String, EntryPair> = BTreeMap::new();
        // Names that an ignore rule kept out of this comparison.
        let mut hidden: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
        // The cloud folders among them: a file here cannot go up under
        // such a name.
        let mut hidden_cloud_folders: BTreeSet<String> = BTreeSet::new();
        // The local names that are on another volume than the root, as
        // this folder tells two names apart: folded where its volume
        // folds them. The cloud entry of such a name is left out with
        // it.
        let folds_case = crate::name_collision::folds_case_at(directory);
        let as_this_folder_reads = |name: &str| {
            if folds_case {
                crate::name_collision::fold(name)
            } else {
                name.to_string()
            }
        };
        let mut on_another_volume: std::collections::BTreeSet<String> =
            std::collections::BTreeSet::new();

        if self
            .waiting_renames
            .iter()
            .flatten()
            .any(|path| directory.starts_with(path))
        {
            // The walk was on its way into the folder when the cloud
            // gave it another path.
            self.entries_left_out.push(directory.to_path_buf());
            return Ok(());
        }
        if self.the_folder_moved_since_the_list(
            state_db,
            directory,
            listing_ticket,
            &remote_entries,
            now,
        )? {
            return Ok(());
        }
        let in_the_pass = self.pass_in(directory).is_some();
        if in_the_pass {
            let freed = self.freed_names(state_db, directory, &twins)?;
            if let Some(pass) = &mut self.holder_pass {
                pass.freed = freed;
            }
        }
        if let Some(folder) = crate::remote_sync::first_respelled_folder(directory) {
            // The folder of another cloud folder can land under this name
            // while the walk is on its way here. The listing below would
            // take its files for the ones of this folder.
            self.entries_left_out.push(directory.to_path_buf());
            state_db.enqueue_intents_coalesced(
                &[(folder, PendingIntentKind::ReconcileSubtree, now)],
                crate::safeguards::IntentSource::Fresh,
            )?;
            return Ok(());
        }
        let volumes = self.volumes.look();
        if let Some(side) = volumes.side_of_the_disk(directory) {
            // The folder itself is on a disk mounted inside the root (a
            // walk that an event or a cloud change asked for there).
            // Nothing in it syncs, so nothing in it is compared.
            self.other_volume_dirs.push((directory.to_path_buf(), side));
            return Ok(());
        }
        // A link is never entered: the listing below would follow it,
        // and compare the folder that it names with the cloud folder of
        // another one. The folder itself can be the link, or one above
        // it (a walk that a cloud change asked for there), and it can
        // have become one since the walk put it in its queue.
        if let Ok(Some(link)) = vapor_shared::paths::link_on_the_way(&self.scope_root, directory) {
            crate::logging::debug(
                "Reconcile walk did not enter a link",
                &[("link", link.display().to_string())],
            );
            return Ok(());
        }
        // Nothing in a folder whose ignore rules are not known is
        // compared: what a rule may hide would go to the cloud, and a
        // mirror would remove it.
        if let Some(unknown) = self
            .path_filter
            .as_ref()
            .and_then(|filter| filter.unknown_rules_at_or_above(directory))
        {
            self.dirs_with_unknown_rules.push(unknown);
            return Ok(());
        }
        // The folders above this one: where the walk starts it listed
        // none of them, and a walk that spans ticks listed them at an
        // earlier one. An ignore file there that the rules in force were
        // not read from holds this folder until they are. So does a
        // read of the rules that runs (a rule that `vapor.json`
        // changed): the rules in force may be out of date.
        if self.path_filter.as_ref().is_some_and(|filter| {
            !filter.holds_the_rules_above(directory) || filter.rebuild_pending()
        }) {
            crate::logging::info(
                "The ignore rules for this folder are not loaded; walking it after the reload",
                &[("directory", directory.display().to_string())],
            );
            self.dirs_waiting_for_rules.push(directory.to_path_buf());
            return Ok(());
        }
        // The names that the provider left out of the cloud listing: a
        // disk is mounted at that folder of the cloud folder. What the
        // folder holds is on the disk, or is hidden by it. Not listed
        // is not gone: the name is out of sight on both sides, and its
        // index rows stay.
        let mut left_out: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
        let left_out_as_read: std::collections::BTreeSet<String> = left_out_in_the_cloud
            .iter()
            .map(|name| as_this_folder_reads(name))
            .collect();
        for name in &left_out_in_the_cloud {
            if self.outside_the_pass(directory, name) {
                continue;
            }
            self.other_volume_dirs
                .push((directory.join(name), DiskSide::Cloud));
            left_out.insert(name.clone());
        }
        // An entry of this device is under such a name by the rule of
        // this folder, or by the word of the provider: the two volumes
        // can tell names apart in two ways. Where the listing says
        // that its folder holds two spellings as one name, a name that
        // differs from a left-out one in case only, with no entry of
        // its own in the listing, is under it by the listing itself.
        // The provider answers from the mounts of this moment, and the
        // disk can have left since the listing, which says nothing of
        // what it hid.
        let (left_out_folded, listed_in_the_cloud): (
            std::collections::BTreeSet<String>,
            std::collections::BTreeSet<String>,
        ) = if !left_out_folds_names {
            Default::default()
        } else {
            (
                left_out_in_the_cloud
                    .iter()
                    .map(|name| crate::name_collision::fold(name))
                    .collect(),
                remote_entries
                    .iter()
                    .filter_map(|entry| entry.path.file_name().map(ToOwned::to_owned))
                    .collect(),
            )
        };
        let is_left_out_in_the_cloud = |name: &str, path: &Path| {
            !left_out_as_read.is_empty()
                && (left_out_as_read.contains(&as_this_folder_reads(name))
                    || (left_out_folded.contains(&crate::name_collision::fold(name))
                        && !listed_in_the_cloud.contains(name))
                    || volumes.place_in_the_cloud_is_left_out(path))
        };

        // The names of entries here that are neither a file nor a
        // folder, as this folder reads names: no comparison, but no
        // folder either.
        let mut links_here: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
        // Told only when the folder is compared: what its rules hide has to be known.
        let aliases: BTreeMap<String, String> =
            state_db.name_aliases_in(directory)?.into_iter().collect();
        let mut bad_names = self.second_spellings(directory, &aliases);
        let names_of_the_pass = match in_the_pass {
            true => self.names_in_the_pass(
                sync_mode,
                directory,
                &remote_entries,
                &unsyncable_there,
                &bad_names,
            ),
            false => None,
        };
        let twins_to_tell = self.twins_to_tell(directory, &twins, &remote_entries);
        match fs::read_dir(directory) {
            Ok(entries) => {
                for entry in entries.flatten() {
                    let Some(name) = entry.file_name().to_str().map(ToOwned::to_owned) else {
                        // Non-UTF-8 names are unrepresentable in the sync
                        // path model; the runtime asks about them one time
                        // instead of logging on every walk.
                        bad_names.extend(self.bad_name_here(&entry));
                        continue;
                    };
                    // The ignore file of the folder holds the rules for
                    // the name of the pass, so it is read in the pass.
                    // An item that was set aside counts under the name
                    // that it had.
                    let outside = self.outside_the_pass(
                        directory,
                        crate::conflict::set_aside_original_name(&name)
                            .flatten()
                            .unwrap_or(&name),
                    );
                    if outside
                        && !self
                            .path_filter
                            .as_ref()
                            .is_some_and(|filter| filter.is_ignore_file(&entry.path()))
                    {
                        continue;
                    }
                    if name.contains('\\') {
                        // A name the remote path model refuses. Asked
                        // about one time, like a name that is not UTF-8;
                        // a folder is not entered, so nothing under it
                        // logs a warning on every pass.
                        bad_names.extend(self.bad_name_here(&entry));
                        continue;
                    }
                    // One that a killed daemon left keeps git from the branch.
                    if name.ends_with(".lock")
                        && crate::git_at_work::remove_a_lock_that_stayed(&entry.path())
                    {
                        continue;
                    }
                    if vapor_providers::filesystem::is_internal_file_name(&name) {
                        if let Some(original) = crate::conflict::set_aside_original_name(&name) {
                            // An old file that nobody needs. It holds no
                            // name: what is at its name counts.
                            if let Some(known) = crate::files_aside::waits_at(&entry.path()) {
                                if known != entry.path() {
                                    self.moved_old_files.push(entry.path());
                                }
                                continue;
                            }
                            // Vapor sets aside files and folders. A link
                            // under such a name never goes back, so it
                            // holds no name from the comparison.
                            if entry
                                .file_type()
                                .is_ok_and(|kind| kind.is_file() || kind.is_dir())
                            {
                                self.set_aside_found.push(SetAsideFile {
                                    aside: entry.path(),
                                    original_name: original.map(str::to_owned),
                                });
                            }
                            continue;
                        }
                        // Reap orphaned staging temps (a download, a
                        // restore from the trash) from unclean stops as we
                        // pass over them; in-flight (young) temps are left
                        // alone. A stale folder goes on a worker.
                        if vapor_providers::filesystem::reap_if_stale_temp_file(
                            &entry.path(),
                            &name,
                            now,
                        ) {
                            self.stale_temp_folders.push(entry.path());
                        }
                        continue;
                    }
                    // An ignore file whose rules are not in force (it
                    // came with a folder that moved in, or changed with
                    // no watcher event): this folder is compared when
                    // they are.
                    if let Some(filter) = &self.path_filter
                        && filter.is_ignore_file(&entry.path())
                        && let Some(state) = ignore_file_state(&entry.path())
                        && !filter.covers_or_requests(&entry.path(), state)
                    {
                        crate::logging::info(
                            "A folder holds an ignore file whose rules are not loaded; comparing it after the reload",
                            &[("directory", directory.display().to_string())],
                        );
                        self.dirs_waiting_for_rules.push(directory.to_path_buf());
                        return Ok(());
                    }
                    if outside {
                        continue;
                    }
                    // A link is not followed: it counts as what it is,
                    // never as the folder it points at.
                    let is_folder = entry.file_type().is_ok_and(|kind| kind.is_dir());
                    if self.ignores(&entry.path(), is_folder) {
                        // The second look lists a folder that the first
                        // look counted.
                        if !self.second_look
                            && self.path_filter.as_ref().is_some_and(|filter| {
                                filter.is_ignored_by_rule(&entry.path(), is_folder)
                            })
                        {
                            self.stats.ignored_local_entries += 1;
                        }
                        hidden.insert(name);
                        continue;
                    }
                    let metadata = match entry.path().symlink_metadata() {
                        Ok(metadata) => metadata,
                        // Gone between the listing and the stat (an
                        // `rm -rf` that runs under the walk): the entry
                        // is absent now, as its own event will say.
                        Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
                        // The entry was just listed, so it exists: any
                        // other stat failure is transient (permission,
                        // EIO). Never let it read as "locally absent":
                        // that would drive a strict-mirror remote delete
                        // of content that is still present. Abandon this
                        // directory; it is walked again later.
                        Err(error) => {
                            crate::logging::warning(
                                "Reconcile walk cannot stat a local entry; deferring the directory",
                                &[
                                    ("path", entry.path().display().to_string()),
                                    ("error", error.to_string()),
                                ],
                            );
                            self.unreadable_dirs.push((
                                directory.to_path_buf(),
                                crate::path_filter::cause_of(&error),
                            ));
                            return Ok(());
                        }
                    };
                    // A disk mounted at this entry. When the disk goes,
                    // the folder is empty and no event says so: what
                    // synced through it would read as deleted here. So
                    // it is left out, with the cloud entry of its name.
                    if volumes.entry_is_outside(&entry.path(), &metadata) {
                        self.other_volume_dirs
                            .push((entry.path(), DiskSide::ThisDevice));
                        on_another_volume.insert(as_this_folder_reads(&name));
                        hidden.insert(name);
                        continue;
                    }
                    // The provider left this name out of the cloud
                    // listing: the entry of this device is out of
                    // sight with it, whatever it is. Asked after the
                    // two checks above: a name that this device hides
                    // on its own keeps the mark on its rows.
                    if is_left_out_in_the_cloud(&name, &entry.path()) {
                        left_out.insert(name);
                        continue;
                    }
                    // Regular files and directories only: symlinks,
                    // FIFOs, sockets, and device nodes are outside the
                    // sync contract (the executor refuses them too:
                    // hashing a FIFO would block forever).
                    if !metadata.is_file() && !metadata.is_dir() {
                        links_here.insert(as_this_folder_reads(&name));
                        continue;
                    }
                    pairs.entry(name).or_default().local = Some(LocalEntry {
                        path: entry.path(),
                        is_dir: metadata.is_dir(),
                        size_bytes: metadata.len(),
                        version: LocalVersion::of(&metadata),
                    });
                }
            }
            Err(error) => match failed_listing(
                error.kind(),
                || {
                    let is_a_file = |path: &Path| {
                        fs::symlink_metadata(path).is_ok_and(|metadata| metadata.is_file())
                    };
                    // A root that is a file keeps its error: the status
                    // says why nothing syncs. So does a link or a special
                    // file that took the name since the look above: the
                    // next walk finds it there.
                    directory != self.scope_root
                        && (is_a_file(directory)
                            || crate::executor::a_file_above(&self.scope_root, directory)
                                .is_some_and(|above| is_a_file(&above)))
                },
                || directory != self.scope_root && fs::symlink_metadata(directory).is_ok(),
            ) {
                FailedListing::Gone => {}
                // The walk of the folder that holds the file compares
                // the file with the cloud folder. Nothing under the
                // file is read as removed before that.
                FailedListing::UnderAFile => {
                    crate::logging::info(
                        "A folder of the walk is under a file here; the walk leaves it to the comparison of the file",
                        &[("directory", directory.display().to_string())],
                    );
                    self.entries_left_out.push(directory.to_path_buf());
                    return Ok(());
                }
                // A non-NotFound read failure (EPERM/EACCES/EMFILE/EIO) is
                // NOT a positively-observed empty directory. Falling through
                // with an empty local view would classify every remote entry
                // as local-only and strict-mirror-delete the cloud tree (or
                // churn spurious downloads in two-way). Skip the directory
                // entirely and let a later reconcile pass retry once the
                // error clears.
                FailedListing::Unreadable => {
                    crate::logging::warning(
                        "Reconcile walk cannot read a local directory; deferring it",
                        &[
                            ("directory", directory.display().to_string()),
                            ("error", error.to_string()),
                        ],
                    );
                    self.unreadable_dirs.push((
                        directory.to_path_buf(),
                        crate::path_filter::cause_of(&error),
                    ));
                    return Ok(());
                }
            },
        }

        // A remote name materialized under an alias pairs with its
        // local copy, not with the name it cannot have here.
        let shown_in_part: BTreeSet<String> = (twins.into_iter())
            .map(|twins| aliases.get(&twins.name).cloned().unwrap_or(twins.name))
            .collect();
        for entry in remote_entries {
            let Some(name) = entry.path.file_name().map(ToOwned::to_owned) else {
                continue;
            };
            let name = aliases.get(&name).cloned().unwrap_or(name);
            if self.outside_the_pass(directory, &name) {
                continue;
            }
            // Remote entries are judged by the local path they would
            // converge onto, so one rule set governs both directions.
            let is_folder = entry.kind == vapor_providers::RemoteEntryKind::Directory;
            let is_ignored = self.ignores(&directory.join(&name), is_folder);
            if is_ignored && is_folder {
                hidden_cloud_folders.insert(name.clone());
            }
            if is_ignored
                || (!on_another_volume.is_empty()
                    && on_another_volume.contains(&as_this_folder_reads(&name)))
            {
                hidden.insert(name);
                continue;
            }
            // Another spelling of a name that the provider left out,
            // on a cloud folder that keeps the two apart.
            if left_out_as_read.contains(&as_this_folder_reads(&name)) {
                left_out.insert(name);
                continue;
            }
            pairs.entry(name).or_default().remote = Some(entry);
        }

        // The index can hold such a name under a spelling that neither
        // side has now. Its rows are out of sight too: left to the
        // step below, they would count as rows of a name that left
        // both sides, and go.
        if !on_another_volume.is_empty() || !left_out_as_read.is_empty() {
            let mut indexed: BTreeSet<String> = state_db
                .sync_index_names_in(directory)?
                .into_keys()
                .collect();
            indexed.extend(state_db.synced_folder_names_in(directory)?);
            for name in indexed {
                if self.outside_the_pass(directory, &name) {
                    continue;
                }
                let path = directory.join(&name);
                if on_another_volume.contains(&as_this_folder_reads(&name)) {
                    hidden.insert(name);
                } else if is_left_out_in_the_cloud(&name, &path) {
                    // A name that a rule hides here and that this
                    // device no longer has: what was removed under
                    // the rule was not removed from sync.
                    if self.ignores(&path, true) || self.ignores(&path, false) {
                        hidden.insert(name);
                    } else {
                        left_out.insert(name);
                    }
                }
            }
        }

        // What each name is on each side, read before the steps below
        // take names out of `pairs`: a question about a file against a
        // folder is judged on what the listings hold, not on what this
        // comparison acts on.
        let mut sides: BTreeMap<String, NameSides> = BTreeMap::new();
        for (name, pair) in &pairs {
            let found = sides.entry(as_this_folder_reads(name)).or_default();
            if let Some(local) = &pair.local {
                found.file_here |= !local.is_dir;
                found.folder_here |= local.is_dir;
            }
            if let Some(remote) = &pair.remote {
                found.file_there |= remote.kind == RemoteEntryKind::File;
                found.folder_there |= remote.kind == RemoteEntryKind::Directory;
            }
        }
        for name in &links_here {
            sides.entry(name.clone()).or_default().link_here = true;
        }

        let mut batch: Vec<(PathBuf, PendingIntentKind, SystemTime)> = Vec::new();
        let mut listed: std::collections::BTreeSet<String> = pairs.keys().cloned().collect();
        // The second look at a held folder compares the held names and
        // no other: the first look compared the rest of the folder, and
        // what left both sides there.
        let held_here = if self.second_look {
            self.held_entries.remove(directory)
        } else {
            None
        };
        if let Some(held) = &held_here {
            pairs.retain(|name, _| held.contains(name));
        }
        self.leave_out_what_is_owed_a_move(state_db, directory, &mut pairs, &mut listed, now)?;
        self.leave_out_what_waits_for_its_rename(directory, &mut pairs, &mut listed);
        self.leave_out_what_moved_since_the_list(
            state_db,
            directory,
            listing_ticket,
            &mut pairs,
            &mut listed,
            now,
        )?;
        self.settle_moves(
            sync_mode,
            state_db,
            directory,
            &mut pairs,
            &mut listed,
            (listed_at, now),
        )?;
        listed.extend(self.settle_spellings(
            (sync_mode, &shown_in_part),
            state_db,
            directory,
            &mut pairs,
            &mut batch,
            now,
        )?);
        // The holder pass compares one name, and a second look the held
        // names: the records of the other entries of the folder stay.
        let compared = match (&held_here, self.pass_in(directory)) {
            (Some(held), _) => crate::spelling_waits::Compared::Names(
                held.iter()
                    .map(|name| crate::name_collision::widest_fold(name))
                    .collect(),
            ),
            (None, Some(folded)) => {
                crate::spelling_waits::Compared::Names(BTreeSet::from([folded.to_string()]))
            }
            (None, None) => crate::spelling_waits::Compared::Every,
        };
        self.spelling_verdicts
            .push(crate::spelling_waits::SpellingVerdict {
                directory: directory.to_path_buf(),
                compared,
                listed: listing_ticket,
                waits: std::mem::take(&mut self.spelling_waits_here),
            });
        if held_here.is_none() {
            self.forget_names_that_left_both_sides(
                sync_mode,
                state_db,
                directory,
                &listed,
                OutOfSight {
                    hidden: &hidden,
                    left_out: &left_out,
                },
                &pairs,
                listed_at,
            )?;
        }

        // The disk of this device can refuse a name of the cloud. Such an entry
        // takes no part in the comparison: no download can give it its name.
        if sync_mode != SyncMode::PushOnly {
            let refused: Vec<String> = pairs
                .iter()
                .filter(|(_, pair)| pair.local.is_none() && pair.remote.is_some())
                .filter(|(name, _)| crate::folder_names::the_disk_refuses(&self.scope_root, name))
                .map(|(name, _)| name.clone())
                .collect();
            for name in refused {
                let remote = pairs.remove(&name).and_then(|pair| pair.remote);
                let is_folder = (remote.as_ref())
                    .is_some_and(|remote| remote.kind == RemoteEntryKind::Directory);
                let id = remote.and_then(|remote| remote.id);
                bad_names.push(self.refused_by_the_disk(&name, is_folder, id.as_deref()));
            }
        }
        self.folder_names.extend(names_of_the_pass);
        self.twins_found.extend(twins_to_tell);
        // The second look at a folder has only a part of its names. A folder that the first
        // look held is compared whole then.
        if !in_the_pass && held_here.is_none() {
            bad_names.extend(self.bad_names_there(directory, &unsyncable_there));
            let told = self.names_to_tell(sync_mode, directory, bad_names, || {
                let of_the_cloud = pairs.keys().chain(&hidden).chain(&left_out).cloned();
                let here = fs::read_dir(directory).into_iter().flatten().flatten();
                let here = here.map(|entry| entry.file_name().to_string_lossy().into_owned());
                of_the_cloud.chain(here).collect()
            });
            self.folder_names.extend(told);
        }

        // Remote-only names that differ only by case cannot all
        // materialize on a case-insensitive local filesystem. The
        // lexically first one proceeds; the rest are collisions, the
        // same verdict a later walk would reach once the first exists.
        // Folders are all entered: one that is empty, or that holds only
        // files that a rule hides, never comes down, and would keep the
        // name for good. The first file that lands takes it, and no file
        // lands in a folder of another spelling.
        let mut skipped_aliases: std::collections::BTreeSet<String> =
            std::collections::BTreeSet::new();
        if sync_mode != SyncMode::PushOnly && crate::name_collision::folds_case_at(directory) {
            // The index has rows under one of the folders: this device had
            // it. The others wait until the cloud has the removal, or until
            // a mirror brought it back. A file that takes the name before
            // would read as a rename of that folder.
            let mut folders: BTreeMap<String, Vec<&String>> = BTreeMap::new();
            for (name, pair) in &pairs {
                if pair.local.is_none()
                    && (pair.remote.as_ref())
                        .is_some_and(|remote| remote.kind == RemoteEntryKind::Directory)
                {
                    folders
                        .entry(crate::name_collision::widest_fold(name))
                        .or_default()
                        .push(name);
                }
            }
            for names in folders.into_values().filter(|names| names.len() > 1) {
                let mut was_here = None;
                for name in &names {
                    if state_db.sync_index_has_unhidden_rows_under(&directory.join(name))? {
                        was_here = Some(*name);
                    }
                }
                let Some(was_here) = was_here else {
                    continue;
                };
                // Nothing removes the rows that are left, so nothing of the
                // folder is judged by them here.
                if (names.iter())
                    .any(|name| self.waited_long_enough.contains(&directory.join(name)))
                {
                    skipped_aliases.insert(was_here.clone());
                    continue;
                }
                for name in names.into_iter().filter(|name| *name != was_here) {
                    self.folder_clashes
                        .push((directory.join(name), directory.join(was_here)));
                    skipped_aliases.insert(name.clone());
                }
            }
        }
        if crate::name_collision::folds_case_at(directory) {
            let mut by_fold: BTreeMap<String, Vec<String>> = BTreeMap::new();
            for (name, pair) in &pairs {
                if pair.local.is_none() && pair.remote.is_some() {
                    by_fold
                        .entry(crate::name_collision::fold(name))
                        .or_default()
                        .push(name.clone());
                }
            }
            for names in by_fold.into_values() {
                let holds_a_file = names.iter().any(|name| {
                    (pairs.get(name).and_then(|pair| pair.remote.as_ref()))
                        .is_some_and(|remote| remote.kind == RemoteEntryKind::File)
                });
                if names.len() < 2 || !holds_a_file {
                    continue;
                }
                let winner = directory.join(&names[0]);
                for name in &names[1..] {
                    let wanted = directory.join(name);
                    if let Some(remote) = pairs.get(name).and_then(|pair| pair.remote.clone()) {
                        self.materialize_colliding_remote(
                            state_db, &wanted, &winner, &remote, now,
                        )?;
                    }
                    skipped_aliases.insert(name.clone());
                }
            }
        }

        // The names whose file or folder a crash left set aside in this
        // folder, or that a worker removes right now. It goes back after
        // this comparison, so an empty name is no removal while its item
        // waits: the next comparison judges it.
        let set_aside_names: std::collections::BTreeSet<String> = self
            .set_aside_found
            .iter()
            .filter(|file| file.aside.parent() == Some(directory))
            .filter_map(|file| file.original_name.as_deref())
            .map(as_this_folder_reads)
            .collect();
        // A question about a file against a folder ends when its name
        // is no longer one: a side is gone, or both sides are of one
        // kind. A question further down ends when the name above it is
        // not a folder on both sides: nothing under it can be one then.
        // A name that this comparison left out (an ignored name, a disk,
        // a name left out of the cloud listing or of this pass, an
        // alias, a file set aside) keeps its question, and so does a
        // question asked after the cloud listing was read: the listing
        // can be older than what the question is about. A file here whose
        // name a hidden cloud folder has gets a question of its own.
        // By the same rules, a question about files that do not sync ends
        // when the cloud holds no folder at the name.
        let a_clash = state_db.open_decisions_under(
            crate::type_mismatch::DECISION_KIND,
            directory,
            listed_at,
        )?;
        let cloud_only = state_db.open_decisions_under(
            crate::cloud_only_files::DECISION_KIND,
            directory,
            listed_at,
        )?;
        for ((id, path), is_a_clash) in a_clash
            .into_iter()
            .map(|question| (question, true))
            .chain(cloud_only.into_iter().map(|question| (question, false)))
        {
            let Some(name) = path
                .strip_prefix(directory)
                .ok()
                .and_then(|rest| rest.iter().next())
                .and_then(|name| name.to_str())
            else {
                continue;
            };
            let wanted = as_this_folder_reads(name);
            let is_wanted = |other: &String| as_this_folder_reads(other) == wanted;
            let has_a_question_of_its_own = is_a_clash
                && hidden_cloud_folders.iter().any(is_wanted)
                && sides.get(&wanted).is_some_and(|found| found.file_here);
            if self.outside_the_pass(directory, name)
                || (hidden.iter().any(is_wanted) && !has_a_question_of_its_own)
                || left_out.iter().any(is_wanted)
                || skipped_aliases.iter().any(is_wanted)
                || set_aside_names.contains(&wanted)
                || aliases
                    .iter()
                    .any(|(remote, local)| is_wanted(remote) || is_wanted(local))
            {
                continue;
            }
            let can_hold = sides.get(&wanted).is_some_and(|found| {
                if !is_a_clash {
                    found.folder_there
                } else if path.parent() == Some(directory) {
                    found.file_here && found.folder_there
                        || found.folder_here && found.file_there
                        || found.link_here && (found.file_there || found.folder_there)
                } else {
                    found.folder_here && found.folder_there
                }
            });
            if !can_hold && !self.questions_gone.contains(&id) {
                self.questions_gone.push(id);
            }
        }
        for (path, here) in refused_here {
            self.judge_a_taken_name(
                sync_mode,
                state_db,
                (&path, &here),
                &names_in_the_cloud,
                &hidden,
                &mut pairs,
            )?;
        }
        // The folders that both sides hold under one name, for a folder that
        // only the cloud holds and whose name one of them has here.
        let is_folder_there = |pair: &EntryPair| {
            (pair.remote.as_ref()).is_some_and(|remote| remote.kind == RemoteEntryKind::Directory)
        };
        let mut folders_on_both_sides: BTreeSet<String> = BTreeSet::new();
        if (pairs.values()).any(|pair| pair.local.is_none() && is_folder_there(pair)) {
            let on_both = pairs.iter().filter(|(_, pair)| {
                pair.local.as_ref().is_some_and(|local| local.is_dir) && is_folder_there(pair)
            });
            folders_on_both_sides.extend(on_both.map(|(name, _)| name.clone()));
        }
        let mut sizes = QueuedSizes::default();
        let has_a_head_in_the_cloud = (pairs.get("HEAD")).is_some_and(|pair| pair.remote.is_some());
        for (name, pair) in pairs {
            sizes.next_pair(&batch, &pair);
            if skipped_aliases.contains(&name) {
                continue;
            }
            let local_path = directory.join(&name);
            // A cloud folder that a rule hides has the name of this file.
            // An upload cannot take the name, and no answer of the user
            // may touch a folder that they hid: they are told, and can
            // rename the file or change the rule.
            let has_no_name_in_the_cloud = sync_mode.allows_local_to_remote()
                && pair.remote.is_none()
                && pair.local.as_ref().is_some_and(|local| !local.is_dir)
                && hidden_cloud_folders.contains(&name);
            // The cloud holds two objects of the name, and the one that the
            // listing shows is hidden by a rule. That says nothing about
            // the other one, so what is here is neither removed nor sent.
            if pair.remote.is_none() && hidden.contains(&name) && shown_in_part.contains(&name) {
                if has_no_name_in_the_cloud {
                    self.name_is_taken_by_a_hidden_folder(&local_path);
                }
                continue;
            }
            // A folder here that has unknown ignore rules, or holds a
            // folder that does, is entered and nothing else: a removal
            // or a file at its name would take along what a rule may
            // hide.
            let enters = match &pair.remote {
                Some(remote) => remote.kind == RemoteEntryKind::Directory,
                None => sync_mode != SyncMode::PullOnly,
            };
            if !enters
                && pair.local.as_ref().is_some_and(|local| local.is_dir)
                && let Some(unknown) = self
                    .path_filter
                    .as_ref()
                    .and_then(|filter| filter.unknown_rules_at_or_under(&local_path))
            {
                self.dirs_with_unknown_rules.push(unknown);
                continue;
            }
            match (pair.local, pair.remote) {
                (Some(local), Some(remote)) => match (local.is_dir, remote.kind) {
                    (true, RemoteEntryKind::Directory) => {
                        list_later(&mut self.pending_dirs, local.path);
                    }
                    (false, RemoteEntryKind::File) => {
                        let the_cloud_changed = local.size_bytes != remote.size_bytes
                            || remote_touched_since_last_sync(state_db, &local_path, &remote)?;
                        let here = file_since_last_sync(state_db, &local_path, &local)?;
                        if here == SinceLastSync::OnlyTheContentTells && !the_cloud_changed {
                            batch.push((local_path, PendingIntentKind::CompareContent, now));
                            continue;
                        }
                        if the_cloud_changed || here != SinceLastSync::Unchanged {
                            match sync_mode {
                                SyncMode::TwoWay
                                    if only_the_cloud_changed(state_db, &local_path, &local)? =>
                                {
                                    // The index vouches for the local
                                    // file, so the change is the cloud's:
                                    // it comes down. The upload planner
                                    // would reach the same answer after a
                                    // full hash of the unchanged file.
                                    batch.push((local_path, PendingIntentKind::Download, now));
                                }
                                SyncMode::TwoWay => {
                                    // Divergence in two-way routes through
                                    // the upload planner, where the
                                    // conflict policy decides.
                                    batch.push((local_path, PendingIntentKind::Upload, now));
                                }
                                SyncMode::PullOnly => {
                                    // The revert counts where the download
                                    // lands, when it replaces other bytes.
                                    batch.push((local_path, PendingIntentKind::Download, now));
                                }
                                SyncMode::PushOnly => {
                                    batch.push((local_path, PendingIntentKind::Upload, now));
                                }
                            }
                        }
                    }
                    // Type mismatch (file vs directory): resolve in favor
                    // of the mode's source of truth. For the file/file and
                    // dir/dir replacements the clearing intent and the
                    // re-materializing intent share a path, so the
                    // executor's per-path serialization orders them. For a
                    // local-file-vs-remote-directory clear the children are
                    // enqueued at *different* paths (local_path/child), so
                    // ordering is NOT guaranteed: a child transfer whose
                    // parent has not yet been cleared fails transiently and
                    // converges via retry backoff (never a lost update). Do
                    // not add code here that relies on the parent clearing
                    // before its children.
                    (local_is_dir, remote_kind) => match sync_mode {
                        SyncMode::PullOnly => {
                            batch.push((
                                local_path.clone(),
                                PendingIntentKind::ApplyRemoteDelete,
                                now,
                            ));
                            self.stats.mirror_deletes += 1;
                            match remote_kind {
                                RemoteEntryKind::Directory => {
                                    list_later(&mut self.pending_dirs, local_path);
                                }
                                RemoteEntryKind::File => {
                                    batch.push((
                                        directory.join(&name),
                                        PendingIntentKind::Download,
                                        now,
                                    ));
                                }
                            }
                        }
                        SyncMode::PushOnly => {
                            let left_out = if local_is_dir {
                                LeftOutUnder::Nothing
                            } else {
                                self.left_out_under_cloud_folder(&local_path)
                            };
                            match left_out {
                                // The file cannot get the name while
                                // the cloud folder holds a disk. The
                                // mirror waits for the disk to leave.
                                LeftOutUnder::Something => crate::logging::info(
                                    "A file here has the name of a cloud folder that holds a mounted disk; the mirror waits for the disk to leave",
                                    &[("path", local_path.display().to_string())],
                                ),
                                LeftOutUnder::NotKnown => {
                                    judge_later(directory, &local_path, &mut batch, now);
                                }
                                LeftOutUnder::Nothing => {
                                    batch.push((
                                        local_path.clone(),
                                        PendingIntentKind::Delete,
                                        now,
                                    ));
                                    self.stats.mirror_deletes += 1;
                                    if local_is_dir {
                                        list_later(&mut self.pending_dirs, local_path);
                                    } else {
                                        batch.push((
                                            directory.join(&name),
                                            PendingIntentKind::Upload,
                                            now,
                                        ));
                                    }
                                }
                            }
                        }
                        SyncMode::TwoWay => {
                            // The cloud can hold the synced entry too, next
                            // to an object of the other kind: no side
                            // swapped anything then.
                            let swap =
                                if self.merge_without_deletions || shown_in_part.contains(&name) {
                                    None
                                } else {
                                    swap_made_by_one_side(
                                        state_db,
                                        &local_path,
                                        &local,
                                        &remote,
                                        &|path, is_folder| self.ignores(path, is_folder),
                                    )?
                                };
                            // The cloud had an object of each kind with
                            // the name, and one of them has it now. An empty
                            // synced folder has nothing to lose to a file.
                            let was_shared = !self.merge_without_deletions
                                && !shown_in_part.contains(&name)
                                && (crate::folder_twins::asks_about(state_db, &local_path)?
                                    || state_db.is_displaced(&local_path)?
                                    || state_db.holds_files_with_no_path(&local_path)?);
                            let swap = match swap {
                                None if local.is_dir
                                    && remote.kind == RemoteEntryKind::File
                                    && !self.merge_without_deletions
                                    && !shown_in_part.contains(&name)
                                    && crate::executor::is_empty_folder(&local_path)
                                    && (was_shared
                                        || state_db.synced_folder_id(&local_path)?.is_some())
                                    && state_db.is_the_folder_of_the_index(&local_path)?
                                        != Some(false) =>
                                {
                                    Some(OneSidedSwap::FileInCloudOverSyncedFolder(Vec::new()))
                                }
                                other => other,
                            };
                            // While the user is asked about the name,
                            // the walk decides nothing for it, and an answer
                            // acts alone. A question that came with the
                            // shared name ends with it.
                            let asked = match &swap {
                                Some(_) => state_db.open_decision_question(
                                    crate::type_mismatch::DECISION_KIND,
                                    &local_path,
                                )?,
                                None => None,
                            };
                            let (swap, question_ends) = match asked {
                                Some(asked) if was_shared && !asked.answered => {
                                    (swap, Some(asked.id))
                                }
                                Some(_) => (None, None),
                                None => (swap, None),
                            };
                            // A cloud folder that holds a mounted disk
                            // stays whatever is removed from it, so
                            // the file cannot take its name. That is a
                            // question, not a removal to try again. A
                            // look that cannot tell asks nothing.
                            let swap = match swap {
                                Some(OneSidedSwap::FileHereOverSyncedFolder) => {
                                    match self.left_out_under_cloud_folder(&local_path) {
                                        LeftOutUnder::Nothing => swap,
                                        LeftOutUnder::Something => None,
                                        LeftOutUnder::NotKnown => {
                                            judge_later(directory, &local_path, &mut batch, now);
                                            continue;
                                        }
                                    }
                                }
                                other => other,
                            };
                            if let Some(id) = question_ends.filter(|_| swap.is_some())
                                && !self.questions_gone.contains(&id)
                            {
                                self.questions_gone.push(id);
                            }
                            match swap {
                                // The index vouches for the side that
                                // did not change, so the change of the
                                // other side applies like any deletion
                                // and any new file. Each deletion still
                                // passes the executor's own check.
                                Some(OneSidedSwap::FolderHereOverSyncedFile) => {
                                    batch.push((
                                        local_path.clone(),
                                        PendingIntentKind::Delete,
                                        now,
                                    ));
                                    list_later(&mut self.pending_dirs, local.path);
                                }
                                Some(OneSidedSwap::FileHereOverSyncedFolder) => {
                                    // The upload follows the delete: the
                                    // cloud name has to be free first.
                                    batch.push((
                                        local_path.clone(),
                                        PendingIntentKind::Delete,
                                        now,
                                    ));
                                }
                                Some(OneSidedSwap::FileInCloudOverSyncedFolder(children)) => {
                                    for child in children {
                                        batch.push((
                                            child,
                                            PendingIntentKind::ApplyRemoteDelete,
                                            now,
                                        ));
                                    }
                                    batch.push((
                                        local_path.clone(),
                                        PendingIntentKind::Download,
                                        now,
                                    ));
                                }
                                Some(OneSidedSwap::FolderInCloudOverSyncedFile) => {
                                    // The folder is compared when the
                                    // file has left: the removal asks
                                    // for that walk itself.
                                    batch.push((
                                        local_path.clone(),
                                        PendingIntentKind::ApplyRemoteDelete,
                                        now,
                                    ));
                                }
                                None => {
                                    crate::logging::warning(
                                        "Reconcile found a file/directory type mismatch in two-way mode; leaving both sides untouched",
                                        &[("path", local_path.display().to_string())],
                                    );
                                    // With a folder here, the cloud file at
                                    // the name is what the question shows.
                                    // The walk does not list a cloud folder
                                    // under a file here.
                                    let shown = if local.is_dir {
                                        crate::type_mismatch::cloud_file_at_the_name(
                                            state_db.sync_index(&local_path)?.as_ref(),
                                            &local_path,
                                            &remote,
                                        )
                                        .into_iter()
                                        .collect()
                                    } else {
                                        Vec::new()
                                    };
                                    self.type_mismatches.push((local_path.clone(), shown));
                                }
                            }
                        }
                    },
                },
                (Some(local), None) => match sync_mode {
                    SyncMode::TwoWay | SyncMode::PushOnly => {
                        // Only a removal says who made a worktree outside of the sync folder.
                        let asker = crate::git_at_work::Asker {
                            state_db,
                            own_op_ids: "",
                        };
                        let root = Some(self.scope_root.as_path());
                        use crate::repository_removals::{
                            LeftTheCloud, is_a_folder_that_git_needs, what_becomes_of,
                        };
                        if local.is_dir {
                            // With no `HEAD` there, its upload brings the folders along, or
                            // somebody removed the project.
                            if has_a_head_in_the_cloud && is_a_folder_that_git_needs(&local_path) {
                                batch.push((local_path, PendingIntentKind::Upload, now));
                            }
                            list_later(&mut self.pending_dirs, local.path);
                        } else if sync_mode == SyncMode::TwoWay
                            && !self.merge_without_deletions
                            && crate::repository_order::is_an_object(&local_path)
                            && deleted_in_cloud_while_away(state_db, &local_path, &local)?
                            && what_becomes_of(asker, root, &local_path)? == LeftTheCloud::Stays
                        {
                            // Another device threw this object of git away.
                        } else if sync_mode == SyncMode::TwoWay
                            && !self.merge_without_deletions
                            && deleted_in_cloud_while_away(state_db, &local_path, &local)?
                        {
                            // A deletion to finish, not a file to
                            // resurrect: a synced file the cloud no
                            // longer has while the local copy is exactly
                            // what was last synced (the cloud side
                            // deleted it while no daemon was running).
                            // The executor's own guard still gets its
                            // say.
                            batch.push((local_path, PendingIntentKind::ApplyRemoteDelete, now));
                        } else if has_no_name_in_the_cloud {
                            self.name_is_taken_by_a_hidden_folder(&local_path);
                        } else {
                            batch.push((local_path, PendingIntentKind::Upload, now));
                        }
                    }
                    SyncMode::PullOnly => {
                        // A file whose index row was written after the
                        // listing was asked for came down after it:
                        // the listing is older than the file, and says
                        // nothing about it. The next walk judges it.
                        let newer_than_the_listing = !local.is_dir
                            && state_db
                                .sync_index(&local_path)?
                                .is_some_and(|row| row.updated_at >= listed_at);
                        let is_needed = has_a_head_in_the_cloud
                            && local.is_dir
                            && crate::repository_removals::is_a_folder_that_git_needs(&local_path);
                        if is_needed {
                            // git needs it also when it is empty, and what is in it is compared.
                            list_later(&mut self.pending_dirs, local.path);
                        } else if !newer_than_the_listing {
                            // Strict mirror: local-only content does not
                            // exist at the source of truth: remove it,
                            // recursively for directories.
                            batch.push((local_path, PendingIntentKind::ApplyRemoteDelete, now));
                            self.stats.mirror_deletes += 1;
                        }
                    }
                },
                // A link or a special file here has the name. It never
                // syncs, so nothing goes up in its place, and what the
                // cloud holds has no place to come down to. It is no
                // sign that this device removed what had the name
                // before, whatever the index holds. `two-way` asks. A
                // `pull-only` mirror moves the link itself to the trash,
                // and the cloud entry comes down when the name is free.
                (None, Some(remote))
                    if sync_mode != SyncMode::PushOnly
                        && !links_here.is_empty()
                        && links_here.contains(&as_this_folder_reads(&name)) =>
                {
                    if sync_mode == SyncMode::TwoWay {
                        self.links_in_the_way
                            .push((local_path, remote.kind == RemoteEntryKind::Directory));
                    } else {
                        batch.push((local_path, PendingIntentKind::ApplyRemoteDelete, now));
                        self.stats.mirror_deletes += 1;
                    }
                }
                (None, Some(remote)) => {
                    if sync_mode != SyncMode::PullOnly
                        && set_aside_names.contains(&as_this_folder_reads(&name))
                    {
                        continue;
                    }
                    // A file this device synced under exactly this
                    // spelling and no longer has was renamed or deleted
                    // here; the entry that now answers for the name
                    // under another spelling is not a collision.
                    if sync_mode == SyncMode::TwoWay
                        && !self.merge_without_deletions
                        && remote.kind == RemoteEntryKind::File
                        && deleted_here_while_away(state_db, &local_path, &remote)?
                    {
                        batch.push((local_path, PendingIntentKind::Delete, now));
                        continue;
                    }
                    if let Some(existing) = crate::name_collision::colliding_local_path(&local_path)
                    {
                        // This device gave a synced folder capitals
                        // that a rule with a wildcard hides, and not
                        // the ones that it had. A name that a rule hides
                        // never syncs: the folder of the cloud goes as
                        // a removal, each file under the evidence of
                        // its row. With no row, nothing says that this
                        // device had it, and the collision stays.
                        if sync_mode == SyncMode::TwoWay
                            && !self.merge_without_deletions
                            && remote.kind == RemoteEntryKind::Directory
                            && fs::symlink_metadata(&existing)
                                .is_ok_and(|metadata| metadata.is_dir())
                            && self
                                .path_filter
                                .as_ref()
                                .is_some_and(|filter| filter.should_ignore_kind(&existing, true))
                            && state_db.sync_index_has_unhidden_rows_under(&local_path)?
                        {
                            batch.push((local_path, PendingIntentKind::Delete, now));
                            continue;
                        }
                        // The index has rows under `Photos`, and `photos`,
                        // which has the name here, is a folder of its own on
                        // both sides. So this device had `Photos` and removed
                        // it, and no other event may say so: a removal while
                        // Vapor was off, or one of very many files. A rename to
                        // `photos` goes the same way as each rename while Vapor
                        // was off: the deletion of a file waits for the upload
                        // that can be its move.
                        let has_a_folder_there = existing
                            .file_name()
                            .and_then(|name| name.to_str())
                            .is_some_and(|name| folders_on_both_sides.contains(name));
                        if sync_mode == SyncMode::TwoWay
                            && !self.merge_without_deletions
                            && remote.kind == RemoteEntryKind::Directory
                            && has_a_folder_there
                            && state_db.sync_index_has_unhidden_rows_under(&local_path)?
                        {
                            if state_db.deletion_is_queued(&local_path)? {
                                continue;
                            }
                            // Rows under both names with no removal are of a
                            // disk that held the two side by side. The copy of
                            // the sync folder on this one holds them as one.
                            if !state_db.sync_index_has_unhidden_rows_under(&existing)?
                                && self.left_out_under_cloud_folder(&local_path)
                                    == LeftOutUnder::Nothing
                            {
                                batch.push((local_path, PendingIntentKind::Delete, now));
                                continue;
                            }
                        }
                        self.materialize_colliding_remote(
                            state_db,
                            &local_path,
                            &existing,
                            &remote,
                            now,
                        )?;
                        continue;
                    }
                    // A cloud folder that holds a mounted disk cannot
                    // leave the cloud, so it is never removed as a
                    // folder: a removal would "succeed" with the
                    // folder still there, at each scan. The walk goes
                    // into it, and each file in it is judged alone.
                    // The question is asked last, and only for a folder
                    // that would be removed: it reads the mounts.
                    if sync_mode == SyncMode::TwoWay
                        && !self.merge_without_deletions
                        && remote.kind == RemoteEntryKind::Directory
                        && state_db.sync_index_has_unhidden_rows_under(&local_path)?
                    {
                        match self.left_out_under_cloud_folder(&local_path) {
                            LeftOutUnder::Nothing => {
                                // A folder this device synced and no
                                // longer has: it was removed here. One
                                // deletion of the folder covers the
                                // tree: the executor lists the cloud
                                // folder, deletes each file that is
                                // still what was synced, keeps and
                                // brings back what is not, and removes
                                // each folder that is left empty. A
                                // walk into the folder would delete the
                                // files and leave every folder.
                                batch.push((local_path, PendingIntentKind::Delete, now));
                                continue;
                            }
                            LeftOutUnder::NotKnown => {
                                judge_later(directory, &local_path, &mut batch, now);
                                continue;
                            }
                            LeftOutUnder::Something => {}
                        }
                    }
                    match sync_mode {
                        SyncMode::TwoWay | SyncMode::PullOnly => match remote.kind {
                            RemoteEntryKind::Directory => {
                                // Children materialize local parents on
                                // apply; walk deeper to find them.
                                list_later(&mut self.pending_dirs, local_path);
                            }
                            RemoteEntryKind::File => {
                                if sync_mode == SyncMode::TwoWay
                                    && !self.merge_without_deletions
                                    && deleted_here_while_away(state_db, &local_path, &remote)?
                                {
                                    // The mirror image: a synced file
                                    // this device no longer has while the
                                    // cloud copy is exactly what was last
                                    // synced (deleted here while no daemon
                                    // was running).
                                    batch.push((local_path, PendingIntentKind::Delete, now));
                                } else {
                                    self.download_sizes
                                        .push((local_path.clone(), remote.size_bytes));
                                    batch.push((local_path, PendingIntentKind::Download, now));
                                }
                            }
                        },
                        SyncMode::PushOnly => {
                            let left_out = if remote.kind == RemoteEntryKind::Directory {
                                self.left_out_under_cloud_folder(&local_path)
                            } else {
                                LeftOutUnder::Nothing
                            };
                            match left_out {
                                LeftOutUnder::Something => {
                                    list_later(&mut self.pending_dirs, local_path)
                                }
                                LeftOutUnder::NotKnown => {
                                    judge_later(directory, &local_path, &mut batch, now);
                                }
                                // Strict mirror: cloud-only content does
                                // not exist at the local source of truth:
                                // remove it. A directory expands into
                                // per-entry deletes in the executor; no
                                // provider deletes a tree.
                                LeftOutUnder::Nothing => {
                                    batch.push((local_path, PendingIntentKind::Delete, now));
                                    self.stats.mirror_deletes += 1;
                                }
                            }
                        }
                    }
                }
                (None, None) => unreachable!("pair map only holds observed entries"),
            }
        }

        // The user is asked about a file that has the name of this folder, or of
        // one above it, and the question stays. A removal here would end with
        // nothing done, and a download over a folder finds no room without it.
        // Each asks for this walk again. The answer compares the folder anew.
        use PendingIntentKind::{ApplyRemoteDelete, Download};
        if (batch.iter()).any(|(_, kind, _)| matches!(kind, ApplyRemoteDelete | Download)) {
            let kind = crate::type_mismatch::DECISION_KIND;
            let question =
                state_db.unapplied_decision_at_or_above(kind, directory, &self.scope_root)?;
            if question.is_some_and(|(id, _)| !self.questions_gone.contains(&id)) {
                batch.retain(|(path, kind, _)| match kind {
                    ApplyRemoteDelete => false,
                    Download => !crate::remote_move::is_at(path, true),
                    _ => true,
                });
            }
        }
        if !batch.is_empty() {
            // A merge after a root answer transfers every one-sided
            // file on the user's say-so; its uploads must not be read
            // as cloud deletions by the upload gate.
            let approval = if self.merge_without_deletions {
                crate::state_db::Approval::Guards
            } else {
                crate::state_db::Approval::None
            };
            sizes.next_pair(&batch, &EntryPair::default());
            self.stats.intents_enqueued += state_db.with_sizes(sizes.of, |state_db| {
                state_db.enqueue_intents_coalesced_with(
                    &batch,
                    crate::safeguards::IntentSource::ReconcileBacklog,
                    approval,
                )
            })?;
        }
        Ok(())
    }
}

/// The size of each transfer that the walk queues for one folder.
#[derive(Default)]
struct QueuedSizes {
    of: Vec<(PathBuf, u64)>,
    /// How many entries the batch had before the last pair, and the size of
    /// that pair on this device and in the cloud.
    before: usize,
    here: u64,
    there: u64,
}

impl QueuedSizes {
    /// Takes what the batch got for the pair before, and turns to `pair`.
    fn next_pair(&mut self, batch: &[(PathBuf, PendingIntentKind, SystemTime)], pair: &EntryPair) {
        for (path, kind, _) in batch.get(self.before..).unwrap_or_default() {
            let size = match kind {
                PendingIntentKind::Upload
                | PendingIntentKind::Rename
                | PendingIntentKind::CompareContent => self.here,
                PendingIntentKind::Download => self.there,
                PendingIntentKind::Delete
                | PendingIntentKind::ApplyRemoteDelete
                | PendingIntentKind::ReconcileSubtree => continue,
            };
            self.of.push((path.clone(), size));
        }
        self.before = batch.len();
        self.here = pair.local.as_ref().map_or(0, |local| local.size_bytes);
        self.there = pair.remote.as_ref().map_or(0, |remote| remote.size_bytes);
    }
}

/// The shortest and the longest time until the walk looks again at a
/// name whose rename on this device waits for work in flight. The walk
/// that looks again covers the folder that holds the name and all that
/// is under it, which near the root is most of the scope. Work that
/// keeps starting under the name gives the shortest wait each time, so
/// that wait is not a second or two.
pub(crate) const SPELLING_WAIT_SHORTEST: std::time::Duration = std::time::Duration::from_secs(10);
pub(crate) const SPELLING_WAIT_LONGEST: std::time::Duration =
    std::time::Duration::from_secs(5 * 60);

/// Asks a question about a file against a folder at `path` again when
/// its answer was not over at the last stop of Vapor. The answer was
/// about to remove the item that is there again now, and a removal acts
/// on an answer that the user gives while the item is in view.
fn reopen_the_answer_about(
    state_db: &mut DurableStateDb,
    path: &Path,
    now: SystemTime,
) -> Result<(), StateDbError> {
    for decision in state_db.resolved_unapplied_decisions()? {
        if decision.kind == crate::type_mismatch::DECISION_KIND
            && decision.path.as_deref() == Some(path)
        {
            state_db.reopen_decision(decision.id, now)?;
            crate::logging::info(
                "Reopened a question: Vapor stopped while it carried out the answer",
                &[
                    ("decision_id", decision.id.to_string()),
                    ("path", path.display().to_string()),
                ],
            );
        }
    }
    Ok(())
}

/// A name that a walk found on neither side.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct NameThatLeft {
    pub path: PathBuf,
    /// When the listing was asked for that found it gone.
    pub listed_at: SystemTime,
    /// A file had the name of the folder that left.
    pub a_file_had_the_name: bool,
}

/// Forgets the rows of `names`, unless this device has an entry at the
/// name again, or they may be the rows of an entry that this device moved:
/// a move that is owed to the cloud holds them, or a queued upload of a new
/// file can be one of their files.
pub(crate) fn forget_names_that_left(
    state_db: &mut DurableStateDb,
    names: Vec<NameThatLeft>,
) -> Result<(), StateDbError> {
    let mut move_hints = crate::executor::MoveHints::default();
    let mut removed = 0usize;
    for name in names {
        // An entry that is at the name again took the rows with it, or
        // holds them: a move of this device or of the cloud that ended in
        // the meantime keeps the time that the rows were written at. A file
        // holds its own row and none under it, but for a row that is marked
        // as one of a name that left: nothing wrote it since. The row of a
        // file that left its name in the meantime stays too: it is the
        // evidence for that removal. A link and a special file are no entry.
        let a_file_has_the_name = match fs::symlink_metadata(&name.path) {
            Ok(metadata) if metadata.is_file() => {
                state_db.row_that_left_both_sides(&name.path)?.is_none()
            }
            Ok(metadata) if metadata.is_dir() => continue,
            _ => name.a_file_had_the_name,
        };
        if crate::executor::rows_may_have_moved(state_db, &mut move_hints, &name.path)? {
            continue;
        }
        removed += state_db.remove_sync_index_tree_written_before(
            &name.path,
            name.listed_at,
            a_file_has_the_name,
        )?;
    }
    if removed > 0 {
        crate::logging::info(
            "Forgot the sync index rows of names that left both sides",
            &[("rows", removed.to_string())],
        );
    }
    Ok(())
}

/// Whether the index rows of the name `path` hold the id of a cloud
/// object: the row of the name, its folder row, or the first row under
/// it. A provider gives an id to every file or to none, so the first
/// row answers for the rest, and the look is three seeks whatever the
/// size of the folder.
fn rows_hold_an_id(state_db: &DurableStateDb, path: &Path) -> Result<bool, StateDbError> {
    let of_the_name = match state_db.sync_index(path)? {
        None => state_db.row_that_left_both_sides(path)?,
        row => row,
    };
    Ok(state_db.synced_folder_id(path)?.is_some()
        || of_the_name.is_some_and(|row| row.remote_id.is_some())
        || state_db
            .sync_index_first_rows_under(path, 1)?
            .first()
            .is_some_and(|row| row.remote_id.is_some()))
}

/// What the walk does with a folder of this device whose listing
/// failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FailedListing {
    /// Nothing is at the path: the walk compares an empty folder.
    Gone,
    /// The path is a file here, or a file holds the name of a folder
    /// above it: the path names no item.
    UnderAFile,
    /// The folder can hold what the walk did not read. It is walked
    /// again later.
    Unreadable,
}

/// The answer for a listing that failed with `kind`. `a_file_here`
/// says whether the path is a file or under one. The kind alone cannot
/// tell: Windows says "not found" for a path under a file, and Unix
/// "not a directory". `an_entry_here` says whether something is at the
/// path: a link that leads nowhere gives "not found" too.
fn failed_listing(
    kind: std::io::ErrorKind,
    a_file_here: impl FnOnce() -> bool,
    an_entry_here: impl FnOnce() -> bool,
) -> FailedListing {
    let nothing_here = matches!(
        kind,
        std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
    );
    if nothing_here && a_file_here() {
        FailedListing::UnderAFile
    } else if kind == std::io::ErrorKind::NotFound && !an_entry_here() {
        FailedListing::Gone
    } else {
        FailedListing::Unreadable
    }
}

/// Sets aside a name that the walk cannot judge now: the provider
/// cannot tell whether the cloud folder of the name holds what it
/// leaves out. A removal would be wrong if it does, and a question to
/// the user would be wrong if it does not. The folder that holds the
/// name is walked again later.
fn judge_later(
    directory: &Path,
    local_path: &Path,
    batch: &mut Vec<(PathBuf, PendingIntentKind, SystemTime)>,
    now: SystemTime,
) {
    crate::logging::info(
        "Could not tell whether a cloud folder holds a mounted disk; the folder is walked again later",
        &[("path", local_path.display().to_string())],
    );
    batch.push((
        directory.to_path_buf(),
        PendingIntentKind::ReconcileSubtree,
        now + std::time::Duration::from_secs(
            vapor_shared::constants::engine::RECONCILE_UNREADABLE_RETRY_SECONDS,
        ),
    ));
}

/// The path under which the sync index holds the entry at `local_path`
/// when that is a third spelling of its name: neither the spelling of
/// this device nor the cloud's. `None` when the index holds nothing
/// for any spelling of the name in `directory`.
fn synced_under_a_third_spelling(
    state_db: &DurableStateDb,
    directory: &Path,
    local_path: &Path,
) -> Result<Option<PathBuf>, WalkError> {
    let Some(other) = state_db.sync_index_row_spelled_otherwise(local_path)? else {
        return Ok(None);
    };
    // The row is the entry's own, or the row of a file under it.
    let third: PathBuf = other
        .components()
        .take(local_path.components().count())
        .collect();
    Ok((third != local_path && third.parent() == Some(directory)).then_some(third))
}

/// What the row of a file says of the one that is here now.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum SinceLastSync {
    Unchanged,
    /// The file has the size and the time of the synced one. It is another one,
    /// or something changed it since. Its content decides, and only a worker
    /// reads it.
    OnlyTheContentTells,
    Touched,
}

/// Equal sizes are not enough: a local edit that kept the byte count
/// (the common case for config files and source edits) is only visible
/// through the mtime the sync index recorded at the last transfer. No
/// index row means the pair was never verified by this daemon, so it
/// counts as diverged too: the planner hashes it once and records the
/// row, which is the only way the index gets rebuilt after a loss.
///
/// A row with no local time is the same case. An upload writes such a
/// row when the file changed while it was sent: the row holds the hash
/// of the bytes that went up, and no time vouches for the file that is
/// here now. The planner hashes the file one time and records its
/// time, so the next walk passes on the quick check.
///
/// A row that has no number yet takes the one of this file, and the time of its
/// last change, which say nothing about it, and the row says so.
fn file_since_last_sync(
    state_db: &mut DurableStateDb,
    local_path: &Path,
    local: &LocalEntry,
) -> Result<SinceLastSync, WalkError> {
    let Some(row) = state_db.sync_index(local_path)? else {
        return Ok(SinceLastSync::Touched);
    };
    if row.only_the_content_tells(local.size_bytes, local.version) {
        return Ok(SinceLastSync::OnlyTheContentTells);
    }
    if !row.is_the_version(local.size_bytes, local.version) {
        return Ok(SinceLastSync::Touched);
    }
    if let Some(version) = local.version
        && state_db.lacks_the_number_of(&row, local.version)
    {
        state_db.set_sync_index_local_version(local_path, version)?;
        state_db.note_as_not_compared(local_path)?;
    }
    Ok(SinceLastSync::Unchanged)
}

/// The index has a row that records the local file's modification
/// time, and the file is still exactly that: positive evidence that
/// this device did not change it, so a divergence is the cloud's.
fn only_the_cloud_changed(
    state_db: &DurableStateDb,
    local_path: &Path,
    local: &LocalEntry,
) -> Result<bool, WalkError> {
    Ok(state_db.sync_index(local_path)?.is_some_and(|index| {
        index.local_modified_at.is_some() && index.is_the_version(local.size_bytes, local.version)
    }))
}

/// The cloud-side twin of [`file_since_last_sync`]: a remote edit
/// that kept the byte count is only visible through the remote mtime
/// the index recorded at the last transfer, or through the tag of another
/// write where the two times agree. A row with no remote time
/// vouches for nothing either: taken for "not touched", an edit in the
/// cloud that kept the byte count would never come down. The pair is
/// compared by content one time, and the planner of that download
/// records the time of the cloud copy, so the next walk passes on the
/// quick check. A `push-only` mirror sends its version one time, and
/// that upload records the time.
fn remote_touched_since_last_sync(
    state_db: &DurableStateDb,
    local_path: &Path,
    remote: &RemoteEntry,
) -> Result<bool, WalkError> {
    Ok(match state_db.sync_index(local_path)? {
        None => true,
        Some(index) => {
            !index.matches_remote(remote.size_bytes, remote.modified_at)
                || index.has_the_tag_of_another_write(remote.op_id.as_deref())
        }
    })
}

/// A name that is a file on one side and a folder on the other, where
/// the sync index shows that one side made the swap and the other side
/// still holds what was last synced. Such a pair needs no question.
enum OneSidedSwap {
    /// This device put a folder where a synced file was; the cloud
    /// file is as it was synced.
    FolderHereOverSyncedFile,
    /// This device put a file where a synced folder was.
    FileHereOverSyncedFolder,
    /// The cloud put a file where a synced folder was, and every local
    /// file under the folder is as it was synced. Holds their paths.
    FileInCloudOverSyncedFolder(Vec<PathBuf>),
    /// The cloud put a folder where a synced file was; the local file
    /// is as it was synced.
    FolderInCloudOverSyncedFile,
}

/// Reads from the index which side swapped a file for a folder, or a
/// folder for a file. `None` when both sides changed, or when the name
/// never synced: only the user can say which one stays then.
fn swap_made_by_one_side(
    state_db: &DurableStateDb,
    local_path: &Path,
    local: &LocalEntry,
    remote: &RemoteEntry,
    is_hidden: &dyn Fn(&Path, bool) -> bool,
) -> Result<Option<OneSidedSwap>, WalkError> {
    let file_row = match state_db.sync_index_was_hidden_by_a_rule(local_path)? {
        true => None,
        false => state_db.sync_index(local_path)?,
    };
    let folder_was_synced = state_db.sync_index_has_unhidden_rows_under(local_path)?;
    Ok(match (local.is_dir, file_row, folder_was_synced) {
        // A folder here, a file in the cloud.
        (true, Some(row), false) if row.matches_remote(remote.size_bytes, remote.modified_at) => {
            Some(OneSidedSwap::FolderHereOverSyncedFile)
        }
        (true, None, true) => local_folder_as_synced(state_db, local_path, remote, is_hidden)?
            .map(OneSidedSwap::FileInCloudOverSyncedFolder),
        // A file here, a folder in the cloud.
        // A row that does not vouch for the file lets no removal go on, so the user is asked.
        (false, Some(row), false)
            if row.is_the_version(local.size_bytes, local.version)
                && state_db.row_behind_a_cloud_removal(local_path)?.is_some() =>
        {
            Some(OneSidedSwap::FolderInCloudOverSyncedFile)
        }
        (false, None, true) => Some(OneSidedSwap::FileHereOverSyncedFolder),
        _ => None,
    })
}

/// The files under `folder`, when each one is exactly what the index
/// recorded and the folder holds no other file. `None` when any file
/// changed, is new, is or was out of sight, or cannot be read: the folder
/// then holds something that a removal would lose. The empty folders under
/// it come after the files.
fn local_folder_as_synced(
    state_db: &DurableStateDb,
    folder: &Path,
    in_the_cloud: &RemoteEntry,
    is_hidden: &dyn Fn(&Path, bool) -> bool,
) -> Result<Option<Vec<PathBuf>>, WalkError> {
    let rows = state_db.sync_index_rows_under(folder)?;
    let mut folders_of_the_index = std::collections::BTreeSet::new();
    for row in &rows {
        if is_hidden(&row.path, false) || state_db.sync_index_was_hidden_by_a_rule(&row.path)? {
            return Ok(None);
        }
        // The rows of an entry that left the path describe other files, and
        // no removal goes by them.
        if folders_of_the_index.insert(row.path.parent().map(Path::to_path_buf))
            && state_db.row_is_of_an_entry_elsewhere(&row.path)?
        {
            return Ok(None);
        }
        // A row that is older than its folder lets no removal go on.
        if state_db.row_behind_a_cloud_removal(&row.path)?.is_none() {
            return Ok(None);
        }
        let unchanged = fs::symlink_metadata(&row.path)
            .is_ok_and(|metadata| metadata.is_file() && row.is_the_file(&metadata));
        // The file of the cloud can be one of these, from deeper in the folder. It has no room
        // at its new name while the folders between the two are here.
        let is_from_deeper = row.remote_id.is_some()
            && row.remote_id == in_the_cloud.id
            && row.path.parent() != Some(folder);
        if !unchanged || is_from_deeper {
            return Ok(None);
        }
    }
    // Every row has its file; a file with no row makes the count differ. A folder with nothing in
    // it has no row, and it would keep the name: its removal asks the cloud as each one does.
    let mut files = 0usize;
    let mut empty_folders = Vec::new();
    let mut pending = vec![folder.to_path_buf()];
    while let Some(directory) = pending.pop() {
        let Ok(entries) = fs::read_dir(&directory) else {
            return Ok(None);
        };
        let entries: Vec<_> = entries.flatten().collect();
        if entries.is_empty() && directory != folder {
            // No removal takes a folder that a rule hides, and it keeps the name.
            if is_hidden(&directory, true) {
                return Ok(None);
            }
            empty_folders.push(directory);
        }
        for entry in entries {
            let name = entry.file_name();
            if name
                .to_str()
                .is_some_and(vapor_providers::filesystem::is_internal_file_name)
            {
                continue;
            }
            match entry.file_type() {
                Ok(kind) if kind.is_dir() => pending.push(entry.path()),
                Ok(kind) if kind.is_file() => {
                    files += 1;
                    if files > rows.len() {
                        return Ok(None);
                    }
                }
                // A link or a special file is not synced content, and a
                // removal of the folder would lose it.
                _ => return Ok(None),
            }
        }
    }
    if files != rows.len() {
        return Ok(None);
    }
    let paths = rows.into_iter().map(|row| row.path).chain(empty_folders);
    Ok(Some(paths.collect()))
}

/// A synced file the cloud no longer has, while the local copy is
/// exactly what was last synced: the cloud side deleted it while no
/// daemon was watching. A local copy that changed since, or a pair the
/// index cannot vouch for (no row, no recorded mtime), keeps the file.
/// The index row is the only evidence of a deletion. A modification
/// time is set by the user's tools (a copy that keeps times, a restore
/// from a backup), so it never says which event came first.
fn deleted_in_cloud_while_away(
    state_db: &DurableStateDb,
    local_path: &Path,
    local: &LocalEntry,
) -> Result<bool, WalkError> {
    Ok(match state_db.sync_index(local_path)? {
        // The guard of each removal here says whether the row is evidence.
        Some(index) if index.is_the_version(local.size_bytes, local.version) => {
            state_db.row_behind_a_cloud_removal(local_path)?.is_some()
        }
        Some(_) => false,
        None => false,
    })
}

/// Whether the entry that goes from `from` to `to` leaves `folder`.
pub(crate) fn leaves(from: &Path, to: &Path, folder: &Path) -> bool {
    from.starts_with(folder) && !to.starts_with(folder)
}

/// Whether `remote`, an entry with no id, can be the one that the index has at `path`:
/// a file has its size and its time, and a folder has its name alone.
fn is_like_the_entry_of(
    state_db: &DurableStateDb,
    path: &Path,
    remote: &RemoteEntry,
) -> Result<bool, StateDbError> {
    let row = state_db.sync_index(path)?;
    Ok(
        row.map_or(remote.kind == RemoteEntryKind::Directory, |row| {
            row.matches_remote(remote.size_bytes, remote.modified_at)
        }),
    )
}

/// The mirror image: a synced file this device no longer has, while the
/// cloud copy is exactly what was last synced (the remote mtime the
/// index recorded, or its hash when the provider carries one), or may
/// be what an upload of this device sent with no recorded outcome.
fn deleted_here_while_away(
    state_db: &DurableStateDb,
    local_path: &Path,
    remote: &RemoteEntry,
) -> Result<bool, WalkError> {
    let index = state_db.sync_index(local_path)?;
    Ok(match &index {
        // A row from before an ignore rule hid the file says nothing
        // about a removal made under the rule.
        Some(_) if state_db.sync_index_was_hidden(local_path)? => false,
        Some(index)
            if index.matches_remote(remote.size_bytes, remote.modified_at)
                || remote
                    .content_hash
                    .as_deref()
                    .is_some_and(|hash| hash == index.content_hash) =>
        {
            true
        }
        _ => tagged_by_an_unrecorded_upload(state_db, local_path, remote, index.as_ref())?,
    })
}

/// Whether the cloud object carries the op-id of an upload of this
/// device from `local_path` that no index row records. The deletion
/// planner reads its hash: it deletes only an object that holds what
/// that upload sent, and brings any other back.
fn tagged_by_an_unrecorded_upload(
    state_db: &DurableStateDb,
    local_path: &Path,
    remote: &RemoteEntry,
    index: Option<&crate::state_db::SyncIndexEntry>,
) -> Result<bool, WalkError> {
    let hash = remote.content_hash.as_deref();
    if crate::executor::upload_that_landed_late(state_db, index, remote.into(), hash).is_some() {
        return Ok(true);
    }
    let Some(op_id) = remote.op_id.as_deref() else {
        return Ok(false);
    };
    if index.is_some_and(|index| index.last_op_id == op_id) {
        return Ok(false);
    }
    Ok(state_db.upload_record(local_path)?.is_some_and(|record| {
        index.is_none_or(|index| record.recorded_at >= index.updated_at)
            && record.uploads.iter().any(|(recorded, _)| recorded == op_id)
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use vapor_platform::fs_caps::{CaseSensitivity, InMemoryFilesystemCapabilities};
    use vapor_providers::FilesystemProvider;

    struct Fixture {
        _temp: tempfile::TempDir,
        local_root: PathBuf,
        cloud_root: PathBuf,
        provider: Arc<dyn Provider>,
        state_db: DurableStateDb,
        /// Folders that stand in for a disk mounted inside the root.
        other_volume: Vec<PathBuf>,
        /// The mounts that the provider reads: a test mounts a disk
        /// inside the cloud folder here.
        cloud_mounts: Arc<vapor_platform::InMemoryMountTable>,
        /// The files that the walks gave to the passes over old files.
        old_files: Vec<PathBuf>,
    }

    impl Fixture {
        fn new() -> Self {
            Self::with_cloud_names(CaseSensitivity::Sensitive)
        }

        /// A fixture whose cloud folder tells two names apart as
        /// `cloud_names` says.
        fn with_cloud_names(cloud_names: CaseSensitivity) -> Self {
            let temp = tempfile::TempDir::new().expect("temp dir");
            let local_root = temp.path().join("local");
            let cloud_root = temp.path().join("cloud");
            std::fs::create_dir_all(&local_root).expect("local root");
            std::fs::create_dir_all(&cloud_root).expect("cloud root");
            let local_root =
                vapor_shared::paths::canonicalize(&local_root).expect("canonical local");
            let caps = Arc::new(InMemoryFilesystemCapabilities::new(true, cloud_names));
            let (provider, _feed) =
                FilesystemProvider::with_manual_feed(&cloud_root, caps).expect("manual provider");
            let cloud_mounts = Arc::new(vapor_platform::InMemoryMountTable::new([PathBuf::from(
                "/",
            )]));
            let provider = provider.with_mounts(cloud_mounts.clone(), std::time::Duration::ZERO);
            let state_db = DurableStateDb::open(temp.path().join("state/vapor.sqlite"))
                .expect("open state db");
            Self {
                local_root,
                cloud_root: temp.path().join("cloud"),
                _temp: temp,
                provider: Arc::new(provider),
                state_db,
                other_volume: Vec::new(),
                cloud_mounts,
                old_files: Vec::new(),
            }
        }

        /// The boundary of a runtime: the local root, with the
        /// provider that says what it leaves out in the cloud.
        fn volumes(&self) -> crate::volumes::VolumeBoundary {
            let mut volumes = crate::volumes::VolumeBoundary::new(&self.local_root)
                .with_provider(self.provider.clone());
            for folder in &self.other_volume {
                volumes.pretend_outside(folder);
            }
            volumes
        }

        /// Where the OS holds a mount point at `name` of the cloud
        /// folder.
        fn cloud_mount_point(&self, name: &str) -> PathBuf {
            vapor_shared::paths::canonicalize(&self.cloud_root)
                .expect("canonical cloud root")
                .join(name)
        }

        /// A disk is mounted at the folder `name` of the cloud folder.
        /// What the folder held is out of sight, and the files of the
        /// disk are there.
        fn mount_disk_in_the_cloud(&mut self, name: &str) {
            let folder = self.cloud_root.join(name);
            let aside = self
                ._temp
                .path()
                .join(format!("under-the-disk-{}", name.replace('/', "-")));
            if folder.exists() {
                std::fs::rename(&folder, &aside).expect("out of sight");
            }
            std::fs::create_dir_all(&folder).expect("the mount point");
            std::fs::write(folder.join("of-the-disk.txt"), b"disk").expect("a file of the disk");
            self.cloud_mounts.mount(self.cloud_mount_point(name));
        }

        /// The disk at `name` of the cloud folder leaves. What it hid
        /// is back, as it was.
        fn unmount_disk_in_the_cloud(&mut self, name: &str) {
            let folder = self.cloud_root.join(name);
            let aside = self
                ._temp
                .path()
                .join(format!("under-the-disk-{}", name.replace('/', "-")));
            std::fs::remove_dir_all(&folder).expect("the disk leaves");
            if aside.exists() {
                std::fs::rename(&aside, &folder).expect("back in sight");
            } else {
                std::fs::create_dir(&folder).expect("the empty mount point");
            }
            self.cloud_mounts.unmount(&self.cloud_mount_point(name));
        }

        fn run_walk(&mut self, mode: SyncMode) -> WalkStats {
            let mut walker = ReconcileWalker::new(&self.local_root, &self.local_root, None)
                .with_volumes(self.volumes());
            for _ in 0..64 {
                let done = walker
                    .process(
                        self.provider.clone(),
                        &ProviderCallMode::Inline,
                        mode,
                        &mut self.state_db,
                        8,
                        ts(0),
                        &|| true,
                    )
                    .expect("walk step");
                if done {
                    break;
                }
            }
            self.old_files.extend(
                walker
                    .take_old_files()
                    .iter()
                    .map(|file| file.aside().into()),
            );
            walker.stats()
        }

        fn queued_kinds(&mut self) -> Vec<(PathBuf, PendingIntentKind)> {
            let mut drained = Vec::new();
            while let Some(intent) = self.state_db.lease_next_ready(ts(10)).expect("lease") {
                drained.push((intent.path.clone(), intent.kind));
            }
            drained.sort_by(|a, b| a.0.cmp(&b.0));
            drained
        }
    }

    fn ts(ms: u64) -> SystemTime {
        SystemTime::UNIX_EPOCH + std::time::Duration::from_millis(1_750_000_000_000 + ms)
    }

    #[test]
    fn the_walk_removes_no_staging_folder_and_names_a_stale_one() {
        let mut fx = Fixture::new();
        let prefix = vapor_shared::constants::provider::TEMP_FILE_PREFIX;
        let stale_file = fx.local_root.join(format!("{prefix}dl-old"));
        std::fs::write(&stale_file, b"orphan").expect("stale file");
        let staging = fx.local_root.join(format!("{prefix}restore-1"));
        std::fs::create_dir_all(staging.join("inner")).expect("staging");
        std::fs::write(staging.join("inner/part.txt"), b"part").expect("part");
        let past = ts(0)
            - std::time::Duration::from_millis(
                vapor_shared::constants::provider::STALE_TEMP_FILE_MAX_AGE_MILLIS + 60_000,
            );
        for path in [&stale_file, &staging] {
            crate::test_files::set_modified(path, past).expect("a day old");
        }

        let mut walker =
            ReconcileWalker::new(&fx.local_root, &fx.local_root, None).with_volumes(fx.volumes());
        let mut done = false;
        for _ in 0..64 {
            done = walker
                .process(
                    fx.provider.clone(),
                    &ProviderCallMode::Inline,
                    SyncMode::TwoWay,
                    &mut fx.state_db,
                    8,
                    ts(0),
                    &|| true,
                )
                .expect("walk step");
            if done {
                break;
            }
        }
        assert!(done);

        assert!(!stale_file.exists(), "a stale file goes at once");
        assert!(
            staging.join("inner/part.txt").exists(),
            "the walk on the tick thread removes no folder"
        );
        assert_eq!(walker.take_stale_temp_folders(), vec![staging]);
        assert!(fx.queued_kinds().is_empty(), "a staging temp never syncs");
    }

    #[test]
    fn a_walk_removes_the_lock_of_a_ref_that_a_killed_daemon_left() {
        let mut fx = Fixture::new();
        let folder = fx.local_root.join("app/.git/refs/heads");
        std::fs::create_dir_all(&folder).expect("folder");
        for (name, text) in [
            ("one.lock", "vapor\n"),
            ("two.lock", "of git"),
            ("three.lock", ""),
        ] {
            std::fs::write(folder.join(name), text).expect("write");
        }
        let beside = fx.local_root.join("app/one.lock");
        std::fs::write(&beside, "vapor\n").expect("a file of the user");
        fx.run_walk(SyncMode::TwoWay);
        assert!(!folder.join("one.lock").exists());
        assert!(folder.join("two.lock").exists() && folder.join("three.lock").exists());
        assert!(beside.exists());
    }

    /// git packed all branches, so `refs` is empty. A copy that lacks it gets it, and a mirror
    /// that has it keeps it. A project that somebody removed in the cloud gets none.
    #[test]
    fn an_empty_folder_that_git_needs_follows_its_head() {
        for (mode, has_a_head_there, wanted) in [
            (SyncMode::TwoWay, true, Some(PendingIntentKind::Upload)),
            (SyncMode::TwoWay, false, None),
            (SyncMode::PullOnly, true, None),
        ] {
            let mut fx = Fixture::new();
            for root in [&fx.local_root, &fx.cloud_root] {
                std::fs::create_dir_all(root.join("app/.git/objects/pack")).expect("folder");
                std::fs::write(root.join("app/.git/config"), "[core]").expect("write");
                if *root == fx.local_root || has_a_head_there {
                    std::fs::write(root.join("app/.git/HEAD"), "ref: x").expect("write");
                }
            }
            let refs = fx.local_root.join("app/.git/refs");
            std::fs::create_dir_all(&refs).expect("folder");
            fx.run_walk(mode);
            let queued = fx.queued_kinds();
            let found = queued.iter().find(|(path, _)| *path == refs);
            assert_eq!(
                found.map(|(_, kind)| *kind),
                wanted,
                "{mode:?}, {has_a_head_there}"
            );
        }
    }

    /// A stop between the landing of a new version and its row. The old version of a file
    /// that git reads is no conflict: a copy in `refs/` would break the repository.
    #[test]
    fn the_version_of_before_is_no_copy_next_to_a_ref() {
        for (is_as_synced, copies) in [(true, 0), (false, 1)] {
            let mut fx = Fixture::new();
            let refs = "app/.git/refs/heads";
            let folder = fx.local_root.join(refs);
            std::fs::create_dir_all(&folder).expect("folder");
            std::fs::create_dir_all(fx.cloud_root.join(refs)).expect("folder");
            let main = folder.join("main");
            std::fs::write(&main, "the old commit").expect("write");
            let metadata = main.metadata().expect("the file");
            let size = if is_as_synced { metadata.len() } else { 3 };
            (fx.state_db)
                .set_sync_index(
                    &main,
                    "old",
                    size,
                    metadata.modified().ok(),
                    None,
                    "op",
                    ts(0),
                )
                .expect("row");
            let aside = crate::conflict::aside_path(&main, "op7");
            std::fs::rename(&main, &aside).expect("it goes aside");
            std::fs::write(&main, "the new commit!").expect("the new one lands");
            std::fs::copy(&main, fx.cloud_root.join(refs).join("main")).expect("the object");
            fx.run_walk(SyncMode::TwoWay);
            let names = std::fs::read_dir(&folder).expect("the folder").flatten();
            let is_a_copy =
                |name: &str| name.contains(vapor_shared::constants::conflict::COPY_MARKER);
            let found = names.filter(|name| is_a_copy(&name.file_name().to_string_lossy()));
            assert_eq!(found.count(), copies, "as synced: {is_as_synced}");
            assert_eq!(std::fs::read(&main).expect("the ref"), b"the new commit!");
        }
    }

    /// A branch waits for the commits that a scan has still to find. A scan of a
    /// large folder takes hours, and a repository is one small part of it.
    #[test]
    fn a_walk_lists_the_whole_of_a_git_repository_before_it_goes_on() {
        let mut fx = Fixture::new();
        let git_folder = fx.local_root.join("app/.git");
        for folder in ["objects/ab", "refs/heads/feature", "logs/refs/heads"] {
            std::fs::create_dir_all(git_folder.join(folder)).expect("folder");
        }
        std::fs::write(git_folder.join("objects/ab/cdef"), "an object").expect("write");
        for other in 0..20 {
            for folder in ["app", "photos"] {
                let folder = fx.local_root.join(folder).join(format!("{other}/deep"));
                std::fs::create_dir_all(folder).expect("folder");
            }
        }
        let mut walker =
            ReconcileWalker::new(&fx.local_root, &fx.local_root, None).with_volumes(fx.volumes());
        let mut has_seen_it = false;
        let mut steps = 0;
        loop {
            let done = walker
                .process(
                    fx.provider.clone(),
                    &ProviderCallMode::Inline,
                    SyncMode::TwoWay,
                    &mut fx.state_db,
                    1,
                    ts(0),
                    &|| true,
                )
                .expect("walk step");
            assert!(!done && steps < 64, "the repository is listed long before");
            steps += 1;
            let folder = |above| {
                walker.first_folder_to_list(&git_folder, above, &|folder| {
                    Some(
                        folder
                            .strip_prefix(&fx.local_root)
                            .expect("inside")
                            .to_owned(),
                    )
                })
            };
            let inside = folder(false);
            assert!(inside.is_none() || folder(true) == inside);
            match (has_seen_it, inside.is_some()) {
                // The folder that holds the repository is not listed yet.
                (false, false) => assert!(folder(true).is_some(), "step {steps}"),
                (true, false) => break,
                _ => has_seen_it = true,
            }
        }
        assert!(walker.pending_dirs.len() >= 20, "the others come later");
        let object = (
            git_folder.join("objects/ab/cdef"),
            PendingIntentKind::Upload,
        );
        assert!(fx.queued_kinds().contains(&object));
    }

    /// A walk that stopped asks again for the folders that it had asked for.
    #[test]
    fn a_walk_that_goes_on_has_the_rest_of_a_repository_in_front() {
        let fx = Fixture::new();
        let mut walker = ReconcileWalker::new(&fx.local_root, &fx.local_root, None);
        let folders = |names: &[&str]| -> Vec<PathBuf> {
            names.iter().map(|name| fx.local_root.join(name)).collect()
        };
        walker.pending_dirs = folders(&["app/.git/objects", "photos"]).into();
        walker.list_first(folders(&["a", "app/.git/refs", "b", "c"]));
        let in_order = ["app/.git/refs", "app/.git/objects", "a", "b", "c", "photos"];
        assert_eq!(walker.pending_dirs, folders(&in_order));
        let git_folder = fx.local_root.join("app/.git");
        let is_of_objects = |folder: &Path| folder.ends_with("objects").then_some(());
        let found = walker.first_folder_to_list(&git_folder, false, &is_of_objects);
        assert!(found.is_some());

        // The second look, at the names that it held, does the same.
        walker.pending_dirs.clear();
        for name in ["a", "app/.git/objects", "b"] {
            let folder = fx.local_root.join(name);
            walker.held_entries.insert(folder, BTreeSet::new());
        }
        assert!(walker.look_again_at_the_held_folders());
        let in_order = ["app/.git/objects", "a", "b"];
        assert_eq!(walker.pending_dirs, folders(&in_order));
    }

    #[test]
    fn the_walk_forgets_the_rows_of_names_that_left_both_sides() {
        let mut fixture = Fixture::new();
        let root = fixture.local_root.clone();
        let earlier = ts(0) - std::time::Duration::from_secs(60);
        let seed = |fixture: &mut Fixture, path: &Path, at: SystemTime| {
            fixture
                .state_db
                .set_sync_index(path, "hash", 1, None, None, "op", at)
                .expect("index");
        };
        // Present on both sides, and present on one side only.
        for name in ["both.txt", "local.txt", "cloud.txt", "photos/kept.jpg"] {
            seed(&mut fixture, &root.join(name), earlier);
        }
        std::fs::create_dir_all(root.join("photos")).expect("dir");
        std::fs::create_dir_all(fixture.cloud_root.join("photos")).expect("dir");
        for (side, name) in [
            (&root, "both.txt"),
            (&fixture.cloud_root.clone(), "both.txt"),
            (&root, "local.txt"),
            (&fixture.cloud_root.clone(), "cloud.txt"),
            (&root, "photos/kept.jpg"),
            (&fixture.cloud_root.clone(), "photos/kept.jpg"),
        ] {
            std::fs::write(side.join(name), b"x").expect("seed");
        }
        // On neither side: a file, a folder's files, a name that starts
        // like a folder that stays, and a file inside that folder.
        let gone = [
            "gone.txt",
            "old/a.txt",
            "old/deeper/b.txt",
            "photos.txt",
            "photos/gone.jpg",
        ];
        for name in gone {
            seed(&mut fixture, &root.join(name), earlier);
        }
        // A transfer that finished after the listing was asked for.
        seed(&mut fixture, &root.join("just-synced.txt"), ts(5));

        fixture.run_walk(SyncMode::TwoWay);

        for name in gone {
            assert_eq!(
                fixture.state_db.sync_index(&root.join(name)).expect("read"),
                None,
                "{name}"
            );
        }
        for name in [
            "both.txt",
            "local.txt",
            "cloud.txt",
            "photos/kept.jpg",
            "just-synced.txt",
        ] {
            assert!(
                fixture
                    .state_db
                    .sync_index(&root.join(name))
                    .expect("read")
                    .is_some(),
                "{name}"
            );
        }
    }

    #[test]
    fn the_walk_keeps_the_rows_of_a_name_that_this_device_may_have_moved() {
        let mut fixture = Fixture::new();
        let root = fixture.local_root.clone();
        let earlier = ts(0) - std::time::Duration::from_secs(60);
        // Names that left both sides.
        for (name, size) in [
            ("Photos/a.jpg", 3),
            ("Owed/2026/b.jpg", 4),
            ("Gone/c.jpg", 5),
            ("report.txt", 6),
        ] {
            fixture
                .state_db
                .set_sync_index(&root.join(name), "hash", size, None, None, "op", earlier)
                .expect("index");
        }
        // New files in the queue with the name and the size of a file
        // of `Photos` and of `report.txt`: this device may have moved
        // them.
        let mut batch = Vec::new();
        for (name, body) in [
            ("Albums/Pics/a.jpg", &b"aaa"[..]),
            ("Docs/report.txt", &b"666666"[..]),
        ] {
            let path = root.join(name);
            std::fs::create_dir_all(path.parent().expect("folder")).expect("folder");
            std::fs::write(&path, body).expect("new file");
            batch.push((path, PendingIntentKind::Upload, ts(0)));
        }
        fixture
            .state_db
            .enqueue_intents_coalesced(&batch, crate::safeguards::IntentSource::Fresh)
            .expect("queue");
        // A move that is owed to the cloud holds the rows of a folder
        // under `Owed`.
        fixture
            .state_db
            .record_name_carry(
                &crate::state_db::NameCarry {
                    new: root.join("Elsewhere/2026"),
                    rows_at: root.join("Owed/2026"),
                    cloud_at: root.join("Owed/2026"),
                },
                ts(0),
            )
            .expect("carry");

        fixture.run_walk(SyncMode::TwoWay);

        for name in ["Photos/a.jpg", "Owed/2026/b.jpg", "report.txt"] {
            assert!(
                fixture
                    .state_db
                    .sync_index(&root.join(name))
                    .expect("read")
                    .is_some(),
                "{name}"
            );
        }
        assert_eq!(
            fixture
                .state_db
                .sync_index(&root.join("Gone/c.jpg"))
                .expect("read"),
            None,
            "a name that nothing on this device could be is forgotten"
        );
    }

    /// The rows under a disk are asked in steps, and the walk ends when each
    /// one was asked.
    #[test]
    fn a_walk_asks_the_rules_for_every_file_under_a_disk() {
        let mut fixture = Fixture::new();
        let photos = fixture.local_root.join("photos");
        std::fs::create_dir(&photos).expect("the mount point");
        fixture.other_volume.push(photos.clone());
        let name = |number: usize| match number % 2 {
            0 => photos.join(format!("{number:04}.raw")),
            _ => photos.join(format!("{number:04}.jpg")),
        };
        let count = 2 * FILES_ASKED_IN_ONE_STEP + 2;
        for number in 0..count {
            fixture
                .state_db
                .set_sync_index(&name(number), "hash", 1, None, None, "op", ts(0))
                .expect("row");
        }
        let filter = SharedEventPathFilter::with_ignore_files_read(
            &fixture.local_root,
            crate::path_filter::EventPathFilterOptions {
                post_user_rules: vec!["*.raw".to_string()],
                ..Default::default()
            },
        );
        let mut walker = ReconcileWalker::new(
            &fixture.local_root,
            &fixture.local_root,
            Some(Arc::new(filter)),
        )
        .with_volumes(fixture.volumes());
        let mut slices = 0;
        while !walker
            .process(
                fixture.provider.clone(),
                &ProviderCallMode::Inline,
                SyncMode::TwoWay,
                &mut fixture.state_db,
                1,
                ts(0),
                &|| true,
            )
            .expect("walk step")
        {
            slices += 1;
            assert!(slices < 32, "the walk ends");
        }
        for number in 0..count {
            let file = name(number);
            assert!(fixture.state_db.sync_index_was_hidden(&file).expect("mark"));
            assert_eq!(
                fixture
                    .state_db
                    .sync_index_was_hidden_by_a_rule(&file)
                    .expect("mark"),
                number % 2 == 0,
                "{}",
                file.display()
            );
        }
    }

    #[test]
    fn a_folder_on_another_volume_is_left_out_on_both_sides() {
        let mut fixture = Fixture::new();
        // A disk is mounted at `disk`. The folder holds a file that
        // synced before the disk was there, and a file of the disk. The
        // cloud folder of that name holds one more.
        let synced = seed_synced(&mut fixture, "disk/synced.txt", b"synced", None);
        std::fs::write(fixture.local_root.join("disk/of-the-disk.txt"), b"disk").expect("disk");
        std::fs::create_dir_all(fixture.cloud_root.join("disk")).expect("cloud folder");
        std::fs::write(fixture.cloud_root.join("disk/synced.txt"), b"synced").expect("cloud");
        std::fs::write(fixture.cloud_root.join("disk/of-the-cloud.txt"), b"c").expect("cloud");
        std::fs::write(fixture.local_root.join("here.txt"), b"here").expect("here");
        fixture.other_volume.push(fixture.local_root.join("disk"));

        fixture.run_walk(SyncMode::TwoWay);

        assert_eq!(
            fixture.queued_kinds(),
            vec![(
                fixture.local_root.join("here.txt"),
                PendingIntentKind::Upload
            )],
            "nothing under the folder moves in either direction"
        );
        assert!(
            fixture.state_db.sync_index(&synced).expect("row").is_some(),
            "the row of a file that is out of sight stays"
        );
    }

    #[test]
    fn a_file_that_is_gone_after_its_disk_left_comes_back_from_the_cloud() {
        let mut fixture = Fixture::new();
        let synced = seed_synced(&mut fixture, "disk/synced.txt", b"synced", None);
        std::fs::create_dir_all(fixture.cloud_root.join("disk")).expect("cloud folder");
        let cloud_file = fixture.cloud_root.join("disk/synced.txt");
        std::fs::write(&cloud_file, b"synced").expect("cloud");
        // The cloud object is exactly what the row last saw: with the
        // file gone from this device, that is a deletion made here.
        std::fs::File::options()
            .write(true)
            .open(&cloud_file)
            .and_then(|file| file.set_modified(ts(0)))
            .expect("the time the row holds");

        // A walk while a disk is mounted at the folder.
        fixture.other_volume.push(fixture.local_root.join("disk"));
        fixture.run_walk(SyncMode::TwoWay);
        assert_eq!(fixture.queued_kinds(), vec![]);

        // The disk left. The folder is on the volume of the root again,
        // and empty.
        fixture.other_volume.clear();
        std::fs::remove_file(&synced).expect("gone with the disk");
        fixture.run_walk(SyncMode::TwoWay);
        assert_eq!(
            fixture.queued_kinds(),
            vec![(synced, PendingIntentKind::Download)],
            "a file that went with a disk is no deletion"
        );
    }

    #[test]
    fn a_folder_that_was_out_of_sight_under_a_disk_is_no_folder_removed_here() {
        let mut fixture = Fixture::new();
        let deep = seed_synced(&mut fixture, "disk/sub/deep.txt", b"deep", None);
        let cloud_file = fixture.cloud_root.join("disk/sub/deep.txt");
        std::fs::create_dir_all(cloud_file.parent().expect("parent")).expect("cloud folder");
        std::fs::write(&cloud_file, b"deep").expect("cloud");
        std::fs::File::options()
            .write(true)
            .open(&cloud_file)
            .and_then(|file| file.set_modified(ts(0)))
            .expect("the time the row holds");

        // A walk while a disk is mounted at `disk`, then the disk
        // leaves and the folder under it is not there.
        fixture.other_volume.push(fixture.local_root.join("disk"));
        fixture.run_walk(SyncMode::TwoWay);
        fixture.other_volume.clear();
        std::fs::remove_dir_all(fixture.local_root.join("disk/sub")).expect("gone with the disk");
        fixture.run_walk(SyncMode::TwoWay);
        assert_eq!(
            fixture.queued_kinds(),
            vec![(deep.clone(), PendingIntentKind::Download)],
            "a folder whose rows were all out of sight is not removed from the cloud"
        );

        // The mount point itself is gone too: still no removal.
        std::fs::remove_dir_all(fixture.local_root.join("disk")).expect("the mount point");
        fixture.run_walk(SyncMode::TwoWay);
        assert_eq!(
            fixture.queued_kinds(),
            vec![(deep, PendingIntentKind::Download)]
        );
    }

    #[test]
    fn a_disk_hides_the_cloud_entry_of_its_own_name_and_no_other() {
        let mut fixture = Fixture::new();
        let folds = crate::name_collision::folds_case_at(&fixture.local_root);
        std::fs::create_dir(fixture.local_root.join("Disk")).expect("the mount point");
        std::fs::write(fixture.local_root.join("Disk/on-disk.txt"), b"d").expect("disk file");
        fixture.other_volume.push(fixture.local_root.join("Disk"));
        // On a volume that folds names, `disk` in the cloud is the
        // name of the mount point, and it is left out with it.
        let in_the_cloud = if folds { "disk" } else { "Disk" };
        std::fs::create_dir_all(fixture.cloud_root.join(in_the_cloud)).expect("cloud folder");
        std::fs::write(fixture.cloud_root.join(in_the_cloud).join("c.txt"), b"c").expect("cloud");
        // A file that both sides hold as the index last saw it.
        let synced_on_both_sides = |fixture: &mut Fixture, name: &str| {
            let local = seed_synced(fixture, name, b"file", None);
            let cloud = fixture.cloud_root.join(name);
            std::fs::write(&cloud, b"file").expect("cloud");
            std::fs::File::options()
                .write(true)
                .open(&cloud)
                .and_then(|file| file.set_modified(ts(0)))
                .expect("the time the row holds");
            local
        };
        let mut synced = vec![synced_on_both_sides(&mut fixture, "disk-notes")];
        if !folds {
            // On a volume that keeps `Disk` and `disk` apart, a synced
            // file named `disk` is no entry of the mount point.
            synced.push(synced_on_both_sides(&mut fixture, "disk"));
        }

        // A mirror of the cloud takes nothing from the disk, puts
        // nothing on it, and removes no synced file next to it.
        fixture.run_walk(SyncMode::PullOnly);

        assert_eq!(fixture.queued_kinds(), vec![]);
        assert!(synced.iter().all(|file| file.is_file()));
    }

    #[test]
    fn a_walk_that_starts_on_another_volume_lists_nothing() {
        let mut fixture = Fixture::new();
        let inside = fixture.local_root.join("disk/sub");
        std::fs::create_dir_all(&inside).expect("folders");
        std::fs::create_dir_all(fixture.cloud_root.join("disk/sub")).expect("cloud folder");
        std::fs::write(fixture.cloud_root.join("disk/sub/c.txt"), b"c").expect("cloud");
        let mut volumes = crate::volumes::VolumeBoundary::new(&fixture.local_root);
        volumes.pretend_outside(&fixture.local_root.join("disk"));
        let mut walker =
            ReconcileWalker::new(&fixture.local_root, &inside, None).with_volumes(volumes);
        let done = walker
            .process(
                fixture.provider.clone(),
                &ProviderCallMode::Inline,
                SyncMode::TwoWay,
                &mut fixture.state_db,
                8,
                ts(0),
                &|| true,
            )
            .expect("walk step");
        assert!(done);
        assert_eq!(walker.stats().directories_compared, 0);
        assert_eq!(
            walker.take_other_volume_dirs(),
            vec![(inside, DiskSide::ThisDevice)]
        );
        assert_eq!(fixture.queued_kinds(), vec![]);
    }

    #[test]
    fn two_way_walk_uploads_local_only_and_downloads_remote_only() {
        let mut fixture = Fixture::new();
        std::fs::create_dir_all(fixture.local_root.join("sub")).expect("dirs");
        std::fs::write(fixture.local_root.join("sub/local-only.txt"), b"L").expect("seed");
        std::fs::create_dir_all(fixture.cloud_root.join("remote-dir")).expect("dirs");
        std::fs::write(fixture.cloud_root.join("remote-dir/remote-only.txt"), b"R").expect("seed");

        let stats = fixture.run_walk(SyncMode::TwoWay);
        assert!(stats.directories_compared >= 3);
        let kinds = fixture.queued_kinds();
        assert_eq!(
            kinds,
            vec![
                (
                    fixture.local_root.join("remote-dir/remote-only.txt"),
                    PendingIntentKind::Download
                ),
                (
                    fixture.local_root.join("sub/local-only.txt"),
                    PendingIntentKind::Upload
                ),
            ]
        );
    }

    #[test]
    fn a_walk_keeps_the_cloud_size_of_each_file_that_it_brings_to_an_empty_name() {
        let mut fixture = Fixture::new();
        std::fs::write(fixture.cloud_root.join("new.txt"), b"7 bytes").expect("seed");
        // On both sides with no row: the upload planner judges it.
        std::fs::write(fixture.local_root.join("both.txt"), b"L").expect("seed");
        std::fs::write(fixture.cloud_root.join("both.txt"), b"RR").expect("seed");

        let mut walker = ReconcileWalker::new(&fixture.local_root, &fixture.local_root, None)
            .with_volumes(fixture.volumes());
        for _ in 0..64 {
            if walker
                .process(
                    fixture.provider.clone(),
                    &ProviderCallMode::Inline,
                    SyncMode::TwoWay,
                    &mut fixture.state_db,
                    8,
                    ts(0),
                    &|| true,
                )
                .expect("walk step")
            {
                break;
            }
        }

        assert_eq!(
            walker.take_download_sizes(),
            vec![(fixture.local_root.join("new.txt"), 7)]
        );
        assert!(walker.take_download_sizes().is_empty(), "taken one time");
    }

    #[test]
    fn pull_only_walk_mirrors_cloud_removing_local_only_content() {
        let mut fixture = Fixture::new();
        std::fs::write(fixture.local_root.join("local-only.txt"), b"L").expect("seed");
        std::fs::create_dir_all(fixture.local_root.join("local-only-dir")).expect("dirs");
        std::fs::write(fixture.local_root.join("local-only-dir/nested.txt"), b"N").expect("seed");
        std::fs::write(fixture.cloud_root.join("shared.txt"), b"remote-version").expect("seed");
        std::fs::write(fixture.local_root.join("shared.txt"), b"different-local!").expect("seed");

        let stats = fixture.run_walk(SyncMode::PullOnly);
        let kinds = fixture.queued_kinds();
        assert_eq!(
            kinds,
            vec![
                (
                    fixture.local_root.join("local-only-dir"),
                    PendingIntentKind::ApplyRemoteDelete
                ),
                (
                    fixture.local_root.join("local-only.txt"),
                    PendingIntentKind::ApplyRemoteDelete
                ),
                (
                    fixture.local_root.join("shared.txt"),
                    PendingIntentKind::Download
                ),
            ]
        );
        assert_eq!(stats.mirror_deletes, 2);
        // The download counts its revert when it lands.
        assert_eq!(stats.mirror_reverts, 0);
    }

    #[test]
    fn a_pull_only_walk_keeps_a_file_that_came_down_after_its_listing() {
        // The walk asks for listings ahead, so a listing can be older
        // than a download that landed before its folder is compared.
        let mut fixture = Fixture::new();
        let landed = fixture.local_root.join("landed-after.txt");
        let synced_before = fixture.local_root.join("synced-before.txt");
        for path in [&landed, &synced_before] {
            std::fs::write(path, b"12345").expect("seed");
        }
        let earlier = ts(0) - std::time::Duration::from_secs(60);
        fixture
            .state_db
            .set_sync_index(&landed, "hash", 5, None, None, "op-1", ts(5))
            .expect("row written after the listing");
        fixture
            .state_db
            .set_sync_index(&synced_before, "hash", 5, None, None, "op-2", earlier)
            .expect("row written before the listing");

        // The listing was asked for at `ts(0)` and holds neither file.
        let stats = fixture.run_walk(SyncMode::PullOnly);
        assert_eq!(
            fixture.queued_kinds(),
            vec![(synced_before, PendingIntentKind::ApplyRemoteDelete)],
            "the listing is evidence for the file it could have seen, and for no other"
        );
        assert_eq!(stats.mirror_deletes, 1);
    }

    #[test]
    fn push_only_walk_mirrors_local_removing_cloud_only_content() {
        let mut fixture = Fixture::new();
        std::fs::write(fixture.cloud_root.join("cloud-only.txt"), b"C").expect("seed");
        std::fs::write(fixture.cloud_root.join("shared.txt"), b"remote-version").expect("seed");
        std::fs::write(fixture.local_root.join("shared.txt"), b"different-local!").expect("seed");
        std::fs::write(fixture.local_root.join("local-only.txt"), b"L").expect("seed");

        let stats = fixture.run_walk(SyncMode::PushOnly);
        let kinds = fixture.queued_kinds();
        assert_eq!(
            kinds,
            vec![
                (
                    fixture.local_root.join("cloud-only.txt"),
                    PendingIntentKind::Delete
                ),
                (
                    fixture.local_root.join("local-only.txt"),
                    PendingIntentKind::Upload
                ),
                (
                    fixture.local_root.join("shared.txt"),
                    PendingIntentKind::Upload
                ),
            ]
        );
        assert_eq!(stats.mirror_deletes, 1);
        // The upload counts its revert when it lands, and only when it
        // replaces other bytes.
        assert_eq!(stats.mirror_reverts, 0);
    }

    #[test]
    fn a_file_set_aside_before_a_crash_goes_back_to_its_empty_name() {
        let mut fixture = Fixture::new();
        let original = fixture.local_root.join("plan.md");
        // The crash came between the two renames of a download: the
        // edit sits under the temp name, and nothing is at its name.
        let aside = crate::conflict::aside_path(&original, "dev-1-1");
        std::fs::write(&aside, b"an edit that exists nowhere else").expect("seed");

        fixture.run_walk(SyncMode::TwoWay);

        assert!(!aside.exists(), "the temp name is gone");
        assert_eq!(
            std::fs::read(&original).ok().as_deref(),
            Some(&b"an edit that exists nowhere else"[..]),
            "the edit is back at its name"
        );
        assert_eq!(
            names_in(&fixture.local_root),
            ["plan.md"],
            "no conflict copy"
        );
        let queued = fixture.queued_kinds();
        assert!(
            queued.contains(&(original.clone(), PendingIntentKind::Upload)),
            "the file is compared again: {queued:?}"
        );
        assert!(
            !queued
                .iter()
                .any(|(_, kind)| *kind == PendingIntentKind::Delete),
            "the empty name is no removal: {queued:?}"
        );
    }

    /// A crash between the two renames of a download, when the cloud
    /// holds the bytes of the last sync: the name is empty, its row
    /// matches the cloud, and the edit waits under the temp name. The
    /// comparison of the folder must not read a removal before the file
    /// is back, or the cloud copy goes to the trash of the provider.
    #[test]
    fn a_synced_name_whose_file_waits_aside_is_no_removal() {
        for mode in [SyncMode::TwoWay, SyncMode::PushOnly] {
            let mut fixture = Fixture::new();
            let original = seed_synced_on_both_sides(&mut fixture, "plan.md", b"synced");
            let aside = crate::conflict::aside_path(&original, "dev-1-1");
            std::fs::rename(&original, &aside).expect("the first rename");
            std::fs::write(&aside, b"an edit that exists nowhere else").expect("the edit");

            fixture.run_walk(mode);

            assert_eq!(
                std::fs::read(&original).ok().as_deref(),
                Some(&b"an edit that exists nowhere else"[..]),
                "{mode:?}: the edit is back at its name"
            );
            let queued = fixture.queued_kinds();
            let at_the_name: Vec<_> = queued
                .iter()
                .filter(|(path, _)| *path == original)
                .map(|(_, kind)| *kind)
                .collect();
            assert_eq!(
                at_the_name,
                vec![PendingIntentKind::Upload],
                "{mode:?}: the file is compared again and nothing removes it: {queued:?}"
            );
        }
    }

    /// In `pull-only` the file comes back as a conflict copy, which the
    /// mirror removes through the trash, and the name gets the cloud
    /// version.
    #[test]
    fn a_pull_only_file_that_waits_aside_comes_back_as_a_conflict_copy() {
        let mut fixture = Fixture::new();
        let original = seed_synced_on_both_sides(&mut fixture, "plan.md", b"synced");
        let aside = crate::conflict::aside_path(&original, "dev-1-1");
        std::fs::rename(&original, &aside).expect("the first rename");
        std::fs::write(&aside, b"an edit that exists nowhere else").expect("the edit");

        fixture.run_walk(SyncMode::PullOnly);

        assert!(!original.exists(), "the edit does not take the name");
        let names = names_in(&fixture.local_root);
        let copies: Vec<_> = names
            .iter()
            .filter(|name| crate::conflict::parse_conflict_copy_name(name).is_some())
            .collect();
        assert_eq!(copies.len(), 1, "{names:?}");
        assert_eq!(
            std::fs::read(fixture.local_root.join(copies[0])).expect("copy"),
            b"an edit that exists nowhere else"
        );
        let queued = fixture.queued_kinds();
        assert!(
            queued.contains(&(original.clone(), PendingIntentKind::Download)),
            "the mirror brings the cloud version to the name: {queued:?}"
        );
    }

    /// A file or a folder waits aside. A link under a set-aside name
    /// holds no name, so a deletion made by the user goes on.
    #[cfg(unix)]
    #[test]
    fn a_link_under_a_set_aside_name_holds_no_deletion_back() {
        for mode in [SyncMode::TwoWay, SyncMode::PushOnly] {
            let mut fixture = Fixture::new();
            let original = seed_synced_on_both_sides(&mut fixture, "plan.md", b"synced");
            let aside = crate::conflict::aside_path(&original, "keep-1-1");
            std::os::unix::fs::symlink(&original, &aside).expect("a link");
            std::fs::remove_file(&original).expect("the user deletes the file");

            fixture.run_walk(mode);

            let queued = fixture.queued_kinds();
            assert!(
                queued.contains(&(original.clone(), PendingIntentKind::Delete)),
                "{mode:?}: {queued:?}"
            );
            assert!(
                std::fs::symlink_metadata(&aside).is_ok(),
                "{mode:?}: the link stays"
            );
        }
    }

    /// A folder that an answer removes with the trash off waits aside for
    /// the look at what it holds. After a stop in that moment it comes
    /// back, and the answer does not go on with it.
    #[test]
    fn a_folder_set_aside_before_a_stop_comes_back_and_its_answer_opens_again() {
        for (name_is_taken, one_name_only) in [(false, false), (true, false), (false, true)] {
            let case = format!("name taken: {name_is_taken}, one name only: {one_name_only}");
            let mut fixture = Fixture::new();
            let root = fixture.local_root.clone();
            let original = root.join("notes");
            std::fs::write(fixture.cloud_root.join("notes"), b"the cloud file").expect("cloud");
            let aside = crate::conflict::aside_path(&original, "removal-1-1");
            std::fs::create_dir(&aside).expect("the folder");
            std::fs::write(aside.join("inner.txt"), b"of the user").expect("a file in it");
            if name_is_taken {
                std::fs::write(&original, b"saved since").expect("a file at the name");
            }
            let question = fixture
                .state_db
                .create_decision(
                    crate::type_mismatch::DECISION_KIND,
                    crate::state_db::DecisionScope::Path,
                    Some(&original),
                    "notes is a folder here and a file in the cloud",
                    &[crate::state_db::DecisionOption {
                        key: crate::type_mismatch::OPTION_PREFER_CLOUD.to_string(),
                        label: "Keep the cloud side".to_string(),
                    }],
                    &serde_json::json!({ "local": "directory", "cloud": "file" }),
                    ts(0),
                )
                .expect("question");
            fixture
                .state_db
                .resolve_decision(question, crate::type_mismatch::OPTION_PREFER_CLOUD, ts(0))
                .expect("answer");

            if one_name_only {
                // The walk of the name after an answer compares no other
                // name in the folder above.
                let mut walker = ReconcileWalker::new(&root, &original, None)
                    .with_volumes(fixture.volumes())
                    .with_holder_pass();
                walk_to_the_end(&mut fixture, &mut walker, SyncMode::TwoWay);
            } else {
                fixture.run_walk(SyncMode::TwoWay);
            }

            assert!(!crate::conflict::waits_aside(&original), "{case}");
            let folder = if name_is_taken {
                assert_eq!(
                    std::fs::read(&original).expect("the file"),
                    b"saved since",
                    "{case}"
                );
                let copy = names_in(&root)
                    .into_iter()
                    .find(|name| name.starts_with("notes~conflict-"))
                    .expect("the folder has the name of a copy");
                root.join(copy)
            } else {
                original.clone()
            };
            assert_eq!(
                std::fs::read(folder.join("inner.txt")).expect("the folder is back"),
                b"of the user",
                "{case}"
            );
            assert!(
                fixture
                    .state_db
                    .decision(question)
                    .expect("read")
                    .expect("the question")
                    .is_open(),
                "{case}: the user is asked again"
            );
            let queued = fixture.queued_kinds();
            assert!(
                queued.contains(&(folder, PendingIntentKind::Upload)),
                "{case}: {queued:?}"
            );
            assert!(
                !queued.contains(&(original.clone(), PendingIntentKind::Download)),
                "{case}: nothing took the name while the folder waited: {queued:?}"
            );
        }
    }

    /// The worker that set an item aside gives it its name back itself,
    /// and until then its empty name is no removal made on this device.
    #[test]
    fn a_walk_leaves_an_item_that_a_worker_removes_right_now() {
        let mut fixture = Fixture::new();
        let original = seed_synced_on_both_sides(&mut fixture, "plan.md", b"synced");
        let aside = crate::conflict::aside_path(&original, "removal-1-1");
        std::fs::rename(&original, &aside).expect("set aside");
        let in_removal = crate::trash::InRemoval::of(&aside);

        fixture.run_walk(SyncMode::TwoWay);

        assert!(aside.is_file(), "the worker has it");
        assert_eq!(fixture.queued_kinds(), vec![]);

        drop(in_removal);
        fixture.run_walk(SyncMode::TwoWay);
        assert!(original.is_file(), "the worker is gone, and the walk helps");
    }

    /// The profile was paused, or its disk away, for longer than the time
    /// after which a scan removes old staging files.
    #[test]
    fn a_walk_leaves_an_old_file_alone_however_long_it_waits_for_its_end() {
        let mut fixture = Fixture::new();
        let original = seed_synced_on_both_sides(&mut fixture, "plan.md", b"synced");
        let aside = crate::conflict::aside_path(&original, "waits-in-a-walk-1");
        std::fs::write(&aside, b"the version before").expect("the old file");
        std::fs::File::options()
            .write(true)
            .open(&aside)
            .and_then(|file| {
                file.set_modified(SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(60))
            })
            .expect("a file from long ago");
        let waiting = crate::files_aside::WaitingFiles::default();
        waiting.add(
            crate::files_aside::FileAside::at(&aside, &original, "replaced")
                .expect("a look")
                .expect("a file"),
        );

        fixture.run_walk(SyncMode::TwoWay);

        assert!(aside.is_file(), "no scan ends it");
        assert_eq!(names_in(&fixture.local_root).len(), 2, "and none shows it");
        assert_eq!(fixture.queued_kinds(), vec![]);

        // The user removes the file meanwhile: the old one holds no name.
        std::fs::remove_file(&original).expect("a removal");
        fixture.run_walk(SyncMode::TwoWay);
        assert_eq!(
            fixture.queued_kinds(),
            vec![(original.clone(), PendingIntentKind::Delete)]
        );
        assert!(aside.is_file());
    }

    #[test]
    fn a_file_that_comes_back_as_a_conflict_copy_replaces_none_that_takes_its_name() {
        let mut fixture = Fixture::new();
        let original = fixture.local_root.join("plan.md");
        std::fs::write(&original, b"what the download put here").expect("seed");
        let aside = crate::conflict::aside_path(&original, "dev-1-1");
        std::fs::write(&aside, b"an edit").expect("seed");
        crate::conflict::BEFORE_THE_RENAME_TO_A_COPY.with(|hook| {
            *hook.borrow_mut() = Some(Box::new(|name: &Path| {
                std::fs::write(name, b"took the name").expect("a program saves");
            }));
        });

        fixture.run_walk(SyncMode::TwoWay);

        let mut bodies: Vec<_> = names_in(&fixture.local_root)
            .into_iter()
            .map(|name| std::fs::read(fixture.local_root.join(name)).expect("a file"))
            .collect();
        bodies.sort();
        assert_eq!(
            bodies,
            [
                b"an edit".to_vec(),
                b"took the name".to_vec(),
                b"what the download put here".to_vec(),
            ]
        );
    }

    #[test]
    fn a_file_set_aside_before_a_crash_comes_back_as_a_conflict_copy() {
        let mut fixture = Fixture::new();
        let original = fixture.local_root.join("plan.md");
        // The crash came after the download took the name: the edit
        // sits under the temp name, last changed long ago, and the file
        // of the download is at its name.
        std::fs::write(&original, b"what the download put here").expect("seed");
        let aside = crate::conflict::aside_path(&original, "dev-1-1");
        std::fs::write(&aside, b"an edit that exists nowhere else").expect("seed");
        let long_ago = SystemTime::now() - std::time::Duration::from_secs(3 * 24 * 3_600);
        std::fs::File::options()
            .write(true)
            .open(&aside)
            .and_then(|file| file.set_modified(long_ago))
            .expect("old mtime");
        // A second one whose bytes equal the file that took its place.
        let replaced = fixture.local_root.join("same.md");
        std::fs::write(&replaced, b"identical").expect("seed");
        let identical_aside = crate::conflict::aside_path(&replaced, "dev-1-2");
        std::fs::write(&identical_aside, b"identical").expect("seed");

        fixture.run_walk(SyncMode::TwoWay);

        assert!(!aside.exists(), "the temp name is gone");
        assert_eq!(
            fixture.old_files,
            [identical_aside],
            "identical bytes go when no program has them open"
        );
        let copy = std::fs::read_dir(&fixture.local_root)
            .expect("list")
            .flatten()
            .map(|entry| entry.path())
            .find(|path| {
                path.file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(|name| name.starts_with("plan~conflict-") && name.ends_with(".md"))
            })
            .expect("the edit came back under a conflict name");
        assert_eq!(
            std::fs::read(&copy).expect("copy"),
            b"an edit that exists nowhere else"
        );
        let queued = fixture.queued_kinds();
        assert!(
            queued.contains(&(copy.clone(), PendingIntentKind::Upload)),
            "the copy uploads: {queued:?}"
        );
    }

    /// A download waits under the name that the copy of the file set aside would get, but
    /// for the capitals. A disk can take the two for one, so the copy gets another one.
    #[test]
    fn a_file_set_aside_gets_no_copy_name_that_waits_for_a_download() {
        let mut fixture = Fixture::new();
        let original = fixture.local_root.join("plan.md");
        std::fs::write(&original, b"what the download put here").expect("seed");
        let aside = crate::conflict::aside_path(&original, "dev-1-1");
        std::fs::write(&aside, b"an edit").expect("seed");
        let mut walker = ReconcileWalker::new(&fixture.local_root, &fixture.local_root, None)
            .with_device_id("dev");
        let wanted = fixture.local_root.join("Plan.md");
        let comes_down =
            crate::conflict::conflict_copy_path(&wanted, "dev", 1_750_000_000_000, |_| false);
        fixture
            .state_db
            .enqueue_download_from(&comes_down, "Plan.md", ts(0))
            .expect("the walk queued it");
        let is_done = (0..64).any(|_| {
            let step = walker.process(
                fixture.provider.clone(),
                &ProviderCallMode::Inline,
                SyncMode::TwoWay,
                &mut fixture.state_db,
                8,
                ts(0),
                &|| true,
            );
            step.expect("walk step")
        });
        assert!(is_done);
        let is_a_copy = |name: &String| name.contains("~conflict-");
        let copies: Vec<_> = (names_in(&fixture.local_root).into_iter())
            .filter(is_a_copy)
            .collect();
        assert_eq!(copies, ["plan~conflict-dev-1750000000000-2.md"]);
    }

    /// Adopts the local root, then puts another, empty folder where it
    /// is: the disk of the root left, and another one came at its path.
    fn swap_the_adopted_local_root(fixture: &mut Fixture) {
        crate::root_identity::check_local_root(
            &mut fixture.state_db,
            &fixture.local_root,
            vapor_shared::SyncMode::TwoWay,
            "testdev",
            ts(0),
        )
        .expect("adopt");
        std::fs::rename(
            &fixture.local_root,
            fixture.local_root.with_file_name("local-that-went-away"),
        )
        .expect("the root leaves");
        std::fs::create_dir(&fixture.local_root).expect("another folder at its path");
    }

    fn names_in(folder: &Path) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(folder)
            .expect("list")
            .flatten()
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }

    #[test]
    fn a_file_under_a_set_aside_name_in_a_root_that_is_another_folder_stays_as_it_is() {
        let mut fixture = Fixture::new();
        swap_the_adopted_local_root(&mut fixture);
        // The other folder holds two files under the temp name of a
        // file that was set aside: one with an edit, and one whose
        // bytes equal the file at the original name.
        let original = fixture.local_root.join("plan.md");
        let aside = crate::conflict::aside_path(&original, "dev-1-1");
        std::fs::write(&aside, b"an edit that exists nowhere else").expect("seed");
        let long_ago = SystemTime::now() - std::time::Duration::from_secs(3 * 24 * 3_600);
        std::fs::File::options()
            .write(true)
            .open(&aside)
            .and_then(|file| file.set_modified(long_ago))
            .expect("old mtime");
        let replaced = fixture.local_root.join("same.md");
        std::fs::write(&replaced, b"identical").expect("seed");
        let identical_aside = crate::conflict::aside_path(&replaced, "dev-1-2");
        std::fs::write(&identical_aside, b"identical").expect("seed");
        let before = names_in(&fixture.local_root);

        fixture.run_walk(SyncMode::TwoWay);

        assert_eq!(
            names_in(&fixture.local_root),
            before,
            "the walk renamed or removed a file of another folder"
        );
    }

    /// A file of another folder says nothing about the cloud file of that
    /// name, so no conflict copy is queued. The folder is walked again.
    #[test]
    fn an_entry_of_a_root_that_is_another_folder_keeps_its_spelling() {
        let mut fixture = Fixture::new();
        if !crate::name_collision::folds_case_at(&fixture.local_root) {
            // A volume that keeps spellings apart holds two names, and
            // the walk renames nothing there.
            return;
        }
        seed_synced(&mut fixture, "notes.txt", b"minutes", None);
        std::fs::write(fixture.cloud_root.join("Notes.txt"), b"minutes").expect("cloud");
        swap_the_adopted_local_root(&mut fixture);
        std::fs::write(fixture.local_root.join("notes.txt"), b"minutes").expect("a file there");

        fixture.run_walk(SyncMode::TwoWay);

        assert_eq!(
            names_in(&fixture.local_root),
            ["notes.txt"],
            "the walk gave a file of another folder the spelling of the cloud"
        );
        let queued = |kind| fixture.state_db.queued_paths_of_kind(kind).expect("queue");
        assert_eq!(queued(PendingIntentKind::Download), Vec::<PathBuf>::new());
        assert_eq!(
            queued(PendingIntentKind::ReconcileSubtree),
            [fixture.local_root.clone()]
        );
    }

    #[test]
    fn the_walk_compares_a_set_aside_file_off_the_calling_thread() {
        let mut fixture = Fixture::new();
        let replaced = fixture.local_root.join("same.md");
        std::fs::write(&replaced, b"identical").expect("seed");
        let identical_aside = crate::conflict::aside_path(&replaced, "dev-1-2");
        std::fs::write(&identical_aside, b"identical").expect("seed");
        let edited = fixture.local_root.join("plan.md");
        std::fs::write(&edited, b"what the download put here").expect("seed");
        let edit_aside = crate::conflict::aside_path(&edited, "dev-1-3");
        std::fs::write(&edit_aside, b"an edit that exists nowhere").expect("seed");

        let reads_before = crate::local_hash::content_reads_on_this_thread();
        let mode = ProviderCallMode::Threaded { waker: None };
        let mut walker = ReconcileWalker::new(&fixture.local_root, &fixture.local_root, None);
        crate::test_wait::until("the end of the walk", || {
            walker
                .process(
                    fixture.provider.clone(),
                    &mode,
                    SyncMode::TwoWay,
                    &mut fixture.state_db,
                    8,
                    ts(0),
                    &|| true,
                )
                .expect("walk step")
        });

        let old_files = walker.take_old_files();
        assert_eq!(
            old_files
                .iter()
                .map(|file| file.aside())
                .collect::<Vec<_>>(),
            [identical_aside],
            "identical bytes go when no program has them open"
        );
        assert!(!edit_aside.exists(), "the edit left the temp name");
        assert!(
            std::fs::read_dir(&fixture.local_root)
                .expect("list")
                .flatten()
                .any(|entry| entry
                    .file_name()
                    .to_string_lossy()
                    .starts_with("plan~conflict-")),
            "the edit came back under a conflict name"
        );
        assert_eq!(
            crate::local_hash::content_reads_on_this_thread(),
            reads_before,
            "the walk's thread read no file"
        );
    }

    /// A worker compares two files that were set aside, and the ignore
    /// rules of their folder become unknown meanwhile. Both stay aside: no
    /// file of the folder is removed or gets another name.
    #[cfg(unix)]
    #[test]
    fn a_set_aside_file_stays_when_the_rules_of_its_folder_became_unknown() {
        let mut fixture = Fixture::new();
        let project = fixture.local_root.join("project");
        std::fs::create_dir_all(&project).expect("folder");
        for (name, body, aside) in [
            ("same.md", &b"identical"[..], &b"identical"[..]),
            ("plan.md", b"what the download put here", b"an edit"),
        ] {
            let original = project.join(name);
            std::fs::write(&original, body).expect("seed");
            std::fs::write(crate::conflict::aside_path(&original, "dev-1-2"), aside).expect("seed");
        }
        let filter = Arc::new(SharedEventPathFilter::with_ignore_files_read(
            &fixture.local_root,
            crate::path_filter::EventPathFilterOptions::default(),
        ));
        let before = names_in(&project);
        let mode = ProviderCallMode::Threaded { waker: None };
        let mut walker = ReconcileWalker::new(
            &fixture.local_root,
            &fixture.local_root,
            Some(filter.clone()),
        );
        let mut step = |walker: &mut ReconcileWalker| {
            walker
                .process(
                    fixture.provider.clone(),
                    &mode,
                    SyncMode::TwoWay,
                    &mut fixture.state_db,
                    1,
                    ts(0),
                    &|| true,
                )
                .expect("walk step")
        };
        crate::test_wait::until("the comparison", || {
            step(&mut walker);
            walker.pending_set_aside.is_some()
        });
        std::os::unix::fs::symlink("gone", project.join(".gitignore")).expect("a link to nothing");
        filter.request_reload();
        assert!(filter.rebuild_if_requested());
        crate::test_wait::until("the end of the walk", || step(&mut walker));

        std::fs::remove_file(project.join(".gitignore")).expect("the link");
        assert_eq!(names_in(&project), before);
    }

    /// The folder of two files that were set aside becomes a link while
    /// a worker compares them. What the link leads to is another folder:
    /// nothing there is renamed, and nothing is removed.
    #[cfg(unix)]
    #[test]
    fn a_file_under_a_set_aside_name_behind_a_link_stays_as_it_is() {
        let mut fixture = Fixture::new();
        let docs = fixture.local_root.join("Docs");
        std::fs::create_dir(&docs).expect("folder");
        for (name, at_the_name, set_aside) in [
            ("same.md", &b"identical"[..], &b"identical"[..]),
            ("plan.md", b"what the download put here", b"an edit"),
        ] {
            let path = docs.join(name);
            std::fs::write(&path, at_the_name).expect("seed");
            std::fs::write(crate::conflict::aside_path(&path, "dev-1-2"), set_aside).expect("seed");
        }
        let before = names_in(&docs);
        let mode = ProviderCallMode::Threaded { waker: None };
        let mut walker = ReconcileWalker::new(&fixture.local_root, &fixture.local_root, None);
        let mut step = |walker: &mut ReconcileWalker| {
            walker
                .process(
                    fixture.provider.clone(),
                    &mode,
                    SyncMode::TwoWay,
                    &mut fixture.state_db,
                    1,
                    ts(0),
                    &|| true,
                )
                .expect("walk step")
        };
        crate::test_wait::until("the comparison of the files", || {
            assert!(!step(&mut walker), "the walk met the two files");
            walker.pending_set_aside.is_some()
        });
        let comparison = walker.pending_set_aside.as_mut();
        comparison.expect("the comparison").wait();

        let outside = fixture.local_root.with_file_name("outside");
        std::fs::rename(&docs, &outside).expect("the folder moves out");
        std::os::unix::fs::symlink(&outside, &docs).expect("a link");
        crate::test_wait::until("the end of the walk", || step(&mut walker));

        assert_eq!(names_in(&outside), before);
    }

    #[test]
    fn a_change_made_only_in_the_cloud_is_queued_as_a_download() {
        let mut fixture = Fixture::new();
        let local = fixture.local_root.join("report.txt");
        std::fs::write(&local, b"version one").expect("seed local");
        let metadata = std::fs::symlink_metadata(&local).expect("stat");
        fixture
            .state_db
            .set_sync_index(
                &local,
                "hash-of-version-one",
                metadata.len(),
                metadata.modified().ok(),
                Some(ts(0)),
                "op",
                ts(0),
            )
            .expect("index");
        std::fs::write(
            fixture.cloud_root.join("report.txt"),
            b"version two, longer",
        )
        .expect("cloud edit");

        fixture.run_walk(SyncMode::TwoWay);
        assert_eq!(
            fixture.queued_kinds(),
            vec![(local.clone(), PendingIntentKind::Download)],
            "the unchanged local file is not sent through the upload planner"
        );

        // A local file the index cannot vouch for still goes to the
        // planner, where the conflict policy decides.
        std::fs::write(&local, b"edited here too!!").expect("local edit");
        fixture.run_walk(SyncMode::TwoWay);
        assert_eq!(
            fixture.queued_kinds(),
            vec![(local, PendingIntentKind::Upload)]
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_folder_the_walk_cannot_read_is_reported_for_a_later_walk() {
        use std::os::unix::fs::PermissionsExt;
        let mut fixture = Fixture::new();
        let locked = fixture.local_root.join("locked");
        std::fs::create_dir(&locked).expect("dir");
        std::fs::write(locked.join("inside.txt"), b"x").expect("seed");
        std::fs::create_dir_all(fixture.cloud_root.join("locked")).expect("cloud dir");
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o000)).expect("lock");
        if std::fs::read_dir(&locked).is_ok() {
            // Running as a user that permissions do not stop.
            std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o755)).ok();
            return;
        }

        let mut walker = ReconcileWalker::new(&fixture.local_root, &fixture.local_root, None);
        for _ in 0..64 {
            if walker
                .process(
                    fixture.provider.clone(),
                    &ProviderCallMode::Inline,
                    SyncMode::TwoWay,
                    &mut fixture.state_db,
                    8,
                    ts(0),
                    &|| true,
                )
                .expect("walk step")
            {
                break;
            }
        }
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o755)).expect("unlock");
        assert_eq!(
            walker.take_unreadable_dirs(),
            vec![(locked, "permission denied".to_string())]
        );
        assert!(
            fixture.queued_kinds().is_empty(),
            "nothing under a folder that was not read is touched"
        );
    }

    #[test]
    fn a_failed_listing_is_under_a_file_only_when_a_file_is_at_or_above_the_folder() {
        use std::io::ErrorKind::{NotADirectory, NotFound, PermissionDenied};
        // Windows says "not found" under a file, Unix "not a directory".
        for kind in [NotFound, NotADirectory] {
            assert_eq!(
                failed_listing(kind, || true, || true),
                FailedListing::UnderAFile,
                "{kind:?}"
            );
        }
        assert_eq!(
            failed_listing(NotFound, || false, || false),
            FailedListing::Gone
        );
        assert_eq!(
            failed_listing(NotFound, || false, || true),
            FailedListing::Unreadable,
            "a link that leads nowhere"
        );
        assert_eq!(
            failed_listing(NotADirectory, || false, || true),
            FailedListing::Unreadable
        );
        assert_eq!(
            failed_listing(PermissionDenied, || true, || true),
            FailedListing::Unreadable
        );
    }

    #[test]
    fn the_walk_forgets_the_rows_under_a_file_that_has_the_name_of_a_folder() {
        // What the cloud has under the name that is a file here.
        for (cloud, forgotten) in [("a file", true), ("nothing", true), ("a folder", false)] {
            let mut fixture = Fixture::new();
            let below = seed_synced_on_both_sides(&mut fixture, "Top/f0/a.txt", b"a");
            let file = fixture.local_root.join("Top");
            std::fs::remove_dir_all(&file).expect("the folder goes");
            match cloud {
                "a file" => {
                    std::fs::remove_dir_all(fixture.cloud_root.join("Top")).expect("cloud");
                    seed_synced_on_both_sides(&mut fixture, "Top", b"a file now");
                }
                "nothing" => {
                    std::fs::remove_dir_all(fixture.cloud_root.join("Top")).expect("cloud");
                    std::fs::write(&file, b"a file now").expect("a file in its place");
                }
                _ => std::fs::write(&file, b"a file now").expect("a file in its place"),
            }

            fixture.run_walk(SyncMode::TwoWay);

            let row = |path: &Path| fixture.state_db.sync_index(path).expect("read");
            assert_eq!(row(&below).is_none(), forgotten, "{cloud}");
            assert_eq!(row(&file).is_some(), cloud == "a file", "{cloud}");
        }
    }

    /// The walk of the folder above compares a link with the cloud
    /// folder of its name, so no later walk has to. A link can lead to a
    /// file, or nowhere, and neither reads as a folder that is gone:
    /// what had synced under the name stays in the cloud.
    #[cfg(unix)]
    #[test]
    fn a_link_at_the_name_of_a_cloud_folder_is_compared_and_never_listed() {
        for target in ["file.txt", "nowhere"] {
            let mut fixture = Fixture::new();
            let synced = seed_synced_on_both_sides(&mut fixture, "Top/a.txt", b"a");
            std::fs::write(fixture.local_root.join("file.txt"), b"x").expect("a file");
            std::fs::write(fixture.cloud_root.join("file.txt"), b"x").expect("the same");
            std::fs::write(fixture.cloud_root.join("Top/c.txt"), b"ccc").expect("cloud file");
            let link = fixture.local_root.join("Top");
            std::fs::remove_dir_all(&link).expect("the folder goes");
            std::os::unix::fs::symlink(fixture.local_root.join(target), &link).expect("link");

            let mut walker = walk_and_keep(&mut fixture, SyncMode::TwoWay, None);

            assert_eq!(
                walker.take_links_in_the_way(),
                [(link.clone(), true)],
                "{target}: a link in the way"
            );
            // A folder that cannot be listed gives a warning and goes to
            // this list, for a later walk.
            assert_eq!(walker.take_unreadable_dirs(), Vec::new(), "{target}");
            assert_eq!(
                walker.take_entries_left_out(),
                Vec::<PathBuf>::new(),
                "{target}"
            );
            let under_the_name: Vec<_> = fixture
                .queued_kinds()
                .into_iter()
                .filter(|(path, _)| path.starts_with(&link))
                .collect();
            assert_eq!(
                under_the_name,
                Vec::new(),
                "{target}: nothing comes down, and nothing reads as removed"
            );
            let row = fixture.state_db.sync_index(&synced).expect("read");
            assert!(row.is_some(), "{target}: the row stays");
            assert!(
                std::fs::read_link(&link).is_ok(),
                "{target}: the link stays"
            );
        }
    }

    #[test]
    fn a_file_removed_before_the_walk_ends_keeps_the_row_that_vouches_for_its_removal() {
        // The walk found the file `Top` in the place of a synced folder,
        // and held the rows under the name until its end. The user
        // removes the file before that.
        for a_file_had_the_name in [true, false] {
            let mut fixture = Fixture::new();
            let below = seed_synced_on_both_sides(&mut fixture, "Top/c.txt", b"ccc");
            let file = fixture.local_root.join("Top");
            std::fs::remove_dir_all(&file).expect("the folder goes");
            std::fs::remove_dir_all(fixture.cloud_root.join("Top")).expect("cloud");
            seed_synced_on_both_sides(&mut fixture, "Top", b"a file now");
            std::fs::remove_file(&file).expect("the user removes the file");

            let mut walker = ReconcileWalker::new(&fixture.local_root, &fixture.local_root, None);
            let listed_at = ts(0) + std::time::Duration::from_secs(3_600);
            walker.held_forgets = vec![NameThatLeft {
                path: file.clone(),
                listed_at,
                a_file_had_the_name,
            }];
            walker
                .forget_what_the_walk_held(&mut fixture.state_db)
                .expect("the end of the walk");

            let has_row = |path: &Path| fixture.state_db.sync_index(path).expect("read").is_some();
            assert!(!has_row(&below), "{a_file_had_the_name}");
            assert_eq!(has_row(&file), a_file_had_the_name);
        }
    }

    #[test]
    fn a_walk_of_folders_under_a_file_here_reads_nothing_as_removed_and_waits_for_nothing() {
        let mut fixture = Fixture::new();
        seed_synced_on_both_sides(&mut fixture, "Box/Dir/next.txt", b"next to it");
        seed_synced_on_both_sides(&mut fixture, "Box/Dir/Top/c.txt", b"ccc");
        let file = fixture.local_root.join("Box");
        std::fs::remove_dir_all(&file).expect("the folder goes");
        std::fs::write(&file, b"a file now").expect("a file in its place");

        // The file itself, and folders one and two levels under it.
        for folder in [file.clone(), file.join("Dir"), file.join("Dir/Top")] {
            let mut walker = ReconcileWalker::new(&fixture.local_root, &folder, None);
            for _ in 0..64 {
                if walker
                    .process(
                        fixture.provider.clone(),
                        &ProviderCallMode::Inline,
                        SyncMode::TwoWay,
                        &mut fixture.state_db,
                        8,
                        ts(0),
                        &|| true,
                    )
                    .expect("walk step")
                {
                    break;
                }
            }
            assert_eq!(
                walker.take_unreadable_dirs(),
                Vec::new(),
                "{}: no later walk",
                folder.display()
            );
            assert_eq!(
                walker.take_entries_left_out(),
                vec![folder.clone()],
                "not compared"
            );
            assert!(
                fixture.queued_kinds().is_empty(),
                "{}: nothing under the file is removed or sent",
                folder.display()
            );
        }
    }

    /// The cloud folder of a fixture, where the listing of each folder
    /// that a test names fails with the error that it gives.
    struct FailingListings {
        inner: Arc<dyn Provider>,
        faults: std::sync::Mutex<BTreeMap<String, ProviderError>>,
    }

    impl FailingListings {
        /// Puts the provider of `fixture` behind the faults.
        fn around(fixture: &mut Fixture) -> Arc<Self> {
            let failing = Arc::new(Self {
                inner: fixture.provider.clone(),
                faults: std::sync::Mutex::default(),
            });
            fixture.provider = failing.clone();
            failing
        }

        /// The listing of `folder`, a folder under the cloud root,
        /// fails with `error` until `heal`.
        fn fail(&self, folder: &str, error: ProviderError) {
            self.faults
                .lock()
                .expect("faults")
                .insert(folder.to_string(), error);
        }

        fn heal(&self, folder: &str) {
            self.faults.lock().expect("faults").remove(folder);
        }
    }

    impl Provider for FailingListings {
        fn name(&self) -> &'static str {
            self.inner.name()
        }
        fn capabilities(&self) -> vapor_providers::ProviderCapabilities {
            self.inner.capabilities()
        }
        fn ensure_cloud_root(&self, root: &str) -> Result<(), ProviderError> {
            self.inner.ensure_cloud_root(root)
        }
        fn take_cloud_root(
            &self,
            root: &str,
            identity: Option<&str>,
        ) -> Result<Option<String>, ProviderError> {
            self.inner.take_cloud_root(root, identity)
        }
        fn enumerate(&self, directory: &RemotePath) -> Result<Vec<RemoteEntry>, ProviderError> {
            if let Some(error) = self.faults.lock().expect("faults").get(directory.as_str()) {
                return Err(error.clone());
            }
            self.inner.enumerate(directory)
        }
        fn stat(&self, path: &RemotePath) -> Result<Option<RemoteEntry>, ProviderError> {
            self.inner.stat(path)
        }
        fn content_hash(&self, path: &RemotePath) -> Result<String, ProviderError> {
            self.inner.content_hash(path)
        }
        fn begin_upload(
            &self,
            request: vapor_providers::UploadRequest,
        ) -> Result<Box<dyn vapor_providers::TransferSession>, ProviderError> {
            self.inner.begin_upload(request)
        }
        fn begin_download(
            &self,
            request: vapor_providers::DownloadRequest,
        ) -> Result<Box<dyn vapor_providers::TransferSession>, ProviderError> {
            self.inner.begin_download(request)
        }
        fn delete(
            &self,
            path: &RemotePath,
            op_id: &str,
            seen: Option<&vapor_providers::RemoteEntry>,
        ) -> Result<vapor_providers::DeleteOutcome, ProviderError> {
            self.inner.delete(path, op_id, seen)
        }
        fn poll_changes(
            &self,
            cursor: Option<&str>,
            max: usize,
        ) -> Result<vapor_providers::ChangesPoll, ProviderError> {
            self.inner.poll_changes(cursor, max)
        }
    }

    /// Steps `walker` until the walk ends (`None`), stops for the
    /// provider, or fails.
    fn walk_to_a_stop(
        fixture: &mut Fixture,
        walker: &mut ReconcileWalker,
        mode: SyncMode,
    ) -> Result<Option<WalkStop>, WalkError> {
        for _ in 0..64 {
            let done = walker.process(
                fixture.provider.clone(),
                &ProviderCallMode::Inline,
                mode,
                &mut fixture.state_db,
                8,
                ts(0),
                &|| true,
            )?;
            if let Some(stop) = walker.take_stop() {
                assert!(!done, "a walk that stopped is not done");
                return Ok(Some(stop));
            }
            if done {
                return Ok(None);
            }
        }
        panic!("the walk does not end");
    }

    fn walk_to_the_end(fixture: &mut Fixture, walker: &mut ReconcileWalker, mode: SyncMode) {
        let end = walk_to_a_stop(fixture, walker, mode);
        assert!(matches!(end, Ok(None)), "the walk ends: {end:?}");
    }

    fn whole_scope_walker(fixture: &Fixture) -> ReconcileWalker {
        ReconcileWalker::new(&fixture.local_root, &fixture.local_root, None)
            .with_volumes(fixture.volumes())
    }

    /// A folder with the same name on both sides, and a file that only
    /// the cloud holds in it: any walk that compares the folder queues
    /// work for that file.
    fn folder_with_a_cloud_file(fixture: &Fixture, folder: &str) -> PathBuf {
        std::fs::create_dir_all(fixture.local_root.join(folder)).expect("local folder");
        std::fs::create_dir_all(fixture.cloud_root.join(folder)).expect("cloud folder");
        std::fs::write(fixture.cloud_root.join(folder).join("new.txt"), b"new").expect("seed");
        fixture.local_root.join(folder).join("new.txt")
    }

    fn unlisted_folders(walker: &mut ReconcileWalker) -> Vec<PathBuf> {
        walker
            .take_unlisted_dirs()
            .into_iter()
            .map(|(folder, _)| folder)
            .collect()
    }

    /// A scan in `mode` while the listing of one cloud folder fails.
    /// Each file in that folder would be a transfer or a removal in
    /// some mode, were the folder compared.
    fn a_scan_with_a_cloud_folder_that_cannot_be_listed(mode: SyncMode) {
        let mut fixture = Fixture::new();
        let stuck = fixture.local_root.join("stuck");
        let cloud_stuck = fixture.cloud_root.join("stuck");
        std::fs::create_dir_all(stuck.join("sub")).expect("local folders");
        std::fs::create_dir_all(cloud_stuck.join("sub")).expect("cloud folders");
        let mut synced = Vec::new();
        for (file, on_the_cloud) in [
            (stuck.join("kept.txt"), true),
            (stuck.join("sub").join("deep.txt"), true),
            (stuck.join("gone-in-the-cloud.txt"), false),
        ] {
            std::fs::write(&file, b"synced").expect("seed");
            let relative = file
                .strip_prefix(&fixture.local_root)
                .expect("under the root");
            if on_the_cloud {
                std::fs::write(fixture.cloud_root.join(relative), b"synced").expect("cloud");
            }
            let modified = std::fs::metadata(&file)
                .and_then(|metadata| metadata.modified())
                .ok();
            fixture
                .state_db
                .set_sync_index(&file, "hash", 6, modified, Some(ts(0)), "op", ts(0))
                .expect("index");
            synced.push(file);
        }
        std::fs::write(stuck.join("only-here.txt"), b"here").expect("seed");
        std::fs::write(cloud_stuck.join("only-there.txt"), b"there").expect("seed");
        let elsewhere = folder_with_a_cloud_file(&fixture, "other");
        let failing = FailingListings::around(&mut fixture);
        failing.fail(
            "stuck",
            ProviderError::transient("cannot enumerate remote directory stuck: Permission denied"),
        );

        let mut walker = whole_scope_walker(&fixture);
        walk_to_the_end(&mut fixture, &mut walker, mode);
        assert_eq!(
            unlisted_folders(&mut walker),
            vec![stuck.clone()],
            "{mode:?}"
        );
        let for_the_other_folder = if mode == SyncMode::PushOnly {
            PendingIntentKind::Delete
        } else {
            PendingIntentKind::Download
        };
        assert_eq!(
            fixture.queued_kinds(),
            vec![(elsewhere, for_the_other_folder)],
            "{mode:?}: the other folder is compared, and nothing in the folder set aside"
        );
        for file in &synced {
            assert!(file.is_file(), "{mode:?}: {}", file.display());
            assert!(
                fixture.state_db.sync_index(file).expect("row").is_some(),
                "{mode:?}: the row of {} is forgotten",
                file.display()
            );
        }
        assert!(stuck.join("only-here.txt").is_file(), "{mode:?}");
        assert!(cloud_stuck.join("only-there.txt").is_file(), "{mode:?}");

        // The listing works again: the folder is compared.
        failing.heal("stuck");
        let mut walker = whole_scope_walker(&fixture);
        walk_to_the_end(&mut fixture, &mut walker, mode);
        assert!(unlisted_folders(&mut walker).is_empty(), "{mode:?}");
        assert!(
            fixture
                .queued_kinds()
                .iter()
                .any(|(path, _)| path.starts_with(&stuck)),
            "{mode:?}: the folder syncs again"
        );
    }

    #[test]
    fn a_cloud_folder_that_cannot_be_listed_is_set_aside_in_two_way() {
        a_scan_with_a_cloud_folder_that_cannot_be_listed(SyncMode::TwoWay);
    }

    #[test]
    fn a_cloud_folder_that_cannot_be_listed_is_set_aside_by_a_pull_only_mirror() {
        a_scan_with_a_cloud_folder_that_cannot_be_listed(SyncMode::PullOnly);
    }

    #[test]
    fn a_cloud_folder_that_cannot_be_listed_is_set_aside_by_a_push_only_mirror() {
        a_scan_with_a_cloud_folder_that_cannot_be_listed(SyncMode::PushOnly);
    }

    #[test]
    fn two_network_faults_in_a_row_stop_the_walk_and_it_goes_on_from_there() {
        let mut fixture = Fixture::new();
        let first = folder_with_a_cloud_file(&fixture, "a");
        folder_with_a_cloud_file(&fixture, "b");
        let last = folder_with_a_cloud_file(&fixture, "c");
        let failing = FailingListings::around(&mut fixture);
        failing.fail("a", ProviderError::transient("the cloud is unreachable"));
        failing.fail("b", ProviderError::transient("the cloud is unreachable"));

        let mut walker = whole_scope_walker(&fixture);
        let stop = walk_to_a_stop(&mut fixture, &mut walker, SyncMode::TwoWay);
        assert!(
            matches!(stop, Ok(Some(_))),
            "a second fault in a row is the provider's: {stop:?}"
        );
        assert_eq!(
            unlisted_folders(&mut walker),
            vec![fixture.local_root.join("a")]
        );
        assert!(fixture.queued_kinds().is_empty(), "c is not walked yet");

        // After the stop the count starts again: the walk passes the
        // folder that stopped it at its second visit, and goes on.
        walk_to_the_end(&mut fixture, &mut walker, SyncMode::TwoWay);
        assert_eq!(
            unlisted_folders(&mut walker),
            vec![fixture.local_root.join("b")]
        );
        assert_eq!(
            fixture.queued_kinds(),
            vec![(last, PendingIntentKind::Download)]
        );
        assert!(!first.exists());
    }

    #[test]
    fn faults_of_the_folders_themselves_never_stop_the_walk() {
        let mut fixture = Fixture::new();
        folder_with_a_cloud_file(&fixture, "a");
        folder_with_a_cloud_file(&fixture, "b");
        let last = folder_with_a_cloud_file(&fixture, "c");
        let failing = FailingListings::around(&mut fixture);
        failing.fail(
            "a",
            ProviderError::permanent("Drive denied the operation (403)"),
        );
        failing.fail(
            "b",
            ProviderError::precondition_failed("Drive resource is gone (410)"),
        );

        let mut walker = whole_scope_walker(&fixture);
        walk_to_a_stop(&mut fixture, &mut walker, SyncMode::TwoWay)
            .expect("two neighbours that fail on their own do not stop the walk");
        assert_eq!(
            unlisted_folders(&mut walker),
            vec![fixture.local_root.join("a"), fixture.local_root.join("b")]
        );
        assert_eq!(
            fixture.queued_kinds(),
            vec![(last, PendingIntentKind::Download)]
        );
    }

    #[test]
    fn a_rate_limit_stops_the_walk_at_once_and_it_goes_on_from_there() {
        let mut fixture = Fixture::new();
        let first = folder_with_a_cloud_file(&fixture, "a");
        let failing = FailingListings::around(&mut fixture);
        failing.fail(
            "a",
            ProviderError::rate_limited(
                Some(std::time::Duration::from_secs(30)),
                "Drive rate limit exceeded (429)",
            ),
        );

        let mut walker = whole_scope_walker(&fixture);
        let stop = walk_to_a_stop(&mut fixture, &mut walker, SyncMode::TwoWay);
        assert!(matches!(stop, Ok(Some(_))), "{stop:?}");
        assert!(
            unlisted_folders(&mut walker).is_empty(),
            "nothing is set aside"
        );

        failing.heal("a");
        walk_to_the_end(&mut fixture, &mut walker, SyncMode::TwoWay);
        assert_eq!(
            fixture.queued_kinds(),
            vec![(first, PendingIntentKind::Download)],
            "the folder that the limit stopped is listed again"
        );
    }

    #[test]
    fn a_locked_store_of_secrets_stops_the_walk_at_once_and_it_goes_on_from_there() {
        let mut fixture = Fixture::new();
        let first = folder_with_a_cloud_file(&fixture, "a");
        let last = folder_with_a_cloud_file(&fixture, "b");
        let failing = FailingListings::around(&mut fixture);
        failing.fail(
            "a",
            ProviderError::new(
                ProviderErrorKind::StoreUnavailable,
                "the store of secrets is locked",
            ),
        );

        let mut walker = whole_scope_walker(&fixture);
        let stop = walk_to_a_stop(&mut fixture, &mut walker, SyncMode::TwoWay);
        assert!(
            matches!(&stop, Ok(Some(stop)) if stop.error.kind == ProviderErrorKind::StoreUnavailable),
            "{stop:?}"
        );
        assert!(
            unlisted_folders(&mut walker).is_empty(),
            "nothing is set aside"
        );
        assert!(fixture.queued_kinds().is_empty(), "b is not walked yet");

        failing.heal("a");
        walk_to_the_end(&mut fixture, &mut walker, SyncMode::TwoWay);
        assert_eq!(
            fixture.queued_kinds(),
            vec![
                (first, PendingIntentKind::Download),
                (last, PendingIntentKind::Download)
            ]
        );
    }

    #[test]
    fn the_listings_on_their_way_when_the_walk_stops_are_asked_again_when_it_goes_on() {
        let mut fixture = Fixture::new();
        let folders = ["a", "b", "c", "d", "e"];
        for folder in folders {
            folder_with_a_cloud_file(&fixture, folder);
        }
        let failing = FailingListings::around(&mut fixture);
        failing.fail(
            "a",
            ProviderError::rate_limited(
                Some(std::time::Duration::from_secs(30)),
                "Drive rate limit exceeded (429)",
            ),
        );
        let mode = ProviderCallMode::Threaded { waker: None };
        let mut walker = whole_scope_walker(&fixture);
        walker.set_listings_in_flight(4);
        let step = |walker: &mut ReconcileWalker, fixture: &mut Fixture| {
            walker
                .process(
                    fixture.provider.clone(),
                    &mode,
                    SyncMode::TwoWay,
                    &mut fixture.state_db,
                    8,
                    ts(0),
                    &|| true,
                )
                .expect("walk step")
        };
        // Bounded by iteration count: each loop ends as soon as the
        // threads deliver.
        let mut stopped = false;
        for _ in 0..1_000_000 {
            let done = step(&mut walker, &mut fixture);
            stopped = walker.take_stop().is_some();
            if stopped || done {
                break;
            }
            std::thread::yield_now();
        }
        assert!(stopped, "the walk stops at the rate limit");

        // While the walk waits, the cloud changes in the folders whose
        // listings were on their way when it stopped.
        for folder in &folders[1..] {
            std::fs::write(fixture.cloud_root.join(folder).join("late.txt"), b"late")
                .expect("seed");
        }
        failing.heal("a");
        let mut done = false;
        for _ in 0..1_000_000 {
            done = step(&mut walker, &mut fixture);
            assert!(walker.take_stop().is_none());
            if done {
                break;
            }
            std::thread::yield_now();
        }
        assert!(done);
        let queued = fixture.queued_kinds();
        for folder in &folders[1..] {
            let late = fixture.local_root.join(folder).join("late.txt");
            assert!(
                queued.contains(&(late, PendingIntentKind::Download)),
                "{folder} is listed after the wait: {queued:?}"
            );
        }
    }

    #[test]
    fn a_google_drive_folder_that_cannot_be_listed_is_set_aside_and_a_rate_limit_stops() {
        let mut fixture = Fixture::new();
        for folder in ["a", "b"] {
            std::fs::create_dir_all(fixture.local_root.join(folder)).expect("local folder");
        }
        let script = Arc::new(vapor_providers::http::ScriptedHttpTransport::default());
        let config = vapor_providers::gdrive::GdriveConfig {
            client_id: "client".to_string(),
            client_secret: None,
            profile_id: "default".to_string(),
        };
        let secrets = vapor_platform::InMemorySecretStore::new();
        vapor_platform::SecretStore::set(
            &secrets,
            &config.token_secret_name(),
            &format!(
                r#"{{"accessToken":"ya29.test","refreshToken":"1//rt","expiresAtMs":{}}}"#,
                u64::MAX / 2
            ),
        )
        .expect("the tokens");
        let provider =
            vapor_providers::GoogleDriveProvider::new(config, Arc::new(secrets), script.clone());
        let folder = |id: &str, name: &str| {
            format!(
                r#"{{"id":"{id}","name":"{name}","mimeType":"application/vnd.google-apps.folder","parents":["root-folder"]}}"#
            )
        };
        script.push_response(
            200,
            format!(r#"{{"files":[{}]}}"#, folder("root-folder", "Vapor")),
        );
        Provider::ensure_cloud_root(&provider, "/Vapor").expect("the cloud root");
        fixture.provider = Arc::new(provider);
        // The root holds the two folders. The listing of `a` is refused
        // for good, and the one of `b` meets the rate limit.
        script.push_response(
            200,
            format!(
                r#"{{"files":[{},{}]}}"#,
                folder("a-id", "a"),
                folder("b-id", "b")
            ),
        );
        script.push_response(
            403,
            r#"{"error":{"errors":[{"reason":"insufficientFilePermissions"}]}}"#,
        );
        script.push_response_with_headers(
            429,
            "",
            vec![("Retry-After".to_string(), "30".to_string())],
        );

        let mut walker = whole_scope_walker(&fixture);
        let stop = walk_to_a_stop(&mut fixture, &mut walker, SyncMode::TwoWay);
        let requests: Vec<String> = script
            .recorded_requests()
            .iter()
            .map(|request| format!("{} {}", request.method, request.url))
            .collect();
        assert!(
            matches!(&stop, Ok(Some(stop))
                if matches!(stop.error.kind, ProviderErrorKind::RateLimited { .. })),
            "{stop:?}; requests: {requests:#?}"
        );
        let unlisted = walker.take_unlisted_dirs();
        assert_eq!(unlisted.len(), 1, "{unlisted:?}; requests: {requests:#?}");
        assert_eq!(unlisted[0].0, fixture.local_root.join("a"));
        assert_eq!(unlisted[0].1.kind, ProviderErrorKind::Permanent);
    }

    #[test]
    fn the_folder_that_a_walk_is_about_ends_the_walk_with_its_error() {
        let mut fixture = Fixture::new();
        folder_with_a_cloud_file(&fixture, "a");
        let failing = FailingListings::around(&mut fixture);
        failing.fail("a", ProviderError::transient("the cloud is unreachable"));
        let mut walker =
            ReconcileWalker::new(&fixture.local_root, &fixture.local_root.join("a"), None)
                .with_volumes(fixture.volumes());
        let end = walk_to_a_stop(&mut fixture, &mut walker, SyncMode::TwoWay);
        assert!(matches!(end, Err(WalkError::Provider(_))), "{end:?}");
        assert!(unlisted_folders(&mut walker).is_empty());
        assert!(fixture.queued_kinds().is_empty());
    }

    #[test]
    fn a_cloud_file_with_no_index_row_downloads_whatever_its_age() {
        // Deleted here once, then put back in the cloud by a tool that
        // keeps modification times: the file is old, and it is still a
        // file this device never compared. It comes down.
        let mut fixture = Fixture::new();
        let remote_file = fixture.cloud_root.join("put-back.txt");
        std::fs::write(&remote_file, b"an older copy").expect("seed remote");
        let long_ago = SystemTime::now() - std::time::Duration::from_secs(90 * 24 * 3_600);
        std::fs::File::options()
            .write(true)
            .open(&remote_file)
            .and_then(|file| file.set_modified(long_ago))
            .expect("old mtime");

        fixture.run_walk(SyncMode::TwoWay);
        assert_eq!(
            fixture.queued_kinds(),
            vec![(
                fixture.local_root.join("put-back.txt"),
                PendingIntentKind::Download
            )]
        );
    }

    #[test]
    fn a_local_file_with_no_index_row_uploads_whatever_its_age() {
        // The mirror image: deleted in the cloud once, then restored
        // here from a backup with its old modification time.
        let mut fixture = Fixture::new();
        let local_file = fixture.local_root.join("restored.txt");
        std::fs::write(&local_file, b"restored from a backup").expect("seed local");
        let long_ago = SystemTime::now() - std::time::Duration::from_secs(90 * 24 * 3_600);
        std::fs::File::options()
            .write(true)
            .open(&local_file)
            .and_then(|file| file.set_modified(long_ago))
            .expect("old mtime");

        fixture.run_walk(SyncMode::TwoWay);
        assert_eq!(
            fixture.queued_kinds(),
            vec![(local_file, PendingIntentKind::Upload)]
        );
    }

    #[test]
    fn equal_size_pair_without_an_index_row_is_verified_once() {
        // Two pre-populated roots (or a lost state DB): the walk cannot
        // tell identical from divergent content by size alone, so the
        // pair is routed to the upload planner, which hashes it and
        // records the index row. With the row present and matching, the
        // next walk treats the pair as converged.
        let mut fixture = Fixture::new();
        let local = fixture.local_root.join("same.txt");
        std::fs::write(&local, b"12345").expect("seed");
        std::fs::write(fixture.cloud_root.join("same.txt"), b"12345").expect("seed");

        fixture.run_walk(SyncMode::TwoWay);
        assert_eq!(
            fixture.queued_kinds(),
            vec![(local.clone(), PendingIntentKind::Upload)]
        );

        // The row as the planner records it for identical content: the
        // time of the file here and the time of the cloud copy.
        let mtime = std::fs::symlink_metadata(&local)
            .and_then(|m| m.modified())
            .ok();
        let cloud_mtime = std::fs::symlink_metadata(fixture.cloud_root.join("same.txt"))
            .and_then(|m| m.modified())
            .ok();
        fixture
            .state_db
            .set_sync_index(
                &local,
                "hash-of-12345",
                5,
                mtime,
                cloud_mtime,
                "op-1",
                ts(1),
            )
            .expect("index row");
        fixture.run_walk(SyncMode::TwoWay);
        assert!(fixture.queued_kinds().is_empty());
    }

    /// A provider that only answers `enumerate`, with whatever names
    /// the test hands it, so a listing a real filesystem cloud root
    /// cannot hold (two names differing only by case) can be staged.
    struct ListingProvider {
        entries: Vec<RemoteEntry>,
    }

    impl Provider for ListingProvider {
        fn name(&self) -> &'static str {
            "listing"
        }
        fn capabilities(&self) -> vapor_providers::ProviderCapabilities {
            vapor_providers::inert_stub_provider().capabilities()
        }
        fn ensure_cloud_root(&self, _: &str) -> Result<(), ProviderError> {
            Ok(())
        }
        fn take_cloud_root(
            &self,
            _: &str,
            _identity: Option<&str>,
        ) -> Result<Option<String>, ProviderError> {
            Ok(None)
        }
        fn enumerate(&self, directory: &RemotePath) -> Result<Vec<RemoteEntry>, ProviderError> {
            Ok(self
                .entries
                .iter()
                .filter(|entry| entry.path.parent().as_ref() == Some(directory))
                .cloned()
                .collect())
        }
        /// Of two entries of one name the listing gives the first, and
        /// names the other one, as Google Drive does.
        fn enumerate_with_unsyncable(
            &self,
            directory: &RemotePath,
        ) -> Result<vapor_providers::RemoteListing, ProviderError> {
            let twin = |entry: &RemoteEntry| vapor_providers::RemoteTwin {
                id: entry.id.clone().unwrap_or_default(),
                folder: entry.kind == RemoteEntryKind::Directory,
                size_bytes: entry.size_bytes,
                modified_at: entry.modified_at,
                content_hash: entry.content_hash.clone(),
            };
            let mut listing = vapor_providers::RemoteListing::default();
            for entry in self.enumerate(directory)? {
                let shown = listing
                    .entries
                    .iter()
                    .find(|shown| shown.path == entry.path);
                match shown {
                    None => listing.entries.push(entry),
                    Some(shown) => listing.twins.push(vapor_providers::RemoteTwins {
                        name: entry.path.file_name().expect("name").to_string(),
                        objects: vec![twin(shown), twin(&entry)],
                    }),
                }
            }
            Ok(listing)
        }
        fn stat(&self, _: &RemotePath) -> Result<Option<RemoteEntry>, ProviderError> {
            Ok(None)
        }
        fn content_hash(&self, _: &RemotePath) -> Result<String, ProviderError> {
            Err(ProviderError::not_found("listing provider has no content"))
        }
        fn begin_upload(
            &self,
            _: vapor_providers::UploadRequest,
        ) -> Result<Box<dyn vapor_providers::TransferSession>, ProviderError> {
            Err(ProviderError::not_found("listing provider cannot upload"))
        }
        fn begin_download(
            &self,
            _: vapor_providers::DownloadRequest,
        ) -> Result<Box<dyn vapor_providers::TransferSession>, ProviderError> {
            Err(ProviderError::not_found("listing provider cannot download"))
        }
        fn delete(
            &self,
            _: &RemotePath,
            _: &str,
            _seen: Option<&vapor_providers::RemoteEntry>,
        ) -> Result<vapor_providers::DeleteOutcome, ProviderError> {
            Ok(vapor_providers::DeleteOutcome::Removed)
        }
        fn poll_changes(
            &self,
            _: Option<&str>,
            _: usize,
        ) -> Result<vapor_providers::ChangesPoll, ProviderError> {
            Err(ProviderError::not_found("listing provider has no feed"))
        }
    }

    /// A cloud whose root holds six folders. The listing of a folder
    /// under the root waits until the test lets it go, so the test sees
    /// how many listings the walk has in flight.
    #[derive(Default)]
    struct GatedListings {
        started: std::sync::atomic::AtomicUsize,
        waiting: std::sync::atomic::AtomicUsize,
        open: std::sync::Mutex<bool>,
        opened: std::sync::Condvar,
    }

    impl Provider for GatedListings {
        fn name(&self) -> &'static str {
            "gated"
        }
        fn capabilities(&self) -> vapor_providers::ProviderCapabilities {
            vapor_providers::inert_stub_provider().capabilities()
        }
        fn ensure_cloud_root(&self, _: &str) -> Result<(), ProviderError> {
            Ok(())
        }
        fn take_cloud_root(
            &self,
            _: &str,
            _identity: Option<&str>,
        ) -> Result<Option<String>, ProviderError> {
            Ok(None)
        }
        fn enumerate(&self, directory: &RemotePath) -> Result<Vec<RemoteEntry>, ProviderError> {
            use std::sync::atomic::Ordering;
            self.started.fetch_add(1, Ordering::SeqCst);
            if directory.is_root() {
                return Ok((0..6)
                    .map(|index| RemoteEntry {
                        kind: RemoteEntryKind::Directory,
                        ..remote_file(&format!("d{index}"), 0)
                    })
                    .collect());
            }
            self.waiting.fetch_add(1, Ordering::SeqCst);
            let mut open = self.open.lock().expect("gate");
            while !*open {
                open = self.opened.wait(open).expect("gate");
            }
            Ok(Vec::new())
        }
        fn stat(&self, _: &RemotePath) -> Result<Option<RemoteEntry>, ProviderError> {
            Ok(None)
        }
        fn content_hash(&self, _: &RemotePath) -> Result<String, ProviderError> {
            Err(ProviderError::not_found("gated provider has no content"))
        }
        fn begin_upload(
            &self,
            _: vapor_providers::UploadRequest,
        ) -> Result<Box<dyn vapor_providers::TransferSession>, ProviderError> {
            Err(ProviderError::not_found("gated provider cannot upload"))
        }
        fn begin_download(
            &self,
            _: vapor_providers::DownloadRequest,
        ) -> Result<Box<dyn vapor_providers::TransferSession>, ProviderError> {
            Err(ProviderError::not_found("gated provider cannot download"))
        }
        fn delete(
            &self,
            _: &RemotePath,
            _: &str,
            _seen: Option<&vapor_providers::RemoteEntry>,
        ) -> Result<vapor_providers::DeleteOutcome, ProviderError> {
            Ok(vapor_providers::DeleteOutcome::Removed)
        }
        fn poll_changes(
            &self,
            _: Option<&str>,
            _: usize,
        ) -> Result<vapor_providers::ChangesPoll, ProviderError> {
            Err(ProviderError::not_found("gated provider has no feed"))
        }
    }

    #[test]
    fn the_walk_asks_for_the_listings_of_the_next_folders_while_it_waits_for_one() {
        use std::sync::atomic::Ordering;
        let mut fixture = Fixture::new();
        for index in 0..6 {
            let folder = fixture.local_root.join(format!("d{index}"));
            std::fs::create_dir_all(&folder).expect("folder");
            std::fs::write(folder.join("f.txt"), b"local only").expect("seed");
        }
        let gated = Arc::new(GatedListings::default());
        let provider: Arc<dyn Provider> = gated.clone();
        let mode = ProviderCallMode::Threaded { waker: None };
        let mut walker = ReconcileWalker::new(&fixture.local_root, &fixture.local_root, None);
        walker.set_listings_in_flight(4);
        let step = |walker: &mut ReconcileWalker, fixture: &mut Fixture| {
            walker
                .process(
                    provider.clone(),
                    &mode,
                    SyncMode::TwoWay,
                    &mut fixture.state_db,
                    8,
                    ts(0),
                    &|| true,
                )
                .expect("walk step")
        };

        // The root is compared, and the walk waits for its first
        // folder. Four listings are on their way, and no fifth one.
        crate::test_wait::until("four listings at the gate", || {
            assert!(!step(&mut walker, &mut fixture));
            gated.waiting.load(Ordering::SeqCst) == 4
        });
        assert!(walker.waits_for_a_listing());
        for _ in 0..3 {
            assert!(!step(&mut walker, &mut fixture));
        }
        assert_eq!(
            gated.started.load(Ordering::SeqCst),
            5,
            "the root and four folders"
        );

        // The listings land: every folder is compared, in the order of
        // the walk, as a walk that asks for one listing at a time does.
        *gated.open.lock().expect("gate") = true;
        gated.opened.notify_all();
        crate::test_wait::until("the end of the walk", || step(&mut walker, &mut fixture));
        assert!(!walker.waits_for_a_listing());
        assert_eq!(walker.stats().directories_compared, 7);
        assert_eq!(gated.started.load(Ordering::SeqCst), 7);
        let root = fixture.local_root.clone();
        assert_eq!(
            fixture.queued_kinds(),
            (0..6)
                .map(|index| (
                    root.join(format!("d{index}")).join("f.txt"),
                    PendingIntentKind::Upload
                ))
                .collect::<Vec<_>>()
        );
    }

    /// A walk whose steps a test makes one by one, against a cloud with ids.
    struct SteppedWalk {
        fixture: Fixture,
        walker: ReconcileWalker,
        provider: Arc<ListingProvider>,
    }

    impl SteppedWalk {
        /// `listed` is what the cloud shows at each path, and the ids are the paths.
        /// Each of them is on this device too, with its row.
        fn new(listed: &[(&str, RemoteEntryKind)]) -> Self {
            let mut fixture = Fixture::new();
            let mut entries = Vec::new();
            for (path, kind) in listed {
                let here = fixture.local_root.join(path);
                let state_db = &mut fixture.state_db;
                if *kind == RemoteEntryKind::Directory {
                    std::fs::create_dir_all(&here).expect("a folder");
                    (state_db.record_synced_folder(&here, path, ts(0))).expect("its row");
                } else {
                    std::fs::write(&here, b"text").expect("a file");
                    let modified = std::fs::metadata(&here).and_then(|file| file.modified());
                    let modified = Some(modified.expect("its time"));
                    (state_db.set_sync_index(&here, "hash", 4, modified, None, "op-1", ts(0)))
                        .and_then(|()| state_db.set_sync_index_remote_id(&here, path))
                        .expect("its row");
                }
                entries.push(Self::entry(path, *kind, path));
            }
            let walker = ReconcileWalker::new(&fixture.local_root, &fixture.local_root, None);
            Self {
                fixture,
                walker,
                provider: Arc::new(ListingProvider { entries }),
            }
        }

        fn entry(path: &str, kind: RemoteEntryKind, id: &str) -> RemoteEntry {
            RemoteEntry {
                path: RemotePath::new(path).expect("a path"),
                ..remote_entry_with_id("x", kind, 4, id)
            }
        }

        /// Compares one folder, and asks for the list of the next one.
        fn step(&mut self) -> bool {
            self.walk(&|| false)
        }

        fn walk(&mut self, goes_on: &dyn Fn() -> bool) -> bool {
            let (provider, mode) = (self.provider.clone(), ProviderCallMode::Inline);
            let state_db = &mut self.fixture.state_db;
            let two_way = SyncMode::TwoWay;
            (self.walker)
                .process(provider, &mode, two_way, state_db, 8, ts(1), goes_on)
                .expect("a step of the walk")
        }

        /// Another device gave the entry at `old` the name `new`, and this device
        /// follows it.
        fn follows(&mut self, old: &str, new: &str) {
            let root = &self.fixture.local_root;
            let (old, new) = (root.join(old), root.join(new));
            std::fs::rename(&old, &new).expect("this device follows");
            let state_db = &mut self.fixture.state_db;
            match new.is_dir() {
                true => state_db.rekey_sync_index_under(&old, &new),
                false => state_db.rekey_sync_index(&old, &new),
            }
            .expect("the rows follow");
        }

        fn names_in(&self, folder: &str) -> Vec<String> {
            let folder = std::fs::read_dir(self.fixture.local_root.join(folder));
            let names = folder.expect("a folder").flatten();
            let mut names: Vec<_> = names
                .map(|entry| entry.file_name().to_string_lossy().into_owned())
                .collect();
            names.sort();
            names
        }
    }

    /// The walk has the list of a folder and did not compare it yet. Another device gave
    /// an entry of the folder another name, and this device follows it in between. The
    /// list shows the old name, and the entry keeps the new one. So it does when another
    /// entry took the old name and left it too.
    #[test]
    fn a_list_from_before_a_rename_that_this_device_followed_does_not_take_it_back() {
        for kind in [RemoteEntryKind::Directory, RemoteEntryKind::File] {
            for another_one in [false, true] {
                let folder = ("docs", RemoteEntryKind::Directory);
                let mut walk = SteppedWalk::new(&[folder, ("docs/old", kind)]);
                assert!(!walk.step(), "the root alone");
                walk.follows("docs/old", "docs/new");
                let mut wanted = vec!["new"];
                if another_one {
                    let next = walk.fixture.local_root.join("docs/old");
                    match kind {
                        RemoteEntryKind::Directory => std::fs::create_dir(&next),
                        RemoteEntryKind::File => std::fs::write(&next, b"text"),
                    }
                    .expect("another entry");
                    walk.follows("docs/old", "docs/newer");
                    wanted.push("newer");
                }
                while !walk.walk(&|| true) {}
                assert_eq!(walk.names_in("docs"), wanted, "{kind:?}");
            }
        }
    }

    /// This device gave a folder another name, and the walk asks for the list of the new
    /// place before the rename is in the cloud. That list is empty. It says nothing about
    /// the files that are there now, and the folder is walked again.
    #[test]
    fn a_list_of_the_new_place_from_before_the_move_removes_nothing() {
        let folder = ("src", RemoteEntryKind::Directory);
        let mut walk = SteppedWalk::new(&[folder, ("src/a.txt", RemoteEntryKind::File)]);
        let new = walk.fixture.local_root.join("source");
        walk.walker = ReconcileWalker::new(&walk.fixture.local_root, &new, None);
        let provider: Arc<dyn Provider> = walk.provider.clone();
        (walk.walker).request_listings(&provider, &ProviderCallMode::Inline, ts(1));
        walk.follows("src", "source");
        while !walk.step() {}
        let again = [(new, PendingIntentKind::ReconcileSubtree)];
        assert_eq!(walk.fixture.queued_kinds(), again);
    }

    #[test]
    fn a_listing_on_its_way_counts_for_a_change_only_when_it_was_asked_for_after_the_page() {
        use std::sync::atomic::Ordering;
        let mut fixture = Fixture::new();
        for index in 0..6 {
            std::fs::create_dir_all(fixture.local_root.join(format!("d{index}"))).expect("folder");
        }
        let gated = Arc::new(GatedListings::default());
        let provider: Arc<dyn Provider> = gated.clone();
        let mode = ProviderCallMode::Threaded { waker: None };
        let mut walker = ReconcileWalker::new(&fixture.local_root, &fixture.local_root, None);
        walker.set_listings_in_flight(4);
        let step = |walker: &mut ReconcileWalker, fixture: &mut Fixture| {
            walker
                .process(
                    provider.clone(),
                    &mode,
                    SyncMode::TwoWay,
                    &mut fixture.state_db,
                    8,
                    ts(0),
                    &|| true,
                )
                .expect("walk step")
        };
        let page_before = crate::provider_jobs::order_ticket();
        crate::test_wait::until("four listings at the gate", || {
            assert!(!step(&mut walker, &mut fixture));
            gated.waiting.load(Ordering::SeqCst) == 4
        });
        let page_after = crate::provider_jobs::order_ticket();

        // The listing of `d0` is on its way. It reads the cloud after a
        // page that landed before it was asked for, and can read it
        // before the change of a page that landed after.
        let inside = fixture.local_root.join("d0/new");
        assert!(walker.will_list(&inside, page_before));
        assert!(!walker.will_list(&inside, page_after));
        // The walk has still to ask for the listing of `d5`.
        assert!(walker.will_list(&fixture.local_root.join("d5/new"), page_after));

        *gated.open.lock().expect("gate") = true;
        gated.opened.notify_all();
        crate::test_wait::until("the end of the walk", || step(&mut walker, &mut fixture));
    }

    fn remote_file(name: &str, size: u64) -> RemoteEntry {
        RemoteEntry {
            path: RemotePath::root().join(name).expect("name"),
            kind: RemoteEntryKind::File,
            size_bytes: size,
            modified_at: ts(0),
            content_hash: None,
            op_id: None,
            id: None,
            tag_is_of_a_move: false,
        }
    }

    /// An entry of a cloud that has ids, as a listing gives it.
    fn remote_entry_with_id(name: &str, kind: RemoteEntryKind, size: u64, id: &str) -> RemoteEntry {
        RemoteEntry {
            kind,
            id: Some(id.to_string()),
            ..remote_file(name, size)
        }
    }

    /// Walks the root against `entries`, with the tick loop's budget.
    fn walk_listing(
        fixture: &mut Fixture,
        entries: Vec<RemoteEntry>,
        mode: SyncMode,
    ) -> ReconcileWalker {
        walk_listing_under_rules(fixture, entries, mode, &[])
    }

    fn walk_listing_under_rules(
        fixture: &mut Fixture,
        entries: Vec<RemoteEntry>,
        mode: SyncMode,
        rules: &[&str],
    ) -> ReconcileWalker {
        let provider: Arc<dyn Provider> = Arc::new(ListingProvider { entries });
        let filter = (!rules.is_empty()).then(|| {
            Arc::new(SharedEventPathFilter::with_ignore_files_read(
                &fixture.local_root,
                crate::path_filter::EventPathFilterOptions {
                    post_user_rules: rules.iter().map(|rule| rule.to_string()).collect(),
                    ..Default::default()
                },
            ))
        });
        let mut walker = ReconcileWalker::new(&fixture.local_root, &fixture.local_root, filter);
        for _ in 0..64 {
            if walker
                .process(
                    provider.clone(),
                    &ProviderCallMode::Inline,
                    mode,
                    &mut fixture.state_db,
                    8,
                    ts(0),
                    &|| true,
                )
                .expect("walk step")
            {
                break;
            }
        }
        walker
    }

    /// A local file with its index row, as a sync left it: the row
    /// holds what the cloud object looks like in these listings.
    fn seed_synced(fixture: &mut Fixture, name: &str, body: &[u8], id: Option<&str>) -> PathBuf {
        let path = fixture.local_root.join(name);
        std::fs::create_dir_all(path.parent().expect("parent")).expect("folders");
        std::fs::write(&path, body).expect("seed");
        let modified = std::fs::metadata(&path)
            .and_then(|metadata| metadata.modified())
            .ok();
        fixture
            .state_db
            .set_sync_index(
                &path,
                "hash",
                body.len() as u64,
                modified,
                Some(ts(0)),
                "op",
                ts(0) - std::time::Duration::from_secs(60),
            )
            .expect("index");
        if let Some(id) = id {
            fixture
                .state_db
                .set_sync_index_remote_id(&path, id)
                .expect("the id of the row");
        }
        path
    }

    #[test]
    fn the_walk_records_the_id_of_each_entry_that_both_sides_hold() {
        let mut fixture = Fixture::new();
        let file = seed_synced(&mut fixture, "report.txt", b"12345", None);
        let folder = fixture.local_root.join("Photos");
        std::fs::create_dir(&folder).expect("folder");

        walk_listing(
            &mut fixture,
            vec![
                remote_entry_with_id("report.txt", RemoteEntryKind::File, 5, "id-report"),
                remote_entry_with_id("Photos", RemoteEntryKind::Directory, 0, "id-photos"),
                // An entry that is in the cloud only is no synced
                // entry yet: its id waits for the transfer.
                remote_entry_with_id("new.txt", RemoteEntryKind::File, 3, "id-new"),
            ],
            SyncMode::TwoWay,
        );

        assert_eq!(
            fixture
                .state_db
                .sync_index(&file)
                .expect("read")
                .expect("row")
                .remote_id
                .as_deref(),
            Some("id-report")
        );
        assert_eq!(
            fixture
                .state_db
                .synced_folder_id(&folder)
                .expect("read")
                .as_deref(),
            Some("id-photos")
        );
        assert_eq!(
            fixture.state_db.path_of_remote_id("id-new").expect("read"),
            None
        );
        assert_eq!(
            fixture.queued_kinds(),
            vec![(
                fixture.local_root.join("new.txt"),
                PendingIntentKind::Download
            )]
        );
    }

    #[test]
    fn the_walk_renames_an_entry_whose_id_the_index_holds_under_another_path() {
        let mut fixture = Fixture::new();
        let old_file = seed_synced(&mut fixture, "report.txt", b"12345", Some("id-report"));
        seed_synced(&mut fixture, "Photos/a.jpg", b"123", Some("id-a"));
        let root = fixture.local_root.clone();
        fixture
            .state_db
            .record_synced_folder(&root.join("Photos"), "id-photos", ts(0))
            .expect("folder row");
        // A file that an ignore rule would hide travels with its folder.
        std::fs::write(root.join("Photos/.DS_Store"), b"a view").expect("ignored file");

        // The cloud holds the same two objects under other names. No
        // feed said so: the listing shows it.
        let mut walker = walk_listing(
            &mut fixture,
            vec![
                remote_entry_with_id("final.txt", RemoteEntryKind::File, 5, "id-report"),
                remote_entry_with_id("Pictures", RemoteEntryKind::Directory, 0, "id-photos"),
            ],
            SyncMode::TwoWay,
        );

        assert!(!old_file.exists() && !root.join("Photos").exists());
        assert_eq!(
            std::fs::read(root.join("final.txt")).expect("renamed"),
            b"12345"
        );
        assert!(root.join("Pictures/.DS_Store").exists());
        let mut renamed = walker.take_renamed();
        renamed.sort();
        assert_eq!(
            renamed,
            vec![
                (root.join("Photos"), root.join("Pictures"), true),
                (root.join("report.txt"), root.join("final.txt"), false),
            ]
        );
        assert!(
            fixture
                .state_db
                .sync_index(&root.join("Pictures/a.jpg"))
                .expect("read")
                .is_some()
        );
        // The file is as its row says: nothing to send or to fetch.
        // The listing of this test has nothing under `Pictures`, so
        // that folder is not judged here.
        assert!(
            !fixture
                .queued_kinds()
                .iter()
                .any(|(path, _)| path == &root.join("final.txt") || path == &old_file),
            "the renamed file is compared as a synced pair"
        );
    }

    #[test]
    fn the_walk_leaves_out_the_names_that_are_owed_a_move_in_the_cloud() {
        let mut fixture = Fixture::new();
        let root = fixture.local_root.clone();
        // Both sides renamed `Photos`: this device to `Pics`, the cloud
        // to `Pictures`. The index rows are still under `Photos`, and
        // the move of the cloud object to `Pics` is owed.
        seed_synced(&mut fixture, "Photos/a.jpg", b"123", Some("id-a"));
        std::fs::rename(root.join("Photos"), root.join("Pics")).expect("local rename");
        fixture
            .state_db
            .record_name_carry(
                &crate::state_db::NameCarry {
                    new: root.join("Pics"),
                    rows_at: root.join("Photos"),
                    cloud_at: root.join("Pictures"),
                },
                ts(0),
            )
            .expect("carry");

        let mut walker = walk_listing(
            &mut fixture,
            vec![remote_entry_with_id(
                "Pictures",
                RemoteEntryKind::Directory,
                0,
                "id-photos",
            )],
            SyncMode::TwoWay,
        );
        assert_eq!(
            walker.take_entries_left_out(),
            vec![
                root.join("Pics"),
                root.join("Pictures"),
                root.join("Photos")
            ],
            "nothing under the three names is looked at"
        );

        // Compared now, `Pics` would upload as a new folder, `Pictures`
        // would download as another one, and the rows of `Photos`
        // would be forgotten as rows of a name that left both sides.
        assert_eq!(
            fixture.queued_kinds(),
            vec![(root.join("Pics"), PendingIntentKind::Rename)],
            "only the intent that makes the move is queued"
        );
        assert!(
            fixture
                .state_db
                .sync_index(&root.join("Photos/a.jpg"))
                .expect("read")
                .is_some(),
            "the rows wait for the move"
        );
    }

    #[test]
    fn the_walk_that_finds_a_move_owed_to_the_cloud_leaves_out_both_names() {
        let mut fixture = Fixture::new();
        let root = fixture.local_root.clone();
        // The cloud renamed `Photos` to `Pictures`. In push-only the
        // name of this device stays, and the cloud object is owed a
        // move back to it.
        seed_synced(&mut fixture, "Photos/a.jpg", b"123", Some("id-a"));
        fixture
            .state_db
            .record_synced_folder(&root.join("Photos"), "id-photos", ts(0))
            .expect("folder");

        let mut walker = walk_listing(
            &mut fixture,
            vec![remote_entry_with_id(
                "Pictures",
                RemoteEntryKind::Directory,
                0,
                "id-photos",
            )],
            SyncMode::PushOnly,
        );
        assert_eq!(
            walker.take_entries_left_out(),
            vec![root.join("Pictures"), root.join("Photos")],
            "nothing under the two names is looked at"
        );
    }

    #[test]
    fn a_cloud_name_that_this_device_holds_with_other_capitals_is_compared_at_once() {
        // The cloud renamed the synced folder `Photos` to `Pictures`.
        // This device removed it and made a new folder `pictures`. Where
        // the volume folds names, the two are one name: the walk settles
        // their spellings now and holds nothing for a second look.
        for mode in [SyncMode::TwoWay, SyncMode::PushOnly] {
            let mut fixture = Fixture::new();
            let root = fixture.local_root.clone();
            if !crate::name_collision::folds_case_at(&root) {
                return;
            }
            seed_synced(&mut fixture, "Photos/a.jpg", b"123", Some("id-a"));
            fixture
                .state_db
                .record_synced_folder(&root.join("Photos"), "id-photos", ts(0))
                .expect("folder row");
            std::fs::remove_dir_all(root.join("Photos")).expect("removed here");
            std::fs::create_dir(root.join("pictures")).expect("new folder");
            std::fs::write(root.join("pictures/new.txt"), b"new").expect("new file");

            let mut walker = walk_listing(
                &mut fixture,
                vec![remote_entry_with_id(
                    "Pictures",
                    RemoteEntryKind::Directory,
                    0,
                    "id-photos",
                )],
                mode,
            );

            assert!(walker.take_name_collisions().is_empty(), "{mode:?}");
        }
    }

    #[test]
    fn the_rows_of_a_held_entry_keep_their_place_when_the_walk_is_near_its_bound() {
        let mut fixture = Fixture::new();
        let root = fixture.local_root.clone();
        let earlier = ts(0) - std::time::Duration::from_secs(60);
        seed_synced(&mut fixture, "Photos/a.jpg", b"123", Some("id-a"));
        fixture
            .state_db
            .record_synced_folder(&root.join("Photos"), "id-photos", earlier)
            .expect("folder row");
        // A file that left both sides, with an id, under a name that the
        // walk meets before `Photos`.
        seed_synced(&mut fixture, "Old.txt", b"old", Some("id-old"));
        std::fs::remove_file(root.join("Old.txt")).expect("removed here");
        // This device moved the folder into a new one, and the cloud
        // renamed it.
        std::fs::create_dir(root.join("Albums")).expect("folder");
        std::fs::rename(root.join("Photos"), root.join("Albums/Pics")).expect("moved here");
        let provider: Arc<dyn Provider> = Arc::new(ListingProvider {
            entries: vec![remote_entry_with_id(
                "Pictures",
                RemoteEntryKind::Directory,
                0,
                "id-photos",
            )],
        });
        let mut walker = ReconcileWalker::new(&root, &root, None);
        // Names that the walk holds from folders that it compared
        // before: two places are left.
        walker.held_forgets = (0..vapor_shared::constants::engine::RECONCILE_HELD_NAMES - 2)
            .map(|index| NameThatLeft {
                path: root.join(format!("gone{index:04}")),
                listed_at: ts(0),
                a_file_had_the_name: false,
            })
            .collect();
        for _ in 0..64 {
            if walker
                .process(
                    provider.clone(),
                    &ProviderCallMode::Inline,
                    SyncMode::TwoWay,
                    &mut fixture.state_db,
                    8,
                    ts(0),
                    &|| true,
                )
                .expect("walk step")
            {
                break;
            }
        }

        assert_eq!(
            fixture.state_db.name_carries().expect("read"),
            vec![crate::state_db::NameCarry {
                new: root.join("Albums/Pics"),
                rows_at: root.join("Photos"),
                cloud_at: root.join("Pictures"),
            }],
            "the second look pairs the cloud folder with the folder of this device"
        );
    }

    #[test]
    fn the_rows_of_a_held_entry_stay_when_the_folder_above_them_left_both_sides_near_the_bound() {
        let mut fixture = Fixture::new();
        let root = fixture.local_root.clone();
        let earlier = ts(0) - std::time::Duration::from_secs(60);
        seed_synced(&mut fixture, "Archive/Photos/a.jpg", b"123", Some("id-a"));
        fixture
            .state_db
            .record_synced_folder(&root.join("Archive/Photos"), "id-photos", earlier)
            .expect("folder row");
        // This device moved the folder out of `Archive` into a new one,
        // and the cloud moved it to the root under another name. Both
        // removed `Archive`.
        std::fs::create_dir(root.join("Albums")).expect("folder");
        std::fs::rename(root.join("Archive/Photos"), root.join("Albums/Pics")).expect("moved here");
        vapor_platform::fs_ops::remove_empty_folder(&root.join("Archive")).expect("removed here");
        let provider: Arc<dyn Provider> = Arc::new(ListingProvider {
            entries: vec![remote_entry_with_id(
                "Pictures",
                RemoteEntryKind::Directory,
                0,
                "id-photos",
            )],
        });
        let mut walker = ReconcileWalker::new(&root, &root, None);
        // Names that the walk holds from folders that it compared
        // before: two places are left, for the cloud entry and its rows.
        walker.held_forgets = (0..vapor_shared::constants::engine::RECONCILE_HELD_NAMES - 2)
            .map(|index| NameThatLeft {
                path: root.join(format!("gone{index:04}")),
                listed_at: ts(0),
                a_file_had_the_name: false,
            })
            .collect();
        for _ in 0..64 {
            if walker
                .process(
                    provider.clone(),
                    &ProviderCallMode::Inline,
                    SyncMode::TwoWay,
                    &mut fixture.state_db,
                    8,
                    ts(0),
                    &|| true,
                )
                .expect("walk step")
            {
                break;
            }
        }

        assert_eq!(
            fixture.state_db.name_carries().expect("read"),
            vec![crate::state_db::NameCarry {
                new: root.join("Albums/Pics"),
                rows_at: root.join("Archive/Photos"),
                cloud_at: root.join("Pictures"),
            }],
            "the second look pairs the cloud folder with the folder of this device"
        );
    }

    #[test]
    fn the_rows_of_a_held_entry_stay_when_a_file_took_the_name_of_the_folder_above_them() {
        let mut fixture = Fixture::new();
        let root = fixture.local_root.clone();
        let earlier = ts(0) - std::time::Duration::from_secs(60);
        seed_synced(&mut fixture, "Archive/Photos/a.jpg", b"123", Some("id-a"));
        fixture
            .state_db
            .record_synced_folder(&root.join("Archive/Photos"), "id-photos", earlier)
            .expect("folder row");
        // This device moved the folder out of `Archive` into a new one,
        // and put a file in the place of `Archive`. The cloud moved the
        // folder to the root under another name, and removed `Archive`.
        std::fs::create_dir(root.join("Albums")).expect("folder");
        std::fs::rename(root.join("Archive/Photos"), root.join("Albums/Pics")).expect("moved here");
        vapor_platform::fs_ops::remove_empty_folder(&root.join("Archive")).expect("removed here");
        std::fs::write(root.join("Archive"), b"a file now").expect("a file in its place");

        walk_listing(
            &mut fixture,
            vec![remote_entry_with_id(
                "Pictures",
                RemoteEntryKind::Directory,
                0,
                "id-photos",
            )],
            SyncMode::TwoWay,
        );

        assert_eq!(
            fixture.state_db.name_carries().expect("read"),
            vec![crate::state_db::NameCarry {
                new: root.join("Albums/Pics"),
                rows_at: root.join("Archive/Photos"),
                cloud_at: root.join("Pictures"),
            }],
            "the second look pairs the cloud folder with the folder of this device"
        );
    }

    /// The other order: the local file is about to get the name of a conflict copy, and its
    /// upload waits under that name. The colliding cloud file of the same millisecond comes
    /// down under another one.
    #[test]
    fn a_colliding_cloud_file_gets_no_name_that_a_local_file_is_about_to_get() {
        let mut fixture = Fixture::new();
        let here = fixture.local_root.join("Readme.md");
        std::fs::write(&here, b"upper").expect("seed");
        if std::fs::symlink_metadata(fixture.local_root.join("readme.md")).is_err() {
            // This disk holds both names, so nothing collides.
            return;
        }
        let about_to_get =
            crate::conflict::conflict_copy_path(&here, "dev", 1_750_000_000_000, |_| false);
        fixture
            .state_db
            .enqueue_intent(&about_to_get, PendingIntentKind::Upload, ts(0))
            .expect("the upload of the copy");
        let provider: Arc<dyn Provider> = Arc::new(ListingProvider {
            entries: vec![remote_file("Readme.md", 5), remote_file("readme.md", 5)],
        });
        let mut walker = ReconcileWalker::new(&fixture.local_root, &fixture.local_root, None)
            .with_device_id("dev");
        let is_done = (0..64).any(|_| {
            let step = walker.process(
                provider.clone(),
                &ProviderCallMode::Inline,
                SyncMode::TwoWay,
                &mut fixture.state_db,
                8,
                ts(0),
                &|| true,
            );
            step.expect("walk step")
        });
        assert!(is_done);
        let (copy, _) = (fixture.state_db.name_alias("readme.md"))
            .expect("query")
            .expect("the alias is recorded");
        let key = |path: &Path| crate::name_collision::widest_fold(&path.to_string_lossy());
        assert_ne!(key(&copy), key(&about_to_get));
    }

    #[test]
    fn a_remote_name_aliasing_a_local_file_materializes_as_an_aliased_conflict_copy() {
        // The cloud holds Readme.md and readme.md; a case-insensitive
        // local root can hold one. The second name must not download
        // onto the first one's file (that rewrote the cloud object it
        // came from); it comes down under a conflict-copy name that is
        // aliased to its own cloud object from then on.
        let mut fixture = Fixture::new();
        std::fs::write(fixture.local_root.join("Readme.md"), b"upper").expect("seed");
        let aliases_locally =
            std::fs::symlink_metadata(fixture.local_root.join("readme.md")).is_ok();
        let provider: Arc<dyn Provider> = Arc::new(ListingProvider {
            entries: vec![remote_file("Readme.md", 5), remote_file("readme.md", 5)],
        });

        let mut walker = ReconcileWalker::new(&fixture.local_root, &fixture.local_root, None)
            .with_device_id("dev");
        let mut done = false;
        for _ in 0..64 {
            done = walker
                .process(
                    provider.clone(),
                    &ProviderCallMode::Inline,
                    SyncMode::TwoWay,
                    &mut fixture.state_db,
                    8,
                    ts(0),
                    &|| true,
                )
                .expect("walk step");
            if done {
                break;
            }
        }
        assert!(done);
        let queued = fixture.queued_kinds();
        // Readme.md itself has no index row, so it is verified once.
        let verify = (
            fixture.local_root.join("Readme.md"),
            PendingIntentKind::Upload,
        );
        if aliases_locally {
            assert_eq!(queued.len(), 2, "{queued:?}");
            assert_eq!(queued[0], verify);
            let (copy, kind) = &queued[1];
            assert_eq!(*kind, PendingIntentKind::Download);
            let copy_name = copy.file_name().unwrap().to_string_lossy().into_owned();
            assert!(
                copy_name.starts_with("readme~conflict-dev-") && copy_name.ends_with(".md"),
                "the colliding name comes down as a conflict copy: {copy_name}"
            );
            let (alias_local, _) = fixture
                .state_db
                .name_alias("readme.md")
                .expect("query")
                .expect("the alias is recorded");
            assert_eq!(&alias_local, copy);
            assert_eq!(
                fixture
                    .state_db
                    .alias_remote_for_local(copy)
                    .expect("query")
                    .as_deref(),
                Some("readme.md")
            );
            let intent = fixture
                .state_db
                .list_queue_intents(4)
                .expect("queue")
                .into_iter()
                .find(|intent| intent.kind == PendingIntentKind::Download)
                .expect("download");
            assert_eq!(
                intent.remote_path.as_deref(),
                Some("readme.md"),
                "the download names the cloud object it comes from"
            );
            assert_eq!(
                walker.take_name_collisions(),
                vec![(fixture.local_root.join("readme.md"), copy.clone())]
            );
        } else {
            // Case-sensitive local root: both names can coexist and the
            // second one downloads like any remote-only file.
            assert_eq!(
                queued,
                vec![
                    verify,
                    (
                        fixture.local_root.join("readme.md"),
                        PendingIntentKind::Download
                    )
                ]
            );
            assert!(walker.take_name_collisions().is_empty());
        }
    }

    #[test]
    fn an_aliased_copy_pairs_with_its_own_cloud_object_on_later_walks() {
        let mut fixture = Fixture::new();
        std::fs::write(fixture.local_root.join("Readme.md"), b"upper").expect("seed");
        let copy = fixture.local_root.join("readme~conflict-dev-1.md");
        std::fs::write(&copy, b"lower").expect("copy");
        // Both files are synced: Readme.md with its mirror, the copy
        // with the aliased readme.md.
        for (path, op) in [
            (fixture.local_root.join("Readme.md"), "op-a"),
            (copy.clone(), "op-b"),
        ] {
            let mtime = std::fs::symlink_metadata(&path)
                .and_then(|m| m.modified())
                .ok();
            fixture
                .state_db
                .set_sync_index(&path, "hash", 5, mtime, Some(ts(0)), op, ts(1))
                .expect("index");
        }
        fixture
            .state_db
            .record_name_alias("readme.md", &copy, "hash", ts(1))
            .expect("alias");
        let provider: Arc<dyn Provider> = Arc::new(ListingProvider {
            entries: vec![remote_file("Readme.md", 5), remote_file("readme.md", 5)],
        });
        let mut walker = ReconcileWalker::new(&fixture.local_root, &fixture.local_root, None)
            .with_device_id("dev");
        let mut done = false;
        for _ in 0..64 {
            done = walker
                .process(
                    provider.clone(),
                    &ProviderCallMode::Inline,
                    SyncMode::TwoWay,
                    &mut fixture.state_db,
                    8,
                    ts(0),
                    &|| true,
                )
                .expect("walk step");
            if done {
                break;
            }
        }
        assert!(done);
        assert!(
            fixture.queued_kinds().is_empty(),
            "both pairs are converged: {:?}",
            fixture.queued_kinds()
        );
        assert!(walker.take_name_collisions().is_empty());
    }

    #[test]
    fn walk_applies_ignore_rules_to_both_sides() {
        let mut fixture = Fixture::new();
        let filter = Arc::new(
            crate::fs_events::SharedEventPathFilter::with_ignore_files_read(
                &fixture.local_root,
                crate::path_filter::EventPathFilterOptions::default(),
            ),
        );

        // Divergent Finder metadata on both sides: without symmetric
        // filtering this pairs as content divergence and manufactures a
        // keep-both conflict for a file the watcher rightly never syncs.
        std::fs::write(fixture.local_root.join(".DS_Store"), b"local finder state").expect("seed");
        std::fs::write(
            fixture.cloud_root.join(".DS_Store"),
            b"different cloud bytes",
        )
        .expect("seed");
        // Cloud-only ignored subtree: must not be descended into or
        // downloaded.
        std::fs::create_dir_all(fixture.cloud_root.join("node_modules/pkg")).expect("dirs");
        std::fs::write(fixture.cloud_root.join("node_modules/pkg/index.js"), b"x").expect("seed");
        // Local-only ignored file: must not be uploaded by the walk.
        std::fs::write(fixture.local_root.join("scratch.tmp"), b"t").expect("seed");
        // Control: real divergence still converges.
        std::fs::write(fixture.cloud_root.join("real.txt"), b"content").expect("seed");

        let mut walker =
            ReconcileWalker::new(&fixture.local_root, &fixture.local_root, Some(filter));
        let mut done = false;
        for _ in 0..64 {
            done = walker
                .process(
                    fixture.provider.clone(),
                    &ProviderCallMode::Inline,
                    SyncMode::TwoWay,
                    &mut fixture.state_db,
                    8,
                    ts(0),
                    &|| true,
                )
                .expect("walk step");
            if done {
                break;
            }
        }
        assert!(done, "walk must finish");

        let kinds = fixture.queued_kinds();
        assert_eq!(
            kinds,
            vec![(
                fixture.local_root.join("real.txt"),
                PendingIntentKind::Download
            )],
            "only the non-ignored file may produce an intent"
        );
    }

    #[test]
    fn a_folder_with_an_ignore_file_that_is_not_loaded_waits_for_the_reload() {
        let mut fixture = Fixture::new();
        let filter = Arc::new(
            crate::fs_events::SharedEventPathFilter::with_ignore_files_read(
                &fixture.local_root,
                crate::path_filter::EventPathFilterOptions::default(),
            ),
        );
        // After the rules were built, a project arrives with rules of
        // its own, and no watcher event tells of it.
        let project = fixture.local_root.join("project");
        std::fs::create_dir_all(project.join("src")).expect("dirs");
        std::fs::write(project.join(".gitignore"), "secret.env\n").expect("rules");
        std::fs::write(project.join("secret.env"), b"TOKEN").expect("secret");
        std::fs::write(project.join("src/main.rs"), b"fn main() {}").expect("source");
        std::fs::write(fixture.local_root.join("plain.txt"), b"plain").expect("plain");

        let walk = |fixture: &mut Fixture| {
            let mut walker = ReconcileWalker::new(
                &fixture.local_root,
                &fixture.local_root,
                Some(filter.clone()),
            );
            for _ in 0..64 {
                if walker
                    .process(
                        fixture.provider.clone(),
                        &ProviderCallMode::Inline,
                        SyncMode::TwoWay,
                        &mut fixture.state_db,
                        8,
                        ts(0),
                        &|| true,
                    )
                    .expect("walk step")
                {
                    break;
                }
            }
            walker.take_dirs_waiting_for_rules()
        };

        // The folder is left alone, with everything under it, and a
        // reload is asked for. The rest of the tree is compared.
        assert_eq!(walk(&mut fixture), vec![project.clone()]);
        assert_eq!(
            fixture.queued_kinds(),
            vec![(
                fixture.local_root.join("plain.txt"),
                PendingIntentKind::Upload
            )]
        );

        // With the rules in, the folder is compared by them.
        assert!(filter.rebuild_if_requested(), "the walk asked for a reload");
        assert!(walk(&mut fixture).is_empty());
        let queued = fixture.queued_kinds();
        assert!(
            queued.contains(&(project.join("src/main.rs"), PendingIntentKind::Upload))
                && queued.contains(&(project.join(".gitignore"), PendingIntentKind::Upload)),
            "{queued:?}"
        );
        assert!(
            !queued.iter().any(|(path, _)| path.ends_with("secret.env")),
            "{queued:?}"
        );
    }

    /// A walk that spans calls lists a folder at one call and its
    /// subfolders at a later one. An ignore file that comes above a
    /// subfolder in between, with no event, holds that subfolder until
    /// the reload.
    #[test]
    fn a_folder_whose_rules_above_change_between_two_calls_of_a_walk_waits_for_the_reload() {
        let mut fixture = Fixture::new();
        let filter = Arc::new(
            crate::fs_events::SharedEventPathFilter::with_ignore_files_read(
                &fixture.local_root,
                crate::path_filter::EventPathFilterOptions::default(),
            ),
        );
        let sub = fixture.local_root.join("project/sub");
        std::fs::create_dir_all(&sub).expect("dirs");
        std::fs::write(sub.join("secret.env"), b"TOKEN").expect("secret");
        let mut walker =
            ReconcileWalker::new(&fixture.local_root, &fixture.local_root, Some(filter));
        let step = |fixture: &mut Fixture, walker: &mut ReconcileWalker| {
            walker
                .process(
                    fixture.provider.clone(),
                    &ProviderCallMode::Inline,
                    SyncMode::TwoWay,
                    &mut fixture.state_db,
                    2,
                    ts(0),
                    &|| true,
                )
                .expect("walk step")
        };

        // The root and `project`; `project/sub` is for the next call.
        assert!(!step(&mut fixture, &mut walker));
        std::fs::write(
            fixture.local_root.join("project/.gitignore"),
            "secret.env\n",
        )
        .expect("rules");
        let done = (0..64).any(|_| step(&mut fixture, &mut walker));

        assert!(done, "the walk ends");
        assert_eq!(walker.take_dirs_waiting_for_rules(), vec![sub]);
        let queued = fixture.queued_kinds();
        assert!(
            !queued.iter().any(|(path, _)| path.ends_with("secret.env")),
            "{queued:?}"
        );
    }

    /// A rule that `vapor.json` adds is in force when its rebuild lands.
    /// A walk meanwhile compares no folder: under the rules in force, a
    /// `push-only` mirror would remove the cloud file that the new rule
    /// hides.
    #[test]
    fn a_walk_compares_no_folder_while_the_rules_are_read_again() {
        let mut fixture = Fixture::new();
        let filter = Arc::new(
            crate::fs_events::SharedEventPathFilter::with_ignore_files_read(
                &fixture.local_root,
                crate::path_filter::EventPathFilterOptions::default(),
            ),
        );
        std::fs::write(fixture.cloud_root.join("secret.env"), b"TOKEN").expect("cloud file");
        filter.replace_options(crate::path_filter::EventPathFilterOptions {
            post_user_rules: vec!["secret.env".to_string()],
            ..Default::default()
        });
        let mut walker =
            ReconcileWalker::new(&fixture.local_root, &fixture.local_root, Some(filter));
        let done = (0..64).any(|_| {
            walker
                .process(
                    fixture.provider.clone(),
                    &ProviderCallMode::Inline,
                    SyncMode::PushOnly,
                    &mut fixture.state_db,
                    8,
                    ts(0),
                    &|| true,
                )
                .expect("walk step")
        });

        assert!(done, "the walk ends");
        assert_eq!(
            walker.take_dirs_waiting_for_rules(),
            vec![fixture.local_root.clone()]
        );
        assert_eq!(fixture.queued_kinds(), Vec::new());
    }

    /// The walk of a device that gave synced folders other capitals while
    /// no daemon ran, by `rules`: what it queued, and the collisions that
    /// it reported. `None` on a volume that keeps two spellings apart.
    fn walk_after_other_capitals(rules: [&str; 3]) -> Option<(Vec<String>, Vec<String>)> {
        let mut fixture = Fixture::new();
        if !crate::name_collision::folds_case_at(&fixture.local_root) {
            return None;
        }
        seed_synced_on_both_sides(&mut fixture, "Draft/out.txt", b"a draft");
        std::fs::create_dir_all(fixture.cloud_root.join("Cache")).expect("cloud folder");
        std::fs::write(fixture.cloud_root.join("Cache/c.bin"), b"cached").expect("cloud");
        std::fs::create_dir_all(fixture.local_root.join("cache")).expect("local folder");
        std::fs::rename(
            fixture.local_root.join("Draft"),
            fixture.local_root.join("draft"),
        )
        .expect("local rename");
        seed_synced_on_both_sides(&mut fixture, "Logs/day.txt", b"logged");
        std::fs::remove_dir_all(fixture.local_root.join("Logs")).expect("local removal");
        std::fs::write(fixture.local_root.join("logs"), b"a file").expect("local file");
        let filter = Arc::new(
            crate::fs_events::SharedEventPathFilter::with_ignore_files_read(
                &fixture.local_root,
                crate::path_filter::EventPathFilterOptions {
                    post_user_rules: rules.map(str::to_string).to_vec(),
                    ..Default::default()
                },
            ),
        );
        let mut walker =
            ReconcileWalker::new(&fixture.local_root, &fixture.local_root, Some(filter));
        let done = (0..64).any(|_| {
            walker
                .process(
                    fixture.provider.clone(),
                    &ProviderCallMode::Inline,
                    SyncMode::TwoWay,
                    &mut fixture.state_db,
                    8,
                    ts(0),
                    &|| true,
                )
                .expect("walk step")
        });

        assert!(done, "the walk ends");
        let root = fixture.local_root.clone();
        let below = |path: &Path| {
            let below = path.strip_prefix(&root).expect("below");
            below.display().to_string()
        };
        let queued = fixture.queued_kinds();
        let queued = queued
            .iter()
            .map(|(path, kind)| format!("{kind:?} {}", below(path)))
            .collect();
        let mut collisions: Vec<_> = walker
            .take_name_collisions()
            .into_iter()
            .chain(walker.take_folder_clashes())
            .map(|(cloud, here)| format!("{} {}", below(&cloud), below(&here)))
            .collect();
        collisions.sort();
        Some((queued, collisions))
    }

    /// A rule hides each spelling of a folder, on both sides: the walk
    /// removes nothing and reports no collision. A file with the name of a
    /// rule for folders still syncs.
    #[test]
    fn a_hidden_folder_that_got_other_capitals_stays_on_both_sides() {
        let Some(found) = walk_after_other_capitals(["draft/", "cache/", "logs/"]) else {
            return;
        };
        assert_eq!(found, (vec!["Upload logs".to_string()], Vec::new()));
    }

    /// The rules hide only the new spelling, by a wildcard. A name that a
    /// rule hides never syncs: the walk queues the removal of the cloud
    /// folder whose files the index holds, which removes each file on the
    /// evidence of its row. A folder that the index holds nothing of stays
    /// a collision, and so does a file that a rule for folders does not
    /// hide.
    #[test]
    fn a_synced_folder_given_capitals_that_a_rule_hides_is_a_removal() {
        let rules = ["[!A-Z]raft/", "[!A-Z]ache/", "[!A-Z]ogs/"];
        let Some((queued, collisions)) = walk_after_other_capitals(rules) else {
            return;
        };
        assert_eq!(
            queued,
            vec!["Delete Draft", "Upload logs"],
            "no removal of the cloud folder whose name a file here holds"
        );
        assert_eq!(collisions, vec!["Cache cache", "Logs logs"]);
    }

    /// A walk that starts under capitals of a folder other than the ones
    /// of the disk, which a rule hides, lists the files of that folder
    /// with no rule on their names. Their rows keep the mark: the rules
    /// judge the folder under the spelling of the disk, and a row with
    /// no mark is evidence for a removal in the cloud.
    #[test]
    fn a_walk_under_other_capitals_of_a_hidden_folder_keeps_the_marks_of_its_rows() {
        let cases: [(&str, &str, &[&str]); 2] = [
            ("Photos", "photos", &["photos/"]),
            ("Strasse", "Straße", &["/*", "!/Strasse/"]),
        ];
        for (synced, here, rules) in cases {
            let mut fixture = Fixture::new();
            let file =
                seed_synced_on_both_sides(&mut fixture, &format!("{synced}/sub/f00.txt"), b"photo");
            let synced = fixture.local_root.join(synced);
            std::fs::rename(&synced, fixture.local_root.join(here)).expect("local rename");
            if !synced.exists() {
                // Two spellings are two folders on this volume.
                continue;
            }
            fixture
                .state_db
                .mark_sync_index_hidden(&file, ts(0))
                .expect("the mark of a cloud removal under hidden capitals");
            let filter = Arc::new(
                crate::fs_events::SharedEventPathFilter::with_ignore_files_read(
                    &fixture.local_root,
                    crate::path_filter::EventPathFilterOptions {
                        post_user_rules: rules.iter().map(|rule| rule.to_string()).collect(),
                        ..Default::default()
                    },
                ),
            );
            let start = synced.join("sub");
            let mut walker = ReconcileWalker::new(&fixture.local_root, &start, Some(filter));
            let done = (0..64).any(|_| {
                walker
                    .process(
                        fixture.provider.clone(),
                        &ProviderCallMode::Inline,
                        SyncMode::TwoWay,
                        &mut fixture.state_db,
                        8,
                        ts(0),
                        &|| true,
                    )
                    .expect("walk step")
            });

            assert!(done, "the walk ends");
            assert!(
                fixture.state_db.sync_index_was_hidden(&file).expect("mark"),
                "{here}: the row keeps its mark"
            );
        }
    }

    #[test]
    fn walk_is_incremental_across_process_calls() {
        let mut fixture = Fixture::new();
        for index in 0..5 {
            let dir = fixture.local_root.join(format!("dir-{index}"));
            std::fs::create_dir_all(&dir).expect("dirs");
            std::fs::write(dir.join("f.txt"), b"x").expect("seed");
        }

        let mut walker = ReconcileWalker::new(&fixture.local_root, &fixture.local_root, None);
        // Budget of 2 directories per call: the root plus one child.
        let first_done = walker
            .process(
                fixture.provider.clone(),
                &ProviderCallMode::Inline,
                SyncMode::TwoWay,
                &mut fixture.state_db,
                2,
                ts(0),
                &|| true,
            )
            .expect("walk step");
        assert!(!first_done, "five child dirs cannot finish in one call");

        let mut done = false;
        for _ in 0..8 {
            done = walker
                .process(
                    fixture.provider.clone(),
                    &ProviderCallMode::Inline,
                    SyncMode::TwoWay,
                    &mut fixture.state_db,
                    2,
                    ts(0),
                    &|| true,
                )
                .expect("walk step");
            if done {
                break;
            }
        }
        assert!(done, "walk must finish within the budget");
        assert_eq!(fixture.queued_kinds().len(), 5, "one upload per file");
    }

    /// A file that both sides hold as the index last saw it.
    fn seed_synced_on_both_sides(fixture: &mut Fixture, name: &str, body: &[u8]) -> PathBuf {
        let path = seed_synced(fixture, name, body, None);
        let cloud_file = fixture.cloud_root.join(name);
        std::fs::create_dir_all(cloud_file.parent().expect("parent")).expect("cloud folder");
        std::fs::write(&cloud_file, body).expect("cloud");
        std::fs::File::options()
            .write(true)
            .open(&cloud_file)
            .and_then(|file| file.set_modified(ts(0)))
            .expect("the time the row holds");
        path
    }

    /// `Masse` and `Maße` are two folders on a disk that keeps the names
    /// apart, each with a file of its own. A scan takes neither for the
    /// other: with both on both sides, with one of them gone here, and with
    /// both on one side only.
    #[test]
    fn two_folders_that_only_some_volumes_join_stay_two() {
        use PendingIntentKind::{ApplyRemoteDelete, Delete, Download, Upload};
        let (one, two) = ("Masse/one.txt", "Maße/two.txt");
        // The file that goes on this side and on the other one before the
        // scan, whether it has a row, and what the scan queues.
        let cases = [
            (None, None, true, None),
            (Some(one), None, true, Some((one, Delete))),
            (Some(two), None, true, Some((two, Delete))),
            (None, Some(one), true, Some((one, ApplyRemoteDelete))),
            (Some(one), None, false, Some((one, Download))),
            (None, Some(two), false, Some((two, Upload))),
        ];
        for (gone_here, gone_there, has_rows, expected) in cases {
            let case = format!("gone here {gone_here:?}, there {gone_there:?}, rows: {has_rows}");
            let mut fixture = Fixture::new();
            seed_synced_on_both_sides(&mut fixture, one, b"of the one");
            if fixture.local_root.join("Maße").exists() {
                // This volume takes the two names for one.
                return;
            }
            seed_synced_on_both_sides(&mut fixture, two, b"of the other");
            for (root, gone) in [
                (fixture.local_root.clone(), gone_here),
                (fixture.cloud_root.clone(), gone_there),
            ] {
                if let Some(name) = gone {
                    let file = root.join(name);
                    std::fs::remove_dir_all(file.parent().expect("folder")).expect("removal");
                    if !has_rows {
                        let path = fixture.local_root.join(name);
                        fixture.state_db.remove_sync_index(&path).expect("no row");
                    }
                }
            }

            fixture.run_walk(SyncMode::TwoWay);

            // A removal is queued for the folder or for its file.
            let mut queued: Vec<_> = fixture
                .queued_kinds()
                .into_iter()
                .map(|(path, kind)| {
                    let below = path.strip_prefix(&fixture.local_root).expect("below");
                    let folder = below.components().next().expect("a folder");
                    (folder.as_os_str().to_string_lossy().into_owned(), kind)
                })
                .collect();
            queued.dedup();
            let folder_of = |name: &str| name.split('/').next().expect("folder").to_string();
            let expected: Vec<_> = expected
                .into_iter()
                .map(|(name, kind)| (folder_of(name), kind))
                .collect();
            assert_eq!(queued, expected, "{case}");
        }
    }

    /// `Maße` is here and `Masse` is in the cloud, and neither ever synced.
    /// They are two words, and nothing says that one of them was renamed. No
    /// scan gives one the name of the other, also where this volume cannot
    /// hold both.
    #[test]
    fn two_names_that_only_some_volumes_join_and_that_never_synced_stay_two() {
        for (here, there) in [("Maße/a.txt", "Masse/b.txt"), ("Maße.txt", "Masse.txt")] {
            let mut fixture = Fixture::new();
            for (root, name) in [(&fixture.local_root, here), (&fixture.cloud_root, there)] {
                let path = root.join(name);
                std::fs::create_dir_all(path.parent().expect("folder")).expect("folder");
                std::fs::write(path, name).expect("file");
            }
            let names = |fixture: &Fixture| -> Vec<_> {
                std::fs::read_dir(&fixture.local_root)
                    .expect("read the folder")
                    .map(|entry| entry.expect("entry").file_name())
                    .collect()
            };
            let before = names(&fixture);

            fixture.run_walk(SyncMode::TwoWay);

            assert_eq!(names(&fixture), before, "{here}");
            let queued = fixture.queued_kinds();
            let here = fixture.local_root.join(here);
            assert!(
                queued.contains(&(here.clone(), PendingIntentKind::Upload)),
                "{queued:?}"
            );
            assert!(
                queued
                    .iter()
                    .all(|(path, kind)| *path == here || *kind == PendingIntentKind::Download),
                "{queued:?}"
            );
        }
    }

    /// A file and a folder that one side gave a name that only the disk takes
    /// for the same one. The rows say which side it was. When both sides did,
    /// the name of this device stays.
    #[test]
    fn a_name_that_only_the_volume_joins_follows_the_side_that_changed_it() {
        use PendingIntentKind::{Delete, Rename, Upload};
        let file = |name: &str| format!("{name}.txt");
        let folder = |name: &str| format!("{name}/a.txt");
        // The name here and in the cloud, the name that stays here, and what
        // the scan queues, for a file and for a folder.
        type Queued<'a> = Vec<(String, PendingIntentKind)>;
        let cases: [(&str, &str, &str, Queued, Queued); 4] = [
            (
                "Straße",
                "Strasse",
                "Straße",
                vec![(file("Strasse"), Delete), (file("Straße"), Rename)],
                vec![("Strasse".into(), Delete), (folder("Straße"), Upload)],
            ),
            ("Strasse", "Straße", "Straße", vec![], vec![]),
            (
                "Straße",
                "STRASSE",
                "Straße",
                vec![(file("STRASSE"), Delete), (file("Straße"), Rename)],
                vec![("STRASSE".into(), Delete), (folder("Straße"), Upload)],
            ),
            (
                "STRASSE",
                "Straße",
                "STRASSE",
                vec![(file("STRASSE"), Rename), (file("Straße"), Delete)],
                vec![(folder("STRASSE"), Upload), ("Straße".into(), Delete)],
            ),
        ];
        for (here, there, stays, of_a_file, of_a_folder) in cases {
            for (is_folder, expected) in [(false, of_a_file), (true, of_a_folder)] {
                let case = format!("here {here}, there {there}, a folder: {is_folder}");
                let entry = |name: &str| match is_folder {
                    true => name.to_string(),
                    false => file(name),
                };
                let mut fixture = Fixture::new();
                let synced = match is_folder {
                    true => folder("Strasse"),
                    false => file("Strasse"),
                };
                seed_synced_on_both_sides(&mut fixture, &synced, b"the body");
                if !fixture.local_root.join(entry("Straße")).exists() {
                    // This volume keeps the two names apart.
                    return;
                }
                for (root, name) in [(&fixture.local_root, here), (&fixture.cloud_root, there)] {
                    std::fs::rename(root.join(entry("Strasse")), root.join(entry(name)))
                        .expect("rename");
                }

                fixture.run_walk(SyncMode::TwoWay);

                let names: Vec<_> = std::fs::read_dir(&fixture.local_root)
                    .expect("read the folder")
                    .map(|entry| entry.expect("entry").file_name())
                    .collect();
                assert_eq!(names, [entry(stays).as_str()], "{case}");
                let expected: Vec<_> = expected
                    .into_iter()
                    .map(|(name, kind)| (fixture.local_root.join(name), kind))
                    .collect();
                assert_eq!(fixture.queued_kinds(), expected, "{case}");
            }
        }
    }

    /// A merge after an answer about a root stopped, and the user renamed a
    /// folder that it had merged. The merge that goes on queues no deletion:
    /// the name of the cloud stays, as for other capitals.
    #[test]
    fn a_merge_carries_no_rename_to_a_name_that_only_the_volume_joins() {
        for (synced, here) in [("Photos", "photos"), ("Strasse", "Straße")] {
            let mut fixture = Fixture::new();
            seed_synced_on_both_sides(&mut fixture, &format!("{synced}/a.txt"), b"the body");
            if !fixture.local_root.join(here).exists() {
                // Two spellings are two folders on this volume.
                return;
            }
            std::fs::rename(
                fixture.local_root.join(synced),
                fixture.local_root.join(here),
            )
            .expect("local rename");
            let mut walker = ReconcileWalker::new(&fixture.local_root, &fixture.local_root, None)
                .with_merge_without_deletions(true);
            let done = (0..64).any(|_| {
                walker
                    .process(
                        fixture.provider.clone(),
                        &ProviderCallMode::Inline,
                        SyncMode::TwoWay,
                        &mut fixture.state_db,
                        8,
                        ts(0),
                        &|| true,
                    )
                    .expect("walk step")
            });
            assert!(done, "the walk ends");

            let queued = fixture.queued_kinds();
            assert!(
                queued
                    .iter()
                    .all(|(_, kind)| *kind != PendingIntentKind::Delete),
                "{queued:?}"
            );
            let names: Vec<_> = std::fs::read_dir(&fixture.local_root)
                .expect("read the folder")
                .map(|entry| entry.expect("entry").file_name())
                .collect();
            assert_eq!(names, [synced]);
        }
    }

    /// A cloud with the two folders `one` and `other`, each with the file of
    /// its name.
    fn cloud_with_two_folders(one: (&str, &str), other: (&str, &str)) -> Arc<dyn Provider> {
        let entries = [one, other]
            .into_iter()
            .flat_map(|(folder, file)| {
                [
                    RemoteEntry {
                        kind: RemoteEntryKind::Directory,
                        ..remote_file(folder, 0)
                    },
                    RemoteEntry {
                        path: RemotePath::new(format!("{folder}/{file}")).expect("path"),
                        ..remote_file(file, 5)
                    },
                ]
            })
            .collect();
        Arc::new(ListingProvider { entries })
    }

    fn walk_to_its_end(fixture: &mut Fixture, walker: &mut ReconcileWalker) {
        let done = (0..64).any(|_| {
            walker
                .process(
                    fixture.provider.clone(),
                    &ProviderCallMode::Inline,
                    SyncMode::TwoWay,
                    &mut fixture.state_db,
                    1,
                    ts(0),
                    &|| true,
                )
                .expect("walk step")
        });
        assert!(done, "the walk ends");
    }

    /// The walk found two cloud folders that are one name here, and neither
    /// was here. The first one lands while the walk is on its way to the
    /// second. The walk does not compare the files of the first with the
    /// second: a file keeps its name, and the second folder gets a walk of its
    /// own.
    #[test]
    fn a_walk_does_not_enter_a_folder_that_landed_under_another_spelling() {
        for (one, other) in [("Photos", "photos"), ("Strasse", "Straße")] {
            let mut fixture = Fixture::new();
            std::fs::create_dir(fixture.local_root.join(one)).expect("folder");
            let is_one_name = fixture.local_root.join(other).exists();
            vapor_platform::fs_ops::remove_empty_folder(&fixture.local_root.join(one))
                .expect("folder");
            if !is_one_name {
                // Two spellings are two folders on this volume.
                continue;
            }
            fixture.provider = cloud_with_two_folders((one, "Report.txt"), (other, "report.txt"));
            let mut walker = ReconcileWalker::new(&fixture.local_root, &fixture.local_root, None);
            let first_step = walker
                .process(
                    fixture.provider.clone(),
                    &ProviderCallMode::Inline,
                    SyncMode::TwoWay,
                    &mut fixture.state_db,
                    1,
                    ts(0),
                    &|| true,
                )
                .expect("the folder that holds both");
            assert!(!first_step, "both folders are still to come");
            seed_synced(&mut fixture, &format!("{one}/Report.txt"), b"12345", None);

            walk_to_its_end(&mut fixture, &mut walker);

            let names: Vec<_> = std::fs::read_dir(fixture.local_root.join(one))
                .expect("read the folder")
                .map(|entry| entry.expect("entry").file_name())
                .collect();
            assert_eq!(names, ["Report.txt"], "{other}");
            assert_eq!(
                fixture.queued_kinds(),
                [(
                    fixture.local_root.join(other),
                    PendingIntentKind::ReconcileSubtree
                )],
                "{other}"
            );
        }
    }

    /// The user removed the folder that was here while Vapor was off, and the
    /// cloud holds another folder of the same name for this device. The scan
    /// carries the removal, and brings nothing of the other folder until that
    /// is over.
    #[test]
    fn another_cloud_folder_waits_for_the_removal_of_the_one_that_was_here() {
        for (removed, other) in [
            ("Photos", "photos"),
            ("photos", "Photos"),
            ("Strasse", "Straße"),
            ("Straße", "Strasse"),
        ] {
            let mut fixture = Fixture::new();
            if !crate::name_collision::folds_case_at(&fixture.local_root) {
                // Two spellings are two folders on this volume.
                return;
            }
            seed_synced(&mut fixture, &format!("{removed}/a.txt"), b"12345", None);
            std::fs::remove_dir_all(fixture.local_root.join(removed)).expect("removal");
            fixture.provider = cloud_with_two_folders((removed, "a.txt"), (other, "b.txt"));
            let mut walker = ReconcileWalker::new(&fixture.local_root, &fixture.local_root, None);

            walk_to_its_end(&mut fixture, &mut walker);

            let (removed, other) = (
                fixture.local_root.join(removed),
                fixture.local_root.join(other),
            );
            assert_eq!(
                walker.take_folder_clashes(),
                [(other.clone(), removed.clone())]
            );
            assert_eq!(
                fixture.queued_kinds(),
                [(removed, PendingIntentKind::Delete)]
            );

            // A row that nothing removes does not keep the folder away for
            // good.
            let mut walker = ReconcileWalker::new(&fixture.local_root, &fixture.local_root, None)
                .with_folders_that_waited(BTreeSet::from([other.clone()]));
            walk_to_its_end(&mut fixture, &mut walker);
            assert_eq!(walker.take_folder_clashes(), []);
            assert_eq!(
                fixture.queued_kinds(),
                [(other.join("b.txt"), PendingIntentKind::Download)]
            );
        }
    }

    /// `photos` is on both sides, and `Photos` is only in the cloud. The rows of
    /// `Photos` say that it was here, so the scan carries its removal. When the
    /// user renamed it to `photos` while Vapor was off, its files are queued as
    /// uploads next to that, and each one can be the move of its cloud object.
    /// The cloud folder stays with no row, with rows of files that a rule hides,
    /// and with rows under both names: a disk held the two side by side, and the
    /// copy of the sync folder on this one holds them as one. With the removal
    /// in the queue, the scan says nothing of a clash.
    #[test]
    fn a_scan_carries_the_removal_of_a_folder_whose_name_another_one_has() {
        #[derive(Clone, Copy, Debug)]
        enum Before {
            Removed,
            Renamed,
            Hidden,
            NeverHere,
            BothWereHere,
            RemovalOnItsWay,
        }
        use PendingIntentKind::{Delete, Download, Upload};
        for (gone, other) in [("Photos", "photos"), ("Strasse", "Straße")] {
            for before in [
                Before::Removed,
                Before::Renamed,
                Before::Hidden,
                Before::NeverHere,
                Before::BothWereHere,
                Before::RemovalOnItsWay,
            ] {
                let case = format!("{gone} and {other}, {before:?}");
                let mut fixture = Fixture::new();
                let (gone_here, other_here) = (
                    fixture.local_root.join(gone),
                    fixture.local_root.join(other),
                );
                let file = seed_synced(&mut fixture, &format!("{gone}/a.txt"), b"12345", None);
                if !other_here.exists() {
                    // Two spellings are two folders on this volume.
                    return;
                }
                if matches!(before, Before::Renamed) {
                    std::fs::rename(&gone_here, &other_here).expect("another name");
                } else {
                    std::fs::remove_dir_all(&gone_here).expect("removal");
                    std::fs::create_dir(&other_here).expect("the other folder");
                }
                match before {
                    Before::Hidden => {
                        fixture
                            .state_db
                            .mark_sync_index_hidden(&file, ts(0))
                            .expect("a rule hides it");
                    }
                    Before::NeverHere => {
                        fixture.state_db.remove_sync_index(&file).expect("no row");
                    }
                    Before::BothWereHere | Before::RemovalOnItsWay => {
                        seed_synced(&mut fixture, &format!("{other}/b.txt"), b"12345", None);
                    }
                    Before::Removed | Before::Renamed => {}
                }
                if matches!(before, Before::RemovalOnItsWay) {
                    fixture
                        .state_db
                        .enqueue_intent(&gone_here, Delete, ts(0))
                        .expect("the removal");
                }
                fixture.provider = cloud_with_two_folders((gone, "a.txt"), (other, "b.txt"));
                let mut walker =
                    ReconcileWalker::new(&fixture.local_root, &fixture.local_root, None);

                walk_to_its_end(&mut fixture, &mut walker);

                let clash = (gone_here.clone(), other_here.clone());
                let removal = (gone_here, Delete);
                let (moved, from_the_cloud) = (
                    (other_here.join("a.txt"), Upload),
                    (other_here.join("b.txt"), Download),
                );
                let (queued, clashes) = match before {
                    Before::Removed => (vec![removal, from_the_cloud], vec![]),
                    Before::Renamed => (vec![removal, moved, from_the_cloud], vec![]),
                    Before::Hidden | Before::NeverHere => (vec![from_the_cloud], vec![clash]),
                    Before::BothWereHere => (vec![], vec![clash]),
                    Before::RemovalOnItsWay => (vec![removal], vec![]),
                };
                assert_eq!(fixture.queued_kinds(), queued, "{case}");
                assert_eq!(walker.take_folder_clashes(), clashes, "{case}");
            }
        }
    }

    /// The cloud holds two folders of one name for this device, and neither
    /// is here. The first one holds nothing that comes down. The walk enters
    /// the other one all the same.
    #[test]
    fn an_empty_cloud_folder_does_not_keep_the_name_from_another_one() {
        for (empty, other) in [("Photos", "photos"), ("Strasse", "Straße")] {
            let mut fixture = Fixture::new();
            let folder = |name: &str| RemoteEntry {
                kind: RemoteEntryKind::Directory,
                ..remote_file(name, 0)
            };
            fixture.provider = Arc::new(ListingProvider {
                entries: vec![
                    folder(empty),
                    folder(other),
                    RemoteEntry {
                        path: RemotePath::new(format!("{other}/a.txt")).expect("path"),
                        ..remote_file("a.txt", 5)
                    },
                ],
            });

            fixture.run_walk(SyncMode::TwoWay);

            let file = fixture.local_root.join(other).join("a.txt");
            assert_eq!(
                fixture.queued_kinds(),
                [(file, PendingIntentKind::Download)],
                "{other}"
            );
        }
    }

    /// This device gave a folder other capitals. The scan queues the removal
    /// of the old name and the files under the new one, and whichever goes
    /// first makes the move of the folder. A twin next to it that the volume
    /// keeps apart changes nothing of that.
    #[test]
    fn other_capitals_are_found_next_to_a_twin_that_the_volume_keeps_apart() {
        for twin in [false, true] {
            let mut fixture = Fixture::new();
            seed_synced_on_both_sides(&mut fixture, "Masse/one.txt", b"of the one");
            if !fixture.local_root.join("masse").exists() {
                // Other capitals are another folder on this volume.
                return;
            }
            if twin {
                if fixture.local_root.join("Maße").exists() {
                    // This volume takes the two names for one.
                    return;
                }
                seed_synced_on_both_sides(&mut fixture, "Maße/two.txt", b"of the other");
            }
            let (synced, here) = (
                fixture.local_root.join("Masse"),
                fixture.local_root.join("masse"),
            );
            std::fs::rename(&synced, &here).expect("other capitals");

            fixture.run_walk(SyncMode::TwoWay);

            assert_eq!(
                fixture.queued_kinds(),
                vec![
                    (synced, PendingIntentKind::Delete),
                    (here.join("one.txt"), PendingIntentKind::Upload),
                ],
                "twin: {twin}"
            );
        }
    }

    /// The first scan after a start, with a disk mounted over a cloud
    /// folder whose files the index has rows for. A new walker holds
    /// nothing in memory, as a daemon that just started.
    fn the_first_scan_with_a_disk_over_a_synced_cloud_folder(mode: SyncMode) {
        let mut fixture = Fixture::new();
        let kept = seed_synced_on_both_sides(&mut fixture, "docs/kept.txt", b"kept");
        let deep = seed_synced_on_both_sides(&mut fixture, "docs/sub/deep.txt", b"deep");
        seed_synced_on_both_sides(&mut fixture, "beside.txt", b"beside");
        fixture.mount_disk_in_the_cloud("docs");

        let stats = fixture.run_walk(mode);
        assert_eq!(
            fixture.queued_kinds(),
            vec![],
            "{mode:?}: nothing is deleted on the device, sent to the disk, or fetched from it"
        );
        assert_eq!(stats.mirror_deletes, 0, "{mode:?}");
        assert_eq!(stats.mirror_reverts, 0, "{mode:?}");
        for path in [&kept, &deep] {
            assert!(path.is_file(), "{mode:?}: {}", path.display());
            assert!(
                fixture.state_db.sync_index(path).expect("row").is_some(),
                "{mode:?}: the row of {} is forgotten",
                path.display()
            );
            // The row is as it was. This device sees its own file, so
            // the row needs no mark: only the cloud side is out of
            // sight, and nothing reads that side while the disk is
            // there.
            assert!(
                !fixture.state_db.sync_index_was_hidden(path).expect("mark"),
                "{mode:?}: the row of {} is marked",
                path.display()
            );
        }

        // A second scan while the disk stays: still nothing.
        fixture.run_walk(mode);
        assert_eq!(fixture.queued_kinds(), vec![], "{mode:?}");

        // The disk leaves. The files that it hid are compared again,
        // and both sides hold what was synced: no deletion, no copy.
        fixture.unmount_disk_in_the_cloud("docs");
        fixture.run_walk(mode);
        assert_eq!(fixture.queued_kinds(), vec![], "{mode:?}");
        for path in [&kept, &deep] {
            assert!(
                fixture.state_db.sync_index(path).expect("row").is_some(),
                "{mode:?}: the row of {}",
                path.display()
            );
        }
    }

    #[test]
    fn a_disk_over_a_synced_cloud_folder_deletes_nothing_in_two_way() {
        the_first_scan_with_a_disk_over_a_synced_cloud_folder(SyncMode::TwoWay);
    }

    #[test]
    fn a_disk_over_a_synced_cloud_folder_makes_a_pull_only_mirror_remove_nothing() {
        the_first_scan_with_a_disk_over_a_synced_cloud_folder(SyncMode::PullOnly);
    }

    #[test]
    fn a_disk_over_a_synced_cloud_folder_sends_nothing_to_it_in_push_only() {
        the_first_scan_with_a_disk_over_a_synced_cloud_folder(SyncMode::PushOnly);
    }

    #[test]
    fn a_disk_at_an_empty_cloud_folder_leaves_the_local_folder_of_that_name_alone() {
        for mode in [SyncMode::TwoWay, SyncMode::PullOnly, SyncMode::PushOnly] {
            let mut fixture = Fixture::new();
            // The device has a folder of the name, with a file that
            // never synced. In `pull-only` a mirror removes what the
            // cloud does not hold, and the cloud lists no such folder.
            let local = fixture.local_root.join("disk/local-only.txt");
            std::fs::create_dir_all(local.parent().expect("parent")).expect("folder");
            std::fs::write(&local, b"local").expect("file");
            fixture.mount_disk_in_the_cloud("disk");

            let stats = fixture.run_walk(mode);
            assert_eq!(fixture.queued_kinds(), vec![], "{mode:?}");
            assert_eq!(stats.mirror_deletes, 0, "{mode:?}");
        }
    }

    #[test]
    fn an_edit_made_while_a_disk_hid_the_cloud_copy_goes_up_when_the_disk_leaves() {
        let mut fixture = Fixture::new();
        let kept = seed_synced_on_both_sides(&mut fixture, "docs/kept.txt", b"kept");
        let other = seed_synced_on_both_sides(&mut fixture, "docs/other.txt", b"other");
        fixture.mount_disk_in_the_cloud("docs");
        fixture.run_walk(SyncMode::TwoWay);
        std::fs::write(&kept, b"edited on this device").expect("edit");
        fixture.run_walk(SyncMode::TwoWay);
        assert_eq!(fixture.queued_kinds(), vec![]);

        fixture.unmount_disk_in_the_cloud("docs");
        fixture.run_walk(SyncMode::TwoWay);
        // One upload, which the planner makes a guarded overwrite: the
        // row still says what the cloud copy held, so this is a change
        // of this device and no conflict. The file beside it does not
        // move.
        assert_eq!(
            fixture.queued_kinds(),
            vec![(kept, PendingIntentKind::Upload)]
        );
        assert!(
            fixture.state_db.sync_index(&other).expect("row").is_some(),
            "the row of the file beside it stays"
        );
    }

    #[test]
    fn a_file_removed_here_while_a_disk_hid_its_cloud_copy_leaves_the_cloud_afterwards() {
        // The user removed the file, and this device saw it go. The
        // row is the evidence, with or without a scan while the disk
        // was there: when the disk is away the cloud copy is what the
        // row last saw, and the deletion goes to the cloud.
        for scan_while_mounted in [true, false] {
            let mut fixture = Fixture::new();
            let kept = seed_synced_on_both_sides(&mut fixture, "docs/kept.txt", b"kept");
            seed_synced_on_both_sides(&mut fixture, "docs/stays.txt", b"stays");
            fixture.mount_disk_in_the_cloud("docs");
            if scan_while_mounted {
                fixture.run_walk(SyncMode::TwoWay);
            }
            std::fs::remove_file(&kept).expect("removed here");
            if scan_while_mounted {
                fixture.run_walk(SyncMode::TwoWay);
                assert_eq!(fixture.queued_kinds(), vec![]);
            }
            fixture.unmount_disk_in_the_cloud("docs");
            fixture.run_walk(SyncMode::TwoWay);
            assert_eq!(
                fixture.queued_kinds(),
                vec![(kept, PendingIntentKind::Delete)],
                "a scan while the disk was there: {scan_while_mounted}"
            );
        }
    }

    #[test]
    fn a_folder_removed_here_while_a_disk_hid_its_cloud_folder_is_one_removal_afterwards() {
        let mut fixture = Fixture::new();
        seed_synced_on_both_sides(&mut fixture, "docs/kept.txt", b"kept");
        seed_synced_on_both_sides(&mut fixture, "docs/sub/deep.txt", b"deep");
        fixture.mount_disk_in_the_cloud("docs");
        fixture.run_walk(SyncMode::TwoWay);
        std::fs::remove_dir_all(fixture.local_root.join("docs")).expect("removed here");
        fixture.run_walk(SyncMode::TwoWay);
        assert_eq!(
            fixture.queued_kinds(),
            vec![],
            "nothing goes to the disk, and nothing comes from it"
        );

        fixture.unmount_disk_in_the_cloud("docs");
        fixture.run_walk(SyncMode::TwoWay);
        assert_eq!(
            fixture.queued_kinds(),
            vec![(fixture.local_root.join("docs"), PendingIntentKind::Delete)]
        );
    }

    #[test]
    fn a_name_that_only_the_cloud_folder_folds_is_left_out_on_this_device_too() {
        // The cloud folder is on a volume that folds names, and a disk
        // is mounted at `docs` there. This device holds the folder as
        // `Docs`. Where the local volume keeps the two spellings
        // apart, only the provider knows that `Docs` is that folder.
        for mode in [SyncMode::TwoWay, SyncMode::PullOnly, SyncMode::PushOnly] {
            let mut fixture = Fixture::with_cloud_names(CaseSensitivity::Insensitive);
            let kept = seed_synced(&mut fixture, "Docs/kept.txt", b"kept", None);
            fixture.mount_disk_in_the_cloud("docs");

            let stats = fixture.run_walk(mode);
            assert_eq!(fixture.queued_kinds(), vec![], "{mode:?}");
            assert_eq!(stats.mirror_deletes, 0, "{mode:?}");
            assert!(kept.is_file(), "{mode:?}");
            assert!(
                fixture.state_db.sync_index(&kept).expect("row").is_some(),
                "{mode:?}: the row is forgotten"
            );
        }
    }

    /// The cloud folder refused `docs` because it holds `other` in its
    /// place. The walk trusts that word, so any two names do.
    #[test]
    fn a_name_that_the_cloud_folder_refused_is_judged_by_both_listings() {
        use crate::unsyncable::{NameVerdict, TakenHere, UnsyncableName};
        type Change = fn(&mut Fixture);
        const FREE: Option<NameVerdict> = Some(NameVerdict::Free);
        const TAKEN: Option<NameVerdict> = Some(NameVerdict::Taken);
        let nothing: Change = |_| {};
        let other_is_here: Change = |fixture| {
            seed_synced_on_both_sides(fixture, "other/b.txt", b"b");
        };
        let other_was_here: Change = |fixture| {
            seed_synced_on_both_sides(fixture, "other/b.txt", b"b");
            std::fs::remove_dir_all(fixture.local_root.join("other")).expect("removed here");
        };
        let other_left: Change = |fixture| {
            std::fs::remove_dir_all(fixture.cloud_root.join("other")).expect("removed there");
        };
        let name_left: Change = |fixture| {
            std::fs::remove_dir_all(fixture.local_root.join("docs")).expect("removed here");
        };
        let on_both_sides: Change = |fixture| {
            std::fs::create_dir(fixture.cloud_root.join("docs")).expect("folder there");
        };
        let has_a_row: Change = |fixture| {
            seed_synced(fixture, "docs/a.txt", b"a", None);
        };
        let a_disk_is_in_it: Change = |fixture| {
            fixture.mount_disk_in_the_cloud("other/disk");
        };
        let was_here_and_a_disk_is_in_it: Change = |fixture| {
            seed_synced_on_both_sides(fixture, "other/b.txt", b"b");
            std::fs::remove_dir_all(fixture.local_root.join("other")).expect("removed here");
            fixture.mount_disk_in_the_cloud("other/disk");
        };
        // Nobody looked at the marker file since a program wrote it.
        let nothing_vouches_for_the_root: Change = |fixture| {
            crate::root_identity::check_local_root(
                &mut fixture.state_db,
                &fixture.local_root,
                SyncMode::TwoWay,
                "testdev",
                ts(0),
            )
            .expect("adopt");
            let marker = fixture
                .local_root
                .join(vapor_shared::constants::provider::ROOT_MARKER_FILE_NAME);
            std::fs::File::options()
                .write(true)
                .open(marker)
                .expect("marker")
                .set_modified(ts(5_000))
                .expect("another time");
        };
        // The change, the mode, whether a comparison had its turn, the
        // verdict, and whether the walk went into the folder here.
        type Row = (
            &'static str,
            Change,
            SyncMode,
            bool,
            Option<NameVerdict>,
            bool,
        );
        let rows: [Row; 15] = [
            (
                "new in the cloud",
                nothing,
                SyncMode::TwoWay,
                false,
                TAKEN,
                false,
            ),
            (
                "two names here",
                other_is_here,
                SyncMode::TwoWay,
                false,
                TAKEN,
                false,
            ),
            (
                "two names, a mirror",
                other_is_here,
                SyncMode::PushOnly,
                false,
                TAKEN,
                false,
            ),
            (
                "removed here",
                other_was_here,
                SyncMode::TwoWay,
                false,
                FREE,
                true,
            ),
            (
                "a mirror removes it",
                nothing,
                SyncMode::PushOnly,
                false,
                FREE,
                true,
            ),
            (
                "removed there",
                other_left,
                SyncMode::TwoWay,
                true,
                FREE,
                true,
            ),
            (
                "the name left",
                name_left,
                SyncMode::TwoWay,
                true,
                FREE,
                false,
            ),
            (
                "on both sides",
                on_both_sides,
                SyncMode::TwoWay,
                true,
                FREE,
                true,
            ),
            (
                "rows not compared yet",
                has_a_row,
                SyncMode::TwoWay,
                false,
                Some(NameVerdict::Compared),
                true,
            ),
            (
                "rows compared",
                has_a_row,
                SyncMode::TwoWay,
                true,
                TAKEN,
                false,
            ),
            (
                "a mirror cannot remove it",
                a_disk_is_in_it,
                SyncMode::PushOnly,
                false,
                TAKEN,
                false,
            ),
            (
                "removed here, and a disk keeps it",
                was_here_and_a_disk_is_in_it,
                SyncMode::TwoWay,
                false,
                TAKEN,
                false,
            ),
            (
                "a root in doubt",
                nothing_vouches_for_the_root,
                SyncMode::TwoWay,
                false,
                None,
                true,
            ),
            (
                "a mirror of the cloud",
                nothing,
                SyncMode::PullOnly,
                true,
                FREE,
                false,
            ),
            (
                "rows, a mirror of the cloud",
                has_a_row,
                SyncMode::PullOnly,
                false,
                FREE,
                false,
            ),
        ];
        for (case, change, mode, compared, verdict, entered) in rows {
            let mut fixture = Fixture::new();
            let docs = fixture.local_root.join("docs");
            std::fs::create_dir(&docs).expect("folder here");
            std::fs::write(docs.join("new.txt"), b"new here").expect("file here");
            std::fs::create_dir(fixture.cloud_root.join("other")).expect("folder there");
            change(&mut fixture);
            let mut walker = ReconcileWalker::new(&fixture.local_root, &fixture.local_root, None)
                .with_volumes(fixture.volumes())
                .with_names_taken(BTreeMap::from([(
                    docs.clone(),
                    TakenHere {
                        stored: "other".to_string(),
                        compared,
                    },
                )]));
            while !walker
                .process(
                    fixture.provider.clone(),
                    &ProviderCallMode::Inline,
                    mode,
                    &mut fixture.state_db,
                    8,
                    ts(0),
                    &|| true,
                )
                .expect("walk step")
            {}
            assert_eq!(
                walker.take_name_verdicts(),
                verdict
                    .map(|verdict| (docs.clone(), verdict))
                    .into_iter()
                    .collect::<Vec<_>>(),
                "{case}"
            );
            let asked: Vec<UnsyncableName> = (verdict == TAKEN)
                .then(|| UnsyncableName::taken(&docs, "other"))
                .into_iter()
                .collect();
            assert_eq!(walker.take_unsyncable_names(), asked, "{case}");
            let queued = fixture.queued_kinds();
            assert_eq!(
                queued.contains(&(docs.join("new.txt"), PendingIntentKind::Upload)),
                entered,
                "{case}"
            );
            assert_eq!(
                queued.contains(&(docs, PendingIntentKind::ApplyRemoteDelete)),
                mode == SyncMode::PullOnly,
                "{case}: the mirror of the cloud removes the folder"
            );
        }
    }

    /// One scan with a walker that the test keeps, to read what the
    /// walk hands to the runtime.
    fn walk_and_keep(
        fixture: &mut Fixture,
        mode: SyncMode,
        filter: Option<Arc<crate::fs_events::SharedEventPathFilter>>,
    ) -> ReconcileWalker {
        let mut walker = ReconcileWalker::new(&fixture.local_root, &fixture.local_root, filter)
            .with_volumes(fixture.volumes());
        for _ in 0..64 {
            let done = walker
                .process(
                    fixture.provider.clone(),
                    &ProviderCallMode::Inline,
                    mode,
                    &mut fixture.state_db,
                    8,
                    ts(0),
                    &|| true,
                )
                .expect("walk step");
            if done {
                break;
            }
        }
        walker
    }

    /// The cloud has a file at the name of a synced folder. While the user is asked about it, the
    /// scan decides nothing, and an answer that waits to act does it alone. Only a question that
    /// came with a name that two entries of the cloud shared ends with that name.
    #[test]
    fn a_scan_ends_only_a_question_that_came_with_a_shared_name() {
        // The question, whether it is answered, the question about the name (`open`, `skipped`),
        // and whether the removal of the file is queued.
        for (case, asked, answered, name, goes) in [
            ("no question", false, false, None, true),
            ("a shared name", true, false, Some("open"), true),
            ("an answer that waits", true, true, Some("open"), false),
            ("both sides changed once", true, false, None, false),
            ("an old skip", true, false, Some("skipped"), false),
        ] {
            let mut fixture = Fixture::new();
            let file = seed_synced_on_both_sides(&mut fixture, "lib/one.txt", b"synced");
            let lib = fixture.local_root.join("lib");
            std::fs::remove_dir_all(fixture.cloud_root.join("lib")).expect("the folder goes");
            std::fs::write(fixture.cloud_root.join("lib"), b"a file").expect("the file");
            if let Some(state) = name {
                use crate::folder_twins::{DECISION_KIND, Twins, evidence, options};
                let twin = |id: &str, folder: bool| vapor_providers::RemoteTwin {
                    id: id.to_string(),
                    folder,
                    size_bytes: 6,
                    modified_at: ts(0),
                    content_hash: None,
                };
                let twins = [Twins::new(
                    &vapor_providers::RemoteTwins {
                        name: "lib".to_string(),
                        objects: vec![twin("id-lib", true), twin("id-file", false)],
                    },
                    None,
                )];
                let (options, evidence) = (options(&twins, SyncMode::TwoWay), evidence(&twins));
                let scope = crate::state_db::DecisionScope::Path;
                let id = (fixture.state_db)
                    .create_decision(
                        DECISION_KIND,
                        scope,
                        Some(&fixture.local_root),
                        "two of one name",
                        &options,
                        &evidence,
                        ts(0),
                    )
                    .expect("the question about the name");
                if state == "skipped" {
                    let skip = crate::folder_twins::OPTION_SKIP;
                    (fixture.state_db.resolve_decision(id, skip, ts(0))).expect("the skip");
                    (fixture.state_db.mark_decision_applied(id, ts(0))).expect("applied");
                }
            }
            let question = asked.then(|| ask_about(&mut fixture, &lib, before_the_walk()));
            if answered {
                let choice = crate::type_mismatch::OPTION_PREFER_LOCAL;
                let id = question.expect("the question");
                (fixture.state_db.resolve_decision(id, choice, ts(0))).expect("the answer");
            }

            let mut walker = walk_and_keep(&mut fixture, SyncMode::TwoWay, None);
            let removal = (file, PendingIntentKind::ApplyRemoteDelete);
            assert_eq!(fixture.queued_kinds().contains(&removal), goes, "{case}");
            let ends = question.filter(|_| goes).into_iter().collect::<Vec<_>>();
            assert_eq!(walker.take_questions_gone(), ends, "{case}");
        }
    }

    /// The cloud has a file whose name a synced folder has here, in other capitals. In a git
    /// repository it takes the place of the folder, as with the same capitals. Nothing is removed
    /// when the folder holds more than what synced, or while the user is asked. Each other
    /// folder stays, and the file gets a name of its own.
    #[test]
    fn a_cloud_file_takes_the_place_of_a_folder_in_other_capitals() {
        let branches = "app/.git/refs/heads/Lib";
        for (case, folder, goes, comes, gets_a_name) in [
            ("as it synced", branches, true, true, false),
            ("a branch that is gone", branches, false, true, false),
            ("a file that never synced", branches, false, false, true),
            ("a file that changed", branches, false, false, true),
            ("a question", branches, false, false, false),
            ("a folder of the user", "Lib", false, false, true),
        ] {
            let mut fixture = Fixture::new();
            if !crate::name_collision::folds_case_at(&fixture.local_root) {
                return;
            }
            let file = seed_synced_on_both_sides(&mut fixture, &format!("{folder}/one"), b"synced");
            let here = fixture.local_root.join(folder);
            let there = fixture.cloud_root.join(folder);
            std::fs::remove_dir_all(&there).expect("the folder goes");
            std::fs::write(there.with_file_name("lib"), b"a file").expect("the file");
            match case {
                "a file that never synced" => std::fs::write(here.join("two"), "new").expect("one"),
                "a file that changed" => std::fs::write(&file, "another text").expect("an edit"),
                "a question" => drop(ask_about(&mut fixture, &here, before_the_walk())),
                "a branch that is gone" => {
                    std::fs::remove_file(&file).expect("it is gone");
                    fixture
                        .state_db
                        .remove_sync_index(&file)
                        .expect("with its row");
                }
                _ => {}
            }
            walk_and_keep(&mut fixture, SyncMode::TwoWay, None);
            let queued = fixture.queued_kinds();
            let removal = (file, PendingIntentKind::ApplyRemoteDelete);
            assert_eq!(queued.contains(&removal), goes, "{case}");
            let download = (here.with_file_name("lib"), PendingIntentKind::Download);
            assert_eq!(queued.contains(&download), comes, "{case}");
            let copies = fixture.state_db.every_name_alias().expect("the names");
            assert_eq!(copies.len(), usize::from(gets_a_name), "{case}: {copies:?}");
        }
    }

    /// The cloud has the folder again, without one of its files, and the user was asked about a file
    /// that had its name. The walk of the folder queues no removal while an answer waits to act, and
    /// no download of a file over a folder here. An open question has no reason any more, so it ends,
    /// and the file goes.
    #[test]
    fn a_walk_removes_nothing_below_a_question_that_stays() {
        for (case, asked, answered, goes) in [
            ("no question", None, false, true),
            ("an open question", Some("lib"), false, true),
            ("an answer that waits", Some("lib"), true, false),
            ("an answer about a folder above", Some("top"), true, false),
            ("an answer about another folder", Some("other"), true, true),
        ] {
            let mut fixture = Fixture::new();
            let folder = if asked == Some("top") {
                "top/lib"
            } else {
                "lib"
            };
            let file = seed_synced_on_both_sides(&mut fixture, &format!("{folder}/one.txt"), b"1");
            seed_synced_on_both_sides(&mut fixture, &format!("{folder}/two.txt"), b"2");
            seed_synced_on_both_sides(&mut fixture, &format!("{folder}/sub/three.txt"), b"3");
            let there = fixture.cloud_root.join(folder);
            std::fs::remove_file(there.join("one.txt")).expect("the file goes");
            // A file takes the name of a folder in it.
            std::fs::remove_dir_all(there.join("sub")).expect("the folder goes");
            std::fs::write(there.join("sub"), b"a file").expect("the file");
            std::fs::write(there.join("new.txt"), b"new").expect("a new file");
            let below = fixture.local_root.join(folder);
            if let Some(name) = asked {
                let at = fixture.local_root.join(name);
                let id = ask_about(&mut fixture, &at, before_the_walk());
                if answered {
                    let choice = crate::type_mismatch::OPTION_PREFER_LOCAL;
                    (fixture.state_db.resolve_decision(id, choice, ts(0))).expect("the answer");
                }
            }
            let mut walker = walk_and_keep(&mut fixture, SyncMode::TwoWay, None);
            let removal = (file, PendingIntentKind::ApplyRemoteDelete);
            let queued = fixture.queued_kinds();
            assert_eq!(queued.contains(&removal), goes, "{case}");
            let [over, new] = ["sub", "new.txt"].map(|name| below.join(name));
            let download = PendingIntentKind::Download;
            assert_eq!(queued.contains(&(over, download)), goes, "{case}");
            assert!(queued.contains(&(new, download)), "{case}");
            let ends = usize::from(asked.is_some() && !answered);
            assert_eq!(walker.take_questions_gone().len(), ends, "{case}");
        }
    }

    /// The user made the folder of a synced file again, so the row says nothing about the file that
    /// is there, and each removal of it is refused. The user is asked, whichever side has the folder.
    #[test]
    fn a_row_that_vouches_for_no_file_is_a_question_and_no_removal() {
        for name in ["lib/one.txt", "lib"] {
            let mut fixture = Fixture::new();
            let file = seed_synced_on_both_sides(&mut fixture, "lib/one.txt", b"synced");
            let lib = fixture.local_root.join("lib");
            let another = Some("another folder".to_string());
            // Windows says nothing yet that tells a folder from another one.
            let this_one = crate::root_identity::what_tells_a_folder_inside(&lib)
                .or(Some("this folder".to_string()));
            let folders = &mut fixture.state_db;
            (folders.record_synced_folder_as(&lib, "lib-id", another, before_the_walk()))
                .expect("the folder that synced");
            (folders.record_synced_folder_as(&lib, "lib-id", this_one, ts(0)))
                .expect("the one that is there");
            let at = fixture.cloud_root.join(name);
            if name == "lib" {
                std::fs::remove_dir_all(&at).expect("the folder goes");
                std::fs::write(&at, b"a file").expect("the file");
            } else {
                std::fs::remove_file(&at).expect("the file goes");
                std::fs::create_dir(&at).expect("the folder");
                std::fs::write(at.join("new.txt"), b"new").expect("its file");
            }

            let mut walker = walk_and_keep(&mut fixture, SyncMode::TwoWay, None);
            let removal = (file, PendingIntentKind::ApplyRemoteDelete);
            assert!(!fixture.queued_kinds().contains(&removal), "{name}");
            let asked = walker.take_type_mismatches();
            let asked: Vec<PathBuf> = asked.into_iter().map(|(path, _)| path).collect();
            assert_eq!(asked, [fixture.local_root.join(name)], "{name}");
        }
    }

    #[test]
    fn a_folder_here_over_a_cloud_file_says_that_the_file_changed_only_when_the_row_can_tell() {
        // A cloud time, and whether the row holds the time of the cloud
        // file that it saw.
        for (case, cloud_body, cloud_time, row_has_the_time, changed) in [
            (
                "another size",
                &b"changed in the cloud"[..],
                ts(0),
                true,
                true,
            ),
            ("another time", &b"synced"[..], ts(5), true, true),
            (
                "a row with no cloud time",
                &b"synced"[..],
                ts(5),
                false,
                false,
            ),
        ] {
            let mut fixture = Fixture::new();
            let name = fixture.local_root.join("next.txt");
            std::fs::create_dir(&name).expect("the folder here");
            std::fs::write(name.join("inner.txt"), b"inner").expect("file");
            fixture
                .state_db
                .set_sync_index(
                    &name,
                    "",
                    6,
                    None,
                    row_has_the_time.then(|| ts(0)),
                    "op",
                    ts(0) - std::time::Duration::from_secs(60),
                )
                .expect("the row of the synced file");
            let cloud_file = fixture.cloud_root.join("next.txt");
            std::fs::write(&cloud_file, cloud_body).expect("the cloud file");
            std::fs::File::options()
                .write(true)
                .open(&cloud_file)
                .and_then(|file| file.set_modified(cloud_time))
                .expect("the time of the cloud file");

            let mut walker = walk_and_keep(&mut fixture, SyncMode::TwoWay, None);
            let asked = walker.take_type_mismatches();
            assert_eq!(asked.len(), 1, "{case}: {asked:?}");
            assert_eq!(asked[0].0, name, "{case}");
            assert_eq!(
                asked[0].1.first().map(|file| file.since),
                changed.then_some(crate::type_mismatch::Since::LastSync),
                "{case}"
            );
        }
    }

    #[test]
    fn a_cloud_folder_that_holds_a_disk_is_never_removed_as_a_folder() {
        // The disk is two folders down in the cloud folder. The folders
        // on the way to it stay whatever is removed from them, so a
        // removal of `parent` as a folder would come again at each
        // scan. The walk goes into the folder, and the file leaves.
        let mut fixture = Fixture::new();
        let synced = seed_synced_on_both_sides(&mut fixture, "parent/sub/synced.txt", b"synced");
        fixture.mount_disk_in_the_cloud("parent/sub/disk");
        std::fs::remove_dir_all(fixture.local_root.join("parent")).expect("removed here");
        fixture.run_walk(SyncMode::TwoWay);
        assert_eq!(
            fixture.queued_kinds(),
            vec![(synced, PendingIntentKind::Delete)]
        );

        // A mirror of this device: the cloud-only file goes, and no
        // removal names a folder that cannot leave.
        let mut fixture = Fixture::new();
        std::fs::create_dir_all(fixture.cloud_root.join("extra/sub")).expect("cloud folders");
        std::fs::write(fixture.cloud_root.join("extra/sub/only.txt"), b"cloud").expect("file");
        fixture.mount_disk_in_the_cloud("extra/sub/disk");
        fixture.run_walk(SyncMode::PushOnly);
        assert_eq!(
            fixture.queued_kinds(),
            vec![(
                fixture.local_root.join("extra/sub/only.txt"),
                PendingIntentKind::Delete
            )]
        );
    }

    #[test]
    fn a_file_here_does_not_take_the_name_of_a_cloud_folder_that_holds_a_disk() {
        // `parent` was a synced folder, a disk is mounted inside it in
        // the cloud folder, and this device put a file under the name.
        // The cloud folder cannot leave: its removal would "succeed"
        // with the folder still there, the upload of the file would
        // meet the folder, and the scan would start again, without end.
        for mode in [SyncMode::TwoWay, SyncMode::PushOnly] {
            let mut fixture = Fixture::new();
            seed_synced_on_both_sides(&mut fixture, "parent/disk/old.txt", b"old");
            fixture.mount_disk_in_the_cloud("parent/disk");
            let name = fixture.local_root.join("parent");
            std::fs::remove_dir_all(&name).expect("the folder goes");
            std::fs::write(&name, b"a file now").expect("the file");

            let mut walker = walk_and_keep(&mut fixture, mode, None);
            assert_eq!(fixture.queued_kinds(), vec![], "{mode:?}");
            let asked = walker.take_type_mismatches();
            if mode == SyncMode::TwoWay {
                assert_eq!(asked, vec![(name, Vec::new())], "the user decides");
            } else {
                assert_eq!(asked, Vec::new(), "the mirror waits");
            }
        }
    }

    #[test]
    fn a_name_whose_cloud_folder_cannot_be_looked_at_waits_for_a_later_walk() {
        // The list of the mounts of the host cannot be read for one
        // walk. Whether the cloud folder holds a disk is not known: a
        // removal would be wrong if it does, and a question to the user
        // would be wrong if it does not.
        let later = ts(0)
            + std::time::Duration::from_secs(
                vapor_shared::constants::engine::RECONCILE_UNREADABLE_RETRY_SECONDS,
            );
        type Case = (&'static str, SyncMode, fn(&mut Fixture));
        let cases: [Case; 4] = [
            (
                "a file here over a synced folder",
                SyncMode::TwoWay,
                |fixture| {
                    seed_synced_on_both_sides(fixture, "parent/old.txt", b"old");
                    let name = fixture.local_root.join("parent");
                    std::fs::remove_dir_all(&name).expect("the folder goes");
                    std::fs::write(&name, b"a file now").expect("the file");
                },
            ),
            (
                "a synced folder removed here",
                SyncMode::TwoWay,
                |fixture| {
                    seed_synced_on_both_sides(fixture, "parent/old.txt", b"old");
                    std::fs::remove_dir_all(fixture.local_root.join("parent")).expect("removed");
                },
            ),
            (
                "a file here over a cloud folder",
                SyncMode::PushOnly,
                |fixture| {
                    seed_synced_on_both_sides(fixture, "parent/old.txt", b"old");
                    let name = fixture.local_root.join("parent");
                    std::fs::remove_dir_all(&name).expect("the folder goes");
                    std::fs::write(&name, b"a file now").expect("the file");
                },
            ),
            (
                "a folder only in the cloud",
                SyncMode::PushOnly,
                |fixture| {
                    std::fs::create_dir_all(fixture.cloud_root.join("parent")).expect("folder");
                    std::fs::write(fixture.cloud_root.join("parent/only.txt"), b"cloud")
                        .expect("file");
                },
            ),
        ];
        for (case, mode, set_up) in cases {
            let mut fixture = Fixture::new();
            set_up(&mut fixture);
            fixture.cloud_mounts.set_unreadable(true);

            let mut walker = walk_and_keep(&mut fixture, mode, None);
            assert_eq!(fixture.queued_kinds(), vec![], "{case}: nothing now");
            assert_eq!(
                walker.take_type_mismatches(),
                Vec::new(),
                "{case}: no question"
            );
            let walked_later = fixture
                .state_db
                .lease_next_ready(later)
                .expect("lease")
                .map(|intent| (intent.path, intent.kind));
            assert_eq!(
                walked_later,
                Some((
                    fixture.local_root.clone(),
                    PendingIntentKind::ReconcileSubtree
                )),
                "{case}: the folder is walked again"
            );
        }
    }

    #[test]
    fn the_walk_names_the_type_mismatch_questions_whose_name_is_no_longer_a_file_against_a_folder()
    {
        fn put(path: &Path, folder: Option<bool>) {
            match folder {
                Some(true) => {
                    std::fs::create_dir_all(path.join("inner")).expect("folder");
                    std::fs::write(path.join("inner/x.txt"), b"x").expect("file in it");
                }
                Some(false) => std::fs::write(path, b"a file").expect("file"),
                None => {}
            }
        }
        // What is at the name here and in the cloud, as a folder or a
        // file, and whether the question still holds.
        let cases = [
            (
                "a file here, a folder in the cloud",
                Some(false),
                Some(true),
                true,
            ),
            (
                "a folder here, a file in the cloud",
                Some(true),
                Some(false),
                true,
            ),
            ("a file on both sides", Some(false), Some(false), false),
            ("a folder on both sides", Some(true), Some(true), false),
            ("no file here", None, Some(true), false),
            ("no folder in the cloud", Some(false), None, false),
            ("on neither side", None, None, false),
        ];
        let ask = |fixture: &mut Fixture, name: &Path| ask_about(fixture, name, before_the_walk());
        for (case, here, there, holds) in cases {
            let mut fixture = Fixture::new();
            let name = fixture.local_root.join("Top");
            put(&name, here);
            put(&fixture.cloud_root.join("Top"), there);
            let id = ask(&mut fixture, &name);
            let mut walker = walk_and_keep(&mut fixture, SyncMode::TwoWay, None);
            let gone = walker.take_questions_gone();
            assert_eq!(gone.is_empty(), holds, "{case}: {gone:?}");
            if !holds {
                assert_eq!(gone, vec![id], "{case}");
            }
        }

        // A name that the walk leaves out keeps its question, whatever
        // the side that it sees: an ignored name, and a cloud folder
        // that holds a disk.
        let mut fixture = Fixture::new();
        let ignored = fixture.local_root.join("node_modules");
        put(&ignored, Some(true));
        put(&fixture.cloud_root.join("node_modules"), Some(false));
        ask(&mut fixture, &ignored);
        let filter = Arc::new(
            crate::fs_events::SharedEventPathFilter::with_ignore_files_read(
                &fixture.local_root,
                crate::path_filter::EventPathFilterOptions::default(),
            ),
        );
        let mut walker = walk_and_keep(&mut fixture, SyncMode::TwoWay, Some(filter));
        assert_eq!(walker.take_questions_gone(), Vec::<i64>::new(), "ignored");

        // Not so for a file here whose name a hidden cloud folder has: the
        // walk tells that the file cannot go up.
        let mut fixture = Fixture::new();
        let name = fixture.local_root.join("build");
        put(&name, Some(false));
        put(&fixture.cloud_root.join("build"), Some(true));
        let id = ask(&mut fixture, &name);
        let filter = Arc::new(
            crate::fs_events::SharedEventPathFilter::with_ignore_files_read(
                &fixture.local_root,
                crate::path_filter::EventPathFilterOptions::default(),
            ),
        );
        let mut walker = walk_and_keep(&mut fixture, SyncMode::TwoWay, Some(filter));
        assert_eq!(
            walker.take_questions_gone(),
            vec![id],
            "a hidden cloud folder"
        );

        let mut fixture = Fixture::new();
        let name = fixture.local_root.join("Top");
        put(&name, Some(false));
        std::fs::create_dir_all(fixture.cloud_root.join("Top")).expect("cloud folder");
        fixture.mount_disk_in_the_cloud("Top");
        ask(&mut fixture, &name);
        let mut walker = walk_and_keep(&mut fixture, SyncMode::TwoWay, None);
        assert_eq!(walker.take_questions_gone(), Vec::<i64>::new(), "a disk");
    }

    /// A time before the walks of these tests read their listings.
    fn before_the_walk() -> SystemTime {
        ts(0) - std::time::Duration::from_secs(60)
    }

    /// Opens a `type-mismatch` question about `path`, asked at `at`.
    fn ask_about(fixture: &mut Fixture, path: &Path, at: SystemTime) -> i64 {
        fixture
            .state_db
            .create_decision(
                crate::type_mismatch::DECISION_KIND,
                crate::state_db::DecisionScope::Path,
                Some(path),
                "a file against a folder",
                &crate::type_mismatch::options(false),
                &serde_json::json!({}),
                at,
            )
            .expect("question")
    }

    #[test]
    fn the_second_look_keeps_a_type_mismatch_question_that_still_holds() {
        let mut fixture = Fixture::new();
        let root = fixture.local_root.clone();
        let held = cloud_folder_that_the_first_look_holds(&mut fixture);
        // In the same folder, `Top` is a file here and a folder in the
        // cloud. The second look compares `Pictures` only.
        std::fs::write(root.join("Top"), b"a file").expect("file");
        ask_about(&mut fixture, &root.join("Top"), before_the_walk());
        let mut walker = walk_listing(
            &mut fixture,
            vec![
                held,
                remote_entry_with_id("Top", RemoteEntryKind::Directory, 0, "id-top"),
            ],
            SyncMode::TwoWay,
        );
        assert_eq!(
            fixture.state_db.name_carries().expect("read").len(),
            1,
            "the second look ran"
        );
        assert_eq!(walker.take_questions_gone(), Vec::<i64>::new());
    }

    /// The cloud renamed the synced `Photos` to `Pictures`, and this
    /// device moved it into `Albums/Pics`: the first look at the root
    /// holds the cloud entry, which this returns.
    fn cloud_folder_that_the_first_look_holds(fixture: &mut Fixture) -> RemoteEntry {
        let root = fixture.local_root.clone();
        seed_synced(fixture, "Photos/a.jpg", b"123", Some("id-a"));
        fixture
            .state_db
            .record_synced_folder(&root.join("Photos"), "id-photos", before_the_walk())
            .expect("folder row");
        std::fs::create_dir(root.join("Albums")).expect("folder");
        std::fs::rename(root.join("Photos"), root.join("Albums/Pics")).expect("moved here");
        remote_entry_with_id("Pictures", RemoteEntryKind::Directory, 0, "id-photos")
    }

    /// The second look reads a few names of the folder, and says nothing of the others.
    #[test]
    fn the_second_look_leaves_the_question_about_the_names_as_it_is() {
        let mut fixture = Fixture::new();
        let held = cloud_folder_that_the_first_look_holds(&mut fixture);
        let long = "l".repeat(256);
        let mut walker = walk_listing(
            &mut fixture,
            vec![held, remote_file(&long, 3)],
            SyncMode::TwoWay,
        );
        assert!(walker.second_look, "the second look ran");
        let told = walker.take_folder_names();
        assert_eq!(told.len(), 1, "{told:?}");
        assert_eq!(told[0].names[0].name, long);
    }

    /// The cloud renamed a folder that the user removed here. The first look holds it, and the
    /// second one compares it for the first time, with every name in it.
    #[test]
    fn the_second_look_tells_of_the_names_in_a_folder_that_the_first_one_held() {
        let mut fixture = Fixture::new();
        let root = fixture.local_root.clone();
        seed_synced(&mut fixture, "Photos/a.jpg", b"123", Some("id-a"));
        fixture
            .state_db
            .record_synced_folder(&root.join("Photos"), "id-photos", before_the_walk())
            .expect("folder row");
        std::fs::remove_dir_all(root.join("Photos")).expect("the user removes it");
        let long = "l".repeat(256);
        let inside = RemoteEntry {
            path: RemotePath::new(format!("Pictures/{long}")).expect("path"),
            ..remote_file(&long, 3)
        };
        let mut walker = walk_listing(
            &mut fixture,
            vec![
                remote_entry_with_id("Pictures", RemoteEntryKind::Directory, 0, "id-photos"),
                inside,
            ],
            SyncMode::TwoWay,
        );
        assert!(walker.second_look, "the first look held the folder");
        let told = walker.take_folder_names();
        let folders: Vec<_> = told.iter().map(|told| &told.folder).collect();
        assert_eq!(folders, [&root.join("Pictures")], "{told:?}");
    }

    #[test]
    fn the_second_look_counts_for_a_change_of_a_held_name_and_of_no_other() {
        let mut fixture = Fixture::new();
        let root = fixture.local_root.clone();
        let held = cloud_folder_that_the_first_look_holds(&mut fixture);
        let provider: Arc<dyn Provider> = Arc::new(ListingProvider {
            entries: vec![held],
        });
        let mut walker = ReconcileWalker::new(&root, &root, None);
        let page = crate::provider_jobs::order_ticket();
        // One folder for each step, so that the second look is not over
        // when the step that starts it ends.
        let mut steps = 0;
        while !walker.second_look {
            assert!(steps < 64, "the walk looks at the root again");
            steps += 1;
            let done = walker
                .process(
                    provider.clone(),
                    &ProviderCallMode::Inline,
                    SyncMode::TwoWay,
                    &mut fixture.state_db,
                    8,
                    ts(0),
                    &|| false,
                )
                .expect("walk step");
            assert!(!done, "the second look is still to come");
        }

        // The walk lists the root once more, and compares `Pictures`
        // there. The cloud changed `Docs` after the first look: no
        // listing of this walk compares it, so it needs another walk.
        assert!(walker.will_list(&root.join("Pictures"), page));
        assert!(walker.will_list(&root.join("Pictures/2026"), page));
        assert!(!walker.will_list(&root.join("Docs"), page));
        assert!(!walker.will_list(&root, page));
    }

    #[cfg(unix)]
    #[test]
    fn a_link_at_the_name_of_a_cloud_folder_keeps_its_type_mismatch_question() {
        // The executor counts a link as a file above a download, and
        // asks about it.
        let mut fixture = Fixture::new();
        let root = fixture.local_root.clone();
        std::fs::write(root.join("target.txt"), b"t").expect("target");
        std::os::unix::fs::symlink(root.join("target.txt"), root.join("Top")).expect("link");
        std::fs::create_dir_all(fixture.cloud_root.join("Top")).expect("cloud folder");
        std::fs::write(fixture.cloud_root.join("Top/new.txt"), b"n").expect("cloud file");
        ask_about(&mut fixture, &root.join("Top"), before_the_walk());
        let mut walker = walk_and_keep(&mut fixture, SyncMode::TwoWay, None);
        assert_eq!(walker.take_questions_gone(), Vec::<i64>::new());
    }

    /// A link to a folder: a symbolic link, and on Windows a junction,
    /// which needs no privilege.
    fn link_to_folder(target: &Path, link: &Path) {
        #[cfg(unix)]
        std::os::unix::fs::symlink(target, link).expect("a symbolic link");
        #[cfg(windows)]
        {
            let made = std::process::Command::new("cmd")
                .args(["/C", "mklink", "/J"])
                .arg(link)
                .arg(target)
                .output()
                .expect("mklink");
            assert!(made.status.success(), "{made:?}");
        }
    }

    /// The walk never lists the folder that a link leads to, also when
    /// the walk starts at the link. The local root can be reached
    /// through a link itself: the files in it sync.
    #[test]
    fn a_walk_enters_no_link_below_the_root() {
        use PendingIntentKind::{ApplyRemoteDelete, Delete, Upload};
        for root_is_a_link in [false, true] {
            for (mode, of_the_link, of_the_file) in [
                (SyncMode::TwoWay, None, Upload),
                (
                    SyncMode::PullOnly,
                    Some(ApplyRemoteDelete),
                    ApplyRemoteDelete,
                ),
                (SyncMode::PushOnly, Some(Delete), Upload),
            ] {
                let mut fixture = Fixture::new();
                let outside = fixture.local_root.with_file_name("outside");
                std::fs::create_dir(&outside).expect("a folder outside");
                std::fs::write(outside.join("mine.txt"), b"mine").expect("a file outside");
                if root_is_a_link {
                    let alias = fixture.local_root.with_file_name("alias");
                    link_to_folder(&fixture.local_root, &alias);
                    fixture.local_root = alias;
                }
                let root = fixture.local_root.clone();
                let docs = root.join("Docs");
                link_to_folder(&outside, &docs);
                std::fs::write(root.join("plain.txt"), b"plain").expect("a file here");
                std::fs::create_dir(fixture.cloud_root.join("Docs")).expect("cloud folder");
                std::fs::write(fixture.cloud_root.join("Docs").join("cloud.txt"), b"cloud")
                    .expect("cloud file");

                let case = format!("{mode:?}, the root is a link: {root_is_a_link}");
                let mut walker = walk_and_keep(&mut fixture, mode, None);
                let asked = walker.take_links_in_the_way();
                if mode == SyncMode::TwoWay {
                    assert_eq!(asked, [(docs.clone(), true)], "{case}");
                } else {
                    assert_eq!(asked, [], "{case}");
                }
                let mut wanted: Vec<_> = of_the_link
                    .map(|kind| (docs.clone(), kind))
                    .into_iter()
                    .collect();
                wanted.push((root.join("plain.txt"), of_the_file));
                assert_eq!(fixture.queued_kinds(), wanted, "{case}");

                let mut at_the_link =
                    ReconcileWalker::new(&root, &docs, None).with_volumes(fixture.volumes());
                walk_to_the_end(&mut fixture, &mut at_the_link, mode);
                assert_eq!(fixture.queued_kinds(), [], "{case}");
            }
        }
    }

    #[test]
    fn a_type_mismatch_question_newer_than_the_cloud_listing_stays() {
        // No file here any more, and the cloud folder is there: the
        // question no longer holds. A question asked after the listing
        // was read can be about a cloud folder that the listing is too
        // old to show, so only an older one goes.
        for (asked, goes) in [
            (ts(0), false),
            (ts(0) - std::time::Duration::from_millis(1), true),
        ] {
            let mut fixture = Fixture::new();
            std::fs::create_dir_all(fixture.cloud_root.join("Top")).expect("cloud folder");
            let name = fixture.local_root.join("Top");
            let id = ask_about(&mut fixture, &name, asked);
            let mut walker = walk_and_keep(&mut fixture, SyncMode::TwoWay, None);
            let gone = walker.take_questions_gone();
            assert_eq!(gone, if goes { vec![id] } else { vec![] }, "goes: {goes}");
        }
    }

    #[test]
    fn a_type_mismatch_question_goes_when_the_name_above_it_is_not_a_folder_on_both_sides() {
        // The question is about `A/Top`. Each case says what `A` is
        // here and in the cloud, and whether the question can hold.
        let cases: [(&str, Option<bool>, Option<bool>, bool); 4] = [
            ("on neither side", None, None, false),
            ("a folder here only", Some(true), None, false),
            (
                "a file here, a folder in the cloud",
                Some(false),
                Some(true),
                false,
            ),
            ("a folder on both sides", Some(true), Some(true), true),
        ];
        for (case, here, there, holds) in cases {
            let mut fixture = Fixture::new();
            for (side, kind) in [
                (fixture.local_root.clone(), here),
                (fixture.cloud_root.clone(), there),
            ] {
                match kind {
                    Some(true) => std::fs::create_dir_all(side.join("A")).expect("folder"),
                    Some(false) => std::fs::write(side.join("A"), b"a file").expect("file"),
                    None => {}
                }
            }
            // Where `A` is a folder on both sides, `A/Top` is a file here
            // and a folder in the cloud.
            if holds {
                std::fs::write(fixture.local_root.join("A/Top"), b"a file").expect("file");
                std::fs::create_dir_all(fixture.cloud_root.join("A/Top")).expect("cloud folder");
            }
            let name = fixture.local_root.join("A/Top");
            let id = ask_about(&mut fixture, &name, before_the_walk());
            let mut walker = walk_and_keep(&mut fixture, SyncMode::TwoWay, None);
            let gone = walker.take_questions_gone();
            assert_eq!(gone, if holds { vec![] } else { vec![id] }, "{case}");
        }
    }

    #[test]
    fn a_name_that_this_device_hides_keeps_its_mark_when_the_cloud_leaves_it_out_too() {
        // `node_modules` is under a rule on this device, and a disk is
        // mounted at it in the cloud folder. A file removed under the
        // rule was not removed from sync. With no mark on its row, the
        // cloud copy would leave when the rule and the disk are gone.
        for removed_under_the_rule in [false, true] {
            let mut fixture = Fixture::new();
            let kept = seed_synced_on_both_sides(&mut fixture, "node_modules/kept.txt", b"kept");
            fixture.mount_disk_in_the_cloud("node_modules");
            if removed_under_the_rule {
                std::fs::remove_dir_all(fixture.local_root.join("node_modules")).expect("removed");
            }
            let filter = Arc::new(
                crate::fs_events::SharedEventPathFilter::with_ignore_files_read(
                    &fixture.local_root,
                    crate::path_filter::EventPathFilterOptions::default(),
                ),
            );
            walk_and_keep(&mut fixture, SyncMode::TwoWay, Some(filter));
            assert_eq!(fixture.queued_kinds(), vec![]);
            assert!(
                fixture
                    .state_db
                    .sync_index_was_hidden(&kept)
                    .expect("the row"),
                "removed under the rule: {removed_under_the_rule}"
            );
        }
    }

    #[test]
    fn a_disk_that_left_since_the_listing_does_not_make_another_spelling_local_only() {
        // The cloud folder folds names, and its listing left `docs`
        // out. The disk went before the folder was compared, so the
        // provider now says that nothing is left out. The listing says
        // nothing of what the disk hid: `Docs` of this device is not a
        // folder that only this device has.
        for mode in [SyncMode::PullOnly, SyncMode::TwoWay, SyncMode::PushOnly] {
            let mut fixture = Fixture::with_cloud_names(CaseSensitivity::Insensitive);
            let kept = seed_synced(&mut fixture, "Docs/kept.txt", b"kept", None);
            let root = fixture.local_root.clone();
            let mut walker =
                ReconcileWalker::new(&root, &root, None).with_volumes(fixture.volumes());
            walker
                .compare_directory(
                    mode,
                    &mut fixture.state_db,
                    &root,
                    CloudFolder {
                        entries: Vec::new(),
                        unsyncable: Vec::new(),
                        left_out: vec!["docs".to_string()],
                        left_out_folds_names: true,
                        twins: Vec::new(),
                        listed: 0,
                    },
                    ts(0),
                    ts(0),
                )
                .expect("compare");
            assert_eq!(fixture.queued_kinds(), vec![], "{mode:?}");
            assert_eq!(walker.stats().mirror_deletes, 0, "{mode:?}");
            assert!(
                fixture.state_db.sync_index(&kept).expect("row").is_some(),
                "{mode:?}: the row is forgotten"
            );
        }
    }

    #[test]
    fn a_cloud_folder_on_a_disk_is_handed_over_as_a_folder_left_out() {
        let mut fixture = Fixture::new();
        seed_synced_on_both_sides(&mut fixture, "docs/kept.txt", b"kept");
        fixture.mount_disk_in_the_cloud("docs");
        let mut walker = ReconcileWalker::new(&fixture.local_root, &fixture.local_root, None)
            .with_volumes(fixture.volumes());
        let done = walker
            .process(
                fixture.provider.clone(),
                &ProviderCallMode::Inline,
                SyncMode::TwoWay,
                &mut fixture.state_db,
                8,
                ts(0),
                &|| true,
            )
            .expect("walk step");
        assert!(done);
        assert_eq!(
            walker.take_other_volume_dirs(),
            vec![(fixture.local_root.join("docs"), DiskSide::Cloud)],
            "the disk is in the cloud folder, not on this device"
        );

        // A walk that starts under the folder asks the cloud nothing.
        let inside = fixture.local_root.join("docs");
        let mut walker = ReconcileWalker::new(&fixture.local_root, &inside, None)
            .with_volumes(fixture.volumes());
        let done = walker
            .process(
                fixture.provider.clone(),
                &ProviderCallMode::Inline,
                SyncMode::PullOnly,
                &mut fixture.state_db,
                8,
                ts(0),
                &|| true,
            )
            .expect("walk step");
        assert!(done);
        assert_eq!(walker.stats().directories_compared, 0);
        assert_eq!(
            walker.take_other_volume_dirs(),
            vec![(inside, DiskSide::Cloud)]
        );
        assert_eq!(fixture.queued_kinds(), vec![]);
    }

    #[test]
    fn a_spelling_of_the_cloud_waits_for_work_that_runs_under_the_local_one() {
        let mut fixture = Fixture::with_cloud_names(CaseSensitivity::Insensitive);
        if !crate::name_collision::folds_case_at(&fixture.local_root) {
            // Two names are two folders on this volume: there is no
            // spelling to take from the cloud.
            return;
        }
        // The folder is synced as `docs`, and the cloud holds it as
        // `Docs` now.
        let (local, cloud) = (fixture.local_root.clone(), fixture.cloud_root.clone());
        std::fs::create_dir_all(local.join("docs")).expect("folder");
        std::fs::write(local.join("docs/kept.txt"), b"kept").expect("file");
        std::fs::create_dir_all(cloud.join("Docs")).expect("cloud folder");
        std::fs::write(cloud.join("Docs/kept.txt"), b"kept").expect("cloud file");
        fixture
            .state_db
            .set_sync_index(
                &local.join("docs/kept.txt"),
                "hash",
                4,
                None,
                Some(ts(0)),
                "op",
                ts(0) - std::time::Duration::from_secs(60),
            )
            .expect("index");
        // A download of another file of the folder is in work. It was
        // planned under the spelling of this device, and writes its
        // row there when it ends.
        fixture
            .state_db
            .enqueue_intent(
                &local.join("docs/new.bin"),
                PendingIntentKind::Download,
                ts(0),
            )
            .expect("enqueue");
        let in_work = fixture
            .state_db
            .lease_next_ready(ts(0))
            .expect("lease")
            .expect("the download");
        let stored_names = |folder: &Path| -> Vec<String> {
            std::fs::read_dir(folder)
                .expect("read the folder")
                .flatten()
                .map(|entry| entry.file_name().to_string_lossy().into_owned())
                .collect()
        };
        let has_row = |fixture: &Fixture, name: &str| {
            fixture
                .state_db
                .sync_index(&fixture.local_root.join(name))
                .expect("row")
                .is_some()
        };

        // Two walks while the download runs: the rename waits, nothing
        // of the folder is compared, and one walk of the folder above
        // is in the queue for a later time.
        for _ in 0..2 {
            let mut walker = whole_scope_walker(&fixture);
            walk_to_the_end(&mut fixture, &mut walker, SyncMode::TwoWay);
            assert_eq!(
                walker.take_entries_left_out(),
                vec![local.join("docs"), local.join("Docs")],
                "nothing in the folder is looked at"
            );
            assert_eq!(stored_names(&local), vec!["docs"], "the rename waits");
            assert!(has_row(&fixture, "docs/kept.txt") && !has_row(&fixture, "Docs/kept.txt"));
            let queued: Vec<_> = fixture
                .state_db
                .list_queue_intents(16)
                .expect("queue")
                .into_iter()
                .filter(|intent| intent.id != in_work.id)
                .map(|intent| (intent.path, intent.kind))
                .collect();
            assert_eq!(
                queued,
                vec![(local.clone(), PendingIntentKind::ReconcileSubtree)]
            );
        }
        let just_before = ts(0) + SPELLING_WAIT_SHORTEST - std::time::Duration::from_millis(1);
        assert!(
            fixture
                .state_db
                .lease_next_ready(just_before)
                .expect("lease")
                .is_none(),
            "the next walk is not due at once"
        );

        // The download ended, and the walk that waited is due. It
        // takes the spelling of the cloud, the rows follow, and it
        // asks for no other walk.
        assert!(
            fixture
                .state_db
                .complete_leased(in_work.id)
                .expect("complete")
        );
        let walk = fixture
            .state_db
            .lease_next_ready(ts(0) + SPELLING_WAIT_SHORTEST)
            .expect("lease")
            .expect("the walk that waited");
        assert_eq!(walk.kind, PendingIntentKind::ReconcileSubtree);
        fixture.run_walk(SyncMode::TwoWay);
        assert!(fixture.state_db.complete_leased(walk.id).expect("complete"));
        assert_eq!(stored_names(&local), vec!["Docs"]);
        assert!(has_row(&fixture, "Docs/kept.txt") && !has_row(&fixture, "docs/kept.txt"));
        assert!(
            fixture
                .state_db
                .list_queue_intents(16)
                .expect("queue")
                .iter()
                .all(|intent| intent.kind != PendingIntentKind::ReconcileSubtree),
            "no walk is asked for when no work is in the way"
        );
    }

    #[test]
    fn the_holder_pass_says_that_it_compared_its_one_name_only() {
        let mut fixture = Fixture::new();
        let root = fixture.local_root.clone();
        folder_with_a_cloud_file(&fixture, "Moved");
        folder_with_a_cloud_file(&fixture, "other");
        let moved = root.join("Moved");
        let mut walker = ReconcileWalker::new(&root, &moved, None)
            .with_volumes(fixture.volumes())
            .with_holder_pass();
        walk_to_the_end(&mut fixture, &mut walker, SyncMode::TwoWay);

        // The pass in the folder above compares the folded name of the
        // folder, and no other entry there; the folder is compared in
        // whole.
        let verdicts = walker.take_spelling_verdicts();
        let compared_in = |directory: &Path| {
            &verdicts
                .iter()
                .find(|verdict| verdict.directory == directory)
                .expect("a verdict")
                .compared
        };
        assert!(
            matches!(
                compared_in(&root),
                crate::spelling_waits::Compared::Names(names)
                    if names == &BTreeSet::from(["moved".to_string()])
            ),
            "{:?}",
            compared_in(&root)
        );
        assert!(matches!(
            compared_in(&moved),
            crate::spelling_waits::Compared::Every
        ));
    }

    #[test]
    fn a_spelling_of_both_sides_waits_for_work_that_runs_under_the_spelling_of_the_rows() {
        let mut fixture = Fixture::with_cloud_names(CaseSensitivity::Insensitive);
        if !crate::name_collision::folds_case_at(&fixture.local_root) {
            // Three names are three folders on this volume.
            return;
        }
        // The folder is synced as `docs`. This device calls it `DOCS`
        // now, and the cloud `Docs`.
        let (local, cloud) = (fixture.local_root.clone(), fixture.cloud_root.clone());
        std::fs::create_dir_all(local.join("DOCS")).expect("folder");
        std::fs::write(local.join("DOCS/kept.txt"), b"kept").expect("file");
        std::fs::write(local.join("DOCS/a.txt"), b"new").expect("file");
        std::fs::create_dir_all(cloud.join("Docs")).expect("cloud folder");
        std::fs::write(cloud.join("Docs/kept.txt"), b"kept").expect("cloud file");
        fixture
            .state_db
            .set_sync_index(
                &local.join("docs/kept.txt"),
                "hash",
                4,
                None,
                Some(ts(0)),
                "op",
                ts(0) - std::time::Duration::from_secs(60),
            )
            .expect("index");
        // An upload of a file of the folder is in work. It was planned
        // under the spelling of the rows, and writes its row there when
        // it ends.
        fixture
            .state_db
            .enqueue_intent(&local.join("docs/a.txt"), PendingIntentKind::Upload, ts(0))
            .expect("enqueue");
        let in_work = fixture
            .state_db
            .lease_next_ready(ts(0))
            .expect("lease")
            .expect("the upload");
        let has_row = |fixture: &Fixture, name: &str| {
            fixture
                .state_db
                .sync_index(&fixture.local_root.join(name))
                .expect("row")
                .is_some()
        };
        let queued = |fixture: &Fixture| -> Vec<(PathBuf, PendingIntentKind)> {
            fixture
                .state_db
                .list_queue_intents(16)
                .expect("queue")
                .into_iter()
                .filter(|intent| intent.id != in_work.id)
                .map(|intent| (intent.path, intent.kind))
                .collect()
        };

        // While the upload runs, the rows stay, nothing of the folder is
        // compared, and one walk of the folder above is in the queue
        // for a later time.
        let mut walker = whole_scope_walker(&fixture);
        walk_to_the_end(&mut fixture, &mut walker, SyncMode::TwoWay);
        assert_eq!(
            walker.take_entries_left_out(),
            vec![local.join("DOCS"), local.join("Docs"), local.join("docs")],
            "nothing in the folder is looked at"
        );
        assert!(has_row(&fixture, "docs/kept.txt") && !has_row(&fixture, "Docs/kept.txt"));
        assert_eq!(
            queued(&fixture),
            vec![(local.clone(), PendingIntentKind::ReconcileSubtree)]
        );

        // The upload ended and wrote its row under the spelling of the
        // rows, and the walk that waited is due. The rows, that one
        // too, move to the cloud's spelling, and the spelling of this
        // device goes to the cloud.
        std::fs::write(cloud.join("Docs/a.txt"), b"new").expect("the upload landed");
        fixture
            .state_db
            .set_sync_index(
                &local.join("docs/a.txt"),
                "hash-new",
                3,
                None,
                Some(ts(0)),
                "op",
                ts(0),
            )
            .expect("the row of the upload");
        assert!(
            fixture
                .state_db
                .complete_leased(in_work.id)
                .expect("complete")
        );
        let walk = fixture
            .state_db
            .lease_next_ready(ts(0) + SPELLING_WAIT_SHORTEST)
            .expect("lease")
            .expect("the walk that waited");
        assert_eq!(walk.kind, PendingIntentKind::ReconcileSubtree);
        fixture.run_walk(SyncMode::TwoWay);
        assert!(fixture.state_db.complete_leased(walk.id).expect("complete"));
        for name in ["kept.txt", "a.txt"] {
            assert!(
                has_row(&fixture, &format!("Docs/{name}"))
                    && !has_row(&fixture, &format!("docs/{name}")),
                "{name}"
            );
        }
        assert!(
            queued(&fixture).contains(&(local.join("Docs"), PendingIntentKind::Delete)),
            "the spelling of this device goes to the cloud: {:?}",
            queued(&fixture)
        );
    }

    #[test]
    fn a_name_left_out_in_the_cloud_keeps_its_rows_under_every_spelling_of_the_folder() {
        let mut fixture = Fixture::new();
        let folds = crate::name_collision::folds_case_at(&fixture.local_root);
        // The index holds the folder as `Docs`, from before a rename
        // by spelling that the walk has not settled yet.
        let row = fixture.local_root.join("Docs/kept.txt");
        fixture
            .state_db
            .set_sync_index(
                &row,
                "hash",
                4,
                None,
                Some(ts(0)),
                "op",
                ts(0) - std::time::Duration::from_secs(60),
            )
            .expect("index");
        std::fs::create_dir_all(fixture.local_root.join("docs")).expect("folder");
        std::fs::write(fixture.local_root.join("docs/kept.txt"), b"kept").expect("file");
        std::fs::create_dir_all(fixture.cloud_root.join("docs")).expect("cloud folder");
        fixture.mount_disk_in_the_cloud("docs");

        fixture.run_walk(SyncMode::TwoWay);
        assert_eq!(fixture.queued_kinds(), vec![]);
        // Where `Docs` and `docs` are one folder, the rows are those
        // of the folder that is out of sight, and they stay. Where
        // they are two folders, `Docs` is on neither side.
        assert_eq!(
            fixture.state_db.sync_index(&row).expect("row").is_some(),
            folds
        );
    }

    /// Google Drive holds a file and a folder of one name, and its listing
    /// shows one of them. The synced one of the two did not leave the
    /// cloud, whether a rule hides the one that is shown or not: nothing is
    /// removed here.
    #[test]
    fn a_synced_entry_behind_another_object_of_its_name_did_not_leave_the_cloud() {
        let folder = |name: &str| RemoteEntry {
            kind: RemoteEntryKind::Directory,
            ..remote_file(name, 0)
        };
        for rules in [&["build/"][..], &[]] {
            let mut fixture = Fixture::new();
            let file = seed_synced(&mut fixture, "build", b"a script", None);
            let mut walker = walk_listing_under_rules(
                &mut fixture,
                vec![folder("build"), remote_file("build", 8)],
                SyncMode::TwoWay,
                rules,
            );
            assert_eq!(fixture.queued_kinds(), vec![], "{rules:?}");
            assert!(!fixture.state_db.sync_index_was_hidden(&file).expect("mark"));
            // Of two that a rule does not touch, the user is asked.
            let asked = walker.take_type_mismatches().len();
            assert_eq!(asked, usize::from(rules.is_empty()), "{rules:?}");
        }

        let mut fixture = Fixture::new();
        seed_synced(&mut fixture, "photos/a.jpg", b"a photo", None);
        let mut walker = walk_listing(
            &mut fixture,
            vec![remote_file("photos", 3), folder("photos")],
            SyncMode::TwoWay,
        );
        assert_eq!(fixture.queued_kinds(), vec![]);
        assert_eq!(walker.take_type_mismatches().len(), 1);
    }

    /// A cloud whose root lists the folder `docs`, and whose listing of
    /// `docs` says that the folder is left out: a disk was mounted
    /// over it between the two listings. `leaves_out` still says no,
    /// from a reading of the mounts that is older than the disk.
    struct DiskArrivesBetweenListings;

    impl Provider for DiskArrivesBetweenListings {
        fn name(&self) -> &'static str {
            "disk-arrives"
        }
        fn capabilities(&self) -> vapor_providers::ProviderCapabilities {
            vapor_providers::inert_stub_provider().capabilities()
        }
        fn ensure_cloud_root(&self, _: &str) -> Result<(), ProviderError> {
            Ok(())
        }
        fn take_cloud_root(
            &self,
            _: &str,
            _identity: Option<&str>,
        ) -> Result<Option<String>, ProviderError> {
            Ok(None)
        }
        fn enumerate(&self, directory: &RemotePath) -> Result<Vec<RemoteEntry>, ProviderError> {
            Ok(if directory.is_root() {
                vec![RemoteEntry {
                    kind: RemoteEntryKind::Directory,
                    ..remote_file("docs", 0)
                }]
            } else {
                Vec::new()
            })
        }
        fn enumerate_with_left_out(
            &self,
            directory: &RemotePath,
        ) -> Result<(vapor_providers::RemoteListing, vapor_providers::LeftOut), ProviderError>
        {
            Ok((
                self.enumerate_with_unsyncable(directory)?,
                vapor_providers::LeftOut {
                    names: Vec::new(),
                    directory: !directory.is_root(),
                    folds_names: false,
                },
            ))
        }
        fn stat(&self, _: &RemotePath) -> Result<Option<RemoteEntry>, ProviderError> {
            Ok(None)
        }
        fn content_hash(&self, _: &RemotePath) -> Result<String, ProviderError> {
            Err(ProviderError::not_found("no content"))
        }
        fn begin_upload(
            &self,
            _: vapor_providers::UploadRequest,
        ) -> Result<Box<dyn vapor_providers::TransferSession>, ProviderError> {
            Err(ProviderError::not_found("no upload"))
        }
        fn begin_download(
            &self,
            _: vapor_providers::DownloadRequest,
        ) -> Result<Box<dyn vapor_providers::TransferSession>, ProviderError> {
            Err(ProviderError::not_found("no download"))
        }
        fn delete(
            &self,
            _: &RemotePath,
            _: &str,
            _seen: Option<&vapor_providers::RemoteEntry>,
        ) -> Result<vapor_providers::DeleteOutcome, ProviderError> {
            Ok(vapor_providers::DeleteOutcome::Removed)
        }
        fn poll_changes(
            &self,
            _: Option<&str>,
            _: usize,
        ) -> Result<vapor_providers::ChangesPoll, ProviderError> {
            Err(ProviderError::not_found("no feed"))
        }
    }

    #[test]
    fn a_listing_that_says_its_folder_is_left_out_is_no_empty_folder() {
        // An empty answer would read as a folder that the cloud
        // emptied: a deletion to apply in `two-way`, and content that
        // a `pull-only` mirror removes.
        for mode in [SyncMode::TwoWay, SyncMode::PullOnly, SyncMode::PushOnly] {
            let mut fixture = Fixture::new();
            let kept = seed_synced(&mut fixture, "docs/kept.txt", b"kept", None);
            let provider: Arc<dyn Provider> = Arc::new(DiskArrivesBetweenListings);
            let mut walker = ReconcileWalker::new(&fixture.local_root, &fixture.local_root, None);
            for _ in 0..8 {
                if walker
                    .process(
                        provider.clone(),
                        &ProviderCallMode::Inline,
                        mode,
                        &mut fixture.state_db,
                        8,
                        ts(0),
                        &|| true,
                    )
                    .expect("the walk does not fail")
                {
                    break;
                }
            }
            assert_eq!(fixture.queued_kinds(), vec![], "{mode:?}");
            assert_eq!(
                walker.take_other_volume_dirs(),
                vec![(fixture.local_root.join("docs"), DiskSide::Cloud)],
                "{mode:?}"
            );
            assert!(
                fixture.state_db.sync_index(&kept).expect("row").is_some(),
                "{mode:?}"
            );
        }
    }

    /// A file on both sides with one byte count, and a row for it that
    /// holds no local time: an upload wrote the row for the bytes that
    /// it sent, while the file here was already another one.
    fn seed_a_row_with_no_local_time(fixture: &mut Fixture, cloud_time: SystemTime) -> PathBuf {
        let path = fixture.local_root.join("notes/report.txt");
        std::fs::create_dir_all(path.parent().expect("parent")).expect("folder");
        std::fs::write(&path, b"the version of now").expect("local");
        let cloud_file = fixture.cloud_root.join("notes/report.txt");
        std::fs::create_dir_all(cloud_file.parent().expect("parent")).expect("cloud folder");
        std::fs::write(&cloud_file, b"an older version!!").expect("cloud");
        std::fs::File::options()
            .write(true)
            .open(&cloud_file)
            .and_then(|file| file.set_modified(cloud_time))
            .expect("the time of the cloud copy");
        fixture
            .state_db
            .set_sync_index(
                &path,
                "hash-of-the-older-version",
                18,
                None,
                Some(ts(0)),
                "op",
                ts(0) - std::time::Duration::from_secs(60),
            )
            .expect("index");
        path
    }

    #[test]
    fn a_row_with_no_local_time_does_not_vouch_for_the_file() {
        // The sizes are equal, and the cloud copy is what the row last
        // saw. Only the content says that this device changed the
        // file, so the pair goes to the planner, which hashes it.
        // Taken for "not touched", the older version stays in the
        // cloud for good, and no later scan finds it.
        let mut fixture = Fixture::new();
        let path = seed_a_row_with_no_local_time(&mut fixture, ts(0));
        fixture.run_walk(SyncMode::TwoWay);
        assert_eq!(
            fixture.queued_kinds(),
            vec![(path, PendingIntentKind::Upload)]
        );

        // The mirror modes compare the pair too, each in its direction.
        // A transfer counts its revert when it lands.
        for (mode, kind) in [
            (SyncMode::PushOnly, PendingIntentKind::Upload),
            (SyncMode::PullOnly, PendingIntentKind::Download),
        ] {
            let mut fixture = Fixture::new();
            let path = seed_a_row_with_no_local_time(&mut fixture, ts(0));
            let stats = fixture.run_walk(mode);
            assert_eq!(fixture.queued_kinds(), vec![(path, kind)], "{mode:?}");
            assert_eq!(stats.mirror_reverts, 0, "{mode:?}");
        }
    }

    #[test]
    fn a_row_with_no_local_time_never_lets_the_cloud_copy_replace_the_file() {
        // The cloud copy changed too. With no time for the local file,
        // the row cannot say that only the cloud changed: a download
        // would write the cloud's version over a version of this
        // device that never went up. The pair goes to the upload
        // planner, which knows the last synced hash and keeps both.
        let mut fixture = Fixture::new();
        let path = seed_a_row_with_no_local_time(&mut fixture, ts(5_000));
        fixture.run_walk(SyncMode::TwoWay);
        assert_eq!(
            fixture.queued_kinds(),
            vec![(path, PendingIntentKind::Upload)]
        );
    }

    #[test]
    fn a_row_with_a_local_time_still_passes_on_the_quick_check() {
        // The other half: a pair whose row has the time of the file is
        // converged with no hash, as before.
        let mut fixture = Fixture::new();
        seed_synced_on_both_sides(&mut fixture, "notes/report.txt", b"synced");
        fixture.run_walk(SyncMode::TwoWay);
        assert_eq!(fixture.queued_kinds(), vec![]);
    }

    /// A file on both sides with one byte count. The row vouches for
    /// the file of this device, and holds no time for the cloud copy,
    /// which another device wrote again since.
    fn seed_a_row_with_no_remote_time(fixture: &mut Fixture) -> PathBuf {
        let path = fixture.local_root.join("notes/report.txt");
        std::fs::create_dir_all(path.parent().expect("parent")).expect("folder");
        std::fs::write(&path, b"the version synced").expect("local");
        let local_time = std::fs::metadata(&path)
            .and_then(|metadata| metadata.modified())
            .ok();
        let cloud_file = fixture.cloud_root.join("notes/report.txt");
        std::fs::create_dir_all(cloud_file.parent().expect("parent")).expect("cloud folder");
        std::fs::write(&cloud_file, b"edited in a cloud!").expect("cloud");
        fixture
            .state_db
            .set_sync_index(
                &path,
                "hash-of-the-version-synced",
                18,
                local_time,
                None,
                "op",
                ts(0) - std::time::Duration::from_secs(60),
            )
            .expect("index");
        path
    }

    #[test]
    fn a_row_with_no_remote_time_does_not_vouch_for_the_cloud_copy() {
        // The sizes are equal, and the file of this device is what the
        // row last saw. Only the content says that the cloud copy
        // changed. Taken for "not touched", that edit never comes
        // down.
        for mode in [SyncMode::TwoWay, SyncMode::PullOnly] {
            let mut fixture = Fixture::new();
            let path = seed_a_row_with_no_remote_time(&mut fixture);
            fixture.run_walk(mode);
            assert_eq!(
                fixture.queued_kinds(),
                vec![(path, PendingIntentKind::Download)],
                "{mode:?}"
            );
        }
    }

    #[test]
    fn a_row_gets_its_remote_time_from_the_compare_and_is_compared_no_second_time() {
        let mut fixture = Fixture::new();
        let path = seed_a_row_with_no_remote_time(&mut fixture);
        fixture.run_walk(SyncMode::TwoWay);
        assert_eq!(fixture.queued_kinds().len(), 1);

        // What the planner of that download writes when the content of
        // the cloud copy is the content last synced: the time of the
        // object. From then on the row vouches for the cloud copy.
        let cloud_time = std::fs::metadata(fixture.cloud_root.join("notes/report.txt"))
            .and_then(|metadata| metadata.modified())
            .expect("the time of the cloud copy");
        fixture
            .state_db
            .set_sync_index_remote_state(&path, cloud_time, "op")
            .expect("the remote state of the row");
        fixture.run_walk(SyncMode::TwoWay);
        assert_eq!(fixture.queued_kinds(), vec![]);
    }

    #[test]
    fn push_only_puts_its_version_back_over_a_row_with_no_remote_time() {
        // The cloud copy changed and kept its byte count. A mirror of
        // this device sends its version, and that upload records the
        // time of the cloud copy.
        let mut fixture = Fixture::new();
        let path = seed_a_row_with_no_remote_time(&mut fixture);
        let stats = fixture.run_walk(SyncMode::PushOnly);
        assert_eq!(
            fixture.queued_kinds(),
            vec![(path, PendingIntentKind::Upload)]
        );
        // The upload counts its revert when it lands.
        assert_eq!(stats.mirror_reverts, 0);
    }
}
