//! Whether the folders above a write are still there when it has landed.
//!
//! Drive takes a write for an object in the trash, and it makes a new file
//! in a folder in the trash, with no error. Another device can put a folder
//! there between the last look at it and the commit of an upload, which for
//! a large file is hours. A read of the file does not tell: Drive marks what
//! a folder in the trash holds some seconds later. A write that counted as
//! landed then would leave this device with the removal of the folder, and
//! the file would go here too, although nobody removed that content.
//!
//! So each write asks for the folders above its object one time after its
//! answer. A folder that a request put in the trash is in no listing from
//! that moment on, and what went after the answer went with the file in it.
//! One list asks for every folder on the way. A write that waits for its turn
//! to ask puts its folders into the list of the one before it.
//!
//! Drive writes into an object by its id, so another device can have moved the
//! object by the time of the commit. The answer names the folder that it is in,
//! and then the question is about that one.
//!
//! A write with no answer asks nothing. The next look can find it by the tag that
//! it put on the object, and trust the folder above from before. So when a look
//! finds that tag, a second one reads each folder up to the root
//! ([`GoogleDriveProvider::look_up`]).

use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use vapor_shared::ProviderErrorKind;

use super::{
    API_BASE, FOLDER_ID_TRUST, GdFile, GdFileList, GoogleDriveProvider, ProviderHandle,
    escape_query, is_google_native_non_folder, oauth,
};
use crate::{ProviderError, RemotePath};

/// The most folders that one list asks for.
const FOLDERS_IN_ONE_LIST: usize = 20;

/// How long an answer is kept for writes that landed before it.
const KEPT_FOR: Duration = Duration::from_secs(60);

/// A folder above a write, as the cache holds it.
#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd)]
struct FolderOnTheWay {
    /// The id of the folder that it is in.
    above: String,
    name: String,
    id: String,
}

/// The folder that a write goes into.
#[derive(Clone, Debug)]
pub(super) struct LandingPlace {
    root_id: String,
    pub(super) folder_id: String,
    /// The path of the object that is written.
    object: RemotePath,
    /// The folder above the object that the engine knows
    /// ([`crate::UploadRequest::folder_known`]).
    known: Option<RemotePath>,
    /// Each folder from the top one down to `folder_id`. `None` when the cache
    /// does not hold them all: the folder is then read by the ids on its way.
    on_the_way: Option<Vec<FolderOnTheWay>>,
}

impl LandingPlace {
    /// Why a write into this folder does not count: a folder above its object
    /// left. The engine makes the folder that it knows again when it heard of
    /// the removal. A folder that it does not know is made by the next try.
    pub(super) fn left(&self) -> ProviderError {
        match &self.known {
            Some(known) => ProviderError::folder_gone(known, &self.object),
            None => ProviderError::transient(format!(
                "the folder of {} left the cloud folder during the write; it is written again",
                self.object
            )),
        }
    }

    fn is_in(&self, shown: &BTreeSet<FolderOnTheWay>) -> bool {
        (self.on_the_way.as_ref()).is_some_and(|folders| folders.iter().all(|f| shown.contains(f)))
    }
}

/// What the provider and its upload sessions share.
#[derive(Default)]
pub(super) struct Landings {
    state: Mutex<LandingState>,
    /// Held by the one write that asks. The writes that wait for it find its
    /// answer.
    asking: Mutex<()>,
    /// The count of the provider that moves when a folder loses its trust
    /// ([`GoogleDriveProvider::trust_folder`]).
    trust_changes: Arc<AtomicU64>,
}

/// The folders on one way that a question found there, from the top down, each with
/// its name and its id.
struct Confirmed {
    /// What the count of the lost trusts was before the question went out.
    seen: u64,
    way: Vec<(String, String)>,
    asked_at: Instant,
}

