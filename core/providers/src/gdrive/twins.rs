//! One object for a name that two devices made at the same moment.
//!
//! Drive lets two objects in one folder have one name, and a create is
//! a lookup followed by a request. Two devices that send the same new
//! file, or make the same new folder, in the same moment both find the
//! name free, and both create. The name then stands for the object that
//! Drive made first ([`super::names_the_path_first`]) on every device,
//! and the other object reaches no device.
//!
//! The device that made the later object takes it out again. Each
//! create leaves a record with the daemon, and a changes poll reads the
//! name in its folder when the create has landed:
//!
//! - A file goes to the trash of Drive when the object that Drive made
//!   first is a file with the same content. With other content both
//!   stay, and the user is asked about the name.
//! - A folder is merged into the folder that Drive made first: what it
//!   holds moves there, a file that this device made and that is there
//!   already with the same content goes to the trash, and the folder
//!   goes to the trash when a listing shows it empty.
//!
//! Only the device that made an object takes it out, and only after a
//! read showed the other object with the same content. A read that
//! fails takes nothing out.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

use serde::{Deserialize, Serialize};

use super::{
    API_BASE, COMMIT_AFTER_ITS_BYTES, DUPLICATE_NAME_PAGE, FILE_FIELDS, FOLDER_MIME, GdFile,
    GdFileList, GoogleDriveProvider, OP_ID_PROPERTY, OP_MOVED_PROPERTY, REPLACED_CHECK_MAX_AGE,
    REPLACED_WORK_ATTEMPTS, REPLACED_WORK_PER_POLL, bare_change, epoch_millis_now, escape_query,
    is_google_native_non_folder, moved_mark, names_the_path_first, oauth, parse_rfc3339_millis,
};
use crate::{FollowUpChange, ProviderError, RemoteChange, RemoteChangeKind, RemotePath, logging};

/// The property of a folder that an upload made on its way: a random
/// token, which is also in the record of that create. A folder that
/// carries the token of a record is the folder of that create.
pub(super) const MADE_PROPERTY: &str = "vaporMade";

/// Set on an object when the device that made it takes it out as the
/// later one of two under one name, to the id of the object that keeps
/// the name. The changes feed reads it: such an object in the trash is
/// no removal of its path.
pub(super) const TWIN_PROPERTY: &str = "vaporTwin";

/// How long after the answer of a create its check waits. The object
/// that Drive made first can still be on its way then: a commit
/// answers up to a second after its bytes are in, as measured for the
/// versions of a file ([`COMMIT_AFTER_ITS_BYTES`]).
pub(super) const TWIN_CHECK_WAIT: Duration = COMMIT_AFTER_ITS_BYTES;

/// How long two objects that two devices made under one name are no
/// name to ask the user about: the device that made the later one
/// still takes it out. It checks at its first poll after the create,
/// and this is ten polls at the slowest cadence.
pub(super) const TWIN_GRACE: Duration =
    Duration::from_secs(10 * vapor_shared::constants::engine::REMOTE_POLL_THROTTLED_SECONDS);

/// The most requests one poll spends here. The poll is the feed, and
/// it must stay quick.
const TWIN_REQUESTS_PER_POLL: usize = REPLACED_WORK_PER_POLL;

/// What the daemon stores for the check of one create
/// ([`crate::Provider::take_follow_up_changes`]). It holds ids, a
/// name, a hash, and a tag: no token and no address of an upload
/// session.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) enum TwinRecord {
    NewFile(NewFile),
    NewFolder(NewFolder),
}

/// A file that an upload of this device made under a name that its
/// lookup found free.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct NewFile {
    /// The cloud root the upload wrote into.
    root_id: String,
    parent_id: String,
    name: String,
    /// What the upload wrote.
    md5: String,
    /// The tag the upload put on the file. The file that carries it,
    /// with this content, is the file of this create.
    op_id: String,
    /// When the create was sent, in milliseconds since the Unix epoch.
    made_at_ms: u64,
}

/// A folder that an upload of this device made on its way.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct NewFolder {
    root_id: String,
    parent_id: String,
    name: String,
    /// The value of [`MADE_PROPERTY`] on the folder.
    token: String,
    made_at_ms: u64,
}

impl TwinRecord {
    fn root_id(&self) -> &str {
        match self {
            Self::NewFile(file) => &file.root_id,
            Self::NewFolder(folder) => &folder.root_id,
        }
    }

    fn parent_id(&self) -> &str {
        match self {
            Self::NewFile(file) => &file.parent_id,
            Self::NewFolder(folder) => &folder.parent_id,
        }
    }

    fn name(&self) -> &str {
        match self {
            Self::NewFile(file) => &file.name,
            Self::NewFolder(folder) => &folder.name,
        }
    }

    fn made_at_ms(&self) -> u64 {
        match self {
            Self::NewFile(file) => file.made_at_ms,
            Self::NewFolder(folder) => folder.made_at_ms,
        }
    }

    fn place(&self) -> Place {
        (self.parent_id().to_string(), self.name().to_string())
    }

    /// The same create in the folder `parent_id`: its object moved
    /// there.
    fn moved_into(&self, parent_id: &str) -> Self {
        let mut moved = self.clone();
        match &mut moved {
            Self::NewFile(file) => file.parent_id = parent_id.to_string(),
            Self::NewFolder(folder) => folder.parent_id = parent_id.to_string(),
        }
        moved
    }

    /// Whether the record is as old as the check for a replaced
    /// version may get ([`REPLACED_CHECK_MAX_AGE`]), or carries a time
    /// that is no time of this clock. A check that could not run for
    /// that long (a sign-in that never came back) ends, and a pair
    /// that it leaves is asked about like any two objects of one name.
    fn is_out_of_date(&self, now: SystemTime) -> bool {
        let Some(since) =
            SystemTime::UNIX_EPOCH.checked_add(Duration::from_millis(self.made_at_ms()))
        else {
            return true;
        };
        let apart = match now.duration_since(since) {
            Ok(age) => age,
            Err(ahead) => ahead.duration(),
        };
        apart > REPLACED_CHECK_MAX_AGE
    }

