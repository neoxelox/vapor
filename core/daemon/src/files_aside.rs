//! The old files that wait for the question whether a program still has
//! them.
//!
//! A program that has a file open writes on into it after Vapor gave it
//! another name, and also after Vapor removed it: then those bytes are
//! gone, and nobody can see that they came. So no file of the user goes
//! for good right after a look at its size and its times. It gets a name
//! of Vapor in its folder ([`crate::conflict::aside_path`]), under which
//! no program opens it, and waits here. A pass on a worker asks the
//! system one time for all of them which one a program can still write
//! into, looks at each file after the answer, and removes the ones that
//! nobody has and nobody changed. The others stay for the user: in the
//! trash, or with the trash off under their name, or under the one of a
//! conflict copy when another file has it.
//!
//! The question costs about 0.1 s of CPU, for one file and for a
//! thousand, so the passes keep a distance of some seconds.
//!
//! Each file has a record in the state database, so a start after a stop
//! goes on where the stop came. No scan and no event shows such a file,
//! and no cleanup of old staging files takes it: with no record, a scan
//! gives it its name back.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant, SystemTime};

use serde::{Deserialize, Serialize};
use vapor_platform::fs_ops;
use vapor_platform::metrics::processor_time_of_this_thread;
use vapor_platform::open_files::{Hold, OpenFiles};
use vapor_providers::tags::OpIdTagStore;
use vapor_shared::constants;

use crate::event_intents::PendingIntentKind;
use crate::provider_jobs::{ProviderCall, ProviderCallMode};
use crate::root_identity::AdoptedLocalRoot;
use crate::state_db::{DurableStateDb, StateDbError};
use crate::trash::LocalTrash;

/// The programs of this device. The tests of this crate say themselves
/// which program has a file.
pub fn programs_of_this_device() -> Arc<dyn OpenFiles> {
    #[cfg(test)]
    return Arc::new(vapor_platform::open_files::InMemoryOpenFiles::nobody());
    #[cfg(not(test))]
    Arc::new(vapor_platform::open_files::NativeOpenFiles)
}

/// The size and the times of a file, which tell whether it is as it was.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
struct Look {
    size_bytes: u64,
    modified_at: Option<SystemTime>,
    /// The end of a mapping sets only this one. `None` on a volume that
    /// does not keep it.
    changed_at: Option<SystemTime>,
}

impl Look {
    /// `None` when something else than a file is at `path`.
    fn at(path: &Path) -> io::Result<Option<Self>> {
        let metadata = fs::symlink_metadata(path)?;
        Ok(metadata.is_file().then(|| Self {
            size_bytes: metadata.len(),
            modified_at: metadata.modified().ok(),
            changed_at: fs_ops::volume_keeps_change_times(path)
                .then(|| fs_ops::change_time(&metadata))
                .flatten(),
        }))
    }
}

/// A file of the user that nobody needs any more, under the name that Vapor
/// gave it.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FileAside {
    aside: PathBuf,
    /// The path that it had.
    original: PathBuf,
    /// Why it goes, as an entry of the trash says it.
    reason: String,
    /// The trash holds a copy of it, which was made before it got its new
    /// name.
    copied: bool,
    seen: Look,
    /// Since when a start looks for it in vain in a folder that the profile
    /// had before.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    missing_since: Option<SystemTime>,
}

impl FileAside {
    /// The file at `aside`, as it is now. `None` with no file there.
    pub fn at(aside: &Path, original: &Path, reason: &str) -> io::Result<Option<Self>> {
        Ok(Look::at(aside)?.map(|seen| Self {
            aside: aside.to_path_buf(),
            original: original.to_path_buf(),
            reason: reason.to_string(),
            copied: false,
            seen,
            missing_since: None,
        }))
    }

    pub fn with_a_copy_in_the_trash(mut self) -> Self {
        self.copied = true;
        self
    }

    pub fn aside(&self) -> &Path {
        &self.aside
    }

    /// The size and the modification time that the file had when it came
    /// here.
    pub fn size_and_time(&self) -> crate::trash::SizeAndTime {
        (self.seen.size_bytes, self.seen.modified_at)
    }

    pub(crate) fn is_as_it_was(&self) -> bool {
        Look::at(&self.aside).is_ok_and(|now| now == Some(self.seen))
    }

    /// Ends the wait of the file, after the answer `hold`. The look comes
    /// after the question: a program that closed the file before the
    /// question shows in the look, and one that still has it in the answer.
    fn end(&self, hold: &Hold, with: &EndsWith<'_>) -> End {
        if !(with.may_go_on)() {
            return End::Waits;
        }
        match fs::symlink_metadata(&self.aside) {
            Ok(_) => {}
            // It is missing too when its disk left since the look at the root.
            Err(error) if error.kind() == io::ErrorKind::NotFound && (with.may_go_on)() => {
                let folder_is_there = self
                    .aside
                    .parent()
                    .is_some_and(|folder| folder.symlink_metadata().is_ok());
                return if folder_is_there && with.knows_the_root {
                    End::Gone
                } else {
                    End::Missing
                };
            }
            Err(_) => return End::Waits,
        }
        let evidence = match hold {
            // Without a change time a mapping that ended leaves no trace.
            Hold::Nobody if self.seen.changed_at.is_some() => Evidence::Sure,
            Hold::Nobody | Hold::CannotAsk => Evidence::OnlyTheLook,
            Hold::Program(_) | Hold::Unknown => Evidence::None,
        };
        let remove = || match fs::remove_file(&self.aside) {
            Ok(()) => End::Gone,
            Err(error) if error.kind() == io::ErrorKind::NotFound => End::Gone,
            Err(_) => End::Waits,
        };
        if evidence == Evidence::Sure && self.is_as_it_was() {
            return remove();
        }
        let mut refused = None;
        let no_trash_takes_it = match with.trash {
            TrashOfAPass::Is(Some(trash)) if trash.settings().enabled && !self.copied => {
                match trash.take_by_a_rename(
                    &self.aside,
                    &self.original,
                    &self.reason,
                    with.now,
                    with.may_go_on,
                ) {
                    Ok(Some(entry)) => return End::InTheTrash(entry),
                    Ok(None) => true,
                    Err(error) => {
                        refused = Some(error);
                        false
                    }
                }
            }
            TrashOfAPass::Is(_) => true,
            TrashOfAPass::IsNotKnown => false,
        };
        // The same evidence comes for each old version here, so the other way
        // would leave a conflict copy after each change that the cloud sends.
        if no_trash_takes_it && evidence == Evidence::OnlyTheLook && self.is_as_it_was() {
            return remove();
        }
        match crate::conflict::give_its_name_back(
            &self.aside,
            &self.original,
            with.device_id,
            with.now,
        ) {
            Ok(at) => {
                if let Some(error) = refused {
                    crate::logging::info(
                        "The trash could not take an old version of a file, which stays in its folder",
                        &[
                            ("path", at.display().to_string()),
                            ("error", error.to_string()),
                        ],
                    );
                }
                End::Stays(at)
            }
            Err(_) => End::Waits,
        }
    }

    /// The key of its record. The path itself can be longer than a key.
    fn state_key(&self) -> String {
        constants::state::file_aside_key(&self.aside.to_string_lossy())
    }
}

/// What says that no program can write into a file any more.
#[derive(Clone, Copy, Eq, PartialEq)]
enum Evidence {
    /// The answer of the system, and a look that shows each write.
    Sure,
    /// The look alone, or a look that does not show each write.
    OnlyTheLook,
    None,
}

