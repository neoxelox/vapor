//! The end of a move in Google Drive whose outcome nobody heard.
//!
//! Drive takes a move into a folder in the trash, and answers with success. So a
//! move asks for the folder after its answer ([`super::landing`]), and the object
//! goes back when the folder left. A move with no answer cannot ask. Drive can
//! have made it, or make it hours later, and the folder that it names can be in the
//! trash by then. The object is in the trash with it, and with everything that
//! another device saved in it. Each device reads that as a removal by somebody.
//!
//! So a move leaves a record before its request goes out, as a compared deletion
//! does ([`crate::deletion_checks`]). A look at the object ends it: at the next poll,
//! and when the feed shows the object with the tag of a move on the record.
//!
//! The object goes home only when this device put it there: it has the tag of a move
//! on its record, it is in the folder that this move names, nobody put the object
//! itself in the trash, and that folder is in the trash now. A folder that is there,
//! also under another name, keeps the object, as it does after a move with an answer.
//! Home is where the object was before the moves that are still on the record.
//!
//! Each move takes its object out of the trash too. When the object was removed after
//! such a move, it comes back, next to whatever has its name by now. Of two objects
//! with one name the older one has it, and what is in the other one would read as
//! removed. So the one that came back gets the name of a copy. It does not go to the
//! trash again: Drive brings the files back that were removed from a folder one to two
//! seconds after the folder, and nothing tells them from new ones.
//!
//! The way home, and the name of a copy, is a move like each other one. It has a tag of
//! its own, it goes on the record first, and it asks for its folder after the answer.

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};
use vapor_shared::ProviderErrorKind;

use super::deletions::folder_of;
use super::twins::OpenUpload;
use super::{API_BASE, FILE_FIELDS, FolderPlace, GdChange, GdFile, GoogleDriveProvider};
use crate::deletion_checks::{self, DeletionRecord, FIRST_REST, Look, OpenCheck};
use crate::{ProviderError, RemotePath, logging};

/// The most moves of one object that a record holds, without the ways home. The oldest
/// one goes first. Each try after a lost answer is a move, and none of these may push out
/// the one that Drive has in hand.
const MOVES_MAX: usize = vapor_shared::constants::state::UPLOADS_ON_RECORD_PER_OBJECT;

/// The most ways home of one object. With the rests between them they last for a day.
const WAYS_HOME_MAX: u32 = 32;

/// Between the tag of a move and the time of a way home, in the tag of the way home.
const HOME_MARK: &str = "-home";

/// What the daemon stores for the moves of one object in Google Drive. It holds
/// ids and a path: no token.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) enum DriveMove {
    MoveCheck(Moved),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct Moved {
    /// The cloud root that the moves were in.
    root_id: String,
    /// The object that moves: a file, or a folder with everything in it.
    id: String,
    home: Home,
    /// The moves whose outcome nobody knows, the oldest first.
    moves: Vec<Asked>,
    /// How often this device tried to put the object elsewhere after such a move.
    ways_home: u32,
    noted_at_ms: u64,
}

/// Where the object belongs until a move on the record is known to be made.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Home {
    path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    folder_id: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Asked {
    op_id: String,
    /// The folder that the move names. `None` for a move that was out when the
    /// daemon stopped, before this record was stored, when nothing says it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    folder_id: Option<String>,
}

impl Asked {
    /// Whether the move put the object into the folder `folder_id`, as far as this
    /// device knows.
    fn can_name(&self, folder_id: &str) -> bool {
        (self.folder_id.as_deref()).is_none_or(|into| into == folder_id)
    }
}

/// One record that this provider stores, with every field set.
#[cfg(test)]
pub(super) fn a_record(noted_at_ms: u64) -> String {
    let record = DriveMove::MoveCheck(Moved {
        root_id: "root-id".to_string(),
        id: "file-m".to_string(),
        home: Home {
            path: "docs/m.txt".to_string(),
            folder_id: Some("folder-docs".to_string()),
        },
        moves: vec![Asked {
            op_id: "op-m".to_string(),
            folder_id: Some("folder-new".to_string()),
        }],
        ways_home: 1,
        noted_at_ms,
    });
    serde_json::to_string(&record).expect("a record serializes")
}

