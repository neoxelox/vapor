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
//!   first is a file with the same content, made while this upload ran
//!   or up to [`TWIN_GRACE`] before it began. With other content both
//!   stay, and the user is asked about the name. So do both when the
//!   other file is older, had another name first, or came to the name by
//!   a move of Vapor: it can leave again.
//! - A folder is merged into the folder that Drive made first: what it
//!   holds moves there, a file that this device made and that is there
//!   already with the same content goes to the trash, and the folder
//!   goes to the trash when a listing shows it empty. When somebody
//!   removes the first folder meanwhile, what moved there comes back.
//!
//! Only the device that made an object takes it out, and only after a
//! read showed the other object with the same content. A read that
//! fails takes nothing out.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

use serde::{Deserialize, Serialize};

use super::{
    API_BASE, DUPLICATE_NAME_PAGE, FILE_FIELDS, FOLDER_ID_TRUST, FOLDER_MIME, GdFile, GdFileList,
    GoogleDriveProvider, LATE_WRITE_WITHIN, NEW_FOLDER_TRUST, OP_ID_PROPERTY, OP_MOVED_PROPERTY,
    REPLACED_CHECK_MAX_AGE, REPLACED_WORK_ATTEMPTS, REPLACED_WORK_PER_POLL, WAITING_CHECKS_MAX,
    WalkFrom, bare_change, epoch_millis_now, escape_query, is_google_native_non_folder, moved_mark,
    names_the_path_first, oauth, parse_rfc3339_millis,
};
use crate::{FollowUpChange, ProviderError, RemoteChange, RemoteChangeKind, RemotePath, logging};
use vapor_shared::new_name::NAME_OF_NOTHING;

pub(super) mod equal;
mod root;

pub(super) use root::RootReport;

/// The property of a folder that an upload made on its way: a random
/// token, which is also in the record of that create. A folder that
/// carries the token of a record is the folder of that create.
pub(super) const MADE_PROPERTY: &str = "vaporMade";

/// Set on an object when the device that made it takes it out as the
/// later one of two under one name, to the id of the object that keeps
/// the name. The changes feed reads it: such an object in the trash is
/// no removal of its path.
pub(super) const TWIN_PROPERTY: &str = "vaporTwin";

/// Set on the later folder of two before the first entry leaves it, to
/// the id of the folder that it is joined into. With it, the next start
/// knows that a join was under way, also when the first folder is gone
/// and the two are no pair any more, or when a third one has the name. The
/// way back finds by it what a folder inside another one gave away.
pub(super) const JOINS_PROPERTY: &str = "vaporJoins";

/// Set on an entry by the request that moves it out of the later folder
/// of two, to the id of that folder. So neither a lost answer nor a stop
/// parts the move from the note. When the first folder goes to the
/// trash, the join finds by it what it moved there
/// ([`GoogleDriveProvider::bring_back_what_left`]). It stays after a
/// join that ended well: the folder that it names is in the trash then,
/// and no later join has that id. It counts only for an entry that is in
/// the folder of the join still.
pub(super) const JOINED_PROPERTY: &str = "vaporJoined";

/// How long two objects that two devices made under one name are no
/// name to ask the user about: the device that made the later one
/// still takes it out. It checks at its first poll after the create,
/// and this is ten polls at the slowest cadence. Measured with the
/// test account: two devices that filled one empty folder with 121
/// files in 11 folders at the same moment made 61 pairs, and the last
/// one left 106 seconds after the start, at most 7 in one poll. This
/// is 5.7 times that, so a burst of about 390 pairs ends inside it. A
/// longer one asks the user about a pair for a while, and the walk
/// that follows the removal takes the question back.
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
    LeavingFile(LeavingFile),
}

/// A file that goes to the trash because another object of its name stays: the later
/// one of two equal files that no create of this device made, or one that the user did
/// not choose ([`equal`]).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct LeavingFile {
    /// The cloud root that it is in.
    root_id: String,
    parent_id: String,
    name: String,
    /// What it holds.
    md5: String,
    id: String,
    /// The object that stays under the name, and what it holds.
    stays: String,
    stays_md5: String,
    /// The user said which one stays. Else the two are equal, and Drive made the one
    /// that stays first.
    chosen: bool,
    /// When the engine asked for it, in milliseconds since the Unix epoch.
    made_at_ms: u64,
}

impl LeavingFile {
    /// What a read of the name says. Both files have to be as they were when the record
    /// was made. Of two equal ones the first has to be the one that Drive made first
    /// still, and the later one has to be of this account and open to nobody else, or
    /// both to others.
    fn verdict(&self, named: &[&GdFile]) -> Verdict {
        let is = |object: &GdFile, id: &str, md5: &str| {
            object.id == id
                && object.md5_checksum.as_deref() == Some(md5)
                && object.mime_type != FOLDER_MIME
                && !is_google_native_non_folder(&object.mime_type)
        };
        let Some(own) = named.iter().find(|one| is(one, &self.id, &self.md5)) else {
            return Verdict::Gone;
        };
        let stays = (named.iter()).find(|one| is(one, &self.stays, &self.stays_md5));
        let Some(stays) = stays.filter(|stays| self.chosen || self.can_go(own, stays, named))
        else {
            return Verdict::Differs;
        };
        Verdict::IsTheLater {
            own: Box::new((*own).clone()),
            first: Box::new((*stays).clone()),
        }
    }

    fn can_go(&self, own: &GdFile, stays: &GdFile, named: &[&GdFile]) -> bool {
        let first = (named.iter()).min_by(|left, right| names_the_path_first(left, right));
        first.is_some_and(|first| first.id == stays.id)
            && own.md5_checksum == stays.md5_checksum
            && own.size == stays.size
            && equal::why_it_stays(stays, own).is_none()
    }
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
    /// How long before that the lookup found the name free, in milliseconds.
    #[serde(default)]
    free_for_ms: u64,
    /// The id of the file, once an answer of Drive gave it. A check
    /// that a stop of the daemon cut finds the file by it, also under
    /// another name or in another folder.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    id: Option<String>,
    /// The path of the file, for a create that the daemon told this
    /// provider of from its own record
    /// ([`crate::Provider::note_unrecorded_create`]): no run of this
    /// provider stored a record of it. The upload can have made no
    /// object. `parent_id` is empty until this provider knows the
    /// folder of the path.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    told_at: Option<String>,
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    id: Option<String>,
}

/// One record of each kind of a create, and of a walk to the cloud
/// root, that this provider stores, with every field set.
#[cfg(test)]
pub(super) fn records_of_each_kind(made_at_ms: u64) -> Vec<String> {
    [
        TwinRecord::NewFile(NewFile {
            root_id: "root-id".to_string(),
            parent_id: "folder-docs".to_string(),
            name: "c.txt".to_string(),
            md5: "5d41402abc4b2a76b9719d911017c592".to_string(),
            op_id: "op-c".to_string(),
            made_at_ms,
            free_for_ms: 1_500,
            id: Some("file-c".to_string()),
            told_at: Some("/docs/c.txt".to_string()),
        }),
        TwinRecord::NewFolder(NewFolder {
            root_id: "root-id".to_string(),
            parent_id: "folder-docs".to_string(),
            name: "d".to_string(),
            token: "folder-token".to_string(),
            made_at_ms,
            id: Some("folder-d".to_string()),
        }),
    ]
    .iter()
    .map(|record| serde_json::to_string(record).expect("a record serializes"))
    .chain([root::record_of_a_walk(made_at_ms)])
    .collect()
}

impl TwinRecord {
    fn root_id(&self) -> &str {
        match self {
            Self::NewFile(file) => &file.root_id,
            Self::NewFolder(folder) => &folder.root_id,
            Self::LeavingFile(leaving) => &leaving.root_id,
        }
    }

    fn parent_id(&self) -> &str {
        match self {
            Self::NewFile(file) => &file.parent_id,
            Self::NewFolder(folder) => &folder.parent_id,
            Self::LeavingFile(leaving) => &leaving.parent_id,
        }
    }

    fn name(&self) -> &str {
        match self {
            Self::NewFile(file) => &file.name,
            Self::NewFolder(folder) => &folder.name,
            Self::LeavingFile(leaving) => &leaving.name,
        }
    }

    fn made_at_ms(&self) -> u64 {
        match self {
            Self::NewFile(file) => file.made_at_ms,
            Self::NewFolder(folder) => folder.made_at_ms,
            Self::LeavingFile(leaving) => leaving.made_at_ms,
        }
    }

    fn place(&self) -> Place {
        (self.parent_id().to_string(), self.name().to_string())
    }

    /// The id of the object of the create, when an answer gave it.
    fn id(&self) -> Option<&str> {
        match self {
            Self::NewFile(file) => file.id.as_deref(),
            Self::NewFolder(folder) => folder.id.as_deref(),
            Self::LeavingFile(leaving) => Some(leaving.id.as_str()),
        }
        .filter(|id| !id.is_empty())
    }

    fn with_the_id(&self, id: &str) -> Self {
        let mut known = self.clone();
        match &mut known {
            Self::NewFile(file) => file.id = Some(id.to_string()),
            Self::NewFolder(folder) => folder.id = Some(id.to_string()),
            Self::LeavingFile(_) => {}
        }
        known
    }

    fn is_a_folder(&self) -> bool {
        matches!(self, Self::NewFolder(_))
    }

    /// Whether an upload of this device made the file.
    fn is_a_new_file(&self) -> bool {
        matches!(self, Self::NewFile(_))
    }

    /// The path of a create that the daemon told this provider of.
    fn told_at(&self) -> Option<&str> {
        match self {
            Self::NewFile(file) => file.told_at.as_deref(),
            Self::NewFolder(_) | Self::LeavingFile(_) => None,
        }
    }

    /// The tag of the upload that made the file.
    fn upload(&self) -> Option<&str> {
        match self {
            Self::NewFile(file) => Some(&file.op_id),
            Self::NewFolder(_) | Self::LeavingFile(_) => None,
        }
    }

    /// The same create with its object in the folder `parent_id`: the
    /// object moved there, or the folder of its path was read.
    fn moved_into(&self, parent_id: &str) -> Self {
        let mut moved = self.clone();
        match &mut moved {
            Self::NewFile(file) => file.parent_id = parent_id.to_string(),
            Self::NewFolder(folder) => folder.parent_id = parent_id.to_string(),
            Self::LeavingFile(leaving) => leaving.parent_id = parent_id.to_string(),
        }
        moved
    }

    /// Whether the record is as old as the check for a replaced
    /// version may get ([`REPLACED_CHECK_MAX_AGE`]), or carries a time
    /// that is no time of this clock. A check that could not run for
    /// that long (a sign-in that never came back) ends, and a pair
    /// that it leaves is asked about like any two objects of one name.
    fn is_out_of_date(&self, now: SystemTime) -> bool {
        self.is_older_than(REPLACED_CHECK_MAX_AGE, now)
    }