/// The trash for the files of a pass.
#[derive(Clone, Copy)]
enum TrashOfAPass<'a> {
    /// The one of the profile, when it has one.
    Is(Option<&'a LocalTrash>),
    /// The pass is about another folder than the one of the profile, or about
    /// a profile that goes. No trash is asked, and a file that a program can
    /// have open stays.
    IsNotKnown,
}

/// What the end of a wait needs.
struct EndsWith<'a> {
    trash: TrashOfAPass<'a>,
    device_id: &'a str,
    now: SystemTime,
    may_go_on: &'a dyn Fn() -> bool,
    /// The pass knows which folder it has to be. Without that a file that is
    /// not there can be on a disk that is away.
    knows_the_root: bool,
}

/// How the wait of a file ended.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum End {
    /// Nothing is at its path any more.
    Gone,
    /// In the trash, under this entry id.
    InTheTrash(String),
    /// At this path: its own again, or the one of a conflict copy.
    Stays(PathBuf),
    /// It did not end. The next pass tries again.
    Waits,
    /// Its folder is not at its path. It can have another name.
    Missing,
}

/// The paths of all files that wait in this process, so that no walk of any
/// profile takes one for a file that a stop left. Each has the number of its
/// lists: the next runtime of a profile can start before the last one ended.
fn all_that_wait() -> MutexGuard<'static, BTreeMap<PathBuf, usize>> {
    static WAITING: Mutex<BTreeMap<PathBuf, usize>> = Mutex::new(BTreeMap::new());
    WAITING.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Whether the file at `aside` waits for a pass of this process. A folder
/// above it can have two spellings on a volume that folds case, and the
/// name of the file is its own.
pub(crate) fn waits(aside: &Path) -> bool {
    waits_at(aside).is_some()
}

/// The path at which this process knows the file `aside` that waits. It is
/// another one when a folder above the file got another name.
pub(crate) fn waits_at(aside: &Path) -> Option<PathBuf> {
    let all = all_that_wait();
    if all.contains_key(aside) {
        return Some(aside.to_path_buf());
    }
    all.keys()
        .find(|one| one.file_name() == aside.file_name())
        .cloned()
}

fn waits_no_more(all: &mut BTreeMap<PathBuf, usize>, aside: &Path) {
    if let Some(lists) = all.get_mut(aside) {
        *lists -= 1;
        if *lists == 0 {
            all.remove(aside);
        }
    }
}

/// The files of one profile that wait. The tick thread and the workers of
/// the profile put them in.
#[derive(Default)]
pub struct WaitingFiles(Mutex<BTreeMap<PathBuf, FileAside>>);

impl WaitingFiles {
    pub fn add(&self, file: FileAside) {
        let aside = file.aside.clone();
        if self.files().insert(aside.clone(), file).is_none() {
            *all_that_wait().entry(aside).or_default() += 1;
        }
    }

    fn remove(&self, aside: &Path) {
        if self.files().remove(aside).is_some() {
            waits_no_more(&mut all_that_wait(), aside);
        }
    }

    fn all(&self) -> Vec<FileAside> {
        self.files().values().cloned().collect()
    }

    pub fn is_empty(&self) -> bool {
        self.files().is_empty()
    }

    /// Whether a file waits that had the path `original`.
    pub fn holds_one_of(&self, original: &Path) -> bool {
        (self.files().values()).any(|file| file.original == original)
    }

    fn len(&self) -> usize {
        self.files().len()
    }

    fn files(&self) -> MutexGuard<'_, BTreeMap<PathBuf, FileAside>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl Drop for WaitingFiles {
    fn drop(&mut self) {
        let mut all = all_that_wait();
        for aside in self.files().keys() {
            waits_no_more(&mut all, aside);
        }
    }
}

/// What a pass gave back: the processor time of the question, and each file with
/// its end.
type Answered = (Duration, Vec<(FileAside, End)>);

/// One pass: asks which program has one of `files` open, and ends the wait
/// of each file. `root` is the local root as the profile adopted it, and its
/// path. It is looked at again before each file: a disk can leave during the
/// pass, and a folder on the way can become a link.
fn ask_and_end(
    files: &[FileAside],
    programs: &dyn OpenFiles,
    trash: TrashOfAPass<'_>,
    root: (Option<&AdoptedLocalRoot>, Option<&Path>),
    device_id: &str,
    now: SystemTime,
) -> Answered {
    let mut took = Duration::ZERO;
    let mut ends = Vec::new();
    for files in files.chunks(constants::files_aside::MOST_FILES_OF_A_PASS) {
        let paths: Vec<&Path> = files.iter().map(|file| file.aside.as_path()).collect();
        let (asked, before) = (Instant::now(), processor_time_of_this_thread());
        let holds = programs.holds(&paths);
        // On a busy device a question can take many seconds on the clock, and
        // the files would wait minutes for the next one.
        took += before
            .zip(processor_time_of_this_thread())
            .map_or_else(|| asked.elapsed(), |(from, to)| to.saturating_sub(from));
        for (file, hold) in files.iter().zip(holds) {
            let may_go_on = || {
                root.0.is_none_or(AdoptedLocalRoot::is_there)
                    && root.1.is_none_or(|root| {
                        crate::executor::verify_within_local_root(root, &file.aside).is_ok()
                    })
            };
            let end = file.end(
                &hold,
                &EndsWith {
                    trash,
                    device_id,
                    now,
                    may_go_on: &may_go_on,
                    knows_the_root: root.1.is_some(),
                },
            );
            note_what_stays(file, &hold, &end);
            ends.push((file.clone(), end));
        }
    }
    (took, ends)
}

/// The last pass over the files that a stop left, for a profile whose state
/// goes: only its state database names them, and no runtime uses it any
/// more. Takes the folder with the state of all profiles. A file that a
/// program has open gets its name back, or the one of a conflict copy: a
/// profile that goes keeps no trash for it. A folder that is away keeps its
/// files as they are.
pub fn end_what_a_stop_left(
    state_directory: &Path,
    profile_id: &str,
    now: SystemTime,
) -> Result<(), String> {
    let database =
        vapor_shared::runtime_paths::profile_database_path_in(state_directory, profile_id);
    let left = crate::root_identity::read_stored(&database, |state_db| {
        let Some(root) = state_db.state(constants::state::LOCAL_ROOT_PATH_KEY)? else {
            return Ok(None);
        };
        let root = PathBuf::from(root.value);
        let adopted = AdoptedLocalRoot::recorded(state_db, &root)?;
        let records = state_db.states_with_prefix(constants::state::FILE_ASIDE_KEY_PREFIX)?;
        Ok(Some((root, adopted, records)))
    })?;
    let Some((root, adopted, records)) = left.flatten() else {
        return Ok(());
    };
    let (here, elsewhere): (Vec<FileAside>, Vec<FileAside>) = records
        .iter()
        .filter_map(|record| serde_json::from_str::<FileAside>(&record.value).ok())
        .partition(|file| file.aside.starts_with(&root));
    for (files, root) in [
        (here, (adopted.as_ref(), Some(root.as_path()))),
        // In a folder that the profile had before.
        (elsewhere, (None, None)),
    ] {
        if !files.is_empty() {
            ask_and_end(
                &files,
                &*programs_of_this_device(),
                TrashOfAPass::IsNotKnown,
                root,
                constants::files_aside::COPY_OF_A_REMOVED_PROFILE,
                now,
            );
        }
    }
    Ok(())
}