#[derive(Default)]
struct LandingState {
    /// The folders that were there with every folder above them, each with
    /// the time at which the question went out.
    there: BTreeMap<String, Instant>,
    /// The writes that landed and wait for their turn to ask. The one that
    /// asks takes their folders into its list.
    waiting: BTreeMap<u64, LandingPlace>,
    next_ticket: u64,
    /// The last question that got no answer: when it went out, the folders of
    /// the writes in it, and why.
    unanswered: Option<(Instant, BTreeSet<String>, ProviderError)>,
    /// The paths under which a write found no folder, or got no answer. The
    /// cache of the provider still trusts the folders on their way.
    doubts: Vec<RemotePath>,
    /// The folders that the last questions found, for the cache of the provider.
    confirmed: Vec<Confirmed>,
    /// The op-ids of the writes that got no answer, in this run or before the start of
    /// the daemon. One that landed leaves when a look finds it, and one that Drive
    /// never made stays. There is no limit: without its op-id a write in the trash
    /// would count as landed. Each one is a few bytes for an upload that went out in
    /// full.
    no_answer: BTreeSet<String>,
    /// A test that scripts each answer of Drive for another reason asks for no
    /// folder.
    #[cfg(test)]
    off: bool,
}

impl LandingState {
    /// What a question that went out after `landed_at` said of `place`.
    fn answer_about(
        &self,
        place: &LandingPlace,
        landed_at: Instant,
    ) -> Option<Result<bool, ProviderError>> {
        if (self.there.get(&place.folder_id)).is_some_and(|asked_at| *asked_at >= landed_at) {
            return Some(Ok(true));
        }
        let (asked_at, folders, why) = self.unanswered.as_ref()?;
        (*asked_at >= landed_at && folders.contains(&place.folder_id)).then(|| Err(why.clone()))
    }

    /// The writes whose folders go into one list with those of `place`.
    fn take_those_that_fit(
        &mut self,
        place: &LandingPlace,
    ) -> (Vec<LandingPlace>, Vec<FolderOnTheWay>) {
        let mut folders: BTreeSet<FolderOnTheWay> =
            place.on_the_way.iter().flatten().cloned().collect();
        let mut places = vec![place.clone()];
        self.waiting.retain(|_, other| {
            let Some(on_the_way) = &other.on_the_way else {
                return true;
            };
            let more = (on_the_way.iter())
                .filter(|folder| !folders.contains(folder))
                .count();
            if folders.len() + more > FOLDERS_IN_ONE_LIST {
                return true;
            }
            folders.extend(on_the_way.iter().cloned());
            places.push(other.clone());
            false
        });
        (places, folders.into_iter().collect())
    }
}

/// A question about a folder that Drive refuses for good says nothing about the
/// write, which landed: the next try looks again.
fn no_outcome(error: ProviderError) -> ProviderError {
    match error.kind {
        ProviderErrorKind::NotFound | ProviderErrorKind::Permanent => {
            ProviderError::transient(error.message)
        }
        _ => error,
    }
}

impl Landings {
    pub(super) fn new(trust_changes: Arc<AtomicU64>) -> Self {
        Self {
            trust_changes,
            ..Self::default()
        }
    }

    fn state(&self) -> MutexGuard<'_, LandingState> {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    #[cfg(test)]
    pub(super) fn ask(&self, ask: bool) {
        self.state().off = !ask;
    }

