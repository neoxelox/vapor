use std::collections::BTreeMap;
use std::ops::Bound;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, SystemTime};

use vapor_shared::constants;

use crate::debounce::StabilizedEvent;
use crate::fs_events::{FsEventErrorRecord, FsEventKind, FsEventRecord, FsEventRecording};
use crate::logging;
use crate::storm::{DeferredReconcileRecord, StormDetector, StormReason, StormThresholds};

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct EventIntentLimits {
    pub max_pending_paths: usize,
    pub max_pending_paths_per_subtree: usize,
}

impl EventIntentLimits {
    pub const fn new(max_pending_paths: usize, max_pending_paths_per_subtree: usize) -> Self {
        Self {
            max_pending_paths,
            max_pending_paths_per_subtree,
        }
    }
}

impl Default for EventIntentLimits {
    fn default() -> Self {
        Self::new(
            constants::engine::MAX_IN_MEMORY_PENDING_PATHS,
            constants::engine::MAX_IN_MEMORY_PENDING_PATHS_PER_SUBTREE,
        )
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct PendingEventFlags {
    pub created: bool,
    pub modified: bool,
    pub removed: bool,
    pub renamed: bool,
    pub other: bool,
}

impl PendingEventFlags {
    pub(crate) fn include(&mut self, kind: FsEventKind) {
        match kind {
            FsEventKind::Created => self.created = true,
            FsEventKind::Modified => self.modified = true,
            FsEventKind::Removed => self.removed = true,
            FsEventKind::Renamed => self.renamed = true,
            FsEventKind::Attributes | FsEventKind::Other => self.other = true,
        }
    }

    fn add(&mut self, earlier: Self) {
        self.created |= earlier.created;
        self.modified |= earlier.modified;
        self.removed |= earlier.removed;
        self.renamed |= earlier.renamed;
        self.other |= earlier.other;
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PendingEventRecord {
    pub path: PathBuf,
    pub first_observed_at: SystemTime,
    pub last_observed_at: SystemTime,
    pub last_event_kind: FsEventKind,
    pub flags: PendingEventFlags,
    pub burst_count: usize,
}

/// Why the content of a file can be another one than its index row says, by the
/// report of the watcher.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum NewContent {
    /// A program wrote into the file. It can have set the old time again, so
    /// nothing else says it.
    Written,
    /// A file came to the path, or a folder above it did. When the volume gives
    /// its files numbers, the number says whether it is another one.
    AnotherFile,
}

impl NewContent {
    pub(crate) fn said_by(flags: PendingEventFlags) -> Option<Self> {
        match flags {
            PendingEventFlags { modified: true, .. } => Some(Self::Written),
            PendingEventFlags { created: true, .. } | PendingEventFlags { renamed: true, .. } => {
                Some(Self::AnotherFile)
            }
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PendingIntentKind {
    /// Local create/modify → upload to the provider.
    Upload,
    /// Local delete → propagate the delete to the provider.
    Delete,
    /// Local rename destination → upload under the new name (paired
    /// renames split into delete + create at ingest).
    Rename,
    /// Remote create/modify → download and apply locally (the
    /// remote→local pipeline).
    Download,
    /// Remote delete → remove the local replica.
    ApplyRemoteDelete,
    ReconcileSubtree,
    /// The file at the path has the size and the time of the synced one, and it
    /// is another one, or something changed it since. The cloud holds what
    /// synced. Read the file, and send it only when its content differs. A scan
    /// asks for it, and so does a rename that came from the cloud.
    CompareContent,
}

impl PendingIntentKind {
    /// The action name `vapor diagnostics` prints for this kind.
    pub fn wire_action(self) -> &'static str {
        use vapor_shared::constants::intent;
        match self {
            Self::Upload => intent::ACTION_UPLOAD,
            Self::Delete => intent::ACTION_LOCAL_DELETE,
            Self::Rename => intent::ACTION_RENAME,
            Self::Download => intent::ACTION_DOWNLOAD,
            Self::ApplyRemoteDelete => intent::ACTION_CLOUD_DELETE,
            Self::ReconcileSubtree => intent::ACTION_RECONCILE,
            Self::CompareContent => intent::ACTION_COMPARE,
        }
    }

    /// Whether this intent originated from the remote changes feed
    /// (the remote→local pipeline) rather than local fs events.
    pub fn is_remote_sourced(self) -> bool {
        matches!(self, Self::Download | Self::ApplyRemoteDelete)
    }

    /// Whether this work ends when an ignore rule hides its path: the
    /// path syncs in no direction then. A removal that this device made is
    /// judged with what the cloud has at the path, and a walk leaves
    /// hidden names out itself.
    pub fn ends_at_a_hidden_path(self) -> bool {
        matches!(
            self,
            Self::Upload
                | Self::Rename
                | Self::Download
                | Self::ApplyRemoteDelete
                | Self::CompareContent
        )
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PendingIntentRecord {
    pub path: PathBuf,
    pub kind: PendingIntentKind,
    pub observed_at: SystemTime,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum BackpressureReason {
    SubtreeCapExceeded,
    GlobalCapExceeded,
    DirectoryUniquePathsStorm,
    DirectoryEventCountStorm,
    GlobalPendingEventCountStorm,
    IngestOverflow,
}

impl BackpressureReason {
    fn storm_reason(self) -> Option<StormReason> {
        match self {
            Self::DirectoryUniquePathsStorm => Some(StormReason::DirectoryUniquePathsThreshold),
            Self::DirectoryEventCountStorm => Some(StormReason::DirectoryEventCountThreshold),
            Self::GlobalPendingEventCountStorm => {
                Some(StormReason::GlobalPendingEventCountThreshold)
            }
            Self::IngestOverflow => Some(StormReason::IngestOverflow),
            Self::SubtreeCapExceeded | Self::GlobalCapExceeded => None,
        }
    }
}

impl From<StormReason> for BackpressureReason {
    fn from(value: StormReason) -> Self {
        match value {
            StormReason::DirectoryUniquePathsThreshold => Self::DirectoryUniquePathsStorm,
            StormReason::DirectoryEventCountThreshold => Self::DirectoryEventCountStorm,
            StormReason::GlobalPendingEventCountThreshold => Self::GlobalPendingEventCountStorm,
            StormReason::IngestOverflow => Self::IngestOverflow,
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CompactedSubtreeRecord {
    pub root: PathBuf,
    pub reason: BackpressureReason,
    pub first_compacted_at: SystemTime,
    pub last_observed_at: SystemTime,
    pub suppressed_event_count: usize,
    pub suppressed_intent_count: usize,
    pub compaction_count: usize,
}

impl CompactedSubtreeRecord {
    fn note_event(&mut self, observed_at: SystemTime) {
        self.last_observed_at = observed_at;
        self.suppressed_event_count += 1;
    }

    fn note_intent(&mut self, observed_at: SystemTime) {
        self.last_observed_at = observed_at;
        self.suppressed_intent_count += 1;
    }
}

#[derive(Debug)]
pub struct BoundedEventIntentMaps {
    watch_root: PathBuf,
    limits: EventIntentLimits,
    event_map: BTreeMap<PathBuf, PendingEventRecord>,
    intent_map: BTreeMap<PathBuf, PendingIntentRecord>,
    compacted_subtrees: BTreeMap<PathBuf, CompactedSubtreeRecord>,
    deferred_reconciles: BTreeMap<PathBuf, DeferredReconcileRecord>,
    tracked_path_refcounts: BTreeMap<PathBuf, usize>,
    subtree_pending_counts: BTreeMap<PathBuf, usize>,
    storm_detector: StormDetector,
}

impl BoundedEventIntentMaps {
    pub fn new(watch_root: impl Into<PathBuf>) -> Self {
        Self::with_limits(watch_root, EventIntentLimits::default())
    }

    pub fn with_limits(watch_root: impl Into<PathBuf>, limits: EventIntentLimits) -> Self {
        Self::with_limits_and_storm_thresholds(watch_root, limits, StormThresholds::default())
    }

    pub fn with_limits_and_storm_thresholds(
        watch_root: impl Into<PathBuf>,
        limits: EventIntentLimits,
        storm_thresholds: StormThresholds,
    ) -> Self {
        let watch_root = watch_root.into();
        Self {
            watch_root: watch_root.clone(),
            limits,
            event_map: BTreeMap::new(),
            intent_map: BTreeMap::new(),
            compacted_subtrees: BTreeMap::new(),
            deferred_reconciles: BTreeMap::new(),
            tracked_path_refcounts: BTreeMap::new(),
            subtree_pending_counts: BTreeMap::new(),
            storm_detector: StormDetector::with_thresholds(watch_root, storm_thresholds),
        }
    }

    pub fn watch_root(&self) -> &Path {
        &self.watch_root
    }

    pub fn limits(&self) -> &EventIntentLimits {
        &self.limits
    }

    pub fn pending_event_count(&self) -> usize {
        self.event_map.len()
    }

    /// Whether a change at `path`, or at a folder above it, was reported and
    /// is not in the queue yet.
    pub(crate) fn has_a_change_at_or_above(&self, path: &Path) -> bool {
        path.ancestors().any(|path| {
            self.event_map.contains_key(path)
                || self.intent_map.contains_key(path)
                || self.compacted_subtrees.contains_key(path)
                || self.deferred_reconciles.contains_key(path)
        })
    }

    /// The files that have changed for longer than `longer_than` at
    /// `now`, the last time within their quiet window: their writer is
    /// still at work, and they wait for it. A file whose quiet window
    /// has passed waits for something else, such as the ignore rules,
    /// and is not one of them. A removal waits for no writer.
    pub fn files_written_for_longer_than<'a>(
        &'a self,
        now: SystemTime,
        longer_than: Duration,
        quiet_window: impl Fn(&PendingEventRecord) -> Duration + 'a,
    ) -> impl Iterator<Item = &'a Path> + 'a {
        self.event_map
            .values()
            .filter(|record| record.last_event_kind != FsEventKind::Removed)
            .filter(move |record| {
                now.duration_since(record.first_observed_at)
                    .is_ok_and(|waited| waited > longer_than)
            })
            .filter(move |record| {
                now.duration_since(record.last_observed_at)
                    .map_or(true, |quiet| quiet < quiet_window(record))
            })
            .map(|record| record.path.as_path())
    }

    /// The first file under `folder` after `after` that was reported as written
    /// and that is not in the queue yet.
    pub(crate) fn next_written(&self, folder: &Path, after: &Path) -> Option<&Path> {
        let after = (Bound::Excluded(after), Bound::Unbounded);
        let event = (self.event_map.range::<Path, _>(after))
            .take_while(|(path, _)| path.starts_with(folder))
            .find(|(_, event)| event.last_event_kind != FsEventKind::Removed)
            .map(|(path, _)| path.as_path());
        let intent = (self.intent_map.range::<Path, _>(after))
            .take_while(|(path, _)| path.starts_with(folder))
            .find(|(_, intent)| intent.kind != PendingIntentKind::Delete)
            .map(|(path, _)| path.as_path());
        event.into_iter().chain(intent).min()
    }

    /// The folders in which something changed that has to be found by a scan. An event
    /// of the root itself says that others were lost.
    pub(crate) fn folders_to_list(&self) -> impl Iterator<Item = &Path> {
        let root = Some(&self.watch_root).filter(|root| self.event_map.contains_key(*root));
        self.compacted_subtrees
            .keys()
            .chain(self.deferred_reconciles.keys())
            .chain(root)
            .map(PathBuf::as_path)
    }

    /// The paths of all changes that did not reach the queue yet.
    pub fn pending_paths(&self) -> impl Iterator<Item = &Path> {
        let events = self.event_map.keys().chain(self.intent_map.keys());
        let folders = self
            .compacted_subtrees
            .keys()
            .chain(self.deferred_reconciles.keys());
        events.chain(folders).map(PathBuf::as_path)
    }

    pub fn pending_intent_count(&self) -> usize {
        self.intent_map.len()
    }

    pub fn tracked_path_count(&self) -> usize {
        self.tracked_path_refcounts.len()
    }

    pub fn compacted_subtree_count(&self) -> usize {
        self.compacted_subtrees.len()
    }

    pub fn deferred_reconcile_count(&self) -> usize {
        self.deferred_reconciles.len()
    }

    /// What a report that no tick worked yet says about the content at `path`.
    pub(crate) fn new_content_at(&self, path: &Path) -> Option<NewContent> {
        let flags_at = |at: &Path| self.event_map.get(at).map(|event| event.flags);
        let of_the_path = flags_at(path).and_then(NewContent::said_by);
        of_the_path.or_else(|| {
            let mut above = path
                .ancestors()
                .skip(1)
                .take_while(|above| above.starts_with(&self.watch_root));
            above
                .any(|above| flags_at(above).is_some_and(|flags| flags.created || flags.renamed))
                .then_some(NewContent::AnotherFile)
        })
    }

    pub fn pending_event(&self, path: &Path) -> Option<&PendingEventRecord> {
        self.event_map.get(path)
    }

    pub fn pending_intent(&self, path: &Path) -> Option<&PendingIntentRecord> {
        self.intent_map.get(path)
    }

    pub fn compacted_subtree(&self, root: &Path) -> Option<&CompactedSubtreeRecord> {
        self.compacted_subtrees.get(root)
    }

    pub fn deferred_reconcile(&self, root: &Path) -> Option<&DeferredReconcileRecord> {
        self.deferred_reconciles.get(root)
    }

    pub fn compacted_subtree_requires_follow_up_reconcile(&self, root: &Path) -> bool {
        self.deferred_reconciles.contains_key(root)
            || matches!(self.intent_map.get(root), Some(record) if record.kind == PendingIntentKind::ReconcileSubtree)
    }

    pub fn subtree_pending_count(&self, root: &Path) -> usize {
        self.subtree_pending_counts.get(root).copied().unwrap_or(0)
    }

    pub fn drain_ready_events(
        &mut self,
        mut is_ready: impl FnMut(&PendingEventRecord) -> bool,
    ) -> Vec<PendingEventRecord> {
        self.drain_ready_events_with(|record| is_ready(record).then_some(()))
            .into_iter()
            .map(|(record, ())| record)
            .collect()
    }

    pub fn drain_ready_events_with<T>(
        &mut self,
        mut select_ready_metadata: impl FnMut(&PendingEventRecord) -> Option<T>,
    ) -> Vec<(PendingEventRecord, T)> {
        let ready_paths_with_metadata: Vec<(PathBuf, T)> = self
            .event_map
            .iter()
            .filter_map(|(path, record)| {
                select_ready_metadata(record).map(|metadata| (path.clone(), metadata))
            })
            .collect();

        let mut ready_records = Vec::with_capacity(ready_paths_with_metadata.len());
        for (path, metadata) in ready_paths_with_metadata {
            if let Some(record) = self.event_map.remove(&path) {
                self.untrack_path(&path);
                ready_records.push((record, metadata));
            }
        }

        ready_records
    }

    /// Puts back `event`, whose file changed at `changed_at` with no report of it
    /// yet. It waits for the end of the quiet window from there, and counts as
    /// waiting since its first report.
    pub(crate) fn wait_for_the_writer(&mut self, event: &StabilizedEvent, changed_at: SystemTime) {
        // A report that came meanwhile is the later word.
        if !self.event_map.contains_key(&event.path) {
            self.record_event(FsEventRecord {
                path: event.path.clone(),
                kind: FsEventKind::Modified,
                observed_at: changed_at,
            });
        }
        if let Some(record) = self.event_map.get_mut(&event.path) {
            record.first_observed_at = record.first_observed_at.min(event.first_observed_at);
            record.flags.add(event.flags);
        }
    }

    pub fn drain_pending_intents(&mut self) -> Vec<PendingIntentRecord> {
        let pending_paths: Vec<PathBuf> = self.intent_map.keys().cloned().collect();
        let mut pending_intents = Vec::with_capacity(pending_paths.len());
        for path in pending_paths {
            if let Some(record) = self.intent_map.remove(&path) {
                self.untrack_path(&path);
                pending_intents.push(record);
            }
        }

        pending_intents
    }

    /// Releases every deferred reconcile regardless of its not-before
    /// time. The user's `vapor reconcile` pulls deferred work forward
    /// instead of waiting out the defer window.
    pub fn take_all_deferred_reconcile_intents(
        &mut self,
        now: SystemTime,
    ) -> Vec<PendingIntentRecord> {
        let roots: Vec<PathBuf> = self.deferred_reconciles.keys().cloned().collect();
        self.release_deferred_reconciles(roots, now)
    }

    pub fn take_ready_deferred_reconcile_intents(
        &mut self,
        now: SystemTime,
    ) -> Vec<PendingIntentRecord> {
        self.take_deferred_reconcile_intents_ready_by(now, None)
    }

    /// Like [`Self::take_ready_deferred_reconcile_intents`], with the
    /// earlier start of an idle device when `idle` is given: a moment
    /// after the storm ends. A storm that goes on keeps its record
    /// deferred; a few events a second in the folder do not.
    pub fn take_deferred_reconcile_intents_ready_by(
        &mut self,
        now: SystemTime,
        idle: Option<crate::storm::IdleRelease>,
    ) -> Vec<PendingIntentRecord> {
        let ready_roots: Vec<PathBuf> = self
            .deferred_reconciles
            .iter()
            .filter_map(|(root, record)| record.is_ready(now, idle).then_some(root.clone()))
            .collect();
        self.release_deferred_reconciles(ready_roots, now)
    }

    /// Turns the deferred reconciles of `roots` into reconcile intents.
    /// The compaction of each folder ends here: the walk that is about
    /// to start lists the folder after this moment, so it sees every
    /// change the folder took in, and a change that comes later travels
    /// as its own event again. A folder that stayed compacted until its
    /// walk was done kept every later save waiting for one more walk.
    ///
    /// A released reconcile is due at `now`, not at the end of the
    /// deferral it was released ahead of: the queue would otherwise
    /// hold it until then, and the early release would change nothing.
    fn release_deferred_reconciles(
        &mut self,
        roots: Vec<PathBuf>,
        now: SystemTime,
    ) -> Vec<PendingIntentRecord> {
        let mut intents = Vec::with_capacity(roots.len());
        for root in roots {
            if let Some(record) = self.deferred_reconciles.remove(&root) {
                self.untrack_path(&root);
                if self.compacted_storm_reason(&root).is_some() {
                    self.compacted_subtrees.remove(&root);
                }
                intents.push(PendingIntentRecord {
                    path: root,
                    kind: PendingIntentKind::ReconcileSubtree,
                    observed_at: record.available_at.min(now),
                });
            }
        }
        intents
    }

    /// What waits for a deferred reconcile: for each compacted folder,
    /// the changes it took in and the time its reconcile starts in a
    /// throttle state other than `Idle`.
    pub fn deferred_reconcile_summaries(&self) -> Vec<(PathBuf, usize, SystemTime)> {
        self.deferred_reconciles
            .values()
            .map(|record| {
                let held = self
                    .compacted_subtrees
                    .get(&record.root)
                    .map_or(0, |compacted| {
                        compacted.suppressed_event_count + compacted.suppressed_intent_count
                    });
                (record.root.clone(), held, record.available_at)
            })
            .collect()
    }

    pub fn clear_compacted_subtree_boundary(&mut self, root: &Path) -> bool {
        if self.compacted_subtree_requires_follow_up_reconcile(root) {
            return false;
        }

        self.compacted_subtrees.remove(root).is_some()
    }

    pub fn record_event(&mut self, event: FsEventRecord) {
        if !self.path_is_in_scope(&event.path) {
            logging::warning(
                "Ignored filesystem event outside watch root",
                &[
                    ("watch_root", self.watch_root.display().to_string()),
                    ("path", event.path.display().to_string()),
                ],
            );
            return;
        }

        if let Some(compacted_root) = self.compacted_subtree_root_for(&event.path) {
            self.note_absorbed_event(compacted_root.as_path(), event.observed_at);
            return;
        }

        if let Some(existing) = self.event_map.get_mut(&event.path) {
            existing.last_observed_at = event.observed_at;
            existing.last_event_kind = event.kind;
            existing.flags.include(event.kind);
            existing.burst_count += 1;
        } else {
            if !self.path_is_tracked(&event.path)
                && let Some(compacted_root) =
                    self.prepare_capacity_for_new_path(&event.path, event.observed_at)
            {
                self.note_absorbed_event(compacted_root.as_path(), event.observed_at);
                return;
            }

            let mut flags = PendingEventFlags::default();
            flags.include(event.kind);
            self.track_path(&event.path);
            self.event_map.insert(
                event.path.clone(),
                PendingEventRecord {
                    path: event.path.clone(),
                    first_observed_at: event.observed_at,
                    last_observed_at: event.observed_at,
                    last_event_kind: event.kind,
                    flags,
                    burst_count: 1,
                },
            );
        }

        if let Some(trigger) = self.storm_detector.observe_event(
            &event.path,
            event.observed_at,
            self.pending_event_count(),
        ) {
            self.compact_subtree(
                trigger.root.as_path(),
                trigger.reason.into(),
                event.observed_at,
                Some(trigger.available_at),
            );
        }
    }

    pub fn upsert_intent(
        &mut self,
        path: impl Into<PathBuf>,
        kind: PendingIntentKind,
        observed_at: SystemTime,
    ) {
        let path = path.into();
        if !self.path_is_in_scope(&path) {
            logging::warning(
                "Ignored pending intent outside watch root",
                &[
                    ("watch_root", self.watch_root.display().to_string()),
                    ("path", path.display().to_string()),
                ],
            );
            return;
        }

        if let Some(compacted_root) = self.compacted_subtree_root_for(&path) {
            self.note_absorbed_intent(compacted_root.as_path(), observed_at);
            return;
        }

        if let Some(existing) = self.intent_map.get_mut(&path) {
            existing.kind = kind;
            existing.observed_at = observed_at;
        } else {
            if !self.path_is_tracked(&path)
                && let Some(compacted_root) = self.prepare_capacity_for_new_path(&path, observed_at)
            {
                self.note_absorbed_intent(compacted_root.as_path(), observed_at);
                return;
            }

            self.track_path(&path);
            self.intent_map.insert(
                path.clone(),
                PendingIntentRecord {
                    path: path.clone(),
                    kind,
                    observed_at,
                },
            );
        }
    }

    fn prepare_capacity_for_new_path(
        &mut self,
        path: &Path,
        observed_at: SystemTime,
    ) -> Option<PathBuf> {
        if let Some(compacted_root) = self.compacted_subtree_root_for(path) {
            return Some(compacted_root);
        }

        if let Some(subtree_root) = self.deepest_full_subtree_for_path(path) {
            self.compact_subtree(
                subtree_root.as_path(),
                BackpressureReason::SubtreeCapExceeded,
                observed_at,
                None,
            );
        } else if self.tracked_path_count() >= self.limits.max_pending_paths {
            let watch_root = self.watch_root.clone();
            self.compact_subtree(
                watch_root.as_path(),
                BackpressureReason::GlobalCapExceeded,
                observed_at,
                None,
            );
        }

        self.compacted_subtree_root_for(path)
    }

    fn compact_subtree(
        &mut self,
        subtree_root: &Path,
        reason: BackpressureReason,
        observed_at: SystemTime,
        deferred_available_at: Option<SystemTime>,
    ) {
        let event_paths: Vec<PathBuf> = self
            .event_map
            .keys()
            .filter(|path| path_is_within_subtree(path.as_path(), subtree_root))
            .cloned()
            .collect();
        let intent_paths: Vec<PathBuf> = self
            .intent_map
            .keys()
            .filter(|path| path_is_within_subtree(path.as_path(), subtree_root))
            .cloned()
            .collect();
        let compacted_roots: Vec<PathBuf> = self
            .compacted_subtrees
            .keys()
            .filter(|path| path_is_within_subtree(path.as_path(), subtree_root))
            .cloned()
            .collect();
        let deferred_roots: Vec<PathBuf> = self
            .deferred_reconciles
            .keys()
            .filter(|path| path_is_within_subtree(path.as_path(), subtree_root))
            .cloned()
            .collect();

        // A compacted folder counts each event that it takes in after
        // this moment, so the paths it takes count with their events.
        let suppressed_path_count = event_paths.len();
        let mut suppressed_event_count = 0usize;
        let suppressed_intent_count = intent_paths.len();

        for path in event_paths {
            if let Some(record) = self.event_map.remove(&path) {
                suppressed_event_count += record.burst_count;
            }
            self.untrack_path(&path);
        }

        for path in intent_paths {
            self.intent_map.remove(&path);
            self.untrack_path(&path);
        }

        for root in deferred_roots {
            self.deferred_reconciles.remove(&root);
            self.untrack_path(&root);
        }

        let mut total_suppressed_event_count = suppressed_event_count;
        let mut total_suppressed_intent_count = suppressed_intent_count;
        let mut compaction_count = 1usize;
        let mut first_compacted_at = observed_at;

        for root in compacted_roots {
            if let Some(existing) = self.compacted_subtrees.remove(&root) {
                total_suppressed_event_count += existing.suppressed_event_count;
                total_suppressed_intent_count += existing.suppressed_intent_count;
                compaction_count += existing.compaction_count;
                if root == subtree_root {
                    first_compacted_at = existing.first_compacted_at;
                }
            }
        }

        self.compacted_subtrees.insert(
            subtree_root.to_path_buf(),
            CompactedSubtreeRecord {
                root: subtree_root.to_path_buf(),
                reason,
                first_compacted_at,
                last_observed_at: observed_at,
                suppressed_event_count: total_suppressed_event_count,
                suppressed_intent_count: total_suppressed_intent_count,
                compaction_count,
            },
        );
        if deferred_available_at.is_some() {
            self.storm_detector.forget_storm_under(subtree_root);
            self.note_storm(
                subtree_root,
                reason
                    .storm_reason()
                    .expect("deferred reconcile requires a storm reason"),
                observed_at,
            );
        } else {
            self.upsert_reconcile_intent(subtree_root, observed_at);
        }

        // A burst of changes in one folder is ordinary work (an
        // install, an unpacked archive), and nothing for a user to act
        // on.
        logging::info(
            "Compacted pending paths into a subtree reconcile intent",
            &[
                ("subtree", subtree_root.display().to_string()),
                ("reason", format!("{:?}", reason)),
                ("suppressed_path_count", suppressed_path_count.to_string()),
                (
                    "suppressed_event_count",
                    total_suppressed_event_count.to_string(),
                ),
                (
                    "suppressed_intent_count",
                    total_suppressed_intent_count.to_string(),
                ),
                (
                    "deferred_reconcile",
                    deferred_available_at.is_some().to_string(),
                ),
            ],
        );
    }

    fn deepest_full_subtree_for_path(&self, path: &Path) -> Option<PathBuf> {
        path.ancestors()
            .take_while(|ancestor| ancestor.starts_with(&self.watch_root))
            .filter(|ancestor| *ancestor != self.watch_root.as_path())
            .find(|ancestor| {
                self.subtree_pending_count(ancestor) >= self.limits.max_pending_paths_per_subtree
            })
            .map(Path::to_path_buf)
    }

    fn note_absorbed_event(&mut self, subtree_root: &Path, observed_at: SystemTime) {
        if let Some(record) = self.compacted_subtrees.get_mut(subtree_root) {
            record.note_event(observed_at);
        }
        self.refresh_compacted_subtree_reconcile(subtree_root, observed_at);
    }

    fn note_absorbed_intent(&mut self, subtree_root: &Path, observed_at: SystemTime) {
        if let Some(record) = self.compacted_subtrees.get_mut(subtree_root) {
            record.note_intent(observed_at);
        }
        self.refresh_compacted_subtree_reconcile(subtree_root, observed_at);
    }

    fn refresh_compacted_subtree_reconcile(
        &mut self,
        subtree_root: &Path,
        observed_at: SystemTime,
    ) {
        if let Some(storm_reason) = self.compacted_storm_reason(subtree_root) {
            let delay = self.storm_detector.thresholds().deferred_reconcile_delay;
            let (window, busy_events) = self.storm_detector.busy_measure();
            match self.deferred_reconciles.get_mut(subtree_root) {
                Some(existing) => {
                    existing.note_absorbed(observed_at, delay, window, busy_events);
                }
                None => self.note_storm(subtree_root, storm_reason, observed_at),
            }
            return;
        }

        self.upsert_reconcile_intent(subtree_root, observed_at);
    }

    fn upsert_reconcile_intent(&mut self, subtree_root: &Path, observed_at: SystemTime) {
        if let Some(existing) = self.intent_map.get_mut(subtree_root) {
            existing.kind = PendingIntentKind::ReconcileSubtree;
            existing.observed_at = observed_at;
            return;
        }

        self.track_path(subtree_root);
        self.intent_map.insert(
            subtree_root.to_path_buf(),
            PendingIntentRecord {
                path: subtree_root.to_path_buf(),
                kind: PendingIntentKind::ReconcileSubtree,
                observed_at,
            },
        );
    }

    /// A storm under `subtree_root` was seen at `observed_at`: its
    /// deferred reconcile is made, or pushed back when there is one.
    fn note_storm(&mut self, subtree_root: &Path, reason: StormReason, observed_at: SystemTime) {
        let delay = self.storm_detector.thresholds().deferred_reconcile_delay;
        if let Some(existing) = self.deferred_reconciles.get_mut(subtree_root) {
            existing.note_storm(reason, observed_at, delay);
            return;
        }

        self.track_path(subtree_root);
        self.deferred_reconciles.insert(
            subtree_root.to_path_buf(),
            DeferredReconcileRecord::new(subtree_root.to_path_buf(), reason, observed_at, delay),
        );
    }

    /// Records that the bounded ingest buffer dropped `dropped_count` raw
    /// fs events before they reached these maps. The dropped changes are
    /// unknown, so the only safe repair is a whole-scope reconcile:
    /// scheduled deferred (storm discipline) since overflow implies the
    /// engine is already saturated.
    pub fn record_ingest_overflow(&mut self, dropped_count: usize, now: SystemTime) {
        let watch_root = self.watch_root.clone();
        self.note_storm(&watch_root, StormReason::IngestOverflow, now);
        logging::warning(
            "Scheduled whole-scope reconcile to repair dropped ingest events",
            &[
                ("watch_root", watch_root.display().to_string()),
                ("dropped_event_count", dropped_count.to_string()),
            ],
        );
    }

    fn compacted_storm_reason(&self, subtree_root: &Path) -> Option<StormReason> {
        self.compacted_subtrees
            .get(subtree_root)
            .and_then(|record| record.reason.storm_reason())
    }

    fn compacted_subtree_root_for(&self, path: &Path) -> Option<PathBuf> {
        self.compacted_subtrees
            .keys()
            .filter(|root| path_is_within_subtree(path, root.as_path()))
            .max_by_key(|root| root.components().count())
            .cloned()
    }

    fn path_is_in_scope(&self, path: &Path) -> bool {
        path.starts_with(&self.watch_root)
    }

    fn path_is_tracked(&self, path: &Path) -> bool {
        self.tracked_path_refcounts.contains_key(path)
    }

    fn track_path(&mut self, path: &Path) {
        if let Some(refcount) = self.tracked_path_refcounts.get_mut(path) {
            *refcount += 1;
            return;
        }

        self.tracked_path_refcounts.insert(path.to_path_buf(), 1);
        for subtree_root in self.subtree_roots_for_path(path) {
            *self.subtree_pending_counts.entry(subtree_root).or_insert(0) += 1;
        }
    }

    fn untrack_path(&mut self, path: &Path) {
        let should_remove = match self.tracked_path_refcounts.get_mut(path) {
            Some(refcount) if *refcount > 1 => {
                *refcount -= 1;
                false
            }
            Some(_) => true,
            None => false,
        };

        if !should_remove {
            return;
        }

        self.tracked_path_refcounts.remove(path);
        for subtree_root in self.subtree_roots_for_path(path) {
            let Some(count) = self.subtree_pending_counts.get_mut(&subtree_root) else {
                continue;
            };
            *count -= 1;
            let remove_entry = *count == 0;
            if remove_entry {
                self.subtree_pending_counts.remove(&subtree_root);
            }
        }
    }

    fn subtree_roots_for_path(&self, path: &Path) -> Vec<PathBuf> {
        let mut subtree_roots = Vec::new();
        for ancestor in path.ancestors() {
            if ancestor.starts_with(&self.watch_root) {
                subtree_roots.push(ancestor.to_path_buf());
            }
            if ancestor == self.watch_root {
                break;
            }
        }
        subtree_roots
    }
}

#[derive(Debug)]
pub struct BoundedFsEventRecorder {
    maps: Mutex<BoundedEventIntentMaps>,
    incoming_events: Mutex<Vec<FsEventRecord>>,
    dropped_incoming_events: Mutex<usize>,
    /// High-water mark of `dropped_incoming_events` already repaired via
    /// an ingest-overflow reconcile. The cumulative counter stays intact
    /// for diagnostics; the delta drives repair scheduling.
    repaired_dropped_events: Mutex<usize>,
    incoming_events_cap: usize,
    error_count: Mutex<usize>,
}

impl BoundedFsEventRecorder {
    pub fn new(watch_root: impl Into<PathBuf>) -> Self {
        Self::with_limits(watch_root, EventIntentLimits::default())
    }

    pub fn with_limits(watch_root: impl Into<PathBuf>, limits: EventIntentLimits) -> Self {
        let cap = limits.max_pending_paths;
        Self {
            maps: Mutex::new(BoundedEventIntentMaps::with_limits(watch_root, limits)),
            incoming_events: Mutex::new(Vec::with_capacity(512)),
            dropped_incoming_events: Mutex::new(0),
            repaired_dropped_events: Mutex::new(0),
            incoming_events_cap: cap,
            error_count: Mutex::new(0),
        }
    }

    pub fn error_count(&self) -> usize {
        *self.error_count.lock().expect("error count mutex poisoned")
    }

    pub fn dropped_incoming_event_count(&self) -> usize {
        *self
            .dropped_incoming_events
            .lock()
            .expect("dropped incoming events mutex poisoned")
    }

    pub fn with_state<R>(&self, reader: impl FnOnce(&BoundedEventIntentMaps) -> R) -> R {
        self.drain_incoming_into_maps();
        let guard = self.maps.lock().expect("event intent mutex poisoned");
        reader(&guard)
    }

    pub fn with_mut_state<R>(&self, writer: impl FnOnce(&mut BoundedEventIntentMaps) -> R) -> R {
        self.drain_incoming_into_maps();
        let mut guard = self.maps.lock().expect("event intent mutex poisoned");
        writer(&mut guard)
    }

    fn drain_incoming_into_maps(&self) {
        // Hold the maps lock across the whole drain. The recorder is
        // Send+Sync and `with_state`/`with_mut_state` are `&self`, so a
        // future off-thread caller could drain concurrently; taking the
        // maps lock first serializes drains so one cannot take a newer
        // batch and apply it before an older batch already taken by
        // another thread (which would reorder a path's events).
        let mut maps = self.maps.lock().expect("event intent mutex poisoned");
        let batch: Vec<FsEventRecord> = {
            let mut guard = self
                .incoming_events
                .lock()
                .expect("incoming events mutex poisoned");
            std::mem::take(&mut *guard)
        };

        // Dropped events represent unknown lost changes: schedule a
        // deferred whole-scope reconcile for the delta since the last
        // repair so "never lose intent state" holds even through
        // callback-vs-runtime backpressure.
        let unrepaired_dropped = {
            let dropped = *self
                .dropped_incoming_events
                .lock()
                .expect("dropped incoming events mutex poisoned");
            let mut repaired = self
                .repaired_dropped_events
                .lock()
                .expect("repaired dropped events mutex poisoned");
            let delta = dropped.saturating_sub(*repaired);
            *repaired = dropped;
            delta
        };

        if batch.is_empty() && unrepaired_dropped == 0 {
            return;
        }
        for event in batch {
            maps.record_event(event);
        }
        if unrepaired_dropped > 0 {
            maps.record_ingest_overflow(unrepaired_dropped, SystemTime::now());
        }
    }
}

impl FsEventRecording for BoundedFsEventRecorder {
    fn record_event(&self, event: FsEventRecord) {
        let mut guard = self
            .incoming_events
            .lock()
            .expect("incoming events mutex poisoned");
        if guard.len() >= self.incoming_events_cap {
            drop(guard);
            let mut dropped = self
                .dropped_incoming_events
                .lock()
                .expect("dropped incoming events mutex poisoned");
            *dropped = dropped.saturating_add(1);
            return;
        }
        guard.push(event);
    }

    fn record_error(&self, error: FsEventErrorRecord) {
        *self.error_count.lock().expect("error count mutex poisoned") += 1;
        logging::warning(
            "Recorded filesystem watcher error for bounded callback storage",
            &[("error", error.description)],
        );
    }
}

fn path_is_within_subtree(path: &Path, subtree_root: &Path) -> bool {
    path.starts_with(subtree_root)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storm::{StormReason, StormThresholds};
    use std::time::{Duration, Instant, UNIX_EPOCH};

    #[test]
    fn event_and_intent_for_same_path_share_one_tracked_path_count() {
        let watch_root = PathBuf::from("/tmp/vapor-root");
        let path = watch_root.join("project/file.txt");
        let mut maps =
            BoundedEventIntentMaps::with_limits(watch_root, EventIntentLimits::new(10, 10));

        maps.record_event(fs_event(path.clone(), FsEventKind::Modified, 1));
        maps.upsert_intent(path.clone(), PendingIntentKind::Upload, timestamp(2));

        assert_eq!(maps.pending_event_count(), 1);
        assert_eq!(maps.pending_intent_count(), 1);
        assert_eq!(maps.tracked_path_count(), 1);
    }

    #[test]
    fn event_record_updates_flags_and_burst_count_for_existing_path() {
        let watch_root = PathBuf::from("/tmp/vapor-root");
        let path = watch_root.join("project/file.txt");
        let mut maps =
            BoundedEventIntentMaps::with_limits(watch_root, EventIntentLimits::new(10, 10));

        maps.record_event(fs_event(path.clone(), FsEventKind::Created, 1));
        maps.record_event(fs_event(path.clone(), FsEventKind::Modified, 2));
        maps.record_event(fs_event(path.clone(), FsEventKind::Renamed, 3));

        let pending = maps.pending_event(&path).expect("missing pending event");
        assert_eq!(pending.first_observed_at, timestamp(1));
        assert_eq!(pending.last_observed_at, timestamp(3));
        assert_eq!(pending.last_event_kind, FsEventKind::Renamed);
        assert_eq!(pending.burst_count, 3);
        assert!(pending.flags.created);
        assert!(pending.flags.modified);
        assert!(pending.flags.renamed);
    }

    #[test]
    fn subtree_cap_compacts_noisy_subtree_into_reconcile_intent() {
        let watch_root = PathBuf::from("/tmp/vapor-root");
        let project_root = watch_root.join("project");
        let outside_path = watch_root.join("other/file.txt");
        let mut maps =
            BoundedEventIntentMaps::with_limits(watch_root, EventIntentLimits::new(10, 2));

        maps.record_event(fs_event(
            project_root.join("a.txt"),
            FsEventKind::Modified,
            1,
        ));
        maps.record_event(fs_event(
            project_root.join("b.txt"),
            FsEventKind::Modified,
            2,
        ));
        maps.record_event(fs_event(outside_path.clone(), FsEventKind::Created, 3));
        maps.record_event(fs_event(
            project_root.join("c.txt"),
            FsEventKind::Modified,
            4,
        ));

        assert!(maps.pending_event(&project_root.join("a.txt")).is_none());
        assert!(maps.pending_event(&project_root.join("b.txt")).is_none());
        assert!(maps.pending_event(&project_root.join("c.txt")).is_none());
        assert!(maps.pending_event(&outside_path).is_some());
        assert_eq!(maps.pending_event_count(), 1);
        assert_eq!(maps.pending_intent_count(), 1);
        assert_eq!(maps.tracked_path_count(), 2);

        let reconcile = maps
            .pending_intent(&project_root)
            .expect("missing reconcile intent");
        assert_eq!(reconcile.kind, PendingIntentKind::ReconcileSubtree);
        assert_eq!(reconcile.observed_at, timestamp(4));

        let compacted = maps
            .compacted_subtree(&project_root)
            .expect("missing compacted subtree record");
        assert_eq!(compacted.reason, BackpressureReason::SubtreeCapExceeded);
        assert_eq!(compacted.suppressed_event_count, 3);
        assert_eq!(compacted.suppressed_intent_count, 0);
        assert_eq!(maps.subtree_pending_count(&project_root), 1);
    }

    #[test]
    fn global_cap_compacts_watch_root_when_unique_paths_exceed_limit() {
        let watch_root = PathBuf::from("/tmp/vapor-root");
        let mut maps =
            BoundedEventIntentMaps::with_limits(watch_root.clone(), EventIntentLimits::new(3, 10));

        maps.record_event(fs_event(watch_root.join("a.txt"), FsEventKind::Modified, 1));
        maps.record_event(fs_event(watch_root.join("b.txt"), FsEventKind::Modified, 2));
        maps.record_event(fs_event(watch_root.join("c.txt"), FsEventKind::Modified, 3));
        maps.record_event(fs_event(watch_root.join("d.txt"), FsEventKind::Modified, 4));

        assert_eq!(maps.pending_event_count(), 0);
        assert_eq!(maps.pending_intent_count(), 1);
        assert_eq!(maps.tracked_path_count(), 1);

        let reconcile = maps
            .pending_intent(&watch_root)
            .expect("missing global reconcile intent");
        assert_eq!(reconcile.kind, PendingIntentKind::ReconcileSubtree);

        let compacted = maps
            .compacted_subtree(&watch_root)
            .expect("missing compacted watch root record");
        assert_eq!(compacted.reason, BackpressureReason::GlobalCapExceeded);
        assert_eq!(compacted.suppressed_event_count, 4);
    }

    #[test]
    fn paths_inside_compacted_subtree_are_absorbed_without_direct_growth() {
        let watch_root = PathBuf::from("/tmp/vapor-root");
        let project_root = watch_root.join("project");
        let mut maps =
            BoundedEventIntentMaps::with_limits(watch_root, EventIntentLimits::new(10, 1));

        maps.record_event(fs_event(
            project_root.join("a.txt"),
            FsEventKind::Modified,
            1,
        ));
        maps.record_event(fs_event(
            project_root.join("b.txt"),
            FsEventKind::Modified,
            2,
        ));

        maps.record_event(fs_event(
            project_root.join("c.txt"),
            FsEventKind::Removed,
            3,
        ));
        maps.upsert_intent(
            project_root.join("d.txt"),
            PendingIntentKind::Delete,
            timestamp(4),
        );

        assert_eq!(maps.pending_event_count(), 0);
        assert_eq!(maps.pending_intent_count(), 1);
        assert_eq!(maps.tracked_path_count(), 1);

        let compacted = maps
            .compacted_subtree(&project_root)
            .expect("missing compacted subtree record");
        assert_eq!(compacted.suppressed_event_count, 3);
        assert_eq!(compacted.suppressed_intent_count, 1);

        let reconcile = maps
            .pending_intent(&project_root)
            .expect("missing reconcile intent");
        assert_eq!(reconcile.observed_at, timestamp(4));
    }

    #[test]
    fn bounded_recorder_routes_events_and_errors_into_shared_state() {
        let watch_root = PathBuf::from("/tmp/vapor-root");
        let recorder =
            BoundedFsEventRecorder::with_limits(watch_root.clone(), EventIntentLimits::new(10, 10));

        recorder.record_event(fs_event(
            watch_root.join("project/file.txt"),
            FsEventKind::Created,
            1,
        ));
        recorder.record_error(FsEventErrorRecord {
            description: "callback failed".to_string(),
        });

        assert_eq!(recorder.error_count(), 1);
        recorder.with_state(|maps| {
            assert_eq!(maps.pending_event_count(), 1);
            assert_eq!(maps.tracked_path_count(), 1);
        });
    }

    #[test]
    fn draining_pending_intents_clears_intent_entries_and_tracking() {
        let watch_root = PathBuf::from("/tmp/vapor-root");
        let path = watch_root.join("project/file.txt");
        let mut maps =
            BoundedEventIntentMaps::with_limits(watch_root, EventIntentLimits::new(10, 10));

        maps.upsert_intent(path.clone(), PendingIntentKind::Upload, timestamp(1));

        let intents = maps.drain_pending_intents();
        assert_eq!(intents.len(), 1);
        assert_eq!(intents[0].path, path);
        assert_eq!(intents[0].kind, PendingIntentKind::Upload);
        assert_eq!(maps.pending_intent_count(), 0);
        assert_eq!(maps.tracked_path_count(), 0);
    }

    #[test]
    fn quiet_storm_releases_its_deferred_reconcile_early_but_active_storm_stays_deferred() {
        let watch_root = PathBuf::from("/tmp/vapor-root");
        let subtree_root = watch_root.join("project/sub");
        let mut maps = BoundedEventIntentMaps::with_limits_and_storm_thresholds(
            watch_root,
            EventIntentLimits::new(100, 100),
            StormThresholds {
                window: Duration::from_secs(2),
                directory_unique_paths_threshold: 2,
                directory_event_count_threshold: 99,
                global_pending_event_count_threshold: 99,
                deferred_reconcile_delay: Duration::from_secs(30),
                absorbed_busy_event_threshold: 1,
            },
        );
        maps.record_event(fs_event(
            subtree_root.join("a.txt"),
            FsEventKind::Modified,
            1,
        ));
        maps.record_event(fs_event(
            subtree_root.join("b.txt"),
            FsEventKind::Modified,
            2,
        ));
        assert_eq!(maps.deferred_reconcile_count(), 1);

        let quiet = Some(crate::storm::IdleRelease {
            quiet: Duration::from_secs(5),
            max_delay: Duration::from_secs(600),
        });
        // 3s of quiet is not enough; the record stays deferred.
        assert!(
            maps.take_deferred_reconcile_intents_ready_by(timestamp(5), quiet)
                .is_empty()
        );
        // A fresh event refreshes the storm: the quiet window restarts.
        maps.record_event(fs_event(
            subtree_root.join("c.txt"),
            FsEventKind::Modified,
            6,
        ));
        assert!(
            maps.take_deferred_reconcile_intents_ready_by(timestamp(8), quiet)
                .is_empty(),
            "an ongoing storm must keep its record deferred"
        );
        // Quiet for the full early-release window: released well before
        // the 30s deferral.
        let released = maps.take_deferred_reconcile_intents_ready_by(timestamp(11), quiet);
        assert_eq!(released.len(), 1);
        assert_eq!(released[0].kind, PendingIntentKind::ReconcileSubtree);
        assert_eq!(released[0].path, subtree_root);
        assert_eq!(
            released[0].observed_at,
            timestamp(11),
            "a reconcile that is released early is due at its release, not at the end of the deferral"
        );
    }

    #[test]
    fn unique_path_storm_compacts_subtree_into_deferred_reconcile() {
        let watch_root = PathBuf::from("/tmp/vapor-root");
        let subtree_root = watch_root.join("project/sub");
        let mut maps = BoundedEventIntentMaps::with_limits_and_storm_thresholds(
            watch_root,
            EventIntentLimits::new(100, 100),
            StormThresholds {
                window: Duration::from_secs(2),
                directory_unique_paths_threshold: 2,
                directory_event_count_threshold: 99,
                global_pending_event_count_threshold: 99,
                deferred_reconcile_delay: Duration::from_secs(30),
                absorbed_busy_event_threshold: 1,
            },
        );

        maps.record_event(fs_event(
            subtree_root.join("a.txt"),
            FsEventKind::Modified,
            1,
        ));
        maps.record_event(fs_event(
            subtree_root.join("b.txt"),
            FsEventKind::Modified,
            2,
        ));

        assert_eq!(maps.pending_event_count(), 0);
        assert_eq!(maps.pending_intent_count(), 0);
        assert_eq!(maps.deferred_reconcile_count(), 1);
        assert_eq!(maps.tracked_path_count(), 1);

        let deferred = maps
            .deferred_reconcile(&subtree_root)
            .expect("missing deferred reconcile");
        assert_eq!(deferred.reason, StormReason::DirectoryUniquePathsThreshold);
        assert_eq!(deferred.available_at, timestamp(32));

        let compacted = maps
            .compacted_subtree(&subtree_root)
            .expect("missing compacted subtree record");
        assert_eq!(
            compacted.reason,
            BackpressureReason::DirectoryUniquePathsStorm
        );
        assert_eq!(compacted.suppressed_event_count, 2);

        assert!(
            maps.take_ready_deferred_reconcile_intents(timestamp(31))
                .is_empty()
        );
        let ready = maps.take_ready_deferred_reconcile_intents(timestamp(32));
        assert_eq!(ready.len(), 1);
        assert_eq!(ready[0].path, subtree_root);
        assert_eq!(ready[0].kind, PendingIntentKind::ReconcileSubtree);
        assert_eq!(maps.deferred_reconcile_count(), 0);
        assert_eq!(maps.pending_intent_count(), 0);
    }

    #[test]
    fn take_all_deferred_reconciles_ignores_not_before_times() {
        let watch_root = PathBuf::from("/tmp/vapor-root");
        let subtree_root = watch_root.join("project/sub");
        let mut maps = BoundedEventIntentMaps::with_limits_and_storm_thresholds(
            watch_root,
            EventIntentLimits::new(100, 100),
            StormThresholds {
                window: Duration::from_secs(2),
                directory_unique_paths_threshold: 2,
                directory_event_count_threshold: 99,
                global_pending_event_count_threshold: 99,
                deferred_reconcile_delay: Duration::from_secs(30),
                absorbed_busy_event_threshold: 1,
            },
        );
        maps.record_event(fs_event(
            subtree_root.join("a.txt"),
            FsEventKind::Modified,
            1,
        ));
        maps.record_event(fs_event(
            subtree_root.join("b.txt"),
            FsEventKind::Modified,
            2,
        ));
        assert_eq!(maps.deferred_reconcile_count(), 1);

        // The reconcile boost: released well before the 30 s not-before.
        let released = maps.take_all_deferred_reconcile_intents(timestamp(3));
        assert_eq!(released.len(), 1);
        assert_eq!(released[0].path, subtree_root);
        assert_eq!(released[0].kind, PendingIntentKind::ReconcileSubtree);
        assert_eq!(released[0].observed_at, timestamp(3), "due now");
        assert_eq!(maps.deferred_reconcile_count(), 0);
    }

    #[test]
    fn absorbed_events_extend_deferred_reconcile_delay_inside_stormed_subtree() {
        let watch_root = PathBuf::from("/tmp/vapor-root");
        let subtree_root = watch_root.join("project/sub");
        let mut maps = BoundedEventIntentMaps::with_limits_and_storm_thresholds(
            watch_root,
            EventIntentLimits::new(100, 100),
            StormThresholds {
                window: Duration::from_secs(2),
                directory_unique_paths_threshold: 2,
                directory_event_count_threshold: 99,
                global_pending_event_count_threshold: 99,
                deferred_reconcile_delay: Duration::from_secs(30),
                absorbed_busy_event_threshold: 1,
            },
        );

        maps.record_event(fs_event(
            subtree_root.join("a.txt"),
            FsEventKind::Modified,
            1,
        ));
        maps.record_event(fs_event(
            subtree_root.join("b.txt"),
            FsEventKind::Modified,
            2,
        ));
        maps.record_event(fs_event(
            subtree_root.join("c.txt"),
            FsEventKind::Removed,
            3,
        ));

        let deferred = maps
            .deferred_reconcile(&subtree_root)
            .expect("missing deferred reconcile");
        assert_eq!(deferred.available_at, timestamp(33));
        assert_eq!(deferred.reschedule_count, 1);
        assert_eq!(maps.pending_event_count(), 0);

        let compacted = maps
            .compacted_subtree(&subtree_root)
            .expect("missing compacted subtree record");
        assert_eq!(compacted.suppressed_event_count, 3);
    }

    #[test]
    fn repeated_events_can_trigger_directory_event_count_storm() {
        let watch_root = PathBuf::from("/tmp/vapor-root");
        let subtree_root = watch_root.join("project");
        let mut maps = BoundedEventIntentMaps::with_limits_and_storm_thresholds(
            watch_root,
            EventIntentLimits::new(100, 100),
            StormThresholds {
                window: Duration::from_secs(2),
                directory_unique_paths_threshold: 99,
                directory_event_count_threshold: 3,
                global_pending_event_count_threshold: 99,
                deferred_reconcile_delay: Duration::from_secs(10),
                absorbed_busy_event_threshold: 1,
            },
        );

        let path = subtree_root.join("file.txt");
        maps.record_event(fs_event(path.clone(), FsEventKind::Modified, 1));
        maps.record_event(fs_event(path.clone(), FsEventKind::Modified, 2));
        maps.record_event(fs_event(path, FsEventKind::Modified, 3));

        let deferred = maps
            .deferred_reconcile(&subtree_root)
            .expect("missing deferred reconcile");
        assert_eq!(deferred.reason, StormReason::DirectoryEventCountThreshold);

        let compacted = maps
            .compacted_subtree(&subtree_root)
            .expect("missing compacted subtree record");
        assert_eq!(
            compacted.reason,
            BackpressureReason::DirectoryEventCountStorm
        );
    }

    #[test]
    fn global_pending_event_threshold_defers_watch_root_reconcile() {
        let watch_root = PathBuf::from("/tmp/vapor-root");
        let mut maps = BoundedEventIntentMaps::with_limits_and_storm_thresholds(
            watch_root.clone(),
            EventIntentLimits::new(100, 100),
            StormThresholds {
                window: Duration::from_secs(2),
                directory_unique_paths_threshold: 99,
                directory_event_count_threshold: 99,
                global_pending_event_count_threshold: 2,
                deferred_reconcile_delay: Duration::from_secs(15),
                absorbed_busy_event_threshold: 1,
            },
        );

        maps.record_event(fs_event(watch_root.join("a.txt"), FsEventKind::Modified, 1));
        maps.record_event(fs_event(watch_root.join("b.txt"), FsEventKind::Modified, 2));

        assert_eq!(maps.pending_event_count(), 0);
        let deferred = maps
            .deferred_reconcile(&watch_root)
            .expect("missing global deferred reconcile");
        assert_eq!(
            deferred.reason,
            StormReason::GlobalPendingEventCountThreshold
        );

        let compacted = maps
            .compacted_subtree(&watch_root)
            .expect("missing compacted watch root record");
        assert_eq!(
            compacted.reason,
            BackpressureReason::GlobalPendingEventCountStorm
        );
        assert_eq!(compacted.suppressed_event_count, 2);
    }

    #[test]
    fn subtree_cap_stress_keeps_large_single_directory_bounded() {
        let watch_root = PathBuf::from("/tmp/vapor-root");
        let subtree_root = watch_root.join("project/stress");
        let mut maps = BoundedEventIntentMaps::with_limits_and_storm_thresholds(
            watch_root,
            EventIntentLimits::new(20_000, 5_000),
            disabled_storm_thresholds(),
        );

        let start = Instant::now();
        for index in 0..6_000 {
            maps.record_event(fs_event(
                subtree_root.join(format!("file-{index}.txt")),
                FsEventKind::Modified,
                index as u64,
            ));
        }
        let elapsed = start.elapsed();

        assert_eq!(maps.pending_event_count(), 0);
        assert_eq!(maps.pending_intent_count(), 1);
        assert_eq!(maps.tracked_path_count(), 1);
        let compacted = maps
            .compacted_subtree(&subtree_root)
            .expect("missing compacted subtree record");
        assert_eq!(compacted.reason, BackpressureReason::SubtreeCapExceeded);
        assert_eq!(compacted.suppressed_event_count, 6_000);
        assert!(
            elapsed < Duration::from_secs(5),
            "subtree cap stress test took {:?}, expected < 5s",
            elapsed
        );
    }

    #[test]
    fn global_cap_stress_keeps_large_root_bounded() {
        let watch_root = PathBuf::from("/tmp/vapor-root");
        let mut maps = BoundedEventIntentMaps::with_limits_and_storm_thresholds(
            watch_root.clone(),
            EventIntentLimits::new(20_000, 50_000),
            disabled_storm_thresholds(),
        );

        let start = Instant::now();
        for index in 0..25_000 {
            maps.record_event(fs_event(
                watch_root.join(format!("file-{index}.txt")),
                FsEventKind::Modified,
                index as u64,
            ));
        }
        let elapsed = start.elapsed();

        assert_eq!(maps.pending_event_count(), 0);
        assert_eq!(maps.pending_intent_count(), 1);
        assert_eq!(maps.tracked_path_count(), 1);
        let compacted = maps
            .compacted_subtree(&watch_root)
            .expect("missing compacted watch root record");
        assert_eq!(compacted.reason, BackpressureReason::GlobalCapExceeded);
        assert_eq!(compacted.suppressed_event_count, 25_000);
        assert!(
            elapsed < Duration::from_secs(5),
            "global cap stress test took {:?}, expected < 5s",
            elapsed
        );
    }

    #[test]
    fn multi_subtree_storm_stress_keeps_only_deferred_markers_in_memory() {
        let watch_root = PathBuf::from("/tmp/vapor-root");
        let mut maps = BoundedEventIntentMaps::with_limits_and_storm_thresholds(
            watch_root.clone(),
            EventIntentLimits::new(20_000, 5_000),
            StormThresholds {
                global_pending_event_count_threshold: usize::MAX,
                ..StormThresholds::default()
            },
        );

        let start = Instant::now();
        for subtree_index in 0..40 {
            let subtree_root = watch_root.join(format!("storm-{subtree_index}"));
            for file_index in 0..250 {
                maps.record_event(fs_event(
                    subtree_root.join(format!("file-{file_index}.txt")),
                    FsEventKind::Modified,
                    (subtree_index * 10 + file_index / 200) as u64,
                ));
            }
        }
        let elapsed = start.elapsed();

        assert_eq!(maps.pending_event_count(), 0);
        assert_eq!(maps.pending_intent_count(), 0);
        assert_eq!(maps.deferred_reconcile_count(), 40);
        assert_eq!(maps.compacted_subtree_count(), 40);
        assert_eq!(maps.tracked_path_count(), 40);

        for subtree_index in 0..40 {
            let subtree_root = watch_root.join(format!("storm-{subtree_index}"));
            let deferred = maps
                .deferred_reconcile(&subtree_root)
                .expect("missing deferred reconcile marker");
            assert_eq!(deferred.reason, StormReason::DirectoryUniquePathsThreshold);

            let compacted = maps
                .compacted_subtree(&subtree_root)
                .expect("missing compacted subtree record");
            assert_eq!(compacted.suppressed_event_count, 250);
        }
        assert!(
            elapsed < Duration::from_secs(5),
            "multi-subtree storm stress test took {:?}, expected < 5s",
            elapsed
        );
    }

    #[test]
    fn ingest_overflow_schedules_a_deferred_whole_scope_reconcile() {
        let watch_root = PathBuf::from("/tmp/vapor-root");
        let recorder =
            BoundedFsEventRecorder::with_limits(watch_root.clone(), EventIntentLimits::new(2, 2));

        // Fill the incoming buffer past its cap so events are dropped at
        // the callback boundary.
        for index in 0..5 {
            FsEventRecording::record_event(
                &recorder,
                FsEventRecord {
                    path: watch_root.join(format!("file-{index}.txt")),
                    kind: FsEventKind::Modified,
                    observed_at: timestamp(1),
                },
            );
        }
        assert_eq!(recorder.dropped_incoming_event_count(), 3);

        recorder.with_state(|maps| {
            let deferred = maps
                .deferred_reconcile(&watch_root)
                .expect("dropped events must schedule a repair reconcile");
            assert_eq!(deferred.reason, StormReason::IngestOverflow);
        });

        // The repair is scheduled once per overflow burst, not once per
        // drain: with no further drops, subsequent drains change nothing.
        recorder.with_mut_state(|maps| {
            let record = maps
                .deferred_reconcile(&watch_root)
                .expect("repair reconcile persists")
                .clone();
            assert_eq!(record.reschedule_count, 0);
        });
    }

    #[test]
    fn deferred_reconcile_reschedules_are_capped_at_the_max_deferral() {
        let watch_root = PathBuf::from("/tmp/vapor-root");
        let subtree_root = watch_root.join("project/sub");
        let mut maps = BoundedEventIntentMaps::with_limits_and_storm_thresholds(
            watch_root,
            EventIntentLimits::new(100, 100),
            StormThresholds {
                window: Duration::from_secs(2),
                directory_unique_paths_threshold: 2,
                directory_event_count_threshold: 99,
                global_pending_event_count_threshold: 99,
                deferred_reconcile_delay: Duration::from_secs(30),
                absorbed_busy_event_threshold: 1,
            },
        );

        // Trigger the storm: two unique paths within the window.
        maps.record_event(fs_event(
            subtree_root.join("a.txt"),
            FsEventKind::Modified,
            1,
        ));
        maps.record_event(fs_event(
            subtree_root.join("b.txt"),
            FsEventKind::Modified,
            2,
        ));
        let first_detected_at = maps
            .deferred_reconcile(&subtree_root)
            .expect("storm scheduled a deferred reconcile")
            .first_detected_at;

        // A subtree that never goes quiet keeps pushing available_at
        // forward, but only up to the max-deferral cap.
        for second in 3..3_000 {
            maps.record_event(fs_event(
                subtree_root.join("a.txt"),
                FsEventKind::Modified,
                second,
            ));
        }

        let record = maps
            .deferred_reconcile(&subtree_root)
            .expect("deferred reconcile still tracked");
        let max_available_at = first_detected_at
            + Duration::from_millis(
                vapor_shared::constants::engine::DEFERRED_RECONCILE_MAX_DELAY_MILLIS,
            );
        assert_eq!(
            record.available_at, max_available_at,
            "continued churn must not defer the reconcile past the cap"
        );
    }

    /// Thresholds that trip a folder at three paths, with a compacted
    /// folder still in a storm at five events a window.
    fn small_storm_thresholds() -> StormThresholds {
        StormThresholds {
            window: Duration::from_secs(2),
            directory_unique_paths_threshold: 3,
            directory_event_count_threshold: 99,
            global_pending_event_count_threshold: 99,
            deferred_reconcile_delay: Duration::from_secs(30),
            absorbed_busy_event_threshold: 5,
        }
    }

    #[test]
    fn a_save_next_to_a_compacted_folder_does_not_compact_their_parent() {
        let watch_root = PathBuf::from("/tmp/vapor-root");
        let busy = watch_root.join("code/demo");
        let other = watch_root.join("code/other-project/main.rs");
        let mut maps = BoundedEventIntentMaps::with_limits_and_storm_thresholds(
            watch_root.clone(),
            EventIntentLimits::new(100, 100),
            small_storm_thresholds(),
        );
        // The burst: three paths in one project, spread over its
        // folders, so the project is the deepest folder over the
        // threshold. Its parent counts the same three paths.
        for (index, name) in ["src/a.rs", "lib/b.rs", "bin/c.rs"].iter().enumerate() {
            maps.record_event(fs_event(
                busy.join(name),
                FsEventKind::Modified,
                index as u64,
            ));
        }
        assert!(maps.compacted_subtree(&busy).is_some());

        // One save in the project next to it, inside the same window.
        maps.record_event(fs_event(other.clone(), FsEventKind::Modified, 1));

        assert!(
            maps.compacted_subtree(&watch_root.join("code")).is_none(),
            "the burst was taken by the compaction of its own folder"
        );
        assert!(
            maps.pending_event(&other).is_some(),
            "the save next to the burst travels as its own event"
        );
    }

    #[test]
    fn changes_pending_next_to_a_storm_stay_their_own_events() {
        let watch_root = PathBuf::from("/tmp/vapor-root");
        let code = watch_root.join("code");
        let busy = code.join("demo");
        let other = code.join("other-project");
        let seed = other.join("seed.ts");
        let save = other.join("save.ts");
        let mut maps = BoundedEventIntentMaps::with_limits_and_storm_thresholds(
            watch_root,
            EventIntentLimits::new(100, 100),
            StormThresholds {
                directory_unique_paths_threshold: 99,
                directory_event_count_threshold: 10,
                ..small_storm_thresholds()
            },
        );
        maps.record_event(fs_event(other.clone(), FsEventKind::Created, 1));
        maps.record_event(fs_event(seed.clone(), FsEventKind::Created, 1));
        for index in 0..7 {
            maps.record_event(fs_event(
                busy.join(format!("gen{index}.ts")),
                FsEventKind::Modified,
                1,
            ));
        }
        assert_eq!(maps.compacted_subtree_count(), 0);

        // The tenth event of `code` is a save next to the burst.
        maps.record_event(fs_event(save.clone(), FsEventKind::Created, 1));

        assert!(
            maps.compacted_subtree(&busy).is_some(),
            "the burst is compacted in its own folder"
        );
        assert!(maps.compacted_subtree(&code).is_none());
        for path in [&other, &seed, &save] {
            assert!(
                maps.pending_event(path).is_some(),
                "{} stays an event of its own",
                path.display()
            );
        }
    }

    #[test]
    fn a_quiet_folder_next_to_a_compacted_one_does_not_take_a_new_storm() {
        let watch_root = PathBuf::from("/tmp/vapor-root");
        let code = watch_root.join("code");
        let quiet = code.join("b");
        let mut maps = BoundedEventIntentMaps::with_limits_and_storm_thresholds(
            watch_root,
            EventIntentLimits::new(100, 100),
            StormThresholds {
                directory_unique_paths_threshold: 4,
                directory_event_count_threshold: 10,
                ..small_storm_thresholds()
            },
        );
        // Six events on one file of `code/b`, then three new files in
        // `code/a`: `code` counts four paths, and `code/a` holds three.
        for _ in 0..6 {
            maps.record_event(fs_event(quiet.join("f.ts"), FsEventKind::Modified, 1));
        }
        for index in 0..3 {
            maps.record_event(fs_event(
                code.join("a").join(format!("f{index}.ts")),
                FsEventKind::Created,
                1,
            ));
        }
        assert!(maps.compacted_subtree(&code.join("a")).is_some());

        // A new storm, even over two other folders, in the same window.
        for folder in ["c", "d"] {
            for _ in 0..5 {
                maps.record_event(fs_event(
                    code.join(folder).join("f.ts"),
                    FsEventKind::Modified,
                    1,
                ));
            }
        }

        assert!(
            maps.compacted_subtree(&quiet).is_none(),
            "the events of `code/b` came before the compaction of `code/a`"
        );
        assert!(
            maps.compacted_subtree(&code).is_some(),
            "an even storm is compacted in the folder above it"
        );
    }

    #[test]
    fn a_new_storm_next_to_a_compacted_folder_is_compacted_in_its_own_folder() {
        let watch_root = PathBuf::from("/tmp/vapor-root");
        let code = watch_root.join("code");
        let earlier = code.join("b").join("f.ts");
        let busy = code.join("z");
        let mut maps = BoundedEventIntentMaps::with_limits_and_storm_thresholds(
            watch_root,
            EventIntentLimits::new(100, 100),
            StormThresholds {
                directory_unique_paths_threshold: 99,
                directory_event_count_threshold: 10,
                ..small_storm_thresholds()
            },
        );
        for (path, events) in [(earlier.clone(), 4), (code.join("a").join("f.ts"), 6)] {
            for _ in 0..events {
                maps.record_event(fs_event(path.clone(), FsEventKind::Modified, 1));
            }
        }
        assert!(maps.compacted_subtree(&code.join("a")).is_some());

        // Two more events in `code/b`, and eight in `code/z`: `code`
        // counts ten again, eight of them in `code/z`.
        for _ in 0..2 {
            maps.record_event(fs_event(earlier.clone(), FsEventKind::Modified, 1));
        }
        for _ in 0..8 {
            maps.record_event(fs_event(busy.join("f.ts"), FsEventKind::Modified, 1));
        }

        assert!(maps.compacted_subtree(&busy).is_some());
        assert!(maps.compacted_subtree(&code.join("b")).is_none());
        assert!(maps.pending_event(&earlier).is_some());
    }

    #[test]
    fn a_compaction_counts_every_event_of_the_paths_it_takes() {
        let watch_root = PathBuf::from("/tmp/vapor-root");
        let busy = watch_root.join("code").join("demo");
        let mut maps = BoundedEventIntentMaps::with_limits_and_storm_thresholds(
            watch_root,
            EventIntentLimits::new(100, 100),
            StormThresholds {
                directory_unique_paths_threshold: 2,
                ..small_storm_thresholds()
            },
        );
        for _ in 0..3 {
            maps.record_event(fs_event(busy.join("a.ts"), FsEventKind::Modified, 1));
        }
        maps.record_event(fs_event(busy.join("b.ts"), FsEventKind::Modified, 1));

        let compacted = maps.compacted_subtree(&busy).expect("compacted");
        assert_eq!(
            compacted.suppressed_event_count, 4,
            "two paths, four events"
        );
        // One event more, in the compacted folder, is one more.
        maps.record_event(fs_event(busy.join("a.ts"), FsEventKind::Modified, 1));
        assert_eq!(
            maps.deferred_reconcile_summaries(),
            vec![(busy, 5, timestamp(31))]
        );
    }

    #[test]
    fn a_few_events_a_second_do_not_push_the_reconcile_of_a_compacted_folder_back() {
        let watch_root = PathBuf::from("/tmp/vapor-root");
        let busy = watch_root.join("code/demo");
        let mut maps = BoundedEventIntentMaps::with_limits_and_storm_thresholds(
            watch_root,
            EventIntentLimits::new(100, 100),
            small_storm_thresholds(),
        );
        for (index, name) in ["src/a.rs", "lib/b.rs", "bin/c.rs"].iter().enumerate() {
            maps.record_event(fs_event(
                busy.join(name),
                FsEventKind::Modified,
                index as u64,
            ));
        }
        let first_plan = maps
            .deferred_reconcile(&busy)
            .expect("deferred")
            .available_at;

        // A save every second for twenty seconds: ordinary work.
        for second in 3..23 {
            maps.record_event(fs_event(
                busy.join("src/a.rs"),
                FsEventKind::Modified,
                second,
            ));
        }
        assert_eq!(
            maps.deferred_reconcile(&busy)
                .expect("deferred")
                .available_at,
            first_plan,
            "work below storm level does not move the reconcile"
        );

        // Five events inside one window: the storm is back.
        for _ in 0..5 {
            maps.record_event(fs_event(busy.join("src/a.rs"), FsEventKind::Modified, 24));
        }
        assert!(
            maps.deferred_reconcile(&busy)
                .expect("deferred")
                .available_at
                > first_plan
        );
    }

    #[test]
    fn the_compaction_of_a_folder_ends_when_its_reconcile_is_released() {
        let watch_root = PathBuf::from("/tmp/vapor-root");
        let busy = watch_root.join("code/demo");
        let mut maps = BoundedEventIntentMaps::with_limits_and_storm_thresholds(
            watch_root,
            EventIntentLimits::new(100, 100),
            small_storm_thresholds(),
        );
        for (index, name) in ["src/a.rs", "lib/b.rs", "bin/c.rs"].iter().enumerate() {
            maps.record_event(fs_event(
                busy.join(name),
                FsEventKind::Modified,
                index as u64,
            ));
        }
        // On an idle device the reconcile starts a moment after the
        // burst, not after the long delay.
        let idle = Some(crate::storm::IdleRelease {
            quiet: Duration::from_millis(1_500),
            max_delay: Duration::from_secs(30),
        });
        assert!(
            maps.take_deferred_reconcile_intents_ready_by(timestamp(3), idle)
                .is_empty()
        );
        let released = maps.take_deferred_reconcile_intents_ready_by(timestamp(4), idle);
        assert_eq!(released.len(), 1);
        assert!(maps.compacted_subtree(&busy).is_none());

        // A save after the release is an event of its own again.
        let later = busy.join("src/later.rs");
        maps.record_event(fs_event(later.clone(), FsEventKind::Modified, 5));
        assert!(maps.pending_event(&later).is_some());
    }

    fn disabled_storm_thresholds() -> StormThresholds {
        StormThresholds {
            window: Duration::from_secs(2),
            directory_unique_paths_threshold: usize::MAX,
            directory_event_count_threshold: usize::MAX,
            global_pending_event_count_threshold: usize::MAX,
            deferred_reconcile_delay: Duration::from_secs(30),
            absorbed_busy_event_threshold: 1,
        }
    }

    #[test]
    fn a_file_counts_as_written_only_while_its_writes_go_on() {
        let watch_root = PathBuf::from("/tmp/vapor-root");
        let mut maps =
            BoundedEventIntentMaps::with_limits(watch_root.clone(), EventIntentLimits::new(10, 10));
        let window = |_: &PendingEventRecord| Duration::from_secs(2);
        let longer_than = Duration::from_secs(8);
        // A write each second from 0 to 10, and one save at 0.
        let growing = watch_root.join("growing.csv");
        for second in 0..=10 {
            maps.record_event(fs_event(growing.clone(), FsEventKind::Modified, second));
        }
        maps.record_event(fs_event(
            watch_root.join("saved.txt"),
            FsEventKind::Modified,
            0,
        ));
        assert_eq!(
            maps.files_written_for_longer_than(timestamp(8), longer_than, window)
                .count(),
            0
        );
        assert_eq!(
            maps.files_written_for_longer_than(timestamp(11), longer_than, window)
                .count(),
            1
        );
        // The writes stopped at 10. Both files still wait in the map, for
        // the rules or the next tick, and neither waits for a writer.
        assert_eq!(
            maps.files_written_for_longer_than(timestamp(12), longer_than, window)
                .count(),
            0
        );
        assert_eq!(maps.pending_event_count(), 2);
    }

    /// A program can make a file again, and the watcher tells of the removal alone.
    /// Another report can come while the first one goes back.
    #[test]
    fn an_event_that_goes_back_counts_from_its_first_report_as_a_file_that_is_written() {
        let watch_root = PathBuf::from("/tmp/vapor-watch-root");
        let path = watch_root.join("growing.csv");
        for a_report_came in [false, true] {
            let mut maps = BoundedEventIntentMaps::with_limits(
                watch_root.clone(),
                EventIntentLimits::new(10, 10),
            );
            let mut event = StabilizedEvent::of_a_removal(path.clone(), timestamp(1));
            event.flags.include(FsEventKind::Created);
            // An event that a rename of Vapor takes to this path can be the later one.
            let (first, last) = if a_report_came { (0, 13) } else { (1, 12) };
            if a_report_came {
                for second in [first, last] {
                    maps.record_event(fs_event(path.clone(), FsEventKind::Modified, second));
                }
            }
            maps.wait_for_the_writer(&event, timestamp(12));

            let window = |_: &PendingEventRecord| Duration::from_secs(2);
            let waiting =
                maps.files_written_for_longer_than(timestamp(13), Duration::from_secs(8), window);
            assert_eq!(waiting.count(), 1, "{a_report_came}");
            let back = maps.drain_ready_events_with(|_| Some(())).remove(0).0;
            assert!(back.flags.created && back.flags.removed && back.flags.modified);
            assert_eq!(back.first_observed_at, timestamp(first));
            assert_eq!(back.last_observed_at, timestamp(last));
        }
    }

    fn fs_event(path: PathBuf, kind: FsEventKind, seconds: u64) -> FsEventRecord {
        FsEventRecord {
            path,
            kind,
            observed_at: timestamp(seconds),
        }
    }

    fn timestamp(seconds: u64) -> SystemTime {
        UNIX_EPOCH + Duration::from_secs(seconds)
    }
}