/// The passes over the waiting files of one profile.
pub(crate) struct Passes {
    files: Arc<WaitingFiles>,
    programs: Arc<dyn OpenFiles>,
    /// The files that have their record in the state database.
    recorded: BTreeSet<PathBuf>,
    running: Option<ProviderCall<Answered>>,
    last: Option<Instant>,
    /// The processor time of the last question.
    took: Duration,
    /// The passes in a row that ended no file.
    in_vain: u32,
    /// The files of another folder that the profile had when it stopped, and
    /// the one pass over them.
    elsewhere: Vec<FileAside>,
    running_elsewhere: Option<ProviderCall<Answered>>,
    /// The files that a pass tried to end and could not, each with the number
    /// of such passes.
    stuck: BTreeMap<PathBuf, u32>,
    /// The log says that files cannot end.
    told: bool,
    /// The files whose folder is not at its path, each since when.
    missing: BTreeMap<PathBuf, Instant>,
    /// The files that a pass made a conflict copy of, by their path, until
    /// the runtime takes them.
    kept_both: Vec<PathBuf>,
}

/// What a pass needs of its profile.
pub(crate) struct Profile<'a> {
    pub trash: Option<&'a Arc<LocalTrash>>,
    pub tags: &'a OpIdTagStore,
    pub device_id: &'a str,
    pub local_root: Option<&'a Path>,
    pub sync_mode: vapor_shared::SyncMode,
    pub path_filter: Option<&'a crate::fs_events::SharedEventPathFilter>,
    pub mode: &'a ProviderCallMode,
    /// The profile knows its local root, and the device has room for the
    /// question.
    pub may_start: bool,
    pub now: SystemTime,
    pub clock: Instant,
}

impl Passes {
    /// With the files that a stop left, each from its record. The profile can
    /// have another folder now. No scan comes to a file that waits in the old
    /// one, so the first tick ends it there.
    pub fn start(
        state_db: &mut DurableStateDb,
        local_root: Option<&Path>,
    ) -> Result<Self, StateDbError> {
        let files = WaitingFiles::default();
        let mut recorded = BTreeSet::new();
        let mut elsewhere = Vec::new();
        for entry in state_db.states_with_prefix(constants::state::FILE_ASIDE_KEY_PREFIX)? {
            match serde_json::from_str::<FileAside>(&entry.value) {
                Ok(mut file) if local_root.is_some_and(|root| file.aside.starts_with(root)) => {
                    // The profile has this folder again.
                    if file.missing_since.take().is_some()
                        && let Ok(value) = serde_json::to_string(&file)
                    {
                        state_db.set_state(&entry.key, &value, entry.updated_at)?;
                    }
                    recorded.insert(file.aside.clone());
                    files.add(file);
                }
                Ok(file) => elsewhere.push(file),
                Err(_) => {
                    state_db.delete_state(&entry.key)?;
                }
            }
        }
        Ok(Self {
            files: Arc::new(files),
            programs: programs_of_this_device(),
            recorded,
            running: None,
            last: None,
            took: Duration::ZERO,
            in_vain: 0,
            elsewhere,
            running_elsewhere: None,
            stuck: BTreeMap::new(),
            told: false,
            missing: BTreeMap::new(),
            kept_both: Vec::new(),
        })
    }

    pub fn files(&self) -> &Arc<WaitingFiles> {
        &self.files
    }

    /// The folder at `from` is at `to` now. The files that wait in it went
    /// along.
    pub fn folder_moved(
        &mut self,
        state_db: &mut DurableStateDb,
        from: &Path,
        to: &Path,
    ) -> Result<(), StateDbError> {
        for file in self.files.all() {
            if let Ok(below) = file.aside.strip_prefix(from)
                && !below.as_os_str().is_empty()
            {
                let aside = to.join(below);
                self.is_at(state_db, file, aside)?;
            }
        }
        Ok(())
    }

    /// A scan found a file that waits at `aside`, which is not its path.
    pub fn found_at(
        &mut self,
        state_db: &mut DurableStateDb,
        aside: PathBuf,
    ) -> Result<(), StateDbError> {
        let name = aside.file_name();
        let file = (self.files.all().into_iter()).find(|file| file.aside.file_name() == name);
        match file {
            // With the file still at its path, this one is a copy of it.
            Some(file) if file.aside.symlink_metadata().is_err() => {
                self.is_at(state_db, file, aside)
            }
            _ => Ok(()),
        }
    }

    fn is_at(
        &mut self,
        state_db: &mut DurableStateDb,
        mut file: FileAside,
        aside: PathBuf,
    ) -> Result<(), StateDbError> {
        self.forget(state_db, &file)?;
        if let Some(name) = file.original.file_name() {
            file.original = aside.with_file_name(name);
        }
        file.aside = aside;
        self.files.add(file);
        Ok(())
    }

    fn forget(
        &mut self,
        state_db: &mut DurableStateDb,
        file: &FileAside,
    ) -> Result<(), StateDbError> {
        state_db.delete_state(&file.state_key())?;
        self.recorded.remove(&file.aside);
        self.missing.remove(&file.aside);
        self.stuck.remove(&file.aside);
        self.files.remove(&file.aside);
        Ok(())
    }

    pub fn take_kept_both(&mut self) -> Vec<PathBuf> {
        std::mem::take(&mut self.kept_both)
    }

    #[cfg(test)]
    pub fn ask(&mut self, programs: Arc<dyn OpenFiles>) {
        self.programs = programs;
    }

    /// No pass starts before [`Self::are_due`].
    #[cfg(test)]
    pub fn hold_off(&mut self) {
        self.last = Some(Instant::now() + Duration::from_secs(1_000_000));
    }

    /// The next tick has a pass, however short ago the last one was.
    #[cfg(test)]
    pub fn are_due(&mut self) {
        self.last = None;
    }

    /// One step: takes the answer of a pass that is over, records the files
    /// that came, and starts the next pass when it is due.
    pub fn tick(
        &mut self,
        state_db: &mut DurableStateDb,
        profile: &Profile<'_>,
    ) -> Result<(), StateDbError> {
        self.end_the_files_elsewhere(state_db, profile)?;
        self.take_the_answer(state_db, profile)?;
        self.record_new_files(state_db, profile.now)?;
        if self.running.is_none() && profile.may_start && self.is_due(profile.clock) {
            self.ask_about_all(state_db, profile)?;
            // A pass that ran right here has its answer.
            self.take_the_answer(state_db, profile)?;
        }
        Ok(())
    }

    /// Ends the files of another folder that the profile had. A program that
    /// has one open gets its name back there, as at the end of a profile. A
    /// folder that is away keeps the record for the next start, for
    /// [`constants::files_aside::MISSING_ELSEWHERE_SECONDS`].
    fn end_the_files_elsewhere(
        &mut self,
        state_db: &mut DurableStateDb,
        profile: &Profile<'_>,
    ) -> Result<(), StateDbError> {
        if !self.elsewhere.is_empty() && profile.may_start {
            let files = std::mem::take(&mut self.elsewhere);
            let programs = Arc::clone(&self.programs);
            let (device_id, now) = (profile.device_id.to_string(), profile.now);
            self.running_elsewhere = Some(ProviderCall::start(
                profile.mode,
                "files-aside-elsewhere",
                move || {
                    let trash = TrashOfAPass::IsNotKnown;
                    ask_and_end(&files, &*programs, trash, (None, None), &device_id, now)
                },
            ));
        }
        let Some(answer) = (self.running_elsewhere.as_mut()).and_then(ProviderCall::take) else {
            return Ok(());
        };
        self.running_elsewhere = None;
        let kept = Duration::from_secs(constants::files_aside::MISSING_ELSEWHERE_SECONDS);
        for (mut file, end) in answer.map_or_else(|_| Vec::new(), |(_, ends)| ends) {
            let is_over = match (&end, file.missing_since) {
                (End::Waits, None) => false,
                // Missing from now on, or there again.
                (End::Waits, Some(_)) | (End::Missing, None) => {
                    file.missing_since = (end == End::Missing).then_some(profile.now);
                    if let Ok(value) = serde_json::to_string(&file)
                        && value.len() <= constants::state::MAX_STATE_VALUE_LENGTH
                    {
                        state_db.set_state(&file.state_key(), &value, profile.now)?;
                    }
                    false
                }
                (End::Missing, Some(since)) => {
                    (profile.now.duration_since(since)).is_ok_and(|for_so| for_so > kept)
                }
                (End::Gone | End::InTheTrash(_) | End::Stays(_), _) => true,
            };
            if is_over {
                state_db.delete_state(&file.state_key())?;
            }
        }
        Ok(())
    }