impl DriveMove {
    fn moved(&self) -> &Moved {
        let Self::MoveCheck(moved) = self;
        moved
    }
}

impl Moved {
    /// The record with `asked` as its newest move. `tag` is the one that the object has.
    fn with_a_move(mut self, asked: Asked, tag: Option<&str>) -> DriveMove {
        self.moves.retain(|earlier| earlier.op_id != asked.op_id);
        self.moves.push(asked);
        self.within_the_store(tag)
    }

    /// The record within the limits of its moves and of the store: the daemon keeps no
    /// longer one, and a stop would lose it. The oldest move goes, and when the text is too
    /// long, the oldest way home goes before it. The newest one stays, and the one with
    /// the tag that the object has: with no such move on the record, the object stays in
    /// the trash.
    fn within_the_store(mut self, tag: Option<&str>) -> DriveMove {
        loop {
            let record = DriveMove::MoveCheck(self);
            let moves = &record.moved().moves;
            let is_way_home = |asked: &Asked| move_before(&asked.op_id).is_some();
            let oldest = |way_home: bool| {
                let can_go = &moves[..moves.len().saturating_sub(1)];
                can_go.iter().position(|asked| {
                    is_way_home(asked) == way_home && Some(asked.op_id.as_str()) != tag
                })
            };
            let too_many = moves.iter().filter(|asked| !is_way_home(asked)).count() > MOVES_MAX;
            let length = deletion_checks::text_of(&record).len();
            let goes = match length > vapor_shared::constants::state::MAX_STATE_VALUE_LENGTH {
                _ if too_many => oldest(false),
                true => oldest(true).or_else(|| oldest(false)),
                false => None,
            };
            let Some(goes) = goes else {
                return record;
            };
            let DriveMove::MoveCheck(moved) = record;
            self = moved;
            self.moves.remove(goes);
        }
    }

    /// Which move on the record put its tag on `object` last.
    fn made(&self, object: &GdFile) -> Option<usize> {
        let tag = object.tag().filter(|_| object.tag_is_of_a_move())?;
        self.moves.iter().position(|asked| asked.op_id == tag)
    }
}

/// An object that a move of this device put where it does not belong.
struct Misplaced {
    object: GdFile,
    /// The tag that the move left. It stays on the object, and the move on the record,
    /// until the next one is known to be made.
    op_id: String,
    /// Its record, with the place where it belongs.
    moved: Moved,
}

/// The tag of the move that the way home with the tag `op_id` ends, and none when `op_id`
/// is of no way home. The name of a device is in each tag, and it can hold the mark too:
/// only the time comes after the one of a way home.
fn move_before(op_id: &str) -> Option<&str> {
    let (before, time) = op_id.rsplit_once(HOME_MARK)?;
    let is_a_time = !time.is_empty() && time.bytes().all(|byte| byte.is_ascii_digit());
    is_a_time.then_some(before)
}

impl DeletionRecord for DriveMove {
    fn object(&self) -> Option<&str> {
        Some(&self.moved().id)
    }

    fn path(&self) -> &str {
        &self.moved().home.path
    }

    fn noted_at_ms(&self) -> u64 {
        self.moved().noted_at_ms
    }

    fn earlier(&self) -> u32 {
        u32::try_from(self.moved().moves.len().saturating_sub(1)).unwrap_or(u32::MAX)
    }

    /// The newest move goes first: it is the one that is done.
    fn set_earlier(&mut self, earlier: u32) {
        let Self::MoveCheck(moved) = self;
        moved.moves.truncate(earlier as usize + 1);
    }

    fn is_of_the_deletion_of(&self, other: &Self) -> bool {
        let newest = other.moved().moves.last();
        newest.is_some_and(|newest| {
            (self.moved().moves.iter()).any(|asked| asked.op_id == newest.op_id)
        })
    }