    /// Whether `object` is the object of this create, as the create
    /// left it.
    fn is_the_object(&self, object: &GdFile) -> bool {
        match self {
            Self::NewFile(file) => {
                object.mime_type != FOLDER_MIME
                    && !is_google_native_non_folder(&object.mime_type)
                    && property(object, OP_ID_PROPERTY) == Some(file.op_id.as_str())
                    // A move tags an object and writes no content: a
                    // file that a move tagged since is no longer where
                    // or what the create left.
                    && property(object, OP_MOVED_PROPERTY)
                        != Some(moved_mark(&file.op_id).as_str())
                    && object.md5_checksum.as_deref() == Some(file.md5.as_str())
            }
            Self::NewFolder(folder) => {
                object.mime_type == FOLDER_MIME
                    && property(object, MADE_PROPERTY) == Some(folder.token.as_str())
            }
        }
    }
}

/// A folder id and a name in it.
type Place = (String, String);

fn property<'a>(object: &'a GdFile, name: &str) -> Option<&'a str> {
    object
        .app_properties
        .as_ref()
        .and_then(|properties| properties.get(name))
        .map(String::as_str)
}

/// Whether `object` is in the trash because a device took it out as
/// the later one of two under one name ([`TWIN_PROPERTY`]).
pub(super) fn left_as_the_later_of_two(object: &GdFile) -> bool {
    object.trashed && property(object, TWIN_PROPERTY).is_some()
}

/// Whether two objects of one name are a pair that two devices made
/// at the same moment, and that the device of the later one still
/// takes apart: two files with one content that uploads tagged, or two
/// folders that uploads made, the later one made less than
/// [`TWIN_GRACE`] ago. Such a pair is nothing to ask the user about
/// yet.
pub(super) fn is_a_young_pair(one: &GdFile, other: &GdFile, now: SystemTime) -> bool {
    let both_have = |name: &str| property(one, name).is_some() && property(other, name).is_some();
    let two_folders =
        one.mime_type == FOLDER_MIME && other.mime_type == FOLDER_MIME && both_have(MADE_PROPERTY);
    let is_a_file = |object: &GdFile| {
        object.mime_type != FOLDER_MIME && !is_google_native_non_folder(&object.mime_type)
    };
    let two_equal_files = is_a_file(one)
        && is_a_file(other)
        && both_have(OP_ID_PROPERTY)
        && one
            .md5_checksum
            .as_deref()
            .is_some_and(|md5| !md5.is_empty())
        && one.md5_checksum == other.md5_checksum;
    if !two_folders && !two_equal_files {
        return false;
    }
    let made = |object: &GdFile| {
        object
            .created_time
            .as_deref()
            .and_then(parse_rfc3339_millis)
    };
    let (Some(first), Some(second)) = (made(one), made(other)) else {
        return false;
    };
    // A time a little ahead of this clock is young too: the clocks
    // differ. A time far ahead is one that a writer set, and says
    // nothing.
    let apart = match now.duration_since(first.max(second)) {
        Ok(age) => age,
        Err(ahead) => ahead.duration(),
    };
    apart <= TWIN_GRACE
}

/// One create whose check has not ended.
#[derive(Debug)]
struct Made {
    record: TwinRecord,
    /// The record as the daemon stores it.
    text: String,
    /// The id of the object, when an answer of this run gave it.
    id: Option<String>,
    /// From when on the check may run. `None` while the request that
    /// makes the object is on its way.
    due: Option<Instant>,
    /// Set for a folder that is merged into the folder that Drive
    /// made first under its name.
    merge: Option<Merge>,
    /// The object went to the trash in a poll that could not read the
    /// name again afterwards: the id of the object, and the id of the
    /// one that keeps the name.
    unverified: Option<(String, String)>,
    attempts: u32,
}

#[derive(Clone, Debug)]
struct Merge {
    /// The folder that stays.
    into: String,
    /// Whether the maps of this provider name that folder already.
    announced: bool,
}

impl Made {
    fn new(record: TwinRecord) -> Self {
        let text = serde_json::to_string(&record).expect("a record serializes");
        Self {
            record,
            text,
            id: None,
            due: None,
            merge: None,
            unverified: None,
            attempts: 0,
        }
    }
}

/// The creates of this provider whose checks are owed, and what its
/// uploads write into at this moment. One lock holds all of it, so a
/// check never takes an object out that an upload writes into, and an
/// upload never starts into an object that a check takes out.
#[derive(Debug, Default)]
pub(super) struct TwinState {
    /// What the daemon has not been told yet.
    pub(super) changes: Vec<FollowUpChange>,
    made: BTreeMap<Place, Made>,
    /// The objects that an upload of this provider writes into, with
    /// the number of those uploads.
    writes: BTreeMap<String, usize>,
    /// The folders that an upload of this provider makes a file in.
    creates_in: BTreeMap<String, usize>,
    /// The objects that a check takes out at this moment.
    leaving: BTreeSet<String>,
    /// Paths whose object is another one now. The engine learns the
    /// id of the object at a path from a listing, so each one is
    /// reported for a walk of the folder that holds it.
    walks: BTreeSet<String>,
    /// The wait of a check after its create, which a test shortens.
    pub(super) wait: Option<Duration>,
    /// The time in the last record that this provider made.
    last_made_at_ms: u64,
    /// Whether the last poll stopped at its budget with work left.
    more_work_waits: bool,
}

impl TwinState {
    fn wait(&self) -> Duration {
        self.wait.unwrap_or(TWIN_CHECK_WAIT)
    }

    /// The time for a new record: the time of the clock, and later
    /// than the time in every record that this provider made before.
    /// The order of two records is the order of their creates, also
    /// for two of one millisecond: a folder is checked before what was
    /// made in it ([`Self::waits_for_its_folder`]).
    fn next_made_at_ms(&mut self) -> u64 {
        self.last_made_at_ms = epoch_millis_now().max(self.last_made_at_ms.saturating_add(1));
        self.last_made_at_ms
    }

    /// Ends the check of the create at `place`, when its record is
    /// still `text`.
    fn end(&mut self, place: &Place, text: &str) {
        let Some(made) = self.made.get(place).filter(|made| made.text == text) else {
            return;
        };
        if let Some(id) = &made.id {
            self.leaving.remove(id);
        }
        self.made.remove(place);
        self.changes
            .push(FollowUpChange::Finished(text.to_string()));
    }

