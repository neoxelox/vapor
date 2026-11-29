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

    /// Whether this create made `object`: it carries the tag of the
    /// upload, or the token of the folder. The content is not looked
    /// at.
    fn made(&self, object: &GdFile) -> bool {
        match self {
            Self::NewFile(file) => {
                object.mime_type != FOLDER_MIME
                    && !is_google_native_non_folder(&object.mime_type)
                    && property(object, OP_ID_PROPERTY) == Some(file.op_id.as_str())
                    // A move tags an object and writes no content: a
                    // file that a move tagged since is no longer where
                    // the create left it.
                    && property(object, OP_MOVED_PROPERTY)
                        != Some(moved_mark(&file.op_id).as_str())
            }
            Self::NewFolder(folder) => {
                object.mime_type == FOLDER_MIME
                    && property(object, MADE_PROPERTY) == Some(folder.token.as_str())
            }
        }
    }

    /// Whether `object` is the object of this create, as the create
    /// left it: a file still holds the bytes of the upload.
    fn is_the_object(&self, object: &GdFile) -> bool {
        self.made(object)
            && match self {
                Self::NewFile(file) => object.md5_checksum.as_deref() == Some(file.md5.as_str()),
                Self::NewFolder(_) => true,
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
    attempts: u32,
}

#[derive(Clone, Debug)]
struct Merge {
    /// The folder that stays.
    into: String,
    /// The folder that holds it. For a folder inside a merged folder,
    /// that is the folder that the outer one is merged into.
    into_parent: Option<String>,
    /// Whether the maps of this provider name that folder already.
    announced: bool,
    /// The path of the two folders, when this provider knows it. No
    /// write of this provider goes to it or under it while the merge
    /// runs.
    path: Option<String>,
    /// Children that cannot go into the folder that stays: a pass does
    /// not read their names again.
    blocked: BTreeSet<String>,
}

impl Merge {
    fn into(folder: &GdFile) -> Self {
        Self {
            into: folder.id.clone(),
            into_parent: folder.parents.first().cloned(),
            announced: false,
            path: None,
            blocked: BTreeSet::new(),
        }
    }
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
    /// Set when an object left that a listing can have asked the user
    /// about by then ([`TWIN_GRACE`]). A walk of everything withdraws
    /// a question whose name holds one object again, so the next walk
    /// that is asked for is one of everything.
    walk_everything: bool,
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
    /// Whether the request had an outcome that was reported.
    settled: bool,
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
            settled: false,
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
    pub(super) fn landed(mut self, id: Option<&str>) {
        self.settled = true;
        self.owe_the_check(id);
    }

    fn owe_the_check(&self, id: Option<&str>) {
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
    pub(super) fn refused(mut self) {
        self.settled = true;
        self.twins
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .end(&self.place, &self.text);
    }
}

impl Drop for NewObjectReport {
    /// A request that never came to an outcome (a panic in it) can
    /// have made the object all the same: the check is owed. Without
    /// this the record would wait for an outcome for the rest of the
    /// run.
    fn drop(&mut self) {
        if !self.settled {
            self.owe_the_check(None);
        }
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

    /// Whether the check of the create that made the object `id` is
    /// still owed.
    pub(super) fn owes_the_check_of(&self, id: &str) -> bool {
        self.twin_state()
            .made
            .values()
            .any(|made| made.id.as_deref() == Some(id))
    }

    /// An upload is about to write over `bound`, an object that this
    /// provider made a moment ago and has not checked yet. Another
    /// device can have made the name first. The name then stands for
    /// that object, and a save that went into the own one would be in
    /// an object that no device syncs. So the name is read now: a
    /// later twin leaves first, and the answer is the object that the
    /// name stands for, which the upload writes over.
    pub(super) fn settle_the_name_before_a_save(
        &self,
        path: &RemotePath,
        bound: GdFile,
    ) -> Result<GdFile, ProviderError> {
        let Some(parent_id) = bound.parents.first().cloned() else {
            return Ok(bound);
        };
        let tried_again = |what: &str| {
            Err(ProviderError::transient(format!(
                "{what}; the upload is tried again"
            )))
        };
        {
            // One check of a name at a time: a poll that works on the
            // checks ends first.
            let _running = self
                .twins_running
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            // The folder of the object can be a folder of this
            // provider that is not checked yet either. Its name is
            // settled first: in the later one of two folders, the
            // other object of this file is in the other folder.
            let folder = self
                .twin_state()
                .made
                .iter()
                .find(|(_, made)| made.id.as_deref() == Some(parent_id.as_str()))
                .map(|(place, made)| (place.clone(), made.merge.is_some()));
            if let Some((folder, merged)) = folder {
                if !merged {
                    self.check_names(
                        &folder.0,
                        std::slice::from_ref(&folder.1),
                        &mut Budget(1),
                        true,
                    )?;
                }
                let merged = self
                    .twin_state()
                    .made
                    .get(&folder)
                    .is_some_and(|made| made.merge.is_some());
                if merged {
                    return tried_again(
                        "the folder of the upload target is the later one of two with one name \
                         and is merged first",
                    );
                }
            }
            // The read, the removal, and the read after it.
            self.check_names(
                &parent_id,
                std::slice::from_ref(&bound.name),
                &mut Budget(2),
                true,
            )?;
        }
        match self.find_child(&parent_id, &bound.name)? {
            Some(named) if named.id != bound.id => {
                self.cache_mapping(path.as_str(), &named.id);
                Ok(named)
            }
            Some(_) => Ok(bound),
            // A check that ran while this call waited took the object
            // out, or it left its name in another way. The next try
            // looks the path up again.
            None => tried_again("the upload target left its name while the name was read"),
        }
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
    /// its budget, or a folder is merged, nothing is asked for. One
    /// change stands for every path in one folder, and one for the
    /// root when everything is to be walked.
    pub(super) fn take_twin_walks(&self, now: SystemTime) -> Vec<RemoteChange> {
        let mut state = self.twin_state();
        if state.more_work_waits || state.made.values().any(|made| made.merge.is_some()) {
            return Vec::new();
        }
        if std::mem::take(&mut state.walk_everything) {
            state.walks.clear();
            return vec![bare_change(
                RemotePath::root(),
                RemoteChangeKind::FolderMoved,
                now,
                "",
            )];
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
    /// `left` is the object that left the path. When it is old enough
    /// for a listing to have asked the user about its name, the walk
    /// is one of everything: that is the walk that withdraws the
    /// question.
    fn ask_for_a_walk(&self, path: Option<String>, left: &GdFile) {
        let made = left.created_time.as_deref().and_then(parse_rfc3339_millis);
        let asked_about = made.is_some_and(|made| {
            SystemTime::now()
                .duration_since(made)
                .is_ok_and(|age| age > TWIN_GRACE)
        });
        let mut state = self.twin_state();
        state.walk_everything |= asked_about;
        if let Some(path) = path {
            state.walks.insert(path);
        }
    }

    /// The objects under `name` in the folder `parent_id` that are in
    /// the trash.
    fn list_name_in_the_trash(
        &self,
        parent_id: &str,
        name: &str,
    ) -> Result<Vec<GdFile>, ProviderError> {
        let query = format!(
            "'{}' in parents and name = '{}' and trashed = true",
            escape_query(parent_id),
            escape_query(name)
        );
        Ok(self
            .list_whole(&query, DUPLICATE_NAME_PAGE)?
            .unwrap_or_default()
            .into_iter()
            .filter(|file| file.name == name)
            .collect())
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
            if let Err(error) = self.check_names(&parent_id, &names, &mut budget, false) {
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
    ///
    /// `before_its_time` is for a read that an upload asks for before
    /// the check is due ([`Self::settle_the_name_before_a_save`]). Such
    /// a read can come before Drive shows the object that it made
    /// first, so it acts only when it finds that object, and leaves
    /// the record for the check in every other case.
    fn check_names(
        &self,
        parent_id: &str,
        names: &[String],
        budget: &mut Budget,
        before_its_time: bool,
    ) -> Result<(), ProviderError> {
        let read = self.read_names(parent_id, names, budget)?;
        let mut left: Vec<Left> = Vec::new();
        let mut failed = None;
        for (name, named) in read {
            let place = (parent_id.to_string(), name);
            let Some((record, text)) = self
                .twin_state()
                .made
                .get(&place)
                .map(|made| (made.record.clone(), made.text.clone()))
            else {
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
            let verdict = verdict(&record, &shown);
            if before_its_time && !matches!(verdict, Verdict::IsTheLater { .. }) {
                continue;
            }
            match verdict {
                Verdict::KeepsTheName | Verdict::Differs => {
                    self.twin_state().end(&place, &text);
                }
                Verdict::Gone => {
                    // Not under the name. A removal that did not come
                    // to its end can have put it in the trash: the
                    // answer of the request did not come, the read
                    // after it failed, or the daemon stopped.
                    if !budget.spend() {
                        continue;
                    }
                    match self.finish_a_removal(&place, &record) {
                        Ok(()) => self.twin_state().end(&place, &text),
                        Err(error) => {
                            failed = Some(error);
                            break;
                        }
                    }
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
                            made.merge = Some(Merge::into(&first));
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

    /// The object of the create of `record` is not under its name. When
    /// it is in the trash with the mark of a later twin, a removal of
    /// this device put it there and did not come to its end. This is
    /// that end, with a read of each object: the object stays in the
    /// trash when it is what the create left and the object that keeps
    /// the name is there with the same content, and it comes back in
    /// every other case. An object that left in another way (a person
    /// removed it, renamed it, or moved it) carries no such mark and
    /// is left alone.
    ///
    /// The record of the check is not ended before this ran, so no
    /// object stays in the trash on the word of an answer that did not
    /// come.
    fn finish_a_removal(&self, place: &Place, record: &TwinRecord) -> Result<(), ProviderError> {
        let in_the_trash = self.list_name_in_the_trash(&place.0, &place.1)?;
        let Some(gone) = in_the_trash
            .iter()
            .find(|object| record.made(object) && property(object, TWIN_PROPERTY).is_some())
        else {
            return Ok(());
        };
        // A file that went with other bytes than the create left was
        // never compared: it comes back, whatever the other object is.
        if !record.is_the_object(gone) {
            return self.put_back(&gone.id);
        }
        let first_id = property(gone, TWIN_PROPERTY).unwrap_or_default();
        let first: Option<GdFile> = match self.api_json(
            "GET",
            format!("{API_BASE}/files/{first_id}?fields={FILE_FIELDS}"),
            None,
        ) {
            Ok(first) => Some(first),
            Err(error) if error.kind == vapor_shared::ProviderErrorKind::NotFound => None,
            Err(error) => return Err(error),
        };
        // The other object must still have the name: not in the
        // trash, under that name, and in the folder of the own object
        // or, for a child of a merged folder, in the folder that the
        // own folder was merged into. What it holds by now is not
        // asked: the own object was compared before it went.
        let mut first = first.filter(|first| !first.trashed && first.name == place.1);
        if let Some(other) = &first
            && !other.parents.iter().any(|parent| parent == &place.0)
            && !self.is_the_other_folder_of_one_name(&place.0, other.parents.first())?
        {
            first = None;
        }
        let stays_out = match (&first, record) {
            (Some(first), TwinRecord::NewFile(_)) => {
                first.mime_type != FOLDER_MIME && !is_google_native_non_folder(&first.mime_type)
            }
            // A folder went only when a listing showed it empty.
            (Some(first), TwinRecord::NewFolder(_)) => {
                first.mime_type == FOLDER_MIME && !self.holds_something(&gone.id)?
            }
            (None, _) => false,
        };
        if !stays_out {
            return self.put_back(&gone.id);
        }
        let is_a_folder = matches!(record, TwinRecord::NewFolder(_));
        let path =
            self.the_name_is_the_other_object(&place.0, &place.1, &gone.id, first_id, is_a_folder);
        self.ask_for_a_walk(path, gone);
        Ok(())
    }

    /// Whether the folder `other_id` has the name that the folder
    /// `own_id` has, in the same folder, and is not in the trash: the
    /// two are one name made twice, and a child of the own folder has
    /// its other object there.
    fn is_the_other_folder_of_one_name(
        &self,
        own_id: &str,
        other_id: Option<&String>,
    ) -> Result<bool, ProviderError> {
        let Some(other_id) = other_id else {
            return Ok(false);
        };
        let read = |id: &str| -> Result<Option<GdFile>, ProviderError> {
            match self.api_json(
                "GET",
                format!("{API_BASE}/files/{id}?fields=id,name,mimeType,parents,trashed"),
                None,
            ) {
                Ok(folder) => Ok(Some(folder)),
                Err(error) if error.kind == vapor_shared::ProviderErrorKind::NotFound => Ok(None),
                Err(error) => Err(error),
            }
        };
        let (Some(own), Some(other)) = (read(own_id)?, read(other_id)?) else {
            return Ok(false);
        };
        Ok(!other.trashed
            && other.mime_type == FOLDER_MIME
            && own.mime_type == FOLDER_MIME
            && own.name == other.name
            && !own.parents.is_empty()
            && own.parents.first() == other.parents.first())
    }

    /// Reads the folder `folder_id` again after objects went to the
    /// trash whose other objects are in it. An object comes back when
    /// its other one does not have the name any more: it is gone, in
    /// the trash, under another name, or in another folder. The name
    /// would stand for nothing, and that would read as a deletion.
    ///
    /// An other object that has the name and holds other bytes by now
    /// changes nothing. The own object was compared: it held the same
    /// bytes as the other one, and those are the bytes that the newer
    /// write replaced. With one object that version is gone in the
    /// same way, and here the trash of Drive keeps it.
    ///
    /// The answer holds the objects that stay in the trash.
    ///
    /// A read or a way back that fails leaves the record of the check
    /// as it is, and the next poll finishes the removal
    /// ([`Self::finish_a_removal`]).
    fn read_after_taking_out(
        &self,
        folder_id: &str,
        left: Vec<Left>,
    ) -> Result<Vec<Left>, ProviderError> {
        if left.is_empty() {
            return Ok(left);
        }
        let names: Vec<String> = left.iter().map(|one| one.place.1.clone()).collect();
        // This read is owed: the budget of the poll does not stop it.
        let read = self.read_names(folder_id, &names, &mut Budget(names.len() + 1))?;
        let mut stay = Vec::new();
        for one in left {
            let still_there = matches!(
                read.get(&one.place.1),
                Some(Named::Read(named)) if named.iter().any(|object| object.id == one.first.id)
            );
            if still_there {
                stay.push(one);
                continue;
            }
            self.put_back(&one.own.id)?;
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
            self.ask_for_a_walk(path, &one.own);
            self.twin_state().end(&one.place, &one.text);
        }
        Ok(())
    }

    /// Puts the object `own`, the later one of two under one name,
    /// into the trash of Drive, with the id of the object that keeps
    /// the name. `own` and `first` are what a list of this poll
    /// showed. The answer of the request is the object as it went: an
    /// object that was no longer what the list showed comes back. An
    /// answer that does not come, and a way back that fails, leave the
    /// record of the check as it is: the next poll reads the object
    /// again ([`Self::finish_a_removal`]).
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
        let into_parent = merge.into_parent;
        let mut blocked = merge.blocked;
        // No new upload of this device goes into the folder from here
        // on: a session that asks for it is refused and tried again,
        // and a lookup of the path finds the folder that stays.
        self.twin_state().leaving.insert(own_id.clone());
        if !merge.announced {
            let path =
                self.the_name_is_the_other_object(&place.0, &place.1, &own_id, &into_id, true);
            if let Some(made) = self.twin_state().made.get_mut(place)
                && let Some(merge) = &mut made.merge
            {
                merge.announced = true;
                merge.path = path;
            }
        }
        // An upload that is on its way into the folder lands there
        // first, and the merge moves its file with the others.
        if self.twin_state().creates_in.contains_key(&own_id) {
            return Ok(Step::Later);
        }
        // The folder that stays is read again in each poll. A person
        // can have removed it, renamed it, or moved it since the
        // check: what moved into it then would go where it went.
        if !budget.spend() {
            return Ok(Step::Later);
        }
        if !self.still_has_the_name(&place.1, &into_id, into_parent.as_deref())? {
            self.the_merge_is_off(place, &text);
            return Ok(Step::Ended);
        }
        loop {
            if !budget.spend() {
                return Ok(Step::Later);
            }
            let Some(children) = self.list_children(&own_id)? else {
                // More than a page: the folder was filled by more than
                // the first moments of an upload.
                self.the_later_folder_stays(
                    place,
                    &text,
                    &own_id,
                    "it holds more than one listing shows",
                )?;
                return Ok(Step::Ended);
            };
            if children.is_empty() {
                // A file that this device put into the folder a moment
                // ago can be missing from a listing that is behind.
                if self.a_create_in_it_is_young(&own_id) {
                    return Ok(Step::Later);
                }
                return self.take_the_empty_folder_out(
                    place,
                    &text,
                    &own_id,
                    &into_id,
                    into_parent.as_deref(),
                );
            }
            // What the folder that stays holds: one listing when a
            // page holds it, and one read for each name when not.
            if !budget.spend() {
                return Ok(Step::Later);
            }
            let there = self.list_children(&into_id)?;
            let mut progressed = false;
            let mut waits = false;
            let mut left = Vec::new();
            let mut failed = None;
            for child in &children {
                if blocked.contains(&child.id) {
                    continue;
                }
                let named: Vec<GdFile> = match &there {
                    Some(all) => all
                        .iter()
                        .filter(|object| object.name == child.name)
                        .cloned()
                        .collect(),
                    None => {
                        if !budget.spend() {
                            waits = true;
                            break;
                        }
                        match self.list_name(&into_id, &child.name) {
                            Ok(Some(named)) => named,
                            // More objects of that name than a page
                            // holds: the child stays.
                            Ok(None) => {
                                blocked.insert(child.id.clone());
                                continue;
                            }
                            Err(error) => {
                                failed = Some(error);
                                break;
                            }
                        }
                    }
                };
                // The child is there already: it moved, and the
                // listing of the own folder is behind.
                if named.iter().any(|object| object.id == child.id) {
                    waits = true;
                    continue;
                }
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
                    blocked.insert(child.id.clone());
                    continue;
                };
                if !stands_for(&record, first, child) {
                    blocked.insert(child.id.clone());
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
                            Ok(TakenOut::No) => {
                                blocked.insert(child.id.clone());
                            }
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
                            made.merge.get_or_insert(Merge::into(first));
                            waits = true;
                        }
                    }
                }
            }
            if let Some(made) = self.twin_state().made.get_mut(place)
                && let Some(merge) = &mut made.merge
            {
                merge.blocked.clone_from(&blocked);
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
                    &own_id,
                    "it holds what cannot go into the folder that Google Drive made first",
                )?;
                return Ok(Step::Ended);
            }
        }
    }

    /// Whether the folder `folder_id` still has the name `name` in the
    /// folder `parent_id`: it is a folder, not in the trash, under
    /// that name, in that folder.
    fn still_has_the_name(
        &self,
        name: &str,
        folder_id: &str,
        parent_id: Option<&str>,
    ) -> Result<bool, ProviderError> {
        let folder: GdFile = match self.api_json(
            "GET",
            format!("{API_BASE}/files/{folder_id}?fields=id,name,mimeType,parents,trashed"),
            None,
        ) {
            Ok(folder) => folder,
            Err(error) if error.kind == vapor_shared::ProviderErrorKind::NotFound => {
                return Ok(false);
            }
            Err(error) => return Err(error),
        };
        Ok(!folder.trashed
            && folder.mime_type == FOLDER_MIME
            && folder.name == name
            && folder.parents.first().map(String::as_str) == parent_id)
    }

    /// Ends a merge whose other folder left the name: a person removed
    /// it, renamed it, or moved it. The own folder is the one under
    /// the name again, with what it still holds. Nothing more moves,
    /// and the folder does not go to the trash.
    fn the_merge_is_off(&self, place: &Place, text: &str) {
        let path = self
            .twin_state()
            .made
            .get(place)
            .and_then(|made| made.merge.as_ref())
            .and_then(|merge| merge.path.clone());
        if let Some(path) = &path {
            // The maps name the folder that left. The next lookup of
            // the path asks Drive.
            self.evict_path(path);
            self.forget_under(path);
        }
        logging::info(
            "Two devices made one new folder in Google Drive at the same moment; the first folder left the name, and the later one stays",
            &[("folder", path.clone().unwrap_or_else(|| place.1.clone()))],
        );
        self.ask_for_a_walk(path, &GdFile::default());
        self.twin_state().end(place, text);
    }

    /// Whether this provider made something in the folder `folder_id`
    /// so short a time ago that its check is not due yet, or with a
    /// request that is still on its way.
    fn a_create_in_it_is_young(&self, folder_id: &str) -> bool {
        let now = Instant::now();
        self.twin_state()
            .made
            .iter()
            .any(|(place, made)| place.0 == folder_id && made.due.is_none_or(|due| due > now))
    }

    /// Whether the folder `folder_id` holds anything that did not go
    /// to the trash by a request of its own. The listing has no filter
    /// for the trash: a folder in the trash can show what it holds as
    /// in the trash too, and a child that came in must be seen all the
    /// same.
    fn holds_something(&self, folder_id: &str) -> Result<bool, ProviderError> {
        let query = format!("'{}' in parents", escape_query(folder_id));
        let url = format!(
            "{API_BASE}/files?q={}&fields=nextPageToken,files(id,explicitlyTrashed)&pageSize=1000",
            oauth::url_encode(&query)
        );
        let list: GdFileList = self.api_json("GET", url, None)?;
        Ok(list.next_page_token.is_some()
            || list.files.iter().any(|child| !child.explicitly_trashed))
    }

    /// Refuses a write to `path` while the folder at it, or a folder
    /// above it, is merged. The maps of the provider name the folder
    /// that stays from the start of a merge, and what the other folder
    /// holds comes over step by step: a save, a deletion, or a move in
    /// that time would act on the wrong one of two objects. The call
    /// is tried again, and the merge has ended by then.
    pub(super) fn no_merge_is_under_way_at(&self, path: &str) -> Result<(), ProviderError> {
        let merged = self.twin_state().made.values().any(|made| {
            made.merge
                .as_ref()
                .and_then(|merge| merge.path.as_deref())
                .is_some_and(|folder| {
                    path == folder
                        || path
                            .strip_prefix(folder)
                            .is_some_and(|rest| rest.starts_with('/'))
                })
        });
        if merged {
            return Err(ProviderError::transient(
                "the folder is the later one of two with one name and is merged into the other one \
                 now; the call is tried again",
            ));
        }
        Ok(())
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
        // This provider has a create of its own under that name in the
        // folder that stays. Its check reads the name, finds both
        // objects, and settles them: the record of the one that moved
        // ends here.
        if state.made.contains_key(&new_place) {
            state.end(place, &text);
            return;
        }
        // The new record first, then the end of the old one: a stop
        // between the two finds a record of the create.
        state
            .changes
            .push(FollowUpChange::Started(moved.text.clone()));
        state.end(place, &text);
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
        into_parent: Option<&str>,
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
        // The path must keep a folder: the other one is read last.
        if !self.still_has_the_name(&place.1, into_id, into_parent)? {
            self.the_merge_is_off(place, text);
            return Ok(Step::Ended);
        }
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
        let empty = is_the_folder && !self.holds_something(own_id)?;
        if !empty {
            self.put_back(own_id)?;
            self.the_later_folder_stays(place, text, own_id, "something came into it")?;
            return Ok(Step::Ended);
        }
        let path = self.path_in(&place.0, &place.1);
        logging::info(
            "Two devices made one new folder in Google Drive at the same moment; what the later folder held is in the first one, and the later folder went to the trash of Google Drive",
            &[("folder", path.clone().unwrap_or_else(|| place.1.clone()))],
        );
        self.ask_for_a_walk(path, &gone);
        self.twin_state().end(place, text);
        Ok(Step::Ended)
    }

    /// Ends the merge of a folder that cannot go: the folder stays,
    /// and the user is asked about the name like about any two objects
    /// of one name.
    ///
    /// The token of the folder goes first. Two folders that both carry
    /// a token are a pair that a device still takes apart, and a
    /// listing does not ask about such a pair for a while
    /// ([`is_a_young_pair`]). This pair stays, so the walk that is
    /// asked for here must find it and ask.
    fn the_later_folder_stays(
        &self,
        place: &Place,
        text: &str,
        own_id: &str,
        reason: &str,
    ) -> Result<(), ProviderError> {
        let no_token: Result<GdFile, ProviderError> = self.api_json(
            "PATCH",
            format!("{API_BASE}/files/{own_id}?fields=id"),
            Some(serde_json::json!({
                "appProperties": { MADE_PROPERTY: serde_json::Value::Null },
            })),
        );
        match no_token {
            Ok(_) => {}
            // Gone: nothing is left to ask about.
            Err(error) if error.kind == vapor_shared::ProviderErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
        let path = self.path_in(&place.0, &place.1);
        logging::info(
            "Two devices made one new folder in Google Drive at the same moment; the later folder stays as it is",
            &[
                ("folder", path.clone().unwrap_or_else(|| place.1.clone())),
                ("reason", reason.to_string()),
            ],
        );
        // What moved before the merge ended is under the path now.
        // The folder itself stays, so no question about it goes.
        self.ask_for_a_walk(path, &GdFile::default());
        self.twin_state().end(place, text);
        Ok(())
    }
}