    fn set_noted_at_ms(&mut self, noted_at_ms: u64) {
        let Self::MoveCheck(moved) = self;
        moved.noted_at_ms = noted_at_ms;
    }

    fn log_the_end(&self, why: &str) {
        logging::warning(
            "Ended the look for an object that a move took: if it is in the trash of Google Drive and nobody removed it, take it out by hand within 30 days",
            &[("path", self.path().to_string()), ("why", why.to_string())],
        );
    }
}

/// The check of one move while the move runs.
pub(super) struct OpenMove(OpenCheck<DriveMove>);

impl OpenMove {
    /// No answer says what became of the move.
    pub(super) fn has_no_answer(self) {
        self.0.has_no_answer();
    }

    /// Drive refused the move, or the object went back: it is at home.
    pub(super) fn left_it_at_home(self) {
        self.0.done_and_it_stays();
    }

    /// The object is at `path` now, in the folder `folder_id`. An earlier move that
    /// lands after this one takes it from there. `made` is the move that it comes back
    /// from.
    pub(super) fn landed(mut self, path: &RemotePath, folder_id: &str, made: Option<&str>) {
        let mut moved = self.0.record().moved().clone();
        (moved.moves).retain(|asked| Some(asked.op_id.as_str()) != made);
        if moved.moves.len() > 1 {
            moved.home = Home {
                path: path.as_str().to_string(),
                folder_id: Some(folder_id.to_string()),
            };
        }
        self.0.update(moved.within_the_store(None));
        self.0.done_and_it_stays();
    }
}

impl GoogleDriveProvider {
    /// Opens the check of the move `op_id` of `file`, which is at `from`, into the folder
    /// `into`, before its request goes out. A new name in the same folder takes
    /// nothing into the trash, so it needs none, unless an earlier move of the
    /// object is still open.
    pub(super) fn open_move_check(
        &self,
        (from, file): (&RemotePath, &GdFile),
        into: &str,
        op_id: &str,
    ) -> Result<Option<OpenMove>, ProviderError> {
        let was_in = file.parents.first().map(String::as_str);
        let is_open = || {
            let moves = deletion_checks::lock(&self.moves);
            moves.records().any(|open| open.moved().id == file.id)
        };
        if was_in == Some(into) && !is_open() {
            return Ok(None);
        }
        if !is_open() && deletion_checks::lock(&self.moves).is_full() {
            // Only a move whose answer gets lost misses its record.
            return Ok(None);
        }
        let home = Home {
            path: from.as_str().to_string(),
            folder_id: was_in.map(str::to_string),
        };
        let asked = Asked {
            op_id: op_id.to_string(),
            folder_id: Some(into.to_string()),
        };
        let record = self.move_record(&file.id, home, asked, file.tag())?;
        Ok(Some(OpenMove(OpenCheck::begin(&self.moves, record)?)))
    }

    /// The daemon stopped while the move `op_id` of the object `id` was out, maybe
    /// before it stored the record of its check.
    pub(super) fn check_a_move_after_a_stop(
        &self,
        id: &str,
        (from, to): (&RemotePath, &RemotePath),
        op_id: &str,
    ) -> Result<(), ProviderError> {
        let home = Home {
            path: from.as_str().to_string(),
            folder_id: self.folder_that_the_engine_knows(from)?,
        };
        let asked = Asked {
            op_id: op_id.to_string(),
            folder_id: self.folder_that_the_engine_knows(to)?,
        };
        self.landings.note_no_answer(op_id);
        let record = self.move_record(id, home, asked, None)?;
        deletion_checks::begin_after_a_stop(&self.moves, record)
    }