    /// Whether the check of `made` waits for the check of the folder
    /// that holds its object. A merge of that folder takes the records
    /// of what it holds as the proof that this device made it, so the
    /// folder is checked first.
    fn waits_for_its_folder(&self, place: &Place, made: &Made) -> bool {
        self.made.values().any(|other| {
            let TwinRecord::NewFolder(_) = other.record else {
                return false;
            };
            match &other.id {
                Some(id) => id == &place.0,
                // A folder whose id this run does not know (the answer
                // of its create did not come, or an earlier run made
                // it) can be the one that holds anything made after it.
                None => other.due.is_some() && other.record.made_at_ms() < made.record.made_at_ms(),
            }
        })
    }
}

/// What an upload holds open while it runs: the object it writes
/// into, or the folder it makes a file in. A check takes neither out
/// while an upload is on its way there.
pub(super) struct OpenUpload {
    twins: Arc<Mutex<TwinState>>,
    object: Option<String>,
    folder: Option<String>,
}

impl OpenUpload {
    /// Notes an upload into the object `object`, or of a new file in
    /// the folder `folder`. An error when a check takes that object or
    /// that folder out at this moment: the upload is tried again, and
    /// its lookup then finds the object that keeps the name.
    pub(super) fn begin(
        twins: &Arc<Mutex<TwinState>>,
        object: Option<&str>,
        folder: Option<&str>,
    ) -> Result<Self, ProviderError> {
        let mut state = twins
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if object
            .iter()
            .chain(folder.iter())
            .any(|id| state.leaving.contains(*id))
        {
            return Err(ProviderError::transient(
                "the cloud object is the later one of two under one name and is taken out now; \
                 the upload is tried again",
            ));
        }
        if let Some(object) = object {
            *state.writes.entry(object.to_string()).or_default() += 1;
        }
        if let Some(folder) = folder {
            *state.creates_in.entry(folder.to_string()).or_default() += 1;
        }
        Ok(Self {
            twins: twins.clone(),
            object: object.map(str::to_string),
            folder: folder.map(str::to_string),
        })
    }
}

impl Drop for OpenUpload {
    fn drop(&mut self) {
        let mut state = self
            .twins
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let state = &mut *state;
        for (counts, id) in [
            (&mut state.writes, &self.object),
            (&mut state.creates_in, &self.folder),
        ] {
            let Some(id) = id else { continue };
            if let Some(count) = counts.get_mut(id) {
                *count = count.saturating_sub(1);
                if *count == 0 {
                    counts.remove(id);
                }
            }
        }
    }
}

/// The record of one create, from before its request to its outcome.
/// The session of an upload and the creation of a folder hold one.
pub(super) struct NewObjectReport {
    twins: Arc<Mutex<TwinState>>,
    place: Place,
    text: String,
}

impl NewObjectReport {
    /// Reports the create to the daemon before its request goes out.
    /// No poll works on the record while the request is on its way.
    fn begin(twins: &Arc<Mutex<TwinState>>, mut record: TwinRecord) -> Self {
        let mut state = twins
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let made_at_ms = state.next_made_at_ms();
        match &mut record {
            TwinRecord::NewFile(file) => file.made_at_ms = made_at_ms,
            TwinRecord::NewFolder(folder) => folder.made_at_ms = made_at_ms,
        }
        let made = Made::new(record);
        let place = made.record.place();
        let text = made.text.clone();
        // An earlier create of this provider under the name ended: its
        // object is gone, or the lookup of this one had found it.
        if let Some(earlier) = state.made.get(&place).map(|earlier| earlier.text.clone()) {
            state.end(&place, &earlier);
        }
        state.changes.push(FollowUpChange::Started(text.clone()));
        state.made.insert(place.clone(), made);
        Self {
            twins: twins.clone(),
            place,
            text,
        }
    }

    pub(super) fn of_a_file(
        twins: &Arc<Mutex<TwinState>>,
        root_id: &str,
        parent_id: &str,
        name: &str,
        md5: &str,
        op_id: &str,
    ) -> Option<Self> {
        if md5.is_empty() || op_id.is_empty() || name.is_empty() {
            return None;
        }
        Some(Self::begin(
            twins,
            TwinRecord::NewFile(NewFile {
                root_id: root_id.to_string(),
                parent_id: parent_id.to_string(),
                name: name.to_string(),
                md5: md5.to_string(),
                op_id: op_id.to_string(),
                // The report gives the record its time.
                made_at_ms: 0,
            }),
        ))
    }

    pub(super) fn of_a_folder(
        twins: &Arc<Mutex<TwinState>>,
        root_id: &str,
        parent_id: &str,
        name: &str,
        token: &str,
    ) -> Self {
        Self::begin(
            twins,
            TwinRecord::NewFolder(NewFolder {
                root_id: root_id.to_string(),
                parent_id: parent_id.to_string(),
                name: name.to_string(),
                token: token.to_string(),
                // The report gives the record its time.
                made_at_ms: 0,
            }),
        )
    }

    /// The request has an outcome that can have made the object: its
    /// answer came, or did not come. The check is owed from now on.
    pub(super) fn landed(self, id: Option<&str>) {
        let mut state = self
            .twins
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let due = Instant::now() + state.wait();
        if let Some(made) = state.made.get_mut(&self.place)
            && made.text == self.text
        {
            made.id = id.filter(|id| !id.is_empty()).map(str::to_string);
            made.due = Some(due);
        }
    }

    /// Drive refused the request: no object was made, and no check is
    /// owed.
    pub(super) fn refused(self) {
        self.twins
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .end(&self.place, &self.text);
    }
}

/// A random token for [`MADE_PROPERTY`].
pub(super) fn new_token() -> String {
    let mut octets = [0_u8; 16];
    getrandom::fill(&mut octets).expect("OS CSPRNG unavailable");
    super::hex_encode(&octets)
}

/// What a read of a name says about the object of one create.
enum Verdict {
    /// The object is not under the name as the create left it: it is
    /// gone, it has another name or folder, or it was written again.
    Gone,
    /// The name stands for the object: Drive made it first, or it is
    /// alone.
    KeepsTheName,
    /// Another object keeps the name and cannot stand for this one:
    /// other content, or a file against a folder.
    Differs,
    /// Another object keeps the name and is what this one is: `own`
    /// is the later one of two.
    IsTheLater {
        own: Box<GdFile>,
        first: Box<GdFile>,
    },
}