    fn is_older_than(&self, age: Duration, now: SystemTime) -> bool {
        let Some(since) =
            SystemTime::UNIX_EPOCH.checked_add(Duration::from_millis(self.made_at_ms()))
        else {
            return true;
        };
        let apart = match now.duration_since(since) {
            Ok(age) => age,
            Err(ahead) => ahead.duration(),
        };
        apart > age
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
            Self::LeavingFile(leaving) => {
                object.id == leaving.id
                    && object.mime_type != FOLDER_MIME
                    && !is_google_native_non_folder(&object.mime_type)
            }
        }
    }

    /// Whether `object` is the object of this create, as the create
    /// left it: a file still holds the bytes of the upload.
    fn is_the_object(&self, object: &GdFile) -> bool {
        self.made(object)
            && match self {
                Self::NewFile(NewFile { md5, .. }) | Self::LeavingFile(LeavingFile { md5, .. }) => {
                    object.md5_checksum.as_deref() == Some(md5.as_str())
                }
                Self::NewFolder(_) => true,
            }
    }

    /// Whether `first`, which has the name now, still is what the object of this record
    /// went for. Of two equal files that nobody chose from, the one that stays has to hold
    /// what both held: with another text they are two files, and the user has the word.
    fn went_for(&self, first: &GdFile) -> bool {
        match self {
            Self::LeavingFile(leaving) => {
                leaving.chosen || first.md5_checksum.as_deref() == Some(&leaving.stays_md5)
            }
            Self::NewFile(_) | Self::NewFolder(_) => true,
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

/// When Drive made `object`, or the time that a writer gave it.
fn created_at(object: &GdFile) -> Option<SystemTime> {
    object
        .created_time
        .as_deref()
        .and_then(parse_rfc3339_millis)
}

/// Whether `object` is in the trash because a device took it out as
/// the later one of two under one name ([`TWIN_PROPERTY`]).
pub(super) fn left_as_the_later_of_two(object: &GdFile) -> bool {
    object.trashed && property(object, TWIN_PROPERTY).is_some()
}

/// A read of a folder of this device that joins another one found no
/// folder: its merge ended in this moment, and its children are in the
/// folder that stays. The read is tried again, and never says that
/// the path is empty.
pub(super) fn a_joining_folder_went_away(error: ProviderError) -> ProviderError {
    if error.kind == vapor_shared::ProviderErrorKind::NotFound {
        return ProviderError::transient(
            "a folder of this device that is merged into another one went away during the read; \
             the call is tried again",
        );
    }
    error
}

/// A write to a path that a lookup found only in a folder of this
/// device that joins the folder of its name. The write waits until
/// the merge moved the object into the folder that stays.
pub(super) fn a_write_waits_for_the_merge() -> ProviderError {
    ProviderError::transient(
        "the object is in a folder of this device that is merged into the folder of the same \
         name, and has not moved yet; the call is tried again",
    )
}

/// Whether two objects of one name are a pair that two devices made
/// at the same moment, and that the device of the later one still
/// takes apart: two files with one content that uploads tagged, or two
/// folders that uploads made, the later one made less than
/// [`TWIN_GRACE`] ago. Such a pair is nothing to ask the user about
/// yet. A listing cannot tell a new file next to an older one from it,
/// so such two files wait as long.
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
    let (Some(first), Some(second)) = (created_at(one), created_at(other)) else {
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

/// One create whose check has not ended. The state keeps one for each
/// create, by the text of its record: two creates of one name in one
/// folder have two.
#[derive(Debug)]
struct Made {
    record: TwinRecord,
    /// From when on the check may run. `None` while the request that
    /// makes the object is on its way.
    due: Option<Instant>,
    /// Set for a folder that is merged into the folder that Drive
    /// made first under its name.
    merge: Option<Merge>,
    attempts: u32,
    /// An earlier run of the daemon left the record, and no check of this
    /// run ended it yet: a join of that run can have been under way.
    of_an_earlier_run: bool,
    /// The feed gave an entry of the object. Its place is the feed's
    /// to keep from then on.
    in_the_feed: bool,
    /// The create had no answer, and its check found no object. Drive can still make
    /// it ([`LATE_WRITE_WITHIN`]), and the feed tells of it then.
    can_come_late: bool,
}

#[derive(Clone, Debug)]
struct Merge {
    /// The folder that stays.
    into: String,
    /// Where the folder that stays is: the names from the cloud root
    /// down to it. The maps of the provider give it when the merge is
    /// found, and the first pass reads it from the folder that stays.
    /// Each pass reads it again, and the merge ends when it changed.
    /// No write of this provider goes to that path or under it while
    /// the merge runs.
    path: Option<String>,
    /// Whether the maps of this provider name the folder that stays.
    announced: bool,
    /// Children that cannot go into the folder that stays: a pass does
    /// not read their names again.
    blocked: BTreeSet<String>,
}

impl Merge {
    fn into(folder_id: &str, path: Option<String>) -> Self {
        Self {
            into: folder_id.to_string(),
            path,
            announced: false,
            blocked: BTreeSet::new(),
        }
    }
}

impl Made {
    fn new(record: TwinRecord) -> Self {
        Self {
            record,
            due: None,
            merge: None,
            attempts: 0,
            of_an_earlier_run: false,
            in_the_feed: false,
            can_come_late: false,
        }
    }
}

fn text_of(record: &TwinRecord) -> String {
    serde_json::to_string(record).expect("a record serializes")
}

/// How many objects this provider remembers as put in the trash
/// ([`TwinState::left`]).
const LEFT_MAX: usize = 4096;

/// How many uploads this provider remembers
/// ([`TwinState::known_uploads`]). An upload that fell out and that
/// the daemon tells of gets a check that it does not need: one read of
/// its name.
const KNOWN_UPLOADS_MAX: usize = 4096;

/// The creates of this provider whose checks are owed, and what its
/// uploads write into at this moment. One lock holds all of it, so a
/// check never takes an object out that an upload writes into, and an
/// upload never starts into an object that a check takes out.
#[derive(Debug, Default)]
pub(super) struct TwinState {
    /// What the daemon has not been told yet.
    pub(super) changes: Vec<FollowUpChange>,
    /// By the text of the record, which is the key of its entry with
    /// the daemon.
    made: BTreeMap<String, Made>,
    /// The objects that an upload of this provider writes into, with
    /// the number of those uploads.
    writes: BTreeMap<String, usize>,
    /// The folders that an upload of this provider makes a file in.
    creates_in: BTreeMap<String, usize>,
    /// The objects that a check takes out at this moment.
    leaving: BTreeSet<String>,
    /// The later folders that something moved out of, each with what
    /// this run moved: a listing of the first folder can be behind the
    /// last moves. A folder with the note of an earlier run has an empty
    /// entry.
    joined: BTreeMap<String, BTreeSet<String>>,
    /// The objects that this provider put in the trash as the later
    /// one of two, newest last. An upload that a lookup sent to one of
    /// them a moment before is refused and tried again: its next
    /// lookup finds the object that keeps the name.
    left: VecDeque<String>,
    /// Paths whose object is another one now. The engine learns the
    /// id of the object at a path from a listing, so each one is
    /// reported for a walk of the folder that holds it.
    walks: BTreeSet<String>,
    /// The paths that ask for one listing of a folder and no walk under it: a file of it
    /// left its name, or was to leave it and stays ([`TwinRecord::LeavingFile`]).
    looks: BTreeSet<String>,
    /// The files that left their name for good since the engine asked
    /// ([`crate::Provider::take_trashed_twins`]).
    trashed: Vec<Trashed>,
    /// A wait between the answer of a create and its check. Only a
    /// test sets one, to keep a check from running. A check runs at
    /// the first poll after its create: Drive gives an object its
    /// time at the end of the request that makes it, and a read that
    /// follows the answer of the later one of two creates shows the
    /// first one (10 of 10 pairs with the test account, made 2 to
    /// 132 ms apart).
    pub(super) wait: Option<Duration>,
    /// The time in the last record that this provider made.
    last_made_at_ms: u64,
    /// The tags of the uploads that this run knows, newest last: it
    /// began the upload, took the record of its create back, or was
    /// told of it. A create that the daemon tells of is new only when
    /// its upload is not here.
    known_uploads: VecDeque<String>,
    /// Whether the last poll stopped at its budget with work left.
    more_work_waits: bool,
    /// Set when an object left that a listing can have asked the user
    /// about by then ([`TWIN_GRACE`]). A walk of everything withdraws
    /// a question whose name holds one object again, so the next walk
    /// that is asked for is one of everything.
    walk_everything: bool,
    /// The walks to the cloud root that made a folder and whose check
    /// has not ended, by the text of their record ([`root`]).
    roots: BTreeMap<String, root::RootMade>,
    /// A check found that a merge changes the cloud root that the
    /// provider works in: the next answer of the feed says that the
    /// root changed.
    root_in_question: bool,
    /// Which files stay under their names, whatever a record says: the profile is a
    /// mirror.
    leaves_alone: Option<crate::TwinsLeftAlone>,
    /// The files that Drive did not let this device put into the trash, and when. The rule
    /// for equal files asks for one again after a day, and a choice of the user at once. By
    /// the clock on the wall, which goes on while the device sleeps.
    refused: BTreeMap<String, SystemTime>,
}

/// A file that went to the trash as the record [`LeavingFile`] says.
#[derive(Debug)]
struct Trashed {
    folder_id: String,
    name: String,
    /// `None` while no path of the folder is known, as after a start.
    path: Option<String>,
    chosen: bool,
}

impl TwinState {
    fn wait(&self) -> Duration {
        self.wait.unwrap_or_default()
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

    /// Ends the check of the create `key`, which found no object of it. With no
    /// answer to the create, Drive can still make the object: the record waits for the
    /// feed then. It holds no other check back meanwhile, and no look at the name: a
    /// folder that this check did not find joined no other one.
    pub(super) fn end_with_no_object(&mut self, key: &str) {
        let Some(made) = self.made.get_mut(key) else {
            return;
        };
        if made.record.id().is_some() {
            return self.end(key);
        }
        made.can_come_late = true;
        made.of_an_earlier_run = false;
        made.due = None;
        let waiting = self.made.iter().filter(|(_, made)| made.can_come_late);
        let mut waiting: Vec<(u64, String)> = waiting
            .map(|(key, made)| (made.record.made_at_ms(), key.clone()))
            .collect();
        if waiting.len() > WAITING_CHECKS_MAX {
            waiting.sort();
            let oldest = waiting.swap_remove(0).1;
            self.end(&oldest);
        }
    }

    /// Ends the check of the create `key` with what became of its object.
    fn end_after(&mut self, key: &str, finish: &Finish) {
        match finish {
            Finish::NoObject => self.end_with_no_object(key),
            _ => self.end(key),
        }
    }

    /// Ends the check of the create of the record `key`.
    fn end(&mut self, key: &str) {
        let Some(made) = self.made.remove(key) else {
            return;
        };
        if let Some(id) = made.record.id() {
            self.leaving.remove(id);
        }
        self.changes.push(FollowUpChange::Finished(key.to_string()));
        self.forget_what_joins_moved();
    }

    /// Forgets what the joins of this run moved when none is under way. A
    /// join inside another one can end first, and the outer one still asks
    /// for what the inner one moved.
    fn forget_what_joins_moved(&mut self) {
        let of_a_name = self.made.values().any(|made| made.merge.is_some());
        if !of_a_name && !self.joins_a_root() {
            self.joined.clear();
        }
    }

    /// Puts `record` in the place of the record `key`, as the record
    /// of the same create: the daemon is told of the new record first
    /// and of the end of the old one after it, so a stop between the
    /// two finds a record of the create. The answer is the new key.
    fn replace(&mut self, key: &str, record: TwinRecord) -> String {
        let new_key = text_of(&record);
        if new_key == key {
            return new_key;
        }
        let Some(mut made) = self.made.remove(key) else {
            return key.to_string();
        };
        made.record = record;
        self.changes.push(FollowUpChange::Started(new_key.clone()));
        self.changes.push(FollowUpChange::Finished(key.to_string()));
        self.made.insert(new_key.clone(), made);
        new_key
    }

    /// The records of the creates whose object is under `name` in the
    /// folder `parent_id`, by the record, oldest first.
    fn at(&self, parent_id: &str, name: &str) -> Vec<(String, TwinRecord)> {
        let mut found: Vec<(String, TwinRecord)> = self
            .made
            .iter()
            .filter(|(_, made)| made.record.parent_id() == parent_id && made.record.name() == name)
            .map(|(key, made)| (key.clone(), made.record.clone()))
            .collect();
        found.sort_by_key(|(_, record)| record.made_at_ms());
        found
    }

    /// Whether the check of `made` waits for the check of the folder
    /// that holds its object. A merge of that folder takes the records
    /// of what it holds as the proof that this device made it, so the
    /// folder is checked first.
    fn waits_for_its_folder(&self, made: &Made) -> bool {
        if self.waits_for_a_root_check(made.record.parent_id(), made.record.made_at_ms()) {
            return true;
        }
        self.made.values().any(|other| {
            if !other.record.is_a_folder() {
                return false;
            }
            match other.record.id() {
                Some(id) => id == made.record.parent_id(),
                // A folder whose id this run does not know (the answer
                // of its create did not come) can be the one that
                // holds anything made after it, but what is next to it.
                None => {
                    other.due.is_some()
                        && other.record.made_at_ms() < made.record.made_at_ms()
                        && other.record.parent_id() != made.record.parent_id()
                }
            }
        })
    }

    /// Notes an upload of this run, or one of an earlier run that this
    /// run knows of. `false` when it was here already.
    pub(super) fn note_upload(&mut self, op_id: &str) -> bool {
        if self.known_uploads.iter().any(|known| known == op_id) {
            return false;
        }
        self.known_uploads.push_back(op_id.to_string());
        while self.known_uploads.len() > KNOWN_UPLOADS_MAX {
            self.known_uploads.pop_front();
        }
        true
    }

    /// Whether Drive refused to put the file `id` into the trash less than `within` ago.
    fn refused_lately(&self, id: &str, within: Duration) -> bool {
        let is_recent = |since: &SystemTime| {
            (crate::time::wall().duration_since(*since)).is_ok_and(|age| age < within)
        };
        self.refused.get(id).is_some_and(is_recent)
    }

    fn note_left(&mut self, id: &str) {
        if !self.left.iter().any(|known| known == id) {
            self.left.push_back(id.to_string());
        }
        while self.left.len() > LEFT_MAX {
            self.left.pop_front();
        }
    }

    pub(super) fn forget_left(&mut self, id: &str) {
        self.left.retain(|known| known != id);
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
    /// that folder out at this moment, or took it out a moment ago:
    /// the upload is tried again, and its lookup then finds the object
    /// that keeps the name.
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
            .any(|id| state.leaving.contains(*id) || state.left.iter().any(|known| known == *id))
        {
            return Err(ProviderError::transient(
                "the cloud object is the later one of two under one name and leaves; the upload \
                 is tried again",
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
    key: String,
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
            TwinRecord::LeavingFile(leaving) => leaving.made_at_ms = made_at_ms,
        }
        let key = text_of(&record);
        state.changes.push(FollowUpChange::Started(key.clone()));
        state.made.insert(key.clone(), Made::new(record));
        Self {
            twins: twins.clone(),
            key,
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
        free_for: Duration,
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
                free_for_ms: u64::try_from(free_for.as_millis()).unwrap_or(u64::MAX),
                id: None,
                told_at: None,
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
                id: None,
            }),
        )
    }

    /// The request has an outcome that can have made the object: its
    /// answer came, with the id of the object, or did not come. The
    /// check is owed from now on.
    pub(super) fn landed(mut self, id: Option<&str>) {
        self.settled = true;
        self.owe_the_check(id);
    }

    fn owe_the_check(&self, id: Option<&str>) {
        let mut state = self
            .twins
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let due = crate::time::instant() + state.wait();
        let Some(made) = state.made.get_mut(&self.key) else {
            return;
        };
        made.due = Some(due);
        // The record holds the id from now on, also across a stop.
        if let Some(id) = id.filter(|id| !id.is_empty()) {
            let known = made.record.with_the_id(id);
            state.replace(&self.key, known);
        }
    }

    /// Drive refused the request: no object was made, and no check is
    /// owed.
    pub(super) fn refused(mut self) {
        self.settled = true;
        self.twins
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .end(&self.key);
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
    /// other content, a file against a folder, or a file that nobody made
    /// for that name at that moment ([`are_of_one_moment`]).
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
        TwinRecord::NewFile(_) | TwinRecord::LeavingFile(_) => {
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

/// Whether two devices made `first` and the object `own` of the create
/// of `record` under this name at one moment. A file that Drive made
/// more than [`TWIN_GRACE`] before the upload began is a file of its
/// own. So is one that had another name first, and one that a move of
/// Vapor brought to the name. Somebody gave it the name after the
/// lookup that found the name free, and it can leave again with the
/// only copy. A merge does not ask
/// this: two devices that fill one folder can come to a file at times
/// that are far apart.
fn are_of_one_moment(record: &TwinRecord, first: &GdFile, own: &GdFile) -> bool {
    let TwinRecord::NewFile(file) = record else {
        return true;
    };
    let apart = created_at(first)
        .zip(created_at(own))
        .and_then(|(first, own)| own.duration_since(first).ok());
    let one_moment = TWIN_GRACE + Duration::from_millis(file.free_for_ms);
    // Both names from one listing, so another spelling is no other name.
    let named = |object: &GdFile| object.first_name.clone().filter(|had| !had.is_empty());
    let own_name = named(own).unwrap_or_else(|| own.name.clone());
    let had_another_name = named(first).is_some_and(|had| had != own_name);
    apart.is_some_and(|apart| apart <= one_moment) && !had_another_name && !first.tag_is_of_a_move()
}

/// Reads what the objects under one name say about the create of
/// `record`. `named` holds every object in the folder that a listing
/// shows under the name.
fn verdict(record: &TwinRecord, named: &[&GdFile]) -> Verdict {
    if let TwinRecord::LeavingFile(leaving) = record {
        return leaving.verdict(named);
    }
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
    } else if stands_for(record, first, own) && are_of_one_moment(record, first, own) {
        Verdict::IsTheLater {
            own: Box::new((*own).clone()),
            first: Box::new((*first).clone()),
        }
    } else {
        Verdict::Differs
    }
}

/// Whether `error` is one of the cloud or of the way to it, and not an
/// answer that refuses this one request: it passes with time.
fn waits_for_the_cloud(error: &ProviderError) -> bool {
    use vapor_shared::ProviderErrorKind as Kind;
    matches!(
        error.kind,
        Kind::Transient
            | Kind::RateLimited { .. }
            | Kind::Authentication
            | Kind::StoreUnavailable
            | Kind::CloudRootUnavailable
            | Kind::StorageFull
    )
}

/// Keeps the first `error` that refuses one entry, so that the work goes
/// on with the others. An error of the cloud itself ends the work.
fn keep_a_refusal(
    refused: &mut Option<ProviderError>,
    error: ProviderError,
) -> Result<(), ProviderError> {
    if waits_for_the_cloud(&error) {
        return Err(error);
    }
    refused.get_or_insert(error);
    Ok(())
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

/// What became of the entries that came into a folder after a listing
/// showed it empty, and that went to the trash with it.
enum CameIn {
    /// None came in, or each one is in the folder that stays now.
    Moved,
    /// More came in than one pass moves, or a listing is behind a
    /// move: a later pass goes on.
    Later,
    /// One cannot go: the folder that stays holds its name, or one
    /// listing does not show all that came in.
    Stays,
    /// The folder that stays is in the trash or gone, with what this
    /// pass moved into it.
    TheFirstLeft,
}

/// What the finish of a removal found.
enum Finish {
    /// No object of the create is under its name or in the trash there.
    NoObject,
    /// Nothing of the create is in the trash by a removal of this
    /// device, or the object stays there: the removal is done.
    Done,
    /// The object came back out of the trash: the name holds it again.
    PutBack(Box<GdFile>),
    /// The object is not in the trash: it is here, as Drive has it now.
    Live(Box<GdFile>),
    /// A folder is in the trash, and what came into it as it went is
    /// not all in the folder that stays yet: a later poll goes on.
    Later,
}

impl Finish {
    /// The object of the create, when it is not in the trash.
    fn own(&self) -> Option<&GdFile> {
        match self {
            Self::PutBack(own) | Self::Live(own) => Some(own),
            Self::NoObject | Self::Done | Self::Later => None,
        }
    }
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
    key: String,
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
            .any(|made| made.record.id() == Some(id))
    }

    #[cfg(test)]
    pub(super) fn how_many_can_come_late(&self) -> usize {
        let state = self.twin_state();
        state
            .made
            .values()
            .filter(|made| made.can_come_late)
            .count()
    }

    /// The feed starts again after some entries that nobody read. One of them can tell of
    /// an object that came late, so the names are checked again.
    pub(super) fn look_again_at_late_creates(&self) {
        let mut state = self.twin_state();
        for made in (state.made.values_mut()).filter(|made| made.can_come_late) {
            made.can_come_late = false;
            made.due = Some(crate::time::instant());
        }
    }

    /// The feed tells of `file`. When it is the object of a create that had no answer
    /// and whose check found nothing, its name is checked again: the next try can have
    /// made another object under it.
    pub(super) fn note_an_object_that_came_late(&self, file: &GdFile) {
        let mut state = self.twin_state();
        let late =
            (state.made.iter()).find(|(_, made)| made.can_come_late && made.record.made(file));
        let Some((key, record)) = late.map(|(key, made)| (key.clone(), made.record.clone())) else {
            return;
        };
        let key = state.replace(&key, record.with_the_id(&file.id));
        if let Some(made) = state.made.get_mut(&key) {
            made.can_come_late = false;
            made.due = Some(crate::time::instant());
        }
    }

    /// The place that the create of a file by this device gave the
    /// object `id`, as its folder and its name, while the check of
    /// that create is owed. The record notes that the feed gave the
    /// object.
    pub(super) fn place_of_a_create_in_the_feed(&self, id: &str) -> Option<(String, String)> {
        let mut state = self.twin_state();
        let made = state.made.values_mut().find(|made| {
            made.record.is_a_new_file() && made.due.is_some() && made.record.id() == Some(id)
        })?;
        made.in_the_feed = true;
        Some((
            made.record.parent_id().to_string(),
            made.record.name().to_string(),
        ))
    }

    /// Puts the place `name` in the folder `parent_id`, where a create
    /// of this device made the object `id`, into the maps when they
    /// hold no place for the object. It binds no path. A feed entry of
    /// the object under another name or in another folder then finds
    /// where it was, and is a move from there.
    pub(super) fn keep_the_place_of_a_create(&self, id: &str, parent_id: &str, name: &str) {
        let Some(path) = self.path_in(parent_id, name) else {
            return;
        };
        self.path_by_id
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .entry(id.to_string())
            .or_insert(path);
    }

    /// [`Self::keep_the_place_of_a_create`] for the create `key` of a
    /// file, whose object the check found live away from its name,
    /// when the feed has not given the object yet.
    fn keep_the_place_of_a_create_the_feed_did_not_give(&self, key: &str) {
        let place = {
            let state = self.twin_state();
            let Some(made) = state.made.get(key) else {
                return;
            };
            if made.in_the_feed || !made.record.is_a_new_file() {
                return;
            }
            let Some(id) = made.record.id() else {
                return;
            };
            (
                id.to_string(),
                made.record.parent_id().to_string(),
                made.record.name().to_string(),
            )
        };
        self.keep_the_place_of_a_create(&place.0, &place.1, &place.2);
    }

    /// The record of the folder `id`, when this provider made it and
    /// its check is owed: its key, its record, and whether it is
    /// merged.
    fn the_record_of_folder(&self, id: &str) -> Option<(String, TwinRecord, bool)> {
        self.twin_state()
            .made
            .iter()
            .find(|(_, made)| made.record.is_a_folder() && made.record.id() == Some(id))
            .map(|(key, made)| (key.clone(), made.record.clone(), made.merge.is_some()))
    }

    /// The folders of this device whose children go into `folder`: one
    /// that a merge empties into it, and one under its name whose check
    /// is owed while the name stands for `folder`. `above` holds the
    /// folders that join the folder above `folder`, where a folder of
    /// this device inside one of them waits for its own check. Until
    /// those children moved, a listing and a lookup of the path read
    /// them where they are, so a scan does not take them for gone from
    /// the cloud.
    pub(super) fn own_folders_that_join(&self, folder: &GdFile, above: &[String]) -> Vec<String> {
        if folder.mime_type != FOLDER_MIME {
            return Vec::new();
        }
        self.twin_state()
            .made
            .values()
            .filter_map(|made| {
                let TwinRecord::NewFolder(record) = &made.record else {
                    return None;
                };
                let id = record.id.as_deref().filter(|id| *id != folder.id)?;
                let joins = folder.name == record.name
                    && match &made.merge {
                        Some(merge) => merge.into == folder.id,
                        None => folder
                            .parents
                            .iter()
                            .chain(above)
                            .any(|parent| parent == &record.parent_id),
                    };
                joins.then(|| id.to_string())
            })
            .collect()
    }

    /// Whether a create of this provider under `name` in the folder `parent_id` is on
    /// record: one that is on its way, had no answer, or whose check is owed.
    pub(super) fn made_an_object_named(&self, parent_id: &str, name: &str) -> bool {
        (self.twin_state().made.values())
            .any(|made| made.record.parent_id() == parent_id && made.record.name() == name)
    }

    /// Whether a new folder of this provider can still have to join the folder at `path`, or
    /// one above it: another device made that one first. The own folder can be on its way,
    /// or its check is owed. It ends with that check, so a create that Drive can still make
    /// a day later does not count. `id` is the folder that a look found at `path`.
    ///
    /// A folder that this provider made is no such first one: an older record of the name is
    /// of a folder that left. After a start it can be the later one, with files of this
    /// device in the first one: no look of this run saw both.
    pub(super) fn a_new_folder_joins(&self, path: &str, id: Option<&str>) -> bool {
        let made: Vec<(NewFolder, bool)> = (self.twin_state().made.values())
            .filter(|made| !made.can_come_late)
            .filter_map(|made| match &made.record {
                TwinRecord::NewFolder(new) => Some((new.clone(), made.of_an_earlier_run)),
                _ => None,
            })
            .collect();
        let (false, Ok(mut above)) = (made.is_empty(), self.require_root_id()) else {
            return false;
        };
        let ids = (self.id_by_path.lock()).unwrap_or_else(|poisoned| poisoned.into_inner());
        let mut walked = String::new();
        for name in path.split('/') {
            if !walked.is_empty() {
                walked.push('/');
            }
            walked.push_str(name);
            let found = id.filter(|_| walked == path);
            let Some(here) = found.or_else(|| ids.get(&walked).map(String::as_str)) else {
                return false;
            };
            let has_the_name =
                (made.iter()).any(|(new, _)| new.parent_id == above && new.name == name);
            let is_own = (made.iter())
                .any(|(new, earlier_run)| !earlier_run && new.id.as_deref() == Some(here));
            if has_the_name && !is_own {
                return true;
            }
            above = here.to_string();
        }
        false
    }

    /// Refuses a move of the folder `id` at `path` until [`Self::a_new_folder_joins`] ends.
    pub(super) fn has_no_other_half(
        &self,
        path: &RemotePath,
        id: &str,
    ) -> Result<(), ProviderError> {
        if self.a_new_folder_joins(path.as_str(), Some(id)) {
            return Err(ProviderError::transient(format!(
                "two folders can have the name {path}, and the move waits until that is checked"
            )));
        }
        Ok(())
    }

    /// Whether the folder `id` went to the trash as the later one of two, with the folder
    /// `into` as the one that keeps the name. The note on it says so ([`TWIN_PROPERTY`]).
    pub(super) fn left_for(&self, id: &str, into: &str) -> Result<bool, ProviderError> {
        let left = self.read_object(id)?;
        Ok(left.is_some_and(|left| left.trashed && property(&left, TWIN_PROPERTY) == Some(into)))
    }

    /// How long a request that found the folder `path` counts. It is a shorter
    /// time when this provider made a folder on the way, `path` included, whose
    /// check is owed: the name can then stand for a folder that another device
    /// made first, and only a walk from the folder above it reads which one.
    /// `None`, so not at all, when the name stands for that other one already. The
    /// own folder joins it then, and only such a walk reads what is still in the
    /// own one ([`Self::own_folders_that_join`]).
    pub(super) fn trust_of_a_folder(&self, path: &str) -> Option<Duration> {
        let owed: Vec<(String, String, String)> = (self.twin_state().made.values())
            .filter_map(|made| match &made.record {
                TwinRecord::NewFolder(record)
                    if path.split('/').any(|name| name == record.name) =>
                {
                    let id = record.id.clone()?;
                    Some((record.parent_id.clone(), record.name.clone(), id))
                }
                _ => None,
            })
            .collect();
        let mut trust = FOLDER_ID_TRUST;
        if owed.is_empty() {
            return Some(trust);
        }
        let mut above = Some(self.require_root_id().ok()?);
        let ids = (self.id_by_path.lock()).unwrap_or_else(|poisoned| poisoned.into_inner());
        let mut walked = String::new();
        for name in path.split('/') {
            if !walked.is_empty() {
                walked.push('/');
            }
            walked.push_str(name);
            let bound = ids.get(&walked).cloned();
            // With no id for the folder above, the name alone says it.
            for (_, _, own) in owed.iter().filter(|(parent, made, _)| {
                made == name && above.as_ref().is_none_or(|above| above == parent)
            }) {
                if bound.as_ref() != Some(own) {
                    return None;
                }
                trust = NEW_FOLDER_TRUST;
            }
            above = bound;
        }
        Some(trust)
    }

    /// Whether `file` is the object of a create of a file by this
    /// provider whose check is owed, in the folder and under the name
    /// that the create gave it.
    pub(super) fn is_an_unchecked_create(&self, file: &GdFile) -> bool {
        self.twin_state().made.values().any(|made| {
            made.record.is_a_new_file()
                && made.due.is_some()
                && made.record.id() == Some(file.id.as_str())
                && made.record.name() == file.name
                && file.parents.first().map(String::as_str) == Some(made.record.parent_id())
        })
    }

    /// Whether the check of a folder that this provider made is owed.
    pub(super) fn owes_a_folder_check(&self) -> bool {
        self.twin_state()
            .made
            .values()
            .any(|made| made.record.is_a_folder() && made.record.id().is_some())
    }

    /// The child `name` of the folders of this device in `joining`
    /// ([`Self::own_folders_that_join`]), for a lookup that did not
    /// find the name in the folder that they join. Between two, the one
    /// that a name stands for wins.
    pub(super) fn find_child_in(
        &self,
        joining: &[String],
        name: &str,
    ) -> Result<Option<GdFile>, ProviderError> {
        let mut found: Option<GdFile> = None;
        for own_id in joining {
            let Some(child) = self
                .find_child(own_id, name)
                .map_err(a_joining_folder_went_away)?
            else {
                continue;
            };
            found = match found {
                Some(other) if names_the_path_first(&other, &child).is_le() => Some(other),
                _ => Some(child),
            };
        }
        Ok(found)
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
            // The folders above the object can be folders of this
            // provider that are not checked yet either. Their names
            // are settled first, from the top: in the later one of
            // two folders, the other object of this file is in the
            // other folder.
            let mut above = Vec::new();
            let mut folder_id = parent_id.clone();
            for _ in 0..64 {
                let Some(folder) = self.the_record_of_folder(&folder_id) else {
                    break;
                };
                folder_id = folder.1.parent_id().to_string();
                above.push(folder);
            }
            for (_, record, merged) in above.into_iter().rev() {
                if !merged {
                    let failures = self.check_names(
                        record.parent_id(),
                        &[record.name().to_string()],
                        &mut Budget(1),
                        true,
                    )?;
                    if let Some((_, error)) = failures.into_iter().next() {
                        return Err(error);
                    }
                }
                let merged = record
                    .id()
                    .and_then(|id| self.the_record_of_folder(id))
                    .is_some_and(|(_, _, merged)| merged);
                if merged {
                    return tried_again(
                        "a folder above the upload target is the later one of two with one name \
                         and is merged first",
                    );
                }
            }
            // The read, the removal, and the read after it.
            let failures = self.check_names(
                &parent_id,
                std::slice::from_ref(&bound.name),
                &mut Budget(2),
                true,
            )?;
            if let Some((_, error)) = failures.into_iter().next() {
                return Err(error);
            }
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
            return self.resume_root_record(record);
        };
        if parsed.is_out_of_date(crate::time::wall()) {
            return Err(record);
        }
        let mut state = self.twin_state();
        state.last_made_at_ms = state.last_made_at_ms.max(parsed.made_at_ms());
        if let Some(op_id) = parsed.upload() {
            state.note_upload(op_id);
        }
        // The text is kept as it came: the daemon finds its entry by
        // it.
        state.made.entry(record).or_insert_with(|| Made {
            due: Some(crate::time::instant()),
            of_an_earlier_run: true,
            ..Made::new(parsed)
        });
        Ok(())
    }

    /// Owes the check of a create that the daemon tells of from its
    /// own record: the upload `op_id` was to make a file with the
    /// content `md5` at `path`, and no run stored what became of it.
    /// `parent_id` is the folder of the path when this provider knows
    /// it; a poll reads it when not. An upload that this run knows has
    /// its record already, or sent no create: nothing is owed for it.
    pub(super) fn owe_the_check_of_a_told_create(
        &self,
        root_id: &str,
        parent_id: Option<String>,
        path: &RemotePath,
        md5: &str,
        op_id: &str,
    ) {
        let Some(name) = path.file_name() else {
            return;
        };
        if md5.is_empty() || op_id.is_empty() {
            return;
        }
        let mut state = self.twin_state();
        if !state.note_upload(op_id) {
            return;
        }
        let record = TwinRecord::NewFile(NewFile {
            root_id: root_id.to_string(),
            parent_id: parent_id.unwrap_or_default(),
            name: name.to_string(),
            md5: md5.to_string(),
            op_id: op_id.to_string(),
            made_at_ms: state.next_made_at_ms(),
            free_for_ms: 0,
            id: None,
            told_at: Some(path.as_str().to_string()),
        });
        let key = text_of(&record);
        let due = crate::time::instant() + state.wait();
        state.changes.push(FollowUpChange::Started(key.clone()));
        state.made.insert(
            key,
            Made {
                due: Some(due),
                ..Made::new(record)
            },
        );
    }

    /// Reads the folder of each create that the daemon told of when
    /// this provider did not know that folder. The id is in memory
    /// after most lookups of the path, and costs no request then.
    fn place_the_told_creates(&self, budget: &mut Budget) {
        let now = crate::time::instant();
        let waiting: Vec<(String, TwinRecord)> = self
            .twin_state()
            .made
            .iter()
            .filter(|(_, made)| {
                made.record.parent_id().is_empty() && made.due.is_some_and(|due| due <= now)
            })
            .map(|(key, made)| (key.clone(), made.record.clone()))
            .collect();
        for (key, record) in waiting {
            let folder = record
                .told_at()
                .and_then(|path| RemotePath::new(path).ok())
                .and_then(|path| path.parent());
            let folder_id = match folder {
                Some(folder) if !folder.is_root() => {
                    let known = self.trusted_folder_id(folder.as_str());
                    if known.is_none() && !budget.spend() {
                        return;
                    }
                    match known.map_or_else(
                        || {
                            self.resolve_folder_id(&folder, WalkFrom::Confirmed(FOLDER_ID_TRUST))
                                .map(|resolved| resolved.map(|(id, _)| id))
                        },
                        |id| Ok(Some(id)),
                    ) {
                        Ok(folder_id) => folder_id,
                        Err(error) => {
                            self.a_twin_check_failed(std::slice::from_ref(&key), &error);
                            continue;
                        }
                    }
                }
                Some(_) => Some(record.root_id().to_string()),
                None => None,
            };
            let mut state = self.twin_state();
            match folder_id {
                Some(folder_id) => {
                    state.replace(&key, record.moved_into(&folder_id));
                }
                // No folder is at the path, so no object of the create
                // is under the path either.
                None => state.end(&key),
            }
        }
    }

    /// The changes that the work here asks the engine for: a walk of
    /// the folder that holds each path whose object is another one
    /// now. The change names that folder, because the path can name
    /// a file.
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
            state.looks.clear();
            return vec![bare_change(
                RemotePath::root(),
                RemoteChangeKind::FolderMoved,
                now,
                "",
            )];
        }
        let folders: BTreeSet<String> = std::mem::take(&mut state.walks)
            .into_iter()
            .map(|path| {
                path.rsplit_once('/')
                    .map_or(String::new(), |(folder, _)| folder.to_string())
            })
            .collect();
        let looks = std::mem::take(&mut state.looks);
        let looks = looks
            .into_iter()
            .filter_map(|look| RemotePath::new(look).ok());
        // The walk of a folder covers every folder under it.
        folders
            .iter()
            .filter(|folder| {
                !folders.iter().any(|above| {
                    above != *folder
                        && (above.is_empty() || folder.starts_with(&format!("{above}/")))
                })
            })
            .filter_map(|folder| {
                if folder.is_empty() {
                    Some(RemotePath::root())
                } else {
                    RemotePath::new(folder.clone()).ok()
                }
            })
            .chain(looks)
            .map(|folder| bare_change(folder, RemoteChangeKind::FolderMoved, now, ""))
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
            .get(&object.id)
            .cloned();
        self.forget_file(&object.id);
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
    pub(super) fn path_in(&self, parent_id: &str, name: &str) -> Option<String> {
        if self.require_root_id().ok().as_deref() == Some(parent_id) {
            return Some(name.to_string());
        }
        self.place_of(parent_id)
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
            .get(own_id)
            .cloned();
        self.forget_file(own_id);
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

    /// Binds the path of `name` in the folder `parent_id` to the object
    /// that `shown`, a read of the name, shows first, as a lookup does,
    /// when the maps bind the path to no object. The echo of a create
    /// leaves the path to this read. `own`, the object of the create,
    /// keeps no place there when it is not that object. A path that is
    /// bound to an object that the read does not show gets no trust: that
    /// object left the name, and the feed did not tell of it yet.
    fn bind_a_free_name(&self, parent_id: &str, name: &str, shown: &[GdFile], own: Option<&str>) {
        let Some(first) = shown
            .iter()
            .min_by(|left, right| names_the_path_first(left, right))
        else {
            return;
        };
        let Some(path) = self.path_in(parent_id, name) else {
            return;
        };
        let bound = self
            .id_by_path
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get(&path)
            .cloned();
        if let Some(bound) = bound {
            if !shown.iter().any(|file| file.id == bound) {
                self.distrust_folders_at(&path);
            }
            return;
        }
        self.cache_mapping(&path, &first.id);
        if let Some(own) = own.filter(|own| *own != first.id) {
            let mut path_by_id = self
                .path_by_id
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if path_by_id.get(own).is_some_and(|place| *place == path) {
                path_by_id.remove(own);
            }
        }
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
            crate::time::wall()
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
    /// the trash, or `None` when one page does not hold them all.
    fn list_name_in_the_trash(
        &self,
        parent_id: &str,
        name: &str,
    ) -> Result<Option<Vec<GdFile>>, ProviderError> {
        let query = format!(
            "'{}' in parents and name = '{}' and trashed = true",
            escape_query(parent_id),
            escape_query(name)
        );
        Ok(self
            .list_whole(&query, DUPLICATE_NAME_PAGE)?
            .map(|files| files.into_iter().filter(|file| file.name == name).collect()))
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
            "{API_BASE}/files?q={}&fields=nextPageToken,files({FILE_FIELDS},originalFilename,ownedByMe,shared)&pageSize={page_size}",
            oauth::url_encode(query)
        );
        let list: GdFileList = self.api_json("GET", url, None)?;
        Ok(list.next_page_token.is_none().then_some(list.files))
    }

    /// The object `id` as Drive has it now, or `None` when it is gone.
    pub(super) fn read_object(&self, id: &str) -> Result<Option<GdFile>, ProviderError> {
        match self.api_json(
            "GET",
            format!("{API_BASE}/files/{id}?fields={FILE_FIELDS}"),
            None,
        ) {
            Ok(object) => Ok(Some(object)),
            Err(error) if error.kind == vapor_shared::ProviderErrorKind::NotFound => Ok(None),
            Err(error) => Err(error),
        }
    }

    /// The path of the folder `folder_id` under the cloud root, read
    /// from the folder up: `None` when the folder, or a folder on the
    /// way, is in the trash, is gone, has a name that no sync path can
    /// carry, or is not under the cloud root. Drive reads a folder in
    /// a folder that is in the trash as not in the trash, so each
    /// folder on the way is read.
    pub(super) fn path_of_folder(&self, folder_id: &str) -> Result<Option<String>, ProviderError> {
        self.path_under(folder_id, &self.require_root_id()?)
    }

    /// [`Self::path_of_folder`] with the folder `top` in the place of the
    /// cloud root.
    pub(super) fn path_under(
        &self,
        folder_id: &str,
        top: &str,
    ) -> Result<Option<String>, ProviderError> {
        let mut names = Vec::new();
        let mut current = folder_id.to_string();
        for _ in 0..64 {
            if current == top {
                if names.is_empty() {
                    return Ok(None);
                }
                names.reverse();
                return Ok(Some(names.join("/")));
            }
            let folder: GdFile = match self.api_json(
                "GET",
                format!("{API_BASE}/files/{current}?fields=id,name,mimeType,parents,trashed"),
                None,
            ) {
                Ok(folder) => folder,
                Err(error) if error.kind == vapor_shared::ProviderErrorKind::NotFound => {
                    return Ok(None);
                }
                Err(error) => return Err(error),
            };
            if folder.trashed
                || folder.mime_type != FOLDER_MIME
                || !super::is_a_path_segment(&folder.name)
            {
                return Ok(None);
            }
            let Some(above) = folder.parents.first() else {
                return Ok(None);
            };
            names.push(folder.name);
            current = above.clone();
        }
        Ok(None)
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
        self.place_the_told_creates(&mut budget);
        self.settle_root_twins(&mut budget);
        // While a folder is merged, the merges keep half of the poll:
        // a merge refuses writes under its folder for as long as it
        // runs, and a burst of new files must not starve it.
        let kept_for_merges = if self
            .twin_state()
            .made
            .values()
            .any(|made| made.merge.is_some())
        {
            TWIN_REQUESTS_PER_POLL / 2
        } else {
            0
        };
        // What this device made comes first: a merge or an upload can wait for it.
        self.end_the_old_checks(&root_id);
        let of_this_device = self.twin_checks_due(false);
        let leaving = self.twin_checks_due(true);
        let files_that_leave =
            |due: &BTreeMap<String, Vec<String>>| due.values().map(Vec::len).sum::<usize>();
        let leaving_before = files_that_leave(&leaving);
        for (parent_id, names) in of_this_device.into_iter().chain(leaving) {
            if budget.0 <= kept_for_merges {
                break;
            }
            match self.check_names(&parent_id, &names, &mut budget, false) {
                Ok(failures) => {
                    for (key, error) in failures {
                        self.a_twin_check_failed(&[key], &error);
                    }
                }
                Err(error) => {
                    let keys: Vec<String> = names
                        .iter()
                        .flat_map(|name| self.twin_state().at(&parent_id, name))
                        .map(|(key, _)| key)
                        .collect();
                    self.a_twin_check_failed(&keys, &error);
                }
            }
        }
        // One turn in a poll for each folder that is merged, the
        // innermost first: a merge waits while a folder in it is
        // merged, and spends nothing.
        let mut worked: BTreeSet<String> = BTreeSet::new();
        while budget.0 > 0 {
            let next = {
                let state = self.twin_state();
                state
                    .made
                    .iter()
                    .filter(|(key, made)| made.merge.is_some() && !worked.contains(*key))
                    .find(|(_, made)| {
                        let own = made.record.id();
                        !state.made.values().any(|inner| {
                            inner.merge.is_some()
                                && own.is_some_and(|own| inner.record.parent_id() == own)
                        })
                    })
                    .map(|(key, _)| key.clone())
            };
            let Some(key) = next else { break };
            if let Err(error) = self.merge_step(&key, &mut budget) {
                self.a_twin_check_failed(std::slice::from_ref(&key), &error);
            }
            worked.insert(key);
        }
        // The files of one large folder can need many polls, and one listing after the
        // last of them says what became of all. A file that Drive gives no answer about
        // holds nothing up.
        let leaving_after = files_that_leave(&self.twin_checks_due(true));
        let goes_on = leaving_after > 0 && leaving_after < leaving_before;
        self.twin_state().more_work_waits = budget.0 == 0 || goes_on;
    }

    /// Ends the records of another cloud root, and those that are too old to be worth a
    /// check. One time in a poll, before the checks: a record that a check of this poll
    /// leaves waits for the next one.
    fn end_the_old_checks(&self, root_id: &str) {
        let wall = crate::time::wall();
        let mut state = self.twin_state();
        let ended: Vec<String> = state
            .made
            .iter()
            .filter(|(_, made)| {
                let is_late =
                    made.can_come_late && made.record.is_older_than(LATE_WRITE_WITHIN, wall);
                let is_over = made.record.root_id() != root_id
                    || made.record.is_older_than(REPLACED_CHECK_MAX_AGE, wall);
                is_late || (made.due.is_some() && is_over)
            })
            .map(|(key, _)| key.clone())
            .collect();
        for key in ended {
            state.end(&key);
        }
    }

    /// The names whose check is due, by their folder. `leaving` is for the files that only
    /// leave a name ([`LeavingFile`]), and the others are the creates of this device.
    fn twin_checks_due(&self, leaving: bool) -> BTreeMap<String, Vec<String>> {
        let now = crate::time::instant();
        let state = self.twin_state();
        let mut due: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
        for made in state.made.values() {
            if made.merge.is_none()
                && matches!(made.record, TwinRecord::LeavingFile(_)) == leaving
                && made.due.is_some_and(|due| due <= now)
                // A create that the daemon told of, whose folder is
                // not read yet.
                && !made.record.parent_id().is_empty()
                && !state.waits_for_its_folder(made)
            {
                due.entry(made.record.parent_id().to_string())
                    .or_default()
                    .insert(made.record.name().to_string());
            }
        }
        due.into_iter()
            .map(|(parent, names)| (parent, names.into_iter().collect()))
            .collect()
    }

    /// Counts a failed request against the checks of the records
    /// `keys`. A cloud that cannot be reached spends no try, as for
    /// the check of a replaced version. A check that fails too many
    /// times ends, and an object of it that this device put in the
    /// trash is taken back out first.
    fn a_twin_check_failed(&self, keys: &[String], error: &ProviderError) {
        logging::debug(
            "Could not check a name that this device made in Google Drive; trying again",
            &[("error", error.message.clone())],
        );
        if waits_for_the_cloud(error) {
            return;
        }
        for key in keys {
            let (record, is_the_last) = {
                let mut state = self.twin_state();
                let Some(made) = state.made.get_mut(key) else {
                    continue;
                };
                made.attempts += 1;
                (made.record.clone(), made.attempts >= REPLACED_WORK_ATTEMPTS)
            };
            let is_leaving = matches!(record, TwinRecord::LeavingFile(_));
            // Drive keeps such a file as it is, as it does with one of somebody else, and
            // more tries change nothing.
            let is_refused = is_leaving && error.kind == vapor_shared::ProviderErrorKind::Permanent;
            if !is_the_last && !is_refused {
                continue;
            }
            if let Some(id) = record.id()
                && let Err(back) = self.put_back_if_it_left(id)
            {
                // The record is what brings the file back, so it stays for another try.
                if !is_the_last {
                    continue;
                }
                logging::warning(
                    "An object that this device put in the trash of Google Drive as the later one of two may still be there; take it back out of the trash by hand",
                    &[("name", record.name().to_string()), ("error", back.message)],
                );
            }
            let fields = [
                ("name", record.name().to_string()),
                ("error", error.message.clone()),
            ];
            let was_a_join =
                (record.id()).is_some_and(|id| self.twin_state().joined.contains_key(id));
            if was_a_join {
                logging::warning(
                    "The join of two folders of one name in Google Drive ended early: Google Drive refused a request too many times. What it moved can be in the trash of Google Drive",
                    &fields,
                );
            } else {
                logging::info(
                    "Ended the check of a name that this device made in Google Drive: it failed too many times",
                    &fields,
                );
            }
            {
                let mut state = self.twin_state();
                state.end(key);
                if let (true, Some(id)) = (is_leaving, record.id()) {
                    state.refused.insert(id.to_string(), crate::time::wall());
                }
            }
            if is_leaving {
                let ended = BTreeSet::from([key.clone()]);
                self.tell_of_what_stays(record.parent_id(), &ended);
            }
        }
    }

    /// Reads `names` in the folder `parent_id` and acts on what the
    /// read says about the create of each record there. The answer
    /// holds the records whose own request failed; `Err` is a read of
    /// the folder that failed.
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
    ) -> Result<Vec<(String, ProviderError)>, ProviderError> {
        // The read says nothing of a create that ended after it: its record waits for the
        // next poll.
        let before_the_read: BTreeSet<String> = {
            let state = self.twin_state();
            let due = state.made.iter().filter(|(_, made)| made.due.is_some());
            due.map(|(key, _)| key.clone()).collect()
        };
        // In a folder that one page does not hold each name is a request, and each can need
        // one more to take its object out. So the reads take half of what is left, and a
        // folder with many names goes on at each poll.
        let mut reading = Budget(budget.0.div_ceil(2));
        budget.0 -= reading.0;
        let read = self.read_names(parent_id, names, &mut reading);
        budget.0 += reading.0;
        let read = read?;
        let mut left: Vec<Left> = Vec::new();
        let mut failures = Vec::new();
        for (name, named) in read {
            // The records of the name whose create has an outcome. A
            // merge is not checked here.
            let records: Vec<(String, TwinRecord)> = {
                let state = self.twin_state();
                state
                    .at(parent_id, &name)
                    .into_iter()
                    .filter(|(key, _)| {
                        before_the_read.contains(key)
                            && state
                                .made
                                .get(key)
                                .is_some_and(|made| made.merge.is_none() && made.due.is_some())
                    })
                    .collect()
            };
            // What a listing shows under the name: no Google Doc,
            // which has no bytes and is no sync entry. As many objects
            // of one name as a page holds say nothing of the order,
            // and each record is then finished by its own object.
            let shown: Option<Vec<GdFile>> = match named {
                Named::Read(named) => Some(
                    named
                        .into_iter()
                        .filter(|object| !is_google_native_non_folder(&object.mime_type))
                        .collect(),
                ),
                Named::TooMany => None,
                Named::NotRead => continue,
            };
            // An object of an earlier record came back out of the
            // trash: the read is out of date for the records after it,
            // and they are checked at a later poll.
            let mut came_back = false;
            // The trash under the name, read one time for every create
            // of the name that the daemon told of.
            let mut in_the_trash: Option<Result<Option<Vec<GdFile>>, ProviderError>> = None;
            for (key, record) in records {
                if came_back {
                    break;
                }
                let verdict = match &shown {
                    Some(shown) => verdict(&record, &shown.iter().collect::<Vec<_>>()),
                    None => Verdict::Gone,
                };
                if before_its_time && !matches!(verdict, Verdict::IsTheLater { .. }) {
                    continue;
                }
                match verdict {
                    Verdict::KeepsTheName | Verdict::Differs => {
                        if let Some(shown) = &shown {
                            self.bind_a_free_name(parent_id, &name, shown, record.id());
                        }
                        let own = shown.iter().flatten().find(|own| record.is_the_object(own));
                        if !self.goes_on_with_its_join(&key, &record, own) {
                            self.twin_state().end(&key);
                        }
                    }
                    Verdict::Gone => {
                        // Not under the name. A removal that did not
                        // come to its end can have put it in the
                        // trash: the answer of the request did not
                        // come, the read after it failed, or the
                        // daemon stopped.
                        let finished = if record.told_at().is_some() && record.id().is_none() {
                            // The daemon told of this create from its
                            // own record. The upload of that record
                            // can have made no object, and one upload
                            // record can hold many such tries: one
                            // read of the trash under the name answers
                            // for all of them. A stop between a removal
                            // and the tick that stores the id of its
                            // object leaves this record too, with the
                            // object in the trash.
                            if in_the_trash.is_none() {
                                if !budget.spend() {
                                    continue;
                                }
                                in_the_trash = Some(self.list_name_in_the_trash(parent_id, &name));
                            }
                            match in_the_trash.as_ref() {
                                Some(Ok(found)) => Self::left_in_the_trash(
                                    &record,
                                    found.as_deref(),
                                )
                                .and_then(|gone| match gone {
                                    Some(gone) => self.finish_the_removal_of(&record, gone, None),
                                    None => Ok(Finish::NoObject),
                                }),
                                Some(Err(error)) => Err(error.clone()),
                                None => continue,
                            }
                        } else {
                            if !budget.spend() {
                                continue;
                            }
                            self.finish_a_removal(&record, None)
                        };
                        match finished {
                            // The record stays: the next poll goes on.
                            Ok(Finish::Later) => {}
                            Ok(finish) => {
                                came_back = matches!(finish, Finish::PutBack(_));
                                if matches!(finish, Finish::Live(_)) {
                                    self.keep_the_place_of_a_create_the_feed_did_not_give(&key);
                                }
                                if !self.goes_on_with_its_join(&key, &record, finish.own()) {
                                    self.twin_state().end_after(&key, &finish);
                                }
                            }
                            Err(error) => failures.push((key, error)),
                        }
                    }
                    Verdict::IsTheLater { .. }
                        if self.twin_state().leaves_alone.is_some_and(|which| {
                            let all = which == crate::TwinsLeftAlone::All;
                            matches!(&record, TwinRecord::LeavingFile(file) if all || file.chosen)
                        }) =>
                    {
                        self.twin_state().end(&key);
                    }
                    Verdict::IsTheLater { own, first } => {
                        // The record holds the id of its object from
                        // now on, so a removal that a stop cuts is
                        // finished by it.
                        let key = {
                            let mut state = self.twin_state();
                            let known = record.with_the_id(&own.id);
                            state.replace(&key, known)
                        };
                        if record.is_a_folder() {
                            let path = self.path_in(parent_id, &name);
                            // A join that a stop cut goes on with its own
                            // first folder: a third one can have the name.
                            let into = property(&own, JOINS_PROPERTY).unwrap_or(&first.id);
                            if let Some(made) = self.twin_state().made.get_mut(&key) {
                                made.merge = Some(Merge::into(into, path));
                            }
                            continue;
                        }
                        if !budget.spend() {
                            continue;
                        }
                        match self.take_out(&own, &first) {
                            Ok(TakenOut::Yes) => left.push(Left {
                                key,
                                own: *own,
                                first: *first,
                            }),
                            Ok(TakenOut::No) => self.twin_state().end(&key),
                            Ok(TakenOut::Busy) => {}
                            Err(error) => failures.push((key, error)),
                        }
                    }
                }
            }
        }
        // The read after a removal is owed, whatever else failed.
        failures.extend(self.confirm_taken_out(parent_id, None, left).0);
        self.tell_of_what_stays(parent_id, &before_the_read);
        Ok(failures)
    }

    /// Asks for a look at the folder `parent_id` when a file that was to leave its name
    /// there stays, and nobody works on that any more: the engine counts with one object
    /// of the name. `before` are the keys of the records of before the work.
    fn tell_of_what_stays(&self, parent_id: &str, before: &BTreeSet<String>) {
        let stays = {
            let state = self.twin_state();
            (before.iter())
                .filter(|key| !state.made.contains_key(*key))
                .filter_map(|key| serde_json::from_str(key).ok())
                .any(|record| match record {
                    TwinRecord::LeavingFile(leaving) => {
                        leaving.parent_id == parent_id && !state.left.contains(&leaving.id)
                    }
                    _ => false,
                })
        };
        if stays {
            self.look_at_the_names_of(parent_id);
        }
    }

    /// Asks the engine for one listing of the folder `folder_id`. It walks nothing under
    /// it: the file that stays has the path already.
    fn look_at_the_names_of(&self, folder_id: &str) {
        if let Some(look) = self.path_in(folder_id, NAME_OF_NOTHING) {
            self.twin_state().looks.insert(look);
        }
    }

    /// Whether `own`, the folder of the create of `record`, was in the
    /// middle of a join when its state was lost: it carries the note of one
    /// ([`JOINS_PROPERTY`]). The join goes on then. Its next pass reads both
    /// folders, and brings back what moved when the first one is away.
    fn goes_on_with_its_join(&self, key: &str, record: &TwinRecord, own: Option<&GdFile>) -> bool {
        let own = own.filter(|_| record.is_a_folder());
        let Some((own, into)) = own.and_then(|own| Some((own, property(own, JOINS_PROPERTY)?)))
        else {
            return false;
        };
        let place = record.place();
        let path = self.path_in(&place.0, &place.1);
        let mut state = self.twin_state();
        let key = state.replace(key, record.with_the_id(&own.id));
        let Some(made) = state.made.get_mut(&key) else {
            return false;
        };
        made.merge.get_or_insert(Merge::into(into, path));
        made.due.get_or_insert_with(crate::time::instant);
        true
    }

    /// Finishes a removal of the object of the create of `record` that
    /// did not come to its end. The object is found by its id, or by
    /// the tag of the create in the trash when the record has none.
    /// When it is in the trash with the mark of a later twin, this
    /// device put it there: it stays when it went as the create left
    /// it and the object that the mark names still has the name, and
    /// it comes back out of the trash in every other case. A folder
    /// that stays there gives what came into it as it went to the
    /// folder that the mark names ([`Self::move_what_came_in`]). An
    /// object that left in another way (a person removed it, renamed
    /// it, or moved it) is left alone.
    ///
    /// `into` is the folder that the folder of the object is merged
    /// into: the other object can have the name there.
    fn finish_a_removal(
        &self,
        record: &TwinRecord,
        into: Option<&str>,
    ) -> Result<Finish, ProviderError> {
        let gone = match record.id() {
            Some(id) => self.read_object(id)?,
            None => {
                let place = record.place();
                let found = self.list_name_in_the_trash(&place.0, &place.1)?;
                Self::left_in_the_trash(record, found.as_deref())?
            }
        };
        match gone {
            Some(gone) => self.finish_the_removal_of(record, gone, into),
            None => Ok(Finish::NoObject),
        }
    }

    /// The object of the create of `record` in `found`, a read of the
    /// trash under its name: the one that this device put there as the
    /// later one of two. A record with no id finds its object by the
    /// tag of the create. `found` is `None` when the trash holds more
    /// objects of the name than one page.
    fn left_in_the_trash(
        record: &TwinRecord,
        found: Option<&[GdFile]>,
    ) -> Result<Option<GdFile>, ProviderError> {
        let Some(found) = found else {
            return Err(ProviderError::permanent(
                "more objects of that name are in the trash than one page holds",
            ));
        };
        Ok(found
            .iter()
            .find(|object| record.made(object) && property(object, TWIN_PROPERTY).is_some())
            .cloned())
    }

    /// The second half of [`Self::finish_a_removal`], for `gone`, the
    /// object of the create of `record` as Drive has it now.
    fn finish_the_removal_of(
        &self,
        record: &TwinRecord,
        gone: GdFile,
        into: Option<&str>,
    ) -> Result<Finish, ProviderError> {
        let place = record.place();
        if !gone.trashed {
            return Ok(Finish::Live(Box::new(gone)));
        }
        if property(&gone, TWIN_PROPERTY).is_none() {
            return Ok(Finish::Done);
        }
        // It went with other bytes, another name, or another folder
        // than the create left it with: it was never compared.
        let as_left = record.is_the_object(&gone)
            && gone.name == place.1
            && gone.parents.first() == Some(&place.0);
        if !as_left {
            self.put_back(&gone.id)?;
            return Ok(Finish::PutBack(Box::new(gone)));
        }
        let first_id = property(&gone, TWIN_PROPERTY)
            .unwrap_or_default()
            .to_string();
        let first = self.read_object(&first_id)?.filter(|first| {
            !first.trashed
                && record.went_for(first)
                && first.name == place.1
                && first
                    .parents
                    .iter()
                    .any(|parent| parent == &place.0 || Some(parent.as_str()) == into)
        });
        let stays = match (&first, record) {
            // What the other object holds by now is not asked: the own
            // one was compared before it went.
            (Some(first), TwinRecord::NewFile(_) | TwinRecord::LeavingFile(_)) => {
                first.mime_type != FOLDER_MIME && !is_google_native_non_folder(&first.mime_type)
            }
            // A folder went only when a listing showed it empty. What
            // came into it after that listing went to the trash with it.
            (Some(first), TwinRecord::NewFolder(_)) if first.mime_type == FOLDER_MIME => {
                let came_in = self.came_into(&gone.id)?;
                match self.move_what_came_in(&gone.id, &first.id, came_in)? {
                    CameIn::Moved => true,
                    CameIn::Later => return Ok(Finish::Later),
                    CameIn::Stays | CameIn::TheFirstLeft => false,
                }
            }
            (Some(_), TwinRecord::NewFolder(_)) | (None, _) => false,
        };
        if !stays {
            self.put_back(&gone.id)?;
            return Ok(Finish::PutBack(Box::new(gone)));
        }
        self.twin_state().note_left(&gone.id);
        let path = self.the_name_is_the_other_object(
            &place.0,
            &place.1,
            &gone.id,
            &first_id,
            record.is_a_folder(),
        );
        match record {
            TwinRecord::LeavingFile(leaving) => {
                self.tell_of_a_trashed_twin(leaving, &place.0, path);
            }
            _ => self.ask_for_a_walk(path, &gone),
        }
        Ok(Finish::Done)
    }

    /// The file of `leaving` left its name in the folder `folder_id` for good. The log
    /// and the engine hear of it, and the engine lists the folder again. `path` is what
    /// the maps say of the name.
    fn tell_of_a_trashed_twin(&self, leaving: &LeavingFile, folder_id: &str, path: Option<String>) {
        logging::info(
            "Google Drive had more than one file of one name; one of them went to the trash of Google Drive",
            &[("file", path.clone().unwrap_or_else(|| leaving.name.clone()))],
        );
        self.twin_state().trashed.push(Trashed {
            folder_id: folder_id.to_string(),
            name: leaving.name.clone(),
            path,
            chosen: leaving.chosen,
        });
        self.look_at_the_names_of(folder_id);
    }

    /// The files of [`TwinState::trashed`] whose path is known. The others stay for a
    /// later call: no request goes out here.
    pub(super) fn take_trashed(&self) -> Vec<crate::TrashedTwin> {
        let trashed = std::mem::take(&mut self.twin_state().trashed);
        let mut told = Vec::new();
        for file in trashed {
            let path = (file.path.clone()).or_else(|| self.path_in(&file.folder_id, &file.name));
            match path.map(RemotePath::new) {
                Some(Ok(path)) => told.push(crate::TrashedTwin {
                    path,
                    chosen: file.chosen,
                }),
                // No sync path can carry such a name.
                Some(Err(_)) => {}
                None => self.twin_state().trashed.push(file),
            }
        }
        told
    }

    /// Reads the folder `folder_id` again after objects went to the
    /// trash whose other objects are in it. An object comes back when
    /// its other one does not have the name any more: it is gone, in
    /// the trash, under another name, or in another folder. The name
    /// would stand for nothing, and that would read as a deletion.
    /// For a folder that is merged, `still_at` is the folder that
    /// stays and its path: when it left that path, every object comes
    /// back.
    ///
    /// An other object that has the name and holds other bytes by now
    /// changes nothing for a create of this device
    /// ([`TwinRecord::went_for`]). The own object was compared: it held the same
    /// bytes as the other one, and those are the bytes that the newer
    /// write replaced. With one object that version is gone in the
    /// same way, and here the trash of Drive keeps it.
    ///
    /// The answer holds the objects that stay in the trash, and the
    /// records whose request failed. A record whose read or way back
    /// failed stays, and the next poll finishes its removal
    /// ([`Self::finish_a_removal`]).
    fn read_after_taking_out(
        &self,
        folder_id: &str,
        still_at: Option<(&str, &str)>,
        left: Vec<Left>,
    ) -> (Vec<Left>, Vec<(String, ProviderError)>, Option<bool>) {
        if left.is_empty() {
            return (left, Vec::new(), None);
        }
        let names: Vec<String> = left.iter().map(|one| one.own.name.clone()).collect();
        // This read is owed: the budget of the poll does not stop it.
        let read = self
            .read_names(folder_id, &names, &mut Budget(names.len() + 1))
            .and_then(|read| match still_at {
                Some((into, path)) => {
                    Ok((read, self.path_of_folder(into)?.as_deref() == Some(path)))
                }
                None => Ok((read, true)),
            });
        let (read, into_holds) = match read {
            Ok(read) => read,
            Err(error) => {
                let failures = left
                    .into_iter()
                    .map(|one| (one.key, error.clone()))
                    .collect();
                return (Vec::new(), failures, None);
            }
        };
        let mut stay = Vec::new();
        let mut failures = Vec::new();
        for one in left {
            let record = (self.twin_state().made.get(&one.key)).map(|made| made.record.clone());
            let is_the_first = |object: &GdFile| {
                object.id == one.first.id
                    && record.as_ref().is_none_or(|record| record.went_for(object))
            };
            let still_there = into_holds
                && matches!(
                    read.get(&one.own.name),
                    Some(Named::Read(named)) if named.iter().any(is_the_first)
                );
            if still_there {
                stay.push(one);
                continue;
            }
            match self.put_back(&one.own.id) {
                Ok(()) => self.twin_state().end(&one.key),
                Err(error) => failures.push((one.key, error)),
            }
        }
        (stay, failures, still_at.map(|_| into_holds))
    }

    /// The read after objects went to the trash as the later one of
    /// two in the folder `folder_id`, and the end of their checks. The
    /// answer holds the records whose request failed, and, for a
    /// folder that is merged, whether the folder that stays was read
    /// at its path (`None` when nothing was read).
    fn confirm_taken_out(
        &self,
        folder_id: &str,
        still_at: Option<(&str, &str)>,
        left: Vec<Left>,
    ) -> (Vec<(String, ProviderError)>, Option<bool>) {
        let (stay, failures, into_holds) = self.read_after_taking_out(folder_id, still_at, left);
        for one in stay {
            // The name stands for the other object, in the folder that
            // holds it: for a folder that is merged, the folder that
            // stays, whose path the maps hold.
            let path = self.the_name_is_the_other_object(
                folder_id,
                &one.own.name,
                &one.own.id,
                &one.first.id,
                false,
            );
            let record = (self.twin_state().made.get(&one.key)).map(|made| made.record.clone());
            if let Some(TwinRecord::LeavingFile(leaving)) = &record {
                self.tell_of_a_trashed_twin(leaving, folder_id, path);
            } else {
                logging::info(
                    "Two devices made one new file in Google Drive at the same moment, with the same content; the later object went to the trash of Google Drive",
                    &[("file", path.clone().unwrap_or_else(|| one.own.name.clone()))],
                );
                self.ask_for_a_walk(path, &one.own);
            }
            self.twin_state().end(&one.key);
        }
        (failures, into_holds)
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
            let gone = match self.api_json::<GdFile>(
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
            // From now on an upload that a lookup sent to it is
            // refused, until it comes back.
            self.twin_state().note_left(&own.id);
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

    /// Takes the object `id` back out of the trash, and its mark off,
    /// in one request.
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
                    &[],
                );
            }
            // Gone for good: nothing is left to put back.
            Err(error) if error.kind == vapor_shared::ProviderErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
        self.twin_state().forget_left(id);
        Ok(())
    }

    /// Takes the object `id` back out of the trash when this device
    /// put it there as the later one of two (it carries the mark).
    fn put_back_if_it_left(&self, id: &str) -> Result<(), ProviderError> {
        match self.read_object(id)? {
            Some(object) if object.trashed && property(&object, TWIN_PROPERTY).is_some() => {
                self.put_back(id)
            }
            _ => Ok(()),
        }
    }

    /// Works on the merge of the folder of the create of the record
    /// `key` into the folder that Drive made first under its name, for
    /// as long as the budget of the poll lasts.
    fn merge_step(&self, key: &str, budget: &mut Budget) -> Result<Step, ProviderError> {
        let Some((record, merge)) = self
            .twin_state()
            .made
            .get(key)
            .and_then(|made| Some((made.record.clone(), made.merge.clone()?)))
        else {
            return Ok(Step::Ended);
        };
        let Some(own_id) = record.id().map(str::to_string) else {
            return Ok(Step::Ended);
        };
        let place = record.place();
        let into_id = merge.into;
        let mut blocked = merge.blocked;
        // No new upload of this device goes into the folder from here
        // on: a session that asks for it is refused and tried again,
        // and a lookup of the path finds the folder that stays.
        self.twin_state().leaving.insert(own_id.clone());
        // An upload that is on its way into the folder lands there
        // first, and the merge moves its file with the others.
        if self.twin_state().creates_in.contains_key(&own_id) {
            return Ok(Step::Later);
        }
        if !budget.spend() {
            return Ok(Step::Later);
        }
        // The own folder as it is now.
        let Some(own) = self.read_object(&own_id)? else {
            self.twin_state().end(key);
            return Ok(Step::Ended);
        };
        if property(&own, JOINS_PROPERTY) == Some(into_id.as_str()) {
            let mut state = self.twin_state();
            state.joined.entry(own_id.clone()).or_default();
        }
        let ours_in_the_trash = own.trashed && property(&own, TWIN_PROPERTY).is_some();
        if own.trashed && !ours_in_the_trash {
            // A person removed it: its removal is theirs to sync.
            self.the_merge_is_off(key, &place, merge.path.as_deref());
            return Ok(Step::Ended);
        }
        // The folder that stays, at its path: read again in each pass.
        // A person can have removed it, renamed it, or moved it.
        let into_path = self.path_of_folder(&into_id)?;
        let has_the_name = |path: &String| path.rsplit('/').next() == Some(place.1.as_str());
        let path = merge
            .path
            .clone()
            .or_else(|| into_path.clone().filter(has_the_name))
            .unwrap_or_default();
        let into_holds = !path.is_empty() && into_path.as_deref() == Some(path.as_str());
        let own_as_made = own.name == place.1 && own.parents.first() == Some(&place.0);
        if ours_in_the_trash {
            // A pass of an earlier poll or run put the folder in the
            // trash and did not see its end.
            if into_holds && own_as_made {
                let came_in = self.came_into(&own_id)?;
                match self.move_what_came_in(&own_id, &into_id, came_in)? {
                    CameIn::Moved => return self.the_folder_left(key, &place, &own, &path),
                    CameIn::Later => return Ok(Step::Later),
                    // The folder comes back with everything in it, and
                    // the passes below read it again.
                    CameIn::Stays => {}
                    CameIn::TheFirstLeft => {
                        self.put_back(&own_id)?;
                        return self.end_the_join(key, &place, (&own_id, &into_id), &path, None);
                    }
                }
            }
            self.put_back(&own_id)?;
        }
        if !into_holds || !own_as_made {
            let into_path = into_path.as_deref();
            return self.end_the_join(key, &place, (&own_id, &into_id), &path, into_path);
        }
        if !merge.announced {
            // The maps name the folder that stays from now on.
            self.the_name_is_the_other_object(&place.0, &place.1, &own_id, &into_id, true);
            if let Some(made) = self.twin_state().made.get_mut(key)
                && let Some(merge) = &mut made.merge
            {
                merge.announced = true;
                merge.path = Some(path.clone());
            }
        }
        // Whether the folder that stays was read at its path since the
        // last move: the pass read it, and so does the read after a
        // removal.
        let mut into_read = true;
        let mut is_noted = property(&own, JOINS_PROPERTY) == Some(into_id.as_str());
        loop {
            // The folder that stays is read again before each round
            // that comes after moves: a person can remove it while the
            // merge runs, and what moved into it then would go where it
            // went. Drive lists what a folder in the trash holds as not
            // in the trash.
            if !budget.spend() {
                return Ok(Step::Later);
            }
            if !into_read {
                let into_is_at = self.path_of_folder(&into_id)?;
                let into_is_at = into_is_at.as_deref();
                if into_is_at != Some(path.as_str()) {
                    return self.end_the_join(key, &place, (&own_id, &into_id), &path, into_is_at);
                }
            }
            into_read = false;
            let Some(children) = self.list_children(&own_id)? else {
                // More than a page: the folder was filled by more than
                // the first moments of an upload.
                self.the_later_folder_stays(
                    key,
                    &place,
                    &own_id,
                    "it holds more than one listing shows",
                )?;
                return Ok(Step::Ended);
            };
            // Removals of children that an earlier pass did not see to
            // their end: the records of what this device made in the
            // folder whose object is not in it any more.
            let unfinished: Vec<(String, TwinRecord)> = {
                let state = self.twin_state();
                state
                    .made
                    .iter()
                    .filter(|(_, made)| {
                        made.merge.is_none()
                            && made.due.is_some()
                            && made.record.parent_id() == own_id
                            && !children.iter().any(|child| match made.record.id() {
                                Some(id) => id == child.id,
                                None => made.record.made(child),
                            })
                    })
                    .map(|(key, made)| (key.clone(), made.record.clone()))
                    .collect()
            };
            if !unfinished.is_empty() {
                let mut a_join_goes_on = false;
                for (child_key, child_record) in unfinished {
                    if !budget.spend() {
                        return Ok(Step::Later);
                    }
                    match self.finish_a_removal(&child_record, Some(&into_id))? {
                        Finish::Later => return Ok(Step::Later),
                        // A move whose answer did not come: the child
                        // is in the folder that stays, and its check
                        // runs there.
                        Finish::Live(object)
                            if object.parents.iter().any(|parent| parent == &into_id)
                                && object.name == child_record.name() =>
                        {
                            self.the_record_moved(&child_key, &child_record, &into_id, &object.id);
                        }
                        finish => {
                            let own = finish.own();
                            if self.goes_on_with_its_join(&child_key, &child_record, own) {
                                a_join_goes_on = true;
                            } else {
                                self.twin_state().end_after(&child_key, &finish);
                            }
                        }
                    }
                }
                // The join of a folder inside this one goes first.
                if a_join_goes_on {
                    return Ok(Step::Later);
                }
                // What came back is listed again.
                continue;
            }
            if children.is_empty() {
                return self.take_the_empty_folder_out(key, &place, &own_id, &into_id, &path);
            }
            // What the folder that stays holds: one listing when a
            // page holds it, and one read for each name when not.
            if !budget.spend() {
                return Ok(Step::Later);
            }
            let there = self.list_children(&into_id)?;
            // The next start has to know of the join before anything
            // leaves the folder, or a folder in it.
            if !is_noted {
                self.note_the_join(&own_id, &into_id)?;
                is_noted = true;
            }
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
                let child_record = {
                    let state = self.twin_state();
                    state
                        .made
                        .iter()
                        .find(|(_, made)| {
                            !matches!(made.record, TwinRecord::LeavingFile(_))
                                && made.record.parent_id() == own_id
                                && made.record.name() == child.name
                                && made.record.is_the_object(child)
                        })
                        .map(|(key, made)| (key.clone(), made.record.clone()))
                };
                // Its own join was under way when the daemon stopped. It goes
                // on first, with the folder that its note names: the name can
                // be free by now, or a third folder can have it.
                if let Some((child_key, child_record)) = &child_record
                    && self.goes_on_with_its_join(child_key, child_record, Some(child))
                {
                    waits = true;
                    continue;
                }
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
                    if let Some((child_key, child_record)) = child_record {
                        self.the_record_moved(&child_key, &child_record, &into_id, &child.id);
                    }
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
                let (Some(first), Some((child_key, child_record))) = (first, child_record) else {
                    blocked.insert(child.id.clone());
                    continue;
                };
                if !stands_for(&child_record, first, child) {
                    blocked.insert(child.id.clone());
                    continue;
                }
                let child_key = {
                    let mut state = self.twin_state();
                    let known = child_record.with_the_id(&child.id);
                    state.replace(&child_key, known)
                };
                if child_record.is_a_folder() {
                    // A folder of this device against a folder there:
                    // it is merged the same way, by passes of its own,
                    // before this one goes on.
                    if let Some(made) = self.twin_state().made.get_mut(&child_key) {
                        made.merge.get_or_insert(Merge::into(&first.id, None));
                        made.due.get_or_insert_with(crate::time::instant);
                        waits = true;
                    }
                    continue;
                }
                if !budget.spend() {
                    waits = true;
                    break;
                }
                match self.take_out(child, first) {
                    Ok(TakenOut::Yes) => {
                        left.push(Left {
                            key: child_key,
                            own: child.clone(),
                            first: first.clone(),
                        });
                        progressed = true;
                    }
                    Ok(TakenOut::No) => {
                        blocked.insert(child.id.clone());
                    }
                    // That upload ends, and a later pass asks again.
                    Ok(TakenOut::Busy) => waits = true,
                    Err(error) => {
                        failed = Some(error);
                        break;
                    }
                }
            }
            if let Some(made) = self.twin_state().made.get_mut(key)
                && let Some(merge) = &mut made.merge
            {
                merge.blocked.clone_from(&blocked);
            }
            // The read after a removal is owed, whatever else failed,
            // and the folder that stays is read again with it.
            let (failures, into_holds) =
                self.confirm_taken_out(&into_id, Some((&into_id, &path)), left);
            match into_holds {
                // It left its path: what this pass took out came back.
                Some(false) => {
                    let into_is_at = self.path_of_folder(&into_id)?;
                    let into_is_at = into_is_at.as_deref();
                    return self.end_the_join(key, &place, (&own_id, &into_id), &path, into_is_at);
                }
                Some(true) => into_read = true,
                None => {}
            }
            if let Some(error) =
                failed.or_else(|| failures.into_iter().next().map(|(_, error)| error))
            {
                return Err(error);
            }
            if waits {
                return Ok(Step::Later);
            }
            if !progressed {
                self.the_later_folder_stays(
                    key,
                    &place,
                    &own_id,
                    "it holds what cannot go into the folder that Google Drive made first",
                )?;
                return Ok(Step::Ended);
            }
        }
    }

    /// Ends a merge whose other folder left its path: a person removed
    /// it, renamed it, or moved it. The own folder is the one under
    /// the name again, with what it still holds. Nothing more moves,
    /// and the folder does not go to the trash.
    fn the_merge_is_off(&self, key: &str, place: &Place, path: Option<&str>) {
        let path = path
            .map(str::to_string)
            .or_else(|| self.path_in(&place.0, &place.1));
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
        self.twin_state().end(key);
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

    /// Moves `child` from the folder `from` into the folder `into`, with
    /// the note of the join ([`JOINED_PROPERTY`]). A move writes no
    /// content and takes no tag off.
    fn move_into(&self, child: &GdFile, from: &str, into: &str) -> Result<(), ProviderError> {
        self.note_a_move(from, &child.id);
        let note = serde_json::json!({ "appProperties": { JOINED_PROPERTY: from } });
        self.move_between(child, from, into, note)
    }

    /// Remembers that this run moves `child` out of the later folder
    /// `from`, before the request: its answer can be lost.
    fn note_a_move(&self, from: &str, child: &str) {
        let mut state = self.twin_state();
        let joined = state.joined.entry(from.to_string()).or_default();
        joined.insert(child.to_string());
    }

    /// Writes on the later folder `own_id` that it is joined into the
    /// folder `into_id` ([`JOINS_PROPERTY`]).
    fn note_the_join(&self, own_id: &str, into_id: &str) -> Result<(), ProviderError> {
        let _: GdFile = self.api_json(
            "PATCH",
            format!("{API_BASE}/files/{own_id}?fields=id"),
            Some(serde_json::json!({ "appProperties": { JOINS_PROPERTY: into_id } })),
        )?;
        let mut state = self.twin_state();
        state.joined.entry(own_id.to_string()).or_default();
        Ok(())
    }

    /// Moves `child` out of the folder `from`, which is in the trash,
    /// into the folder `into`, and takes it out of the trash in the
    /// same request ([`super::out_of_the_trash`]).
    fn move_out_of_the_trash_into(
        &self,
        child: &GdFile,
        from: &str,
        into: &str,
    ) -> Result<(), ProviderError> {
        self.note_a_move(from, &child.id);
        let mut body = super::out_of_the_trash();
        body["appProperties"] = serde_json::json!({ JOINED_PROPERTY: from });
        self.move_between(child, from, into, body)
    }

    /// Ends a join whose first folder is not at its path any more, or
    /// whose later folder is not as this device made it. `into_is_at` is
    /// where the first folder is now. `None` says that it is in the trash,
    /// gone, or out of the synced folder: what left the later folder comes
    /// back first. A person who only gave it another name or place has
    /// these entries there.
    fn end_the_join(
        &self,
        key: &str,
        place: &Place,
        (own_id, into_id): (&str, &str),
        path: &str,
        into_is_at: Option<&str>,
    ) -> Result<Step, ProviderError> {
        // A join that began nothing asks nothing.
        let has_begun = self.twin_state().joined.contains_key(own_id);
        if into_is_at.is_none() && has_begun {
            let root_id = self.require_root_id()?;
            self.bring_back_what_left(own_id, into_id, &root_id)?;
        }
        self.the_merge_is_off(key, place, Some(path).filter(|path| !path.is_empty()));
        Ok(Step::Ended)
    }

    /// Brings back into the later folder `own_id` what left it in its join
    /// with the first folder `into_id`, which a person removed since. The
    /// person removed that folder, and not what came into it, or gave way
    /// to it, while the two were joined. The later folder is the one under
    /// the name again.
    ///
    /// - An entry that moved comes back when it is in the first folder
    ///   still and the note on it names the later folder
    ///   ([`JOINED_PROPERTY`]). The request that moves it takes it out of
    ///   the trash and takes the note off.
    /// - A file that went to the trash because the first folder had it too
    ///   comes back when that other one is in the first folder still, or
    ///   when nothing says what became of it because the first folder is
    ///   gone for good.
    /// - A folder in it can have joined one in the first folder, and that
    ///   join can have ended before. The note on it ([`JOINS_PROPERTY`])
    ///   names that other one, whatever its name or its place is now. What
    ///   left the folder comes back first, and then the folder.
    ///
    /// What a person put into the trash by a request of its own stays
    /// there, and nothing comes back for it.
    ///
    /// One rule stands behind each end of a join: it gives back everything
    /// that it moved or that gave way, unless it saw the first folder at
    /// its place after the last move.
    ///
    /// A folder that a note names has left when it is not under `top` any
    /// more: the cloud root, or the folder that stands for it while two
    /// cloud roots are merged ([`Self::follow_the_note`]).
    ///
    /// This work is owed, so no budget stops it. A later folder with more
    /// than one page of entries joins nothing, which bounds it. One entry
    /// that Drive refuses keeps no other one away. When an error stays, the
    /// next pass finds the first folder away and goes on here. Until then no
    /// read of the path says what the folder holds
    /// ([`Self::the_join_has_to_end`]).
    pub(super) fn bring_back_what_left(
        &self,
        own_id: &str,
        into_id: &str,
        top: &str,
    ) -> Result<(), ProviderError> {
        let there = self.all_with_the_trash(into_id)?;
        // Drive lists a folder that is gone for good as an empty one.
        let is_gone_for_good = there.is_empty() && self.read_object(into_id)?.is_none();
        let comes_back = |entry: &&GdFile| {
            !entry.explicitly_trashed
                && property(entry, JOINED_PROPERTY) == Some(own_id)
                && entry.parents.iter().any(|parent| parent == into_id)
        };
        // The listing can be behind the last moves of this run.
        let mut behind = (self.twin_state().joined.get(own_id).cloned()).unwrap_or_default();
        behind.retain(|id| there.iter().all(|entry| entry.id != *id));
        let mut read = Vec::new();
        for id in behind {
            let url = format!("{API_BASE}/files/{id}?fields={FILE_FIELDS},explicitlyTrashed");
            match self.api_json::<GdFile>("GET", url, None) {
                Ok(entry) => read.push(entry),
                Err(error) if error.kind == vapor_shared::ProviderErrorKind::NotFound => {}
                Err(error) => return Err(error),
            }
        }
        let mut refused = None;
        for entry in there.iter().chain(&read).filter(comes_back) {
            if let Err(error) = self.move_back(entry, own_id, into_id) {
                keep_a_refusal(&mut refused, error)?;
            }
        }
        // After the moves: a folder that something left can have moved too.
        let gives_way_no_more = |own: &GdFile| {
            property(own, TWIN_PROPERTY).is_some_and(|twin| {
                own.mime_type == FOLDER_MIME
                    || is_gone_for_good
                    || (there.iter()).any(|other| other.id == twin && !other.explicitly_trashed)
            })
        };
        if let Err(error) = self.give_back_in(own_id, top, &gives_way_no_more) {
            keep_a_refusal(&mut refused, error)?;
        }
        refused.map_or(Ok(()), Err)
    }

    /// Moves `entry` out of the first folder `into_id` of a join back into
    /// the later one, `own_id`, out of the trash and without the note.
    fn move_back(&self, entry: &GdFile, own_id: &str, into_id: &str) -> Result<(), ProviderError> {
        let mut body = super::out_of_the_trash();
        body["appProperties"] = serde_json::json!({ JOINED_PROPERTY: null });
        self.move_between(entry, into_id, own_id, body)?;
        let record = {
            let mut state = self.twin_state();
            if let Some(joined) = state.joined.get_mut(own_id) {
                joined.remove(&entry.id);
            }
            let mut made = state.made.iter();
            made.find(|(_, made)| {
                made.record.parent_id() == into_id && made.record.is_the_object(entry)
            })
            .map(|(key, made)| (key.clone(), made.record.clone()))
        };
        if let Some((key, record)) = record {
            self.the_record_moved(&key, &record, own_id, &entry.id);
        }
        logging::info(
            "Moved a file back out of a folder that somebody removed while two folders of one name were joined",
            &[("file", entry.name.clone())],
        );
        Ok(())
    }

    /// Follows the note on the own folder `own`, which names the folder that
    /// it joined. When that one left the folder `top`, what went with it
    /// comes back. When it is still there, under any name and at any place,
    /// it keeps what it has, and the folders in `own` are asked.
    pub(super) fn follow_the_note(&self, own: &GdFile, top: &str) -> Result<(), ProviderError> {
        let Some(joined_into) = property(own, JOINS_PROPERTY) else {
            return Ok(());
        };
        match self.path_under(joined_into, top)? {
            None => self.bring_back_what_left(&own.id, joined_into, top),
            Some(_) => self.give_back_in(&own.id, top, &|_| false),
        }
    }

    /// Follows the note on each folder in the own folder `own_id`
    /// ([`Self::follow_the_note`]). Then each entry that this device put in
    /// the trash comes back when `gives_way_no_more` says so. One entry that
    /// Drive refuses keeps no other one away.
    pub(super) fn give_back_in(
        &self,
        own_id: &str,
        top: &str,
        gives_way_no_more: &dyn Fn(&GdFile) -> bool,
    ) -> Result<(), ProviderError> {
        let mut refused = None;
        for own in self.all_with_the_trash(own_id)? {
            let gave_way = own.explicitly_trashed && property(&own, TWIN_PROPERTY).is_some();
            if own.explicitly_trashed && !gave_way {
                // A person removed it.
                continue;
            }
            if let Err(error) = self.follow_the_note(&own, top) {
                keep_a_refusal(&mut refused, error)?;
            }
            if gave_way
                && gives_way_no_more(&own)
                && let Err(error) = self.put_back(&own.id)
            {
                keep_a_refusal(&mut refused, error)?;
            }
        }
        refused.map_or(Ok(()), Err)
    }

    /// All that the folder `folder_id` holds, in the trash or not. A folder
    /// that is gone for good holds nothing.
    fn all_with_the_trash(&self, folder_id: &str) -> Result<Vec<GdFile>, ProviderError> {
        let mut all = Vec::new();
        let mut page_token: Option<String> = None;
        loop {
            match self.page_with_the_trash(folder_id, page_token.as_deref()) {
                Ok(list) => {
                    all.extend(list.files);
                    match list.next_page_token {
                        Some(token) => page_token = Some(token),
                        None => return Ok(all),
                    }
                }
                Err(error) if error.kind == vapor_shared::ProviderErrorKind::NotFound => {
                    return Ok(all);
                }
                Err(error) => return Err(error),
            }
        }
    }

    /// A walk read what the name `name` stands for in the folder
    /// `parent_id`, which the folders `joining` of this device join. While a
    /// folder of this device under that name joins another one, the name
    /// stands for that first folder. When it stands for the own folder, for
    /// a third one, or for nothing, the first one left the name. What moved
    /// there comes back before the join ends, so until then no read may say
    /// what the path holds: a scan would take a file that is not back yet
    /// for removed. After a start, before the first check of the record, the
    /// note on the own folder says that its join was under way, and an own
    /// folder that is not under its name can be in the trash by such a join. When
    /// its create had no answer, Drive may never have made it, so the trash is read
    /// right here: with no own folder in it, nothing joins, and nothing waits.
    pub(super) fn the_join_has_to_end(
        &self,
        (parent_id, joining): (&str, &[String]),
        name: &str,
        found: Option<&GdFile>,
    ) -> Result<(), ProviderError> {
        let mut with_no_answer = Vec::new();
        let mut is_under_way = self.twin_state().made.iter().any(|(key, made)| {
            let TwinRecord::NewFolder(record) = &made.record else {
                return false;
            };
            let is_own = found.is_some_and(|found| match &record.id {
                Some(id) => *id == found.id,
                None => made.record.made(found),
            });
            let has_its_name = record.name == name
                && (record.parent_id == parent_id || joining.contains(&record.parent_id));
            match (&made.merge, found) {
                (Some(merge), Some(found)) => merge.into != found.id && (is_own || has_its_name),
                (None, Some(found)) => is_own && property(found, JOINS_PROPERTY).is_some(),
                (Some(_), None) => has_its_name,
                (None, None) if made.of_an_earlier_run && record.id.is_none() => {
                    if has_its_name {
                        with_no_answer.push((key.clone(), made.record.clone()));
                    }
                    false
                }
                (None, None) => has_its_name && made.of_an_earlier_run,
            }
        });
        // A check that runs right now can take the folder out of the trash before this
        // read, so none runs next to it. What an earlier check changed counts.
        let reads_the_trash = !with_no_answer.is_empty() && !is_under_way;
        let checks = reads_the_trash.then(|| self.twins_running.try_lock());
        let _checks = match checks {
            None => None,
            Some(Ok(checks)) => Some(checks),
            Some(Err(std::sync::TryLockError::Poisoned(poisoned))) => Some(poisoned.into_inner()),
            Some(Err(std::sync::TryLockError::WouldBlock)) => {
                is_under_way = true;
                None
            }
        };
        let mut in_the_trash = BTreeMap::new();
        for (key, record) in with_no_answer {
            let waits = |made: &Made| made.of_an_earlier_run && made.merge.is_none();
            if is_under_way || !self.twin_state().made.get(&key).is_some_and(waits) {
                is_under_way = true;
                break;
            }
            let (parent_id, name) = record.place();
            let shown = match in_the_trash.remove(&parent_id) {
                Some(shown) => Some(shown),
                None => self.list_name_in_the_trash(&parent_id, &name)?,
            };
            let Some(shown) = shown else {
                is_under_way = true;
                break;
            };
            let own = Self::left_in_the_trash(&record, Some(&shown))?;
            in_the_trash.insert(parent_id, shown);
            let mut state = self.twin_state();
            if let Some(own) = own {
                // With its id on record the next look needs no read.
                state.replace(&key, record.with_the_id(&own.id));
                is_under_way = true;
                break;
            }
            if let Some(made) = state.made.get_mut(&key) {
                made.of_an_earlier_run = false;
            }
        }
        match is_under_way {
            true => Err(ProviderError::transient(
                "a folder of this device joined another one that left the name, and what moved \
                 there comes back; the call is tried again",
            )),
            false => Ok(()),
        }
    }

    fn move_between(
        &self,
        child: &GdFile,
        from: &str,
        into: &str,
        body: serde_json::Value,
    ) -> Result<(), ProviderError> {
        let _: GdFile = self.api_json(
            "PATCH",
            format!(
                "{API_BASE}/files/{}?fields=id&addParents={}&removeParents={}",
                child.id,
                oauth::url_encode(into),
                oauth::url_encode(from)
            ),
            Some(body),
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
    fn the_record_moved(&self, key: &str, record: &TwinRecord, into_id: &str, id: &str) {
        let mut state = self.twin_state();
        let due = crate::time::instant() + state.wait();
        let moved = record.moved_into(into_id).with_the_id(id);
        let new_key = state.replace(key, moved);
        if let Some(made) = state.made.get_mut(&new_key) {
            made.due = Some(due);
        }
    }

    /// Puts the folder of a create into the trash of Drive after a
    /// listing showed it empty. The folder that stays is read before
    /// and after the request, and so is what the own folder holds. A
    /// child that came in between moves into the folder that stays,
    /// and the own folder stays in the trash
    /// ([`Self::move_what_came_in`]). A folder that stays and left its
    /// path brings the own folder back.
    fn take_the_empty_folder_out(
        &self,
        key: &str,
        place: &Place,
        own_id: &str,
        into_id: &str,
        path: &str,
    ) -> Result<Step, ProviderError> {
        let Some(TwinRecord::NewFolder(folder)) = self
            .twin_state()
            .made
            .get(key)
            .map(|made| made.record.clone())
        else {
            return Ok(Step::Ended);
        };
        let into_is_at = self.path_of_folder(into_id)?;
        if into_is_at.as_deref() != Some(path) {
            let into_is_at = into_is_at.as_deref();
            return self.end_the_join(key, place, (own_id, into_id), path, into_is_at);
        }
        let gone: GdFile = match self.api_json(
            "PATCH",
            format!("{API_BASE}/files/{own_id}?fields={FILE_FIELDS}"),
            Some(serde_json::json!({
                "trashed": true,
                // What comes into the folder now moves too, so the next
                // start has to know of the join also when nothing left the
                // folder before.
                "appProperties": { TWIN_PROPERTY: into_id, JOINS_PROPERTY: into_id },
            })),
        ) {
            Ok(gone) => gone,
            Err(error) if error.kind == vapor_shared::ProviderErrorKind::NotFound => {
                self.twin_state().end(key);
                return Ok(Step::Ended);
            }
            Err(error) => return Err(error),
        };
        self.twin_state().note_left(own_id);
        // An error from here on leaves the folder in the trash with
        // the mark, and the next pass finishes its removal.
        let as_made = gone.mime_type == FOLDER_MIME
            && property(&gone, MADE_PROPERTY) == Some(folder.token.as_str())
            && gone.name == place.1
            && gone.parents.first() == Some(&place.0);
        let came_in = if as_made {
            self.came_into(own_id)?
        } else {
            None
        };
        let into_is_at = self.path_of_folder(into_id)?;
        if into_is_at.as_deref() != Some(path) || !as_made {
            // The merge is off. The folder comes back with everything
            // in it, also what the merge put in the trash because the
            // folder that stays had it: that keeps data.
            self.put_back(own_id)?;
            let into_is_at = into_is_at.as_deref();
            return self.end_the_join(key, place, (own_id, into_id), path, into_is_at);
        }
        match self.move_what_came_in(own_id, into_id, came_in)? {
            CameIn::Moved => self.the_folder_left(key, place, &gone, path),
            CameIn::Later => Ok(Step::Later),
            CameIn::TheFirstLeft => {
                self.put_back(own_id)?;
                self.end_the_join(key, place, (own_id, into_id), path, None)
            }
            CameIn::Stays => {
                self.put_back(own_id)?;
                self.the_later_folder_stays(
                    key,
                    place,
                    own_id,
                    "something came into it that cannot go into the folder that Google Drive made first",
                )?;
                Ok(Step::Ended)
            }
        }
    }

    /// One page of what the folder `folder_id` holds, in the trash or not.
    fn page_with_the_trash(
        &self,
        folder_id: &str,
        page_token: Option<&str>,
    ) -> Result<GdFileList, ProviderError> {
        let query = format!("'{}' in parents", escape_query(folder_id));
        let mut url = format!(
            "{API_BASE}/files?q={}&fields=nextPageToken,files({FILE_FIELDS},explicitlyTrashed)&pageSize=1000",
            oauth::url_encode(&query)
        );
        if let Some(token) = page_token {
            url.push_str("&pageToken=");
            url.push_str(&oauth::url_encode(token));
        }
        self.api_json("GET", url, None)
    }

    /// What the folder `folder_id` holds that did not go to the trash
    /// by a request of its own, or `None` when one page does not hold
    /// every entry. For a folder in the trash that a listing showed
    /// empty, these are the entries that came in after that listing.
    /// The listing has no filter for the trash, and goes by
    /// `explicitlyTrashed`: Drive reads a child of a folder in the
    /// trash as `trashed`, also one that came in after the folder
    /// went, and a child that came in must be seen all the same.
    fn came_into(&self, folder_id: &str) -> Result<Option<Vec<GdFile>>, ProviderError> {
        let list = self.page_with_the_trash(folder_id, None)?;
        Ok(list.next_page_token.is_none().then(|| {
            list.files
                .into_iter()
                .filter(|child| !child.explicitly_trashed)
                .collect()
        }))
    }

    /// Moves what came into the own folder `own_id` after a listing
    /// showed it empty, and went to the trash with it, into the folder
    /// that stays. `came_in` is the first listing of it
    /// ([`Self::came_into`]). The own folder stays in the trash: Drive
    /// brings a folder back with every entry in it, also the entries
    /// that the merge took out by a request of their own because the
    /// folder that stays has them. The request that moves an entry
    /// takes it out of the trash too.
    ///
    /// An entry moves only to a name that is free in the folder that
    /// stays, as in every pass of the merge. What came in while the
    /// entries moved is listed again, so the answer `Moved` is a
    /// listing that showed nothing.
    ///
    /// This work is owed, and what the poll spent before does not stop
    /// it: while the folder is in the trash, its entries read as
    /// removed. One pass still moves no more than the requests of one
    /// poll allow.
    fn move_what_came_in(
        &self,
        own_id: &str,
        into_id: &str,
        came_in: Option<Vec<GdFile>>,
    ) -> Result<CameIn, ProviderError> {
        let mut budget = Budget(TWIN_REQUESTS_PER_POLL);
        let mut came_in = came_in;
        let mut has_moved = false;
        // A person can remove the first folder between the look at it and
        // these moves too. So no end stands before a look after the last one.
        let ends = |end: CameIn, has_moved: bool| {
            let is_away = has_moved && self.path_of_folder(into_id)?.is_none();
            Ok(if is_away { CameIn::TheFirstLeft } else { end })
        };
        loop {
            let Some(children) = came_in else {
                return ends(CameIn::Stays, has_moved);
            };
            if children.is_empty() {
                return ends(CameIn::Moved, has_moved);
            }
            for child in &children {
                if !budget.spend() {
                    return Ok(CameIn::Later);
                }
                match self.list_name(into_id, &child.name)? {
                    Some(named) if named.is_empty() => {}
                    // It moved, and the listing of the own folder is
                    // behind.
                    Some(named) if named.iter().any(|object| object.id == child.id) => {
                        return Ok(CameIn::Later);
                    }
                    _ => return ends(CameIn::Stays, has_moved),
                }
                if !budget.spend() {
                    return Ok(CameIn::Later);
                }
                let child_record = {
                    let state = self.twin_state();
                    state
                        .made
                        .iter()
                        .find(|(_, made)| {
                            !matches!(made.record, TwinRecord::LeavingFile(_))
                                && made.record.parent_id() == own_id
                                && made.record.name() == child.name
                                && made.record.is_the_object(child)
                        })
                        .map(|(key, made)| (key.clone(), made.record.clone()))
                };
                self.move_out_of_the_trash_into(child, own_id, into_id)?;
                has_moved = true;
                if let Some((child_key, child_record)) = child_record {
                    self.the_record_moved(&child_key, &child_record, into_id, &child.id);
                }
            }
            if !budget.spend() {
                return Ok(CameIn::Later);
            }
            came_in = self.came_into(own_id)?;
        }
    }

    /// The end of a merge whose folder went to the trash, empty, with
    /// the folder that stays at its path.
    fn the_folder_left(
        &self,
        key: &str,
        place: &Place,
        gone: &GdFile,
        path: &str,
    ) -> Result<Step, ProviderError> {
        logging::info(
            "Two devices made one new folder in Google Drive at the same moment; what the later folder held is in the first one, and the later folder went to the trash of Google Drive",
            &[("folder", path.to_string())],
        );
        let _ = place;
        self.ask_for_a_walk(Some(path.to_string()), gone);
        self.twin_state().end(key);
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
        key: &str,
        place: &Place,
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
        let path = self
            .twin_state()
            .made
            .get(key)
            .and_then(|made| made.merge.as_ref())
            .and_then(|merge| merge.path.clone())
            .or_else(|| self.path_in(&place.0, &place.1));
        logging::info(
            "Two devices made one new folder in Google Drive at the same moment; the later folder stays as it is",
            &[
                ("folder", path.clone().unwrap_or_else(|| place.1.clone())),
                ("reason", reason.to_string()),
            ],
        );
        if let Some(path) = &path {
            // The maps name the folder that stays: the next lookup of
            // the path asks Drive, which shows both.
            self.evict_path(path);
            self.forget_under(path);
        }
        // What moved before the merge ended is under the path now.
        // The folder itself stays, so no question about it goes.
        self.ask_for_a_walk(path, &GdFile::default());
        self.twin_state().end(key);
        Ok(())
    }
}