    /// The last pass of a profile that ends: waits for the one that runs,
    /// and asks about the rest, until `deadline`. A file that this pass does
    /// not end keeps its record. A share that does not answer holds the
    /// worker, and not the end of the profile.
    pub fn finish(
        &mut self,
        state_db: &mut DurableStateDb,
        profile: &Profile<'_>,
        deadline: Instant,
    ) -> Result<(), StateDbError> {
        if self
            .running
            .as_mut()
            .is_some_and(|call| !call.wait_until(deadline))
        {
            return self.record_new_files(state_db, profile.now);
        }
        self.take_the_answer(state_db, profile)?;
        self.record_new_files(state_db, profile.now)?;
        if profile.may_start && !self.files.is_empty() && Instant::now() < deadline {
            self.ask_about_all(state_db, profile)?;
            if let Some(call) = &mut self.running
                && call.wait_until(deadline)
            {
                self.take_the_answer(state_db, profile)?;
            }
        }
        Ok(())
    }

    fn is_due(&self, now: Instant) -> bool {
        use constants::files_aside::{PASS_INTERVAL_OF_ITS_TIME, PASS_INTERVAL_SECONDS};
        if self.files.is_empty() {
            return false;
        }
        // A file that no pass can end (its folder takes no change) costs a
        // question each few minutes. No file waits longer for one.
        let longest = Duration::from_secs(constants::engine::PLANNER_WAIT_MAX_SECONDS);
        let shortest = (self.took * PASS_INTERVAL_OF_ITS_TIME)
            .clamp(Duration::from_secs(PASS_INTERVAL_SECONDS), longest);
        let distance = longest.min(shortest.saturating_mul(1 << self.in_vain.min(16)));
        self.last
            .is_none_or(|last| now.saturating_duration_since(last) >= distance)
    }

    fn record_new_files(
        &mut self,
        state_db: &mut DurableStateDb,
        now: SystemTime,
    ) -> Result<(), StateDbError> {
        // Each file that has a record waits, so equal counts mean no new one.
        if self.files.len() == self.recorded.len() {
            return Ok(());
        }
        for file in self.files.all() {
            if self.recorded.contains(&file.aside) {
                continue;
            }
            self.in_vain = 0;
            // With no record a start after a stop finds the file with a
            // scan, which gives it its name back or makes it a conflict
            // copy.
            if let Ok(value) = serde_json::to_string(&file)
                && value.len() <= constants::state::MAX_STATE_VALUE_LENGTH
            {
                state_db.set_state(&file.state_key(), &value, now)?;
            }
            self.recorded.insert(file.aside);
        }
        Ok(())
    }

    fn ask_about_all(
        &mut self,
        state_db: &DurableStateDb,
        profile: &Profile<'_>,
    ) -> Result<(), StateDbError> {
        self.last = Some(profile.clock);
        let adopted = match profile.local_root {
            Some(root) => AdoptedLocalRoot::recorded(state_db, root)?,
            None => None,
        };
        let root = profile.local_root.map(Path::to_path_buf);
        let files = self.files.all();
        let programs = Arc::clone(&self.programs);
        let trash = profile.trash.cloned();
        let device_id = profile.device_id.to_string();
        let now = profile.now;
        self.running = Some(ProviderCall::start(
            profile.mode,
            "files-aside",
            move || {
                ask_and_end(
                    &files,
                    &*programs,
                    TrashOfAPass::Is(trash.as_deref()),
                    (adopted.as_ref(), root.as_deref()),
                    &device_id,
                    now,
                )
            },
        ));
        Ok(())
    }

    fn take_the_answer(
        &mut self,
        state_db: &mut DurableStateDb,
        profile: &Profile<'_>,
    ) -> Result<(), StateDbError> {
        let Some(answer) = self.running.as_mut().and_then(ProviderCall::take) else {
            return Ok(());
        };
        self.running = None;
        let ends = match answer {
            Ok((took, ends)) => {
                self.took = took;
                ends
            }
            Err(panic) => {
                crate::logging::warning(
                    "The look for programs that have an old file open failed; the files wait for the next one",
                    &[("error", panic)],
                );
                Vec::new()
            }
        };
        let mut emptied = BTreeMap::new();
        for (file, end) in ends {
            match &end {
                End::Waits => {
                    *self.stuck.entry(file.aside).or_default() += 1;
                    continue;
                }
                End::Missing => {
                    let since = *self
                        .missing
                        .entry(file.aside.clone())
                        .or_insert(profile.clock);
                    let limit = Duration::from_secs(constants::files_aside::MISSING_SECONDS);
                    if profile.clock.saturating_duration_since(since) < limit {
                        continue;
                    }
                }
                End::Gone | End::InTheTrash(_) => {
                    let _ = profile.tags.remove(&file.aside);
                }
                End::Stays(at) => {
                    let _ = profile.tags.relocate_side_file(&file.aside, at);
                    if *at != file.original {
                        self.kept_both.push(file.original.clone());
                    }
                    state_db.enqueue_intents_coalesced(
                        &[(at.clone(), PendingIntentKind::Upload, profile.now)],
                        crate::safeguards::IntentSource::Fresh,
                    )?;
                }
            }
            self.forget(state_db, &file)?;
            emptied.insert(file.original.parent().map(Path::to_path_buf), file.original);
        }
        self.in_vain = if emptied.is_empty() {
            self.in_vain.saturating_add(1)
        } else {
            0
        };
        self.say_whether_files_can_end();
        // A folder that the cloud removed stays while a file of it waits.
        for gone in emptied.values() {
            crate::executor::ask_about_folder_that_lost(
                state_db,
                profile.local_root,
                profile.sync_mode,
                profile.path_filter,
                gone,
                profile.now,
            );
        }
        Ok(())
    }
}

impl Passes {
    /// One line when files wait on and on, and one when that is over.
    fn say_whether_files_can_end(&mut self) {
        let mut stuck = (self.stuck.iter())
            .filter(|(_, passes)| **passes >= constants::files_aside::PASSES_BEFORE_A_WARNING)
            .map(|(aside, _)| aside);
        match (stuck.next(), self.told) {
            (None, true) => {
                self.told = false;
                crate::logging::info("Old versions of files can end again", &[]);
            }
            (Some(first), false) => {
                self.told = true;
                crate::logging::warning(
                    "Old versions of files cannot be removed, and stay under a temporary name; Vapor tries again",
                    &[
                        ("files", (1 + stuck.count()).to_string()),
                        ("first", first.display().to_string()),
                    ],
                );
            }
            _ => {}
        }
    }
}