/// Whether `first`, the object that keeps a name, can stand for the
/// object `own` of the create of `record`: a file with the same
/// content for a file, a folder for a folder.
fn stands_for(record: &TwinRecord, first: &GdFile, own: &GdFile) -> bool {
    match record {
        TwinRecord::NewFile(_) => {
            first.mime_type != FOLDER_MIME
                && !is_google_native_non_folder(&first.mime_type)
                && first
                    .md5_checksum
                    .as_deref()
                    .is_some_and(|md5| !md5.is_empty())
                && first.md5_checksum == own.md5_checksum
                && first.size == own.size
        }
        TwinRecord::NewFolder(_) => first.mime_type == FOLDER_MIME,
    }
}

/// Reads what the objects under one name say about the create of
/// `record`. `named` holds every object in the folder that a listing
/// shows under the name.
fn verdict(record: &TwinRecord, named: &[&GdFile]) -> Verdict {
    let Some(own) = named.iter().find(|object| record.is_the_object(object)) else {
        return Verdict::Gone;
    };
    let Some(first) = named
        .iter()
        .min_by(|left, right| names_the_path_first(left, right))
    else {
        return Verdict::Gone;
    };
    if first.id == own.id {
        Verdict::KeepsTheName
    } else if stands_for(record, first, own) {
        Verdict::IsTheLater {
            own: Box::new((*own).clone()),
            first: Box::new((*first).clone()),
        }
    } else {
        Verdict::Differs
    }
}

/// The requests one poll may still spend.
struct Budget(usize);

impl Budget {
    fn spend(&mut self) -> bool {
        if self.0 == 0 {
            return false;
        }
        self.0 -= 1;
        true
    }
}

/// What one read says of the objects under a name in a folder.
enum Named {
    Read(Vec<GdFile>),
    /// More objects than one page holds: nothing says which one Drive
    /// made first.
    TooMany,
    /// The budget of the poll did not reach the name.
    NotRead,
}

/// What a step of the work leaves.
enum Step {
    /// The check of the create ended.
    Ended,
    /// The work goes on at a later poll, and nothing failed.
    Later,
}

/// What became of an object that a check meant to take out.
enum TakenOut {
    /// It is in the trash of Drive.
    Yes,
    /// It stays: it was not what the list showed any more.
    No,
    /// An upload of this device writes into it at this moment. The
    /// check asks again when that upload has ended.
    Busy,
}

/// An object that a pass put in the trash of Drive, until a read
/// after it confirmed the object that keeps the name.
struct Left {
    place: Place,
    text: String,
    own: GdFile,
    first: GdFile,
}

impl GoogleDriveProvider {
    fn twin_state(&self) -> std::sync::MutexGuard<'_, TwinState> {
        self.twins
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Takes back the record of a create that an earlier run left.
    /// `Err` with the record when it is none of these, or too old.
    pub(super) fn resume_twin_record(&self, record: String) -> Result<(), String> {
        let Ok(parsed) = serde_json::from_str::<TwinRecord>(&record) else {
            return Err(record);
        };
        if parsed.is_out_of_date(SystemTime::now()) {
            return Err(record);
        }
        let mut state = self.twin_state();
        let place = parsed.place();
        // Two records of one name: the later create is the one whose
        // object can be there.
        if state
            .made
            .get(&place)
            .is_some_and(|held| held.record.made_at_ms() >= parsed.made_at_ms())
        {
            return Err(record);
        }
        if let Some(earlier) = state.made.get(&place).map(|earlier| earlier.text.clone()) {
            state.end(&place, &earlier);
        }
        state.made.insert(
            place,
            Made {
                // The text is kept as it came: the daemon finds its
                // entry by it.
                text: record,
                due: Some(Instant::now()),
                ..Made::new(parsed)
            },
        );
        Ok(())
    }

    /// The changes that the work here asks the engine for: a walk of
    /// the folder that holds each path whose object is another one
    /// now.
    ///
    /// The engine walks everything under that folder, so the walks
    /// wait until the work of a burst is done: while a poll stopped at
    /// its budget, a folder is merged, or a read after a removal is
    /// owed, nothing is asked for. One change stands for every path
    /// in one folder.
    pub(super) fn take_twin_walks(&self, now: SystemTime) -> Vec<RemoteChange> {
        let mut state = self.twin_state();
        if state.more_work_waits
            || state
                .made
                .values()
                .any(|made| made.merge.is_some() || made.unverified.is_some())
        {
            return Vec::new();
        }
        let mut by_folder: BTreeMap<String, String> = BTreeMap::new();
        for path in std::mem::take(&mut state.walks) {
            let folder = path
                .rsplit_once('/')
                .map_or(String::new(), |(folder, _)| folder.to_string());
            by_folder.entry(folder).or_insert(path);
        }
        by_folder
            .into_values()
            .filter_map(|path| RemotePath::new(path).ok())
            .map(|path| bare_change(path, RemoteChangeKind::FolderMoved, now, ""))
            .collect()
    }

    /// The feed reported `object` in the trash with the mark of a
    /// later twin. Its path, when this provider held it for that
    /// object, names the other object now: the provider forgets the
    /// binding, and the engine walks the folder to learn the object
    /// that is there.
    pub(super) fn a_later_twin_left(&self, object: &GdFile) {
        let had = self
            .path_by_id
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .remove(&object.id);
        let Some(path) = had else { return };
        if !self.path_is_bound_to(&path, &object.id) {
            return;
        }
        self.evict_path(&path);
        if object.mime_type == FOLDER_MIME {
            self.forget_under(&path);
        }
        self.twin_state().walks.insert(path);
    }

    /// The path of `name` in the folder `parent_id`, when this
    /// provider knows the folder.
    fn path_in(&self, parent_id: &str, name: &str) -> Option<String> {
        if self.require_root_id().ok().as_deref() == Some(parent_id) {
            return Some(name.to_string());
        }
        self.path_by_id
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get(parent_id)
            .map(|parent| format!("{parent}/{name}"))
    }