    /// Lets no write ask, for as long as the guard lives.
    #[cfg(test)]
    pub(super) fn hold(&self) -> MutexGuard<'_, ()> {
        self.asking.lock().expect("no test panics while it asks")
    }

    #[cfg(test)]
    pub(super) fn how_many_wait(&self) -> usize {
        self.state().waiting.len()
    }

    /// Notes the write `op_id`, before the request that commits it goes out. It counts
    /// as one with no answer until [`Self::note_outcome`], so no way out of that
    /// request forgets it.
    pub(super) fn note_no_answer(&self, op_id: &str) {
        self.state().no_answer.insert(op_id.to_string());
    }

    pub(super) fn got_no_answer(&self, op_id: &str) -> bool {
        self.state().no_answer.contains(op_id)
    }

    /// The write `op_id` landed under the cloud root, or it was refused.
    pub(super) fn note_outcome(&self, op_id: &str) {
        self.state().no_answer.remove(op_id);
    }

    /// Whether each folder above the object of a write whose answer came at
    /// `landed_at` was still there after that.
    pub(super) fn is_still_there(
        &self,
        handle: &ProviderHandle,
        place: &LandingPlace,
        landed_at: Instant,
    ) -> Result<bool, ProviderError> {
        if place.folder_id == place.root_id {
            return Ok(true);
        }
        let ticket = {
            let mut state = self.state();
            #[cfg(test)]
            if state.off {
                return Ok(true);
            }
            if let Some(Ok(true)) = state.answer_about(place, landed_at) {
                return Ok(true);
            }
            let ticket = state.next_ticket;
            state.next_ticket += 1;
            state.waiting.insert(ticket, place.clone());
            ticket
        };
        let _asking = self
            .asking
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let known = {
            let mut state = self.state();
            state.waiting.remove(&ticket);
            state.answer_about(place, landed_at)
        };
        let answer = known.unwrap_or_else(|| self.ask_for(handle, place));
        self.doubt_unless_there(&answer, place);
        answer
    }

    /// Whether the folder `folder_id` is under the cloud root now, read by the
    /// ids on its way.
    pub(super) fn is_there(
        &self,
        handle: &ProviderHandle,
        folder_id: &str,
        root_id: &str,
    ) -> Result<bool, ProviderError> {
        #[cfg(test)]
        if self.state().off {
            return Ok(true);
        }
        (handle.folder_is_under_the_root(folder_id, root_id)).map_err(no_outcome)
    }

    /// [`Self::is_there`] for the write to `place` whose answer says that its
    /// object is in the folder `folder_id` now.
    pub(super) fn has(
        &self,
        handle: &ProviderHandle,
        place: &LandingPlace,
        folder_id: &str,
    ) -> Result<bool, ProviderError> {
        let answer = self.is_there(handle, folder_id, &place.root_id);
        self.doubt_unless_there(&answer, place);
        answer
    }

    fn doubt_unless_there(&self, answer: &Result<bool, ProviderError>, place: &LandingPlace) {
        if !matches!(answer, Ok(true)) {
            self.state().doubts.push(place.object.clone());
        }
    }

    fn ask_for(
        &self,
        handle: &ProviderHandle,
        place: &LandingPlace,
    ) -> Result<bool, ProviderError> {
        let (places, folders) = self.state().take_those_that_fit(place);
        let asked_at = crate::time::instant();
        let seen = self.trust_changes.load(Ordering::SeqCst);
        match the_list_shows(handle, &folders) {
            Ok((shown, in_doubt)) => {
                let mut state = self.state();
                (state.there).retain(|_, at| asked_at.saturating_duration_since(*at) < KEPT_FOR);
                let mut ways = BTreeSet::new();
                for there in places.iter().filter(|place| place.is_in(&shown)) {
                    let folders = there.on_the_way.iter().flatten();
                    for folder in folders.clone() {
                        state.there.insert(folder.id.clone(), asked_at);
                    }
                    let named = folders.take_while(|folder| !in_doubt.contains(folder));
                    ways.insert(
                        named
                            .map(|folder| (folder.name.clone(), folder.id.clone()))
                            .collect::<Vec<_>>(),
                    );
                }
                (state.confirmed).extend(ways.into_iter().map(|way| Confirmed {
                    seen,
                    way,
                    asked_at,
                }));
                if place.is_in(&shown) {
                    return Ok(true);
                }
            }
            // A list that Drive refuses for good names a folder that is gone.
            // The ids say more.
            Err(error)
                if matches!(
                    error.kind,
                    ProviderErrorKind::NotFound | ProviderErrorKind::Permanent
                ) => {}
            Err(error) => {
                let folders = places.into_iter().map(|place| place.folder_id).collect();
                self.state().unanswered = Some((asked_at, folders, error.clone()));
                return Err(error);
            }
        }
        // A folder with another name or in another place under the cloud root
        // is there too. The ids say so.
        let is_there = (handle.folder_is_under_the_root(&place.folder_id, &place.root_id))
            .map_err(no_outcome)?;
        if is_there {
            let mut state = self.state();
            state.there.insert(place.folder_id.clone(), asked_at);
            // The path does not lead there any more, so the next write does not go
            // along.
            if place.on_the_way.is_some() {
                state.doubts.push(place.object.clone());
            }
        }
        Ok(is_there)
    }
}