    /// The record of the object `id` with `asked` as its newest move. The moves of
    /// an open record of the object stay on it.
    fn move_record(
        &self,
        id: &str,
        home: Home,
        asked: Asked,
        tag: Option<&str>,
    ) -> Result<DriveMove, ProviderError> {
        let open = {
            let open = deletion_checks::lock(&self.moves);
            open.records()
                .map(DriveMove::moved)
                .find(|open| open.id == id)
                .cloned()
        };
        let (moves, ways_home) = open.map_or((Vec::new(), 0), |open| (open.moves, open.ways_home));
        let moved = Moved {
            root_id: self.require_root_id()?,
            id: id.to_string(),
            home,
            moves,
            ways_home,
            noted_at_ms: super::epoch_millis_now(),
        };
        Ok(moved.with_a_move(asked, tag))
    }

    /// Looks at the object of each move that is due, up to the budget of one poll, and
    /// puts what is misplaced where it belongs. The answer names those objects.
    pub(super) fn settle_move_checks(&self) -> BTreeSet<String> {
        let mut misplaced = Vec::new();
        deletion_checks::settle(&self.moves, |record| {
            self.look_at_what_moved(record, &mut misplaced)
        });
        let mut named = BTreeSet::new();
        for one in misplaced {
            named.insert(one.object.id.clone());
            if let Err(error) = self.put_where_it_belongs(&one) {
                logging::debug(
                    "Could not put an object of a late move where it belongs yet",
                    &[("error", error.message.clone())],
                );
                // A request home counts itself before it goes out. A read that fails counts
                // only when Drive refuses it for good: a bad connection spends no tries.
                let refused = u32::from(!deletion_checks::waits_for_the_cloud(&error));
                let tries = one.moved.ways_home + refused;
                deletion_checks::rest_after_a_failure(&self.moves, &one.object.id, |record| {
                    let mut moved = record.moved().clone();
                    moved.ways_home = moved.ways_home.max(tries);
                    let doubled = 1_u32.checked_shl(moved.ways_home.saturating_sub(1));
                    let rest = FIRST_REST.saturating_mul(doubled.unwrap_or(u32::MAX));
                    (moved.within_the_store(Some(&one.op_id)), rest)
                });
            }
        }
        named
    }

    /// The feed shows `changes`. Looks at each object that has the tag of a move on its
    /// record there: that move landed, and a look takes it off the record. Another change
    /// of an object costs no look. So a move has two looks at most, one after its lost
    /// answer and one when it landed. A newer request of the object can add one, and the
    /// record has one more at its end.
    pub(super) fn look_at_moves_that_landed(&self, changes: &[GdChange]) -> BTreeSet<String> {
        let landed: BTreeSet<&str> = {
            let moves = deletion_checks::lock(&self.moves);
            let shown = |record: &DriveMove| {
                let moved = record.moved();
                let of_it = changes.iter().find(|change| {
                    change.file_id == moved.id
                        && (change.file.as_ref()).is_some_and(|file| moved.made(file).is_some())
                });
                of_it.map(|change| change.file_id.as_str())
            };
            moves.records().filter_map(shown).collect()
        };
        if !deletion_checks::look_again_at(&self.moves, |id| landed.contains(id)) {
            return BTreeSet::new();
        }
        self.settle_move_checks()
    }