    /// Notes in the maps of this provider that the object `own_id`
    /// left the name `name` in the folder `parent_id`, and that the
    /// name stands for the object `first_id`. A lookup of the path
    /// finds that object from now on. The answer is the path, when the
    /// provider knows it.
    fn the_name_is_the_other_object(
        &self,
        parent_id: &str,
        name: &str,
        own_id: &str,
        first_id: &str,
        is_a_folder: bool,
    ) -> Option<String> {
        let known = self
            .path_by_id
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .remove(own_id);
        let path = known.or_else(|| self.path_in(parent_id, name))?;
        if is_a_folder {
            // What the maps hold under the folder names the folder
            // that left.
            self.evict_path(&path);
            self.forget_under(&path);
        }
        self.cache_mapping(&path, first_id);
        Some(path)
    }

    /// Asks the engine for a walk of the folder that holds `path`: a
    /// listing tells it the id of the object that the path names now.
    fn ask_for_a_walk(&self, path: Option<String>) {
        if let Some(path) = path {
            self.twin_state().walks.insert(path);
        }
    }

    /// Every object in the folder `parent_id` that is not in the
    /// trash, when one page holds them all.
    fn list_children(&self, parent_id: &str) -> Result<Option<Vec<GdFile>>, ProviderError> {
        let query = format!(
            "'{}' in parents and trashed = false",
            escape_query(parent_id)
        );
        self.list_whole(&query, 1000)
    }

    /// Every object in the folder `parent_id` under `name` that is not
    /// in the trash, when one page holds them all.
    fn list_name(&self, parent_id: &str, name: &str) -> Result<Option<Vec<GdFile>>, ProviderError> {
        let query = format!(
            "'{}' in parents and name = '{}' and trashed = false",
            escape_query(parent_id),
            escape_query(name)
        );
        // The query can answer for another spelling of the name.
        Ok(self
            .list_whole(&query, DUPLICATE_NAME_PAGE)?
            .map(|files| files.into_iter().filter(|file| file.name == name).collect()))
    }

    fn list_whole(
        &self,
        query: &str,
        page_size: usize,
    ) -> Result<Option<Vec<GdFile>>, ProviderError> {
        let url = format!(
            "{API_BASE}/files?q={}&fields=nextPageToken,files({FILE_FIELDS})&pageSize={page_size}",
            oauth::url_encode(query)
        );
        let list: GdFileList = self.api_json("GET", url, None)?;
        Ok(list.next_page_token.is_none().then_some(list.files))
    }

    /// The objects under each of `names` in the folder `parent_id`.
    /// One listing of the folder answers for every name when a page
    /// holds the folder, and each name is read alone when it does not.
    fn read_names(
        &self,
        parent_id: &str,
        names: &[String],
        budget: &mut Budget,
    ) -> Result<BTreeMap<String, Named>, ProviderError> {
        let mut read: BTreeMap<String, Named> = names
            .iter()
            .map(|name| (name.clone(), Named::NotRead))
            .collect();
        if names.len() > 1 {
            if !budget.spend() {
                return Ok(read);
            }
            if let Some(children) = self.list_children(parent_id)? {
                for (name, slot) in &mut read {
                    *slot = Named::Read(
                        children
                            .iter()
                            .filter(|child| &child.name == name)
                            .cloned()
                            .collect(),
                    );
                }
                return Ok(read);
            }
        }
        for name in names {
            if !budget.spend() {
                break;
            }
            let named = match self.list_name(parent_id, name)? {
                Some(named) => Named::Read(named),
                None => Named::TooMany,
            };
            read.insert(name.clone(), named);
        }
        Ok(read)
    }

    /// Works on the checks that are due. A changes poll calls it, on a
    /// worker.
    pub(super) fn settle_twins(&self) {
        let _running = match self.twins_running.try_lock() {
            Ok(running) => running,
            Err(std::sync::TryLockError::Poisoned(poisoned)) => poisoned.into_inner(),
            Err(std::sync::TryLockError::WouldBlock) => return,
        };
        let Ok(root_id) = self.require_root_id() else {
            return;
        };
        let mut budget = Budget(TWIN_REQUESTS_PER_POLL);
        for (parent_id, names) in self.twin_checks_due(&root_id) {
            if budget.0 == 0 {
                break;
            }
            if let Err(error) = self.check_names(&parent_id, &names, &mut budget) {
                self.a_twin_check_failed(&parent_id, &names, &error);
            }
        }
        // One turn in a poll for each folder that is merged. A merge
        // can find a folder inside it that is merged too, and that one
        // gets its turn in the same poll.
        let mut worked: BTreeSet<Place> = BTreeSet::new();
        while budget.0 > 0 {
            let next = self
                .twin_state()
                .made
                .iter()
                .find(|(place, made)| made.merge.is_some() && !worked.contains(*place))
                .map(|(place, _)| place.clone());
            let Some(place) = next else { break };
            if let Err(error) = self.merge_step(&place, &mut budget) {
                self.a_twin_check_failed(&place.0, std::slice::from_ref(&place.1), &error);
            }
            worked.insert(place);
        }
        self.twin_state().more_work_waits = budget.0 == 0;
    }

    /// The names whose check is due, by their folder. A record of
    /// another cloud root, or one too old to be worth a check, ends
    /// here.
    fn twin_checks_due(&self, root_id: &str) -> BTreeMap<String, Vec<String>> {
        let now = Instant::now();
        let wall = SystemTime::now();
        let mut state = self.twin_state();
        let ended: Vec<(Place, String)> = state
            .made
            .iter()
            .filter(|(_, made)| {
                made.due.is_some()
                    && (made.record.root_id() != root_id || made.record.is_out_of_date(wall))
            })
            .map(|(place, made)| (place.clone(), made.text.clone()))
            .collect();
        for (place, text) in ended {
            state.end(&place, &text);
        }
        let mut due: BTreeMap<String, Vec<String>> = BTreeMap::new();
        for (place, made) in &state.made {
            if made.merge.is_none()
                && made.due.is_some_and(|due| due <= now)
                && !state.waits_for_its_folder(place, made)
            {
                due.entry(place.0.clone())
                    .or_default()
                    .push(place.1.clone());
            }
        }
        due
    }