/// Says in the log which file stayed for the user, and why.
fn note_what_stays(file: &FileAside, hold: &Hold, end: &End) {
    let (what, place) = match end {
        End::Gone | End::Waits | End::Missing => return,
        End::InTheTrash(entry) => ("trash_entry", entry.clone()),
        End::Stays(at) => ("kept_as", at.display().to_string()),
    };
    let why = match hold {
        Hold::Nobody => "it changed while it waited".to_string(),
        Hold::Program(Some(program)) => format!("{program} has it open"),
        Hold::Program(None) => "a program has it open".to_string(),
        Hold::Unknown | Hold::CannotAsk => "the system did not say who has it open".to_string(),
    };
    crate::logging::info(
        "Kept an old version of a file that a program may still write into",
        &[
            ("path", file.original.display().to_string()),
            (what, place),
            ("reason", why),
        ],
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::trash::TrashSettings;
    use std::io::Write as _;
    use vapor_platform::open_files::InMemoryOpenFiles;
    use vapor_platform::{InMemoryTrashBin, NativeFilesystemCapabilities};

    /// A local folder with `notes.txt`, which has the bytes of the cloud,
    /// and the old version of it aside.
    struct Fixture {
        folder: PathBuf,
        state: PathBuf,
        state_db: DurableStateDb,
        passes: Passes,
        trash: Option<Arc<LocalTrash>>,
        tags: OpIdTagStore,
        clock: Instant,
        now: SystemTime,
        _temp: tempfile::TempDir,
    }

    impl Fixture {
        fn new() -> Self {
            let temp = tempfile::TempDir::new().expect("temp dir");
            let folder = temp.path().join("local");
            fs::create_dir(&folder).expect("the local folder");
            let folder = vapor_shared::paths::canonicalize(&folder).expect("its path");
            let state = temp.path().join("state");
            let mut state_db =
                DurableStateDb::open(state.join("vapor.sqlite")).expect("a state database");
            fs::write(folder.join("notes.txt"), b"new").expect("the new version");
            let trash = LocalTrash::new(
                "default",
                temp.path().join("trash"),
                TrashSettings::default(),
                Arc::new(InMemoryTrashBin::unsupported()),
            );
            Self {
                passes: Passes::start(&mut state_db, Some(&folder)).expect("nothing waits"),
                folder,
                state,
                state_db,
                trash: Some(Arc::new(trash)),
                tags: OpIdTagStore::new(Arc::new(NativeFilesystemCapabilities::for_current_host())),
                clock: Instant::now(),
                now: at(1_000),
                _temp: temp,
            }
        }

        fn with_no_trash() -> Self {
            let mut fixture = Self::new();
            let off = TrashSettings {
                enabled: false,
                ..TrashSettings::default()
            };
            fixture.trash = fixture
                .trash
                .map(|trash| Arc::new(trash.with_settings(off)));
            fixture
        }

        /// The old version of `name`, aside for the `count`-th time.
        fn an_old_file(&mut self, name: &str, count: usize) -> PathBuf {
            // The tests run in one process, and a waiting file is known by
            // its name.
            static FILES: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
            let file = FILES.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let original = self.folder.join(name);
            let aside = crate::conflict::aside_path(&original, &format!("mac-{file}-{count}"));
            fs::write(&aside, b"old").expect("the old version");
            let file = FileAside::at(&aside, &original, "replaced")
                .expect("a look")
                .expect("a file");
            self.passes.files().add(file);
            aside
        }

        fn programs(&mut self, answer: impl Fn(&Path) -> Hold + Send + Sync + 'static) {
            self.passes
                .ask(Arc::new(InMemoryOpenFiles::answering(answer)));
        }

        fn pass_in(&mut self, may_start: bool) {
            let profile = Profile {
                trash: self.trash.as_ref(),
                tags: &self.tags,
                device_id: "mac",
                local_root: Some(&self.folder),
                sync_mode: vapor_shared::SyncMode::TwoWay,
                path_filter: None,
                mode: &ProviderCallMode::Inline,
                may_start,
                now: self.now,
                clock: self.clock,
            };
            self.passes
                .tick(&mut self.state_db, &profile)
                .expect("a tick");
        }

        fn pass(&mut self) {
            self.passes.are_due();
            self.pass_in(true);
        }

        /// The names in the folder but `notes.txt`.
        fn others(&self) -> Vec<String> {
            let mut names: Vec<_> = fs::read_dir(&self.folder)
                .expect("the folder")
                .map(|entry| entry.expect("an entry").file_name())
                .map(|name| name.into_string().expect("text"))
                .filter(|name| name != "notes.txt")
                .collect();
            names.sort();
            names
        }

        fn in_the_trash(&self) -> Vec<crate::trash::TrashEntry> {
            self.trash.as_ref().expect("a trash").list()
        }

        fn records(&self) -> usize {
            self.state_db
                .count_states_with_prefix(constants::state::FILE_ASIDE_KEY_PREFIX)
                .expect("the records")
        }

        fn uploads(&self) -> Vec<PathBuf> {
            self.state_db
                .queued_paths_of_kind(PendingIntentKind::Upload)
                .expect("the queue")
        }
    }

    fn at(seconds: u64) -> SystemTime {
        SystemTime::UNIX_EPOCH + Duration::from_secs(1_766_000_000 + seconds)
    }

    fn held(_: &Path) -> Hold {
        Hold::Program(Some("an editor".to_string()))
    }

    #[test]
    fn an_old_file_that_nobody_has_goes_with_its_record() {
        let mut fixture = Fixture::new();
        fixture.an_old_file("notes.txt", 1);
        // A second landing on the same file came before the pass.
        fixture.an_old_file("notes.txt", 2);
        fixture.pass_in(false);
        assert_eq!((fixture.others().len(), fixture.records()), (2, 2));

        fixture.pass();

        assert_eq!(fixture.others(), Vec::<String>::new());
        assert_eq!(fixture.records(), 0);
        assert!(fixture.passes.files().is_empty());
        assert!(fixture.in_the_trash().is_empty());
        assert!(fixture.uploads().is_empty());
    }

    #[test]
    fn a_program_that_has_an_old_file_open_writes_on_into_the_trash() {
        let mut fixture = Fixture::new();
        let aside = fixture.an_old_file("notes.txt", 1);
        let mut program = fs::File::options()
            .append(true)
            .open(&aside)
            .expect("open since before");
        fixture.programs(held);

        fixture.pass();
        program.write_all(b" and an edit").expect("it saves late");
        drop(program);

        let entries = fixture.in_the_trash();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].original_path, fixture.folder.join("notes.txt"));
        assert_eq!(entries[0].reason, "replaced");
        let restored = fixture
            .trash
            .as_ref()
            .expect("a trash")
            .restore(&entries[0].id)
            .expect("a restore");
        assert_eq!(fs::read(restored).expect("its bytes"), b"old and an edit");
        assert_eq!(
            fs::read(fixture.folder.join("notes.txt")).expect("new"),
            b"new"
        );
        assert_eq!(fixture.records(), 0);
    }

    #[test]
    fn with_no_trash_an_open_file_is_a_conflict_copy_that_goes_up() {
        let mut fixture = Fixture::with_no_trash();
        fixture.an_old_file("notes.txt", 1);
        fixture.programs(held);

        fixture.pass();

        let others = fixture.others();
        assert_eq!(others.len(), 1);
        assert!(others[0].starts_with("notes~conflict-mac-"), "{others:?}");
        assert_eq!(fixture.uploads(), [fixture.folder.join(&others[0])]);
        assert_eq!(
            fixture.passes.take_kept_both(),
            [fixture.folder.join("notes.txt")]
        );
        assert_eq!(fixture.records(), 0);
    }

    /// The file of a deletion has no other file at its name.
    #[test]
    fn with_no_trash_an_open_file_whose_name_is_free_gets_it_back() {
        let mut fixture = Fixture::with_no_trash();
        fixture.an_old_file("gone.txt", 1);
        fixture.programs(held);

        fixture.pass();

        assert_eq!(fixture.others(), ["gone.txt"]);
        assert_eq!(fixture.uploads(), [fixture.folder.join("gone.txt")]);
        assert!(fixture.passes.take_kept_both().is_empty());
    }

    #[test]
    fn a_question_with_no_answer_counts_as_a_yes() {
        for (trash_is_on, answer, stays) in [
            (true, Hold::Unknown, true),
            (false, Hold::Unknown, true),
            (true, Hold::CannotAsk, true),
            // Each change from the cloud would leave a conflict copy there.
            (false, Hold::CannotAsk, false),
        ] {
            let case = format!("{answer:?} with a trash: {trash_is_on}");
            if answer == Hold::CannotAsk {
                fs_ops::a_share::pretend();
            }
            let mut fixture = if trash_is_on {
                Fixture::new()
            } else {
                Fixture::with_no_trash()
            };
            fixture.an_old_file("notes.txt", 1);
            fixture.programs(move |_| answer.clone());

            fixture.pass();

            let kept = fixture.in_the_trash().len() + fixture.others().len();
            assert_eq!(kept == 1, stays, "{case}");
            assert_eq!(fixture.records(), 0, "{case}");
        }
    }

    #[test]
    fn a_file_that_a_program_wrote_and_closed_while_it_waited_stays() {
        let mut fixture = Fixture::new();
        let aside = fixture.an_old_file("notes.txt", 1);
        let mut program = fs::File::options()
            .append(true)
            .open(&aside)
            .expect("open since before");
        program.write_all(b" and an edit").expect("it saves");
        drop(program);

        fixture.pass();

        assert_eq!(fixture.in_the_trash().len(), 1);
        assert_eq!(fixture.others(), Vec::<String>::new());
    }

    /// The end of a mapping sets the change time and nothing else.
    #[test]
    fn a_file_with_another_change_time_stays() {
        let mut fixture = Fixture::new();
        let aside = fixture.an_old_file("notes.txt", 1);
        if !fs_ops::volume_keeps_change_times(&aside) {
            return;
        }
        let mut file = fixture.passes.files().all().remove(0);
        let Some(changed_at) = &mut file.seen.changed_at else {
            // Windows gives none.
            return;
        };
        *changed_at -= Duration::from_secs(1);
        fixture.passes.files().add(file);

        fixture.pass();

        assert_eq!(fixture.in_the_trash().len(), 1);
    }

    #[test]
    fn a_start_after_a_stop_goes_on_with_the_files_that_waited() {
        let mut fixture = Fixture::new();
        let aside = fixture.an_old_file("notes.txt", 1);
        fixture.pass_in(false);
        assert!(waits(&aside));

        let folder = fixture.folder.clone();
        fixture.passes =
            Passes::start(&mut fixture.state_db, Some(&folder)).expect("the next start");
        assert!(waits(&aside), "the record names it");

        fixture.pass();
        assert_eq!(fixture.others(), Vec::<String>::new());
        assert_eq!(fixture.records(), 0);
    }

    /// The answer waits for something else than the processor, as on a device that is
    /// busy with other programs.
    #[cfg(unix)]
    #[test]
    fn a_question_that_waits_for_the_processor_does_not_put_the_next_one_off() {
        let mut fixture = Fixture::new();
        let asked = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        fixture.programs({
            let asked = asked.clone();
            move |_| {
                asked.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                let (nobody_sends, waits) = std::sync::mpsc::channel::<()>();
                let _ = waits.recv_timeout(Duration::from_millis(200));
                drop(nobody_sends);
                Hold::Nobody
            }
        });
        fixture.an_old_file("first.txt", 1);
        fixture.pass();
        assert_eq!(asked.load(std::sync::atomic::Ordering::Relaxed), 1);

        // Fifty times the 200 ms would be ten seconds.
        fixture.an_old_file("second.txt", 1);
        fixture.clock += Duration::from_secs(constants::files_aside::PASS_INTERVAL_SECONDS);
        fixture.pass_in(true);
        assert_eq!(asked.load(std::sync::atomic::Ordering::Relaxed), 2);
    }

    /// The old folder is on a share. What the user gets is a copy next to
    /// the file, also with the trash on: the pass does not know the trash of
    /// that folder.
    #[test]
    fn a_start_with_another_folder_keeps_what_a_program_can_have_open_in_the_old_one() {
        fs_ops::a_share::pretend();
        let mut fixture = Fixture::new();
        fixture.an_old_file("notes.txt", 1);
        fixture.pass_in(false);

        fixture.passes = Passes::start(&mut fixture.state_db, Some(Path::new("/another")))
            .expect("the next start");
        fixture.programs(|_| Hold::CannotAsk);
        fixture.pass_in(true);

        let others = fixture.others();
        assert_eq!(others.len(), 1, "{others:?}");
        assert!(others[0].starts_with("notes~conflict-mac-"), "{others:?}");
        assert_eq!(fixture.records(), 0);
    }

    /// Another disk can be at the path of the one with the old folder.
    #[test]
    fn a_file_that_is_not_in_the_old_folder_keeps_its_record() {
        let mut fixture = Fixture::new();
        let aside = fixture.an_old_file("notes.txt", 1);
        fixture.pass_in(false);
        fs::remove_file(&aside).expect("the disk is away");

        // The disk can be away for long before the profile gets another folder.
        let kept = Duration::from_secs(constants::files_aside::MISSING_ELSEWHERE_SECONDS);
        for (after, records) in [(kept * 2, 1), (kept * 3, 1), (kept * 5, 1), (kept * 7, 0)] {
            if after == kept * 5 {
                // The profile had the folder again for some time.
                Passes::start(&mut fixture.state_db, Some(&fixture.folder)).expect("a start");
            }
            fixture.passes = Passes::start(&mut fixture.state_db, Some(Path::new("/another")))
                .expect("the next start");
            fixture.now = at(1_000) + after;
            fixture.pass_in(true);

            assert_eq!(fixture.records(), records, "{after:?} later");
        }
    }

    /// The disk of the old folder is there again, and read-only.
    #[cfg(unix)]
    #[test]
    fn a_file_in_the_old_folder_that_is_there_again_is_no_longer_missing() {
        use std::os::unix::fs::PermissionsExt as _;
        let mut fixture = Fixture::new();
        let aside = fixture.an_old_file("notes.txt", 1);
        fixture.pass_in(false);
        let away = fixture.state.join("away");
        fs::rename(&aside, &away).expect("the disk is away");
        let start = |fixture: &mut Fixture| {
            fixture.passes = Passes::start(&mut fixture.state_db, Some(Path::new("/another")))
                .expect("the next start");
            fixture.pass_in(true);
            let records = fixture
                .state_db
                .states_with_prefix(constants::state::FILE_ASIDE_KEY_PREFIX)
                .expect("the records");
            let file: FileAside = serde_json::from_str(&records[0].value).expect("a record");
            file.missing_since
        };
        assert_eq!(start(&mut fixture), Some(at(1_000)));

        fs::rename(&away, &aside).expect("the disk is back");
        let mode = |mode| fs::set_permissions(&fixture.folder, fs::Permissions::from_mode(mode));
        mode(0o500).expect("read-only");
        if fs::write(fixture.folder.join("probe"), b"").is_ok() {
            // Running as a user that permissions do not stop.
            return;
        }
        let since = start(&mut fixture);
        fs::set_permissions(&fixture.folder, fs::Permissions::from_mode(0o700)).expect("open");

        assert_eq!(since, None);
    }

    /// No scan comes to the old folder any more.
    #[test]
    fn a_start_with_another_folder_ends_the_files_in_the_old_one() {
        let mut fixture = Fixture::new();
        let nobodys = fixture.an_old_file("notes.txt", 1);
        let open = fixture.an_old_file("gone.txt", 2);
        fixture.pass_in(false);

        fixture.passes = Passes::start(&mut fixture.state_db, Some(Path::new("/another")))
            .expect("the next start");
        fixture.programs(move |path| {
            if path == open {
                held(path)
            } else {
                Hold::Nobody
            }
        });
        fixture.pass_in(false);
        assert_eq!(fixture.records(), 2, "the profile waits for its folder");
        fixture.pass_in(true);

        assert!(!nobodys.exists() && !waits(&nobodys));
        assert_eq!(fixture.others(), ["gone.txt"]);
        assert_eq!(fixture.records(), 0);
        assert!(fixture.uploads().is_empty(), "the folder syncs no more");
    }

    #[test]
    fn a_question_is_about_a_bounded_number_of_files() {
        let mut fixture = Fixture::with_no_trash();
        let most = constants::files_aside::MOST_FILES_OF_A_PASS;
        let first = fixture.an_old_file("notes.txt", 0);
        for count in 1..=most {
            fixture.an_old_file("notes.txt", count);
        }
        let first_is_there = Arc::new(Mutex::new(Vec::new()));
        fixture.programs({
            let first_is_there = first_is_there.clone();
            move |_| {
                (first_is_there.lock().expect("lock")).push(first.exists());
                Hold::Nobody
            }
        });

        fixture.pass();

        let seen = first_is_there.lock().expect("lock");
        assert_eq!(seen.len(), most + 1);
        assert!(seen[most - 1], "the files of the first question were there");
        assert!(!seen[most], "and ended before the second one");
        assert_eq!(fixture.others(), Vec::<String>::new());
    }

    /// HFS+, exFAT, and FAT32 keep no change time, so a write through a
    /// mapping that ended leaves no trace.
    #[test]
    fn on_a_volume_with_no_change_times_an_old_file_goes_to_the_trash_and_from_there() {
        fs_ops::a_share::pretend();
        let mut fixture = Fixture::new();
        fixture.an_old_file("notes.txt", 1);

        fixture.pass();

        assert_eq!(fixture.in_the_trash().len(), 1);
        assert_eq!(fixture.others(), Vec::<String>::new());
        let trash = fixture.trash.as_ref().expect("a trash");
        let last_day = at(1_000) + trash.settings().retention;
        assert_eq!(trash.purge_expired(last_day - Duration::from_secs(60)), 0);
        assert_eq!(trash.purge_expired(last_day + Duration::from_secs(60)), 1);
        assert!(fixture.in_the_trash().is_empty());
    }

    /// The trash is off, or no rename ever takes a file of the volume. A
    /// conflict copy after each change that the cloud sends would be the
    /// other way.
    #[cfg(unix)]
    #[test]
    fn with_no_trash_that_takes_it_the_look_decides_about_a_file_on_such_a_volume() {
        fs_ops::a_share::pretend();
        use std::os::unix::fs::PermissionsExt as _;
        // The volume refuses the folder, in one of two ways, or has it on
        // another file system.
        let on = ["notes.txt/in-a-file", "closed/a-folder", "a-folder"];
        let each = std::iter::once(None).chain(on.map(Some));
        for (place, changed) in each.flat_map(|place| [(place, false), (place, true)]) {
            let case = format!("a trash: {place:?}, changed: {changed}");
            let mut fixture = Fixture::with_no_trash();
            if let Some(place) = place {
                let trash = fixture.trash.take().expect("a trash");
                let mut trash = trash.with_settings(TrashSettings::default());
                trash.rename_crosses_devices = true;
                let volume = fixture.folder.parent().expect("a volume").join("volume");
                fs::create_dir_all(&volume).expect("a volume");
                fs::write(volume.join("notes.txt"), b"a file").expect("a file");
                fs::create_dir(volume.join("closed")).expect("a folder");
                fs::set_permissions(volume.join("closed"), fs::Permissions::from_mode(0o500))
                    .expect("close");
                trash.pinned_volume = Some(volume.join(place));
                fixture.trash = Some(Arc::new(trash));
            }
            let aside = fixture.an_old_file("notes.txt", 1);
            if changed {
                fs::write(&aside, b"old and an edit").expect("a program saves");
            }

            fixture.pass();

            assert_eq!(fixture.others().len(), usize::from(changed), "{case}");
            assert!(fixture.in_the_trash().is_empty(), "{case}");
        }
    }

    /// As on a disk that is full, or a share that does not answer.
    #[test]
    fn a_trash_that_fails_for_a_moment_is_no_trash_that_is_off() {
        fs_ops::a_share::pretend();
        for the_volume_is_known in [true, false] {
            let mut fixture = Fixture::new();
            let trash = fixture.trash.take().expect("a trash");
            let mut trash = trash.with_settings(TrashSettings::default());
            if the_volume_is_known {
                // A place that cannot be made now, for a cause that is none of
                // those that stay.
                let taken = fixture.state.join("a-file-has-the-name");
                fs::write(&taken, b"a file").expect("a file");
                trash.pinned_volume = Some(taken);
            } else {
                // The look at the share gave the volume of the runtime
                // directory.
                trash.rename_crosses_devices = true;
            }
            fixture.trash = Some(Arc::new(trash));
            fixture.an_old_file("notes.txt", 1);

            fixture.pass();

            let others = fixture.others();
            assert_eq!(others.len(), 1, "{the_volume_is_known}: {others:?}");
            assert!(others[0].starts_with("notes~conflict-mac-"), "{others:?}");
            assert!(fixture.in_the_trash().is_empty(), "{the_volume_is_known}");
        }
    }

    /// New versions come and go next to a file that stays.
    #[cfg(unix)]
    #[test]
    fn the_log_names_a_file_that_cannot_end_while_others_end() {
        use std::os::unix::fs::PermissionsExt as _;
        let mut fixture = Fixture::new();
        let closed = fixture.folder.join("closed");
        fs::create_dir(&closed).expect("a folder");
        let stays = fixture.an_old_file("closed/notes.txt", 0);
        fs::set_permissions(&closed, fs::Permissions::from_mode(0o500)).expect("close");
        for count in 1..=constants::files_aside::PASSES_BEFORE_A_WARNING {
            fixture.an_old_file("notes.txt", count as usize);
            fixture.pass();
        }
        let told = fixture.passes.told;
        fs::set_permissions(&closed, fs::Permissions::from_mode(0o700)).expect("open");
        if !stays.exists() {
            // Running as a user that permissions do not stop.
            return;
        }
        assert!(told, "one file ends with each pass, and one never does");
        assert_eq!(fixture.records(), 1);

        fixture.pass();

        assert!(!stays.exists() && !fixture.passes.told);
    }

    #[test]
    fn the_log_says_one_time_that_files_cannot_end() {
        let mut fixture = Fixture::new();
        fixture.an_old_file("notes.txt", 1);
        let set_root = |fixture: &mut Fixture, identity: &str| {
            crate::root_identity::record_identity(
                &mut fixture.state_db,
                crate::root_identity::RootSide::Local,
                identity,
                at(0),
            )
            .expect("an identity");
        };
        let marker = vapor_providers::root_marker::write_marker(&fixture.folder, "mac", at(0))
            .expect("marker");
        set_root(&mut fixture, "another root");
        for _ in 1..constants::files_aside::PASSES_BEFORE_A_WARNING {
            fixture.pass();
        }
        assert!(!fixture.passes.told);
        fixture.pass();
        assert!(fixture.passes.told);

        set_root(&mut fixture, &marker.root_id);
        fixture.pass();
        assert!(!fixture.passes.told);
        assert_eq!(fixture.records(), 0);
    }

    /// A share that does not answer holds the worker of the pass.
    #[test]
    fn the_end_of_a_profile_waits_for_no_pass_past_its_deadline() {
        let mut fixture = Fixture::new();
        fixture.an_old_file("notes.txt", 1);
        let (answer, wait) = std::sync::mpsc::channel::<()>();
        let wait = Mutex::new(wait);
        fixture.programs(move |_| {
            let _ = wait.lock().expect("lock").recv();
            Hold::Nobody
        });
        let mode = ProviderCallMode::Threaded { waker: None };
        let profile = Profile {
            trash: fixture.trash.as_ref(),
            tags: &fixture.tags,
            device_id: "mac",
            local_root: Some(&fixture.folder),
            sync_mode: vapor_shared::SyncMode::TwoWay,
            path_filter: None,
            mode: &mode,
            may_start: true,
            now: at(1_000),
            clock: fixture.clock,
        };

        for _ in 0..2 {
            fixture
                .passes
                .finish(&mut fixture.state_db, &profile, Instant::now())
                .expect("the end");
        }
        assert_eq!(fixture.records(), 1, "the next start goes on with it");

        drop(answer);
        let in_time = Instant::now() + Duration::from_secs(60);
        fixture
            .passes
            .finish(&mut fixture.state_db, &profile, in_time)
            .expect("the end");
        assert_eq!(fixture.records(), 0);
        assert_eq!(fixture.others(), Vec::<String>::new());
    }

    #[test]
    fn a_file_whose_folder_got_another_name_ends_there() {
        for vapor_renamed_it in [true, false] {
            let mut fixture = Fixture::new();
            let [old, new] = ["docs", "papers"].map(|name| fixture.folder.join(name));
            fs::create_dir(&old).expect("a folder");
            let aside = fixture.an_old_file("docs/plan.txt", 1);
            fixture.pass_in(false);
            fs::rename(&old, &new).expect("another name");
            let moved = new.join(aside.file_name().expect("a name"));
            if vapor_renamed_it {
                fixture
                    .passes
                    .folder_moved(&mut fixture.state_db, &old, &new)
                    .expect("a move");
            } else {
                // Nobody told Vapor yet, and a pass comes first.
                fixture.pass();
                assert!(waits(&moved), "the scan leaves it alone");
                assert_eq!(waits_at(&moved), Some(aside));
                fixture
                    .passes
                    .found_at(&mut fixture.state_db, moved.clone())
                    .expect("a scan");
            }
            assert_eq!(waits_at(&moved), Some(moved.clone()));
            fixture.pass_in(false);
            assert_eq!(fixture.records(), 1);

            fixture.pass();

            assert!(!moved.exists(), "Vapor renamed it: {vapor_renamed_it}");
            assert_eq!(fixture.records(), 0);
            assert!(fixture.uploads().is_empty());
        }
    }

    /// The user duplicated the folder in which the file waits.
    #[test]
    fn a_copy_of_a_file_that_waits_takes_no_record() {
        let mut fixture = Fixture::new();
        let aside = fixture.an_old_file("notes.txt", 1);
        fixture.pass_in(false);
        let copy = fixture.folder.join("a copy");
        fs::create_dir(&copy).expect("a folder");
        let copy = copy.join(aside.file_name().expect("a name"));
        fs::copy(&aside, &copy).expect("a copy");

        fixture
            .passes
            .found_at(&mut fixture.state_db, copy)
            .expect("a scan");

        assert_eq!(waits_at(&aside), Some(aside.clone()));
        fixture.pass();
        assert!(!aside.exists());
    }

    /// The user removed the folder with the file that waited in it.
    #[test]
    fn a_file_whose_folder_is_gone_is_forgotten_after_a_while() {
        let mut fixture = Fixture::new();
        fs::create_dir(fixture.folder.join("docs")).expect("a folder");
        fixture.an_old_file("docs/plan.txt", 1);
        fixture.pass_in(false);
        fs::remove_dir_all(fixture.folder.join("docs")).expect("the user removes it");

        fixture.pass();
        assert_eq!(fixture.records(), 1);
        fixture.clock += Duration::from_secs(constants::files_aside::MISSING_SECONDS);
        fixture.pass();

        assert_eq!(fixture.records(), 0);
        assert!(fixture.passes.files().is_empty());
    }

    #[test]
    fn a_disk_that_is_away_keeps_the_files_as_they_are() {
        let mut fixture = Fixture::new();
        let aside = fixture.an_old_file("notes.txt", 1);
        vapor_providers::root_marker::write_marker(&fixture.folder, "mac", at(0)).expect("marker");
        crate::root_identity::record_identity(
            &mut fixture.state_db,
            crate::root_identity::RootSide::Local,
            "another root",
            at(0),
        )
        .expect("the profile adopted another folder");

        fixture.pass();

        assert!(aside.exists());
        assert_eq!(fixture.records(), 1);
        assert!(waits(&aside));
    }

    #[test]
    fn questions_keep_their_distance_and_go_apart_when_nothing_ends() {
        let mut fixture = Fixture::with_no_trash();
        let count = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        fixture.programs({
            let count = count.clone();
            move |_| {
                count.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                Hold::Nobody
            }
        });
        let asked = || count.load(std::sync::atomic::Ordering::Relaxed);
        let start = fixture.clock;
        let second = |fixture: &mut Fixture, seconds: u64| {
            fixture.clock = start + Duration::from_secs(seconds);
            fixture.pass_in(true);
        };

        // The first file is asked about at once, the next one some seconds
        // later.
        fixture.an_old_file("notes.txt", 1);
        second(&mut fixture, 0);
        assert_eq!(asked(), 1);
        fixture.an_old_file("notes.txt", 2);
        second(&mut fixture, 1);
        assert_eq!(asked(), 1);
        second(&mut fixture, 3);
        assert_eq!(asked(), 2);
        assert_eq!(fixture.others(), Vec::<String>::new());

        // Nothing waits: no question.
        second(&mut fixture, 100);
        assert_eq!(asked(), 2);

        // Another folder is at the path of the root, so no pass ends the
        // file.
        crate::root_identity::record_identity(
            &mut fixture.state_db,
            crate::root_identity::RootSide::Local,
            "another root",
            at(0),
        )
        .expect("the profile adopted another folder");
        fixture.an_old_file("notes.txt", 3);
        for elapsed in 101..=1_300 {
            second(&mut fixture, elapsed);
        }
        let in_vain = asked() - 2;
        assert!(
            (8..=16).contains(&in_vain),
            "{in_vain} questions in 20 minutes"
        );
    }

    #[test]
    fn the_state_of_a_profile_goes_after_the_old_files_that_it_names() {
        let mut fixture = Fixture::new();
        let nobodys = fixture.an_old_file("notes.txt", 1);
        // In a folder that the profile had before.
        let before = fixture.state.join("the-folder-before");
        fs::create_dir(&before).expect("a folder");
        let in_the_old_one = crate::conflict::aside_path(&before.join("notes.txt"), "before-1");
        fs::write(&in_the_old_one, b"old").expect("an old version");
        let file = FileAside::at(&in_the_old_one, &before.join("notes.txt"), "replaced")
            .expect("a look")
            .expect("a file");
        fixture.passes.files().add(file);
        fixture.pass_in(false);
        fixture
            .state_db
            .set_state(
                constants::state::LOCAL_ROOT_PATH_KEY,
                fixture.folder.to_str().expect("text"),
                at(0),
            )
            .expect("the path of the root");

        let first = constants::profile::DEFAULT_PROFILE_ID;
        end_what_a_stop_left(&fixture.state, first, at(1_000)).expect("a pass");
        end_what_a_stop_left(&fixture.state, "no-such-profile", at(1_000)).expect("nothing");

        assert!(!nobodys.exists() && !in_the_old_one.exists());
        assert_eq!(fixture.others(), Vec::<String>::new());
    }
}