    fn look_at_what_moved(
        &self,
        record: &DriveMove,
        misplaced: &mut Vec<Misplaced>,
    ) -> Result<Look<DriveMove>, ProviderError> {
        let moved = record.moved();
        let root_id = self.require_root_id()?;
        if moved.root_id != root_id {
            // Vapor writes nothing outside the cloud folder that the profile syncs.
            return Ok(Look::Ended);
        }
        let url = format!(
            "{API_BASE}/files/{}?fields={FILE_FIELDS},explicitlyTrashed",
            moved.id
        );
        let object: GdFile = match self.api_json("GET", url, None) {
            Err(error) if error.kind == ProviderErrorKind::NotFound => return Ok(Look::Ended),
            object => object?,
        };
        let mut left = moved.clone();
        let made = moved.made(&object).map(|made| left.moves.remove(made));
        let goes_on = |left: Moved| match left.moves.is_empty() {
            true => Look::Ended,
            false => Look::GoesOnAs(left.within_the_store(None)),
        };
        if object.explicitly_trashed {
            // Somebody removed it. A move that lands later takes it out again.
            return Ok(goes_on(left));
        }
        let Some(is_in) = object.parents.first() else {
            return Ok(goes_on(left));
        };
        let home = match (self.handle().place_of_folder(is_in, &root_id)?, &made) {
            (FolderPlace::UnderTheRoot(folder), made) => {
                left.home = Home {
                    path: match folder.is_empty() {
                        true => object.name.clone(),
                        false => format!("{folder}/{}", object.name),
                    },
                    folder_id: Some(is_in.clone()),
                };
                if made.is_none() || self.free_name(is_in, &object, &object.name)? == object.name {
                    return Ok(goes_on(left));
                }
                left.home
            }
            (FolderPlace::InTheTrash, Some(made)) if made.can_name(is_in) => left.home,
            // It went to the trash by another act, or it is where a person put it.
            _ => return Ok(goes_on(left)),
        };
        if moved.ways_home >= WAYS_HOME_MAX {
            record.log_the_end(&format!("{WAYS_HOME_MAX} tries to put it back failed"));
            return Ok(Look::Ended);
        }
        misplaced.push(Misplaced {
            op_id: object.tag().unwrap_or_default().to_string(),
            object,
            moved: Moved {
                home,
                ..moved.clone()
            },
        });
        Ok(Look::HasWork)
    }

    /// Moves an object into its folder at home. When that one left too, the folder that
    /// its path names now takes it, made again when there is none. When another object
    /// has its name there, it gets the name of a copy.
    fn put_where_it_belongs(&self, misplaced: &Misplaced) -> Result<(), ProviderError> {
        let Misplaced {
            object,
            op_id,
            moved,
        } = misplaced;
        let sync_path = |path: String| {
            RemotePath::new(path)
                .map_err(|error| ProviderError::permanent(format!("no sync path: {error}")))
        };
        let home = sync_path(moved.home.path.clone())?;
        let folder = match &moved.home.folder_id {
            Some(folder) if (self.handle()).folder_is_under_the_root(folder, &moved.root_id)? => {
                folder.clone()
            }
            _ => self.folder_made_again(&folder_of(&home))?,
        };
        let name = self.free_name(&folder, object, home.file_name().unwrap_or(&object.name))?;
        let to = match folder_of(&home).as_str() {
            "" => name.clone(),
            above => format!("{above}/{name}"),
        };
        let first = move_before(op_id).unwrap_or(op_id);
        let now = super::epoch_millis_now();
        let op_id = format!("{first}{HOME_MARK}{now}");
        // No folder at home: when the object is in the trash with the one of now, it did
        // not go there by somebody's act on it.
        let record = Moved {
            home: Home {
                path: to.clone(),
                folder_id: None,
            },
            ways_home: moved.ways_home + 1,
            noted_at_ms: now,
            ..moved.clone()
        };
        let asked = Asked {
            op_id: op_id.clone(),
            folder_id: Some(folder.clone()),
        };
        // The object and the folder it goes into are not taken out meanwhile.
        let _open = OpenUpload::begin(&self.twins, Some(&object.id), Some(&folder))?;
        let check = OpenCheck::begin(&self.moves, record.with_a_move(asked, object.tag()))?;
        let check = self.send_the_move(object, (&folder, &name), &op_id, Some(OpenMove(check)))?;
        self.evict_path(home.as_str());
        let is_there = (self.landings).is_there(&self.handle(), &folder, &moved.root_id)?;
        if !is_there {
            // The next poll finds it in the trash, and looks for its folder again.
            return Ok(());
        }
        self.landings.note_outcome(&op_id);
        if let Some(check) = check {
            check.landed(&sync_path(to)?, &folder, Some(&misplaced.op_id));
        }
        logging::info(
            "Put an object of Google Drive where it belongs: a move of this device had taken it into a folder that left, or to a name that is in use",
            &[("path", home.as_str().to_string()), ("name", name)],
        );
        Ok(())
    }
}