    /// Counts a failed read against the checks of `names`. A cloud
    /// that cannot be reached spends no try, as for the check of a
    /// replaced version.
    fn a_twin_check_failed(&self, parent_id: &str, names: &[String], error: &ProviderError) {
        let waits_for_the_cloud = matches!(
            error.kind,
            vapor_shared::ProviderErrorKind::Transient
                | vapor_shared::ProviderErrorKind::RateLimited { .. }
                | vapor_shared::ProviderErrorKind::Authentication
                | vapor_shared::ProviderErrorKind::CloudRootUnavailable
                | vapor_shared::ProviderErrorKind::StorageFull
        );
        logging::debug(
            "Could not check a name that this device made in Google Drive; trying again",
            &[("error", error.message.clone())],
        );
        if waits_for_the_cloud {
            return;
        }
        let mut state = self.twin_state();
        for name in names {
            let place = (parent_id.to_string(), name.clone());
            let Some(made) = state.made.get_mut(&place) else {
                continue;
            };
            made.attempts += 1;
            if made.attempts < REPLACED_WORK_ATTEMPTS {
                continue;
            }
            logging::info(
                "Ended the check of a name that this device made in Google Drive: it failed too many times",
                &[("name", name.clone()), ("error", error.message.clone())],
            );
            let text = made.text.clone();
            state.end(&place, &text);
        }
    }

    /// Reads `names` in the folder `parent_id` and acts on what the
    /// read says about the create of each.
    fn check_names(
        &self,
        parent_id: &str,
        names: &[String],
        budget: &mut Budget,
    ) -> Result<(), ProviderError> {
        let read = self.read_names(parent_id, names, budget)?;
        let mut left: Vec<Left> = Vec::new();
        let mut failed = None;
        for (name, named) in read {
            let place = (parent_id.to_string(), name);
            let Some((record, text, unverified)) = self.twin_state().made.get(&place).map(|made| {
                (
                    made.record.clone(),
                    made.text.clone(),
                    made.unverified.clone(),
                )
            }) else {
                continue;
            };
            let named = match named {
                Named::Read(named) => named,
                // As many objects of one name as a page holds: they
                // stay, and the user is asked about the name.
                Named::TooMany => {
                    self.twin_state().end(&place, &text);
                    continue;
                }
                Named::NotRead => continue,
            };
            // What a listing shows under the name: no Google Doc,
            // which has no bytes and is no sync entry.
            let shown: Vec<&GdFile> = named
                .iter()
                .filter(|object| !is_google_native_non_folder(&object.mime_type))
                .collect();
            if let Some((own_id, first_id)) = unverified {
                // An earlier poll put the object in the trash and
                // could not read the name again.
                if shown.iter().any(|object| object.id == first_id) {
                    let path = self.the_name_is_the_other_object(
                        parent_id, &place.1, &own_id, &first_id, false,
                    );
                    self.ask_for_a_walk(path);
                } else if let Err(error) = self.put_back(&own_id) {
                    failed = Some(error);
                    break;
                }
                self.twin_state().end(&place, &text);
                continue;
            }
            match verdict(&record, &shown) {
                Verdict::Gone | Verdict::KeepsTheName | Verdict::Differs => {
                    self.twin_state().end(&place, &text);
                }
                Verdict::IsTheLater { own, first } => match record {
                    TwinRecord::NewFile(_) => {
                        if !budget.spend() {
                            continue;
                        }
                        match self.take_out(&own, &first) {
                            Ok(TakenOut::Yes) => left.push(Left {
                                place,
                                text,
                                own: *own,
                                first: *first,
                            }),
                            Ok(TakenOut::No) => self.twin_state().end(&place, &text),
                            Ok(TakenOut::Busy) => {}
                            Err(error) => {
                                failed = Some(error);
                                break;
                            }
                        }
                    }
                    TwinRecord::NewFolder(_) => {
                        if let Some(made) = self.twin_state().made.get_mut(&place)
                            && made.text == text
                        {
                            made.id = Some(own.id.clone());
                            made.merge = Some(Merge {
                                into: first.id.clone(),
                                announced: false,
                            });
                        }
                    }
                },
            }
        }
        // The read after a removal is owed, whatever else failed.
        let confirmed = self.confirm_taken_out(parent_id, left);
        match failed {
            Some(error) => Err(error),
            None => confirmed,
        }
    }

    /// Reads the folder `folder_id` again after objects went to the
    /// trash whose other objects are in it. An object whose other one
    /// is not there any more comes back: the name would stand for
    /// nothing. The answer holds the objects that stay in the trash.
    fn read_after_taking_out(
        &self,
        folder_id: &str,
        left: Vec<Left>,
    ) -> Result<Vec<Left>, ProviderError> {
        if left.is_empty() {
            return Ok(left);
        }
        let unverified = |provider: &Self, left: &[Left]| {
            let mut state = provider.twin_state();
            for one in left {
                if let Some(made) = state.made.get_mut(&one.place)
                    && made.text == one.text
                {
                    made.unverified = Some((one.own.id.clone(), one.first.id.clone()));
                }
            }
        };
        let names: Vec<String> = left.iter().map(|one| one.place.1.clone()).collect();
        // This read is owed: the budget of the poll does not stop it.
        let read = match self.read_names(folder_id, &names, &mut Budget(names.len() + 1)) {
            Ok(read) => read,
            Err(error) => {
                unverified(self, &left);
                return Err(error);
            }
        };
        let mut stay = Vec::new();
        let mut left = left.into_iter();
        while let Some(one) = left.next() {
            let still_there = matches!(
                read.get(&one.place.1),
                Some(Named::Read(named)) if named.iter().any(|object| object.id == one.first.id)
            );
            if still_there {
                stay.push(one);
                continue;
            }
            if let Err(error) = self.put_back(&one.own.id) {
                let rest: Vec<Left> = std::iter::once(one).chain(left).collect();
                unverified(self, &rest);
                return Err(error);
            }
            self.twin_state().end(&one.place, &one.text);
        }
        Ok(stay)
    }