/// Those of `folders` that are live in the folder that the cache has them in, and
/// those whose name says too little of them: another object there has it too, or
/// their own one has another spelling. One list asks for [`FOLDERS_IN_ONE_LIST`] of
/// them.
fn the_list_shows(
    handle: &ProviderHandle,
    folders: &[FolderOnTheWay],
) -> Result<(BTreeSet<FolderOnTheWay>, BTreeSet<FolderOnTheWay>), ProviderError> {
    let (mut there, mut in_doubt) = (BTreeSet::new(), BTreeSet::new());
    for folders in folders.chunks(FOLDERS_IN_ONE_LIST) {
        let each: Vec<String> = (folders.iter())
            .map(|folder| {
                format!(
                    "('{}' in parents and name = '{}')",
                    escape_query(&folder.above),
                    escape_query(&folder.name)
                )
            })
            .collect();
        let query = format!("trashed = false and ({})", each.join(" or "));
        let url = format!(
            "{API_BASE}/files?q={}&fields=files(id,name,mimeType,parents)&pageSize=1000",
            oauth::url_encode(&query)
        );
        let shown: GdFileList = handle.api_json("GET", url, None)?;
        for folder in folders {
            let in_its_place = |file: &&GdFile| file.parents.contains(&folder.above);
            for file in shown.files.iter().filter(in_its_place) {
                // No path names a Google Doc, as in a lookup.
                if is_google_native_non_folder(&file.mime_type) {
                    continue;
                }
                let is_it = file.id == folder.id;
                if is_it {
                    there.insert(folder.clone());
                }
                if is_it != (file.name == folder.name) {
                    in_doubt.insert(folder.clone());
                }
            }
        }
    }
    Ok((there, in_doubt))
}

impl GoogleDriveProvider {
    /// The place of a write of `object` into the folder `folder_id`.
    pub(super) fn landing_place(
        &self,
        object: &RemotePath,
        folder_id: &str,
        known: Option<&RemotePath>,
    ) -> Result<LandingPlace, ProviderError> {
        let root_id = self.require_root_id()?;
        Ok(LandingPlace {
            folder_id: folder_id.to_string(),
            object: object.clone(),
            known: known.cloned(),
            on_the_way: self.folders_on_the_way(&root_id, object, folder_id),
            root_id,
        })
    }

    /// Each folder above `object`, as the cache holds them, when they lead to
    /// `folder_id`.
    fn folders_on_the_way(
        &self,
        root_id: &str,
        object: &RemotePath,
        folder_id: &str,
    ) -> Option<Vec<FolderOnTheWay>> {
        let folder = object.parent()?;
        let bound = self
            .id_by_path
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let mut path = String::new();
        let mut above = root_id.to_string();
        let mut folders = Vec::new();
        for name in folder.as_str().split('/') {
            if !path.is_empty() {
                path.push('/');
            }
            path.push_str(name);
            let id = bound.get(&path)?.clone();
            folders.push(FolderOnTheWay {
                above: std::mem::replace(&mut above, id.clone()),
                name: name.to_string(),
                id,
            });
        }
        (above == folder_id).then_some(folders)
    }

    /// Ends the trust in the folders above each write that found no folder or
    /// got no answer: a look that trusted them would find the object in the
    /// trash and call it live. The folders that the other questions found are
    /// trusted from their time on, so the next upload walks no path that the last
    /// one just showed. A folder that lost its trust since the question, by the
    /// feed or by a look, stays without it.
    pub(super) fn take_in_what_landings_found(&self) {
        let (doubts, confirmed) = {
            let mut state = self.landings.state();
            (
                std::mem::take(&mut state.doubts),
                std::mem::take(&mut state.confirmed),
            )
        };
        for object in doubts {
            if let Some(top) = object.as_str().split('/').next() {
                self.distrust_folders_at(top);
            }
        }
        for found in confirmed {
            let mut path = String::new();
            for (name, id) in found.way {
                if !path.is_empty() {
                    path.push('/');
                }
                path.push_str(&name);
                let bound = (self.id_by_path.lock())
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .get(&path)
                    .cloned();
                // Another folder can have the name by now, and what is below it is
                // no part of this way then. The name of a folder just made can stand
                // for another one too, which only a walk finds.
                if bound.as_ref() != Some(&id)
                    || self.trust_of_a_folder(&path) != Some(FOLDER_ID_TRUST)
                {
                    break;
                }
                self.trust_folder(found.seen, &path, &id, found.asked_at);
            }
        }
    }
}