    /// The read after files went to the trash as the later one of two
    /// in the folder `parent_id`.
    fn confirm_taken_out(&self, parent_id: &str, left: Vec<Left>) -> Result<(), ProviderError> {
        for one in self.read_after_taking_out(parent_id, left)? {
            let path = self.the_name_is_the_other_object(
                parent_id,
                &one.own.name,
                &one.own.id,
                &one.first.id,
                false,
            );
            logging::info(
                "Two devices made one new file in Google Drive at the same moment, with the same content; the later object went to the trash of Google Drive",
                &[("file", path.clone().unwrap_or_else(|| one.own.name.clone()))],
            );
            self.ask_for_a_walk(path);
            self.twin_state().end(&one.place, &one.text);
        }
        Ok(())
    }

    /// Puts the object `own`, the later one of two under one name,
    /// into the trash of Drive, with the id of the object that keeps
    /// the name. `own` and `first` are what a list of this poll
    /// showed. The answer of the request is the object as it went: an
    /// object that was no longer what the list showed comes back.
    fn take_out(&self, own: &GdFile, first: &GdFile) -> Result<TakenOut, ProviderError> {
        {
            let mut state = self.twin_state();
            if state.writes.contains_key(&own.id) {
                return Ok(TakenOut::Busy);
            }
            state.leaving.insert(own.id.clone());
        }
        let result = (|| {
            let gone: GdFile = match self.api_json(
                "PATCH",
                format!("{API_BASE}/files/{}?fields={FILE_FIELDS}", own.id),
                Some(serde_json::json!({
                    "trashed": true,
                    "appProperties": { TWIN_PROPERTY: first.id },
                })),
            ) {
                Ok(gone) => gone,
                Err(error) if error.kind == vapor_shared::ProviderErrorKind::NotFound => {
                    return Ok(TakenOut::No);
                }
                Err(error) => return Err(error),
            };
            let as_listed = gone.md5_checksum == own.md5_checksum
                && gone.name == own.name
                && gone.parents == own.parents
                && gone.mime_type == own.mime_type
                && property(&gone, OP_ID_PROPERTY) == property(own, OP_ID_PROPERTY)
                && property(&gone, MADE_PROPERTY) == property(own, MADE_PROPERTY);
            if as_listed {
                return Ok(TakenOut::Yes);
            }
            self.put_back(&own.id)?;
            Ok(TakenOut::No)
        })();
        self.twin_state().leaving.remove(&own.id);
        result
    }

    /// Takes the object `id` back out of the trash, and its mark off.
    fn put_back(&self, id: &str) -> Result<(), ProviderError> {
        let restored: Result<GdFile, ProviderError> = self.api_json(
            "PATCH",
            format!("{API_BASE}/files/{id}?fields=id,trashed"),
            Some(serde_json::json!({
                "trashed": false,
                "appProperties": { TWIN_PROPERTY: serde_json::Value::Null },
            })),
        );
        match restored {
            Ok(_) => {
                logging::info(
                    "Took an object back out of the trash of Google Drive: it is not the later one of two under its name any more",
                    &[("id", id.to_string())],
                );
                Ok(())
            }
            // Gone for good: nothing is left to put back.
            Err(error) if error.kind == vapor_shared::ProviderErrorKind::NotFound => Ok(()),
            Err(error) => Err(error),
        }
    }

    /// Works on the merge of the folder of the create at `place` into
    /// the folder that Drive made first under its name, for as long as
    /// the budget of the poll lasts.
    fn merge_step(&self, place: &Place, budget: &mut Budget) -> Result<Step, ProviderError> {
        let Some((text, own_id, merge)) = self
            .twin_state()
            .made
            .get(place)
            .and_then(|made| Some((made.text.clone(), made.id.clone()?, made.merge.clone()?)))
        else {
            return Ok(Step::Ended);
        };
        let into_id = merge.into;
        // No new upload of this device goes into the folder from here
        // on: a session that asks for it is refused and tried again,
        // and a lookup of the path finds the folder that stays.
        self.twin_state().leaving.insert(own_id.clone());
        if !merge.announced {
            self.the_name_is_the_other_object(&place.0, &place.1, &own_id, &into_id, true);
            if let Some(made) = self.twin_state().made.get_mut(place)
                && let Some(merge) = &mut made.merge
            {
                merge.announced = true;
            }
        }
        // An upload that is on its way into the folder lands there
        // first, and the merge moves its file with the others.
        if self.twin_state().creates_in.contains_key(&own_id) {
            return Ok(Step::Later);
        }
        loop {
            if !budget.spend() {
                return Ok(Step::Later);
            }
            let Some(children) = self.list_children(&own_id)? else {
                // More than a page: the folder was filled by more than
                // the first moments of an upload.
                self.the_later_folder_stays(place, &text, "it holds more than one listing shows");
                return Ok(Step::Ended);
            };
            if children.is_empty() {
                return self.take_the_empty_folder_out(place, &text, &own_id, &into_id);
            }
            // What the folder that stays holds under those names. The
            // read belongs to the listing above: the budget of the
            // poll does not stop it.
            let names: Vec<String> = children.iter().map(|child| child.name.clone()).collect();
            let there = self.read_names(&into_id, &names, &mut Budget(names.len() + 1))?;
            let mut progressed = false;
            let mut waits = false;
            let mut left = Vec::new();
            let mut failed = None;
            for child in &children {
                let Some(Named::Read(named)) = there.get(&child.name) else {
                    continue;
                };
                let child_place = (own_id.clone(), child.name.clone());
                let record = self
                    .twin_state()
                    .made
                    .get(&child_place)
                    .filter(|made| made.record.is_the_object(child))
                    .map(|made| (made.record.clone(), made.text.clone()));
                if named.is_empty() {
                    // The name is free there: the child moves.
                    if !budget.spend() {
                        waits = true;
                        break;
                    }
                    if let Err(error) = self.move_into(child, &own_id, &into_id) {
                        failed = Some(error);
                        break;
                    }
                    self.the_record_moved(&child_place, record, &into_id, &child.id);
                    progressed = true;
                    continue;
                }
                // The name is taken there. A child that this device
                // made, and that the object there can stand for, goes.
                // Anything else stays, and the folder with it.
                let first = named
                    .iter()
                    .filter(|object| !is_google_native_non_folder(&object.mime_type))
                    .min_by(|left, right| names_the_path_first(left, right));
                let (Some(first), Some((record, record_text))) = (first, record) else {
                    continue;
                };
                if !stands_for(&record, first, child) {
                    continue;
                }
                match record {
                    TwinRecord::NewFile(_) => {
                        if !budget.spend() {
                            waits = true;
                            break;
                        }
                        match self.take_out(child, first) {
                            Ok(TakenOut::Yes) => {
                                left.push(Left {
                                    place: child_place,
                                    text: record_text,
                                    own: child.clone(),
                                    first: first.clone(),
                                });
                                progressed = true;
                            }
                            Ok(TakenOut::No) => {}
                            // That upload ends, and a later pass asks
                            // again.
                            Ok(TakenOut::Busy) => waits = true,
                            Err(error) => {
                                failed = Some(error);
                                break;
                            }
                        }
                    }
                    TwinRecord::NewFolder(_) => {
                        // A folder of this device against a folder
                        // there: it is merged the same way, by passes
                        // of its own.
                        if let Some(made) = self.twin_state().made.get_mut(&child_place)
                            && made.text == record_text
                        {
                            made.id = Some(child.id.clone());
                            made.merge.get_or_insert(Merge {
                                into: first.id.clone(),
                                announced: false,
                            });
                            waits = true;
                        }
                    }
                }
            }
            // The read after a removal is owed, whatever else failed.
            let confirmed = self.read_after_taking_out(&into_id, left).map(|stay| {
                for one in stay {
                    self.the_name_is_the_other_object(
                        &into_id,
                        &one.own.name,
                        &one.own.id,
                        &one.first.id,
                        false,
                    );
                    self.twin_state().end(&one.place, &one.text);
                }
            });
            if let Some(error) = failed {
                return Err(error);
            }
            confirmed?;
            if waits {
                return Ok(Step::Later);
            }
            if !progressed {
                self.the_later_folder_stays(
                    place,
                    &text,
                    "it holds what cannot go into the folder that Google Drive made first",
                );
                return Ok(Step::Ended);
            }
        }
    }

    /// Moves `child` from the folder `from` into the folder `into`. A
    /// move writes no content and takes no tag off.
    fn move_into(&self, child: &GdFile, from: &str, into: &str) -> Result<(), ProviderError> {
        let _: GdFile = self.api_json(
            "PATCH",
            format!(
                "{API_BASE}/files/{}?fields=id&addParents={}&removeParents={}",
                child.id,
                oauth::url_encode(into),
                oauth::url_encode(from)
            ),
            Some(serde_json::json!({})),
        )?;
        // The path of the child is the same text, under the folder
        // that the path names now.
        if let Some(path) = self.path_in(into, &child.name) {
            self.cache_mapping(&path, &child.id);
        }
        Ok(())
    }

    /// The object of a create moved into the folder `into_id`: its
    /// record follows it, and its check runs there. In that folder it
    /// can be the later one of two again.
    fn the_record_moved(
        &self,
        place: &Place,
        record: Option<(TwinRecord, String)>,
        into_id: &str,
        id: &str,
    ) {
        let Some((record, text)) = record else { return };
        let mut state = self.twin_state();
        if !state.made.get(place).is_some_and(|made| made.text == text) {
            return;
        }
        let mut moved = Made::new(record.moved_into(into_id));
        moved.id = Some(id.to_string());
        moved.due = Some(Instant::now() + state.wait());
        let new_place = moved.record.place();
        // The new record first, then the end of the old one: a stop
        // between the two finds a record of the create.
        state
            .changes
            .push(FollowUpChange::Started(moved.text.clone()));
        state.end(place, &text);
        if let Some(held) = state.made.get(&new_place).map(|held| held.text.clone()) {
            state.end(&new_place, &held);
        }
        state.made.insert(new_place, moved);
    }

    /// Puts the folder of a create into the trash of Drive after a
    /// listing showed it empty, and lists it again: a child that came
    /// in between the listing and the request brings the folder back.
    fn take_the_empty_folder_out(
        &self,
        place: &Place,
        text: &str,
        own_id: &str,
        into_id: &str,
    ) -> Result<Step, ProviderError> {
        let token = match self
            .twin_state()
            .made
            .get(place)
            .map(|made| made.record.clone())
        {
            Some(TwinRecord::NewFolder(folder)) => folder.token,
            _ => return Ok(Step::Ended),
        };
        let gone: GdFile = match self.api_json(
            "PATCH",
            format!("{API_BASE}/files/{own_id}?fields={FILE_FIELDS}"),
            Some(serde_json::json!({
                "trashed": true,
                "appProperties": { TWIN_PROPERTY: into_id },
            })),
        ) {
            Ok(gone) => gone,
            Err(error) if error.kind == vapor_shared::ProviderErrorKind::NotFound => {
                self.twin_state().end(place, text);
                return Ok(Step::Ended);
            }
            Err(error) => return Err(error),
        };
        let is_the_folder =
            gone.mime_type == FOLDER_MIME && property(&gone, MADE_PROPERTY) == Some(token.as_str());
        let empty = is_the_folder
            && self
                .list_children(own_id)?
                .is_some_and(|children| children.is_empty());
        if !empty {
            self.put_back(own_id)?;
            self.the_later_folder_stays(place, text, "something came into it");
            return Ok(Step::Ended);
        }
        let path = self.path_in(&place.0, &place.1);
        logging::info(
            "Two devices made one new folder in Google Drive at the same moment; what the later folder held is in the first one, and the later folder went to the trash of Google Drive",
            &[("folder", path.clone().unwrap_or_else(|| place.1.clone()))],
        );
        self.ask_for_a_walk(path);
        self.twin_state().end(place, text);
        Ok(Step::Ended)
    }

    /// Ends the merge of a folder that cannot go: the folder stays,
    /// and the user is asked about the name like about any two objects
    /// of one name.
    fn the_later_folder_stays(&self, place: &Place, text: &str, reason: &str) {
        let path = self.path_in(&place.0, &place.1);
        logging::info(
            "Two devices made one new folder in Google Drive at the same moment; the later folder stays as it is",
            &[
                ("folder", path.clone().unwrap_or_else(|| place.1.clone())),
                ("reason", reason.to_string()),
            ],
        );
        // What moved before the merge ended is under the path now.
        self.ask_for_a_walk(path);
        self.twin_state().end(place, text);
    }
}
