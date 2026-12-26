//! What real tools do with many files, against a Google Drive in memory.
//!
//! The daemon runs with the real provider and with its worker threads. Each
//! request of a worker waits at a gate, and a seed says which one goes on
//! next, when the clock moves, and what the user and another device change in
//! between. So two requests overlap as they do on a network, and a seed gives
//! the same order again.
//!
//! After the work both sides come to rest. Then no content is gone that nobody
//! removed or replaced, and both sides hold the same.

use super::*;
use md5::Digest;
use serde_json::{Value, json};
use std::collections::{BTreeSet, VecDeque};
use std::sync::Condvar;
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread::ThreadId;
use vapor_providers::GoogleDriveProvider;
use vapor_providers::http::{HttpRequest, HttpResponse, HttpTransport, HttpTransportError};

const FOLDER: &str = "application/vnd.google-apps.folder";
const MY_DRIVE: &str = "my-drive";
const ROOT: &str = "id-vapor";
const API: &str = "https://www.googleapis.com/drive/v3/";
/// How long after a folder what it held in the trash comes out of it. Measured: one to two
/// seconds.
const COMES_BACK_AFTER_MS: u64 = 1_500;
const UPLOAD: &str = "https://www.googleapis.com/upload/drive/v3/";

/// Names a file with the words of one run on each line, to run each of them in
/// [`ORDERS`] orders: `tests/drive_model_red_runs.txt` has each one that was red once.
/// With `3/10` in the other variable, each line runs only in the fourth of ten orders, the
/// fourteenth, and so on. So ten machines share the orders, and a slow one does fewer when
/// [`SECONDS`] ends all of them together.
const LIST: &str = "VAPOR_DRIVE_MODEL_LIST";
const LIST_PART: &str = "VAPOR_DRIVE_MODEL_LIST_PART";
/// The kinds of a fault of Vapor that is known and open: a move can take the cloud object of
/// an equal file. A run with no other kind counts on its own and is not red.
///
/// After a rename by the user, a file has the object of an equal one.
const SWAPPED: &str = "SWAPPED";
/// One of the two equal files is in the trash of this device, and the text of both stands
/// on both sides.
const TRASHED: &str = "TRASHED";
/// How many red runs of one program with one kind of fault, and with one missing text, tell
/// all that happened.
const TOLD_IN_FULL: usize = 3;
/// How many seeds run when no variable says it, as in Tier 1.
const SEEDS_IN_TIER_1: u64 = 8;
const SEEDS: &str = "VAPOR_DRIVE_MODEL_SEEDS";
/// Runs seeds for that many seconds, from [`SEED`] on, on [`THREADS`] threads.
const SECONDS: &str = "VAPOR_DRIVE_MODEL_SECONDS";
const SEED: &str = "VAPOR_DRIVE_MODEL_SEED";
/// In how many orders the requests of each seed run. Without it, in one.
const ORDERS: &str = "VAPOR_DRIVE_MODEL_ORDERS";
const THREADS: &str = "VAPOR_DRIVE_MODEL_THREADS";
/// The words of a report, to run [`RUNS`] times.
const REPLAY: &str = "VAPOR_DRIVE_MODEL_REPLAY";
const RUNS: &str = "VAPOR_DRIVE_MODEL_RUNS";
/// Each file counts, also when its content is in another file or in the trash
/// of Vapor.
const STRICT: &str = "VAPOR_DRIVE_MODEL_STRICT";
/// A file that is old until the next whole scan is a finding too.
const LATE: &str = "VAPOR_DRIVE_MODEL_LATE";
/// Each seed has requests that fail, and one in this many writes loses its answer
/// or lands late. Without it, a third of the seeds has such requests, and there one
/// in 12 of all requests fails in some way.
const FAULTS: &str = "VAPOR_DRIVE_MODEL_FAULTS";
/// In one of this many seeds this device is away for hours. Without it, in none.
const AWAY: &str = "VAPOR_DRIVE_MODEL_AWAY";
/// In one of this many seeds each upload goes in two requests, as a large file does:
/// one opens it, and one brings the content. Without it, in none.
const PARTS: &str = "VAPOR_DRIVE_MODEL_PARTS";
/// In one of this many seeds the user also saves one file two or three times, and gives
/// it another name, with other work, a stop, or an absence in between. Without it, in none.
const AGAIN: &str = "VAPOR_DRIVE_MODEL_AGAIN";
/// In one of this many seeds a person also works on the web page of Google Drive, where
/// two files or folders can have one name: see [`Page`]. Without it, in none.
const PAGE: &str = "VAPOR_DRIVE_MODEL_PAGE";
/// In one of this many seeds the user also makes an empty folder in one of the folders.
/// Without it, in none.
const EMPTY: &str = "VAPOR_DRIVE_MODEL_EMPTY";
/// In one of this many seeds the user writes a file, and in the same moment somebody gives a
/// file with the same text its name, on the web page. Often that file leaves the name later.
/// It happens in a folder of its own. Without it, in none.
const EQUAL: &str = "VAPOR_DRIVE_MODEL_EQUAL";
const THE_EQUAL: &str = "the one text of two";
/// In one of this many seeds the user gives one file other names, makes new files at the old
/// ones, and hides a name with a rule, while another device gives the file a hidden name or
/// takes it out. Two of eight are the orders that a review found. Without it, in none.
const HIDE: &str = "VAPOR_DRIVE_MODEL_HIDE";
const RULES: &str = ".vaporignore";
/// In one of this many seeds the user saves, moves, and moves back a few files of a folder of
/// their own. Some have the same text, some saves keep the old date, and the watcher can tell
/// of an old write with a rename, as macOS does. Without it, in none.
const MOVES: &str = "VAPOR_DRIVE_MODEL_MOVES";
/// Of this many seeds only the programs in which the user saves a file that the other
/// device saves with a backup.
const BACKUPS: &str = "VAPOR_DRIVE_MODEL_BACKUPS";

// -- Google Drive in memory ---------------------------------------------

#[derive(Clone, Debug)]
struct Object {
    id: String,
    name: String,
    parent: String,
    folder: bool,
    body: Vec<u8>,
    properties: BTreeMap<String, String>,
    made_ms: u64,
    changed_ms: u64,
    /// In the trash by a request for this object.
    trashed: bool,
    /// Deleted for good. It stays in the book as one in the trash, and no request finds it.
    is_no_more: bool,
    /// Somebody locked it: it takes no new content and no new name.
    is_locked: bool,
    /// A document of Google, or a shortcut: it has no bytes, and no device syncs it.
    document: Option<&'static str>,
    /// The name that it got when it was made. Measured: a new name leaves it as it is.
    first_name: String,
    /// The versions, the oldest first: id, content, time.
    versions: Vec<(String, Vec<u8>, u64)>,
}

#[derive(Default)]
struct Book {
    now_ms: u64,
    began_ms: u64,
    next_id: u64,
    /// The last time that an object got: no two get the same one.
    last_ms: u64,
    objects: BTreeMap<String, Object>,
    /// Each change: the time from which the feed shows it, and the object.
    log: Vec<(u64, String)>,
    /// How long the feed can take to show a change.
    lag_ms: u64,
    lags: Rng,
    /// How long what a folder in the trash holds still reads as live.
    marks_after_ms: u64,
    /// Whether the provider sends each file in parts, and what each such upload is.
    in_parts: bool,
    in_work: Vec<InParts>,
    /// How long this device was away. The ledger does not count that time.
    away_ms: u64,
    /// How long it slept.
    slept_ms: u64,
    /// What the feed knows no more: Google Drive answers 410 for a place before it.
    feed_from: usize,
    /// When each object went to the trash by a request for it.
    gone_at: BTreeMap<String, u64>,
    /// When Vapor put an object into the trash.
    put_away: BTreeMap<String, u64>,
    /// What went to the trash by a request of its own, and comes out of it because its
    /// folder did, and when.
    comes_back: Vec<(u64, String)>,
    /// What the daemon asked for that changed something, for a report.
    writes: Vec<String>,
    unknown: Vec<String>,
    /// The objects that another device made a backup: the id, the name, and the content
    /// at that moment.
    backups: Vec<(String, String, Vec<u8>)>,
    ledger: Ledger,
    /// How much of the feed the daemon has taken: it asks for what comes after.
    feed_taken: usize,
}

pub(super) struct Drive {
    book: Mutex<Book>,
    gate: Gate,
    /// What it does later: the time, and the request.
    late: Mutex<Vec<(u64, HttpRequest)>>,
}

fn md5_of(body: &[u8]) -> String {
    let digest = md5::Md5::digest(body);
    digest.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// The time in the form of the header that each answer of Google Drive has.
fn http_date(ms: u64) -> String {
    let text = rfc3339(ms);
    let month: usize = text[5..7].parse().expect("a month");
    let month = &"JanFebMarAprMayJunJulAugSepOctNovDec"[month * 3 - 3..month * 3];
    let day = (ms / 86_400_000 % 7) as usize * 3;
    let day = &"ThuFriSatSunMonTueWed"[day..day + 3];
    let (year, of_month, time) = (&text[..4], &text[8..10], &text[11..19]);
    format!("{day}, {of_month} {month} {year} {time} GMT")
}

/// A time as Google Drive writes it.
fn rfc3339(ms: u64) -> String {
    let (days, rest) = ((ms / 86_400_000) as i64, ms % 86_400_000);
    // The civil date of a count of days, for the proleptic calendar.
    let shifted = days + 719_468;
    let era = shifted.div_euclid(146_097);
    let of_era = shifted.rem_euclid(146_097);
    let year_of_era = (of_era - of_era / 1_460 + of_era / 36_524 - of_era / 146_096) / 365;
    let of_year = of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let shifted_month = (5 * of_year + 2) / 153;
    let day = of_year - (153 * shifted_month + 2) / 5 + 1;
    let month = if shifted_month < 10 {
        shifted_month + 3
    } else {
        shifted_month - 9
    };
    let year = year_of_era + era * 400 + i64::from(month <= 2);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}.{:03}Z",
        rest / 3_600_000,
        rest / 60_000 % 60,
        rest / 1_000 % 60,
        rest % 1_000
    )
}

impl Book {
    /// Forgets the names and the objects of more than half a minute ago. Else an
    /// absence keeps them, because its hours do not count.
    fn forgets_what_is_old(&mut self) {
        let now = self.awake_ms();
        let is_new = |at_ms: u64| now < at_ms + 30_000;
        self.ledger.renames.retain(|(_, at_ms, ..)| is_new(*at_ms));
        self.put_away.retain(|_, at_ms| is_new(*at_ms));
        for before in self.ledger.before.values_mut() {
            before.retain(|(at_ms, ..)| is_new(*at_ms));
        }
    }

    /// The time of the provider.
    fn ahead(&self) -> vapor_providers::time::Ahead {
        vapor_providers::time::Ahead {
            by: Duration::from_millis(self.now_ms - self.began_ms),
            asleep: Duration::from_millis(self.slept_ms),
        }
    }

    /// The time without the hours in which this device was away. The ledger goes by
    /// it: nothing that it waits for can happen in those.
    fn awake_ms(&self) -> u64 {
        self.now_ms - self.away_ms
    }

    fn is_in_the_trash(&self, id: &str) -> bool {
        self.is_trashed(id) || self.path_of(id).is_none()
    }

    /// Whether Google Drive has it in the trash. One in another place of My Drive is not.
    fn is_trashed(&self, id: &str) -> bool {
        let mut at = self.objects.get(id);
        while let Some(object) = at {
            if object.trashed {
                return true;
            }
            at = self.objects.get(&object.parent);
        }
        false
    }

    /// Whether Vapor put the object, or a folder above it, into the trash less than
    /// a minute ago.
    fn vapor_can_take_it_out(&self, id: &str) -> bool {
        let mut at = Some(id);
        while let Some(object) = at.and_then(|id| self.objects.get(id)) {
            if object.trashed {
                let put_away = self.put_away.get(&object.id);
                return put_away.is_some_and(|at_ms| self.awake_ms() < at_ms + 60_000);
            }
            at = Some(&object.parent);
        }
        false
    }

    /// What a read says, which is behind for what a folder in the trash holds.
    fn reads_as_trashed(&self, id: &str) -> bool {
        if self.marks_after_ms == 0 || self.objects[id].trashed {
            return self.is_trashed(id);
        }
        let mut at = self.objects.get(id);
        while let Some(object) = at {
            let gone_at = self.gone_at.get(&object.id).copied().unwrap_or_default();
            if object.trashed && self.now_ms >= gone_at + self.marks_after_ms {
                return true;
            }
            at = self.objects.get(&object.parent);
        }
        false
    }

    /// The path of an object under the cloud folder, also of one in the trash.
    fn path_of(&self, id: &str) -> Option<String> {
        let mut names = Vec::new();
        let mut at = id;
        while at != ROOT {
            let object = self.objects.get(at)?;
            names.push(object.name.as_str());
            at = &object.parent;
        }
        names.reverse();
        Some(names.join("/"))
    }

    /// The file of the ledger that the user has at `path` with the content `body`.
    fn file_at(&self, path: &str, body: &[u8]) -> Option<usize> {
        let object = self.at(path);
        let there = object.and_then(|id| self.ledger.there.get(&id));
        let here = self.ledger.here.get(path);
        let [here, there] = [here, there].map(|file| self.ledger.known(file, body));
        // A file that came from the cloud stands in no step of the user.
        here.or(there).or_else(|| self.ledger.last_at(path, body))
    }

    /// Notes which file each object holds at its place now.
    fn note_the_places(&mut self) {
        let files = self.ledger.there.iter();
        let places: Vec<(String, usize)> = files
            .filter(|(id, _)| !self.is_in_the_trash(id))
            .filter_map(|(id, file)| Some((self.path_of(id)?, *file)))
            .collect();
        for (path, file) in places {
            let body = self.ledger.files[file].0.clone();
            self.ledger.was_at.insert((path, body), file);
        }
    }

    /// Two files with one content stand at one path on the two sides. Vapor holds
    /// them as one from then on, so a file that is gone gives its place to the one
    /// that is not. Two that are not gone become one, but only when neither has
    /// another place. Otherwise the two only change their names.
    fn joins(&mut self, path: &str) {
        let Some(id) = self.at(path) else { return };
        let ledger = &self.ledger;
        let (Some(&here), Some(&there)) = (ledger.here.get(path), ledger.there.get(&id)) else {
            return;
        };
        if here == there || ledger.files[here].0 != ledger.files[there].0 {
            return;
        }
        // A file that a person removed on the other side gives way too: Vapor holds
        // the equal one for it.
        let gone = (
            ledger.files[here].1 || self.is_removed_there(here),
            ledger.files[there].1 || self.is_removed(there),
        );
        // A place that Vapor still has to empty is none.
        let user_has_the_other =
            self.is_here(there, Some(path)) && !self.has_only_old_places(there, &id);
        let user_has_it_twice = self.is_here(here, Some(path));
        let other_object = self.object_with(here, Some(&id));
        let other_object_of_there = self.object_with(there, Some(&id)).is_some();
        let ledger = &mut self.ledger;
        match (gone, user_has_the_other, other_object) {
            ((true, true), ..) => {}
            ((true, false), ..) | ((false, false), false, Some(_)) => {
                if gone.0 && !ledger.files[here].1 {
                    let why = format!("the other device removed it, and {id} is there");
                    ledger.is_gone(Some(here), &why);
                }
                ledger.here.insert(path.to_string(), there);
                ledger.says(there, format!("{path} here has it, and not file {here}"));
            }
            ((false, true), ..) => {
                if !ledger.files[there].1 {
                    ledger.is_gone(
                        Some(there),
                        &format!("the user removed it, and {id} goes on"),
                    );
                }
                ledger.says(here, format!("{id} at {path} has it, and not file {there}"));
                ledger.there.insert(id, here);
            }
            (_, true, other) => {
                ledger.says(here, format!("{id} at {path} has it, and not file {there}"));
                ledger.there.insert(id, here);
                if let Some(other) = other {
                    ledger.says(there, format!("{other} has it, and not file {here}"));
                    ledger.there.insert(other, there);
                }
            }
            (_, false, None) if other_object_of_there => {
                ledger.says(here, format!("{id} at {path} has it, and not file {there}"));
                ledger.there.insert(id, here);
            }
            (_, false, None) if user_has_it_twice => {
                ledger.here.insert(path.to_string(), there);
                ledger.says(there, format!("{path} here has it, and not file {here}"));
            }
            (_, false, None) => {
                ledger.is_gone(Some(there), &format!("one with file {here} at {path}"));
                ledger.there.insert(id, here);
            }
        }
    }

    /// Whether the user has the file at a path other than `path`, or an object
    /// other than `id` holds it. A file that stands somewhere is not gone.
    fn stands(&self, file: usize, path: Option<&str>, id: Option<&str>) -> bool {
        self.is_here(file, path) || self.object_with(file, id).is_some()
    }

    /// Whether the user has the file at another path than `path`. A path from which
    /// the other device took this file counts no more: Vapor still has to empty it.
    fn is_here(&self, file: usize, path: Option<&str>) -> bool {
        let body = &self.ledger.files[file].0;
        let is_left = |at: &String| {
            let now = self.at(at);
            let is_back = now.is_some_and(|id| self.objects[&id].body == *body);
            let act = self.ledger.left_there.get(&(at.clone(), body.clone()));
            !is_back && act.is_some_and(|act| act.file == Some(file) && !act.copied)
        };
        let mut here = self.ledger.here.iter();
        here.any(|(at, held)| *held == file && Some(at.as_str()) != path && !is_left(at))
    }

    /// Whether the user removed the file, and has it nowhere. The cloud can still have
    /// it, until Vapor carries the removal.
    fn is_removed(&self, file: usize) -> bool {
        let mut removals = self.ledger.left_here.values().filter(|act| !act.moved);
        removals.any(|act| act.file == Some(file)) && !self.is_here(file, None)
    }

    /// Whether the other device removed the file, and the cloud has it nowhere. This
    /// device can still have it, until Vapor carries the removal.
    fn is_removed_there(&self, file: usize) -> bool {
        let mut removals = self.ledger.left_there.values().filter(|act| !act.moved);
        removals.any(|act| act.file == Some(file)) && self.object_with(file, None).is_none()
    }

    /// Another object than `id` that holds the file. An object at a place from
    /// which the user took this file counts no more: Vapor still has to empty it.
    fn object_with(&self, file: usize, id: Option<&str>) -> Option<String> {
        let body = &self.ledger.files[file].0;
        let is_left = |object: &str| {
            let path = self.path_of(object).unwrap_or_default();
            let is_back = self
                .ledger
                .known(self.ledger.here.get(&path), body)
                .is_some();
            let act = self.ledger.left_here.get(&(path, body.clone()));
            !is_back && act.is_some_and(|act| act.file == Some(file) && !act.copied)
        };
        let mut there = self.ledger.there.iter();
        let found = there.find(|(object, held)| {
            **held == file
                && Some(object.as_str()) != id
                && !self.is_in_the_trash(object)
                && !is_left(object)
        });
        found.map(|(object, _)| object.clone())
    }

    /// The person of the side `who` copied a file that was at `from`.
    fn is_a_copy(&mut self, who: Who, copy: usize, original: Option<usize>, from: &str) {
        if let Some(original) = original.filter(|original| *original != copy) {
            self.ledger.touched.extend([copy, original]);
            let of = (who, original, from.to_string());
            self.ledger.copies.insert(copy, of);
        }
    }

    /// The person of the side `who` gave `file` the name `path`. When it is a copy that
    /// this person made of the file that was there, and that side has the file nowhere
    /// else, it is that file again: a tool copies a folder, removes it, and puts the copy
    /// in its place. So this person removed nothing. When another device removed the
    /// file, and Vapor did not carry that yet, it holds for a copy of the user too.
    fn is_the_original_again(&mut self, who: Who, file: usize, path: &str) {
        let of = self.ledger.copies.get(&file).cloned();
        let Some((_, original, _)) = of.filter(|of| of.0 == who && of.2 == path) else {
            return;
        };
        let stands = match who {
            Who::Here => {
                let came_down = self.ledger.came_down.contains(&original);
                came_down || self.ledger.here.values().any(|held| *held == original)
            }
            Who::Cloud => {
                // The user has the file at this very place, and Vapor put its object back to
                // an old one for a moment.
                let is_its_place = self.ledger.here.get(path) == Some(&original);
                let mut held = self.ledger.there.iter();
                held.any(|(id, held)| {
                    let is_put_back = is_its_place && self.ledger.by_vapor.contains(id);
                    *held == original && !self.is_in_the_trash(id) && !is_put_back
                })
            }
        };
        if stands {
            return;
        }
        let ledger = &mut self.ledger;
        // Vapor can know the object by its own name. In this place it does not yet.
        let held = ledger.there.iter().filter(|(_, held)| **held == file);
        let objects: Vec<String> = held.map(|(id, _)| id.clone()).collect();
        for id in objects.iter().filter(|_| who == Who::Cloud) {
            ledger.may_go.remove(id);
            ledger.put_back.insert(id.clone());
        }
        let is_another = |act: &Act| act.file != Some(original);
        match who {
            Who::Here => ledger.left_here.retain(|_, act| is_another(act)),
            Who::Cloud => {
                ledger.left_there.retain(|_, act| is_another(act));
                ledger.left_in.retain(|_, act| is_another(act));
            }
        }
        let held = ledger.here.values_mut().chain(ledger.there.values_mut());
        let held = held.chain(ledger.was_at.values_mut());
        held.filter(|held| **held == file)
            .for_each(|held| *held = original);
        let acts = ledger.left_here.values_mut();
        let acts = acts.chain(ledger.left_there.values_mut());
        let acts = acts.chain(ledger.left_in.values_mut());
        acts.filter(|act| act.file == Some(file))
            .for_each(|act| act.file = Some(original));
        ledger.is_gone(
            Some(file),
            &format!("it is file {original} again, at {path}"),
        );
        ledger.removed_by.remove(&(who, original));
        // A removal in the cloud takes only the object that Vapor knows, so a copy that
        // another device puts there comes back one time.
        let is_removed = ledger.removed_by.contains(&(Who::Cloud, original));
        match who == Who::Here && is_removed {
            true => ledger.is_gone(Some(original), "the person of the other side removed it"),
            false => ledger.is_back(original),
        }
    }

    /// The person of the side `who` gave `file` the name `path`, where `before` with the
    /// same text was. When that side has `before` at another place now, the two trade
    /// their places: nobody can tell two equal files apart, so a swap of them changes
    /// nothing at either name.
    /// For the other device, `object` is the one that got the name: two objects can have
    /// one name.
    fn trades_its_place(
        &mut self,
        (who, object): (Who, Option<&String>),
        file: usize,
        path: &str,
        before: Option<usize>,
    ) {
        let Some(before) = before.filter(|before| *before != file) else {
            return;
        };
        let body = self.ledger.files[file].0.clone();
        if self.ledger.files[before].0 != body {
            return;
        }
        let place = match who {
            Who::Here => {
                let mut held = self.ledger.here.iter();
                let place = held.find(|(at, held)| **held == before && *at != path);
                let place = place.map(|(at, _)| at.clone());
                if let Some(place) = &place {
                    self.ledger.here.insert(place.clone(), file);
                    self.ledger.here.insert(path.to_string(), before);
                }
                place
            }
            Who::Cloud => {
                let this = object.cloned();
                let mut held = self.ledger.there.iter();
                let object = held.find(|(id, held)| {
                    **held == before && Some(*id) != this.as_ref() && !self.is_in_the_trash(id)
                });
                let object = object.map(|(id, _)| id.clone());
                object.zip(this).and_then(|(object, this)| {
                    self.ledger.there.insert(object.clone(), file);
                    self.ledger.there.insert(this, before);
                    self.path_of(&object)
                })
            }
        };
        if let Some(place) = place {
            self.ledger.was_at.insert((place, body.clone()), file);
            self.ledger.was_at.insert((path.to_string(), body), before);
            self.ledger.traded.extend([(file, before), (before, file)]);
            let what = format!("it is as if file {before} was at {path} again");
            self.ledger.says(file, what);
        }
    }

    /// The files of the user that have the cloud object of an equal file, which the user
    /// has too. A rename keeps the object, because the versions and the comments of a file
    /// belong to it. Copies, equal files that traded their places, and files that another
    /// device touched are left out: nobody can tell which object is theirs. So is a file
    /// whose own object is gone: Vapor can remove it before it knows of the new name, and
    /// then the file takes the object of an equal one. A new file at the old name of a
    /// renamed one keeps the object that it finds there, which this does not see.
    fn swapped_objects(&self) -> Vec<String> {
        let ledger = &self.ledger;
        let is_quiet = |file: &usize| {
            let mut traded = ledger.traded.iter();
            !ledger.touched.contains(file) && !traded.any(|(one, _)| one == file)
        };
        let here = ledger.here.iter().filter(|(_, file)| is_quiet(file));
        let own: Vec<(&String, &Vec<u8>, &String)> = here
            .filter_map(|(path, file)| {
                let body = &ledger.files[*file].0;
                Some((path, body, ledger.own.get(file)?))
            })
            .collect();
        let of_another = |(path, body, object): &(&String, &Vec<u8>, &String)| {
            let id = self.at(path).filter(|id| id != *object)?;
            let mut equal = own.iter().filter(|(_, other, _)| other == body);
            let (other, ..) = equal.find(|(.., object)| **object == id)?;
            let stands = !self.is_in_the_trash(object);
            stands.then(|| format!("{SWAPPED}: {path} has {id}, the object of {other}"))
        };
        own.iter().filter_map(of_another).collect()
    }

    /// How many files with the content `body` stand nowhere, when a move of Vapor mixed up the
    /// object of each of them with the one of an equal file that still stands. When its
    /// answer is lost, that can read as the removal of one of the two. None when one of
    /// the files has another story.
    fn gave_their_object_away(&self, body: &[u8]) -> usize {
        let files = self.ledger.files.iter().enumerate();
        let equal = files.filter(|(_, (of, is_gone))| of == body && !is_gone);
        let stands = |file: usize| self.stands(file, None, None);
        let lost: Vec<usize> =
            (equal.map(|(file, _)| file).filter(|file| !stands(*file))).collect();
        let is_mixed_up = |file: &usize| {
            let mut pairs = self.ledger.gave_away.iter();
            pairs.any(|(one, other)| one == file && stands(*other) || other == file && stands(*one))
        };
        match lost.iter().all(is_mixed_up) {
            true => lost.len(),
            false => 0,
        }
    }

    /// The user takes the content `body` away from `path` on this device.
    fn user_takes(&mut self, path: &str, body: &[u8]) {
        self.joins(path);
        let file = self.file_at(path, body);
        self.ledger.here.remove(path);
        let last = file.filter(|file| !self.ledger.here.values().any(|held| held == file));
        self.ledger
            .removed_by
            .extend(last.map(|file| (Who::Here, file)));
        // As long as the cloud has the file, it is gone only when Vapor takes it
        // there too. The other device can have given it another place.
        let gone = file.filter(|file| !self.stands(*file, None, None));
        self.ledger
            .is_gone(gone, &format!("the user took it at {path}"));
        self.user_acts(path, body, Act::of_the_user(self.awake_ms(), file));
    }

    /// The user took `file` away from `path`. Vapor does the same in the cloud,
    /// at the path that the folder has there.
    fn user_acts(&mut self, path: &str, body: &[u8], act: Act) {
        for at in self.ledger.also_at(Who::Cloud, path, self.awake_ms()) {
            let copied = at != path;
            let act = Act { copied, ..act };
            copy_an_act(&mut self.ledger.left_here, (at, body.to_vec()), act);
        }
    }

    /// The user saves `body` at `path`, over `old`. The same text again makes no other
    /// file: Vapor has it as a file that did not change.
    fn user_saves(&mut self, path: &str, old: Option<Vec<u8>>, body: &[u8]) {
        if old.as_deref() == Some(body) {
            return;
        }
        if let Some(old) = old {
            self.user_takes(path, &old);
        }
        self.user_makes(path, body);
    }

    /// The file that a person writes at `path`. When Vapor took an equal one from there
    /// that nobody removed, the person puts that one back. One that was at another place
    /// too is a file of its own.
    fn written_at(&mut self, path: &str, body: &[u8]) -> usize {
        let at = (path.to_string(), body.to_vec());
        let was_at = &self.ledger.was_at;
        let is_lost = |file: &usize| {
            let mut places = was_at.iter().filter(|(_, held)| *held == file);
            let only_here = places.all(|((place, _), _)| place == path);
            only_here && !self.ledger.files[*file].1 && !self.stands(*file, None, None)
        };
        let last = was_at.get(&at).copied().filter(is_lost);
        last.unwrap_or_else(|| self.ledger.makes(body))
    }

    fn user_makes(&mut self, path: &str, body: &[u8]) {
        let file = self.written_at(path, body);
        self.user_has(path, file);
    }

    fn user_has(&mut self, path: &str, file: usize) {
        let body = self.ledger.files[file].0.clone();
        self.ledger.here.insert(path.to_string(), file);
        self.ledger.says(file, format!("the user has it at {path}"));
        self.ledger.was_at.insert((path.to_string(), body), file);
    }

    fn user_moves(&mut self, from: &str, to: &str, body: &[u8]) -> Option<usize> {
        self.joins(from);
        let file = self.file_at(from, body);
        self.ledger.here.remove(from);
        self.user_acts(from, body, Act::of_the_user(self.awake_ms(), file).a_move());
        if let Some(file) = file {
            // The other device can have taken the old place just before. The user
            // has the file, so it is gone only when Vapor takes it too.
            self.ledger.is_back(file);
            self.user_has(to, file);
        }
        file
    }

    /// The other device takes the content of the object `id` away.
    fn other_takes(&mut self, id: &str) {
        // It went to the trash before. A person took it then, or Vapor put it there.
        // For a moment Vapor can still take it out again.
        if self.is_in_the_trash(id) && !self.vapor_can_take_it_out(id) {
            return;
        }
        let path = self.path_of(id).unwrap_or_default();
        if self.at(&path).as_deref() == Some(id) {
            self.joins(&path);
        }
        let body = self.objects[id].body.clone();
        let there = self.ledger.known(self.ledger.there.get(id), &body);
        self.ledger.touched.extend(there);
        // As long as the user has the file, it is gone only when Vapor takes it
        // there too. The user can have given it another place.
        let stands = there.is_some_and(|file| self.stands(file, None, Some(id)));
        if self.objects[id].trashed && stands {
            return;
        }
        let mut others = self.ledger.there.iter().filter(|(other, _)| *other != id);
        let last = there.filter(|file| {
            !others.any(|(other, held)| held == file && !self.is_in_the_trash(other))
        });
        self.ledger
            .removed_by
            .extend(last.map(|file| (Who::Cloud, file)));
        let act = Act::of_the_other_device(there);
        let why = format!("the other device took {id} at {path}");
        self.ledger.is_gone(there.filter(|_| !stands), &why);
        // An act on the object before this one goes on with it.
        for ((of, _), before) in &mut self.ledger.left_in {
            if of == id {
                *before = Act::of_the_other_device(before.file);
            }
        }
        self.ledger
            .left_in
            .insert((id.to_string(), body.clone()), act);
        let before = self.ledger.before.get(id).into_iter().flatten();
        let before = before.filter(|(at_ms, ..)| self.awake_ms() < at_ms + 60_000);
        let before = before.map(|(_, path, body)| (path.clone(), body.clone()));
        let left: Vec<_> = before.chain([(path.clone(), body.clone())]).collect();
        for (old_path, old_body) in left {
            for at in self.ledger.also_at(Who::Here, &old_path, self.awake_ms()) {
                let copied = at != path || old_body != body;
                let act = Act { copied, ..act };
                copy_an_act(&mut self.ledger.left_there, (at, old_body.clone()), act);
            }
        }
    }

    /// The other device gives the object `id`, and what is in it, another place.
    fn other_moves(&mut self, id: &str) {
        for each in self.tree(id) {
            let path = self.path_of(&each).unwrap_or_default();
            if self.at(&path).as_deref() == Some(&each) {
                self.joins(&path);
            }
            self.ledger.by_vapor.remove(&each);
            let object = &self.objects[&each];
            if !object.folder && !self.is_in_the_trash(&each) {
                let file = self.ledger.there.get(&each).copied();
                // The user can have taken the old place just before. The cloud has
                // the file, so it is gone only when Vapor takes it too.
                if let Some(file) = file {
                    self.ledger.touched.insert(file);
                    self.ledger.is_back(file);
                    self.ledger
                        .says(file, format!("the other device moves {each}"));
                }
                let act = Act::of_the_other_device(file).a_move();
                let body = object.body.clone();
                // The user can have given the folder another name just before.
                for at in self.ledger.also_at(Who::Here, &path, self.awake_ms()) {
                    let copied = at != path;
                    let act = Act { copied, ..act };
                    copy_an_act(&mut self.ledger.left_there, (at, body.clone()), act);
                }
            }
        }
    }

    fn other_makes(&mut self, id: &str) {
        let body = self.objects[id].body.clone();
        let path = self.path_of(id).unwrap_or_default();
        let file = self.written_at(&path, &body);
        let own = self.ledger.own.entry(file);
        own.or_insert_with(|| id.to_string());
        self.ledger.there.insert(id.to_string(), file);
        self.ledger
            .says(file, format!("the other device has it as {id} at {path}"));
        self.note_the_places();
    }

    /// Vapor changes the object `id`. Notes what it takes away from each place: not from
    /// one that the other device had emptied before.
    fn vapor_changes(&mut self, id: &str, change: impl FnOnce(&mut Object)) {
        let is_at = |book: &Self, path: &str, id: &str| book.at(path).as_deref() == Some(id);
        let mut places = Vec::new();
        for each in self.tree(id) {
            let path = self.path_of(&each).unwrap_or_default();
            if is_at(self, &path, &each) {
                places.push((each, path));
            }
        }
        change(self.objects.get_mut(id).expect("the object"));
        for (each, path) in places {
            if !is_at(self, &path, &each) {
                let body = self.objects[&each].body.clone();
                self.ledger.taken.insert((path, body));
            }
        }
    }

    /// Vapor sent the content of the object `id`, so it knows the object.
    fn sent(&mut self, id: &str) {
        let path = self.path_of(id).unwrap_or_default();
        let known = self.ledger.may_go.entry(id.to_string()).or_default();
        known.insert(path);
    }

    /// Vapor put the object `id` into the trash. The user took that content away
    /// from that path, so the removal takes an equal copy along.
    fn vapor_removed(&mut self, id: &str) {
        let body = self.objects[id].body.clone();
        let path = self.path_of(id).unwrap_or_default();
        self.follows_the_user(id, path.clone(), body.clone(), false);
        // An act is over when Vapor removed the very file of it, or an equal one in its
        // place. One that comes there after that is another one. After a save, Vapor can
        // save over an equal one again.
        let Some(file) = self.ledger.known(self.ledger.there.get(id), &body) else {
            return;
        };
        self.ledger.ends_the_move(&path, &body, file);
        if !self.stands(file, None, Some(id)) {
            let kept = self.files_in_the_cloud();
            let acts = &mut self.ledger.left_here;
            // An act on another text there stays as long as the cloud has its file.
            acts.retain(|(at, of), act| {
                let is_there = act.file.is_some_and(|file| kept.contains(&file));
                let is_another = *at != path || *of != body && is_there;
                is_another && (act.moved || act.file != Some(file))
            });
        }
    }

    /// Vapor replaced or removed the content `body` of the object `id` at `path`.
    /// When the user took that content away from there, that was the act of the
    /// user, also when an equal copy stood there by then.
    fn follows_the_user(&mut self, id: &str, path: String, body: Vec<u8>, is_a_save: bool) {
        let Some(file) = self.ledger.known(self.ledger.there.get(id), &body) else {
            return;
        };
        let acts = &self.ledger.left_here;
        let at = (path.clone(), body);
        let act = acts.get(&at);
        if self.stands(file, None, Some(id)) {
            let of_the_user = act.is_some_and(|act| !act.moved && act.file == Some(file));
            if of_the_user && self.has_only_old_places(file, id) {
                self.ledger.only_old.insert(file);
            }
            return;
        }
        // The other device can have put an equal copy in the place of the object that the
        // index has. After Vapor took one away from there, an equal one is another file.
        let ledger = &self.ledger;
        let is_the_base = ledger.bases.get(&at).is_some_and(|here| {
            let taken = [path.as_str(), here];
            let is_it =
                |(from, body): &(String, Vec<u8>)| taken.contains(&from.as_str()) && *body == at.1;
            !ledger.taken.iter().any(is_it)
        });
        // An act on another file takes this one only when Vapor knows the object by that path.
        let known = self.ledger.may_go.get(id);
        let is_known_there = known.is_some_and(|paths| paths.contains(&path));
        let of_the_path = act.is_some_and(|act| {
            let has_traded =
                (act.file).is_some_and(|other| self.ledger.traded.contains(&(file, other)));
            let is_it = act.file == Some(file) || has_traded || is_a_save || is_known_there;
            is_it && act.takes(file)
        }) || is_a_save && is_the_base;
        // The user removed it at another place, and this was its last one.
        let mut removals = acts.values().filter(|act| !act.moved);
        // A person who removed it removed it for good, however long Vapor needs for it.
        let is_removed = self.ledger.removed_by.contains(&(Who::Here, file));
        let of_its_own = is_removed || removals.any(|act| act.file == Some(file));
        let may_go = is_a_save || known.is_some();
        let is_explained = may_go && (of_the_path || of_its_own);
        // Vapor carried the removal when no other object has the file, also none at a place
        // that Vapor still has to empty.
        let has_it = |(object, held): (&String, &usize)| {
            let is_another = object != id && *held == file && !self.is_in_the_trash(object);
            is_another && self.objects[object].body == self.ledger.files[file].0
        };
        if !self.ledger.there.iter().any(has_it) {
            self.ledger.removed_by.remove(&(Who::Here, file));
        }
        // An act on one of two files that traded takes one of them, and not both.
        let used_up = act.filter(|_| !of_its_own).and_then(|act| act.file);
        let used_up = used_up.filter(|other| self.ledger.traded.contains(&(file, *other)));
        if let Some(other) = used_up {
            self.ledger.removed_by.remove(&(Who::Here, other));
            let acts = &mut self.ledger.left_here;
            acts.retain(|_, act| act.file != Some(other));
        }
        let why = format!("Vapor took {id} at {path}");
        match is_explained {
            true => self.ledger.is_gone(Some(file), &why),
            false => self
                .ledger
                .says(file, format!("{why}, and no act explains it")),
        }
    }

    /// Whether the user has the file only where the other device took it away, and no
    /// object but `id` holds it. Vapor still has to empty these places.
    fn has_only_old_places(&self, file: usize, id: &str) -> bool {
        let ledger = &self.ledger;
        let body = &ledger.files[file].0;
        let is_old = |at: &String| {
            let act = ledger.left_there.get(&(at.clone(), body.clone()));
            act.is_some_and(|act| act.moved && act.file == Some(file))
        };
        let mut places = ledger.here.iter().filter(|(_, held)| **held == file);
        let is_a_copy = !ledger.by_hand.contains(&file) && places.all(|(at, _)| is_old(at));
        is_a_copy && self.object_with(file, Some(id)).is_none()
    }

    /// Which files stand in the cloud now.
    fn files_in_the_cloud(&self) -> BTreeSet<usize> {
        let held = self.ledger.there.iter();
        held.filter(|(id, _)| !self.is_in_the_trash(id))
            .map(|(_, file)| *file)
            .collect()
    }

    /// Vapor wrote the object `id`, or gave it another name or place. `before` is
    /// the content that it replaced, and `from` the path that the object had.
    fn vapor_wrote(&mut self, id: &str, before: Option<Vec<u8>>, from: Option<String>) {
        let body = self.objects[id].body.clone();
        let path = self.path_of(id).unwrap_or_default();
        if before.is_some() || from.is_some() {
            let old_path = from.clone().unwrap_or(path.clone());
            let old_body = before.clone().unwrap_or(body.clone());
            let now = self.awake_ms();
            let all = self.ledger.before.entry(id.to_string()).or_default();
            all.push((now, old_path, old_body));
        }
        if let Some(before) = before.filter(|before| *before != body) {
            self.follows_the_user(id, path.clone(), before, true);
        }
        let from = from.filter(|from| *from != path);
        let has_a_new_name = from.is_some();
        if has_a_new_name {
            self.ledger.by_vapor.insert(id.to_string());
        }
        if let Some((from, file)) = from.zip(self.ledger.there.get(id).copied()) {
            self.ledger.ends_the_move(&from, &body, file);
        }
        // The object of a file that the user removed goes on as an equal file.
        let removed = self.ledger.known(self.ledger.there.get(id), &body);
        if let Some(file) = removed.filter(|file| has_a_new_name && self.is_removed(*file)) {
            let why = format!("the user removed it, and {id} goes on at {path}");
            self.ledger.is_gone(Some(file), &why);
        }
        // What another device did with the object goes to the new name too.
        if has_a_new_name {
            for ((of, _), act) in &mut self.ledger.left_in {
                act.carried &= of != id;
            }
        }
        let ledger = &self.ledger;
        let same = ledger.known(ledger.there.get(id), &body);
        let file = {
            let stays = |file: &usize| ledger.files[*file] == (body.clone(), false);
            // The user had it at this path, and took it away before it was up.
            let act = ledger.left_here.get(&(path.clone(), body.clone()));
            let of_the_act = act.and_then(|act| act.file).filter(|file| stays(file));
            // It is in a copy that the user did not make, and nowhere else. One that a
            // person removed needs no copy.
            let has_no_place = |file: &usize| !self.stands(*file, None, Some(id));
            let in_a_copy = || {
                let all = 0..ledger.files.len();
                let all = all.filter(|file| stays(file) && has_no_place(file));
                all.min_by_key(|file| self.is_removed(*file))
            };
            // The folder can have another name on one of the sides.
            let at_that_place = || {
                let mut here = ledger.here.iter().filter(|(_, file)| stays(file));
                here.find(|(at, _)| {
                    ledger
                        .also_at(Who::Cloud, at, self.awake_ms())
                        .contains(&path)
                        || ledger
                            .also_at(Who::Here, &path, self.awake_ms())
                            .contains(*at)
                })
            };
            let of_the_user = || ledger.here.values().copied().find(|file| stays(file));
            // An object that only got another name keeps its file.
            same.filter(|file| stays(file))
                .or_else(|| ledger.known(ledger.here.get(&path), &body))
                .or_else(|| at_that_place().map(|(_, file)| *file))
                .or(of_the_act)
                .or_else(in_a_copy)
                .or_else(of_the_user)
                .or(same)
                .or_else(|| ledger.some_file_with(&body))
        };
        // The object of a file that the user still has goes to an equal one.
        let at_the_name = self.ledger.known(self.ledger.here.get(&path), &body);
        let pair = file.zip(at_the_name).filter(|(file, equal)| {
            let has_it = self.is_here(*file, Some(&path)) || self.ledger.came_down.contains(file);
            has_a_new_name && file != equal && has_it
        });
        self.ledger.gave_away.extend(pair);
        if let Some(file) = file {
            self.ledger.there.insert(id.to_string(), file);
            let own = self.ledger.own.entry(file);
            own.or_insert_with(|| id.to_string());
            self.ledger
                .says(file, format!("Vapor has it as {id} at {path}"));
        }
        self.joins(&path);
        self.note_the_places();
    }

    /// Vapor gave the folder `id` another name or place, and with it all files in it.
    fn vapor_moved_the_folder(&mut self, id: &str, from: Option<String>) {
        let (Some(from), Some(to)) = (from, self.path_of(id)) else {
            return;
        };
        for each in self.tree(id) {
            let path = self.path_of(&each).unwrap_or_default();
            let old = format!("{from}{}", &path[to.len()..]);
            let body = self.objects[&each].body.clone();
            if let Some(file) = self
                .ledger
                .there
                .get(&each)
                .copied()
                .filter(|_| old != path)
            {
                self.ledger.ends_the_move(&old, &body, file);
            }
        }
        // A file in it has its row under the new path from now on.
        self.note_the_places();
    }

    fn children(&self, parent: &str) -> Vec<&Object> {
        let of = |object: &&Object| object.parent == parent;
        self.objects.values().filter(of).collect()
    }

    /// The object and everything below it.
    fn tree(&self, id: &str) -> Vec<String> {
        let mut found = vec![id.to_string()];
        let mut at = 0;
        while at < found.len() {
            let below: Vec<String> = self
                .children(&found[at])
                .into_iter()
                .map(|object| object.id.clone())
                .collect();
            found.extend(below);
            at += 1;
        }
        found
    }

    fn note(&mut self, id: &str) {
        let lag = match self.lag_ms {
            0 => 0,
            most => self.lags.below(most as usize) as u64,
        };
        let shown = (self.now_ms + lag).max(self.log.last().map_or(0, |(at, _)| *at));
        self.log.push((shown, id.to_string()));
        // The mark that comes later is a change of its own.
        if self.is_trashed(id) && !self.reads_as_trashed(id) {
            let marked = shown + self.marks_after_ms;
            self.log.push((marked, id.to_string()));
        }
    }

    /// The folder `id` came out of the trash. One to two seconds later, Google Drive takes
    /// out what went to the trash in it by a request of its own.
    fn brings_back_what_it_held(&mut self, id: &str) {
        let at_ms = self.now_ms + COMES_BACK_AFTER_MS;
        let held = self.tree(id).into_iter().skip(1);
        let held: Vec<_> = held.filter(|each| self.objects[each].trashed).collect();
        (self.comes_back).extend(held.into_iter().map(|each| (at_ms, each)));
    }

    fn note_tree(&mut self, id: &str) {
        for each in self.tree(id) {
            self.note(&each);
        }
    }

    fn time_of_a_change(&mut self) -> u64 {
        self.last_ms = self.now_ms.max(self.last_ms + 1);
        self.last_ms
    }

    fn make(
        &mut self,
        parent: &str,
        name: &str,
        folder: bool,
        body: Vec<u8>,
        properties: BTreeMap<String, String>,
    ) -> String {
        self.next_id += 1;
        let id = format!("id-{:04}", self.next_id);
        let now = self.time_of_a_change();
        self.objects.insert(
            id.clone(),
            Object {
                id: id.clone(),
                name: name.to_string(),
                parent: parent.to_string(),
                folder,
                versions: vec![(format!("{id}-v0"), body.clone(), now)],
                body,
                properties,
                made_ms: now,
                changed_ms: now,
                trashed: false,
                is_no_more: false,
                is_locked: false,
                document: None,
                first_name: name.to_string(),
            },
        );
        self.note(&id);
        id
    }

    /// Another device wrote the object at `path`: it has the tag `op_id`, or none.
    fn give_a_tag(&mut self, path: &str, op_id: &str) {
        let id = self.at(path).expect("the object");
        let object = self.objects.get_mut(&id).expect("an object");
        if !op_id.is_empty() {
            (object.properties).insert("vaporOpId".to_string(), op_id.to_string());
        }
    }

    fn write(&mut self, id: &str, body: Vec<u8>) {
        let now = self.time_of_a_change();
        let object = self.objects.get_mut(id).expect("an object");
        let version = format!("{id}-v{}", object.versions.len());
        object.versions.push((version, body.clone(), now));
        object.body = body;
        object.changed_ms = now;
        self.note(id);
    }

    fn describe(&self, object: &Object) -> Value {
        let mut said = json!({
            "id": object.id,
            "name": object.name,
            "mimeType": if object.folder { FOLDER } else { "text/plain" },
            "parents": [object.parent],
            "trashed": self.reads_as_trashed(&object.id),
            "explicitlyTrashed": object.trashed,
            "appProperties": object.properties,
            "createdTime": rfc3339(object.made_ms),
            "modifiedTime": rfc3339(object.changed_ms),
        });
        if let Some(kind) = object.document {
            said["mimeType"] = json!(kind);
        } else if !object.folder {
            said["originalFilename"] = json!(object.first_name);
            said["size"] = json!(object.body.len().to_string());
            said["md5Checksum"] = json!(md5_of(&object.body));
            let version = object.versions.last().expect("a version");
            said["headRevisionId"] = json!(version.0);
        }
        said
    }

    /// The object that a path stands for, as the provider and the page of
    /// Google Drive find it: of two with one name, the older one.
    fn at(&self, path: &str) -> Option<String> {
        self.finds(path, false)
    }

    /// The folder that a path stands for, also next to a file of its name.
    fn folder_at(&self, path: &str) -> Option<String> {
        self.finds(path, true)
    }

    fn finds(&self, path: &str, a_folder: bool) -> Option<String> {
        let mut at = ROOT.to_string();
        let mut names = path.split('/').filter(|name| !name.is_empty()).peekable();
        while let Some(name) = names.next() {
            // Only a folder has something in it.
            let is_above = a_folder || names.peek().is_some();
            at = self
                .children(&at)
                .into_iter()
                .filter(|object| !object.trashed && object.name == name)
                .filter(|object| object.document.is_none() && (object.folder || !is_above))
                .min_by_key(|object| (object.made_ms, object.id.clone()))?
                .id
                .clone();
        }
        Some(at)
    }

    /// Every live file by its path. Of two with one name each has an entry.
    fn files(&self) -> Vec<(String, Vec<u8>)> {
        let mut found = Vec::new();
        let mut folders = vec![(String::new(), ROOT.to_string())];
        while let Some((path, id)) = folders.pop() {
            for object in self.children(&id) {
                if object.trashed || object.document.is_some() {
                    continue;
                }
                let below = match path.is_empty() {
                    true => object.name.clone(),
                    false => format!("{path}/{}", object.name),
                };
                match object.folder {
                    true => folders.push((below, object.id.clone())),
                    false => found.push((below, object.body.clone())),
                }
            }
        }
        found.sort();
        found
    }
}

impl Book {
    /// Another person does `act` on the web page. `false` when it is not possible.
    fn on_the_page(&mut self, act: &Page) -> bool {
        let split = |path: &str| match path.rsplit_once('/') {
            Some((folder, name)) => (folder.to_string(), name.to_string()),
            None => (String::new(), path.to_string()),
        };
        let a_year = 365 * 86_400_000;
        match act {
            Page::Take { from, to } => {
                let (folder, name) = split(to);
                let (Some(id), Some(parent)) = (self.at(from), self.folder_at(&folder)) else {
                    return false;
                };
                if self.tree(&id).contains(&parent) || !self.objects[&parent].folder {
                    return false;
                }
                self.goes_to(&id, &parent, &name);
                true
            }
            Page::Folder { path, files } => {
                let (folder, name) = split(path);
                let Some(parent) = self.folder_at(&folder) else {
                    return false;
                };
                let new = self.make(&parent, &name, true, Vec::new(), BTreeMap::new());
                for (name, body) in files {
                    let body = body.clone().into_bytes();
                    let file = self.make(&new, name, false, body, BTreeMap::new());
                    self.other_makes(&file);
                }
                true
            }
            Page::Bring { path, files, older } => {
                let (folder, name) = split(path);
                let Some(parent) = self.folder_at(&folder) else {
                    return false;
                };
                let is_file = files.len() == 1 && files[0].0.is_empty();
                let of_the_feed = self.log.len();
                let new = match is_file {
                    true => {
                        let body = files[0].1.clone().into_bytes();
                        self.make(&parent, &name, false, body, BTreeMap::new())
                    }
                    false => self.make(&parent, &name, true, Vec::new(), BTreeMap::new()),
                };
                for (name, body) in files.iter().filter(|_| !is_file) {
                    let body = body.clone().into_bytes();
                    self.make(&new, name, false, body, BTreeMap::new());
                }
                for each in self.tree(&new) {
                    if *older {
                        let object = self.objects.get_mut(&each).expect("an object");
                        object.made_ms -= a_year;
                        object.changed_ms -= a_year;
                    }
                    if !self.objects[&each].folder {
                        self.other_makes(&each);
                    }
                }
                // The files in it are where they were, so the feed names only the folder.
                self.log.truncate(of_the_feed);
                self.note(&new);
                true
            }
            Page::Part {
                path,
                has_the_path,
                to,
            } => {
                let (folder, name) = split(path);
                let Some(parent) = self.folder_at(&folder) else {
                    return false;
                };
                let mut of_the_name: Vec<(u64, String)> = self
                    .children(&parent)
                    .into_iter()
                    .filter(|object| !object.trashed && object.name == name)
                    .map(|object| (object.made_ms, object.id.clone()))
                    .collect();
                of_the_name.sort();
                if of_the_name.len() < 2 {
                    return false;
                }
                let at = if *has_the_path {
                    0
                } else {
                    of_the_name.len() - 1
                };
                let id = of_the_name.swap_remove(at).1;
                match to {
                    Some(to) => {
                        let (folder, name) = split(to);
                        let Some(parent) = self.folder_at(&folder) else {
                            return false;
                        };
                        self.goes_to(&id, &parent, &name);
                    }
                    None => self.goes_into_the_trash(&id, path),
                }
                true
            }
            Page::Restore(path) => {
                let was_there = |object: &&Object| {
                    object.trashed
                        && !object.is_no_more
                        && self.path_of(&object.id).as_ref() == Some(path)
                };
                let last = self.objects.values().filter(was_there);
                let last = last.max_by_key(|object| (self.gone_at.get(&object.id), &object.id));
                let Some(id) = last.map(|object| object.id.clone()) else {
                    return false;
                };
                let was_marked = self.reads_as_trashed(&id);
                let object = self.objects.get_mut(&id).expect("an object");
                object.trashed = false;
                // Measured: it leaves a folder that is in the trash, for the top of My Drive.
                let parent = object.parent.clone();
                if self.is_trashed(&parent) {
                    let object = self.objects.get_mut(&id).expect("an object");
                    object.parent = MY_DRIVE.to_string();
                }
                // Vapor carried the removal of the user before. Otherwise it still does that.
                let is_carried = self.put_away.remove(&id).is_some();
                self.are_back(&id, is_carried);
                self.note_tree(&id);
                if was_marked && !self.is_in_the_trash(&id) {
                    self.brings_back_what_it_held(&id);
                }
                self.note_the_places();
                true
            }
            Page::ForGood(path) => {
                let was_there = |object: &&Object| {
                    object.trashed
                        && !object.is_no_more
                        && self.path_of(&object.id).as_ref() == Some(path)
                };
                let all = self.objects.values().filter(was_there);
                let all: Vec<String> = all.map(|object| object.id.clone()).collect();
                for id in &all {
                    for each in self.tree(id) {
                        let object = self.objects.get_mut(&each).expect("an object");
                        (object.trashed, object.is_no_more) = (true, true);
                    }
                    // Measured: the feed names what is in a folder before the folder.
                    for each in self.tree(id).iter().rev() {
                        self.note(each);
                    }
                }
                !all.is_empty()
            }
            Page::Out { path, aside } => {
                let Some(id) = self.at(path).filter(|id| id != ROOT) else {
                    return false;
                };
                let taken = self.takes_all_of(&id);
                let object = self.objects.get_mut(&id).expect("an object");
                (object.parent, object.name) = (MY_DRIVE.to_string(), aside.clone());
                self.went_with_it(taken, path);
                self.note(&id);
                true
            }
            Page::Back { path, aside } => {
                let (folder, name) = split(path);
                let is_it = |object: &&Object| object.parent == MY_DRIVE && object.name == *aside;
                let id = self.objects.values().find(is_it);
                let (Some(id), Some(parent)) =
                    (id.map(|object| object.id.clone()), self.folder_at(&folder))
                else {
                    return false;
                };
                let object = self.objects.get_mut(&id).expect("an object");
                (object.parent, object.name) = (parent, name);
                self.note(&id);
                self.are_back(&id, false);
                self.note_the_places();
                true
            }
            Page::DeleteVersion(path) => {
                let Some(id) = self.at(path) else {
                    return false;
                };
                if self.objects[&id].versions.len() < 2 {
                    return false;
                }
                self.other_takes(&id);
                let now = self.time_of_a_change();
                let object = self.objects.get_mut(&id).expect("an object");
                object.versions.pop();
                object.body = object.versions.last().expect("a version").1.clone();
                object.changed_ms = now;
                self.other_makes(&id);
                self.note(&id);
                true
            }
            Page::Lock(path) | Page::Unlock(path) => {
                let id = self.at(path).filter(|id| !self.objects[id].folder);
                if let Some(id) = &id {
                    let object = self.objects.get_mut(id).expect("an object");
                    object.is_locked = matches!(act, Page::Lock(_));
                    self.note(id);
                }
                id.is_some()
            }
            Page::Slash(path) => {
                let Some(id) = self.at(path).filter(|id| id != ROOT) else {
                    return false;
                };
                let (parent, name) = (self.objects[&id].parent.clone(), &self.objects[&id].name);
                let name = format!("1/{name}");
                self.goes_to(&id, &parent, &name);
                true
            }
            Page::Document { path, kind } => {
                let (folder, name) = split(path);
                let Some(parent) = self.folder_at(&folder) else {
                    return false;
                };
                let id = self.make(&parent, &name, false, Vec::new(), BTreeMap::new());
                let object = self.objects.get_mut(&id).expect("an object");
                object.document = Some(kind);
                object.made_ms -= a_year;
                true
            }
            Page::Star(path) => {
                let id = self.at(path);
                if let Some(id) = &id {
                    self.note(id);
                }
                id.is_some()
            }
        }
    }

    /// Google Drive puts nothing into a file.
    #[allow(dead_code)]
    fn refuses_as_a_folder(&mut self, parent: &str) -> Option<HttpResponse> {
        let object = self.objects.get(parent)?;
        if object.folder {
            return None;
        }
        self.writes.push(format!("refused: {parent} is no folder"));
        let errors = json!([{"domain": "global", "reason": "parentNotAFolder"}]);
        let answer = json!({"error": {"code": 403, "errors": errors}});
        Some(json_answer(403, &answer))
    }

    /// The other device gives `id` the name `name` in `parent`, also when it is taken.
    fn goes_to(&mut self, id: &str, parent: &str, name: &str) {
        let from = self.path_of(id).unwrap_or_default();
        self.other_moves(id);
        let object = self.objects.get_mut(id).expect("an object");
        (object.parent, object.name) = (parent.to_string(), name.to_string());
        let to = self.path_of(id).unwrap_or_default();
        let now = self.awake_ms();
        self.ledger.carry(Who::Cloud, now, &from, &to);
        self.note(id);
        self.note_the_places();
    }

    /// A person brings `id` back into the cloud folder, with what is in it. `is_carried`:
    /// Vapor had removed it there for the user.
    fn are_back(&mut self, id: &str, is_carried: bool) {
        for each in self.tree(id) {
            let Some(file) = self.ledger.there.get(&each).copied() else {
                continue;
            };
            if self.is_in_the_trash(&each) {
                continue;
            }
            let ledger = &mut self.ledger;
            let is_another = |act: &Act| act.file != Some(file);
            if is_carried {
                ledger.left_here.retain(|_, act| is_another(act));
                ledger.removed_by.remove(&(Who::Here, file));
            }
            ledger.left_there.retain(|_, act| is_another(act));
            ledger.left_in.retain(|_, act| is_another(act));
            ledger.removed_by.remove(&(Who::Cloud, file));
            ledger.is_back(file);
            ledger.says(file, format!("a person brings {each} back"));
        }
    }

    /// The other device puts `id`, which is at `path`, into the trash.
    fn goes_into_the_trash(&mut self, id: &str, path: &str) {
        let taken = self.takes_all_of(id);
        self.objects.get_mut(id).expect("an object").trashed = true;
        self.went_with_it(taken, path);
        let now = self.now_ms;
        self.gone_at.insert(id.to_string(), now);
        self.note_tree(id);
    }

    /// The other device takes each file of `id` away. Gives the files that it had.
    fn takes_all_of(&mut self, id: &str) -> Vec<usize> {
        let mut taken = Vec::new();
        for each in self.tree(id) {
            if !self.objects[&each].folder && !self.is_in_the_trash(&each) {
                taken.extend(self.ledger.there.get(&each).copied());
            }
            if !self.objects[&each].folder {
                self.other_takes(&each);
            }
        }
        taken
    }

    fn went_with_it(&mut self, taken: Vec<usize>, path: &str) {
        for file in taken {
            let is_here = self.ledger.here.values().any(|held| *held == file);
            let gone = !is_here && self.object_with(file, None).is_none();
            let why = format!("the other device took {path} with it");
            self.ledger.is_gone(gone.then_some(file), &why);
        }
    }
}

/// The value of `key` in the query of an address.
fn parameter(query: &str, key: &str) -> Option<String> {
    query.split('&').find_map(|pair| {
        let (name, value) = pair.split_once('=')?;
        (name == key).then(|| percent_decode(value))
    })
}

fn percent_decode(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut at = 0;
    while at < bytes.len() {
        let byte = (bytes[at] == b'%')
            .then(|| raw.get(at + 1..at + 3))
            .flatten()
            .and_then(|hex| u8::from_str_radix(hex, 16).ok());
        decoded.push(byte.unwrap_or(if bytes[at] == b'+' { b' ' } else { bytes[at] }));
        at += if byte.is_some() { 3 } else { 1 };
    }
    String::from_utf8(decoded).expect("a query in UTF-8")
}

/// The conditions of a search: the folder, the name, the trash, the kind.
#[derive(Default)]
struct Search {
    parent: String,
    name: Option<String>,
    trashed: Option<bool>,
    folders_only: bool,
    /// A condition that the stand-in does not know.
    unknown: Option<String>,
}

/// The searches of a list: one, or one for each group of `(... or ...)`.
fn read_searches(search: &str) -> Vec<Search> {
    let Some((shared, groups)) = search.split_once(" and ((") else {
        return vec![read_search(search)];
    };
    let groups = groups.strip_suffix("))").expect("the end of the groups");
    groups
        .split(") or (")
        .map(|group| read_search(&format!("{shared} and {group}")))
        .collect()
}

fn read_search(search: &str) -> Search {
    let mut quoted = Vec::new();
    let mut plain = String::new();
    let mut letters = search.chars();
    while let Some(letter) = letters.next() {
        if letter != '\'' {
            plain.push(letter);
            continue;
        }
        let mut text = String::new();
        while let Some(letter) = letters.next() {
            match letter {
                '\\' => text.extend(letters.next()),
                '\'' => break,
                letter => text.push(letter),
            }
        }
        plain.push_str(&format!("#{}", quoted.len()));
        quoted.push(text);
    }
    let mut read = Search::default();
    for condition in plain.split(" and ") {
        let text = || {
            let at = condition.split_once('#').expect("a text").1;
            let digits: String = at.chars().take_while(char::is_ascii_digit).collect();
            quoted[digits.parse::<usize>().expect("a number")].clone()
        };
        match condition.trim() {
            "trashed = true" => read.trashed = Some(true),
            "trashed = false" => read.trashed = Some(false),
            said if said.ends_with("in parents") => read.parent = text(),
            said if said.starts_with("name = ") => read.name = Some(text()),
            said if said.starts_with("mimeType = ") => read.folders_only = text() == FOLDER,
            said => read.unknown = Some(said.to_string()),
        }
    }
    if read.parent == "root" {
        read.parent = MY_DRIVE.to_string();
    }
    read
}

/// An upload in parts: the request that opened it, and the content so far.
#[derive(Clone, Default)]
struct InParts {
    method: &'static str,
    url: String,
    said: String,
    body: Vec<u8>,
    /// The provider gave it up, or it is there.
    is_closed: bool,
}

impl InParts {
    /// The one request that brings the same content.
    fn as_one(&self) -> HttpRequest {
        let head = "--end\r\nContent-Type: application/json\r\n\r\n";
        let next = "\r\n--end\r\nContent-Type: application/octet-stream\r\n\r\n";
        let mut body = format!("{head}{}{next}", self.said).into_bytes();
        body.extend(&self.body);
        body.extend(b"\r\n--end--");
        let kind = "multipart/related; boundary=end".to_string();
        HttpRequest {
            method: self.method,
            url: self.url.replace("=resumable", "=multipart"),
            headers: vec![("Content-Type".to_string(), kind)],
            body: Arc::new(body),
        }
    }
}

/// The JSON and the content of a multipart upload.
fn read_multipart(request: &HttpRequest) -> (Value, Vec<u8>) {
    let kind = request
        .headers
        .iter()
        .find(|(name, _)| name.eq_ignore_ascii_case("content-type"))
        .map(|(_, value)| value.as_str())
        .expect("a kind");
    let boundary = kind.split_once("boundary=").expect("a boundary").1;
    let (body, mark) = (&request.body[..], format!("\r\n--{boundary}").into_bytes());
    let find = |from: usize, what: &[u8]| {
        body[from..]
            .windows(what.len())
            .position(|window| window == what)
            .map(|at| from + at)
            .expect("a part")
    };
    let first = find(0, b"\r\n\r\n") + 4;
    let first_ends = find(first, &mark);
    let second = find(first_ends + mark.len(), b"\r\n\r\n") + 4;
    let second_ends = find(second, &mark);
    let said = serde_json::from_slice(&body[first..first_ends]).expect("JSON");
    (said, body[second..second_ends].to_vec())
}

fn properties_of(said: &Value) -> BTreeMap<String, String> {
    said["appProperties"]
        .as_object()
        .map(|all| {
            all.iter()
                .filter_map(|(key, value)| Some((key.clone(), value.as_str()?.to_string())))
                .collect()
        })
        .unwrap_or_default()
}

fn json_answer(status: u16, body: &Value) -> HttpResponse {
    HttpResponse {
        status,
        headers: Vec::new(),
        body: body.to_string().into_bytes(),
    }
}

impl Drive {
    pub(super) fn new(began_ms: u64, lag_ms: u64, seed: u64) -> Arc<Self> {
        let folder = |id: &str, name: &str, parent: &str| Object {
            id: id.to_string(),
            name: name.to_string(),
            parent: parent.to_string(),
            folder: true,
            body: Vec::new(),
            properties: BTreeMap::new(),
            made_ms: began_ms,
            changed_ms: began_ms,
            trashed: false,
            is_no_more: false,
            is_locked: false,
            document: None,
            first_name: name.to_string(),
            versions: Vec::new(),
        };
        let book = Book {
            now_ms: began_ms,
            began_ms,
            lag_ms,
            lags: Rng(seed ^ 0x5ca1_ab1e),
            objects: BTreeMap::from([(ROOT.to_string(), folder(ROOT, "Vapor", MY_DRIVE))]),
            ..Book::default()
        };
        Arc::new(Self {
            book: Mutex::new(book),
            gate: Gate {
                owner: std::thread::current().id(),
                state: Mutex::default(),
                changed: Condvar::new(),
            },
            late: Mutex::default(),
        })
    }

    fn book(&self) -> std::sync::MutexGuard<'_, Book> {
        self.book
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// The real provider, signed in, with this Drive on the other end.
    pub(super) fn provider(self: &Arc<Self>) -> GoogleDriveProvider {
        let config = vapor_providers::gdrive::GdriveConfig {
            client_id: "client".to_string(),
            client_secret: None,
            profile_id: "default".to_string(),
        };
        let secrets = vapor_platform::InMemorySecretStore::new();
        let tokens = json!({
            "accessToken": "ya29.test",
            "refreshToken": "1//rt",
            "expiresAtMs": u64::MAX / 2,
        });
        let name = config.token_secret_name();
        vapor_platform::SecretStore::set(&secrets, &name, &tokens.to_string()).expect("the tokens");
        let provider = GoogleDriveProvider::new(config, Arc::new(secrets), self.clone());
        match self.book().in_parts {
            true => provider.sends_in_parts_above(0),
            false => provider,
        }
    }

    /// Does what is due of the requests that had no answer.
    fn do_what_is_late(&self) {
        let now = {
            let mut book = self.book();
            let now = book.now_ms;
            let (due, rest) = (book.comes_back.drain(..)).partition(|(at, _)| *at <= now);
            book.comes_back = rest;
            let due: Vec<(u64, String)> = due;
            for (_, id) in due {
                // What was deleted for good meanwhile does not come back.
                if book.objects[&id].is_no_more {
                    continue;
                }
                book.objects.get_mut(&id).expect("an object").trashed = false;
                book.note_tree(&id);
            }
            now
        };
        let mut late = self.late.lock().expect("requests");
        let (due, rest) = late.drain(..).partition(|(at, _)| *at <= now);
        *late = rest;
        let due: Vec<(u64, HttpRequest)> = due;
        for (_, request) in due {
            self.answer(&request);
        }
    }

    fn answer(&self, request: &HttpRequest) -> HttpResponse {
        let mut book = self.book();
        vapor_providers::time::run_ahead_by(book.ahead());
        let (address, query) = request.url.split_once('?').unwrap_or((&request.url, ""));
        let uploads = address.starts_with(UPLOAD);
        let endpoint = address
            .trim_start_matches(UPLOAD)
            .trim_start_matches(API)
            .to_string();
        let parts: Vec<&str> = endpoint.split('/').collect();
        let missing = || {
            let errors = json!([{"domain": "global", "reason": "notFound"}]);
            json_answer(404, &json!({"error": {"code": 404, "errors": errors}}))
        };
        if let ["files", id, ..] = parts[..]
            && book.objects.get(id).is_some_and(|object| object.is_no_more)
        {
            return missing();
        }
        if parameter(query, "uploadType").as_deref() == Some("resumable") {
            if let ["files", id] = parts[..]
                && !book.objects.contains_key(id)
            {
                return missing();
            }
            let said = String::from_utf8_lossy(&request.body).into_owned();
            let json: Value = serde_json::from_str(&said).expect("JSON");
            let (nth, name) = (
                book.in_work.len(),
                json["name"].as_str().unwrap_or_default(),
            );
            let of = format!("by={}&of={endpoint}&name={name}", request.method);
            let at = format!("{UPLOAD}in-parts/{nth}?{of}");
            book.in_work.push(InParts {
                method: request.method,
                url: request.url.clone(),
                said,
                body: Vec::new(),
                is_closed: false,
            });
            let mut answer = json_answer(200, &json!({}));
            answer.headers.push(("Location".to_string(), at));
            return answer;
        }
        match (request.method, parts.as_slice()) {
            ("DELETE", ["in-parts", nth]) => {
                book.in_work[nth.parse::<usize>().expect("a number")].is_closed = true;
                json_answer(499, &json!({}))
            }
            ("PUT", ["in-parts", nth]) => {
                let mut headers = request.headers.iter();
                let range = headers.find(|(name, _)| name == "Content-Range");
                let range = &range.expect("a range").1["bytes ".len()..];
                let (part, whole) = range.split_once('/').expect("a size");
                let last: u64 = part
                    .split_once('-')
                    .expect("an end")
                    .1
                    .parse()
                    .expect("one");
                let upload = &mut book.in_work[nth.parse::<usize>().expect("a number")];
                if upload.is_closed {
                    return missing();
                }
                upload.body.extend(request.body.iter());
                if last + 1 == whole.parse::<u64>().expect("a size") {
                    upload.is_closed = true;
                    let request = upload.as_one();
                    drop(book);
                    return self.answer(&request);
                }
                let mut answer = json_answer(308, &json!({}));
                let held = ("Range".to_string(), format!("bytes=0-{last}"));
                answer.headers.push(held);
                answer
            }
            ("GET", ["about"]) => {
                json_answer(200, &json!({"user": {"permissionId": "the-account"}}))
            }
            ("GET", ["changes", "startPageToken"]) => {
                json_answer(200, &json!({"startPageToken": book.log.len().to_string()}))
            }
            ("GET", ["changes"]) => {
                let from: usize = parameter(query, "pageToken")
                    .and_then(|token| token.parse().ok())
                    .expect("a token");
                if from < book.feed_from {
                    return json_answer(410, &json!({"error": {"code": 410}}));
                }
                let now = book.now_ms;
                let shown = book.log[from..]
                    .iter()
                    .take_while(|(at, _)| *at <= now)
                    .count();
                let mut ids: Vec<&String> = Vec::new();
                for (_, id) in &book.log[from..from + shown] {
                    ids.retain(|known| *known != id);
                    ids.push(id);
                }
                let changes: Vec<Value> = ids
                    .into_iter()
                    .map(|id| match book.objects[id].is_no_more {
                        true => json!({"fileId": id, "removed": true}),
                        false => json!({"fileId": id, "file": book.describe(&book.objects[id])}),
                    })
                    .collect();
                book.feed_taken = book.feed_taken.max(from);
                let next = (from + shown).to_string();
                json_answer(200, &json!({"newStartPageToken": next, "changes": changes}))
            }
            ("GET", ["files"]) => {
                let searches = read_searches(&parameter(query, "q").expect("a search"));
                let unknown = searches.iter().filter_map(|search| search.unknown.clone());
                book.unknown.extend(unknown);
                let files: Vec<Value> = searches
                    .iter()
                    .flat_map(|search| {
                        book.children(&search.parent)
                            .into_iter()
                            .filter(|object| !object.is_no_more)
                            .filter(|object| {
                                let gone = book.reads_as_trashed(&object.id);
                                search.name.as_ref().is_none_or(|name| *name == object.name)
                                    && search.trashed.is_none_or(|trashed| trashed == gone)
                                    && (!search.folders_only || object.folder)
                            })
                            .map(|object| book.describe(object))
                            .collect::<Vec<_>>()
                    })
                    .collect();
                json_answer(200, &json!({"files": files}))
            }
            ("GET", ["files", "root" | MY_DRIVE]) => json_answer(
                200,
                &json!({"id": MY_DRIVE, "name": "My Drive", "mimeType": FOLDER}),
            ),
            ("GET", ["files", id]) => {
                let Some(object) = book.objects.get(*id) else {
                    return missing();
                };
                if parameter(query, "alt").as_deref() != Some("media") {
                    return json_answer(200, &book.describe(object));
                }
                part_of(request, &object.body)
            }
            ("GET", ["files", id, "revisions"]) => {
                let Some(object) = book.objects.get(*id) else {
                    return missing();
                };
                let versions: Vec<Value> = object
                    .versions
                    .iter()
                    .map(|(id, body, at)| {
                        json!({
                            "id": id,
                            "md5Checksum": md5_of(body),
                            "size": body.len().to_string(),
                            "modifiedTime": rfc3339(*at),
                        })
                    })
                    .collect();
                json_answer(200, &json!({"revisions": versions}))
            }
            ("GET", ["files", id, "revisions", version]) => {
                let body = book.objects.get(*id).and_then(|object| {
                    let of = |(known, _, _): &&(String, Vec<u8>, u64)| known == version;
                    object.versions.iter().find(of).map(|(_, body, _)| body)
                });
                match body {
                    Some(body) => part_of(request, body),
                    None => missing(),
                }
            }
            ("POST", ["files"]) => {
                let (said, body) = match uploads {
                    true => read_multipart(request),
                    false => (
                        serde_json::from_slice(&request.body).expect("JSON"),
                        Vec::new(),
                    ),
                };
                let parent = said["parents"][0].as_str().expect("a parent").to_string();
                if let Some(refused) = book.refuses_as_a_folder(&parent) {
                    return refused;
                }
                let name = said["name"].as_str().expect("a name").to_string();
                let folder = said["mimeType"].as_str() == Some(FOLDER);
                let id = book.make(&parent, &name, folder, body, properties_of(&said));
                if !folder {
                    book.vapor_wrote(&id, None, None);
                    book.sent(&id);
                }
                let line = format!("make {id} {name} in {parent}");
                book.writes.push(line);
                let made = book.describe(&book.objects[&id]);
                json_answer(200, &made)
            }
            ("PATCH", ["files", id]) => {
                let id = id.to_string();
                if !book.objects.contains_key(&id) {
                    return missing();
                }
                let (said, body) = match uploads {
                    true => {
                        let (said, body) = read_multipart(request);
                        (said, Some(body))
                    }
                    false => (
                        serde_json::from_slice(&request.body).expect("JSON"),
                        None::<Vec<u8>>,
                    ),
                };
                // Measured: a lock refuses a new content and a new name, and no move and no
                // removal.
                let object = &book.objects[&id];
                let new_name = said["name"]
                    .as_str()
                    .is_some_and(|name| name != object.name);
                if object.is_locked && (body.is_some() || new_name) {
                    book.writes.push(format!("refused: {id} is locked"));
                    let reason = "contentRestrictionViolation";
                    let errors = json!([{"domain": "global", "reason": reason}]);
                    return json_answer(403, &json!({"error": {"code": 403, "errors": errors}}));
                }
                // Google Drive refuses to move a folder into itself or below itself.
                if let Some(parent) = parameter(query, "addParents")
                    && book.tree(&id).contains(&parent)
                {
                    book.writes.push(format!("refused: {id} into itself"));
                    let errors = json!([{"domain": "global", "reason": "badRequest"}]);
                    return json_answer(400, &json!({"error": {"code": 400, "errors": errors}}));
                }
                if let Some(parent) = parameter(query, "addParents")
                    && let Some(refused) = book.refuses_as_a_folder(&parent)
                {
                    return refused;
                }
                let was_gone = book.objects[&id].trashed;
                let was_marked = book.reads_as_trashed(&id);
                let from = book.path_of(&id);
                let old = book.objects[&id].name.clone();
                book.vapor_changes(&id, |object| {
                    if let Some(name) = said["name"].as_str() {
                        object.name = name.to_string();
                    }
                    if let Some(parent) = parameter(query, "addParents") {
                        object.parent = parent;
                    }
                    if let Some(trashed) = said["trashed"].as_bool() {
                        object.trashed = trashed;
                    }
                    for (key, value) in said["appProperties"].as_object().into_iter().flatten() {
                        match value.as_str() {
                            Some(value) => _ = object.properties.insert(key.clone(), value.into()),
                            None => _ = object.properties.remove(key),
                        }
                    }
                });
                let object = &book.objects[&id];
                let line = format!(
                    "change {id}: {old} is {} in {}, trashed {}, content {}",
                    object.name,
                    object.parent,
                    object.trashed,
                    body.is_some()
                );
                let (is_gone, folder) = (object.trashed, object.folder);
                let before = body.is_some().then(|| object.body.clone());
                if is_gone && !was_gone {
                    let now = book.awake_ms();
                    book.put_away.insert(id.clone(), now);
                }
                book.writes.push(line);
                match body {
                    Some(body) => book.write(&id, body),
                    None if was_gone != is_gone => book.note_tree(&id),
                    None => book.note(&id),
                }
                if was_marked && !book.is_trashed(&id) {
                    book.brings_back_what_it_held(&id);
                }
                if before.is_some() {
                    book.sent(&id);
                }
                match (folder, is_gone) {
                    (false, false) => book.vapor_wrote(&id, before, from),
                    (false, true) => book.vapor_removed(&id),
                    (true, false) => book.vapor_moved_the_folder(&id, from),
                    // It goes with all that is still in it.
                    (true, true) => {
                        for each in book.tree(&id) {
                            let object = &book.objects[&each];
                            if !object.folder && !object.trashed {
                                book.vapor_removed(&each);
                            }
                        }
                    }
                }
                let now = book.describe(&book.objects[&id]);
                json_answer(200, &now)
            }
            (method, _) => {
                book.unknown.push(format!("{method} {}", request.url));
                missing()
            }
        }
    }
}

/// The bytes that a request with a range asks for.
fn part_of(request: &HttpRequest, body: &[u8]) -> HttpResponse {
    let range = request
        .headers
        .iter()
        .find(|(name, _)| name.eq_ignore_ascii_case("range"))
        .and_then(|(_, value)| value.strip_prefix("bytes=")?.split_once('-'))
        .and_then(|(from, to)| Some((from.parse::<usize>().ok()?, to.parse::<usize>().ok()?)));
    let (status, part) = match range {
        Some((from, to)) => (206, &body[from.min(body.len())..(to + 1).min(body.len())]),
        None => (200, body),
    };
    HttpResponse {
        status,
        headers: Vec::new(),
        body: part.to_vec(),
    }
}

// -- The gate ------------------------------------------------------------

/// How a request that a worker sends goes.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Fault {
    None,
    /// It never reached Google Drive.
    NotMade,
    /// Google Drive did it, and the answer did not come.
    AnswerLost,
    /// No answer came, and Google Drive does it so many milliseconds later.
    Late(u64),
    /// Google Drive says that it is busy, and did nothing.
    Busy,
}

#[derive(Default)]
struct GateState {
    /// Every request goes on: the daemon ends.
    open: bool,
    next: u64,
    arrived: u64,
    done: u64,
    waiting: BTreeMap<u64, Waiting>,
    granted: BTreeMap<u64, Fault>,
}

#[derive(Clone, Debug)]
struct Waiting {
    /// What it asks for, in words that a second run gives again.
    label: String,
    /// It changes something.
    writes: bool,
    /// A worker of the pool sent it, and not a thread for one call.
    of_the_pool: bool,
}

struct Gate {
    /// The thread of the test, which waits for nobody.
    owner: ThreadId,
    state: Mutex<GateState>,
    changed: Condvar,
}

impl Gate {
    fn state(&self) -> std::sync::MutexGuard<'_, GateState> {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn pass(&self, waiting: Waiting) -> Fault {
        let mut state = self.state();
        state.arrived += 1;
        if std::thread::current().id() == self.owner || state.open {
            return Fault::None;
        }
        let ticket = state.next;
        state.next += 1;
        state.waiting.insert(ticket, waiting);
        self.changed.notify_all();
        loop {
            if let Some(fault) = state.granted.remove(&ticket) {
                state.waiting.remove(&ticket);
                return fault;
            }
            if state.open {
                state.waiting.remove(&ticket);
                return Fault::None;
            }
            state = self
                .changed
                .wait(state)
                .unwrap_or_else(|poisoned| poisoned.into_inner());
        }
    }

    fn is_done(&self) {
        self.state().done += 1;
        self.changed.notify_all();
    }

    fn set_open(&self, open: bool) {
        self.state().open = open;
        self.changed.notify_all();
    }
}

fn label_of(request: &HttpRequest) -> Waiting {
    let (address, query) = request.url.split_once('?').unwrap_or((&request.url, ""));
    let endpoint = address.trim_start_matches(UPLOAD).trim_start_matches(API);
    let mut label = format!("{} {endpoint}", request.method);
    if let (Some(by), Some(of)) = (parameter(query, "by"), parameter(query, "of")) {
        label = format!(
            "{by} {of} the content of {}",
            parameter(query, "name").unwrap_or_default()
        );
    }
    if let Some(search) = parameter(query, "q") {
        label += &format!(" {search}");
    }
    if let Some(parent) = parameter(query, "addParents") {
        label += &format!(" to {parent}");
    }
    let text = String::from_utf8_lossy(&request.body);
    if let Some((_, rest)) = text.split_once("\"name\":\"") {
        label += &format!(" name {}", rest.split('"').next().unwrap_or_default());
    }
    if text.contains("\"trashed\":true") {
        label += " into the trash";
    }
    Waiting {
        label,
        writes: request.method != "GET",
        of_the_pool: std::thread::current().name().is_none(),
    }
}

impl HttpTransport for Drive {
    fn execute(&self, request: HttpRequest) -> Result<HttpResponse, HttpTransportError> {
        let lost = || HttpTransportError {
            message: "the connection ended".to_string(),
            class: "connection".to_string(),
            lasting: false,
        };
        let fault = self.gate.pass(label_of(&request));
        // A request with no answer waited too, and the device can have slept meanwhile.
        vapor_providers::time::run_ahead_by(self.book().ahead());
        let answer = match fault {
            Fault::None => Ok(self.answer(&request)),
            Fault::NotMade => Err(lost()),
            Fault::AnswerLost => {
                self.answer(&request);
                Err(lost())
            }
            Fault::Late(delay_ms) => {
                let at = self.book().now_ms + delay_ms;
                self.late.lock().expect("requests").push((at, request));
                Err(lost())
            }
            Fault::Busy => Ok(json_answer(503, &json!({"error": {"code": 503}}))),
        };
        self.gate.is_done();
        let date = ("Date".to_string(), http_date(self.book().now_ms));
        answer.map(|mut answer| {
            answer.headers.push(date);
            answer
        })
    }
}

// -- What the user and another device do ---------------------------------

/// Numbers from a seed.
#[derive(Clone, Default)]
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut mixed = self.0;
        mixed = (mixed ^ (mixed >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        mixed = (mixed ^ (mixed >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        mixed ^ (mixed >> 31)
    }

    fn below(&mut self, most: usize) -> usize {
        (self.next() % most.max(1) as u64) as usize
    }

    fn one_in(&mut self, of: usize) -> bool {
        self.below(of) == 0
    }

    fn pick<T: Clone>(&mut self, from: &[T]) -> T {
        from[self.below(from.len())].clone()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Who {
    Here,
    Cloud,
}

/// One step of a tool. A path that is not there any more ends the step, as it
/// ends the call of a tool.
#[derive(Clone, Debug, PartialEq)]
enum Step {
    /// Writes a file, over the one that is there. `at_one_time`: with the
    /// date that a package tool gives each file.
    Write {
        path: String,
        body: String,
        at_one_time: bool,
    },
    /// Writes into the file itself and sets the old date again, as `rsync
    /// --inplace --times` does. Only the event tells Vapor of it.
    WriteInto {
        path: String,
        body: String,
    },
    /// A second object with the name, when the cloud has one already.
    WriteNextTo {
        path: String,
        body: String,
    },
    Remove(String),
    Rename(String, String),
    MakeFolder(String),
    /// A copy with the times, as a backup tool makes it.
    Copy(String, String),
    /// The daemon stops and starts.
    Restart,
    /// Only the other device does it.
    OnThePage(Page),
}

/// What a person can do on the web page of Google Drive, and no tool can on a disk: a name
/// is free there also when something has it.
#[derive(Clone, Debug, PartialEq)]
enum Page {
    /// Gives a file or a folder another name or place, also one that is taken.
    Take {
        from: String,
        to: String,
    },
    /// Makes a folder with these files, next to what has the name.
    Folder {
        path: String,
        files: Files,
    },
    /// Brings a folder with these files from another place in My Drive, or one file, which
    /// has no name in `files` then. `older`: than all that is in the cloud folder.
    Bring {
        path: String,
        files: Files,
        older: bool,
    },
    /// Of two with one name, the one that the path stands for, or the other one, gets
    /// another name. Without a name it goes into the trash.
    Part {
        path: String,
        has_the_path: bool,
        to: Option<String>,
    },
    /// Takes the last one that was at the path out of the trash.
    Restore(String),
    /// Deletes for good what is in the trash and was at the path.
    ForGood(String),
    /// Moves it to another place in My Drive, and back.
    Out {
        path: String,
        aside: String,
    },
    Back {
        path: String,
        aside: String,
    },
    /// Deletes the newest version of a file, and the one before it counts again.
    DeleteVersion(String),
    /// Locks a file, and unlocks it.
    Lock(String),
    Unlock(String),
    /// Gives a file or a folder a name that no path can hold: with a `/` in it.
    Slash(String),
    /// Makes a document of Google, or a shortcut, with the name of what is there.
    Document {
        path: String,
        kind: &'static str,
    },
    /// A star, or a comment: a line in the feed, and nothing else.
    Star(String),
}

type Script = Vec<(Who, Step)>;

struct Author {
    who: Who,
    rng: Rng,
    /// The next number of a content of its own.
    next: u32,
}

impl Author {
    fn mark(&self) -> &'static str {
        match self.who {
            Who::Here => "h",
            Who::Cloud => "c",
        }
    }

    /// A content that no other file has. Each has the same length.
    fn new_body(&mut self) -> String {
        self.next += 1;
        format!("own {}{:05}", self.mark(), self.next)
    }

    /// A content that many files of this author have.
    fn shared_body(&mut self) -> String {
        format!("the licence of {}{}", self.mark(), self.rng.below(2))
    }

    fn body(&mut self) -> String {
        match self.rng.one_in(3) {
            true => self.shared_body(),
            false => self.new_body(),
        }
    }

    fn write(&mut self, path: String, at_one_time: bool) -> Step {
        Step::Write {
            path,
            body: self.body(),
            at_one_time,
        }
    }

    /// The files of a package.
    fn package(&mut self, folder: &str) -> Vec<Step> {
        let mut steps = vec![Step::MakeFolder(folder.to_string())];
        for name in ["package.json", "index.js", "LICENSE"] {
            let body = match name {
                "LICENSE" => self.shared_body(),
                _ => self.new_body(),
            };
            steps.push(Step::Write {
                path: format!("{folder}/{name}"),
                body,
                at_one_time: true,
            });
        }
        steps
    }

    /// What one tool does.
    fn tool(&mut self) -> Vec<Step> {
        let mark = self.mark();
        let folder = self.rng.pick(&FOLDERS).to_string();
        let file = self.rng.pick(&FILES).to_string();
        let other = self.rng.pick(&FILES).to_string();
        let new = format!("{mark}{}", self.next);
        self.next += 1;
        match self.rng.below(17) {
            // A package tool: the new folder next to the old one, then two
            // renames, and the old one goes.
            0 => {
                let (fresh, old) = (format!("{folder}.new-{new}"), format!("{folder}.old-{new}"));
                let mut steps = self.package(&fresh);
                steps.push(Step::Rename(folder.clone(), old.clone()));
                steps.push(Step::Rename(fresh, folder));
                steps.push(Step::Remove(old));
                steps
            }
            // The same, and the old one goes first.
            1 => {
                let mut steps = vec![Step::Remove(folder.clone())];
                steps.extend(self.package(&folder));
                steps
            }
            // A new version under a new name.
            2 => {
                let fresh = format!("{folder}-{new}");
                let mut steps = self.package(&fresh);
                steps.push(Step::Remove(folder));
                steps
            }
            // A switch of a branch: many files at one time.
            3 | 4 => {
                let mut steps = Vec::new();
                for path in FILES {
                    match self.rng.below(4) {
                        0 => steps.push(Step::Remove(path.to_string())),
                        1 | 2 => steps.push(self.write(path.to_string(), false)),
                        _ => {}
                    }
                }
                for count in 0..self.rng.below(4) {
                    steps.push(self.write(format!("src/{new}-{count}.rs"), false));
                }
                steps
            }
            // A save by a new file and a rename over the old one.
            5 => {
                let fresh = format!("{file}.save-{new}");
                vec![self.write(fresh.clone(), false), Step::Rename(fresh, file)]
            }
            // A save that keeps the old file until the new one is there.
            6 => {
                let old = format!("{file}.bak-{new}");
                vec![
                    Step::Rename(file.clone(), old.clone()),
                    self.write(file, false),
                    Step::Remove(old),
                ]
            }
            // An archive: a folder with many files of one time.
            7 => {
                let top = format!("unzip-{new}");
                let mut steps = vec![Step::MakeFolder(top.clone())];
                for count in 0..2 + self.rng.below(6) {
                    steps.push(self.write(format!("{top}/f{count}.txt"), true));
                }
                steps
            }
            // Photos come in, and then go into a folder.
            8 => {
                let mut steps = Vec::new();
                let count = 2 + self.rng.below(4);
                for photo in 0..count {
                    steps.push(self.write(format!("IMG-{new}-{photo}.jpg"), false));
                }
                steps.push(Step::MakeFolder(format!("trip-{new}")));
                for photo in 0..count {
                    let name = format!("IMG-{new}-{photo}.jpg");
                    steps.push(Step::Rename(name.clone(), format!("trip-{new}/{name}")));
                }
                steps
            }
            // A folder comes back from a backup.
            9 => {
                let backup = format!("backup-{new}");
                vec![
                    Step::Copy(folder.clone(), backup.clone()),
                    Step::Remove(folder.clone()),
                    Step::Rename(backup, folder),
                ]
            }
            // A folder gets another name while its files go up.
            10 => {
                let (first, last) = (format!("draft-{new}"), format!("final-{new}"));
                let mut steps = vec![Step::MakeFolder(first.clone())];
                for count in 0..2 + self.rng.below(5) {
                    steps.push(self.write(format!("{first}/p{count}.txt"), false));
                }
                steps.push(Step::Rename(first, last.clone()));
                steps.push(self.write(format!("{last}/late.txt"), false));
                steps
            }
            // Two files take the name of each other.
            11 => {
                let aside = format!("{file}.swap-{new}");
                vec![
                    Step::Rename(file.clone(), aside.clone()),
                    Step::Rename(other.clone(), file),
                    Step::Rename(aside, other),
                ]
            }
            // A copy under new names, and the first one goes.
            12 => vec![
                Step::Copy(file.clone(), format!("{file}.copy-{new}")),
                Step::Copy(file.clone(), format!("src/copy-{new}.rs")),
                Step::Remove(file),
            ],
            13 => {
                let target = match self.rng.one_in(2) {
                    true => format!("{folder}-{new}"),
                    false => format!("{}/{new}", self.rng.pick(&FOLDERS)),
                };
                vec![Step::Rename(folder, target)]
            }
            14 => vec![Step::Rename(
                file,
                format!("{}/{new}.txt", self.rng.pick(&FOLDERS)),
            )],
            // A tool brings files up to date in place, and the folder can get
            // another name right after it.
            15 if self.who == Who::Here => {
                let mut steps = Vec::new();
                for path in [file, other] {
                    let body = self.new_body();
                    steps.push(Step::WriteInto { path, body });
                }
                if self.rng.one_in(2) {
                    steps.push(Step::Rename(folder.clone(), format!("{folder}-{new}")));
                }
                steps
            }
            _ => match self.who {
                Who::Here => vec![Step::Remove(self.rng.pick(&[file, folder]))],
                Who::Cloud => vec![Step::WriteNextTo {
                    path: file,
                    body: self.new_body(),
                }],
            },
        }
    }
}

const FOLDERS: [&str; 4] = ["lib/a", "lib/b", "src", "lib"];
const FILES: [&str; 8] = [
    "lib/a/index.js",
    "lib/a/LICENSE",
    "lib/b/index.js",
    "lib/b/LICENSE",
    "src/main.rs",
    "src/util.rs",
    "src/same.rs",
    "notes.txt",
];

/// The name and the content of each file of a side.
type Files = Vec<(String, String)>;

/// How many files hold a content, for each content.
type Count = BTreeMap<String, usize>;

/// Each file that somebody made. A file that both sides remove is removed one
/// time, and a copy is a file of its own.
#[derive(Default)]
struct Ledger {
    /// The content, and whether somebody removed or replaced the file.
    files: Vec<(Vec<u8>, bool)>,
    /// Which file the user has at a path of this device, and which one a cloud
    /// object holds.
    here: BTreeMap<String, usize>,
    there: BTreeMap<String, usize>,
    /// Which file was the last one with a content at a path, on either side.
    was_at: BTreeMap<(String, Vec<u8>), usize>,
    /// The files that the user replaced or removed at the place that the other device
    /// gave them. This device can still have them at an old place.
    only_old: BTreeSet<usize>,
    /// The objects that Vapor may remove for the user: a row of the index named them, or
    /// Vapor sent their content. Each one has the paths where that was. Any other object is
    /// a file of another device.
    may_go: BTreeMap<String, BTreeSet<String>>,
    /// The objects that another device put in the place of the file that they are a copy
    /// of. Only a row of that place names them for a removal there.
    put_back: BTreeSet<String>,
    /// A file whose cloud object a move of Vapor gave to an equal one, and that one.
    gave_away: BTreeSet<(usize, usize)>,
    /// The objects that Vapor gave the place that they have.
    by_vapor: BTreeSet<String>,
    /// The first cloud object of each file.
    own: BTreeMap<usize, String>,
    /// The files that another device touched, and the files that somebody copied, with
    /// their copies.
    touched: BTreeSet<usize>,
    /// The equal files that traded their places, see [`Book::trades_its_place`].
    traded: BTreeSet<(usize, usize)>,
    /// Which side a person made a copy on, of which file, and the path of that one.
    copies: BTreeMap<usize, (Who, usize, String)>,
    /// The files that a person took away from their last place on a side, until Vapor
    /// carried that, or the side has the file again.
    removed_by: BTreeSet<(Who, usize)>,
    /// The files that came down from the cloud and are on this device now.
    came_down: BTreeSet<usize>,
    /// The files that the user gave another place, and not with a folder.
    by_hand: BTreeSet<usize>,
    /// What the user, or the other device, took away from a path, until Vapor has
    /// done the same on the other side. In that time an edit can go over a copy of
    /// the version that it began with, and a removal can take an equal copy along.
    /// Then the copy counts as replaced or removed.
    left_here: Acts,
    left_there: Acts,
    /// The same for a cloud object, by its id. Vapor carries a copy of a file that
    /// goes as a rename, so an edit of the object follows it to the new name.
    left_in: Acts,
    /// The paths where the user has another file than the index, with the content that
    /// the index still has there. For Vapor, the save of that file goes over that
    /// version. Each one has its path on this device.
    bases: BTreeMap<(String, Vec<u8>), String>,
    /// Each content that Vapor itself took away from a path of the cloud, until the two
    /// sides have it there again.
    taken: BTreeSet<(String, Vec<u8>)>,
    /// The path and the content that each cloud object had before a write of
    /// Vapor, and when. The answer can be lost, or the user can change the file in
    /// that moment. Then Vapor still knows the object as it was before.
    before: BTreeMap<String, Vec<(u64, String, Vec<u8>)>>,
    /// The names that a person gave a file or a folder: who, when, the old one,
    /// and the new one.
    renames: Vec<(Who, u64, String, String)>,
    /// What happened to each file, for a report: the file, when, and what.
    story: Vec<(usize, u64, String)>,
    at_ms: u64,
}

/// An act of a person that Vapor has to carry to the other side.
#[derive(Clone, Copy, Debug)]
struct Act {
    /// When Vapor heard of it.
    heard_ms: Option<u64>,
    /// How long the feed is with each change of the act in it.
    changes: Option<usize>,
    /// The file that the person took away from its place.
    file: Option<usize>,
    /// The person only gave the file another place.
    moved: bool,
    /// The act was at another path. The folder of that path, or the file itself,
    /// has this one on the other side, or got it later.
    copied: bool,
    /// The two sides were alike at the path: the content was gone from the other
    /// side, or it was back on the side of the act.
    carried: bool,
}

impl Act {
    fn of_the_user(now_ms: u64, file: Option<usize>) -> Self {
        Self {
            heard_ms: Some(now_ms),
            ..Self::of_the_other_device(file)
        }
    }

    fn of_the_other_device(file: Option<usize>) -> Self {
        Self {
            heard_ms: None,
            changes: None,
            file,
            moved: false,
            copied: false,
            carried: false,
        }
    }

    /// The same for an act that only gave the file another place.
    fn a_move(self) -> Self {
        Self {
            moved: true,
            ..self
        }
    }

    /// Whether `file` goes when Vapor carries this act. A move takes an equal
    /// copy along that came to the old place, and never the file that moved.
    fn takes(&self, file: usize) -> bool {
        !self.moved || self.file != Some(file)
    }
}

type Acts = BTreeMap<(String, Vec<u8>), Act>;

/// Puts an act at a path. One that was copied from another path does not replace
/// the one that a person did at this path.
fn copy_an_act(acts: &mut Acts, at: (String, Vec<u8>), act: Act) {
    let is_of_its_own = |known: &Act| !known.copied;
    if !act.copied || !acts.get(&at).is_some_and(is_of_its_own) {
        acts.insert(at, act);
    }
}

impl Ledger {
    /// A person gave the folder or the file `from` the name `to`: what is open for
    /// a path under it is open for the new path too.
    fn carry(&mut self, who: Who, now_ms: u64, from: &str, to: &str) {
        let rename = (who, now_ms, from.to_string(), to.to_string());
        self.renames.push(rename);
        for acts in [&mut self.left_here, &mut self.left_there] {
            let of_it = |path: &str| {
                let rest = path.strip_prefix(from);
                rest.is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
            };
            let of_the_folder = acts.iter().filter(|((path, _), _)| of_it(path));
            let carried: Vec<_> = of_the_folder
                .map(|((path, body), act)| {
                    let new = format!("{to}{}", &path[from.len()..]);
                    let copied = true;
                    ((new, body.clone()), Act { copied, ..*act })
                })
                .collect();
            for (at, act) in carried {
                copy_an_act(acts, at, act);
            }
        }
    }

    /// `path`, and where it is after the names that the side `whose` gave a short
    /// time ago. The other side can hear of them later.
    fn also_at(&self, whose: Who, path: &str, now_ms: u64) -> BTreeSet<String> {
        let mut all = BTreeSet::from([path.to_string()]);
        for (who, at_ms, from, to) in &self.renames {
            if *who != whose || now_ms >= at_ms + 120_000 {
                continue;
            }
            let of_it = |path: &String| {
                let rest = path.strip_prefix(from.as_str())?;
                (rest.is_empty() || rest.starts_with('/')).then(|| format!("{to}{rest}"))
            };
            let new: Vec<String> = all.iter().filter_map(of_it).collect();
            all.extend(new);
        }
        all
    }

    /// The feed has each change of the acts of the other device by now.
    fn are_in_the_feed(&mut self, changes: usize) {
        for act in self
            .left_there
            .values_mut()
            .chain(self.left_in.values_mut())
        {
            act.changes.get_or_insert(changes);
        }
    }

    /// Ends the acts that Vapor has done: it heard of them some time ago, the two
    /// sides are alike at the path, and no work waits at the path, above it, or
    /// under it. `places` has the path of each object that an act names. The two
    /// sets have the contents that are at the path of an act on each side, and
    /// `kept` the files that stand in the cloud. `only_there` has those of them
    /// that are not at that path on this device.
    ///
    /// `is_owed` says that the index of Vapor still has the content at the path, and
    /// that the user has it there no more. Vapor carries the act on that evidence, also
    /// when the path was empty in the cloud for a moment and an equal file came there.
    fn end_acts(
        &mut self,
        (now_ms, feed_taken): (u64, usize),
        busy: &[String],
        places: &BTreeMap<String, String>,
        [on_this_device, in_the_cloud]: [&BTreeSet<(String, Vec<u8>)>; 2],
        [kept, only_there]: [&BTreeSet<usize>; 2],
        is_owed: &dyn Fn(&str, &[u8]) -> bool,
    ) {
        let above = |one: &str, other: &str| {
            one.is_empty() || other == one || other.starts_with(&format!("{one}/"))
        };
        let waits_at = |all: &[String], path: &str| {
            let mut all = all.iter();
            all.any(|busy| above(busy, path) || above(path, busy))
        };
        let is_busy = |path: &str| waits_at(busy, path);
        // Work under a name goes to the object, also when the other device gave it
        // another name meanwhile.
        let goes_to = busy
            .iter()
            .flat_map(|path| self.also_at(Who::Cloud, path, now_ms));
        let goes_to: Vec<String> = goes_to.collect();
        let is_open = |act: &mut Act| {
            if act.changes.is_some_and(|changes| feed_taken >= changes) {
                act.heard_ms.get_or_insert(now_ms);
            }
            act.heard_ms.is_none_or(|heard| now_ms < heard + 30_000)
        };
        // An equal file that comes there after that is another one.
        let waits = |act: &mut Act, is_there: bool, is_back: bool| {
            act.carried |= !is_there || is_back;
            !act.carried
        };
        self.left_here.retain(|(path, body), act| {
            let at = (path.clone(), body.clone());
            let (is_there, is_back) = (in_the_cloud.contains(&at), on_this_device.contains(&at));
            let (open, waits) = (is_open(act), waits(act, is_there, is_back));
            // The other device gave the file another place, and Vapor did not
            // decide yet.
            let is_elsewhere =
                !act.moved && act.file.is_some_and(|file| only_there.contains(&file));
            // At rest, a row that is still there is no evidence.
            let is_owed = || !busy.is_empty() && is_owed(path, body);
            open || waits || is_elsewhere || waits_at(&goes_to, path) || is_owed()
        });
        self.left_there.retain(|(path, body), act| {
            let at = (path.clone(), body.clone());
            let (is_there, is_back) = (on_this_device.contains(&at), in_the_cloud.contains(&at));
            let (open, waits) = (is_open(act), waits(act, is_there, is_back));
            open || waits || is_busy(path)
        });
        let held: BTreeSet<usize> = self.here.values().copied().collect();
        self.left_in.retain(|(id, body), act| {
            let path = places.get(id).cloned().unwrap_or_default();
            let at = (path.clone(), body.clone());
            let (is_there, is_back) = (on_this_device.contains(&at), in_the_cloud.contains(&at));
            let (open, waits) = (is_open(act), waits(act, is_there, is_back));
            // The user gave the file another place, and Vapor did not decide yet.
            let is_here = act
                .file
                .is_some_and(|file| held.contains(&file) && !kept.contains(&file));
            open || waits || is_here || is_busy(&path)
        });
    }

    fn makes(&mut self, body: &[u8]) -> usize {
        self.files.push((body.to_vec(), false));
        self.files.len() - 1
    }

    /// The file of `at` when it still has the content `body`.
    fn known(&self, at: Option<&usize>, body: &[u8]) -> Option<usize> {
        at.copied().filter(|file| self.files[*file].0 == body)
    }

    /// Which file with the content `body` was the last one at `path`.
    fn last_at(&self, path: &str, body: &[u8]) -> Option<usize> {
        let was = self.was_at.get(&(path.to_string(), body.to_vec()));
        was.copied().or_else(|| self.some_file_with(body))
    }

    /// Which file has the content `body`, when no path says it. One that nobody
    /// removed comes first, and of those one that no cloud object holds.
    fn some_file_with(&self, body: &[u8]) -> Option<usize> {
        let held: BTreeSet<&usize> = self.there.values().collect();
        let files = self.files.iter().enumerate();
        files
            .filter(|(_, (content, _))| content == body)
            .min_by_key(|(file, (_, gone))| (*gone, held.contains(file)))
            .map(|(file, _)| file)
    }

    /// For each content: how many files had it, and how many of them nobody
    /// removed or replaced.
    fn what_must_stay(&self) -> Vec<(String, usize, usize)> {
        let mut count: BTreeMap<&[u8], (usize, usize)> = BTreeMap::new();
        for (body, gone) in &self.files {
            let (made, must_stay) = count.entry(body).or_default();
            *made += 1;
            *must_stay += usize::from(!gone);
        }
        let text = |body: &[u8]| String::from_utf8_lossy(body).into_owned();
        let count = count.into_iter();
        count
            .map(|(body, (made, must_stay))| (text(body), made, must_stay))
            .collect()
    }

    /// Vapor took the file at `path` away on this device. When the other device
    /// took it away before, wherever the user has it since then, that was its act.
    /// The same holds for an equal copy at that path, or at the path of the object
    /// that it took it out of. A file that still `stands` somewhere is not gone.
    fn vapor_took(&mut self, path: &str, places: &BTreeMap<String, String>, stands: bool) {
        let Some(file) = self.here.remove(path) else {
            return;
        };
        if stands {
            return;
        }
        let body = self.files[file].0.clone();
        let of_the_file = self.left_in.values().any(|act| act.file == Some(file));
        // Vapor can have taken the file along with its folder to another name, and the
        // object is where the file was before.
        let is_its_place = |at: &String| {
            let before = self.was_at.get(&(at.clone(), body.clone()));
            at == path || before == Some(&file)
        };
        let mut acts = self.left_in.keys();
        let of_the_object =
            acts.any(|(id, left)| *left == body && places.get(id).is_some_and(is_its_place));
        let act = self.left_there.get(&(path.to_string(), body));
        let of_the_path = act.is_some_and(|act| act.takes(file));
        let used_up = act.filter(|_| !of_the_file).and_then(|act| act.file);
        let used_up = used_up.filter(|other| self.traded.contains(&(file, *other)));
        let of_the_user = self.only_old.contains(&file);
        let is_removed = self.removed_by.remove(&(Who::Cloud, file));
        let of_the_file = of_the_file || is_removed;
        let why = format!("Vapor took it here at {path}");
        match of_the_file || of_the_object || of_the_path || of_the_user {
            true => {
                self.is_gone(Some(file), &why);
                // One act takes one file, also when two equal files traded their places.
                if let Some(other) = used_up {
                    self.removed_by.remove(&(Who::Cloud, other));
                    self.left_there.retain(|_, act| act.file != Some(other));
                    self.left_in.retain(|_, act| act.file != Some(other));
                }
                let acts = &mut self.left_there;
                acts.retain(|(at, _), act| at != path && act.file != Some(file));
                self.left_in.retain(|_, act| act.file != Some(file));
            }
            false => self.says(file, format!("{why}, and no act explains it")),
        }
    }

    /// Vapor took the object of `file` away from `path`. When the user moved the file
    /// from there, that act is over.
    fn ends_the_move(&mut self, path: &str, body: &[u8], file: usize) {
        let at = (path.to_string(), body.to_vec());
        let act = self.left_here.get(&at);
        if act.is_some_and(|act| act.moved && act.file == Some(file)) {
            self.left_here.remove(&at);
        }
    }

    /// A person removed or replaced the file.
    fn is_gone(&mut self, file: Option<usize>, why: &str) {
        if let Some(file) = file {
            self.files[file].1 = true;
            self.says(file, format!("gone: {why}"));
        }
    }

    /// A person moved a file that was gone. It is gone only when Vapor takes it.
    fn is_back(&mut self, file: usize) {
        self.only_old.remove(&file);
        if std::mem::take(&mut self.files[file].1) {
            self.says(file, "not gone: a person moved it".to_string());
        }
    }

    fn says(&mut self, file: usize, what: String) {
        self.story.push((file, self.at_ms, what));
    }

    /// The story of each file that had the content `body`.
    fn story_of(&self, body: &str) -> String {
        let all = self.files.iter().enumerate();
        let of_it = all.filter(|(_, (content, _))| content == body.as_bytes());
        let tell = |(file, _): (usize, &(Vec<u8>, bool))| {
            let of_the_file = self.story.iter().filter(|(of, ..)| *of == file);
            let lines: String = of_the_file
                .map(|(_, at, what)| format!("\n      {}.{:03} s {what}", at / 1_000, at % 1_000))
                .collect();
            format!("\n    file {file}:{lines}")
        };
        of_it.map(tell).collect()
    }
}

// -- One run ---------------------------------------------------------------

#[derive(Clone, Debug)]
struct Plan {
    /// Where the steps come from, and which of them are left.
    from: u64,
    kept: Vec<usize>,
    /// The order of the requests.
    seed: u64,
    /// See [`AGAIN`].
    saves_again: bool,
    /// See [`PAGE`].
    has_the_page: bool,
    /// See [`EMPTY`].
    has_an_empty_one: bool,
    /// See [`EQUAL`].
    has_equal_ones: bool,
    /// See [`HIDE`].
    has_rules: bool,
    /// See [`MOVES`]. Whether only the user touches these files.
    has_moves: Option<bool>,
    script: Script,
    /// How long the feed can take.
    lag_ms: u64,
    faults: bool,
    /// See [`FAULTS`].
    one_write_in: Option<u64>,
    /// See [`PARTS`].
    in_parts: bool,
    away: Option<Away>,
}

/// This device is away for hours, and the other one works on.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Away {
    /// Before which step it goes.
    at: usize,
    hours: u64,
    how: How,
    /// Google Drive does not know the old place in the feed any more.
    feed_is_lost: bool,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum How {
    /// The daemon does not run. The user can work on this device.
    Stopped,
    /// The lid is closed: the daemon keeps its memory, and its clock stands still.
    Asleep,
    /// The daemon runs and the user can work, and no request gets through.
    Offline,
}

impl std::fmt::Display for Away {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let feed = if self.feed_is_lost { "lost" } else { "kept" };
        write!(f, "{}-{}-{:?}-{feed}", self.at, self.hours, self.how)
    }
}

impl Away {
    /// An absence in one of `one_in` seeds. It has numbers of its own, so the steps
    /// of a seed stay what they are.
    fn of(seed: u64, one_in: u64, steps: usize) -> Option<Self> {
        let mut rng = Rng(seed ^ 0x00a3_a7a1);
        rng.one_in(one_in as usize).then(|| Self {
            at: rng.below(steps + 1),
            hours: rng.pick(&[1, 30, 72]),
            how: rng.pick(&[How::Stopped, How::Asleep, How::Offline]),
            feed_is_lost: rng.one_in(4),
        })
    }

    /// The words that `Display` writes.
    fn read(said: &str) -> Self {
        let parts: Vec<&str> = said.split('-').collect();
        let hows = [How::Stopped, How::Asleep, How::Offline];
        let mut hows = hows.into_iter();
        Self {
            at: parts[0].parse().expect("a step"),
            hours: parts[1].parse().expect("hours"),
            how: hows
                .find(|how| format!("{how:?}") == parts[2])
                .expect("a kind of absence"),
            feed_is_lost: parts[3] == "lost",
        }
    }
}

impl Plan {
    fn from(seed: u64) -> Self {
        // It has numbers of its own, so a seed stays what it is.
        let is_one = |one_in: u64| Rng(seed ^ 0xa6a1).one_in(one_in as usize);
        let has_the_page = |one_in: u64| Rng(seed ^ 0x9a6e).one_in(one_in as usize);
        let has_the_page = number(PAGE).is_some_and(has_the_page);
        let has_an_empty_one = |one_in: u64| Rng(seed ^ 0x0e39).one_in(one_in as usize);
        let has_an_empty_one = number(EMPTY).is_some_and(has_an_empty_one);
        let saves_again = number(AGAIN).is_some_and(is_one);
        let has_equal_ones = |one_in: u64| Rng(seed ^ 0x0e9a).one_in(one_in as usize);
        let mut plan = Self::of(seed, saves_again, has_the_page, has_an_empty_one);
        if number(EQUAL).is_some_and(has_equal_ones) {
            plan.meets_an_equal_file();
        }
        let has_rules = |one_in: u64| Rng(seed ^ 0x41de).one_in(one_in as usize);
        if number(HIDE).is_some_and(has_rules) {
            plan.hides_names();
        }
        let has_moves = |one_in: u64| Rng(seed ^ 0x3a7e).one_in(one_in as usize);
        if number(MOVES).is_some_and(has_moves) {
            plan.moves_and_saves();
        }
        plan
    }

    /// See [`MOVES`].
    fn moves_and_saves(&mut self) {
        let mut rng = Rng(self.from ^ 0x3a7e_5001);
        let names = [
            "old/one.txt",
            "old/two.txt",
            "old/three.txt",
            "old/photos/one.txt",
            "old/photos/two.txt",
            "old-new/one.txt",
        ];
        let moves = |from: &str, to: &str| Step::Rename(from.to_string(), to.to_string());
        let mut next = 0;
        // Each text has the same length.
        let mut body = || {
            next += 1;
            format!("own moved {next:02}")
        };
        // Where each file is, its text, and where it was.
        let mut held: Vec<(String, String, Vec<String>)> = Vec::new();
        let (here, cloud) = (Who::Here, Who::Cloud);
        let same = body();
        let mut at = 0;
        let who = if rng.one_in(3) { cloud } else { here };
        for (nth, name) in ["old/one.txt", "old/photos/one.txt", "old/two.txt"]
            .into_iter()
            .enumerate()
        {
            let text = if nth < 2 || rng.one_in(3) {
                same.clone()
            } else {
                body()
            };
            held.push((name.to_string(), text.clone(), Vec::new()));
            let step = Step::Write {
                path: name.to_string(),
                body: text,
                at_one_time: rng.one_in(4),
            };
            self.script.insert(at, (who, step));
            at += 1;
        }
        let has_the_other = rng.one_in(3);
        let mut at = (at + rng.pick(&[0, 1, 3, 8, 20])).min(self.script.len());
        for _ in 0..5 + rng.below(9) {
            let taken: Vec<String> = held.iter().map(|(name, ..)| name.clone()).collect();
            let mut free: Vec<String> = names.iter().map(|name| name.to_string()).collect();
            free.retain(|name| !taken.contains(name));
            if held.is_empty() || free.len() < 2 {
                break;
            }
            let nth = rng.below(held.len());
            let (name, text, past) = held[nth].clone();
            let to = rng.pick(&free);
            let back = past.iter().rev().find(|name| free.contains(*name)).cloned();
            let mut steps = Vec::new();
            // Gives the file another name, as the last of the steps.
            let goes =
                |steps: &mut Vec<Step>, held: &mut Vec<(String, String, Vec<String>)>, to: &str| {
                    steps.push(moves(&held[nth].0, to));
                    let old = std::mem::replace(&mut held[nth].0, to.to_string());
                    held[nth].2.push(old);
                };
            match rng.below(15) {
                0 => goes(&mut steps, &mut held, &to),
                1 | 2 => goes(&mut steps, &mut held, back.as_ref().unwrap_or(&to)),
                // Two moves in a row.
                3 | 4 => {
                    goes(&mut steps, &mut held, &to);
                    let others: Vec<String> =
                        free.iter().filter(|name| **name != to).cloned().collect();
                    let then = if rng.one_in(2) {
                        name
                    } else {
                        rng.pick(&others)
                    };
                    goes(&mut steps, &mut held, &then);
                }
                // A save, and the rename right after it. In some the save changes nothing.
                5 | 6 => {
                    let new = if rng.one_in(3) { text } else { body() };
                    held[nth].1 = new.clone();
                    steps.push(write(&name, &new));
                    goes(&mut steps, &mut held, back.as_ref().unwrap_or(&to));
                }
                // A write that keeps the date: alone, before a rename, or after it.
                7 | 8 => {
                    let new = body();
                    held[nth].1 = new.clone();
                    let order = rng.below(3);
                    if order == 1 {
                        goes(&mut steps, &mut held, back.as_ref().unwrap_or(&to));
                    }
                    let path = held[nth].0.clone();
                    steps.push(Step::WriteInto { path, body: new });
                    if order == 2 {
                        goes(&mut steps, &mut held, back.as_ref().unwrap_or(&to));
                    }
                }
                // It leaves, and a new file takes the name, in some with the same text.
                9 => {
                    goes(&mut steps, &mut held, &to);
                    let new = if rng.one_in(3) { text } else { body() };
                    let step = Step::Write {
                        path: name.clone(),
                        body: new.clone(),
                        at_one_time: rng.one_in(3),
                    };
                    steps.push(step);
                    held.push((name, new, Vec::new()));
                }
                // A folder gets another name. In some it comes back at once.
                10 | 11 => {
                    let (from, to) = rng.pick(&[("old/photos", "old/pictures"), ("old", "older")]);
                    let is_there = |of: &str| {
                        let of = format!("{of}/");
                        held.iter().any(|(name, ..)| name.starts_with(&of))
                    };
                    let (from, to) = if is_there(from) {
                        (from, to)
                    } else {
                        (to, from)
                    };
                    if is_there(from) && !is_there(to) {
                        steps.push(moves(from, to));
                        if rng.one_in(3) {
                            steps.push(moves(to, from));
                        } else {
                            for (name, _, past) in &mut held {
                                if let Some(rest) = name.strip_prefix(&format!("{from}/")) {
                                    let new = format!("{to}/{rest}");
                                    past.push(std::mem::replace(name, new));
                                }
                            }
                        }
                    }
                }
                // It goes over another one.
                12 if held.len() > 1 => {
                    let over = rng.pick(&taken);
                    if over != name {
                        steps.push(moves(&name, &over));
                        held[nth].0 = over.clone();
                        held[nth].2.push(name);
                        let mut place = 0;
                        held.retain(|(name, ..)| {
                            place += 1;
                            *name != over || place - 1 == nth
                        });
                    }
                }
                13 => {
                    steps.push(Step::Copy(name, to.clone()));
                    held.push((to, text, Vec::new()));
                }
                _ => {
                    let new = body();
                    held[nth].1 = new.clone();
                    let step = Step::Write {
                        path: name,
                        body: new,
                        at_one_time: rng.one_in(3),
                    };
                    steps.push(step);
                }
            }
            if rng.one_in(12) {
                steps.push(Step::Restart);
            }
            for step in steps {
                self.script.insert(at, (here, step));
                at += 1;
            }
            if has_the_other && rng.one_in(3) {
                let name = rng.pick(&taken);
                let step = match rng.below(4) {
                    0 | 1 => moves(&name, &rng.pick(&free)),
                    2 => write(&name, &body()),
                    _ => Step::Remove(name),
                };
                self.script.insert(at, (cloud, step));
                at += 1;
            }
            at = (at + rng.pick(&[0, 0, 0, 0, 1, 2])).min(self.script.len());
        }
        self.has_moves = Some(!has_the_other);
        self.kept = (0..self.script.len()).collect();
    }

    /// See [`HIDE`].
    fn hides_names(&mut self) {
        let mut rng = Rng(self.from ^ 0x41de_0b0e);
        let [a, c, d] = [
            rng.pick(&["src/main.rs", "lib/a/index.js", "notes.txt"]),
            rng.pick(&["src/name-c.rs", "lib/b/name-c.rs", "name-c.rs"]),
            rng.pick(&["src/name-d.rs", "name-d.rs"]),
        ];
        let moves = |from: &str, to: &str| Step::Rename(from.to_string(), to.to_string());
        let rule = |name: &str| write(RULES, &format!("/{name}\n"));
        let out = |name: &str| {
            Step::OnThePage(Page::Out {
                path: name.to_string(),
                aside: "aside-hidden".to_string(),
            })
        };
        let hidden = rng.pick(&["src/name.log", "build/name.rs", "name.bak"]);
        let (here, cloud) = (Who::Here, Who::Cloud);
        let mut steps = match rng.below(8) {
            0 => vec![
                (here, moves(a, c)),
                (here, moves(c, a)),
                (here, write(c, "own second c")),
                (here, rule(a)),
            ],
            1 => {
                let goes = match rng.below(3) {
                    0 => (cloud, moves(d, hidden)),
                    1 => (cloud, out(d)),
                    _ => (here, rule(d)),
                };
                vec![
                    (here, moves(a, c)),
                    (here, moves(c, d)),
                    (here, write(c, "own second c")),
                    goes,
                ]
            }
            _ => {
                let mut steps = Vec::new();
                // Which names the user has a file at.
                let mut held = vec![a];
                for nth in 0..4 + rng.below(4) {
                    let free: Vec<&str> = [a, c, d, hidden]
                        .into_iter()
                        .filter(|name| !held.contains(name))
                        .collect();
                    let step = match rng.below(8) {
                        0..=2 if !free.is_empty() && !held.is_empty() => {
                            let at = rng.below(held.len());
                            let (from, to) = (held.swap_remove(at), rng.pick(&free));
                            held.push(to);
                            (here, moves(from, to))
                        }
                        3 | 4 if free.iter().any(|name| *name != hidden) => {
                            let free: Vec<&str> =
                                free.into_iter().filter(|name| *name != hidden).collect();
                            let to = rng.pick(&free);
                            held.push(to);
                            (here, write(to, &format!("own named {nth}")))
                        }
                        5 => (here, rule(rng.pick(&[a, c, d]))),
                        6 => {
                            let from = rng.pick(&[a, c, d]);
                            let to = rng.pick(&[a, c, d, hidden]);
                            (cloud, moves(from, to))
                        }
                        7 if rng.one_in(2) => (cloud, out(rng.pick(&[a, c, d]))),
                        _ => (here, write(RULES, "# no rule\n")),
                    };
                    steps.push(step);
                }
                steps
            }
        };
        // What stands only at a hidden name never goes to the cloud.
        steps.insert(
            rng.below(steps.len() + 1),
            (here, write("src/secret.log", "own hidden secret")),
        );
        let mut at = rng.below(self.script.len() + 1);
        let first = at;
        for step in steps {
            self.script.insert(at, step);
            at = (at + 1 + rng.pick(&[0, 0, 0, 1])).min(self.script.len());
        }
        // The connection breaks while the first of them is under way.
        if !rng.one_in(3) {
            self.away = Some(Away {
                at: first + 1 + rng.below(3),
                hours: 1,
                how: rng.pick(&[How::Offline, How::Offline, How::Stopped]),
                feed_is_lost: rng.one_in(6),
            });
        }
        self.has_rules = true;
        self.kept = (0..self.script.len()).collect();
    }

    /// See [`EQUAL`]. It puts its steps between the others.
    fn meets_an_equal_file(&mut self) {
        let mut rng = Rng(self.from ^ 0x0e9a_10c5);
        let page = |act: Page| (Who::Cloud, Step::OnThePage(act));
        let old = rng.pick(&[
            "equal/old.txt",
            "equal/deep/old.txt",
            "equal/deep/new.txt",
            "old-equal.txt",
        ]);
        let new = "equal/new.txt".to_string();
        let script = &mut self.script;
        let mut at = 0;
        let comes = |script: &mut Script, at: &mut usize, step: (Who, Step), apart: usize| {
            script.insert(*at, step);
            *at = (*at + 1 + apart).min(script.len());
        };
        // The folder is there, with a file of its own, so it never goes.
        comes(
            script,
            &mut at,
            (Who::Cloud, write("equal/stays.txt", "own stays")),
            0,
        );
        if old.starts_with("equal/deep/") {
            comes(
                script,
                &mut at,
                (Who::Cloud, write("equal/deep/stays.txt", "own deep")),
                0,
            );
        }
        let older = !rng.one_in(3);
        let brings = Page::Bring {
            path: old.to_string(),
            files: vec![(String::new(), THE_EQUAL.to_string())],
            older,
        };
        // In some the user had the file before, with another text.
        let was_there = rng.one_in(3);
        if was_there {
            comes(script, &mut at, (Who::Here, write(&new, "own before")), 0);
        }
        let apart = rng.below(script.len().max(1));
        comes(script, &mut at, page(brings), apart);
        let writes = (Who::Here, write(&new, THE_EQUAL));
        let takes = page(Page::Take {
            from: old.to_string(),
            to: new.clone(),
        });
        let (first, second) = match rng.one_in(3) {
            true => (takes, writes),
            false => (writes, takes),
        };
        let apart = rng.pick(&[0, 0, 0, 1, 2]);
        comes(script, &mut at, first, apart);
        let apart = rng.below(5);
        comes(script, &mut at, second, apart);
        if rng.one_in(4) {
            comes(script, &mut at, (Who::Here, Step::Restart), 0);
        }
        if !rng.one_in(4) {
            let to = (!rng.one_in(2)).then(|| "equal/again.txt".to_string());
            let leaves = Page::Part {
                path: new,
                // The file of the user is the younger one when it is new.
                has_the_path: older || !was_there,
                to,
            };
            comes(script, &mut at, page(leaves), 0);
        }
        self.has_equal_ones = true;
        self.kept = (0..self.script.len()).collect();
    }

    fn of(seed: u64, saves_again: bool, has_the_page: bool, has_an_empty_one: bool) -> Self {
        let mut rng = Rng(seed);
        let mut here = Author {
            who: Who::Here,
            rng: Rng(rng.next()),
            next: 0,
        };
        let mut cloud = Author {
            who: Who::Cloud,
            rng: Rng(rng.next()),
            next: 0,
        };
        // Some seeds have work on this device only.
        let cloud_works = !rng.one_in(3);
        let mut queues: [VecDeque<Step>; 2] = Default::default();
        for _ in 0..1 + rng.below(3) {
            queues[0].extend(here.tool());
        }
        if cloud_works {
            for _ in 0..1 + rng.below(3) {
                queues[1].extend(cloud.tool());
            }
        }
        // After a stop, nothing says that a file with the old date was written.
        let only_the_event_tells = |step: &Step| matches!(step, Step::WriteInto { .. });
        if rng.one_in(6) && !queues[0].iter().any(only_the_event_tells) {
            let at = rng.below(queues[0].len() + 1);
            queues[0].insert(at, Step::Restart);
        }
        let mut script = Vec::new();
        while !queues[0].is_empty() || !queues[1].is_empty() {
            let side = rng.below(2);
            if let Some(step) = queues[side].pop_front() {
                script.push(([Who::Here, Who::Cloud][side], step));
            }
        }
        let away = saves_again.then(|| Self::saves_again(seed, &mut script));
        if has_the_page {
            Self::works_on_the_page(seed, &mut script);
        }
        if has_an_empty_one {
            let mut rng = Rng(seed ^ 0x0e39_7001);
            let folder = format!("{}/empty", rng.pick(&FOLDERS));
            script.insert(
                rng.below(script.len() + 1),
                (Who::Here, Step::MakeFolder(folder)),
            );
        }
        let of_its_own = || Away::of(seed, number(AWAY)?, script.len());
        Self {
            from: seed,
            saves_again,
            has_the_page,
            has_an_empty_one,
            has_equal_ones: false,
            has_rules: false,
            has_moves: None,
            kept: (0..script.len()).collect(),
            seed,
            away: away.flatten().or_else(of_its_own),
            script,
            lag_ms: rng.pick(&[0, 0, 2_000, 8_000]),
            faults: rng.one_in(3) || number(FAULTS).is_some(),
            one_write_in: number(FAULTS),
            // It has numbers of its own, so a seed stays what it is.
            in_parts: number(PARTS)
                .is_some_and(|one_in| Rng(seed ^ 0x7a27).one_in(one_in as usize)),
        }
    }
}

impl Plan {
    /// The user saves one file again and again, and then it gets another name. In one of
    /// two seeds this device goes away before one of these steps, and in some of the
    /// others the daemon starts again before the new name.
    fn saves_again(seed: u64, script: &mut Script) -> Option<Away> {
        let mut rng = Rng(seed ^ 0x5a5a_a6a1);
        let file = rng.pick(&FILES).to_string();
        let mut steps: Vec<Step> = (0..2 + rng.below(2))
            .map(|nth| write(&file, &format!("own again-{nth}")))
            .collect();
        let goes_away = rng.one_in(2);
        if !goes_away && rng.one_in(2) {
            steps.push(Step::Restart);
        }
        let new = rng.pick(&["src/again.rs", "lib/again.js", "again.txt"]);
        steps.push(Step::Rename(file, new.to_string()));
        let mut at = rng.below(script.len() + 1);
        let mut places = Vec::new();
        for step in steps {
            script.insert(at, (Who::Here, step));
            places.push(at);
            at = (at + 1 + rng.below(3)).min(script.len());
        }
        goes_away.then(|| Away {
            at: rng.pick(&places[1..]),
            hours: rng.pick(&[1, 30]),
            how: rng.pick(&[How::Stopped, How::Stopped, How::Asleep, How::Offline]),
            feed_is_lost: rng.one_in(4),
        })
    }

    /// A person works on the web page of Google Drive, one to three times, while all the
    /// others work.
    fn works_on_the_page(seed: u64, script: &mut Script) {
        let mut rng = Rng(seed ^ 0x9a6e_0b0e);
        let mut next = 0;
        let mut text = move || {
            next += 1;
            format!("own p{next:05}")
        };
        for nth in 0..1 + rng.below(3) {
            let one = match rng.one_in(3) {
                true => rng.pick(&FILES),
                false => rng.pick(&FOLDERS),
            };
            let path = one.to_string();
            let other = match rng.one_in(3) {
                true => rng.pick(&FILES),
                false => rng.pick(&FOLDERS),
            };
            let new = format!("p{nth}");
            let mut files = |rng: &mut Rng| -> Files {
                let mut names = vec!["index.js", "LICENSE", "main.rs", "p.txt"];
                names.truncate(1 + rng.below(4));
                let names = names.into_iter();
                names.map(|name| (name.to_string(), text())).collect()
            };
            let older = rng.one_in(2);
            let mut steps = match rng.below(10) {
                // What another person made some time ago gets the name of ours.
                0 | 1 => {
                    let from = format!("theirs-{new}");
                    let files = files(&mut rng);
                    vec![
                        Page::Bring {
                            path: from.clone(),
                            files,
                            older,
                        },
                        Page::Take {
                            from,
                            to: path.clone(),
                        },
                    ]
                }
                2 => vec![Page::Take {
                    from: other.to_string(),
                    to: path.clone(),
                }],
                3 => vec![Page::Folder {
                    path: path.clone(),
                    files: files(&mut rng),
                }],
                4 => {
                    let path = match rng.one_in(3) {
                        true => format!("lib/from-{new}"),
                        false => path.clone(),
                    };
                    let mut files = files(&mut rng);
                    if rng.one_in(3) {
                        files.truncate(1);
                        files[0].0.clear();
                    }
                    vec![Page::Bring { path, files, older }]
                }
                5 | 6 => {
                    let restores = Page::Restore(path.clone());
                    match rng.below(4) {
                        0 => vec![Page::ForGood(path.clone())],
                        1 => vec![restores],
                        _ => vec![Page::Star(path.clone()), restores],
                    }
                }
                7 => {
                    let aside = format!("aside-{new}");
                    let path = path.clone();
                    let out = Page::Out {
                        path: path.clone(),
                        aside: aside.clone(),
                    };
                    match rng.one_in(3) {
                        true => vec![out],
                        false => vec![out, Page::Back { path, aside }],
                    }
                }
                8 => {
                    let copy = format!("copy-{new}");
                    let takes = Page::Take {
                        from: copy.clone(),
                        to: path.clone(),
                    };
                    script.insert(
                        rng.below(script.len() + 1),
                        (Who::Cloud, Step::Copy(path.clone(), copy.clone())),
                    );
                    vec![takes]
                }
                _ => {
                    let file = rng.pick(&FILES).to_string();
                    match rng.below(4) {
                        0 | 1 => vec![Page::DeleteVersion(file)],
                        2 => vec![Page::Lock(file.clone()), Page::Unlock(file)],
                        _ => vec![Page::Star(path.clone())],
                    }
                }
            };
            // Later one of two with one name gets another one, or goes.
            if rng.one_in(3) {
                steps.push(Page::Part {
                    path: path.clone(),
                    has_the_path: rng.one_in(2),
                    to: (!rng.one_in(3)).then(|| format!("parted-{new}")),
                });
            }
            let mut at = rng.below(script.len() + 1);
            for step in steps {
                // What comes out of the trash or is deleted for good went into it before.
                let goes = match &step {
                    Page::Restore(_) | Page::ForGood(_) => !rng.one_in(3),
                    _ => false,
                };
                if goes {
                    let who = rng.pick(&[Who::Cloud, Who::Cloud, Who::Here]);
                    script.insert(at, (who, Step::Remove(path.clone())));
                    at = (at + 1 + rng.below(3)).min(script.len());
                }
                script.insert(at, (Who::Cloud, Step::OnThePage(step)));
                at = (at + 1 + rng.below(4)).min(script.len());
            }
        }
    }

    /// Whether the user saves a file before the other device removes a backup of it.
    fn saves_a_file_with_a_backup(&self) -> bool {
        let steps = || self.script.iter().enumerate();
        steps().any(|(_, (who, step))| {
            let Step::Rename(file, backup) = step else {
                return false;
            };
            if *who != Who::Cloud || !backup.contains(".bak-") {
                return false;
            }
            let goes = |(_, (who, step)): &(usize, &(Who, Step))| {
                *who == Who::Cloud && *step == Step::Remove(backup.clone())
            };
            let end = steps().find(goes).map_or(usize::MAX, |(at, _)| at);
            steps()
                .take_while(|(at, _)| *at < end)
                .any(|(_, (who, step))| {
                    *who == Who::Here
                        && match step {
                            Step::Write { path, .. } | Step::WriteInto { path, .. } => path == file,
                            Step::Rename(_, to) => to == file,
                            _ => false,
                        }
                })
        })
    }

    /// Whether both sides work, and not only with a step or two.
    fn is_busy(&self) -> bool {
        let of = |side: Who| self.script.iter().filter(|(who, _)| *who == side).count();
        self.script.len() >= 12 && of(Who::Here) > 0 && of(Who::Cloud) > 0
    }

    /// The same steps, with the requests in another order.
    fn in_order(mut self, count: u64) -> Self {
        self.seed += count * 7_919;
        self
    }
}

impl std::fmt::Display for Plan {
    /// The words that [`Plan::read`] reads.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let kept: Vec<String> = self.kept.iter().map(usize::to_string).collect();
        let (from, order, lag_ms, faults) = (self.from, self.seed, self.lag_ms, self.faults);
        let again = if self.saves_again { "+again" } else { "" };
        let page = if self.has_the_page { "+page" } else { "" };
        let empty = if self.has_an_empty_one { "+empty" } else { "" };
        let equal = if self.has_equal_ones { "+equal" } else { "" };
        let hide = if self.has_rules { "+hide" } else { "" };
        let moves = self.has_moves.map_or("", |_| "+moves");
        let parts = if self.in_parts { "+parts" } else { "" };
        let share = self.one_write_in.filter(|_| faults);
        let share = share.map(|one_in| one_in.to_string());
        let faults = format!(
            "{faults}{}{again}{page}{empty}{equal}{hide}{moves}{parts}",
            share.unwrap_or_default()
        );
        write!(f, "{from}:{order}:{lag_ms}:{faults}:{}", kept.join(","))?;
        match self.away {
            Some(away) => write!(f, ":{away}"),
            None => Ok(()),
        }
    }
}

impl Plan {
    fn read(said: &str) -> Self {
        let parts: Vec<&str> = said.split(':').collect();
        let seed = parts[0].parse().expect("a seed");
        let is_said = |word: &str| parts[3].contains(word);
        let mut plan = Self::of(seed, is_said("+again"), is_said("+page"), is_said("+empty"));
        if is_said("+equal") {
            plan.meets_an_equal_file();
        }
        if is_said("+hide") {
            plan.hides_names();
        }
        if is_said("+moves") {
            plan.moves_and_saves();
        }
        plan.seed = parts[1].parse().expect("an order");
        plan.lag_ms = parts[2].parse().expect("a time");
        plan.faults = parts[3].starts_with("true");
        let share = parts[3].trim_start_matches("true").split('+').next();
        plan.one_write_in = share
            .and_then(|one_in| one_in.parse().ok())
            .or(plan.one_write_in);
        plan.in_parts = parts[3].ends_with("+parts");
        plan.away = parts.get(5).map(|said| Away::read(said));
        if parts[4] != "all" {
            let steps = parts[4].split(',');
            plan.kept = steps.map(|at| at.parse().expect("a step")).collect();
        }
        let all = std::mem::take(&mut plan.script);
        plan.script = plan.kept.iter().map(|at| all[*at].clone()).collect();
        plan
    }
}

struct Run {
    device: Device,
    drive: Arc<Drive>,
    rng: Rng,
    faults: bool,
    /// See [`FAULTS`].
    one_write_in: Option<u64>,
    told: Told,
    /// See [`STRICT`].
    strict: bool,
    /// How many files the user wrote: no two have the same time.
    written: u32,
    /// It counts the workers of the daemon that runs.
    waker: Arc<TickWaker>,
    /// The last save of the user in each file, and what the daemon did at that moment.
    saves: BTreeMap<String, (String, &'static str)>,
    daemon: &'static str,
    /// See [`PAGE`].
    has_the_page: bool,
    /// See [`EQUAL`].
    has_equal_ones: bool,
    /// See [`HIDE`].
    has_rules: bool,
    /// See [`MOVES`]: whether only the user touches these files, and which cloud object each
    /// of them had, by its number.
    moves: Option<(bool, Rng, BTreeMap<u64, String>)>,
}

/// What happened, line by line. It outlasts a run that panics.
type Told = Arc<Mutex<Vec<String>>>;

impl Drop for Run {
    /// A worker that waits at the gate would hold the end of the daemon.
    fn drop(&mut self) {
        self.drive.gate.set_open(true);
        self.device.stop();
    }
}

const ONE_TIME: Duration = Duration::from_secs(499_162_500);

impl Run {
    fn new(plan: &Plan, told: Told) -> Self {
        let began_ms = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .expect("a time")
            .as_millis() as u64;
        let drive = Drive::new(began_ms, 0, plan.seed);
        drive.book().in_parts = plan.in_parts;
        let mut device = Device::new(SyncMode::TwoWay);
        device.now_ms = began_ms;
        device.drive = Some(drive.clone());
        let mut run = Self {
            device,
            drive,
            rng: Rng(plan.seed ^ 0x0bad_cafe),
            faults: false,
            one_write_in: plan.one_write_in,
            told,
            strict: true,
            written: 0,
            waker: Arc::default(),
            saves: BTreeMap::new(),
            daemon: "running",
            has_the_page: plan.has_the_page,
            has_equal_ones: plan.has_equal_ones,
            has_rules: plan.has_rules,
            moves: plan
                .has_moves
                .map(|alone| (alone, Rng(plan.seed ^ 0x3a7e_1a7e), BTreeMap::new())),
        };
        for (count, path) in FILES.iter().enumerate() {
            let shared = path.ends_with("LICENSE") || path.ends_with("same.rs");
            let body = match shared {
                true => "the licence of all".to_string(),
                false => format!("own s{count:05}"),
            };
            run.here(&Step::Write {
                path: path.to_string(),
                body,
                at_one_time: path.starts_with("lib/"),
            });
        }
        crate::logging::kept::begin();
        run.start();
        run.rest("the first sync");
        run.told.lock().expect("lines").clear();
        run.drive.book().writes.clear();
        run.drive.book().lag_ms = plan.lag_ms;
        // Measured: 2 to 3 seconds.
        run.drive.book().marks_after_ms = 2_500;
        run.faults = plan.faults;
        run
    }

    fn tell(&self, line: String) {
        self.told.lock().expect("lines").push(line);
    }

    fn start(&mut self) {
        self.drive.gate.set_open(false);
        self.device.start();
        self.waker = Arc::default();
        let waker = Some(self.waker.clone());
        self.device.running().runtime.enable_transfer_workers(waker);
        let places = self.drive.book().ledger.here.clone();
        for path in places.keys() {
            self.saves_over_the_base_of(path);
        }
    }

    /// The end of a daemon that quits: it saves what it has in memory. Without it, the
    /// daemon ends as in a crash.
    fn quits(&mut self) {
        self.tell("Quits".to_string());
        let now = self.now();
        let runtime = &mut self.device.running().runtime;
        runtime.flush_for_shutdown(now).expect("the last save");
    }

    fn restart(&mut self) {
        self.drive.gate.set_open(true);
        self.device.stop();
        self.start();
    }

    fn tick(&mut self, advance_ms: u64) -> bool {
        let mut book = self.drive.book();
        book.now_ms = self.device.now_ms + advance_ms;
        book.ledger.at_ms = book.now_ms - book.began_ms;
        drop(book);
        self.drive.do_what_is_late();
        vapor_providers::time::run_ahead_by(self.drive.book().ahead());
        let with_a_save = self.files_with_a_landed_save();
        let report = self.device.tick(advance_ms);
        self.tells_what_it_took(&with_a_save);
        let at = self.device.now_ms - self.drive.book().began_ms;
        self.tell(format!("  -- {}.{:03} s", at / 1_000, at % 1_000));
        for line in crate::logging::kept::take() {
            self.tell(format!("       log: {line}"));
        }
        for (_, path, kind, stage, ..) in self.device.runtime().staged_executor.active_stages() {
            let name = self.name_of(&path);
            self.tell(format!("       in work: {name} {kind:?} {stage:?}"));
        }
        self.keep_the_ledger(0);
        self.settle();
        report.staged_executor.active_total == 0
    }

    /// The files of the cloud that this device has at the same path.
    fn came_down(&self, book: &Book) -> BTreeSet<usize> {
        let held = book.ledger.there.iter();
        let held = held.filter(|(id, _)| !book.is_in_the_trash(id));
        let is_here = |(id, file): &(&String, &usize)| {
            let path = book.path_of(id).unwrap_or_default();
            let here = std::fs::read(self.device.local(&path)).ok();
            here.as_ref() == Some(&book.ledger.files[**file].0)
        };
        held.filter(is_here).map(|(_, file)| *file).collect()
    }

    /// Tells the ledger which files Vapor took away on this device, and which acts of
    /// a person it has done, as if it was `later_ms` later.
    fn keep_the_ledger(&self, later_ms: u64) {
        let runtime = self.device.runtime();
        let waits = runtime
            .state_db()
            .list_queue_intents(1_000)
            .expect("the queue");
        let works = runtime.staged_executor.active_stages();
        let busy: Vec<String> = waits
            .iter()
            .map(|intent| self.name_of(&intent.path))
            .chain(works.iter().map(|(_, path, ..)| self.name_of(path)))
            .collect();
        let mut book = self.drive.book();
        let places: Vec<String> = book.ledger.here.keys().cloned().collect();
        for path in &places {
            book.joins(path);
        }
        let taken = std::mem::take(&mut book.ledger.taken).into_iter();
        let is_on_both_sides = |(path, body): &(String, Vec<u8>)| {
            let there = book.at(path).map(|id| &book.objects[&id].body);
            let here = std::fs::read(self.device.local(path)).ok();
            here.as_ref() == Some(body) && there == Some(body)
        };
        let taken = taken.filter(|at| !is_on_both_sides(at)).collect();
        book.ledger.taken = taken;
        // A removal is over when the file is there again, or when Vapor has nothing to
        // carry any more: the index has the file no more.
        book.ledger.came_down = self.came_down(&book);
        let mut removed_by = std::mem::take(&mut book.ledger.removed_by);
        let kept = book.files_in_the_cloud();
        let ledger = &book.ledger;
        let is_here = |file: &usize| {
            ledger.came_down.contains(file) || ledger.here.values().any(|held| held == file)
        };
        let has_a_row = |file: &usize| {
            let mut places = ledger.was_at.iter().filter(|(_, held)| *held == file);
            places.any(|((path, body), _)| {
                let row = runtime.state_db().synced_row(&self.device.local(path));
                let row = row.expect("a row");
                row.is_some_and(|row| row.content_hash.ends_with(&md5_of(body)))
            })
        };
        let mut named = Vec::new();
        for (path, _) in ledger.was_at.keys() {
            let row = runtime.state_db().synced_row(&self.device.local(path));
            let id = row.expect("a row").and_then(|row| row.remote_id);
            let is_known =
                |id: &String| !ledger.put_back.contains(id) || book.at(path).as_ref() == Some(id);
            named.extend(id.filter(is_known).map(|id| (id, path.clone())));
        }
        removed_by.retain(|(who, file)| match who {
            Who::Here => !is_here(file) && (kept.contains(file) || has_a_row(file)),
            Who::Cloud => !kept.contains(file) && has_a_row(file),
        });
        book.ledger.removed_by = removed_by;
        for (id, path) in named {
            book.ledger.may_go.entry(id).or_default().insert(path);
        }
        let took: Vec<String> = book
            .ledger
            .here
            .iter()
            .filter(|(path, file)| {
                let now = std::fs::read(self.device.local(path));
                now.ok().as_ref() != Some(&book.ledger.files[**file].0)
            })
            .map(|(path, _)| path.clone())
            .collect();
        let ids = book.ledger.left_in.keys().map(|(id, _)| id);
        let places = ids
            .filter_map(|id| Some((id.clone(), book.path_of(id)?)))
            .collect();
        for path in took {
            let file = book.ledger.here[&path];
            // Vapor can have given the file, or a folder above it, the name that
            // the other device gave it.
            let body = &book.ledger.files[file].0;
            let has_it = |at: &String| {
                let now = std::fs::read(self.device.local(at));
                !book.ledger.here.contains_key(at) && now.is_ok_and(|now| now == *body)
            };
            let now_ms = book.awake_ms();
            let mut new = book.ledger.also_at(Who::Cloud, &path, now_ms);
            // Or it is in a conflict copy next to its old path.
            let copies: Vec<String> = new.iter().flat_map(|at| self.copies_of(at)).collect();
            new.extend(copies);
            if let Some(new) = new.into_iter().find(has_it) {
                book.ledger.here.remove(&path);
                book.ledger
                    .says(file, format!("Vapor has it here at {new}"));
                book.ledger.here.insert(new, file);
                continue;
            }
            let stands = book.stands(file, Some(&path), None);
            book.ledger.vapor_took(&path, &places, stands);
        }
        let (now_ms, feed_taken) = (book.awake_ms() + later_ms, book.feed_taken);
        let kept = book.files_in_the_cloud();
        book.ledger.only_old.retain(|file| !kept.contains(file));
        let ledger = &book.ledger;
        let of_paths = ledger.left_here.iter().chain(&ledger.left_there);
        let of_objects = ledger.left_in.iter().filter_map(|((id, body), act)| {
            let at = (places.get(id)?.clone(), body.clone());
            (!act.carried).then_some(at)
        });
        let asked: BTreeSet<(String, Vec<u8>)> = of_paths
            .filter(|(_, act)| !act.carried)
            .map(|(at, _)| at.clone())
            .chain(of_objects)
            .collect();
        let is_here = |(path, body): &&(String, Vec<u8>)| {
            std::fs::read(self.device.local(path)).is_ok_and(|now| now == *body)
        };
        let is_there = |(path, body): &&(String, Vec<u8>)| {
            book.at(path)
                .is_some_and(|id| book.objects[&id].body == *body)
        };
        let on_this_device = asked.iter().filter(is_here).cloned().collect();
        let in_the_cloud = asked.iter().filter(is_there).cloned().collect();
        let sides = [&on_this_device, &in_the_cloud];
        let removed = ledger.left_here.values().filter(|act| !act.moved);
        let removed: BTreeSet<usize> = removed.filter_map(|act| act.file).collect();
        let of_the_removed = ledger
            .there
            .iter()
            .filter(|(_, file)| removed.contains(file));
        let only_there = of_the_removed
            .filter(|(id, _)| !book.is_in_the_trash(id))
            .filter(|(id, file)| {
                let path = book.path_of(id).unwrap_or_default();
                !is_here(&&(path, ledger.files[**file].0.clone()))
            })
            .map(|(_, file)| *file)
            .collect();
        let is_owed = |path: &str, body: &[u8]| {
            let here = self.device.local(path);
            let is_back = std::fs::read(&here).is_ok_and(|now| now == body);
            let row = runtime.state_db().synced_row(&here).expect("a row");
            !is_back && row.is_some_and(|row| row.content_hash.ends_with(&md5_of(body)))
        };
        let ledger = &mut book.ledger;
        // An upload that is on its way goes by the row that it began with.
        ledger
            .bases
            .retain(|(_, body), here| is_owed(here, body) || busy.contains(here));
        ledger.end_acts(
            (now_ms, feed_taken),
            &busy,
            &places,
            sides,
            [&kept, &only_there],
            &is_owed,
        );
    }

    /// Waits until each worker waits at the gate or has nothing to do. None of them goes
    /// on then before the test lets it. A worker can wait for a lock that another one
    /// holds at the gate, so the wait is short while one is there. With none there, each
    /// worker is on its way, also when a busy machine gives it no turn for a while.
    fn settle(&self) {
        let look = || {
            let state = self.drive.gate.state();
            let waiting = state.waiting.len();
            let count = (state.arrived, state.done, waiting);
            drop(state);
            (count, self.waker.workers_at_work())
        };
        let mut last = look();
        let mut since = std::time::Instant::now();
        let limit = since + Duration::from_millis(200);
        loop {
            let ((_, _, waiting), workers) = last;
            if waiting >= workers {
                return;
            }
            std::thread::yield_now();
            let now = look();
            let instant = std::time::Instant::now();
            if now != last {
                (last, since) = (now, instant);
            }
            let has_a_lock =
                waiting > 0 && instant.duration_since(since) > Duration::from_millis(2);
            if has_a_lock || instant > limit {
                return;
            }
        }
    }

    /// Lets one request that waits go on. `false` when none waits.
    fn grant(&mut self, any_fault: bool) -> bool {
        let (ticket, waiting) = {
            let state = self.drive.gate.state();
            if state.waiting.is_empty() {
                return false;
            }
            // By their words, so that the order in which the threads came
            // counts for nothing.
            let mut all: Vec<(&u64, &Waiting)> = state.waiting.iter().collect();
            all.sort_by(|left, right| (&left.1.label, left.0).cmp(&(&right.1.label, right.0)));
            let (ticket, waiting) = all[self.rng.below(all.len())];
            (*ticket, waiting.clone())
        };
        let many = self.one_write_in.filter(|_| waiting.writes);
        let one_in = many.unwrap_or(12) as usize;
        let fault = match any_fault && self.faults && self.rng.one_in(one_in) {
            true if many.is_some() => {
                let unanswered = [Fault::AnswerLost, Fault::Late(200), Fault::Late(6_000)];
                self.rng.pick(&unanswered)
            }
            true if waiting.writes => self.rng.pick(&[
                Fault::NotMade,
                Fault::AnswerLost,
                Fault::Late(200),
                Fault::Late(6_000),
                Fault::Busy,
            ]),
            true => self.rng.pick(&[Fault::NotMade, Fault::Busy]),
            false => Fault::None,
        };
        let shown = match fault {
            Fault::None => waiting.label.clone(),
            fault => format!("{} ({fault:?})", waiting.label),
        };
        self.tell(format!("    {shown}"));
        self.let_go(ticket, fault);
        true
    }

    fn let_go(&mut self, ticket: u64, fault: Fault) {
        let mut state = self.drive.gate.state();
        let done = state.done;
        state.granted.insert(ticket, fault);
        self.drive.gate.changed.notify_all();
        let ended = self
            .drive
            .gate
            .changed
            .wait_timeout_while(state, Duration::from_secs(20), |state| state.done == done)
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        drop(ended);
        self.settle();
    }

    /// A device in sync, with no faults, for steps that a test gives.
    fn in_sync() -> Self {
        Self::in_sync_after(1)
    }

    /// The same, with the requests of the first sync in the order `order`.
    fn in_sync_after(order: u64) -> Self {
        let plan = Plan {
            from: 0,
            kept: Vec::new(),
            seed: order,
            script: Vec::new(),
            lag_ms: 0,
            faults: false,
            one_write_in: None,
            in_parts: false,
            saves_again: false,
            has_the_page: false,
            has_an_empty_one: false,
            has_equal_ones: false,
            has_rules: false,
            has_moves: None,
            away: None,
        };
        Self::new(&plan, Told::default())
    }

    /// The one request that waits now and has `label` in its words.
    fn waiting(&self, label: &str) -> u64 {
        let state = self.drive.gate.state();
        let mut waiting = state.waiting.iter();
        let found = waiting.find(|(_, waiting)| is_one_of(&waiting.label, label));
        *found.expect("a request that waits").0
    }

    /// The same as [`Self::run_up_to`], for a request that has to come. When it does
    /// not, the test says what came in its place.
    fn reaches(&mut self, label: &str, held: Option<u64>, step_ms: u64) {
        if !self.run_up_to(label, held, step_ms) {
            let told = self.told.lock().expect("lines");
            let repeats = |line: &&String| {
                let line = line.trim_start();
                ["-- ", "in work", "GET changes"]
                    .iter()
                    .any(|word| line.starts_with(word))
            };
            let all: Vec<&String> = told.iter().filter(|line| !repeats(line)).collect();
            panic!("no request comes with {label}:\n{all:#?}");
        }
    }

    /// Lets every request but `held` go on, in steps of `step_ms`, until one
    /// waits whose words have `label` in them. That one waits on. `false` when
    /// none comes in 240 steps.
    fn run_up_to(&mut self, label: &str, held: Option<u64>, step_ms: u64) -> bool {
        for _ in 0..240 {
            if self.let_others_go(held, Some(label)) {
                return true;
            }
            if self.waits_for_a_worker(held) {
                continue;
            }
            self.tick(step_ms);
        }
        false
    }

    /// Lets `ms` go by, and every request with it.
    fn run_for(&mut self, ms: u64) {
        let until = self.device.now_ms + ms;
        while self.device.now_ms < until {
            self.let_others_go(None, None);
            if self.waits_for_a_worker(None) {
                continue;
            }
            self.tick((until - self.device.now_ms).min(1_000));
        }
    }

    /// Lets everything happen that a late write leads to. The check for it gives the
    /// engine a minute.
    fn run_past_the_check(&mut self) {
        self.run_for(80_000);
    }

    /// Whether a request came from a worker that was busy with something else,
    /// with none but `held` at the gate. The worker gets some real time for it: a
    /// slow disk must not let the clock of the test run ahead. Next to a held
    /// request it gets less, because it can wait for a lock of that one.
    fn waits_for_a_worker(&self, held: Option<u64>) -> bool {
        let limit = Duration::from_millis(if held.is_some() { 50 } else { 10_000 });
        self.waits_for_a_worker_until(held, std::time::Instant::now() + limit)
    }

    /// The jobs of the pool count, and so does each call with a thread of its own: a
    /// poll of the feed, a list of the scan, a look at a root.
    fn waits_for_a_worker_until(&self, held: Option<u64>, until: std::time::Instant) -> bool {
        let at_the_gate = || {
            let state = self.drive.gate.state();
            let is_held = |ticket: &u64| Some(*ticket) == held;
            let held = state
                .waiting
                .keys()
                .filter(|ticket| is_held(ticket))
                .count();
            (held, state.waiting.len() > held)
        };
        while self.waker.workers_at_work() > at_the_gate().0 && std::time::Instant::now() < until {
            if at_the_gate().1 {
                return true;
            }
            std::thread::yield_now();
        }
        false
    }

    /// Runs until the download of `path` is in work, and gives its request that
    /// waits.
    fn run_until_it_comes_down(&mut self, path: &str) -> u64 {
        let object = self.drive.book().at(path).expect("an object");
        let look = format!("GET files/{object}");
        let here = self.device.local(path);
        loop {
            assert!(self.run_up_to(&look, None, 250), "no look at {path}");
            let ticket = self.waiting(&look);
            let stages = self.device.runtime().staged_executor.active_stages();
            let comes_down = stages.iter().any(|(_, at, kind, stage, ..)| {
                *at == here
                    && *kind == PendingIntentKind::Download
                    && *stage == crate::executor::ExecutionStage::Download
            });
            if comes_down {
                return ticket;
            }
            self.let_go(ticket, Fault::None);
            self.tick(250);
        }
    }

    /// The stage of the download of `path`, when it is in work.
    fn stage_of_the_download(&self, path: &str) -> Option<crate::executor::ExecutionStage> {
        let here = self.device.local(path);
        let stages = self.device.runtime().staged_executor.active_stages();
        let mut downloads = stages
            .iter()
            .filter(|(_, at, kind, ..)| *at == here && *kind == PendingIntentKind::Download);
        downloads.next().map(|(_, _, _, stage, ..)| *stage)
    }

    /// Lets every request go on, in steps of `step_ms`, and each look at the entry `id`
    /// fails. `ends` gets the number of looks for the plan of the download of `path`
    /// that failed.
    fn looks_fail_until(
        &mut self,
        id: &str,
        path: &str,
        step_ms: u64,
        ends: impl Fn(&Self, usize) -> bool,
    ) {
        let look = format!("GET files/{id}");
        let mut failed = 0;
        for _ in 0..10_000 {
            if ends(self, failed) {
                return;
            }
            if self.let_others_go(None, Some(&look)) {
                let stage = self.stage_of_the_download(path);
                failed += usize::from(stage == Some(crate::executor::ExecutionStage::Planner));
                self.tell(format!("    {look} (NotMade)"));
                self.let_go(self.waiting(&look), Fault::NotMade);
            } else if !self.waits_for_a_worker(None) {
                self.tick(step_ms);
            }
        }
        panic!("the look at {path} does not come to its end");
    }

    /// Lets every request go on but those that `is_kept` names by their ticket and their
    /// words, and then the clock. The clock waits until each worker is done or waits at
    /// the gate, however slow the machine is.
    fn passes(&mut self, step_ms: u64, is_kept: &dyn Fn(u64, &str) -> bool) {
        let limit = std::time::Instant::now() + Duration::from_secs(10);
        loop {
            let (other, at_the_gate) = {
                let state = self.drive.gate.state();
                let mut waiting = state.waiting.iter();
                let other = waiting.find(|(ticket, one)| !is_kept(**ticket, &one.label));
                let other = other.map(|(ticket, one)| (*ticket, one.label.clone()));
                (other, state.waiting.len())
            };
            if let Some((ticket, words)) = other {
                self.tell(format!("    {words}"));
                self.let_go(ticket, Fault::None);
            } else if self.waker.workers_at_work() <= at_the_gate
                || std::time::Instant::now() > limit
            {
                break;
            } else {
                std::thread::yield_now();
            }
        }
        self.tick(step_ms);
    }

    /// The requests that wait now and have `label` in their words.
    fn all_waiting(&self, label: &str) -> BTreeSet<u64> {
        let state = self.drive.gate.state();
        let waiting = state.waiting.iter();
        let these = waiting.filter(|(_, one)| is_one_of(&one.label, label));
        these.map(|(ticket, _)| *ticket).collect()
    }

    /// Lets every request that waits go on, but those that have `label` in their
    /// words. The answer is whether one of these waits.
    fn let_all_go_but(&mut self, label: &str) -> bool {
        loop {
            let (is_held, other) = {
                let state = self.drive.gate.state();
                let is_it = |waiting: &Waiting| waiting.label.contains(label);
                let mut others = state.waiting.iter().filter(|(_, one)| !is_it(one));
                let other = others.next().map(|(at, one)| (*at, one.label.clone()));
                (state.waiting.values().any(is_it), other)
            };
            let Some((ticket, words)) = other else {
                return is_held;
            };
            self.tell(format!("    {words}"));
            self.let_go(ticket, Fault::None);
        }
    }

    /// Lets every request that waits go on, but `held`, until one has `label` in
    /// its words, or none waits any more.
    fn let_others_go(&mut self, held: Option<u64>, label: Option<&str>) -> bool {
        loop {
            let other = {
                let state = self.drive.gate.state();
                let others = || {
                    let all = state.waiting.iter();
                    all.filter(|(ticket, _)| Some(**ticket) != held)
                };
                let is_it =
                    |waiting: &Waiting| label.is_some_and(|label| is_one_of(&waiting.label, label));
                if others().any(|(_, waiting)| is_it(waiting)) {
                    return true;
                }
                others()
                    .map(|(ticket, waiting)| (*ticket, waiting.label.clone()))
                    .next()
            };
            match other {
                Some((ticket, label)) => {
                    self.tell(format!("    {label}"));
                    self.let_go(ticket, Fault::None);
                }
                None => return false,
            }
        }
    }

    /// Lets everything end, and gives why it does not.
    fn come_to_rest(&mut self) -> Result<(), String> {
        let mut quiet = 0;
        for round in 0..900 {
            // The check for a late write gives the engine a minute.
            let step = if round < 40 && quiet < 2 {
                1_000
            } else {
                6_000
            };
            let written = self.drive.book().writes.len();
            let nothing_active = self.tick(step);
            // A poll of the feed comes in most rounds. It is no work.
            while self.grant(false) {}
            let runtime = self.device.runtime();
            let depth = runtime.state_db().queue_depth().expect("depth");
            let walks = runtime.running_reconcile_intent_id.is_some();
            let (unread, wrote) = {
                let book = self.drive.book();
                let unread = book.log.last().is_some_and(|(at, _)| *at > book.now_ms);
                (unread, book.writes.len() > written)
            };
            // A copy of a version that an upload went over can wait for minutes after a
            // time with no connection.
            let owes = !self.drive.late.lock().expect("requests").is_empty()
                || self.device.runtime().staged_executor.owes_a_transfer();
            let is_quiet = nothing_active && depth == 0 && !unread && !walks && !wrote && !owes;
            quiet = if is_quiet { quiet + 1 } else { 0 };
            if quiet >= 14 {
                return Ok(());
            }
        }
        let queue: Vec<String> = self
            .device
            .runtime()
            .state_db()
            .list_queue_intents(8)
            .expect("queue")
            .into_iter()
            .map(|intent| {
                format!(
                    "{:?} {} tried {} times: {:?}",
                    intent.kind,
                    self.name_of(&intent.path),
                    intent.attempt_count,
                    intent.last_error
                )
            })
            .collect();
        let runtime = self.device.runtime();
        let active: Vec<_> = runtime.staged_executor.active_stages();
        let scan = runtime.running_reconcile_intent_id;
        let owes = runtime.staged_executor.owes_a_transfer();
        Err(format!(
            "it does not come to rest: queue {queue:?}, in work {active:?}, scan {scan:?}, a copy \
             of a replaced version is owed: {owes}"
        ))
    }

    fn rest(&mut self, what: &str) {
        if let Err(why) = self.come_to_rest() {
            panic!("{what}: {why}");
        }
    }

    /// Whether each act of a person ends in the ledger. It waits for that.
    fn waits_until_each_act_ends(&mut self) -> bool {
        (0..60).any(|_| {
            self.let_others_go(None, None);
            self.tick(6_000);
            let book = self.drive.book();
            let ledger = &book.ledger;
            ledger.left_here.is_empty() && ledger.left_there.is_empty() && ledger.left_in.is_empty()
        })
    }

    /// What the cloud has at `name`.
    fn cloud_text(&self, name: &str) -> String {
        let (_, there) = self.both_sides();
        let at_it = there.into_iter().find(|(path, _)| path == name);
        at_it.expect("a file in the cloud").1
    }

    fn cloud_has(&self, name: &str, text: &str) -> bool {
        self.both_sides()
            .1
            .contains(&(name.to_string(), text.to_string()))
    }

    /// The conflict copies that are next to the file `name` on this device.
    fn copies_of(&self, name: &str) -> Vec<String> {
        let path = self.device.local(name);
        let (Some(folder), Some(file)) = (path.parent(), path.file_name()) else {
            return Vec::new();
        };
        let all = std::fs::read_dir(folder).into_iter().flatten().flatten();
        let is_a_copy = |other: &PathBuf| {
            let other = other.file_name().and_then(|other| other.to_str());
            let copy = other.and_then(crate::conflict::parse_conflict_copy_name);
            copy.is_some_and(|copy| *copy.canonical_file_name == *file)
        };
        all.map(|entry| entry.path())
            .filter(is_a_copy)
            .map(|copy| self.name_of(&copy))
            .collect()
    }

    fn name_of(&self, path: &Path) -> String {
        path.strip_prefix(&self.device.watch_root)
            .unwrap_or(path)
            .to_string_lossy()
            .into_owned()
    }

    fn now(&self) -> SystemTime {
        timestamp_ms(self.device.now_ms)
    }

    /// The name and the content of each file at or under `path` on this device.
    fn files_at(&self, path: &Path) -> Vec<(String, Vec<u8>)> {
        let files = match path.is_file() {
            true => vec![path.to_path_buf()],
            false => files_under(path)
                .iter()
                .map(|name| path.join(name))
                .collect(),
        };
        let read = |file: PathBuf| Some((self.name_of(&file), std::fs::read(&file).ok()?));
        files.into_iter().filter_map(read).collect()
    }

    fn bodies_at(path: &Path) -> Vec<Vec<u8>> {
        if path.is_file() {
            return std::fs::read(path).into_iter().collect();
        }
        files_under(path)
            .iter()
            .filter_map(|name| std::fs::read(path.join(name)).ok())
            .collect()
    }

    /// The watcher reports each path that a tool touched, also one that is gone
    /// again when the daemon looks.
    fn touched(&mut self, path: &Path, kind: FsEventKind) {
        if self.device.running.is_some() {
            self.device.report_local_event(path, kind);
        }
    }

    /// One step of the user. `false` when it could not be made.
    fn here(&mut self, step: &Step) -> bool {
        let now = self.now();
        let set_time = |path: &Path, at: SystemTime| {
            let file = std::fs::File::options().write(true).open(path);
            file.and_then(|file| file.set_modified(at)).expect("time");
        };
        match step {
            Step::Write {
                path,
                body,
                at_one_time,
            } => {
                let target = self.device.local(path);
                if target.is_dir() {
                    return false;
                }
                let parent = target.parent().expect("a folder");
                if std::fs::create_dir_all(parent).is_err() {
                    return false;
                }
                let old = std::fs::read(&target).ok();
                // `tar` and the package tools put another file there. An edit
                // that sets the old date back is nothing that Vapor can see.
                if *at_one_time && old.is_some() {
                    std::fs::remove_file(&target).expect("the old file goes");
                }
                if std::fs::write(&target, body).is_err() {
                    return false;
                }
                let mut book = self.drive.book();
                book.user_saves(path, old, body.as_bytes());
                drop(book);
                self.saves_over_the_base_of(path);
                self.written += 1;
                let at = match at_one_time {
                    true => SystemTime::UNIX_EPOCH + ONE_TIME,
                    false => now + Duration::from_micros(self.written.into()),
                };
                set_time(&target, at);
                self.touched(&target, FsEventKind::Modified);
                true
            }
            Step::WriteInto { path, body } => {
                let target = self.device.local(path);
                let Ok(old) = std::fs::read(&target) else {
                    return false;
                };
                let date = std::fs::metadata(&target).and_then(|file| file.modified());
                std::fs::write(&target, body).expect("the new content");
                set_time(&target, date.expect("a date"));
                let mut book = self.drive.book();
                book.user_saves(path, Some(old), body.as_bytes());
                drop(book);
                self.touched(&target, FsEventKind::Modified);
                true
            }
            Step::WriteNextTo { .. } | Step::OnThePage(_) => false,
            Step::Remove(path) => {
                let target = self.device.local(path);
                let gone = self.files_at(&target);
                let mut paths = vec![target.clone()];
                paths.extend(local_tree_state(&target).into_keys());
                let removed = match target.is_dir() {
                    true => std::fs::remove_dir_all(&target).is_ok(),
                    false => std::fs::remove_file(&target).is_ok(),
                };
                if removed {
                    let mut book = self.drive.book();
                    gone.iter()
                        .for_each(|(name, body)| book.user_takes(name, body));
                    drop(book);
                    for path in paths.iter().rev() {
                        self.touched(path, FsEventKind::Removed);
                    }
                }
                removed
            }
            Step::Rename(from, to) => {
                let (from, to) = (self.device.local(from), self.device.local(to));
                if to.is_dir() || to.starts_with(&from) || !from.exists() {
                    return false;
                }
                let parent = to.parent().expect("a folder");
                if std::fs::create_dir_all(parent).is_err() || from.is_dir() && to.exists() {
                    return false;
                }
                let old = std::fs::read(&to).ok();
                let files = self.files_at(&from);
                let mut book = self.drive.book();
                book.ledger.came_down = self.came_down(&book);
                drop(book);
                let renamed = std::fs::rename(&from, &to).is_ok();
                if renamed {
                    let (old_name, new_name) = (self.name_of(&from), self.name_of(&to));
                    let mut book = self.drive.book();
                    if let Some(old) = old {
                        book.user_takes(&new_name, &old);
                    }
                    for (name, body) in &files {
                        let new = format!("{new_name}{}", &name[old_name.len()..]);
                        let before = book.ledger.was_at.get(&(new.clone(), body.clone()));
                        let before = before.copied();
                        let file = book.user_moves(name, &new, body);
                        if let Some(file) = file {
                            book.is_the_original_again(Who::Here, file, &new);
                            let file = book.ledger.here.get(&new).copied().unwrap_or(file);
                            book.trades_its_place((Who::Here, None), file, &new, before);
                        }
                        // Only its own folder moves an old copy along by chance.
                        let by_hand = file.filter(|_| *name == old_name);
                        book.ledger.by_hand.extend(by_hand);
                    }
                    let now = book.awake_ms();
                    let ledger = &mut book.ledger;
                    ledger.carry(Who::Here, now, &old_name, &new_name);
                    drop(book);
                    for (name, _) in &files {
                        let new = format!("{new_name}{}", &name[old_name.len()..]);
                        self.saves_over_the_base_of(&new);
                    }
                    self.touched(&from, FsEventKind::Renamed);
                    self.touched(&to, FsEventKind::Renamed);
                    // macOS keeps what happened to a file for some seconds, and says it again.
                    if self.moves.as_mut().is_some_and(|(_, rng, _)| rng.one_in(2)) {
                        self.touched(&from, FsEventKind::Modified);
                    }
                }
                renamed
            }
            Step::MakeFolder(path) => std::fs::create_dir_all(self.device.local(path)).is_ok(),
            Step::Copy(from, to) => {
                let (from, to) = (self.device.local(from), self.device.local(to));
                if !from.exists() || to.exists() {
                    return false;
                }
                let names = match from.is_dir() {
                    true => files_under(&from),
                    false => vec![String::new()],
                };
                for name in names {
                    let (from, to) = match name.is_empty() {
                        true => (from.clone(), to.clone()),
                        false => (from.join(&name), to.join(&name)),
                    };
                    std::fs::create_dir_all(to.parent().expect("a folder")).expect("folder");
                    let body = std::fs::read(&from).expect("a file to copy");
                    std::fs::write(&to, &body).expect("the copy");
                    let time = std::fs::metadata(&from).and_then(|file| file.modified());
                    set_time(&to, time.expect("time"));
                    let (from, to) = (self.name_of(&from), self.name_of(&to));
                    let mut book = self.drive.book();
                    let original = book.file_at(&from, &body);
                    book.user_makes(&to, &body);
                    let copy = book.ledger.here[&to];
                    book.is_a_copy(Who::Here, copy, original, &from);
                }
                true
            }
            Step::Restart => {
                self.restart();
                true
            }
        }
    }

    /// The user put a file at `path`. When the index still has another text there, for
    /// Vapor that is a save over that text, also when the file that had it is long
    /// gone. It goes over an equal version in the cloud then.
    fn saves_over_the_base_of(&self, path: &str) {
        let Some(running) = &self.device.running else {
            return;
        };
        let here = self.device.local(path);
        let row = running.runtime.state_db().synced_row(&here);
        let Some(row) = row.expect("a row") else {
            return;
        };
        let mut book = self.drive.book();
        let now = std::fs::read(&here).ok();
        let mut texts = book.ledger.files.iter().map(|(body, _)| body);
        let is_the_base = |body: &&Vec<u8>| row.content_hash.ends_with(&md5_of(body));
        let base = texts
            .find(is_the_base)
            .filter(|base| now.as_ref() != Some(base));
        let Some(base) = base.cloned() else {
            return;
        };
        let now_ms = book.awake_ms();
        for at in book.ledger.also_at(Who::Cloud, path, now_ms) {
            let bases = &mut book.ledger.bases;
            bases.insert((at, base.clone()), path.to_string());
        }
    }

    /// The same step of another device, which works in Google Drive itself.
    fn there(&mut self, step: &Step) -> bool {
        let mut book = self.drive.book();
        let split = |path: &str| match path.rsplit_once('/') {
            Some((folder, name)) => (folder.to_string(), name.to_string()),
            None => (String::new(), path.to_string()),
        };
        fn folder(book: &mut Book, path: &str) -> String {
            let mut at = ROOT.to_string();
            let mut walked = String::new();
            for name in path.split('/').filter(|name| !name.is_empty()) {
                walked = match walked.is_empty() {
                    true => name.to_string(),
                    false => format!("{walked}/{name}"),
                };
                at = match book.folder_at(&walked) {
                    Some(id) => id,
                    None => book.make(&at, name, true, Vec::new(), BTreeMap::new()),
                };
            }
            at
        }
        match step {
            Step::Write { path, body, .. } | Step::WriteNextTo { path, body } => {
                let (parent, name) = split(path);
                let there = match step {
                    Step::Write { .. } => book.at(path),
                    _ => None,
                };
                let body = body.clone();
                match there {
                    Some(id) if book.objects[&id].folder => return false,
                    Some(id) if book.objects[&id].body == body.as_bytes() => {
                        book.write(&id, body.into_bytes());
                    }
                    Some(id) => {
                        book.other_takes(&id);
                        book.write(&id, body.into_bytes());
                        book.other_makes(&id);
                    }
                    None => {
                        let parent = folder(&mut book, &parent);
                        if !book.objects[&parent].folder {
                            return false;
                        }
                        let id =
                            book.make(&parent, &name, false, body.into_bytes(), BTreeMap::new());
                        book.other_makes(&id);
                    }
                }
                true
            }
            Step::Remove(path) => {
                let Some(id) = book.at(path) else {
                    return false;
                };
                // Vapor can have a file of it in the trash for a moment, until it
                // sees that the file has a newer version.
                let mut taken = Vec::new();
                for each in book.tree(&id) {
                    if !book.objects[&each].folder && !book.is_in_the_trash(&each) {
                        taken.extend(book.ledger.there.get(&each).copied());
                    }
                    if !book.objects[&each].folder {
                        book.other_takes(&each);
                    }
                }
                book.objects.get_mut(&id).expect("an object").trashed = true;
                // Two objects of the folder can hold one file.
                for file in taken {
                    let is_here = book.ledger.here.values().any(|held| *held == file);
                    let gone = !is_here && book.object_with(file, None).is_none();
                    let why = format!("the other device removed {path} with it");
                    book.ledger.is_gone(gone.then_some(file), &why);
                }
                let now = book.now_ms;
                book.gone_at.insert(id.clone(), now);
                book.note_tree(&id);
                true
            }
            Step::Rename(from, to) => {
                let (Some(id), None) = (book.at(from), book.at(to)) else {
                    return false;
                };
                let (parent, name) = split(to);
                let parent = folder(&mut book, &parent);
                if book.tree(&id).contains(&parent) || !book.objects[&parent].folder {
                    return false;
                }
                book.other_moves(&id);
                let now = book.awake_ms();
                book.ledger.carry(Who::Cloud, now, from, to);
                let object = book.objects.get_mut(&id).expect("an object");
                (object.parent, object.name) = (parent, name);
                if to.contains(".bak-") {
                    let body = object.body.clone();
                    book.backups.push((id.clone(), to.clone(), body));
                }
                book.note(&id);
                for each in book.tree(&id) {
                    let path = book.path_of(&each).unwrap_or_default();
                    if let Some(file) = book.ledger.there.get(&each).copied() {
                        let at = (path.clone(), book.objects[&each].body.clone());
                        let before = book.ledger.was_at.get(&at).copied();
                        book.is_the_original_again(Who::Cloud, file, &path);
                        let file = book.ledger.there[&each];
                        book.trades_its_place((Who::Cloud, Some(&each)), file, &path, before);
                    }
                }
                book.note_the_places();
                true
            }
            Step::MakeFolder(path) => {
                folder(&mut book, path);
                true
            }
            Step::Copy(from, to) => {
                let (Some(id), None) = (book.at(from), book.at(to)) else {
                    return false;
                };
                let (parent, name) = split(to);
                let parent = folder(&mut book, &parent);
                let mut copies = VecDeque::from([(id, parent, name)]);
                while let Some((id, parent, name)) = copies.pop_front() {
                    let object = book.objects[&id].clone();
                    let new = book.make(
                        &parent,
                        &name,
                        object.folder,
                        object.body.clone(),
                        BTreeMap::new(),
                    );
                    if !object.folder {
                        book.other_makes(&new);
                        let (copy, original) =
                            (book.ledger.there[&new], book.ledger.there.get(&id));
                        let original = original.copied();
                        let from = book.path_of(&id).unwrap_or_default();
                        book.is_a_copy(Who::Cloud, copy, original, &from);
                    }
                    for child in book.children(&id) {
                        if !child.trashed && child.id != new {
                            copies.push_back((child.id.clone(), new.clone(), child.name.clone()));
                        }
                    }
                }
                true
            }
            Step::OnThePage(act) => book.on_the_page(act),
            Step::WriteInto { .. } | Step::Restart => false,
        }
    }

    /// The number of a file and its cloud object, for each file of [`MOVES`] that is in sync.
    fn objects_of_the_moves(&self) -> Vec<(u64, String, Option<String>, bool)> {
        let mut all = Vec::new();
        for top in ["old", "older", "old-new"] {
            let top = self.device.local(top);
            for name in files_under(&top) {
                let path = top.join(name);
                let Ok(file) = std::fs::metadata(&path) else {
                    continue;
                };
                let Some(number) = vapor_platform::fs_ops::number_of_a_file(&file) else {
                    continue;
                };
                let name = self.name_of(&path);
                let row = self.device.running.as_ref().and_then(|_| {
                    let rows = self.device.runtime().state_db();
                    rows.sync_index(&path).expect("a row")
                });
                let book = self.drive.book();
                let object = book.at(&name);
                let is_in_sync = row.is_some_and(|row| {
                    row.remote_id == object
                        && row.local_number == Some(number)
                        && row.local_modified_at.is_some()
                });
                all.push((number, name, object, is_in_sync));
            }
        }
        all
    }

    /// Keeps the object of each file of [`MOVES`]. A number can come again when its file is
    /// gone, so a file that ends is forgotten. A new file at a name takes the object of the
    /// name: that is a save by a new file.
    fn keeps_the_objects(&mut self, step: &Step) {
        if self.moves.is_none() {
            return;
        }
        let now = self.objects_of_the_moves();
        let number_at = |path: &str| {
            let file = std::fs::metadata(self.device.local(path));
            let file = file.ok().filter(|file| file.is_file());
            file.and_then(|file| vapor_platform::fs_ops::number_of_a_file(&file))
        };
        let (ends, takes) = match step {
            Step::Write {
                path, at_one_time, ..
            } => {
                let there = number_at(path);
                let is_new = there.is_none() || *at_one_time;
                let object = self.drive.book().at(path).filter(|_| is_new);
                (there.filter(|_| *at_one_time), object)
            }
            Step::Rename(_, to) => (number_at(to), None),
            Step::Copy(_, to) => (None, self.drive.book().at(to)),
            _ => (None, None),
        };
        let Some((_, _, own)) = self.moves.as_mut() else {
            return;
        };
        own.retain(|number, _| now.iter().any(|(held, ..)| held == number));
        for (number, _, object, is_in_sync) in now {
            if let Some(object) = object.filter(|_| is_in_sync) {
                own.entry(number).or_insert(object);
            }
        }
        own.retain(|number, object| Some(*number) != ends && Some(&*object) != takes.as_ref());
    }

    /// The files of [`MOVES`] that ended with the object of another file.
    fn traded_objects(&self) -> Vec<String> {
        let Some((true, _, own)) = &self.moves else {
            return Vec::new();
        };
        let mut all = self.objects_of_the_moves();
        all.retain(|(number, _, object, _)| {
            own.get(number)
                .is_some_and(|of| Some(of) != object.as_ref())
        });
        let mut said = Vec::new();
        for (number, name, object, _) in all {
            // Another file that has it, or nothing has it any more.
            let of = &own[&number];
            let has_it = self.drive.book().path_of(of).unwrap_or_default();
            said.push(format!(
                "TRADED {name}: {object:?}, and not {of}, which is at {has_it:?}"
            ));
        }
        said
    }

    fn step(&mut self, who: Who, step: &Step) {
        if who == Who::Here {
            self.keeps_the_objects(step);
        }
        let made = match who {
            Who::Here => self.here(step),
            Who::Cloud => self.there(step),
        };
        let mut book = self.drive.book();
        let changes = book.log.len();
        book.ledger.are_in_the_feed(changes);
        drop(book);
        if made && who == Who::Here {
            self.notes_a_save(step);
        }
        let shown = if made { "" } else { " (not possible)" };
        self.tell(format!("{who:?} {step:?}{shown}"));
    }

    fn notes_a_save(&mut self, step: &Step) {
        let under = |path: &str, of: &str| {
            let rest = path.strip_prefix(of);
            rest.is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
        };
        match step {
            Step::Write { path, body, .. } | Step::WriteInto { path, body } => {
                let save = (body.clone(), self.daemon);
                self.saves.insert(path.clone(), save);
            }
            Step::Remove(path) => self.saves.retain(|at, _| !under(at, path)),
            Step::Rename(from, to) => {
                let of_it = self.saves.keys().filter(|at| under(at, from));
                let of_it: Vec<String> = of_it.cloned().collect();
                for at in of_it {
                    let (body, _) = self.saves.remove(&at).expect("a save");
                    let new = format!("{to}{}", &at[from.len()..]);
                    self.saves.insert(new, (body, self.daemon));
                }
            }
            _ => {}
        }
    }

    /// The saves of the user that landed in a file after another device made it a backup,
    /// and that went to the trash with it. No file at their name has them.
    fn saves_in_a_backup(&self, here: &Files, there: &Files, trash: &[Vec<u8>]) -> Vec<String> {
        let book = self.drive.book();
        let mut wrong = Vec::new();
        for (id, backup, before) in &book.backups {
            let body = &book.objects[id].body;
            if body == before || !book.is_in_the_trash(id) {
                continue;
            }
            let text = String::from_utf8_lossy(body).into_owned();
            for (at, (saved, daemon)) in &self.saves {
                let stands = |(name, held): &(String, String)| {
                    *held == text && (name == at || name.contains("~conflict-"))
                };
                if *saved != text || here.iter().chain(there).any(stands) {
                    continue;
                }
                let count = |files: &Files| files.iter().filter(|(_, held)| *held == text).count();
                let in_the_trash = trash.iter().filter(|held| *held == body).count();
                wrong.push(format!(
                    "BACKUP {text:?}: {at} saved with the daemon {daemon}, went with {backup}; \
                     here {}, cloud {}, trash of the device {in_the_trash}",
                    count(here),
                    count(there)
                ));
            }
        }
        wrong
    }

    /// The saves of the user that landed in a backup of the other device: the name of the backup
    /// and the text.
    fn landed_saves(&self) -> Vec<(String, String)> {
        let is_a_save = |body: &str| body.starts_with("own h") || body.starts_with("own again");
        let book = self.drive.book();
        let mut landed: Vec<(String, String)> = Vec::new();
        for (id, backup, before) in &book.backups {
            let versions = book.objects[id].versions.iter().map(|(_, body, _)| body);
            for body in versions.skip_while(|body| *body != before) {
                let text = String::from_utf8_lossy(body).into_owned();
                let one = (backup.clone(), text.clone());
                if body != before && is_a_save(&text) && !landed.contains(&one) {
                    landed.push(one);
                }
            }
        }
        landed
    }

    /// The files here that hold a save of [`Self::landed_saves`].
    fn files_with_a_landed_save(&self) -> Files {
        if self.drive.book().backups.is_empty() {
            return Vec::new();
        }
        let landed = self.landed_saves();
        if landed.is_empty() {
            return Vec::new();
        }
        let files = self.files_at(&self.device.watch_root).into_iter();
        let files = files.map(|(name, body)| (name, String::from_utf8_lossy(&body).into_owned()));
        files
            .filter(|(_, text)| landed.iter().any(|(_, of)| of == text))
            .collect()
    }

    /// Tells of each file with a landed save that Vapor took from its name on this device, and
    /// which side still has the text.
    fn tells_what_it_took(&self, before: &Files) {
        if before.is_empty() {
            return;
        }
        let now = self.files_with_a_landed_save();
        for (name, text) in before.iter().filter(|file| !now.contains(file)) {
            let here = now.iter().any(|(_, held)| held == text);
            let book = self.drive.book();
            let there = book.objects.iter().any(|(id, object)| {
                object.body == text.as_bytes()
                    && !book.is_in_the_trash(id)
                    && book.path_of(id).is_some()
            });
            drop(book);
            self.tell(format!(
                "TAKES {text:?} at {name}: another one here {here}, in the cloud {there}"
            ));
        }
    }

    /// How the saves of the user ended, for a comparison of two forms of Vapor: which landed in
    /// a backup of the other device, where they stand, which conflict copies are here, and what
    /// is asked.
    fn shape_of_the_saves(&self, here: &Files, there: &Files) -> String {
        let is_a_save = |body: &str| body.starts_with("own h") || body.starts_with("own again");
        let landed = self.landed_saves();
        let on = |files: &Files, text: &str| files.iter().filter(|(_, held)| held == text).count();
        let stands: Vec<String> = landed
            .iter()
            .map(|(backup, text)| {
                let names = here.iter().filter(|(_, held)| held == text);
                let names = names.map(|(name, _)| match () {
                    () if name == backup => "the backup",
                    () if name.contains("~conflict-") => "a copy",
                    () if backup.starts_with(name.as_str()) => "its name",
                    () => "another name",
                });
                let names: Vec<&str> = names.collect();
                format!(
                    "{} here and {} there at {names:?}",
                    names.len(),
                    on(there, text)
                )
            })
            .collect();
        let copies = here.iter().filter(|(name, _)| name.contains("~conflict-"));
        let copies: Vec<&str> = copies
            .map(|(_, text)| match () {
                () if landed.iter().any(|(_, of)| of == text) => "of a landed save",
                () if is_a_save(text) => "of a save",
                () => "of another text",
            })
            .collect();
        let twice: BTreeSet<&String> = here
            .iter()
            .map(|(_, text)| text)
            .filter(|text| is_a_save(text) && (on(here, text) > 1 || on(there, text) > 1))
            .collect();
        let asked: Vec<String> = open_questions(&self.device)
            .into_iter()
            .map(|question| question.kind)
            .collect();
        format!(
            "SHAPE landed {stands:?} copies {copies:?} twice {} asked {asked:?}",
            twice.len()
        )
    }

    /// The user wrote `equal/new.txt`, and never took it away. So it stands on both sides
    /// when the equal file left its name, or a question names it.
    fn goes_with_the_equal_one(&self, here: &Files, there: &Files) -> Option<String> {
        let of = ("equal/new.txt".to_string(), THE_EQUAL.to_string());
        let told = self.told.lock().expect("lines");
        let did = |words: &str| {
            let mut all = told.iter();
            all.any(|line| line.contains(words) && !line.contains("(not possible)"))
        };
        let wrote = did("Here Write { path: \"equal/new.txt\", body: \"the one text of two\"");
        let moved = did("Take { from: \"equal/deep/new.txt\"");
        drop(told);
        if !wrote || here.contains(&of) && there.contains(&of) {
            return None;
        }
        let mut asked = open_questions(&self.device).into_iter();
        let is_it = |path: PathBuf| self.name_of(&path) == of.0;
        if asked.any(|question| question.path.is_some_and(is_it)) {
            return None;
        }
        let on = |files: &Files| files.contains(&of);
        Some(format!(
            "WENT ALONG{}: the user wrote {}, and it is here: {}, in the cloud: {}, with no \
             question",
            if moved { " (a move with its name)" } else { "" },
            of.0,
            on(here),
            on(there)
        ))
    }

    /// The files that stand in the cloud, that nobody removed, and that this device has not
    /// and names in no question.
    fn hidden_files(&self, here: &Files) -> Vec<String> {
        let asked: Vec<String> = open_questions(&self.device)
            .into_iter()
            .filter_map(|question| Some(self.name_of(&question.path?)))
            .collect();
        let is_asked = |path: &str| {
            asked.iter().any(|of| {
                let rest = path.strip_prefix(of.as_str());
                rest.is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
            })
        };
        let book = self.drive.book();
        let mut left = here.clone();
        let mut open = Vec::new();
        for id in book.tree(ROOT) {
            let object = &book.objects[&id];
            if object.folder || book.is_in_the_trash(&id) {
                continue;
            }
            let path = book.path_of(&id).unwrap_or_default();
            let text = String::from_utf8_lossy(&object.body).into_owned();
            let is_it = |one: &(String, String)| *one == (path.clone(), text.clone());
            match left.iter().position(is_it) {
                Some(at) => _ = left.swap_remove(at),
                None => open.push((id, path, text)),
            }
        }
        let mut wrong = Vec::new();
        for (id, path, text) in open {
            // Two with one name and one text are one file for a device.
            if here.contains(&(path.clone(), text.clone())) {
                continue;
            }
            // It can be here under another name.
            if let Some(at) = left.iter().position(|(_, of)| *of == text) {
                left.swap_remove(at);
                continue;
            }
            let ledger = &book.ledger;
            let of_the_user = ledger.there.get(&id).is_some_and(|file| {
                let by_the_user = ledger.removed_by.contains(&(Who::Here, *file));
                ledger.files[*file].1 || by_the_user || book.is_removed(*file)
            });
            if of_the_user || is_asked(&path) {
                continue;
            }
            let trash = Self::bodies_at(&self.device.temp.path().join("trash/default"));
            let kind = match trash.iter().any(|of| of == text.as_bytes()) {
                true => "TAKEN",
                false => "HIDDEN",
            };
            wrong.push(format!(
                "{kind} {text:?}: the cloud has it at {path} as {id}, this device has it not, \
                 and no question names it"
            ));
        }
        wrong
    }

    /// The work of the script, with requests and time between its steps.
    fn work(&mut self, script: &Script, away: Option<Away>) {
        let mut left: VecDeque<_> = script.iter().cloned().collect();
        for at in 0..=script.len() {
            if let Some(away) = away.filter(|away| away.at == at) {
                self.goes_away(away, &mut left);
            }
            let Some((who, step)) = left.pop_front() else {
                break;
            };
            self.step(who, &step);
            // Most steps of a tool follow each other at once.
            let moves = match self.rng.below(6) {
                0 => self.rng.below(60),
                1 | 2 => self.rng.below(8),
                _ => 0,
            };
            for _ in 0..moves {
                if self.rng.one_in(3) || !self.grant(true) {
                    let step = self.rng.pick(&[20, 100, 250, 250, 1_000, 2_000, 6_000]);
                    self.tick(step);
                }
            }
        }
        // The end of the work comes with everything in flight.
        for _ in 0..self.rng.below(200) {
            if self.rng.one_in(4) || !self.grant(true) {
                let step = self.rng.pick(&[20, 100, 250, 250, 1_000, 2_000]);
                self.tick(step);
            }
        }
        self.faults = false;
    }

    /// This device is away. The other one works on in that time, and the user too
    /// when they can. What they do comes out of `left`.
    fn goes_away(&mut self, away: Away, left: &mut VecDeque<(Who, Step)>) {
        // It leaves in the middle of its work, and mostly with a write on its way.
        let with_a_write = !self.rng.one_in(4);
        for _ in 0..if with_a_write {
            200
        } else {
            self.rng.below(60)
        } {
            let writes = |one: &Waiting| one.writes;
            if with_a_write && self.drive.gate.state().waiting.values().any(writes) {
                break;
            }
            if self.rng.one_in(3) || !self.grant(true) {
                let step = self.rng.pick(&[20, 100, 250, 250, 1_000, 2_000]);
                self.tick(step);
            }
        }
        // What Vapor has done is over by then: hours later it excuses nothing. An act
        // of a moment ago can still have its work before it.
        self.keep_the_ledger(0);
        self.keep_the_ledger(20_000);
        self.drive.book().forgets_what_is_old();
        self.tell(format!("Away {away:?}"));
        // Nobody works on a device that sleeps, and none starts the daemon.
        let can_be = |(who, step): &(Who, Step)| match who {
            Who::Here => away.how != How::Asleep && !matches!(step, Step::Restart),
            Who::Cloud => true,
        };
        // The steps of one side stay in their order.
        let mut steps = Vec::new();
        let mut here_waits = false;
        let count = self.rng.below(left.len() + 1);
        for _ in 0..left.len() {
            let one = left.pop_front().expect("a step");
            let waits = steps.len() >= count || !can_be(&one) || here_waits && one.0 == Who::Here;
            here_waits |= waits && one.0 == Who::Here;
            match waits {
                true => left.push_back(one),
                false => steps.push(one),
            }
        }
        let count = steps.len();
        match away.how {
            // What waits at the gate is done or lost, and nobody reads the answer.
            How::Stopped => {
                if self.rng.one_in(2) {
                    self.lose_what_waits(away.hours);
                }
                self.drive.gate.set_open(true);
                if self.rng.one_in(2) {
                    self.quits();
                }
                self.device.stop();
            }
            // The lid closes on requests that are about to go out, or on ones that went.
            How::Asleep if self.rng.one_in(3) => {}
            How::Asleep | How::Offline => self.lose_what_waits(away.hours),
        }
        self.daemon = match away.how {
            How::Stopped => "stopped",
            How::Asleep => "asleep",
            How::Offline => "offline",
        };
        let part_ms = away.hours * 3_600_000 / (count as u64 + 1);
        for part in 0..=count {
            match away.how {
                How::Offline => {
                    for _ in 0..12 {
                        self.drive.book().away_ms += part_ms / 12;
                        self.tick(part_ms / 12);
                        self.lose_what_waits(away.hours);
                    }
                }
                How::Stopped | How::Asleep => self.sleeps_for(part_ms),
            }
            if let Some((who, step)) = steps.get(part) {
                self.step(*who, step);
            }
        }
        if away.feed_is_lost {
            let mut book = self.drive.book();
            book.feed_from = book.log.len();
        }
        if away.how == How::Stopped {
            self.start();
        }
        self.tell("Back".to_string());
        self.daemon = "running";
        // The end of the run waits for what is late.
        let soon = self.device.now_ms + 1_800_000;
        for (at, _) in self.drive.late.lock().expect("requests").iter_mut() {
            *at = soon.min(*at);
        }
        // What waited goes out now. Its answer can be lost too, and the daemon can stop.
        if away.how == How::Asleep && self.rng.one_in(2) {
            self.lose_what_waits(1);
            if self.rng.one_in(2) {
                self.restart();
            }
        }
    }

    /// The hours pass for the other device and for Google Drive only.
    fn sleeps_for(&mut self, ms: u64) {
        self.device.now_ms += ms;
        let mut book = self.drive.book();
        book.now_ms = self.device.now_ms;
        book.away_ms += ms;
        book.slept_ms += ms;
        drop(book);
        self.drive.do_what_is_late();
    }

    /// The connection breaks. Each request that waits gets no answer, and Google
    /// Drive has done it, or does it later, or never.
    fn lose_what_waits(&mut self, hours: u64) {
        let waits: Vec<(u64, Waiting)> = {
            let state = self.drive.gate.state();
            let mut waits: Vec<_> = state
                .waiting
                .iter()
                .map(|(at, one)| (*at, one.clone()))
                .collect();
            waits.sort_by(|left, right| (&left.1.label, left.0).cmp(&(&right.1.label, right.0)));
            waits
        };
        for (ticket, waiting) in waits {
            let fault = match waiting.writes {
                true => {
                    // Google Drive carries out no request that is a day old.
                    let later = Fault::Late(hours.min(24) * 1_800_000);
                    self.rng.pick(&[
                        Fault::NotMade,
                        Fault::NotMade,
                        Fault::AnswerLost,
                        Fault::Late(6_000),
                        later,
                    ])
                }
                false => Fault::NotMade,
            };
            self.tell(format!("    {} ({fault:?})", waiting.label));
            self.let_go(ticket, fault);
        }
    }

    /// The name and the content of each file, here and in the cloud.
    fn both_sides(&self) -> (Files, Files) {
        let text = |body: Vec<u8>| String::from_utf8_lossy(&body).into_owned();
        let read = |name: &String| std::fs::read(self.device.local(name)).expect("file");
        let names = files_under(&self.device.watch_root);
        let here = names.into_iter().map(|name| (text(read(&name)), name));
        let there = self.drive.book().files();
        let there = there.into_iter().map(|(name, body)| (name, text(body)));
        let mut here: Vec<_> = here.map(|(body, name)| (name, body)).collect();
        let mut there: Vec<_> = there.collect();
        here.sort();
        there.sort();
        (here, there)
    }

    /// The user asks for a scan of everything.
    fn asks_for_a_scan(&mut self) {
        let (root, now) = (self.device.watch_root.clone(), self.now());
        let runtime = &mut self.device.running().runtime;
        let scan = [(root, PendingIntentKind::ReconcileSubtree, now)];
        let queue = runtime.state_db_mut();
        queue
            .enqueue_intents_coalesced(&scan, crate::safeguards::IntentSource::Fresh)
            .expect("queue a scan");
    }

    /// What is wrong at the end.
    fn judge(&mut self) -> Vec<String> {
        let mut wrong = Vec::new();
        for pass in ["at rest", "after a scan"] {
            if let Err(why) = self.come_to_rest() {
                // An edit in a folder that shares its name waits for a person.
                let waits = "its name in the cloud can be synced";
                let may_wait = self.has_the_page || self.has_equal_ones;
                if !may_wait || !why.contains(waits) {
                    wrong.push(format!("RESTLESS {pass}: {why}"));
                    return wrong;
                }
                self.tell(format!("WAITS {pass}: {why}"));
            }
            let failed = self.device.runtime().state_db().failed_depth();
            let failed = failed.expect("failed");
            if failed > 0 {
                wrong.push(format!("FAILED {pass}: {failed} pieces of work"));
            }
            if pass == "at rest" {
                // The next scan is up to a day away. A file that is old until
                // then is no lost file, so it is only told.
                // The feed may not have been asked since the last change.
                if std::env::var(LATE).is_ok() {
                    for _ in 0..40 {
                        self.tick(6_000);
                        while self.grant(false) {}
                    }
                }
                let (here, there) = self.both_sides();
                let names: BTreeSet<&String> = there.iter().map(|(name, _)| name).collect();
                let asks = names.len() != there.len() || !open_questions(&self.device).is_empty();
                if here != there && !asks {
                    self.tell(format!("LATE: here {here:?}, in the cloud {there:?}"));
                }
                if self.has_the_page || self.has_equal_ones {
                    // A name that two have gets its question when both are ten minutes old.
                    for _ in 0..110 {
                        self.tick(6_000);
                        while self.grant(false) {}
                    }
                }
                self.asks_for_a_scan();
            }
        }
        let (here, there) = self.both_sides();
        let count = |files: &Files| {
            let mut count = Count::new();
            for (_, body) in files {
                *count.entry(body.clone()).or_default() += 1;
            }
            count
        };
        let (held_here, held_there) = (count(&here), count(&there));
        let trash = self.device.temp.path().join("trash/default");
        let trash = Self::bodies_at(&trash);
        wrong.extend(self.saves_in_a_backup(&here, &there, &trash));
        if there.iter().any(|(_, body)| body.starts_with("own hidden")) {
            wrong.push("LEAK: a text that only a hidden file had is in the cloud".to_string());
        }
        for line in self.traded_objects() {
            self.tell(line);
        }
        let shape = self.shape_of_the_saves(&here, &there);
        self.tell(shape);
        if number(BACKUPS).is_some() {
            let told = self.told.lock().expect("lines");
            let last = told.iter().filter(|line| {
                line.starts_with("TAKES") && line.ends_with("here false, in the cloud false")
            });
            wrong.extend(last.map(|line| format!("LAST {line}")));
        }
        if self.has_equal_ones {
            wrong.extend(self.goes_with_the_equal_one(&here, &there));
        }
        if self.has_the_page {
            wrong.extend(self.hidden_files(&here));
        }
        let book = self.drive.book();
        for (body, made, must_stay) in book.ledger.what_must_stay() {
            let of = |count: &Count| count.get(&body).copied().unwrap_or_default();
            let held = of(&held_here).max(of(&held_there));
            let in_the_trash = trash.iter().filter(|of| *of == body.as_bytes()).count();
            let is_somewhere = held > 0 || in_the_trash > 0;
            if held < must_stay && (self.strict || !is_somewhere) {
                let gone = made - must_stay;
                // The text is on both sides, and the lost file is in the trash of this device.
                let left = must_stay - held;
                let is_known = of(&held_here) > 0
                    && of(&held_there) > 0
                    && in_the_trash >= left
                    && book.gave_their_object_away(body.as_bytes()) >= left;
                let kind = if is_known { TRASHED } else { "LOST" };
                let story = book.ledger.story_of(&body);
                wrong.push(format!(
                    "{kind} {body:?}: {made} made, {gone} removed or replaced, {held} left{story}"
                ));
            }
        }
        wrong.extend(book.swapped_objects());
        drop(book);
        let asked: Vec<String> = open_questions(&self.device)
            .into_iter()
            .map(|question| {
                let path = question.path.map(|path| self.name_of(&path));
                format!("{} {}", question.kind, path.unwrap_or_default())
            })
            .collect();
        let (one, other): (BTreeSet<_>, BTreeSet<_>) =
            (here.iter().collect(), there.iter().collect());
        // A hidden file stands on one side only, and that is right. A rule can have come and
        // gone, so each name that one of them hid counts.
        let is_hidden = |(path, _): &&&(String, String)| {
            let by_a_name = path.ends_with(".log") || path.ends_with(".bak");
            let by_a_rule = path.contains("name-") || path == RULES;
            let first = ["src/main.rs", "lib/a/index.js", "notes.txt"].contains(&path.as_str());
            self.has_rules && (by_a_name || by_a_rule || first || path.starts_with("build/"))
        };
        let only_here: Vec<_> = one
            .difference(&other)
            .filter(|one| !is_hidden(one))
            .collect();
        let only_there: Vec<_> = other
            .difference(&one)
            .filter(|one| !is_hidden(one))
            .collect();
        let names: BTreeSet<&String> = there.iter().map(|(name, _)| name).collect();
        let has_twins = names.len() != there.len();
        if asked.is_empty() && !has_twins && (!only_here.is_empty() || !only_there.is_empty()) {
            wrong.push(format!(
                "DIFFERENT: only here {only_here:?}, only in the cloud {only_there:?}"
            ));
        }
        // The daemon catches a panic in one of its threads and goes on.
        let told = self.told.lock().expect("lines");
        let panics = told
            .iter()
            .filter(|line| line.contains(" log: ") && line.contains("panicked"));
        wrong.extend(panics.map(|line| format!("PANIC: {}", line.trim())));
        drop(told);
        let book = self.drive.book();
        if !book.unknown.is_empty() {
            wrong.push(format!("UNKNOWN: {:?}", book.unknown));
        }
        if !wrong.is_empty() {
            wrong.push(format!("here {here:?}"));
            wrong.push(format!("cloud {there:?}"));
            wrong.push(format!("questions {asked:?}"));
        }
        wrong
    }
}

/// Whether the words of a request hold one of `labels`, which `|` keeps apart.
fn is_one_of(words: &str, labels: &str) -> bool {
    labels.split('|').any(|label| words.contains(label))
}

/// What is wrong after a plan, and what happened in it.
type Ran = (Vec<String>, Vec<String>);

/// Runs the plan.
fn run(plan: &Plan, told: Told) -> Ran {
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let mut run = Run::new(plan, told.clone());
        run.strict = std::env::var(STRICT).is_ok();
        run.work(&plan.script, plan.away);
        run.judge()
    }));
    let wrong = result.unwrap_or_else(|panic| {
        let said = panic
            .downcast_ref::<String>()
            .cloned()
            .or_else(|| panic.downcast_ref::<&str>().map(|said| said.to_string()));
        vec![format!("PANIC: {}", said.unwrap_or_default())]
    });
    let told = told.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    (wrong, told.clone())
}

fn write(path: &str, body: &str) -> Step {
    Step::Write {
        path: path.to_string(),
        body: body.to_string(),
        at_one_time: false,
    }
}

/// Loses a file of both sides, with no step of a person: as if Vapor removed it.
fn lose(run: &Run, path: &str) {
    std::fs::remove_file(run.device.local(path)).expect("the file here");
    let mut book = run.drive.book();
    let object = book.at(path).expect("the object");
    book.objects.get_mut(&object).expect("the object").trashed = true;
    book.vapor_removed(&object);
}

/// How much of a table of orders runs. The release gate runs all of it
/// (`scripts/perf.sh`).
#[derive(Clone, Copy, Debug, PartialEq)]
enum Part {
    TierOne,
    All,
}

impl Part {
    /// Whether Tier 1 runs the case too, when it runs one in `one_in`.
    fn takes(self, case: usize, one_in: usize) -> bool {
        self == Self::All || case.is_multiple_of(one_in)
    }
}

/// The cases of the tables here that Tier 1 leaves out, and the others.
#[test]
#[ignore = "the release gate runs it (scripts/perf.sh)"]
fn the_whole_table_of_orders_on_google_drive() {
    a_file_that_nobody_removed_counts(Part::All);
    what_goes_into_a_cloud_folder_that_leaves(Part::All);
    two_files_stay_when_a_move_has_no_answer(Part::All);
    a_write_with_the_old_date_goes_up_when_its_folder_took_a_name(Part::All);
    a_list_and_a_rename_of_this_device(Part::All);
    a_save_with_no_answer_that_lands_in_the_trash(Part::All);
    each_of_two_equal_files_keeps_its_object(Part::All);
    swap_two_names_and_swap_back(Part::All);
}

/// Three files have one content. Both sides remove the folder with two of them,
/// and the third one is lost. Two removals of one file must not hide it.
#[test]
#[cfg_attr(windows, ignore = "no number and no change time of a file there yet")]
fn a_file_that_both_sides_remove_hides_no_lost_one() {
    let mut run = Run::in_sync();
    let folder = "lib".to_string();
    run.step(Who::Here, &Step::Remove(folder.clone()));
    run.step(Who::Cloud, &Step::Remove(folder));
    lose(&run, "src/same.rs");
    let wrong = run.judge();
    let lost = "LOST \"the licence of all\"";
    assert!(wrong.iter().any(|line| line.starts_with(lost)), "{wrong:?}");
}

/// The user has a new file at a name, and the index still has the old text there. Another
/// device puts a file with that old text at the name, and Vapor saves over it. When Vapor
/// itself took the old object away before that, the file of the other device is lost, and
/// it counts. When the other device took it, the equal file stands for it.
#[test]
#[cfg_attr(windows, ignore = "no number and no change time of a file there yet")]
fn a_save_over_an_equal_file_counts_when_vapor_took_the_old_one() {
    let path = |name: &str| name.to_string();
    let count = |how: &str| {
        let mut run = Run::in_sync();
        let object = run.drive.book().at("src/main.rs").expect("the object");
        let copy = Step::Copy(path("src/main.rs"), path("copy.rs"));
        run.step(Who::Cloud, &copy);
        let old = Step::Rename(path("src/main.rs"), path("src/old.rs"));
        let is_a_removal = how.starts_with("a removal of Vapor");
        let takes = match is_a_removal {
            true => Step::Remove(path("src/main.rs")),
            false => old,
        };
        run.step(Who::Here, &takes);
        let saves_later = how.ends_with("before the save");
        if !saves_later {
            run.step(Who::Here, &write("src/main.rs", "own h00001"));
        }
        match how {
            _ if is_a_removal => {
                let mut book = run.drive.book();
                book.vapor_changes(&object, |object| object.trashed = true);
                book.vapor_removed(&object);
            }
            "a move of Vapor" => {
                let mut book = run.drive.book();
                book.vapor_changes(&object, |object| object.name = path("old.rs"));
                book.vapor_wrote(&object, None, Some(path("src/main.rs")));
            }
            _ => run.step(Who::Cloud, &Step::Remove(path("src/main.rs"))),
        }
        if saves_later {
            run.step(Who::Here, &write("src/main.rs", "own h00001"));
        }
        let equal = Step::Rename(path("copy.rs"), path("src/main.rs"));
        run.step(Who::Cloud, &equal);
        let mut book = run.drive.book();
        let over = book.at("src/main.rs").expect("the equal one");
        let new = b"own h00001".to_vec();
        let object = book.objects.get_mut(&over).expect("it");
        let before = std::mem::replace(&mut object.body, new);
        book.vapor_wrote(&over, Some(before), None);
        let all = book.ledger.what_must_stay();
        let of_it = all.into_iter().find(|(body, ..)| body == "own s00004");
        let (_, made, must_stay) = of_it.expect("the text");
        (made, must_stay)
    };
    assert_eq!(count("a removal of Vapor"), (2, 1));
    assert_eq!(count("a removal of Vapor before the save"), (2, 1));
    assert_eq!(count("a move of Vapor"), (2, 2));
    assert_eq!(count("the other device"), (2, 1));
}

/// Vapor takes the object at `path` away, as it does for a person.
fn vapor_takes(run: &Run, path: &str) {
    let mut book = run.drive.book();
    let object = book.at(path).expect("the object");
    book.vapor_changes(&object, |object| object.trashed = true);
    book.vapor_removed(&object);
}

/// How many files with `body` somebody made, and how many of them must stay.
fn must_stay(run: &Run, body: &str) -> (usize, usize) {
    let all = run.drive.book().ledger.what_must_stay();
    let of_it = all.into_iter().find(|(text, ..)| text == body);
    of_it.map_or((0, 0), |(_, made, must_stay)| (made, must_stay))
}

/// Vapor takes the file at `path` away on this device.
fn vapor_takes_here(run: &Run, path: &str) {
    std::fs::remove_file(run.device.local(path)).expect("the file here");
    run.keep_the_ledger(0);
}

/// The user moves a file, and another device renames its folder in that moment. Then the
/// user removes it at its new place. Vapor removes another file there before it takes
/// the object of the first one, also a long time after. The user removed both.
#[test]
#[cfg_attr(windows, ignore = "no number and no change time of a file there yet")]
fn a_file_removed_at_its_new_place_stays_removed() {
    let path = |name: &str| name.to_string();
    for later_ms in [0, 600_000] {
        let mut run = Run::in_sync();
        let to = Step::Rename(path("src/main.rs"), path("lib/b/LICENSE"));
        run.step(Who::Here, &to);
        run.step(Who::Cloud, &Step::Rename(path("src"), path("src-c")));
        run.step(Who::Here, &Step::Remove(path("lib/b/LICENSE")));
        vapor_takes(&run, "lib/b/LICENSE");
        run.keep_the_ledger(later_ms);
        vapor_takes(&run, "src-c/main.rs");
        assert_eq!(must_stay(&run, "own s00004"), (1, 0));
    }
}

/// The user gives one of two equal files another name. When Vapor gives that name to the
/// object of the other one, no text is lost, but each file has the object of the other.
#[test]
#[cfg_attr(windows, ignore = "no number and no change time of a file there yet")]
fn a_file_with_the_object_of_an_equal_one_counts() {
    let path = |name: &str| name.to_string();
    for takes in ["lib/b/LICENSE", "lib/a/LICENSE"] {
        let mut run = Run::in_sync();
        let to = Step::Rename(path("lib/b/LICENSE"), path("lib/b/h0.txt"));
        run.step(Who::Here, &to);
        let mut book = run.drive.book();
        let object = book.at(takes).expect("the object");
        let folder = book.at("lib/b").expect("the folder");
        book.vapor_changes(&object, |object| {
            object.name = path("h0.txt");
            object.parent = folder;
        });
        book.vapor_wrote(&object, None, Some(path(takes)));
        let is_wrong = !book.swapped_objects().is_empty();
        assert_eq!(is_wrong, takes == "lib/a/LICENSE", "{takes}");
    }
}

/// Vapor gives the object of one file to an equal one, and then takes one of the two away
/// here. That is the known fault. With an object that no other file had, it is another one.
#[test]
#[cfg_attr(windows, ignore = "no number and no change time of a file there yet")]
fn only_a_file_that_gave_its_object_away_is_the_known_loss() {
    let path = |name: &str| name.to_string();
    for gives_it_away in [true, false] {
        let mut run = Run::in_sync();
        let to = Step::Rename(path("lib/b/LICENSE"), path("lib/b/h0.txt"));
        run.step(Who::Here, &to);
        if gives_it_away {
            let mut book = run.drive.book();
            let object = book.at("lib/a/LICENSE").expect("the object");
            let folder = book.at("lib/b").expect("the folder");
            book.vapor_changes(&object, |object| {
                object.name = path("h0.txt");
                object.parent = folder;
            });
            book.vapor_wrote(&object, None, Some(path("lib/a/LICENSE")));
        }
        vapor_takes(&run, "lib/b/LICENSE");
        vapor_takes_here(&run, "lib/a/LICENSE");
        if !gives_it_away {
            vapor_takes(&run, "lib/a/LICENSE");
        }
        let lost = run
            .drive
            .book()
            .gave_their_object_away(b"the licence of all");
        assert_eq!(lost, usize::from(gives_it_away), "{gives_it_away}");
    }
    // The user writes an equal file at the old name of a renamed one, or another device swaps
    // two equal files. No move of Vapor mixed them up, so a loss after that is another one.
    let (one, other, new) = ("lib/a/LICENSE", "lib/b/LICENSE", "lib/b/h0.txt");
    let mut written = Run::in_sync();
    written.step(Who::Here, &Step::Rename(path(one), path(new)));
    written.step(Who::Here, &write(one, "the licence of all"));
    vapor_takes_here(&written, new);
    let mut swapped = Run::in_sync();
    for (from, to) in [(one, "x"), (other, one), ("x", other)] {
        swapped.step(Who::Cloud, &Step::Rename(path(from), path(to)));
    }
    // The swap explains nothing any more when Vapor carried it.
    swapped.rest("the swap");
    swapped.run_past_the_check();
    swapped.keep_the_ledger(60_000);
    swapped.step(Who::Here, &Step::Rename(path(other), path(new)));
    {
        let mut book = swapped.drive.book();
        let object = book.at(other).expect("the object");
        book.vapor_changes(&object, |object| object.name = path("h0.txt"));
        book.vapor_wrote(&object, None, Some(path(other)));
    }
    vapor_takes_here(&swapped, one);
    vapor_takes(&swapped, one);
    for (run, how) in [(written, "written"), (swapped, "swapped")] {
        let (_, stay) = must_stay(&run, "the licence of all");
        let lost = run
            .drive
            .book()
            .gave_their_object_away(b"the licence of all");
        assert_eq!(
            (stay, lost),
            (if how == "written" { 4 } else { 3 }, 0),
            "{how}"
        );
    }
}

/// A folder has two cloud files with one name. Another device puts a backup of the folder in
/// its place. Each copy is its own original again, and not the one that shares its name.
#[test]
#[cfg_attr(windows, ignore = "no number and no change time of a file there yet")]
fn two_cloud_files_with_one_name_stay_two_files() {
    let path = |name: &str| name.to_string();
    let mut run = Run::in_sync();
    let (name, other) = (path("lib/b/index.js"), path("own c00001"));
    run.step(
        Who::Cloud,
        &Step::WriteNextTo {
            path: name.clone(),
            body: other.clone(),
        },
    );
    run.step(Who::Cloud, &Step::Copy(path("lib/b"), path("backup")));
    run.step(Who::Cloud, &Step::Remove(path("lib/b")));
    run.step(Who::Cloud, &Step::Rename(path("backup"), path("lib/b")));
    let book = run.drive.book();
    let ledger = &book.ledger;
    for (object, file) in &ledger.there {
        assert_eq!(book.objects[object].body, ledger.files[*file].0, "{object}");
    }
}

/// Somebody copies a folder, removes it, and puts the copy in its place. The files in it
/// are the same files again. One that the other person removed goes, and one that got
/// another name on the other side stays, whichever place Vapor takes first.
#[test]
#[cfg_attr(windows, ignore = "no number and no change time of a file there yet")]
fn a_copy_in_the_place_of_its_original_is_the_original() {
    let path = |name: &str| name.to_string();
    let replaces = |run: &mut Run, who: Who| {
        run.step(who, &Step::Remove(path("src")));
        run.step(who, &Step::Rename(path("backup"), path("src")));
    };
    let copies = Step::Copy(path("src"), path("backup"));
    let removes = Step::Remove(path("src/main.rs"));
    let renames = Step::Rename(path("src/main.rs"), path("src/old.rs"));
    let text = "own s00004";
    // The user removes the file, and Vapor did not carry it yet. The copy is another
    // object, so it comes back one time.
    let mut run = Run::in_sync();
    run.step(Who::Cloud, &copies);
    run.step(Who::Here, &removes);
    replaces(&mut run, Who::Cloud);
    vapor_takes(&run, "src/main.rs");
    assert_eq!(must_stay(&run, text), (2, 1), "removed");
    // Vapor carried it before the copy comes back: this one is there on purpose.
    let mut run = Run::in_sync();
    run.step(Who::Cloud, &copies);
    run.step(Who::Here, &removes);
    vapor_takes(&run, "src/main.rs");
    replaces(&mut run, Who::Cloud);
    vapor_takes(&run, "src/main.rs");
    assert_eq!(must_stay(&run, text), (2, 1), "back after the removal");
    for cloud_first in [true, false] {
        for who in [Who::Cloud, Who::Here] {
            let mut run = Run::in_sync();
            let other = [Who::Cloud, Who::Here][usize::from(who == Who::Cloud)];
            run.step(who, &copies);
            run.step(other, &renames);
            replaces(&mut run, who);
            let (here, there) = match who {
                Who::Cloud => ("src/old.rs", "src/main.rs"),
                Who::Here => ("src/main.rs", "src/old.rs"),
            };
            if cloud_first {
                vapor_takes(&run, there);
                assert_eq!(must_stay(&run, text), (2, 1), "it is here");
                vapor_takes_here(&run, here);
            } else {
                vapor_takes_here(&run, here);
                assert_eq!(must_stay(&run, text), (2, 1), "it is in the cloud");
                vapor_takes(&run, there);
            }
            let case = format!("{who:?} replaces, the cloud first: {cloud_first}");
            assert_eq!(must_stay(&run, text), (2, 1), "{case}");
        }
    }
    // The folder that a file moved into goes, so Vapor puts its object back to the old place.
    // Then the copy of the folder comes, and Vapor removes the object there.
    let (old, new) = ("src/same.rs", "lib/b/h0.txt");
    let mut run = Run::in_sync();
    run.step(Who::Here, &Step::Rename(path(old), path(new)));
    let gives_it = |run: &Run, object: &str, folder: &str, to: &str| {
        let mut book = run.drive.book();
        let (from, folder) = (book.path_of(object), book.at(folder).expect("the folder"));
        let name = path(to.rsplit('/').next().expect("a name"));
        book.vapor_changes(object, |object| {
            (object.parent, object.name) = (folder, name)
        });
        book.vapor_wrote(object, None, from);
    };
    let object = run.drive.book().at(old).expect("the object");
    gives_it(&run, &object, "lib/b", new);
    run.step(Who::Cloud, &Step::Copy(path("lib"), path("backup-lib")));
    run.step(Who::Cloud, &Step::Remove(path("lib")));
    gives_it(&run, &object, "src", old);
    run.step(Who::Cloud, &Step::Rename(path("backup-lib"), path("lib")));
    vapor_takes(&run, old);
    assert_eq!(must_stay(&run, "the licence of all").1, 3, "put back");
    // The original stands at another place, so the copy is a file of its own.
    let mut run = Run::in_sync();
    run.step(Who::Cloud, &copies);
    run.step(Who::Cloud, &Step::Rename(path("src"), path("src-c")));
    run.step(Who::Cloud, &Step::Rename(path("backup"), path("src")));
    vapor_takes(&run, "src/main.rs");
    assert_eq!(must_stay(&run, text), (2, 2), "two files");
}

/// In the cloud, a removal takes only an object that Vapor knows: a row of the index named
/// it at its place, or Vapor sent its content. An equal one that another device put there
/// is a file of its own.
#[test]
#[cfg_attr(windows, ignore = "no number and no change time of a file there yet")]
fn a_removal_explains_only_an_object_that_vapor_knows() {
    let path = |name: &str| name.to_string();
    let removes = |run: &mut Run, file: &str| {
        run.step(Who::Here, &Step::Remove(path(file)));
        vapor_takes(run, file);
    };
    let puts_a_copy_there = |run: &mut Run| {
        run.step(Who::Cloud, &Step::Remove(path("src")));
        run.step(Who::Cloud, &Step::Rename(path("backup"), path("src")));
    };
    // It came down, so a row names it.
    let mut run = Run::in_sync();
    run.step(Who::Cloud, &write("src/new.rs", "own c00001"));
    run.rest("the new file");
    removes(&mut run, "src/new.rs");
    assert_eq!(must_stay(&run, "own c00001"), (1, 0), "it came down");
    // It went up as a new object, or into one that no row names, and the answer is lost.
    for file in ["src/new.rs", "src/main.rs"] {
        let mut run = Run::in_sync();
        run.step(Who::Cloud, &Step::Copy(path("src"), path("backup")));
        puts_a_copy_there(&mut run);
        let object = run.drive.book().at(file);
        let save = object.map_or(path("POST files name new.rs"), |id| {
            format!("PATCH files/{id}")
        });
        run.step(Who::Here, &write(file, "own h00001"));
        run.reaches(&save, None, 250);
        run.let_go(run.waiting(&save), Fault::AnswerLost);
        removes(&mut run, file);
        assert_eq!(must_stay(&run, "own h00001"), (1, 0), "{save}");
    }
    // Both sides remove a file, and another device gives an equal one its name. A row names
    // that one, but not there.
    let mut run = Run::in_sync();
    let (one, equal) = ("lib/a/LICENSE", "lib/b/LICENSE");
    run.step(Who::Cloud, &Step::Remove(path(one)));
    run.step(Who::Here, &Step::Remove(path(one)));
    run.step(Who::Cloud, &Step::Rename(path(equal), path(one)));
    vapor_takes(&run, one);
    assert_eq!(
        must_stay(&run, "the licence of all"),
        (3, 2),
        "the equal one"
    );
    // The copy came down under its own name. Then it comes to the place of a file that the
    // user removed. Vapor knows it there only when a row of that place names it.
    for is_known_there in [false, true] {
        let mut run = Run::in_sync();
        run.step(Who::Cloud, &Step::Copy(path("src"), path("backup")));
        run.rest("the copy");
        run.step(Who::Here, &Step::Remove(path("src/main.rs")));
        puts_a_copy_there(&mut run);
        match is_known_there {
            true => {
                run.rest("the copy in its place");
                removes(&mut run, "src/main.rs");
            }
            false => vapor_takes(&run, "src/main.rs"),
        }
        let stay = (2, usize::from(!is_known_there));
        assert_eq!(must_stay(&run, "own s00004"), stay, "{is_known_there}");
    }
}

/// The user swaps two files with one text, so nothing changes at either name. Another
/// device saves new versions of both, and they come down. Without that, both stay.
#[test]
#[cfg_attr(windows, ignore = "no number and no change time of a file there yet")]
fn a_swap_of_two_equal_files_changes_nothing() {
    let path = |name: &str| name.to_string();
    let names = ["lib/a/LICENSE", "lib/b/LICENSE"];
    for saves in [true, false] {
        for who in [Who::Here, Who::Cloud] {
            let mut run = Run::in_sync();
            for (from, to) in [(names[0], "x"), (names[1], names[0]), ("x", names[1])] {
                run.step(who, &Step::Rename(path(from), path(to)));
            }
            let other = [Who::Cloud, Who::Here][usize::from(who == Who::Cloud)];
            for (nth, name) in names.iter().enumerate() {
                let body = format!("own c0000{nth}");
                if saves {
                    run.step(other, &write(name, &body));
                }
                match who {
                    Who::Here => {
                        std::fs::write(run.device.local(name), &body).expect("the file");
                        run.keep_the_ledger(0);
                    }
                    Who::Cloud => vapor_takes(&run, name),
                }
            }
            let stay = if saves { 1 } else { 3 };
            assert_eq!(
                must_stay(&run, "the licence of all"),
                (3, stay),
                "{who:?}, {saves}"
            );
        }
    }
}

/// One side made a file, and the other one has it since some seconds. This device swaps
/// the names of it and another file, or another device does, and swaps them back: when
/// the other side followed, or while the first request for that is on its way. Each name
/// has its own text again with no scan.
#[test]
#[cfg_attr(windows, ignore = "no number and no change time of a file there yet")]
fn two_names_that_swap_and_swap_back_have_their_own_texts() {
    swap_two_names_and_swap_back(Part::TierOne);
}

/// Tier 1 runs the orders that were wrong.
fn swap_two_names_and_swap_back(part: Part) {
    let names = ["src/new.rs", "src/main.rs"];
    let swap = |run: &mut Run, who: Who| {
        for (from, to) in [
            (names[0], "src/x"),
            (names[1], names[0]),
            ("src/x", names[1]),
        ] {
            run.step(who, &Step::Rename(from.to_string(), to.to_string()));
        }
        // A watcher says `Renamed` for each name, and that nobody wrote into a file.
        let root = run.device.watch_root.clone();
        run.device.running().watched = local_tree_state(&root);
    };
    let both_have = |run: &mut Run, is_it: &dyn Fn(&Files) -> bool| {
        for _ in 0..25 {
            run.run_for(1_000);
            let (here, there) = run.both_sides();
            if here == there && is_it(&here) {
                return here;
            }
        }
        panic!("the other side does not follow: {:?}", run.both_sides());
    };
    let mut wrong = String::new();
    for (who, is_over) in [
        (Who::Here, true),
        (Who::Here, false),
        (Who::Cloud, true),
        (Who::Cloud, false),
    ] {
        if part == Part::TierOne && who == Who::Cloud && !is_over {
            continue;
        }
        let mut run = Run::in_sync();
        let maker = [Who::Cloud, Who::Here][usize::from(who == Who::Cloud)];
        run.step(maker, &write(names[0], "own n00001"));
        let before = both_have(&mut run, &|files| {
            files.iter().any(|(name, _)| name == names[0])
        });
        swap(&mut run, who);
        if is_over {
            both_have(&mut run, &|files| *files != before);
            swap(&mut run, who);
        } else {
            let writes = "PATCH |POST ";
            let held = match who {
                Who::Cloud => run.run_until_it_comes_down(names[0]),
                Who::Here => {
                    run.reaches(writes, None, 250);
                    run.waiting(writes)
                }
            };
            swap(&mut run, who);
            for _ in 0..12 {
                run.let_others_go(Some(held), None);
                run.tick(500);
            }
            run.let_go(held, Fault::None);
        }
        run.rest("the names are back");
        let (here, there) = run.both_sides();
        for (side, files) in [("here", here), ("in the cloud", there)] {
            if files != before {
                wrong += &format!("\n{who:?} swaps, over {is_over}: {side} {files:?}");
            }
        }
        for line in run.judge() {
            wrong += &format!("\n{who:?} swaps, over {is_over}: {line}");
        }
    }
    assert!(wrong.is_empty(), "{wrong}");
}

/// This device gave a folder another name some seconds ago, or removed it. Then a folder
/// is at that name again, by this device or by another one, and the other device takes it
/// away from there. This device follows each time, with no scan.
#[test]
#[cfg_attr(windows, ignore = "no number and no change time of a file there yet")]
fn a_folder_name_that_this_device_left_is_followed_when_another_device_uses_it() {
    let renames = |from: &str, to: &str| Step::Rename(from.to_string(), to.to_string());
    let removes = |path: &str| Step::Remove(path.to_string());
    let both_have = |run: &mut Run, is_it: &dyn Fn(&Files) -> bool| {
        for _ in 0..25 {
            run.run_for(1_000);
            let (here, there) = run.both_sides();
            if here == there && is_it(&here) {
                return Ok(());
            }
        }
        Err(format!(
            "this device does not follow: {:?}",
            run.both_sides()
        ))
    };
    let (old, new) = ("lib/a", "lib/new");
    let has_it = |files: &Files| files.iter().any(|(name, _)| name.starts_with("lib/a/"));
    let mut wrong = String::new();
    for (leaves, (who, comes), goes) in [
        (
            renames(old, new),
            (Who::Cloud, renames(new, old)),
            renames(old, "lib/third"),
        ),
        (
            renames(old, new),
            (Who::Cloud, renames(new, old)),
            removes(old),
        ),
        (
            removes(old),
            (Who::Cloud, write("lib/a/x.js", "own c00001")),
            removes(old),
        ),
        (
            renames(old, new),
            (Who::Here, renames(new, old)),
            renames(old, "lib/third"),
        ),
    ] {
        let case = format!("\n{leaves:?}, {who:?} {comes:?}, {goes:?}");
        let mut run = Run::in_sync();
        run.step(Who::Here, &leaves);
        let mut found = both_have(&mut run, &|files| !has_it(files));
        let left_at_ms = run.device.now_ms;
        // A removed folder leaves the cloud some seconds after its files.
        run.run_for(4_000);
        run.step(who, &comes);
        found = found.and_then(|()| both_have(&mut run, &has_it));
        run.step(Who::Cloud, &goes);
        // The next read of the feed, 5 seconds later at most, has to meet the record.
        let after_ms = run.device.now_ms - left_at_ms;
        assert!(after_ms < 25_000, "{case}: too late, {after_ms} ms");
        found = found.and_then(|()| both_have(&mut run, &|files| !has_it(files)));
        if let Err(found) = found {
            wrong += &format!("{case}: {found}");
        }
        for line in run.judge() {
            wrong += &format!("{case}: {line}");
        }
    }
    assert!(wrong.is_empty(), "{wrong}");
}

/// Another device puts a copy of a folder at its place, so each file there is another
/// object with the same text. A save of this device goes into the new object, and in that
/// moment the other device saves the file too. The daemon stops before the answer, or the
/// answer gets lost. The text of the other device comes back as a copy next to the file.
#[test]
#[cfg_attr(windows, ignore = "no number and no change time of a file there yet")]
fn a_version_that_a_save_replaced_in_another_object_comes_back() {
    let (file, text) = ("lib/b/index.js", "own c00001");
    let path = |name: &str| name.to_string();
    let orders = [
        ("a stop", false, false),
        ("a stop", true, true),
        ("a lost answer", false, false),
    ];
    let mut wrong = String::new();
    for (how, knows_the_copy, it_moves_on) in orders {
        let mut run = Run::in_sync();
        run.step(Who::Cloud, &Step::Copy(path("lib/b"), path("backup")));
        if knows_the_copy {
            run.rest("the copy");
            // The folder is known, and the file in it is a new one.
            run.step(Who::Cloud, &Step::Remove(path("backup/index.js")));
            run.step(Who::Cloud, &Step::Copy(path(file), path("backup/index.js")));
        }
        run.step(Who::Cloud, &Step::Remove(path("lib/b")));
        run.step(Who::Cloud, &Step::Rename(path("backup"), path("lib/b")));
        let copy = run.drive.book().at(file).expect("the copy");
        run.step(Who::Here, &write(file, "own h00001"));
        let save = format!("PATCH files/{copy}");
        run.reaches(&save, None, 250);
        run.step(Who::Cloud, &write(file, text));
        match how {
            "a stop" => run.restart(),
            _ => run.let_go(run.waiting(&save), Fault::AnswerLost),
        }
        if it_moves_on {
            run.step(
                Who::Cloud,
                &Step::Rename(path(file), path("lib/b/moved.js")),
            );
        }
        // The first look at the file comes when the check of the start has found
        // nothing.
        let look = format!("GET files/{copy}");
        run.reaches(&look, None, 250);
        let held = run.waiting(&look);
        for _ in 0..40 {
            run.let_others_go(Some(held), None);
            run.tick(1_000);
        }
        run.rest("the save");
        for line in run.judge() {
            wrong += &format!("\n{how}, it moves on: {it_moves_on}: {line}");
        }
    }
    assert!(wrong.is_empty(), "{wrong}");
}

/// The answer of a save gets lost, and the next save goes over it. In that moment another
/// device saves too, and the daemon stops. The row still holds the text from before both
/// saves. The next save can hold that text again, when the user takes the change back.
#[test]
#[cfg_attr(windows, ignore = "no number and no change time of a file there yet")]
fn a_version_that_a_second_save_replaced_comes_back() {
    let file = "src/main.rs";
    let mut wrong = String::new();
    for takes_it_back in [true, false] {
        let mut run = Run::in_sync();
        let before = std::fs::read_to_string(run.device.local(file)).expect("the text");
        let object = run.drive.book().at(file).expect("the object");
        let [look, save] = ["GET", "PATCH"].map(|verb| format!("{verb} files/{object}"));
        run.step(Who::Here, &write(file, "own h00001"));
        run.reaches(&save, None, 250);
        run.let_go(run.waiting(&save), Fault::AnswerLost);
        let next = if takes_it_back { &before } else { "own h00002" };
        run.step(Who::Here, &write(file, next));
        // The check of the first save ends before the next one goes out.
        run.reaches(&look, None, 250);
        let held = run.waiting(&look);
        for _ in 0..30 {
            run.let_others_go(Some(held), None);
            run.tick(1_000);
        }
        run.reaches(&save, None, 250);
        run.step(Who::Cloud, &write(file, "own c00001"));
        run.restart();
        run.rest("the next save");
        for line in run.judge() {
            wrong += &format!("\nthe user takes the change back: {takes_it_back}: {line}");
        }
    }
    assert!(wrong.is_empty(), "{wrong}");
}

/// One person swaps two files with one text, and the other one removes the file at the
/// first name. That takes one of the two, whichever of them Vapor removes first. When it
/// removes the other one too, that one is lost.
#[test]
#[cfg_attr(windows, ignore = "no number and no change time of a file there yet")]
fn a_removal_takes_one_of_two_files_that_traded() {
    let path = |name: &str| name.to_string();
    let names = ["lib/a/LICENSE", "lib/b/LICENSE"];
    for who in [Who::Here, Who::Cloud] {
        for order in [[0, 1], [1, 0]] {
            let mut run = Run::in_sync();
            for (from, to) in [(names[0], "x"), (names[1], names[0]), ("x", names[1])] {
                run.step(who, &Step::Rename(path(from), path(to)));
            }
            let other = [Who::Cloud, Who::Here][usize::from(who == Who::Cloud)];
            run.step(other, &Step::Remove(path(names[0])));
            for nth in order {
                match who {
                    Who::Here => vapor_takes_here(&run, names[nth]),
                    Who::Cloud => vapor_takes(&run, names[nth]),
                }
            }
            let left = must_stay(&run, "the licence of all");
            assert_eq!(left, (3, 2), "{who:?} swaps, {order:?}");
        }
    }
}

/// The same on this device, with a file that the user wrote and with one that came down.
/// A copy that the user puts back after the version of the other device came down is
/// there on purpose. One whose original got another name in the cloud is a second file.
#[test]
#[cfg_attr(windows, ignore = "no number and no change time of a file there yet")]
fn a_copy_that_the_user_puts_back_stays() {
    let path = |name: &str| name.to_string();
    for (name, text) in [("src/main.rs", "own s00004"), ("src/new.rs", "own c00001")] {
        for renames in [false, true] {
            let mut run = Run::in_sync();
            if name == "src/new.rs" {
                run.step(Who::Cloud, &write(name, text));
                run.rest("the new file");
            }
            run.step(Who::Here, &Step::Copy(path("src"), path("backup")));
            let step = match renames {
                true => Step::Rename(path(name), path("lib/c3.txt")),
                false => write(name, "own c00002"),
            };
            run.step(Who::Cloud, &step);
            run.rest("the step of the other device");
            run.step(Who::Here, &Step::Remove(path("src")));
            run.step(Who::Here, &Step::Rename(path("backup"), path("src")));
            let case = format!("{name}, renames {renames}");
            if renames {
                assert_eq!(must_stay(&run, text), (2, 2), "{case}");
                continue;
            }
            // Vapor puts the other version back, and the text of the user is lost.
            std::fs::write(run.device.local(name), "own c00002").expect("the file");
            run.keep_the_ledger(0);
            assert_eq!(must_stay(&run, text), (2, 1), "{case}");
        }
    }
}

/// The user gives a file another name and writes a new one at the old name, or
/// moves the folder. The cloud object of the old name is written over or removed
/// then. When the file that the user moved is lost after that, it counts.
#[test]
#[cfg_attr(windows, ignore = "no number and no change time of a file there yet")]
fn a_file_with_another_name_counts_when_it_is_lost() {
    let path = |name: &str| name.to_string();
    let moves = [
        vec![
            Step::Rename(path("src/main.rs"), path("src/old.rs")),
            write("src/main.rs", "own h00001"),
        ],
        vec![
            Step::Copy(path("src"), path("backup")),
            Step::Remove(path("src")),
            Step::Rename(path("backup"), path("src")),
            Step::Rename(path("src/main.rs"), path("src/old.rs")),
        ],
    ];
    for steps in moves {
        let mut run = Run::in_sync();
        for step in &steps {
            run.step(Who::Here, step);
            run.rest("the step");
        }
        assert_eq!(run.judge(), Vec::<String>::new());
        lose(&run, "src/old.rs");
        let wrong = run.judge();
        let lost = "LOST \"own s00004\"";
        assert!(wrong.iter().any(|line| line.starts_with(lost)), "{wrong:?}");
    }
}

/// The same with the act of the other device. It edits a file here, and by a
/// rename and a new file there. This device has an equal copy at the place, or
/// carries the file to another name. The feed can tell it much later.
#[test]
#[cfg_attr(windows, ignore = "no number and no change time of a file there yet")]
fn an_act_of_the_other_device_on_an_equal_copy_is_no_lost_file() {
    let path = |name: &str| name.to_string();
    let folder_again = vec![
        Step::Copy(path("src"), path("backup")),
        Step::Remove(path("src")),
        Step::Rename(path("backup"), path("src")),
    ];
    let other_name = vec![
        Step::Copy(path("src/main.rs"), path("src/copy.rs")),
        Step::Remove(path("src/main.rs")),
    ];
    let edit = vec![write("src/main.rs", "own c00001")];
    let by_a_new_file = vec![
        Step::Rename(path("src/main.rs"), path("src/main.rs.bak")),
        write("src/main.rs", "own c00001"),
        Step::Remove(path("src/main.rs.bak")),
    ];
    let folder_with_another_name = vec![Step::Rename(path("src"), path("source"))];
    let removal = vec![Step::Remove(path("src/main.rs"))];
    let edit_and_removal = vec![
        write("src/main.rs", "own c00001"),
        Step::Remove(path("src")),
    ];
    let mut wrong = String::new();
    for (user, other, lag_ms) in [
        (&other_name, &edit_and_removal, 0),
        (&folder_again, &edit, 0),
        (&folder_again, &by_a_new_file, 0),
        (&other_name, &edit, 0),
        (&folder_with_another_name, &removal, 0),
        (&folder_with_another_name, &edit, 0),
        (&Vec::new(), &removal, 100_000),
    ] {
        let mut run = Run::in_sync();
        run.drive.book().lag_ms = lag_ms;
        user.iter().for_each(|step| run.step(Who::Here, step));
        other.iter().for_each(|step| run.step(Who::Cloud, step));
        for line in run.judge() {
            wrong += &format!("\n{user:?}, {other:?}: {line}");
        }
    }
    assert!(wrong.is_empty(), "{wrong}");
}

/// Both sides write one file, so Vapor keeps the one of the user in a conflict
/// copy. Another file of the user has the same content. The other device removes
/// the folder with the copy in it, and that is its act on the copy.
#[test]
#[cfg_attr(windows, ignore = "no number and no change time of a file there yet")]
fn a_conflict_copy_that_the_other_device_removes_is_no_lost_file() {
    let mut run = Run::in_sync();
    run.step(Who::Here, &write("lib/x.txt", "own h00001"));
    run.rest("the first of the two");
    run.step(Who::Here, &write("src/main.rs", "own h00001"));
    run.step(Who::Cloud, &write("src/main.rs", "own c00001"));
    run.rest("the conflict");
    run.step(Who::Cloud, &Step::Remove("src".to_string()));
    assert_eq!(run.judge(), Vec::<String>::new());
    lose(&run, "lib/x.txt");
    let wrong = run.judge();
    let lost = "LOST \"own h00001\"";
    assert!(wrong.iter().any(|line| line.starts_with(lost)), "{wrong:?}");
}

/// Vapor can take long to carry an act, until the next whole scan. The act stays
/// open as long as the other side has that very file. When the file is gone
/// there, the act ends, and an equal file that comes later is another one.
#[test]
fn an_act_stays_open_until_vapor_has_carried_it() {
    let (path, body) = ("a.txt".to_string(), b"one".to_vec());
    let mut ledger = Ledger::default();
    let file = ledger.makes(&body);
    ledger.here.insert(path.clone(), file);
    let act = Act::of_the_other_device(Some(file));
    ledger.left_in.insert(("id".to_string(), body.clone()), act);
    ledger.left_there.insert((path.clone(), body.clone()), act);
    ledger.are_in_the_feed(5);
    let at = BTreeSet::from([(path.clone(), body.clone())]);
    let ticks = |ledger: &mut Ledger, now_ms, taken, here: &BTreeSet<_>| {
        let places = BTreeMap::from([("id".to_string(), "a.txt".to_string())]);
        let sides = [here, &BTreeSet::new()];
        let none = BTreeSet::new();
        let is_owed = |_: &str, _: &[u8]| false;
        ledger.end_acts(
            (now_ms, taken),
            &[],
            &places,
            sides,
            [&none, &none],
            &is_owed,
        );
    };
    for (now_ms, taken) in [(1_000_000, 4), (2_000_000, 5), (3_000_000, 5)] {
        ticks(&mut ledger, now_ms, taken, &at);
        assert_eq!((ledger.left_in.len(), ledger.left_there.len()), (1, 1));
    }
    ledger.vapor_took(&path, &BTreeMap::new(), false);
    assert!(ledger.files[file].1, "the act took it");

    ticks(&mut ledger, 4_000_000, 5, &BTreeSet::new());
    assert!(ledger.left_in.is_empty() && ledger.left_there.is_empty());
    let later = ledger.makes(&body);
    ledger.here.insert(path.clone(), later);
    ledger.vapor_took(&path, &BTreeMap::new(), false);
    assert!(!ledger.files[later].1, "nobody took the later one");
}

/// Each side swaps two files at the same time, and two files with one content
/// come to stand at one path. Vapor holds them as one, so none is lost.
#[test]
#[cfg_attr(windows, ignore = "no number and no change time of a file there yet")]
fn two_equal_files_at_one_path_are_one() {
    let swap = |one: &str, other: &str| {
        let aside = format!("{one}.swap");
        [
            Step::Rename(one.to_string(), aside.clone()),
            Step::Rename(other.to_string(), one.to_string()),
            Step::Rename(aside, other.to_string()),
        ]
    };
    let mut run = Run::in_sync();
    for step in swap("lib/b/LICENSE", "lib/b/index.js") {
        run.step(Who::Cloud, &step);
    }
    for step in swap("src/same.rs", "lib/b/index.js") {
        run.step(Who::Here, &step);
    }
    assert_eq!(run.judge(), Vec::<String>::new());
}

/// The other device made two files with one content. Both sides remove one of
/// them, and the other one is lost.
#[test]
#[cfg_attr(windows, ignore = "no number and no change time of a file there yet")]
fn a_file_of_the_other_device_that_both_sides_remove_hides_no_lost_one() {
    let mut run = Run::in_sync();
    for path in ["src/util.rs", "src/same.rs"] {
        run.step(Who::Cloud, &write(path, "the licence of c0"));
    }
    run.rest("both files");
    for who in [Who::Cloud, Who::Here] {
        run.step(who, &Step::Remove("src/util.rs".to_string()));
    }
    lose(&run, "src/same.rs");
    let wrong = run.judge();
    let lost = "LOST \"the licence of c0\"";
    assert!(wrong.iter().any(|line| line.starts_with(lost)), "{wrong:?}");
}

/// One side takes the file away, and Vapor carries that over. After that, a copy
/// of the old folder takes its place. That is a new act, so the file in it counts
/// when it is lost.
#[test]
#[cfg_attr(windows, ignore = "no number and no change time of a file there yet")]
fn a_file_that_comes_back_later_counts_when_it_is_lost() {
    let path = |name: &str| name.to_string();
    let acts = [
        (Who::Here, Step::Remove(path("src/main.rs")), Who::Cloud),
        (Who::Cloud, write("src/main.rs", "own c00001"), Who::Here),
    ];
    for (first, act, then) in acts {
        let mut run = Run::in_sync();
        run.step(then, &Step::Copy(path("src"), path("backup")));
        run.rest("the copy");
        run.step(first, &act);
        run.rest("the first act");
        assert!(run.waits_until_each_act_ends(), "{first:?}");
        run.step(then, &Step::Remove(path("src")));
        run.step(then, &Step::Rename(path("backup"), path("src")));
        run.rest("the folder that comes back");
        assert!(run.waits_until_each_act_ends(), "{first:?}");
        assert_eq!(run.judge(), Vec::<String>::new());
        lose(&run, "src/main.rs");
        let wrong = run.judge();
        let lost = "LOST \"own s00004\"";
        assert!(
            wrong.iter().any(|line| line.starts_with(lost)),
            "{first:?}: {wrong:?}"
        );
    }
}

/// The other device gives a file another place. This device follows, and nobody
/// removed the file. So it counts when it is lost after that.
#[test]
#[cfg_attr(windows, ignore = "no number and no change time of a file there yet")]
fn a_file_that_the_other_device_moved_counts_when_it_is_lost() {
    let mut run = Run::in_sync();
    let (from, to) = ("src/main.rs".to_string(), "lib/x.txt".to_string());
    run.step(Who::Cloud, &Step::Rename(from, to));
    run.rest("the other place");
    assert_eq!(run.judge(), Vec::<String>::new());
    lose(&run, "lib/x.txt");
    let wrong = run.judge();
    let lost = "LOST \"own s00004\"";
    assert!(wrong.iter().any(|line| line.starts_with(lost)), "{wrong:?}");
}

/// Orders in which nobody removed the last file, although an equal file or an
/// old place of the same file is gone. The file counts when it is lost.
#[test]
#[cfg_attr(windows, ignore = "no number and no change time of a file there yet")]
fn a_file_that_nobody_removed_counts_after_each_of_these_orders() {
    a_file_that_nobody_removed_counts(Part::TierOne);
}

fn a_file_that_nobody_removed_counts(part: Part) {
    let path = |name: &str| name.to_string();
    let moves = |from: &str, to: &str| Step::Rename(from.to_string(), to.to_string());
    let here = |step: Step| (Who::Here, step);
    let cloud = |step: Step| (Who::Cloud, step);
    let from_a_copy = |folder: &str| {
        [
            cloud(Step::Copy(folder.to_string(), path("backup"))),
            cloud(Step::Remove(folder.to_string())),
            cloud(moves("backup", folder)),
        ]
    };
    let swap = |who: Who| {
        [
            (who, moves("lib/a/LICENSE", "lib/a/swap")),
            (who, moves("lib/b/LICENSE", "lib/a/LICENSE")),
            (who, moves("lib/a/swap", "lib/b/LICENSE")),
        ]
    };
    let (moved, again) = (
        here(moves("src/main.rs", "lib/x.txt")),
        here(write("src/main.rs", "own s00004")),
    );
    let removed = here(Step::Remove(path("src/main.rs")));
    // The steps, with a rest between two parts, the file, its content, and the
    // folder that the other device removes after the loss.
    type Parts = Vec<Vec<(Who, Step)>>;
    let orders: Vec<(Parts, &str, &str, &str)> = vec![
        (
            vec![
                from_a_copy("lib/a").to_vec(),
                vec![
                    cloud(moves("lib/a/index.js", "src/c5.txt")),
                    cloud(Step::Remove(path("lib"))),
                ],
            ],
            "src/c5.txt",
            "own s00000",
            "lib",
        ),
        (
            vec![
                from_a_copy("lib/a").to_vec(),
                vec![cloud(moves("lib/a/index.js", "src/c5.txt"))],
            ],
            "src/c5.txt",
            "own s00000",
            "lib",
        ),
        (
            vec![
                swap(Who::Cloud).to_vec(),
                vec![
                    here(Step::Remove(path("src"))),
                    here(Step::Remove(path("lib/b"))),
                ],
            ],
            "lib/a/LICENSE",
            "the licence of all",
            "",
        ),
        (
            vec![
                swap(Who::Here).to_vec(),
                vec![
                    cloud(Step::Remove(path("src"))),
                    cloud(Step::Remove(path("lib/b"))),
                ],
            ],
            "lib/a/LICENSE",
            "the licence of all",
            "",
        ),
        (
            vec![vec![moved.clone(), again.clone(), removed.clone()]],
            "lib/x.txt",
            "own s00004",
            "",
        ),
        (
            vec![vec![moved.clone(), again.clone()], vec![removed]],
            "lib/x.txt",
            "own s00004",
            "",
        ),
        (
            vec![vec![moved.clone(), cloud(Step::Remove(path("src")))]],
            "lib/x.txt",
            "own s00004",
            "",
        ),
        (vec![vec![again]], "src/main.rs", "own s00004", ""),
        (
            vec![from_a_copy("src").to_vec()],
            "src/main.rs",
            "own s00004",
            "",
        ),
        (
            vec![
                vec![
                    cloud(write("src/util.rs", "own c00001")),
                    cloud(moves("src/util.rs", "lib/c1.txt")),
                    cloud(write("src/util.rs", "own c00001")),
                ],
                vec![here(Step::Remove(path("src/util.rs")))],
            ],
            "lib/c1.txt",
            "own c00001",
            "",
        ),
        (
            vec![
                vec![
                    here(moves("notes.txt", "src/h1.txt")),
                    here(write("notes.txt", "own s00007")),
                ],
                vec![cloud(Step::Remove(path("src")))],
            ],
            "notes.txt",
            "own s00007",
            "",
        ),
        (
            vec![
                vec![here(Step::Copy(path("src"), path("backup")))],
                vec![
                    here(Step::Remove(path("src"))),
                    here(moves("backup", "src")),
                ],
            ],
            "src/main.rs",
            "own s00004",
            "",
        ),
        (
            vec![
                vec![here(write("lib/n.txt", "own s00004"))],
                vec![here(moves("lib/n.txt", "src/main.rs"))],
            ],
            "src/main.rs",
            "own s00004",
            "",
        ),
        (
            vec![swap(Who::Here)[..1].to_vec(), swap(Who::Here)[1..].to_vec()],
            "lib/a/LICENSE",
            "the licence of all",
            "",
        ),
        (
            vec![vec![
                cloud(Step::Remove(path("src/same.rs"))),
                cloud(moves("lib/a/LICENSE", "src/same.rs")),
            ]],
            "src/same.rs",
            "the licence of all",
            "",
        ),
        (
            vec![vec![
                cloud(Step::Remove(path("src"))),
                here(moves("src/main.rs", "lib/x.txt")),
            ]],
            "lib/x.txt",
            "own s00004",
            "",
        ),
        (
            vec![vec![
                here(Step::Remove(path("src/main.rs"))),
                cloud(moves("src/main.rs", "lib/x.txt")),
            ]],
            "lib/x.txt",
            "own s00004",
            "",
        ),
        (
            vec![vec![
                cloud(moves("src/main.rs", "lib/x.txt")),
                here(Step::Remove(path("src/main.rs"))),
            ]],
            "lib/x.txt",
            "own s00004",
            "",
        ),
        (
            vec![vec![
                here(moves("notes.txt", "src/h1.txt")),
                cloud(moves("notes.txt", "lib/c1.txt")),
                here(Step::Remove(path("src"))),
            ]],
            "lib/c1.txt",
            "own s00007",
            "",
        ),
        (
            vec![
                vec![
                    here(write("src/main.rs.save", "own h00001")),
                    here(moves("src/main.rs.save", "src/main.rs")),
                ],
                vec![
                    cloud(moves("src/main.rs", "lib/c1.txt")),
                    here(Step::Remove(path("src/main.rs"))),
                ],
            ],
            "lib/c1.txt",
            "own h00001",
            "",
        ),
        (
            vec![
                vec![
                    cloud(Step::Remove(path("src/same.rs"))),
                    cloud(moves("lib/a/LICENSE", "src/same.rs")),
                    here(Step::Remove(path("src/same.rs"))),
                ],
                vec![here(Step::Remove(path("lib/b")))],
            ],
            "src/main.rs",
            "own s00004",
            "",
        ),
        (
            vec![vec![
                cloud(Step::Remove(path("src"))),
                here(moves("lib", "src/h0")),
                cloud(Step::MakeFolder(path("src"))),
                cloud(moves("lib/a/LICENSE", "src/same.rs")),
            ]],
            "src/same.rs",
            "the licence of all",
            "",
        ),
        // In these the file is another one. They have an equal copy, and a file that
        // a person removed must not count as lost.
        (
            vec![vec![
                cloud(Step::Remove(path("src"))),
                here(moves("lib", "src/h0")),
                cloud(Step::MakeFolder(path("src"))),
                cloud(moves("lib/a/LICENSE", "src/same.rs")),
            ]],
            "notes.txt",
            "own s00007",
            "",
        ),
        (
            vec![
                vec![here(Step::Copy(path("src"), path("backup")))],
                vec![
                    cloud(write("src/main.rs", "own c00001")),
                    here(Step::Remove(path("src"))),
                    here(moves("backup", "src")),
                ],
            ],
            "src/util.rs",
            "own s00005",
            "",
        ),
        (
            vec![vec![
                here(Step::Copy(path("src/main.rs"), path("src/copy.rs"))),
                here(Step::Remove(path("src/main.rs"))),
                cloud(moves("src", "src-new")),
            ]],
            "src-new/util.rs",
            "own s00005",
            "",
        ),
        (
            vec![
                vec![here(Step::Copy(path("src/main.rs"), path("lib/x.txt")))],
                vec![
                    here(moves("lib/x.txt", "lib/y.txt")),
                    here(Step::Remove(path("src/main.rs"))),
                ],
            ],
            "src/util.rs",
            "own s00005",
            "",
        ),
        (
            vec![vec![
                here(Step::Remove(path("lib"))),
                cloud(moves("src/same.rs", "lib/a/LICENSE.old")),
            ]],
            "src/util.rs",
            "own s00005",
            "",
        ),
        (
            vec![vec![
                cloud(moves("src", "src-new")),
                here(Step::Remove(path("src/main.rs"))),
            ]],
            "src-new/util.rs",
            "own s00005",
            "",
        ),
        (
            vec![vec![
                cloud(moves("src/main.rs", "lib/x.txt")),
                here(write("src/main.rs", "own h00001")),
            ]],
            "src/util.rs",
            "own s00005",
            "",
        ),
        (
            vec![
                vec![here(write("src/main.rs.save", "own h00001"))],
                vec![here(moves("src/main.rs.save", "src/main.rs"))],
                vec![cloud(moves("src/main.rs", "lib/c1.txt"))],
            ],
            "lib/c1.txt",
            "own h00001",
            "src",
        ),
        (
            vec![
                vec![
                    here(write("src/a.txt", "own h00001")),
                    here(write("src/b.txt", "own h00001")),
                ],
                vec![
                    here(moves("src/a.txt", "src/b.txt")),
                    cloud(moves("src/b.txt", "lib/c1.txt")),
                    here(write("src/a.txt", "own h00001")),
                ],
                vec![here(Step::Remove(path("src/a.txt")))],
            ],
            "lib/c1.txt",
            "own h00001",
            "",
        ),
    ];
    let mut wrong = String::new();
    let orders = orders.into_iter().enumerate();
    let orders = orders.filter(|(case, _)| part.takes(*case, 4));
    for (_, (parts, file, body, folder)) in orders {
        let mut run = Run::in_sync();
        for part in &parts {
            part.iter().for_each(|(who, step)| run.step(*who, step));
            run.rest("the steps");
        }
        if !run.waits_until_each_act_ends() {
            let book = run.drive.book();
            let ledger = &book.ledger;
            let acts = (&ledger.left_here, &ledger.left_there, &ledger.left_in);
            let read = (book.feed_taken, book.log.len(), book.now_ms);
            wrong += &format!("\n{parts:?}: an act never ends: {acts:?}, {read:?}");
            continue;
        }
        let before = run.judge();
        if !before.is_empty() {
            wrong += &format!("\n{parts:?}: before the loss: {before:?}");
            continue;
        }
        if !run.device.local(file).exists() {
            wrong += &format!("\n{parts:?}: Vapor took {file}");
            continue;
        }
        lose(&run, file);
        if !folder.is_empty() {
            run.step(Who::Cloud, &Step::Remove(path(folder)));
        }
        let lost = format!("LOST {body:?}");
        if !run.judge().iter().any(|line| line.starts_with(&lost)) {
            wrong += &format!("\n{parts:?}: nobody says that {file} is lost");
        }
    }
    assert!(wrong.is_empty(), "{wrong}");
}

/// The user moves a file and writes another one at its place, so for a while two
/// cloud objects hold the file. The other device removes the folder with both.
#[test]
#[cfg_attr(windows, ignore = "no number and no change time of a file there yet")]
fn a_removal_takes_a_file_that_two_objects_hold() {
    let path = |name: &str| name.to_string();
    let mut run = Run::in_sync();
    let bak = Step::Rename(path("src/main.rs"), path("src/main.rs.bak"));
    run.step(Who::Here, &bak);
    run.step(Who::Here, &write("src/main.rs", "own h00001"));
    let mut book = run.drive.book();
    let first = book.at("src/main.rs").expect("the object");
    let folder = book.objects[&first].parent.clone();
    let body = book.objects[&first].body.clone();
    let second = book.make(&folder, "main.rs.bak", false, body, BTreeMap::new());
    book.vapor_wrote(&second, None, None);
    drop(book);
    run.step(Who::Here, &Step::Remove(path("src/main.rs.bak")));
    run.step(Who::Cloud, &Step::Remove(path("src")));
    assert_eq!(run.judge(), Vec::<String>::new());
}

/// Another device saves a file between the look of an upload and its write, and
/// Vapor keeps that version as a copy. The user removes an equal file at that time.
/// The copy is the one of the version that nobody removed, and it counts.
#[test]
#[cfg_attr(windows, ignore = "no number and no change time of a file there yet")]
fn a_copy_of_a_replaced_version_counts_next_to_an_equal_file_that_went() {
    let mut run = Run::in_sync();
    run.step(Who::Cloud, &write("lib/a/index.js", "own c00001"));
    run.rest("the equal file");
    let object = |run: &Run, path: &str| run.drive.book().at(path).expect("the object");
    let save = format!("PATCH files/{}", object(&run, "src/util.rs"));
    let removal = format!("PATCH files/{}", object(&run, "lib/a/index.js"));
    run.step(Who::Here, &write("src/util.rs", "own h00001"));
    run.reaches(&save, None, 250);
    let held = run.waiting(&save);
    run.step(Who::Cloud, &write("src/util.rs", "own c00001"));
    run.step(Who::Here, &Step::Remove("lib/a/index.js".to_string()));
    run.reaches(&removal, Some(held), 250);
    let removal = run.waiting(&removal);
    run.let_go(held, Fault::None);
    let copy = "POST files name util~conflict-replaced";
    run.reaches(copy, Some(removal), 250);
    run.let_go(run.waiting(copy), Fault::None);
    assert_eq!(run.judge(), Vec::<String>::new());

    let (here, _) = run.both_sides();
    let mut names = here.iter().map(|(name, _)| name);
    let copy = names.find(|name| name.contains("~conflict-replaced"));
    lose(&run, copy.expect("the copy"));
    let wrong = run.judge();
    let lost = "LOST \"own c00001\"";
    assert!(wrong.iter().any(|line| line.starts_with(lost)), "{wrong:?}");
}

/// The other device gives two files the name of each other, and one of them is here at
/// its new name `src/same.rs`, and still at the old one. With it comes the request that
/// waits for the other file. `None` when the threads go in another order.
fn at_both_places(order: u64) -> Option<(Run, Option<u64>)> {
    let path = |name: &str| name.to_string();
    let mut run = Run::in_sync_after(order);
    let other = run.drive.book().at("src/same.rs").expect("the object");
    for (from, to) in [
        ("lib/a/index.js", "lib/a/swap"),
        ("src/same.rs", "lib/a/index.js"),
        ("lib/a/swap", "src/same.rs"),
    ] {
        run.step(Who::Cloud, &Step::Rename(path(from), path(to)));
    }
    let its_look = format!("GET files/{other}");
    let mut held = None;
    for _ in 0..80 {
        if run.let_others_go(held, held.is_none().then_some(its_look.as_str())) {
            held = Some(run.waiting(&its_look));
            run.let_others_go(held, None);
        }
        run.tick(250);
        let is_here =
            |at: &str| std::fs::read(run.device.local(at)).is_ok_and(|now| now == b"own s00000");
        if is_here("src/same.rs") {
            return is_here("lib/a/index.js").then_some((run, held));
        }
    }
    None
}

/// The other device gives two files the name of each other. One is here at its new
/// name, and still at the old one, when the user replaces it at the new one. Vapor
/// takes the old one away, and nobody lost it, unless the user moved it before.
#[test]
#[cfg_attr(windows, ignore = "no number and no change time of a file there yet")]
fn an_old_place_of_a_file_that_the_user_replaced_is_no_lost_file() {
    let path = |name: &str| name.to_string();
    for (user_moves_it, save_goes_first) in [(false, false), (true, false), (true, true)] {
        let mut orders = 1..=20;
        let (mut run, held) = orders.find_map(at_both_places).expect("both places");
        let own_object = run.drive.book().at("src/same.rs").expect("the object");
        run.step(Who::Here, &write("src/same.rs", "own h00001"));
        let mut old = "lib/a/index.js";
        if !save_goes_first {
            run.step(Who::Here, &Step::Rename(path("lib"), path("lib-h1")));
            old = "lib-h1/a/index.js";
        }
        if user_moves_it {
            run.step(Who::Here, &Step::Rename(path(old), path("kept.txt")));
        }
        if let Some(held) = held {
            run.let_go(held, Fault::None);
        }
        if save_goes_first {
            // The two come from two threads, so any of them can be the first.
            let (save, look) = (format!("PATCH files/{own_object}"), "name kept.txt");
            let either = format!("{save}|{look}");
            run.reaches(&either, None, 250);
            let first = run.waiting(&either);
            let label = run.drive.gate.state().waiting[&first].label.clone();
            let other = if is_one_of(&label, &save) {
                look
            } else {
                &save
            };
            run.reaches(other, Some(first), 250);
            run.let_go(run.waiting(&save), Fault::None);
            run.tick(250);
            run.let_go(run.waiting(look), Fault::None);
        }
        let case = format!("moves: {user_moves_it}, save first: {save_goes_first}");
        assert_eq!(run.judge(), Vec::<String>::new(), "{case}");
        if user_moves_it {
            lose(&run, "kept.txt");
            let wrong = run.judge();
            let lost = "LOST \"own s00000\"";
            assert!(wrong.iter().any(|line| line.starts_with(lost)), "{wrong:?}");
        }
    }
}

/// The user saves a file, and another device puts an equal copy of its folder in
/// the place of the folder. The save goes over the copy. The folder gets one more
/// name between the look of the save and its write, and that changes nothing.
#[test]
#[cfg_attr(windows, ignore = "no number and no change time of a file there yet")]
fn a_save_over_an_equal_copy_that_gets_another_name_is_no_lost_file() {
    let path = |name: &str| name.to_string();
    let mut run = Run::in_sync();
    // The feed tells of the copy only when the save is over.
    run.drive.book().lag_ms = 300_000;
    run.step(Who::Here, &write("lib/b/index.js", "own h00001"));
    run.step(Who::Cloud, &Step::Copy(path("lib"), path("backup")));
    run.step(Who::Cloud, &Step::Remove(path("lib")));
    let copy = run.drive.book().at("backup/b/index.js").expect("the copy");
    // Vapor did not look yet, and the old file is gone from the cloud.
    run.tick(20);
    run.step(Who::Cloud, &Step::Rename(path("backup"), path("lib")));
    let save = format!("PATCH files/{copy}");
    run.reaches(&save, None, 250);
    let held = run.waiting(&save);
    run.step(Who::Cloud, &Step::Rename(path("lib"), path("lib.old")));
    for _ in 0..10 {
        run.let_others_go(Some(held), None);
        run.tick(6_000);
    }
    run.let_go(held, Fault::None);
    assert_eq!(run.judge(), Vec::<String>::new());
}

/// What a person did before the device was away for hours excuses no file that comes
/// after that, and nothing that the person did not take.
#[test]
#[cfg_attr(windows, ignore = "no number and no change time of a file there yet")]
fn an_act_of_before_an_absence_excuses_nothing_after_it() {
    let path = |name: &str| name.to_string();
    let lost = "LOST \"own s00004\"";
    for how in [How::Stopped, How::Asleep, How::Offline] {
        let away = Away {
            at: 0,
            hours: 30,
            how,
            feed_is_lost: false,
        };
        // An equal copy takes the place of a file that the user removed.
        let mut run = Run::in_sync();
        run.step(Who::Cloud, &Step::Copy(path("src"), path("backup")));
        run.rest("the copy");
        run.step(Who::Here, &Step::Remove(path("src/main.rs")));
        run.rest("the removal");
        run.goes_away(away, &mut VecDeque::new());
        run.step(Who::Cloud, &Step::Remove(path("src")));
        run.step(Who::Cloud, &Step::Rename(path("backup"), path("src")));
        assert_eq!(run.judge(), Vec::<String>::new(), "{how:?}");
        lose(&run, "src/main.rs");
        let wrong = run.judge();
        let is_red = wrong.iter().any(|line| line.starts_with(lost));
        assert!(is_red, "{how:?}, the copy: {wrong:?}");

        // The user moves a file out of a folder that the other device removes.
        let mut run = Run::in_sync();
        run.step(Who::Cloud, &Step::Remove(path("src")));
        let moves = Step::Rename(path("src/main.rs"), path("lib/x.txt"));
        run.step(Who::Here, &moves);
        run.reaches("GET changes", None, 250);
        run.let_go(run.waiting("GET changes"), Fault::None);
        run.goes_away(away, &mut VecDeque::new());
        assert_eq!(run.judge(), Vec::<String>::new(), "{how:?}");
        lose(&run, "lib/x.txt");
        let wrong = run.judge();
        let is_red = wrong.iter().any(|line| line.starts_with(lost));
        assert!(is_red, "{how:?}, the move: {wrong:?}");
    }
}

/// The user removes a file. For a moment the cloud has nothing at the path, and then
/// a copy of the folder takes its place there. Vapor still has the row of the file,
/// so the removal goes to the equal copy, however late that is.
#[test]
#[cfg_attr(windows, ignore = "no number and no change time of a file there yet")]
fn a_late_removal_takes_an_equal_copy_and_loses_none() {
    let path = |name: &str| name.to_string();
    let mut wrong = String::new();
    for edits_first in [false, true] {
        let mut run = Run::in_sync();
        run.step(Who::Cloud, &Step::Copy(path("lib"), path("backup")));
        run.rest("the copy");
        if edits_first {
            let (file, body) = (path("lib/a/index.js"), path("own h00001"));
            run.step(Who::Here, &Step::WriteInto { path: file, body });
        }
        run.step(Who::Here, &Step::Remove(path("lib/a/index.js")));
        run.step(Who::Cloud, &Step::Remove(path("lib")));
        run.tick(20);
        run.step(Who::Cloud, &Step::Rename(path("backup"), path("lib")));
        for _ in 0..10 {
            run.tick(6_000);
        }
        for line in run.judge() {
            wrong += &format!("\nedits first: {edits_first}: {line}");
        }
    }
    assert!(wrong.is_empty(), "{wrong}");
}

/// A removal or a move lands, and its answer is lost. The device sleeps, and another
/// device puts an equal copy in the place of the file. The request was for the first
/// file only, so the copy counts, also when Vapor takes it.
#[test]
#[cfg_attr(windows, ignore = "no number and no change time of a file there yet")]
fn a_request_that_landed_excuses_no_equal_file_that_comes_later() {
    let path = |name: &str| name.to_string();
    for moves in [false, true] {
        let mut run = Run::in_sync();
        run.step(Who::Cloud, &Step::Copy(path("src"), path("backup")));
        run.rest("the copy");
        let object = run.drive.book().at("src/main.rs").expect("the object");
        let (step, request) = match moves {
            false => (Step::Remove(path("src/main.rs")), "into the trash"),
            true => (
                Step::Rename(path("src/main.rs"), path("lib/x.txt")),
                "to id",
            ),
        };
        run.step(Who::Here, &step);
        let request = format!("PATCH files/{object} {request}");
        run.reaches(&request, None, 250);
        run.let_go(run.waiting(&request), Fault::AnswerLost);
        run.sleeps_for(30 * 3_600_000);
        run.step(Who::Cloud, &Step::Remove(path("src")));
        run.step(Who::Cloud, &Step::Rename(path("backup"), path("src")));
        let mut wrong = run.judge();
        if wrong.is_empty() {
            lose(&run, "src/main.rs");
            wrong = run.judge();
        }
        let lost = "LOST \"own s00004\"";
        let is_red = wrong.iter().any(|line| line.starts_with(lost));
        assert!(is_red, "moves: {moves}: {wrong:?}");
    }
}

/// A person moves a file, and it is lost while Vapor carries the move. The move
/// is no removal, so the file counts.
#[test]
#[cfg_attr(windows, ignore = "no number and no change time of a file there yet")]
fn a_file_that_is_lost_while_vapor_carries_its_move_counts() {
    let mut wrong = String::new();
    for who in [Who::Here, Who::Cloud] {
        for wait_ms in [0, 250, 3_000, 40_000] {
            let mut run = Run::in_sync();
            let (from, to) = ("src/main.rs".to_string(), "lib/x.txt".to_string());
            run.step(who, &Step::Rename(from, to));
            if wait_ms > 0 {
                run.tick(wait_ms);
            }
            match who {
                Who::Here => {
                    let new = run.device.local("lib/x.txt");
                    std::fs::remove_file(&new).expect("the file here");
                    run.touched(&new, FsEventKind::Removed);
                }
                Who::Cloud => {
                    let mut book = run.drive.book();
                    let object = book.at("lib/x.txt").expect("the object");
                    book.objects.get_mut(&object).expect("the object").trashed = true;
                    book.vapor_removed(&object);
                    book.note(&object);
                }
            }
            let lines = run.judge();
            if !lines
                .iter()
                .any(|line| line.starts_with("LOST \"own s00004\""))
            {
                wrong += &format!("\n{who:?}, {wait_ms} ms: {lines:?}");
            }
        }
    }
    assert!(wrong.is_empty(), "{wrong}");
}

/// A second object for one file is in the trash of a folder, because an upload
/// was made two times. The other device removes that folder, and the file is
/// somewhere else by then.
#[test]
#[cfg_attr(windows, ignore = "no number and no change time of a file there yet")]
fn an_object_that_vapor_removed_before_takes_no_file_along() {
    let path = |name: &str| name.to_string();
    let mut run = Run::in_sync();
    let mut book = run.drive.book();
    let first = book.at("src/main.rs").expect("the object");
    let folder = book.objects[&first].parent.clone();
    let body = book.objects[&first].body.clone();
    let second = book.make(&folder, "main.rs", false, body, BTreeMap::new());
    let file = book.ledger.there[&first];
    book.ledger.there.insert(second.clone(), file);
    book.objects.get_mut(&second).expect("the object").trashed = true;
    drop(book);
    run.step(
        Who::Here,
        &Step::Rename(path("src/main.rs"), path("lib/x.txt")),
    );
    run.rest("the other place");
    run.step(Who::Cloud, &Step::Remove(path("src")));
    run.rest("the removal");
    lose(&run, "lib/x.txt");
    let wrong = run.judge();
    let lost = "LOST \"own s00004\"";
    assert!(wrong.iter().any(|line| line.starts_with(lost)), "{wrong:?}");
}

/// The user edits one file, removes another one, and gives a third one another
/// place. Before that goes up, the other device puts a copy of the folder in its
/// place. The edit goes over the version that it began with. The other files of the copy
/// are not the ones that the user removed and moved, and nobody removed them: they come
/// down under the old names, one time. The next removal takes one. With another name for
/// the folder here, the whole copy stays under the old one. Nobody lost a file.
#[test]
#[cfg_attr(windows, ignore = "no number and no change time of a file there yet")]
fn an_act_of_the_user_on_a_copy_of_the_folder_is_no_lost_file() {
    let path = |name: &str| name.to_string();
    let mut wrong = String::new();
    for (step_ms, name) in [(250, "src"), (6_000, "src"), (250, "src-new")] {
        let mut run = Run::in_sync();
        run.step(Who::Here, &write("src/main.rs", "own h00001"));
        run.step(Who::Here, &Step::Remove(path("src/util.rs")));
        let moves = Step::Rename(path("src/same.rs"), path("lib/x.txt"));
        run.step(Who::Here, &moves);
        for step in [
            Step::Copy(path("src"), path("backup")),
            Step::Remove(path("src")),
            Step::Rename(path("backup"), path("src")),
        ] {
            run.step(Who::Cloud, &step);
        }
        if name != "src" {
            run.step(Who::Here, &Step::Rename(path("src"), path(name)));
        }
        run.tick(step_ms);
        run.rest("the copy");
        let copy = run.device.local("src");
        for file in ["util.rs", "same.rs"] {
            assert!(copy.join(file).exists(), "{step_ms} ms, {name}: {file}");
        }
        run.step(Who::Here, &Step::Remove(path("src/util.rs")));
        for line in run.judge() {
            wrong += &format!("\n{step_ms} ms, {name}: {line}");
        }
        let left = std::fs::read(run.device.local(name).join("main.rs")).expect("the file");
        assert_eq!(left, b"own h00001");
        assert!(run.device.local("lib/x.txt").exists());
        assert!(!copy.join("util.rs").exists());
    }
    assert!(wrong.is_empty(), "{wrong}");
}

/// The user gives a folder another name, and another device puts a copy at the old one.
/// The copy comes down while the removal of the old folder still waits for its last list
/// of the cloud folder. The rows of the new files are of the new folder, so the end of
/// that removal leaves them, and the next removal of a file holds.
#[test]
#[cfg_attr(windows, ignore = "no number and no change time of a file there yet")]
fn a_file_that_comes_down_before_its_folder_removal_ends_is_removed_for_good() {
    let path = |name: &str| name.to_string();
    let mut run = Run::in_sync();
    for step in [
        Step::Copy(path("src"), path("backup")),
        Step::Remove(path("src")),
        Step::Rename(path("backup"), path("src")),
    ] {
        run.step(Who::Cloud, &step);
    }
    run.step(Who::Here, &Step::Rename(path("src"), path("src-new")));
    let copy = run.drive.book().at("src").expect("the copy");
    let lists = format!("'{copy}' in parents and trashed = false");
    let (folder, file) = (run.device.local("src"), run.device.local("src/util.rs"));
    let files = ["main.rs", "same.rs", "util.rs"];
    // Each list of the copy waits until the files are here. When none comes in 20
    // seconds, they wait for what that list says about the files of the old folder.
    let mut waits_for = 0;
    for _ in 0..960 {
        let is_held = run.let_all_go_but(&lists);
        if files.iter().all(|name| folder.join(name).exists()) {
            break;
        }
        waits_for = if is_held { waits_for + 1 } else { 0 };
        if waits_for == 80 {
            run.let_others_go(None, None);
        }
        run.tick(250);
    }
    let removal_waits = |run: &Run| {
        let waits = run.device.runtime().state_db().deletion_is_queued(&folder);
        waits.expect("read")
    };
    assert!(
        file.exists() && removal_waits(&run),
        "the copy is here first"
    );
    for _ in 0..240 {
        if !removal_waits(&run) {
            break;
        }
        run.let_others_go(None, None);
        run.tick(250);
    }
    assert!(!removal_waits(&run), "the removal of the folder ended");
    run.step(Who::Here, &Step::Remove(path("src/util.rs")));
    let wrong = run.judge();
    assert!(wrong.is_empty(), "{wrong:?}");
    assert!(!file.exists(), "it came back a second time");
    assert!(folder.join("main.rs").exists());
}

/// The user saves a file and makes a copy of it. While the look at the cloud
/// for the save waits, the file goes, and the copy takes its cloud object. Then
/// a tool writes a new file with the old name, as a switch of a branch does.
/// The last look before the save goes out comes before the move lands. Both
/// files keep their own content.
#[test]
#[cfg_attr(windows, ignore = "no number and no change time of a file there yet")]
fn a_save_that_was_planned_first_leaves_the_object_that_a_move_takes() {
    let path = |name: &str| name.to_string();
    let mut wrong = String::new();
    for order in 1..=3 {
        let mut run = Run::in_sync_after(order);
        let object = run.drive.book().at("src/main.rs").expect("an object");
        // A path that the provider does not hold any more is looked up by name.
        let look = format!("GET files/{object}|and name = 'main.rs'");
        let change = format!("PATCH files/{object}");
        let synced = Run::bodies_at(&run.device.local("src/main.rs")).remove(0);
        let synced = String::from_utf8(synced).expect("text");
        run.step(Who::Here, &write("src/main.rs", &synced));
        run.reaches(&look, None, 250);
        let save = run.waiting(&look);
        let copy = Step::Copy(path("src/main.rs"), path("src/copy.rs"));
        run.step(Who::Here, &copy);
        run.step(Who::Here, &Step::Remove(path("src/main.rs")));
        let moves = run.run_up_to(&change, Some(save), 250);
        let held = moves.then(|| run.waiting(&change));
        run.step(Who::Here, &write("src/main.rs", "own h00001"));
        if let Some(the_move) = held {
            run.run_up_to(&change, Some(the_move), 250);
            run.let_go(the_move, Fault::None);
        }
        for line in run.judge() {
            wrong += &format!("\norder {order}, moves {moves}: {line}");
        }
    }
    assert!(wrong.is_empty(), "{wrong}");
}

/// The user renames a file and makes a copy of it. Both new names can take the
/// cloud object by a move, and the answer of the first move does not come.
/// Google Drive made that move, or makes it later. Each of the two files stays.
#[test]
#[cfg_attr(windows, ignore = "no number and no change time of a file there yet")]
fn two_files_stay_when_the_answer_of_the_first_move_is_lost() {
    two_files_stay_when_a_move_has_no_answer(Part::TierOne);
}

fn two_files_stay_when_a_move_has_no_answer(part: Part) {
    let path = |name: &str| name.to_string();
    let mut wrong = String::new();
    let losses = [
        Fault::AnswerLost,
        Fault::NotMade,
        Fault::Late(200),
        Fault::Late(2_000),
        Fault::Late(6_000),
        Fault::Late(20_000),
    ];
    for (case, fault) in losses.into_iter().enumerate() {
        for (speed, step_ms) in [250, 6_000].into_iter().enumerate() {
            if !part.takes(2 * case + speed, 4) {
                continue;
            }
            for order in 1..2 {
                let mut run = Run::in_sync();
                run.rng = Rng(order);
                let object = run.drive.book().at("src/util.rs").expect("an object");
                run.step(
                    Who::Here,
                    &Step::Copy(path("src/util.rs"), path("lib/copy.rs")),
                );
                run.step(
                    Who::Here,
                    &Step::Rename(path("src/util.rs"), path("src/new.rs")),
                );
                let change = format!("PATCH files/{object}");
                run.reaches(&change, None, step_ms);
                let first = run.waiting(&change);
                run.let_go(first, fault);
                for line in run.judge() {
                    wrong += &format!("\n{fault:?}, {step_ms} ms, order {order}: {line}");
                }
            }
        }
    }
    assert!(wrong.is_empty(), "{wrong}");
}

/// The user gives a file another place. Vapor looks for its object at the old
/// path and finds none, because another device removed it. That device makes a
/// new file with the old name right after the look. The new file stays where it
/// is, and the file of the user keeps its content.
#[test]
#[cfg_attr(windows, ignore = "no number and no change time of a file there yet")]
fn a_move_takes_no_file_that_came_after_its_look() {
    let path = |name: &str| name.to_string();
    let mut wrong = String::new();
    for step_ms in [20, 250, 1_000] {
        let mut run = Run::in_sync();
        let object = run.drive.book().at("src/main.rs").expect("an object");
        let rename = Step::Rename(path("src/main.rs"), path("lib/x.rs"));
        run.step(Who::Here, &rename);
        let new_name = run.device.local("lib/x.rs");
        let moves = |run: &mut Run| {
            let stages = run.device.runtime().staged_executor.active_stages();
            let mut stages = stages.iter();
            stages.any(|(_, at, _, stage, ..)| {
                *at == new_name && *stage == crate::executor::ExecutionStage::Upload
            })
        };
        // The look of the move itself, and not the one of its plan.
        let look = format!("GET files/{object}|and name = 'main.rs'");
        run.reaches(&look, None, step_ms);
        while !moves(&mut run) {
            let ticket = run.waiting(&look);
            run.let_go(ticket, Fault::None);
            run.tick(step_ms);
            run.reaches(&look, None, step_ms);
        }
        run.step(Who::Cloud, &Step::Remove(path("src/main.rs")));
        assert!(run.run_up_to("and name = 'main.rs'", None, step_ms));
        let last = run.waiting("and name = 'main.rs'");
        run.let_go(last, Fault::None);
        run.step(Who::Cloud, &write("src/main.rs", "own c00001"));
        for line in run.judge() {
            wrong += &format!("\n{step_ms} ms: {line}");
        }
        let (here, _) = run.both_sides();
        for (name, body) in [("src/main.rs", "own c00001"), ("lib/x.rs", "own s00004")] {
            if !here.contains(&(path(name), path(body))) {
                wrong += &format!("\n{step_ms} ms: {name} has not {body:?}: {here:?}");
            }
        }
    }
    assert!(wrong.is_empty(), "{wrong}");
}

/// Another device removes a folder in the moment in which something goes into
/// it. Google Drive takes a new file, a new version, a file or a folder that
/// moves there, and a new folder, all into the trash. Nobody removed that
/// content.
#[test]
#[cfg_attr(windows, ignore = "no number and no change time of a file there yet")]
fn what_goes_into_a_cloud_folder_that_leaves_in_that_moment_is_not_lost() {
    what_goes_into_a_cloud_folder_that_leaves(Part::TierOne);
}

fn what_goes_into_a_cloud_folder_that_leaves(part: Part) {
    let mut wrong = String::new();
    let rename = |from: &str, to: &str| Step::Rename(from.to_string(), to.to_string());
    let kinds = [
        (
            "a new file",
            vec![write("src/new.rs", "own h00001")],
            "POST files name new.rs",
            "src",
        ),
        (
            "an edit",
            vec![write("src/main.rs", "own h00001")],
            "PATCH files/id-",
            "src",
        ),
        (
            "an edit of the one",
            vec![write("src/main.rs", "own h00001")],
            "PATCH files/id-",
            "src/main.rs",
        ),
        (
            "a deeper file",
            vec![write("lib/a/new.rs", "own h00001")],
            "POST files name new.rs",
            "lib",
        ),
        (
            "a new folder",
            vec![write("src/deep/new.rs", "own h00001")],
            "POST files name new.rs",
            "src",
        ),
        (
            "a moved file",
            vec![rename("notes.txt", "src/notes.txt")],
            " to id-",
            "src",
        ),
        (
            "a moved folder",
            vec![rename("lib", "src/lib")],
            " to id-",
            "src",
        ),
        (
            "a moved folder in it",
            vec![rename("lib/a", "src/a")],
            " to id-",
            "src",
        ),
        (
            "three files",
            vec![
                write("src/one.rs", "own h00001"),
                write("src/two.rs", "own h00002"),
                write("src/three.rs", "own h00003"),
            ],
            "POST files name three.rs",
            "src",
        ),
    ];
    for (kind, (what, steps, request, removed)) in kinds.into_iter().enumerate() {
        for (speed, (step_ms, marks_after_ms)) in [(250, 0), (1_000, 3_000)].iter().enumerate() {
            if !part.takes(kind + speed, 2) {
                continue;
            }
            let (step_ms, marks_after_ms) = (*step_ms, *marks_after_ms);
            let mut run = Run::in_sync();
            run.drive.book().marks_after_ms = marks_after_ms;
            for step in &steps {
                run.step(Who::Here, step);
            }
            run.reaches(request, None, step_ms);
            run.step(Who::Cloud, &Step::Remove(removed.to_string()));
            for line in run.judge() {
                wrong +=
                    &format!("\n{what}, {step_ms} ms, marks after {marks_after_ms} ms: {line}");
            }
        }
    }
    assert!(wrong.is_empty(), "{wrong}");
}

/// This device makes a file, and another device removes it, or gives it another name,
/// before the feed has told of it. The feed names the file one time, with its last
/// state. It goes here too, and no scan has to find it.
#[test]
#[cfg_attr(windows, ignore = "no number and no change time of a file there yet")]
fn a_new_file_that_another_device_removes_at_once_goes_here_too() {
    let mut wrong = String::new();
    for name in ["src/new.rs", "new.rs", "src/deep/new.rs"] {
        for after_ms in [0, 500, 3_000] {
            for gets_a_name in [false, true] {
                let to = "src/other.rs".to_string();
                let act = match gets_a_name {
                    true => Step::Rename(name.to_string(), to.clone()),
                    false => Step::Remove(name.to_string()),
                };
                let mut run = Run::in_sync();
                run.step(Who::Here, &write(name, "own h00001"));
                run.reaches("POST files name new.rs", None, 250);
                run.let_go(run.waiting("POST files name new.rs"), Fault::None);
                run.run_for(after_ms);
                run.step(Who::Cloud, &act);
                run.run_for(20_000);
                let mut lines = Vec::new();
                if run.device.local(name).exists() {
                    lines.push("it is still here".to_string());
                }
                if gets_a_name && !run.device.local(&to).exists() {
                    lines.push("it is not at its new name".to_string());
                }
                lines.extend(run.judge());
                for line in lines {
                    wrong += &format!("\n{name}, {act:?} after {after_ms} ms: {line}");
                }
            }
        }
    }
    assert!(wrong.is_empty(), "{wrong}");
}

/// Another device saves a file, and gives the folder another name while the new
/// version is on its way to this one. The folder gets that name here too, with
/// the new version in it, and no scan has to find it.
#[test]
#[cfg_attr(windows, ignore = "no number and no change time of a file there yet")]
fn a_new_version_comes_down_when_its_folder_gets_another_name_in_the_cloud() {
    let mut run = Run::in_sync();
    run.step(Who::Cloud, &write("src/main.rs", "own c00001"));
    let held = Some(run.run_until_it_comes_down("src/main.rs"));
    let rename = Step::Rename("src".to_string(), "src-new".to_string());
    run.step(Who::Cloud, &rename);
    assert!(run.run_up_to("name = 'src-new'", held, 250));
    for _ in 0..8 {
        run.let_others_go(held, None);
        run.tick(250);
    }
    let wrong = run.judge();
    let told = run.told.lock().expect("lines");
    let late: Vec<_> = told
        .iter()
        .filter(|line| line.starts_with("LATE"))
        .collect();
    assert!(wrong.is_empty() && late.is_empty(), "{wrong:?} {late:?}");
}

/// Both sides save one file in the same moment, and the upload from here goes
/// over the version of the other device. That device then puts a copy of the
/// folder in its place, before Vapor asks what became of the upload. The version
/// that was replaced comes back as a file of its own.
#[test]
#[cfg_attr(windows, ignore = "no number and no change time of a file there yet")]
fn a_version_that_an_upload_replaced_comes_back_when_its_folder_leaves() {
    let path = |name: &str| name.to_string();
    let mut wrong = String::new();
    for step_ms in [20, 1_000] {
        let mut run = Run::in_sync();
        let object = run.drive.book().at("src/main.rs").expect("an object");
        run.step(Who::Here, &write("src/main.rs", "own h00001"));
        let change = format!("PATCH files/{object}");
        run.reaches(&change, None, step_ms);
        // After the last look of the upload, and before its write.
        run.step(Who::Cloud, &write("src/main.rs", "own c00001"));
        let upload = run.waiting(&change);
        run.let_go(upload, Fault::None);
        let swap = [
            Step::Copy(path("src"), path("backup")),
            Step::Remove(path("src")),
            Step::Rename(path("backup"), path("src")),
        ];
        for step in &swap {
            run.step(Who::Cloud, step);
        }
        for line in run.judge() {
            wrong += &format!("\n{step_ms} ms: {line}");
        }
    }
    assert!(wrong.is_empty(), "{wrong}");
}

/// A save gets no answer, and Google Drive makes it later. While the next try is under
/// way, another device puts a copy of the folder in its place, or removes the folder,
/// so the save lands in the trash, and the feed tells of the folder after that. The
/// daemon can start again in between. Nobody removed that content: it goes up again.
#[test]
#[cfg_attr(windows, ignore = "no number and no change time of a file there yet")]
fn a_save_with_no_answer_that_lands_in_the_trash_goes_up_again() {
    a_save_with_no_answer_that_lands_in_the_trash(Part::TierOne);
}

fn a_save_with_no_answer_that_lands_in_the_trash(part: Part) {
    let path = |name: &str| name.to_string();
    let swap = [
        Step::Copy(path("src"), path("backup")),
        Step::Remove(path("src")),
        Step::Rename(path("backup"), path("src")),
    ];
    let removal = [Step::Remove(path("src"))];
    let mut cases = Vec::new();
    for save in [
        ("an edit", "src/main.rs", "PATCH files/id-"),
        ("a new file", "src/new.rs", "POST files name new.rs"),
    ] {
        for then in [
            ("a copy in its place", &swap[..]),
            ("no folder", &removal[..]),
        ] {
            // The request of the next try at which the folder goes: a start asks for
            // more before it comes to the file.
            for (starts_again, requests) in [(false, 0..10), (true, 8..30)] {
                for goes_at in requests {
                    for lands_after in 0..3 {
                        // The orders that lose an edit when the provider looks only one
                        // time are among these.
                        let is_in_tier_one = matches!(
                            (starts_again, goes_at, lands_after),
                            (false, 4 | 5, _) | (true, 19, 0)
                        );
                        if part == Part::All || is_in_tier_one {
                            cases.push((save, then, starts_again, goes_at, lands_after));
                        }
                    }
                }
            }
        }
    }
    let (next, ran) = (AtomicU64::new(0), AtomicU64::new(0));
    let wrong = Mutex::new(Vec::new());
    let one_more = |count: &AtomicU64| count.fetch_add(1, Ordering::Relaxed);
    std::thread::scope(|scope| {
        for _ in 0..4 {
            scope.spawn(|| {
                loop {
                    let number = one_more(&next) as usize;
                    let Some((save, then, starts_again, goes_at, lands_after)) = cases.get(number)
                    else {
                        break;
                    };
                    let mut run = Run::in_sync();
                    let at = (*goes_at, *lands_after);
                    if !run.a_lost_save_lands_in_the_trash(*save, then.1, *starts_again, at) {
                        continue;
                    }
                    if save.0 == "an edit" {
                        one_more(&ran);
                    }
                    let mut lines = run.judge();
                    let (here, there) = run.both_sides();
                    for (side, files) in [("here", here), ("in the cloud", there)] {
                        if !files.iter().any(|(_, body)| body == "own h00001") {
                            lines.push(format!("the save is not {side}"));
                        }
                    }
                    for line in lines {
                        wrong.lock().expect("lines").push(format!(
                            "\n{}, {}, starts again {starts_again}, goes at {goes_at}, lands \
                             {lands_after} later: {line}",
                            save.0, then.0
                        ));
                    }
                }
            });
        }
    });
    let wrong = wrong.into_inner().expect("lines").concat();
    assert!(wrong.is_empty(), "{wrong}");
    let (ran, edits) = (ran.into_inner() as usize, cases.len() / 2);
    assert!(
        ran * 3 > edits,
        "only {ran} of {edits} orders of an edit came about"
    );
}

impl Run {
    /// The save `(_, file, request)` gets no answer. At the request `goes_at` after it
    /// the other device does `steps`, which the feed tells 5 s later, and
    /// `lands_after` requests later Google Drive makes the save. `false` when the next
    /// save goes out before the folder: that is another order.
    fn a_lost_save_lands_in_the_trash(
        &mut self,
        (_, file, request): (&str, &str, &str),
        steps: &[Step],
        starts_again: bool,
        (goes_at, lands_after): (usize, usize),
    ) -> bool {
        let step_ms = if goes_at % 2 == 0 { 250 } else { 1_000 };
        self.drive.book().marks_after_ms = 2_500;
        self.step(Who::Here, &write(file, "own h00001"));
        self.reaches(request, None, step_ms);
        let save = self.waiting(request);
        self.let_go(save, Fault::Late(3_600_000));
        if starts_again {
            self.restart();
        }
        for came in 0..=goes_at + lands_after {
            if came == goes_at {
                let told = self.drive.book().log.len();
                for step in steps {
                    self.step(Who::Cloud, step);
                }
                for (shown, _) in &mut self.drive.book().log[told..] {
                    *shown += 5_000;
                }
            }
            if came == goes_at + lands_after {
                break;
            }
            let any = "GET |POST |PATCH ";
            let comes = self.run_up_to(any, None, step_ms);
            let state = self.drive.gate.state();
            let mut waiting = state.waiting.values();
            let is_the_next_save = waiting.any(|one| is_one_of(&one.label, request));
            drop(state);
            if !comes || is_the_next_save {
                if came < goes_at {
                    return false;
                }
                break;
            }
            let one = self.waiting(any);
            let label = self.drive.gate.state().waiting[&one].label.clone();
            self.tell(format!("    {label}"));
            self.let_go(one, Fault::None);
        }
        for (at, _) in self.drive.late.lock().expect("requests").iter_mut() {
            *at = 0;
        }
        self.drive.do_what_is_late();
        self.tell("the late save lands".to_string());
        true
    }
}

/// A save lands, and its folder leaves the cloud right after that. The user takes the save
/// back, gives the name to another file, or saves again. Then the folder is back, or a
/// copy of it is in its place, and it holds the save. No other device wrote that text, so
/// the newer one of the user stays, with no copy. The daemon can start again in between.
/// With no file here, the work ends all the same.
#[test]
#[cfg_attr(windows, ignore = "no number and no change time of a file there yet")]
fn a_save_that_comes_back_with_its_folder_gives_way_to_the_newer_text() {
    let path = |name: &str| name.to_string();
    let mut wrong = String::new();
    let (no_tag, another_device) = (Some(""), Some("op-of-another-device"));
    for (newer, copy, starts_again) in [
        ("the old text", no_tag, false),
        ("the old text", another_device, true),
        ("the old text", None, true),
        ("another file", another_device, false),
        ("own h00002", no_tag, true),
        ("own h00002", None, false),
        ("no file", no_tag, true),
    ] {
        let mut run = Run::in_sync();
        let folder = run.drive.book().at("src").expect("the folder");
        let object = run.drive.book().at("src/main.rs").expect("the object");
        let save = format!("PATCH files/{object}");
        let old = std::fs::read_to_string(run.device.local("src/main.rs")).expect("its text");
        run.step(Who::Here, &write("src/main.rs", "own h00001"));
        run.reaches(&save, None, 250);
        run.let_go(run.waiting(&save), Fault::None);
        if let Some(tag) = copy {
            run.step(Who::Cloud, &Step::Copy(path("src"), path("backup")));
            run.drive.book().give_a_tag("backup/main.rs", tag);
        }
        run.step(Who::Cloud, &Step::Remove(path("src")));
        let text = match newer {
            "the old text" => old,
            "another file" => run.cloud_text("lib/a/index.js"),
            _ => newer.to_string(),
        };
        match newer {
            "another file" => {
                let moves = Step::Rename(path("lib/a/index.js"), path("src/main.rs"));
                run.step(Who::Here, &Step::Remove(path("src/main.rs")));
                run.step(Who::Here, &moves);
            }
            "no file" => {}
            _ => run.step(Who::Here, &write("src/main.rs", &text)),
        }
        for _ in 0..2 {
            let any = "GET |POST |PATCH ";
            run.reaches(any, None, 1_000);
            run.let_go(run.waiting(any), Fault::None);
        }
        if starts_again {
            run.run_for(3_000);
            run.drive.gate.set_open(true);
            run.device.stop();
            if newer == "no file" {
                run.step(Who::Here, &Step::Remove(path("src/main.rs")));
            }
            run.start();
        }
        if copy.is_some() {
            run.step(Who::Cloud, &Step::Rename(path("backup"), path("src")));
        } else {
            let mut book = run.drive.book();
            book.objects.get_mut(&folder).expect("the folder").trashed = false;
            book.note(&folder);
        }
        let case = format!("{newer}, copy {copy:?}, starts again {starts_again}");
        for line in run.judge() {
            wrong += &format!("\n{case}: {line}");
        }
        let copies = run.copies_of("src/main.rs");
        let other = match newer {
            "no file" => String::new(),
            _ => not_on_both_sides(&run, &[("src/main.rs", &text)]),
        };
        if !other.is_empty() || !copies.is_empty() {
            wrong += &format!("\n{case}: {other} copies {copies:?}");
        }
    }
    assert!(wrong.is_empty(), "{wrong}");
}

/// Another device lets a new file and a synced one take the name of each other. Vapor finds
/// that the object at the new name is the file that it has at the old one, and asks if the
/// old name is free in the cloud. Before that answer, the new file comes down to the old
/// name, and the folder of that name leaves the cloud. The file that is there is another
/// one by then, so it does not get the new name, and no text is lost.
#[test]
#[cfg_attr(windows, ignore = "no number and no change time of a file there yet")]
fn a_file_that_came_after_the_comparison_does_not_get_the_name_of_the_other() {
    let path = |name: &str| name.to_string();
    let mut run = Run::in_sync();
    run.step(Who::Cloud, &write("lib/new.js", "own c00001"));
    for (from, to) in [
        ("lib/new.js", "aside"),
        ("src/same.rs", "lib/new.js"),
        ("aside", "src/same.rs"),
    ] {
        run.step(Who::Cloud, &Step::Rename(path(from), path(to)));
    }
    let [moved, new] = {
        let mut book = run.drive.book();
        // The feed names the file that came to the old name first.
        let moved = book.at("lib/new.js").expect("the synced file");
        book.note(&moved);
        let new = book.at("src/same.rs").expect("the new file");
        [moved, new].map(|id| format!("GET files/{id}"))
    };
    // The first look of each of the two downloads waits.
    let both = format!("{moved}|{new}");
    let first_looks = (0..1_000).find_map(|_| {
        let comes_down = |run: &Run, name: &str| run.stage_of_the_download(name).is_some();
        let has_begun = comes_down(&run, "lib/new.js") || comes_down(&run, "src/same.rs");
        run.passes(250, &|_, words| has_begun && is_one_of(words, &both));
        let looks = run.all_waiting(&new);
        (!looks.is_empty() && !run.all_waiting(&moved).is_empty()).then_some(looks)
    });
    let first_looks = first_looks.expect("the looks of both downloads");
    // The next look at the new file is the one for the old name of the synced one.
    let for_the_old_name = (0..1_000).find_map(|_| {
        run.passes(250, &|_, words| words.contains(&new));
        let looks = run.all_waiting(&new);
        looks.difference(&first_looks).next().copied()
    });
    let held = for_the_old_name.expect("the look for the old name");
    let is_here = |run: &Run| {
        let text = std::fs::read_to_string(run.device.local("src/same.rs"));
        text.is_ok_and(|text| text == "own c00001")
    };
    let comes = (0..1_000).any(|_| {
        run.passes(250, &|ticket, _| ticket == held);
        is_here(&run)
    });
    assert!(comes, "the new file does not come down");
    // Vapor trusts what it knows of a folder for a minute.
    for _ in 0..150 {
        run.passes(500, &|ticket, _| ticket == held);
    }
    assert!(is_here(&run), "the new file is not at the old name");
    run.let_go(held, Fault::None);
    run.step(Who::Cloud, &Step::Remove(path("src")));
    let mut wrong = run.judge().join("\n");
    wrong += &not_on_both_sides(&run, &[("lib/new.js", "the licence of all")]);
    assert!(wrong.is_empty(), "{wrong}");
}

/// Google Drive does a save long after this device gave it up. The user saved the
/// file again in that time, and the newer save is up. The late one goes over it in
/// the cloud. It is a write of this device, so the newer save goes over it again.
#[test]
#[cfg_attr(windows, ignore = "no number and no change time of a file there yet")]
fn a_late_save_of_this_device_gives_way_to_the_newer_one() {
    let mut wrong = String::new();
    for step_ms in [250, 1_000] {
        let mut run = Run::in_sync();
        let object = run.drive.book().at("src/main.rs").expect("the object");
        let save = format!("PATCH files/{object}");
        run.step(Who::Here, &write("src/main.rs", "own h00001"));
        assert!(run.run_up_to(&save, None, step_ms), "no first save");
        run.let_go(run.waiting(&save), Fault::Late(40_000));
        run.step(Who::Here, &write("src/main.rs", "own h00002"));
        assert!(run.run_up_to(&save, None, step_ms), "no second save");
        run.let_go(run.waiting(&save), Fault::None);
        for line in run.judge() {
            wrong += &format!("\n{step_ms} ms: {line}");
        }
    }
    assert!(wrong.is_empty(), "{wrong}");
}

/// The user saves two files, and before both saves are up another device gives the name of
/// one to the other one. What stands at a name then is no copy of the save, and no version
/// before it, also when it holds the same text. So each save stays, next to the file where
/// the two cannot be told apart. A file that is gone is no such case: its name is free, and
/// the save goes there.
#[test]
#[cfg_attr(windows, ignore = "no number and no change time of a file there yet")]
fn a_save_stays_when_another_file_gets_its_name_first() {
    let licences = ["lib/a/LICENSE", "lib/b/LICENSE"];
    let sources = ["src/main.rs", "src/util.rs"];
    let (one, two) = ("own h00001", "own h00002");
    let mut wrong = String::new();
    // The two files and their saves, the upload that is on its way then, whether it comes
    // after everything else, what the other device does, and how many files each text has
    // in the end. A save that was on its way has one file more: it went into its object
    // under the other name, and it also stays next to its old one.
    for (files, saves, begun, is_last, what, ends) in [
        // Both old texts are equal, and so the save looks like an edit of the other file.
        (licences, [one, two], Some(0), true, "trade", [2, 1]),
        (licences, [one, two], None, false, "trade", [1, 1]),
        // Both new texts are equal, and so the save looks as if it was up.
        (licences, [one, one], Some(1), true, "trade", [3, 3]),
        (sources, [one, one], Some(0), false, "stop", [3, 3]),
        // The old file goes for good some seconds later, and no save goes with it.
        (licences, [one, two], None, false, "backup", [1, 1]),
        // The upload of the second file lands over what the first one puts there.
        (licences, [one, two], Some(1), true, "removal", [1, 2]),
        // The second file is the first one now, and its save is the one of both.
        (licences, [one, one], Some(1), false, "removal", [2, 2]),
    ] {
        let case = format!("{files:?} {saves:?}, begun {begun:?}, last {is_last}, {what}");
        let path = |name: &str| name.to_string();
        let aside = format!("{}.swap", files[0]);
        let mut run = Run::in_sync();
        let first = begun.unwrap_or(0);
        let object = run.drive.book().at(files[first]).expect("an object");
        let upload = format!("PATCH files/{object}");
        run.step(Who::Here, &write(files[first], saves[first]));
        let held = begun.map(|_| {
            run.reaches(&upload, None, 250);
            run.waiting(&upload)
        });
        run.step(Who::Here, &write(files[1 - first], saves[1 - first]));
        match what {
            "removal" => run.step(Who::Cloud, &Step::Remove(path(files[0]))),
            _ => run.step(Who::Cloud, &Step::Rename(path(files[0]), aside.clone())),
        }
        run.step(Who::Cloud, &Step::Rename(path(files[1]), path(files[0])));
        if ["trade", "stop"].contains(&what) {
            run.step(Who::Cloud, &Step::Rename(aside.clone(), path(files[1])));
        }
        if let Some(held) = held {
            for _ in 0..if is_last { 60 } else { 0 } {
                run.passes(250, &|ticket, _| ticket == held);
            }
            run.let_go(held, Fault::None);
        }
        match what {
            "backup" => {
                run.run_for(4_000);
                run.step(Who::Cloud, &Step::Remove(aside));
            }
            "stop" => {
                run.run_for(1_000);
                run.restart();
            }
            _ => {}
        }
        let lines = run.judge();
        // Two saves of one text and one file is the right end when the names became one.
        let words = match what == "removal" && saves[0] == saves[1] {
            true => vec!["LOST", "here", "cloud", "questions"],
            false => Vec::new(),
        };
        let is_right = |line: &String| words.iter().any(|word| line.starts_with(word));
        for line in lines.iter().filter(|line| !is_right(line)) {
            wrong += &format!("\n{case}: {}", line.lines().next().unwrap_or_default());
        }
        let (here, there) = run.both_sides();
        let has = saves.map(|text| here.iter().filter(|(_, body)| body == text).count());
        if has != ends || here != there {
            wrong += &format!("\n{case}: {has:?} here {here:?}, in the cloud {there:?}");
        }
    }
    assert!(wrong.is_empty(), "{wrong}");
}

/// The cloud has another file at the name, the object of the save is in the trash, and
/// nobody else saves into that file: the save is an edit of what stands there, with no copy.
#[test]
#[cfg_attr(windows, ignore = "no number and no change time of a file there yet")]
fn a_save_goes_over_the_file_that_took_the_place_of_a_removed_one() {
    let (file, other) = ("lib/a/LICENSE", "lib/b/LICENSE");
    let mut run = Run::in_sync();
    run.step(Who::Here, &write(file, "own h00001"));
    run.step(Who::Cloud, &Step::Remove(file.to_string()));
    run.step(
        Who::Cloud,
        &Step::Rename(other.to_string(), file.to_string()),
    );
    let lines = run.judge();
    assert!(lines.is_empty(), "{lines:?}");
    let (here, there) = run.both_sides();
    let licences: Vec<_> = (here.iter().filter(|(name, _)| name.contains("LICENSE"))).collect();
    assert_eq!(licences, [&(file.to_string(), "own h00001".to_string())]);
    assert_eq!(here, there);
}

/// The same, and the user had removed the file just before: the removal is on its way when
/// the names change, and it does not take what stands under the other name. The save of the
/// new file comes before Vapor hears of the names, and the upload of the other save lands
/// last. Both texts stay.
#[test]
#[cfg_attr(windows, ignore = "no number and no change time of a file there yet")]
fn a_save_after_a_removal_stays_when_another_file_gets_its_name() {
    let (file, other, aside) = ("lib/a/LICENSE", "lib/b/LICENSE", "lib/b/LICENSE.swap");
    let path = |name: &str| name.to_string();
    let mut run = Run::in_sync();
    let [own, object] = [file, other].map(|name| run.drive.book().at(name).expect("an object"));
    let removal = format!("PATCH files/{own} into the trash");
    let upload = format!("PATCH files/{object}");
    run.step(Who::Here, &Step::Remove(path(file)));
    run.step(Who::Here, &write(other, "own h00002"));
    let is_one = |words: &str| words.contains(&removal) || words.contains(&upload);
    let both = |run: &Run| (run.all_waiting(&removal), run.all_waiting(&upload));
    for _ in 0..80 {
        let (one, other) = both(&run);
        if !one.is_empty() && !other.is_empty() {
            break;
        }
        run.passes(250, &|_, words| is_one(words));
    }
    let (removal, upload) = (run.waiting(&removal), run.waiting(&upload));
    run.step(Who::Cloud, &Step::Rename(path(other), path(aside)));
    run.step(Who::Cloud, &Step::Rename(path(file), path(other)));
    run.let_go(removal, Fault::None);
    run.step(Who::Cloud, &Step::Rename(path(aside), path(file)));
    run.step(Who::Here, &write(file, "own h00001"));
    for _ in 0..60 {
        run.passes(250, &|ticket, _| ticket == upload);
    }
    run.let_go(upload, Fault::None);
    let lines = run.judge();
    assert!(lines.is_empty(), "{lines:?}");
    let (here, there) = run.both_sides();
    for text in ["own h00001", "own h00002"] {
        assert!(
            here.iter().any(|(_, body)| body == text),
            "{text}: {here:?}"
        );
    }
    assert_eq!(here, there);
}

/// The upload of the one save is on its way when the two names change. It goes into its own
/// object, which has the other name by then, and the two files here follow. The save also
/// stays next to the file that has its old name now: nobody can tell the trade from a
/// backup, which goes some seconds later. A known file at the old name is no sign of a
/// trade: a rule can hide the name of the backup, and then no file here has the save.
#[test]
#[cfg_attr(windows, ignore = "no number and no change time of a file there yet")]
fn a_save_on_its_way_follows_its_object_to_another_name() {
    let (file, other, aside) = ("src/main.rs", "src/util.rs", "src/aside.rs");
    let mut run = Run::in_sync();
    let text = std::fs::read_to_string(run.device.local(other)).expect("the text");
    let object = run.drive.book().at(file).expect("the object");
    let upload = format!("PATCH files/{object}");
    run.step(Who::Here, &write(file, "own h00001"));
    run.reaches(&upload, None, 250);
    for (from, to) in [(file, aside), (other, file), (aside, other)] {
        run.step(Who::Cloud, &Step::Rename(from.to_string(), to.to_string()));
    }
    run.let_go(run.waiting(&upload), Fault::None);
    let lines = run.judge();
    assert!(lines.is_empty(), "{lines:?}");
    let (here, there) = run.both_sides();
    let sources = here.iter().filter(|(name, _)| name.starts_with("src/"));
    let sources: Vec<_> = sources
        .map(|(name, body)| (name.split("~conflict-").next(), body.as_str()))
        .collect();
    assert_eq!(
        sources,
        [
            (Some(file), text.as_str()),
            (Some("src/main"), "own h00001"),
            (Some("src/same.rs"), "the licence of all"),
            (Some(other), "own h00001")
        ]
    );
    assert_eq!(here, there);
}

/// Another program saves a file with a backup while a save of this device is on its way:
/// the old file gets another name, a new one comes, and the old one goes some seconds
/// later. The save lands in the backup, and it does not go with it.
#[test]
#[cfg_attr(windows, ignore = "no number and no change time of a file there yet")]
fn a_save_that_lands_in_a_backup_does_not_go_with_it() {
    let file = "src/main.rs";
    let mut wrong = String::new();
    // A default rule hides the second name, so that backup never comes down.
    for aside in ["src/main.rs.old", "src/main.rs.bak", "lib/main.rs"] {
        for new_one in [Some("before the save lands"), Some("after it"), None] {
            for stops in [false, true] {
                let case = format!("{aside}, a new file {new_one:?}, a stop {stops}");
                let mut run = Run::in_sync();
                let object = run.drive.book().at(file).expect("the object");
                let upload = format!("PATCH files/{object}");
                run.step(Who::Here, &write(file, "own h00001"));
                run.reaches(&upload, None, 250);
                let moves = Step::Rename(file.to_string(), aside.to_string());
                run.step(Who::Cloud, &moves);
                if new_one == Some("before the save lands") {
                    run.step(Who::Cloud, &write(file, "own c00001"));
                }
                run.let_go(run.waiting(&upload), Fault::None);
                if new_one == Some("after it") {
                    run.step(Who::Cloud, &write(file, "own c00001"));
                }
                if stops {
                    run.tick(250);
                    run.restart();
                }
                run.run_for(20_000);
                run.step(Who::Cloud, &Step::Remove(aside.to_string()));
                let lines = run.judge();
                let (here, there) = run.both_sides();
                let has = |text: &str| here.iter().any(|(_, body)| body == text);
                let all_are_here = has("own h00001") && (new_one.is_none() || has("own c00001"));
                // Next to another file of its name, the save is one second version of that
                // one. With no such file, it stays under the name that it has.
                let saves = here.iter().filter(|(_, body)| body == "own h00001");
                let copies = (saves.clone()).filter(|(name, _)| name.starts_with("src/main~"));
                let is_one_copy = [saves.count(), copies.count()] == [1, 1];
                let asks = !open_questions(&run.device).is_empty();
                let has_its_name = match new_one {
                    Some(_) => is_one_copy && asks,
                    None => !asks,
                };
                if !lines.is_empty() || here != there || !all_are_here || !has_its_name {
                    wrong += &format!("\n{case}: {lines:?}, here {here:?}, in the cloud {there:?}");
                }
            }
        }
    }
    assert!(wrong.is_empty(), "{wrong}");
}

/// Another device gives the file a new name for good while a save of it is on its way. The
/// save is one file, under the new name, and it is no copy. When the user removes that
/// file here, it does not come back.
#[test]
#[cfg_attr(windows, ignore = "no number and no change time of a file there yet")]
fn a_save_that_lands_under_a_new_name_is_one_file() {
    let file = "src/main.rs";
    for new in ["src/other.rs", "lib/main.rs"] {
        for goes_here in [false, true] {
            let case = format!("{new}, removed here {goes_here}");
            let mut run = Run::in_sync();
            let object = run.drive.book().at(file).expect("the object");
            let upload = format!("PATCH files/{object}");
            run.step(Who::Here, &write(file, "own h00001"));
            run.reaches(&upload, None, 250);
            run.step(Who::Cloud, &Step::Rename(file.to_string(), new.to_string()));
            run.let_go(run.waiting(&upload), Fault::None);
            run.run_for(20_000);
            if goes_here {
                run.step(Who::Here, &Step::Remove(new.to_string()));
            }
            let lines = run.judge();
            assert!(lines.is_empty(), "{case}: {lines:?}");
            let (here, there) = run.both_sides();
            let saves = here.iter().filter(|(_, body)| body == "own h00001");
            let saves: Vec<&str> = saves.map(|(name, _)| name.as_str()).collect();
            let wanted: &[&str] = if goes_here { &[] } else { &[new] };
            assert_eq!(saves, wanted, "{case}");
            assert_eq!(here, there, "{case}");
        }
    }
}

/// The user saves a file whose old one another device just put aside, so the save goes up as
/// a new file. In that moment the other device gives the name to a file from long ago with
/// the same text. That is no second one of the same new file, as when two devices make one:
/// it can leave again, and the save stays when it does.
#[test]
#[cfg_attr(windows, ignore = "no number and no change time of a file there yet")]
fn a_new_file_is_no_double_of_an_older_one() {
    let (file, older) = ("src/main.rs", "lib/a/index.js");
    let path = |name: &str| name.to_string();
    let mut wrong = String::new();
    for then in [
        Step::Remove(path(file)),
        Step::Rename(path(file), path(older)),
        Step::Rename(path(file), "lib/c.js".to_string()),
    ] {
        let mut run = Run::in_sync();
        for object in run.drive.book().objects.values_mut() {
            object.made_ms -= 86_400_000;
        }
        run.step(Who::Here, &write(older, "own h00001"));
        run.run_for(20_000);
        let aside = Step::Rename(path(file), path("src/main.rs.old"));
        run.step(Who::Cloud, &aside);
        run.step(Who::Here, &write(file, "own h00001"));
        run.reaches("POST files name main.rs", None, 250);
        let upload = run.waiting("POST files name main.rs");
        run.step(Who::Cloud, &Step::Rename(path(older), path(file)));
        run.let_go(upload, Fault::None);
        // The check for two files of one moment runs in this time.
        run.run_for(40_000);
        run.step(Who::Cloud, &then);
        let lines = run.judge();
        let (here, there) = run.both_sides();
        let save = (path(file), "own h00001".to_string());
        if !lines.is_empty() || here != there || !here.contains(&save) {
            wrong += &format!("\n{then:?}: {lines:?}, here {here:?}, in the cloud {there:?}");
        }
    }
    assert!(wrong.is_empty(), "{wrong}");
}

/// The user saves a file while no daemon runs, and in that time another device puts the old
/// one aside and writes a new one. The scan of the start or the feed tells first of the new
/// name of the old one. The save does not follow it there: that is a backup, and it goes
/// some seconds later. The save stays next to the new file.
#[test]
#[cfg_attr(windows, ignore = "no number and no change time of a file there yet")]
fn a_save_from_before_the_start_does_not_follow_a_backup() {
    let file = "lib/a/LICENSE";
    let path = |name: &str| name.to_string();
    let mut wrong = String::new();
    // A name behind the one of the file, one before it, and one in a folder that the scan
    // compares first.
    for aside in ["lib/a/LICENSE.old", "lib/a/A-LICENSE", "src/LICENSE.old"] {
        for lag_ms in [0, 60_000] {
            let case = format!("{aside}, the feed after {lag_ms} ms");
            let mut run = Run::in_sync();
            run.drive.book().lag_ms = lag_ms;
            run.drive.gate.set_open(true);
            run.device.stop();
            run.step(Who::Here, &write(file, "own h00001"));
            run.step(Who::Cloud, &Step::Rename(path(file), path(aside)));
            run.step(Who::Cloud, &write(file, "own c00001"));
            run.start();
            run.run_for(30_000);
            run.step(Who::Cloud, &Step::Remove(path(aside)));
            for line in run.judge() {
                wrong += &format!("\n{case}: {line}");
            }
            wrong += &texts_that_are_missing(&run, &case, &["own h00001", "own c00001"]);
        }
    }
    assert!(wrong.is_empty(), "{wrong}");
}

/// The same with a daemon that runs: the feed tells of the backup while the save settles,
/// and the queue does not have it yet.
#[test]
#[cfg_attr(windows, ignore = "no number and no change time of a file there yet")]
fn a_save_that_settles_does_not_follow_a_backup() {
    let (file, aside) = ("lib/a/LICENSE", "lib/a/LICENSE.old");
    let path = |name: &str| name.to_string();
    let mut run = Run::in_sync();
    run.step(Who::Cloud, &Step::Rename(path(file), path(aside)));
    run.step(Who::Cloud, &write(file, "own c00001"));
    run.reaches("GET changes", None, 250);
    run.step(Who::Here, &write(file, "own h00001"));
    run.run_for(20_000);
    run.step(Who::Cloud, &Step::Remove(path(aside)));
    let lines = run.judge();
    assert!(lines.is_empty(), "{lines:?}");
    let missing = texts_that_are_missing(&run, "a backup", &["own h00001", "own c00001"]);
    assert!(missing.is_empty(), "{missing}");
}

/// Another device gives a file another name, and the user saves it here in that moment. The
/// save keeps the old name, the old text comes down under the new one, and nothing gets a
/// copy. A file that only got another date is no save, and it ends under the new name.
#[test]
#[cfg_attr(windows, ignore = "no number and no change time of a file there yet")]
fn a_save_and_a_new_name_at_one_moment_are_two_files() {
    let (file, new) = ("src/main.rs", "src/other.rs");
    for is_saved in [true, false] {
        let mut run = Run::in_sync();
        let old = std::fs::read_to_string(run.device.local(file)).expect("the text");
        run.drive.gate.set_open(true);
        run.device.stop();
        let text = if is_saved { "own h00001" } else { &old };
        run.step(Who::Here, &write(file, text));
        run.step(Who::Cloud, &Step::Rename(file.to_string(), new.to_string()));
        run.start();
        let lines = run.judge();
        assert!(lines.is_empty(), "saved {is_saved}: {lines:?}");
        let (here, there) = run.both_sides();
        let is_one = |(name, _): &&(String, String)| name.starts_with("src/main") || name == new;
        let files: Vec<_> = (here.iter().filter(is_one))
            .map(|(name, body)| (name.as_str(), body.as_str()))
            .collect();
        let wanted = match is_saved {
            true => vec![(file, "own h00001"), (new, old.as_str())],
            false => vec![(new, old.as_str())],
        };
        assert_eq!(files, wanted, "saved {is_saved}");
        assert_eq!(here, there, "saved {is_saved}");
    }
}

/// Each of `texts` that no file has, and what the two sides hold when they differ.
fn texts_that_are_missing(run: &Run, case: &str, texts: &[&str]) -> String {
    let (here, there) = run.both_sides();
    let has = |text: &&&str| here.iter().any(|(_, body)| body == **text);
    let missing: Vec<_> = texts.iter().filter(|text| !has(text)).collect();
    match missing.is_empty() && here == there {
        true => String::new(),
        false => format!("\n{case}: {missing:?}: here {here:?}, in the cloud {there:?}"),
    }
}

/// A program gives a file another date and leaves its text, and another device lets it
/// trade its name with an equal one. That is no save, so nothing gets a copy. The next save
/// goes into the object that has the name by then, also when a scan found the trade.
#[test]
#[cfg_attr(windows, ignore = "no number and no change time of a file there yet")]
fn a_file_with_only_another_date_gets_no_copy() {
    let (file, other, aside) = ("lib/a/LICENSE", "lib/b/LICENSE", "lib/a/LICENSE.swap");
    for is_stopped in [false, true] {
        let mut run = Run::in_sync();
        let text = std::fs::read_to_string(run.device.local(file)).expect("the text");
        if is_stopped {
            run.drive.gate.set_open(true);
            run.device.stop();
        }
        run.step(Who::Here, &write(file, &text));
        for (from, to) in [(file, aside), (other, file), (aside, other)] {
            run.step(Who::Cloud, &Step::Rename(from.to_string(), to.to_string()));
        }
        if is_stopped {
            run.start();
        }
        run.rest("the trade");
        run.step(Who::Here, &write(file, "own h00001"));
        let lines = run.judge();
        assert!(lines.is_empty(), "{is_stopped}: {lines:?}");
        let (here, there) = run.both_sides();
        let licences = here.iter().filter(|(name, _)| name.contains("LICENSE"));
        let licences: Vec<_> = licences
            .map(|(name, body)| (name.as_str(), body.as_str()))
            .collect();
        let wanted = [(file, "own h00001"), (other, text.as_str())];
        assert_eq!(licences, wanted, "{is_stopped}");
        assert_eq!(here, there, "{is_stopped}");
    }
}

/// A package tool gave two equal files one date. While no daemon runs, a program writes one
/// of them again with its text and its date, and another device lets the two trade their
/// names. The scan finds nothing to send, and the file takes the object that has the name
/// now. So the next save goes into that one with no copy, also before the feed tells.
#[test]
#[cfg_attr(windows, ignore = "no number and no change time of a file there yet")]
fn a_scan_gives_a_file_written_again_the_object_at_its_name() {
    let (file, other, aside) = ("lib/a/pack.js", "lib/b/pack.js", "lib/a/pack.swap");
    let text = "own c00001";
    let mut run = Run::in_sync();
    for name in [file, other] {
        let step = Step::Write {
            path: name.to_string(),
            body: text.to_string(),
            at_one_time: true,
        };
        run.step(Who::Cloud, &step);
    }
    {
        // Another device sends the date of the file with it.
        let mut book = run.drive.book();
        let ids = [file, other].map(|name| book.at(name).expect("an object"));
        let date = book.objects[&ids[0]].changed_ms;
        ids.iter()
            .for_each(|id| book.objects.get_mut(id).expect("it").changed_ms = date);
    }
    run.rest("the package");
    run.drive.book().lag_ms = 300_000;
    run.drive.gate.set_open(true);
    run.device.stop();
    let again = Step::WriteInto {
        path: file.to_string(),
        body: text.to_string(),
    };
    run.step(Who::Here, &again);
    for (from, to) in [(file, aside), (other, file), (aside, other)] {
        run.step(Who::Cloud, &Step::Rename(from.to_string(), to.to_string()));
    }
    run.start();
    run.run_for(30_000);
    run.step(Who::Here, &write(file, "own h00001"));
    let lines = run.judge();
    assert!(lines.is_empty(), "{lines:?}");
    let (here, there) = run.both_sides();
    let packs = here.iter().filter(|(name, _)| name.contains("pack"));
    let packs: Vec<_> = packs
        .map(|(name, body)| (name.as_str(), body.as_str()))
        .collect();
    assert_eq!(packs, [(file, "own h00001"), (other, text)]);
    assert_eq!(here, there);
}

/// The save comes after the names changed, while a download of this device looks at the file
/// that has the name now. That one holds the text that synced last, and the upload of its
/// own save is still on its way. The save of the user goes over nothing that is about to
/// change, and both saves stay.
#[test]
#[cfg_attr(windows, ignore = "no number and no change time of a file there yet")]
fn a_save_stays_when_a_download_looks_at_the_other_file() {
    let (file, other, aside) = ("lib/a/LICENSE", "lib/b/LICENSE", "lib/a/LICENSE.swap");
    let mut run = Run::in_sync();
    let object = run.drive.book().at(other).expect("the object");
    let upload = format!("PATCH files/{object}");
    run.step(Who::Here, &write(other, "own h00002"));
    run.reaches(&upload, None, 250);
    let held = run.waiting(&upload);
    for (from, to) in [(file, aside), (other, file), (aside, other)] {
        run.step(Who::Cloud, &Step::Rename(from.to_string(), to.to_string()));
    }
    let look = format!("GET files/{object}");
    let is_kept = |ticket: u64, words: &str| ticket == held || words.contains(&look);
    let comes = (0..240).any(|_| {
        run.passes(250, &is_kept);
        !run.all_waiting(&look).is_empty()
    });
    assert!(comes, "no look at the other file");
    let stage = run.stage_of_the_download(file);
    assert_eq!(stage, Some(crate::executor::ExecutionStage::Planner));
    run.step(Who::Here, &write(file, "own h00001"));
    for _ in 0..60 {
        run.passes(250, &|ticket, _| ticket == held);
    }
    run.let_go(held, Fault::None);
    let lines = run.judge();
    assert!(lines.is_empty(), "{lines:?}");
}

/// The answer of an upload is lost, and the file that it made is no other file: the next
/// try finds the save there, and no copy of it comes up.
#[test]
#[cfg_attr(windows, ignore = "no number and no change time of a file there yet")]
fn an_upload_with_a_lost_answer_makes_no_copy_of_its_own_file() {
    let (file, moved) = ("lib/a/LICENSE", "lib/a/LICENSE.old");
    let mut run = Run::in_sync();
    // The save goes up before the feed tells of the other name.
    run.drive.book().lag_ms = 60_000;
    run.step(
        Who::Cloud,
        &Step::Rename(file.to_string(), moved.to_string()),
    );
    run.step(Who::Here, &write(file, "own h00001"));
    run.reaches("POST files name LICENSE", None, 250);
    run.let_go(run.waiting("POST files name LICENSE"), Fault::AnswerLost);
    let lines = run.judge();
    assert!(lines.is_empty(), "{lines:?}");
    let (here, there) = run.both_sides();
    let folder: Vec<_> = (here.iter().filter(|(name, _)| name.starts_with("lib/a/L")))
        .map(|(name, body)| (name.as_str(), body.as_str()))
        .collect();
    assert_eq!(
        folder,
        [(file, "own h00001"), (moved, "the licence of all")]
    );
    assert_eq!(here, there);
}

/// A device in sync where the user saved `file`, and another device put the old file aside
/// and gave its name to `other`. Google Drive does not say for `ms` whether the old one is
/// still there. The answer is the run and the number of looks that failed.
fn a_save_with_no_word_of_its_object(file: &str, other: &str, ms: u64) -> (Run, usize) {
    let path = |name: &str| name.to_string();
    let mut run = Run::in_sync();
    let object = run.drive.book().at(file).expect("the object");
    run.step(Who::Here, &write(file, "own h00001"));
    run.step(Who::Cloud, &Step::Rename(path(file), format!("{file}.old")));
    run.step(Who::Cloud, &Step::Rename(path(other), path(file)));
    let look = format!("GET files/{object}");
    let until = run.device.now_ms + ms;
    let mut failed = 0;
    while run.device.now_ms < until {
        for ticket in run.all_waiting(&look) {
            failed += 1;
            run.let_go(ticket, Fault::NotMade);
        }
        run.passes(10_000, &|_, words| words.contains(&look));
    }
    (run, failed)
}

/// Google Drive does not say for an hour whether the object of a saved file is still there,
/// and another file has its name. The save waits, with that reason and few tries, and the
/// file here stays. Then both texts stay.
#[test]
#[cfg_attr(windows, ignore = "no number and no change time of a file there yet")]
fn a_save_waits_while_nobody_says_whether_its_object_is_there() {
    let file = "lib/a/LICENSE";
    let (mut run, failed) =
        a_save_with_no_word_of_its_object(file, "lib/b/LICENSE", 60 * 60 * 1_000);
    let text = std::fs::read_to_string(run.device.local(file));
    assert_eq!(text.expect("the text"), "own h00001");
    let queue = run.device.runtime().state_db().list_queue_intents(8);
    let waits: Vec<_> = (queue.expect("queue").into_iter())
        .filter(|intent| intent.path == run.device.local(file))
        .map(|intent| (intent.kind, intent.attempt_count, intent.last_error))
        .collect();
    let why = "cannot stat remote before upload: ";
    let is_right = (waits.iter()).all(|(_, tries, last)| {
        *tries <= 20 && last.as_ref().is_some_and(|last| last.starts_with(why))
    });
    // The save, and an upload that a scan or a download queued for it.
    assert!(
        (1..=3).contains(&waits.len()) && is_right && failed >= 5,
        "{failed}: {waits:?}"
    );
    let lines = run.judge();
    assert!(lines.is_empty(), "{lines:?}");
    let (here, _) = run.both_sides();
    let copy = |(name, body): &(String, String)| name.contains("~conflict") && body == "own h00001";
    assert!(here.iter().any(copy), "{here:?}");
}

/// The user removes the file in that time. The wait ends with it: nothing goes up, no copy
/// comes, and the two sides are the same.
#[test]
#[cfg_attr(windows, ignore = "no number and no change time of a file there yet")]
fn a_save_that_waits_for_that_word_ends_with_its_file() {
    let file = "lib/a/LICENSE";
    let (mut run, failed) = a_save_with_no_word_of_its_object(file, "lib/b/LICENSE", 60_000);
    assert!(failed > 0, "it waited");
    run.step(Who::Here, &Step::Remove(file.to_string()));
    let lines = run.judge();
    assert!(lines.is_empty(), "{lines:?}");
    let (here, there) = run.both_sides();
    assert!(
        here.iter().all(|(_, body)| body != "own h00001"),
        "{here:?}"
    );
    assert_eq!(here, there);
}

/// The question whether the object of a file is still there costs an ordinary save no
/// request: the look of the plan, the one before the upload, and the one of the upload.
#[test]
#[cfg_attr(windows, ignore = "no number and no change time of a file there yet")]
fn an_ordinary_save_costs_three_looks_at_its_object() {
    let file = "lib/a/LICENSE";
    let mut run = Run::in_sync();
    let object = run.drive.book().at(file).expect("the object");
    run.told.lock().expect("lines").clear();
    run.step(Who::Here, &write(file, "own h00001"));
    run.reaches(&format!("PATCH files/{object}"), None, 250);
    let told = run.told.lock().expect("lines").join("\n");
    let looks = told.matches(&format!("GET files/{object}")).count();
    assert_eq!(looks, 3, "{told}");
}

/// Google Drive holds an older save of this device: its answer got lost and the user took
/// it back, or it landed after the next one. The look right before the download says so.
/// While that look fails, one time or for an hour, nothing comes down, whichever of its
/// requests it is. Then the text that the file has here goes over the older save.
#[test]
#[cfg_attr(windows, ignore = "no number and no change time of a file there yet")]
fn no_older_save_comes_down_when_the_look_before_the_download_fails() {
    const AN_HOUR_MS: u64 = 60 * 60 * 1_000;
    let file = "src/main.rs";
    let mut wrong = String::new();
    for (is_taken_back, fails_at, ms) in [
        (true, file, 0),
        (true, "src", 0),
        (false, file, 0),
        (false, file, AN_HOUR_MS),
    ] {
        let case = format!("taken back {is_taken_back}, no look at {fails_at} for {ms} ms");
        let mut run = Run::in_sync();
        let mut newest = std::fs::read_to_string(run.device.local(file)).expect("the text");
        let [object, fails] =
            [file, fails_at].map(|path| run.drive.book().at(path).expect("an entry"));
        let save = format!("PATCH files/{object}");
        run.step(Who::Here, &write(file, "own h00001"));
        run.reaches(&save, None, 250);
        if is_taken_back {
            let upload = run.waiting(&save);
            run.step(Who::Here, &write(file, &newest));
            run.let_go(upload, Fault::AnswerLost);
        } else {
            run.let_go(run.waiting(&save), Fault::Late(40_000));
            newest = "own h00002".to_string();
            run.step(Who::Here, &write(file, &newest));
            run.reaches(&save, None, 250);
            run.let_go(run.waiting(&save), Fault::None);
        }
        // The next try of the save looks too, and it would find the older one.
        run.looks_fail_until(&fails, file, 250, |_, failed| failed > 0);
        let until = run.device.now_ms + ms;
        run.looks_fail_until(&fails, file, 2_000, |run, _| run.device.now_ms >= until);
        if ms > 0 {
            let queue = run.device.runtime().state_db().list_queue_intents(8);
            let waits: Vec<_> = (queue.expect("queue").into_iter())
                .map(|intent| (intent.kind, intent.attempt_count, intent.last_error))
                .collect();
            // The feed can name the file again while a try runs: that is a second row.
            let is_right = (waits.iter()).all(|(kind, tries, why)| {
                let look = "cannot stat remote before download: ";
                *kind == PendingIntentKind::Download
                    && (5..=20).contains(tries)
                    && why.as_ref().is_some_and(|why| why.starts_with(look))
            });
            if !is_right || !(1..=2).contains(&waits.len()) {
                wrong += &format!("\n{case}: {waits:?}");
            }
        }
        for line in run.judge() {
            wrong += &format!("\n{case}: {line}");
        }
        let copies = run.copies_of(file);
        let other = not_on_both_sides(&run, &[(file, &newest)]);
        if !other.is_empty() || !copies.is_empty() {
            wrong += &format!("\n{case}: {other}copies {copies:?}");
        }
    }
    assert!(wrong.is_empty(), "{wrong}");
}

/// The answer of a save does not come, and Google Drive makes the write later, over a
/// save of another device. That version stays, whatever this device did in between: it
/// sent the save again, it stopped, or it had no connection.
#[test]
#[cfg_attr(windows, ignore = "no number and no change time of a file there yet")]
fn a_version_that_a_late_save_goes_over_stays() {
    const LATE_MS: u64 = 30_000;
    let mut wrong = String::new();
    for between in ["sent again", "sent again, and a stop", "no connection"] {
        let mut run = Run::in_sync();
        let object = run.drive.book().at("src/main.rs").expect("an object");
        let change = format!("PATCH files/{object}");
        run.step(Who::Here, &write("src/main.rs", "own h00001"));
        assert!(run.run_up_to(&change, None, 250), "no upload");
        let upload = run.waiting(&change);
        run.let_go(upload, Fault::Late(LATE_MS));
        let lands_at = run.device.now_ms + LATE_MS;
        if between == "no connection" {
            // The record of the upload is on the disk, and then nothing.
            run.tick(250);
            run.drive.gate.set_open(true);
            run.device.stop();
            run.drive.book().now_ms = lands_at - 60;
        } else {
            run.run_for(LATE_MS - 2_000);
            if between.ends_with("a stop") {
                run.step(Who::Here, &Step::Restart);
            }
            while run.device.now_ms + 250 < lands_at {
                run.run_for(250);
            }
        }
        run.step(Who::Cloud, &write("src/main.rs", "own c00001"));
        if between == "no connection" {
            run.drive.book().now_ms = lands_at;
            run.drive.do_what_is_late();
            run.device.now_ms = lands_at + 1_000;
            run.start();
        }
        run.run_past_the_check();
        for line in run.judge() {
            wrong += &format!("\n{between}: {line}");
        }
    }
    assert!(wrong.is_empty(), "{wrong}");
}

/// The same while both texts of a conflict are kept: the version of the other device
/// comes down, and the index has no row for the file yet.
#[test]
#[cfg_attr(windows, ignore = "no number and no change time of a file there yet")]
fn a_version_that_a_late_save_goes_over_stays_while_a_conflict_ends() {
    const LATE_MS: u64 = 60_000;
    let mut wrong = String::new();
    for goes_first in [false, true] {
        let mut run = Run::in_sync();
        let object = run.drive.book().at("src/main.rs").expect("an object");
        let change = format!("PATCH files/{object}");
        run.step(Who::Here, &write("src/main.rs", "own h00001"));
        assert!(run.run_up_to(&change, None, 250), "no upload");
        let upload = run.waiting(&change);
        run.let_go(upload, Fault::Late(LATE_MS));
        let lands_at = run.device.now_ms + LATE_MS;
        run.step(Who::Cloud, &write("src/main.rs", "own c00001"));
        let download = run.run_until_it_comes_down("src/main.rs");
        assert!(run.device.now_ms < lands_at, "the save landed too early");
        while run.device.now_ms + 250 < lands_at {
            run.let_others_go(Some(download), None);
            run.tick(250);
        }
        run.step(Who::Cloud, &write("src/main.rs", "own c00002"));
        if goes_first {
            run.let_go(download, Fault::None);
        }
        run.tick(250);
        if !goes_first {
            run.let_go(download, Fault::None);
        }
        run.run_past_the_check();
        for line in run.judge() {
            wrong += &format!("\nthe download goes first {goes_first}: {line}");
        }
    }
    assert!(wrong.is_empty(), "{wrong}");
}

/// A late save lands, and something happens before this device hears of it: the file
/// gets another name here or by another device, or this device is away for days. The
/// newer save stays.
#[test]
#[cfg_attr(windows, ignore = "no number and no change time of a file there yet")]
fn a_late_save_that_is_heard_of_later_gives_way_to_the_newer_one() {
    const THREE_DAYS_MS: u64 = 3 * 24 * 60 * 60 * 1_000;
    let mut wrong = String::new();
    for then in [
        "nothing, after three days",
        "renamed here",
        "renamed here after a stop",
        "renamed by another device",
        "removed here, after three days",
        "another object with the same text before",
        "the old text by another device",
    ] {
        let mut run = Run::in_sync();
        let path = |name: &str| name.to_string();
        if then.starts_with("another object") {
            let text = Run::bodies_at(&run.device.local("src/main.rs")).remove(0);
            let text = String::from_utf8(text).expect("text");
            run.step(Who::Cloud, &Step::Remove(path("src/main.rs")));
            run.step(Who::Cloud, &write("src/main.rs", &text));
            run.run_for(20_000);
        }
        let object = run.drive.book().at("src/main.rs").expect("an object");
        let change = format!("PATCH files/{object}");
        run.step(Who::Here, &write("src/main.rs", "own h00001"));
        assert!(run.run_up_to(&change, None, 250), "{then}: no upload");
        let upload = run.waiting(&change);
        // The other device saves the old text on purpose, and no late save lands.
        let on_purpose = then.starts_with("the old text");
        run.let_go(
            upload,
            Fault::Late(if on_purpose { u64::MAX / 4 } else { 60_000 }),
        );
        let lands_at = run.device.now_ms + 60_000;
        run.step(Who::Here, &write("src/main.rs", "own h00002"));
        run.run_for(50_000);
        // The feed gives nothing before the rest has happened.
        run.drive.book().lag_ms = 8_000;
        let away = !(then == "renamed here" || then.starts_with("another object") || on_purpose);
        if away {
            run.drive.gate.set_open(true);
            run.device.stop();
            run.drive.book().now_ms = lands_at;
            run.drive.do_what_is_late();
        } else {
            while run.device.now_ms < lands_at {
                run.run_for(250);
            }
        }
        let mut last = Some("src/main.rs");
        match then {
            "renamed here" | "renamed here after a stop" => {
                run.step(
                    Who::Here,
                    &Step::Rename(path("src/main.rs"), path("src/other.rs")),
                );
                last = Some("src/other.rs");
            }
            "renamed by another device" => {
                let mut book = run.drive.book();
                let file = book.objects.get_mut(&object).expect("the object");
                file.name = "other.rs".to_string();
                let tag = "another-device-op-1";
                file.properties
                    .insert("vaporOpId".to_string(), tag.to_string());
                let mark = md5_of(tag.as_bytes());
                file.properties.insert("vaporMoved".to_string(), mark);
                book.note(&object);
                last = Some("src/other.rs");
            }
            _ if on_purpose => {
                let mut book = run.drive.book();
                book.write(&object, b"own h00001".to_vec());
                let file = book.objects.get_mut(&object).expect("the object");
                // The mark of an earlier move stays, as Google Drive keeps it.
                let mark = md5_of(b"another-device-op-1");
                file.properties.insert("vaporMoved".to_string(), mark);
                let tag = "another-device-op-2".to_string();
                file.properties.insert("vaporOpId".to_string(), tag);
                book.note(&object);
            }
            "removed here, after three days" => {
                run.step(Who::Here, &Step::Remove(path("src/main.rs")));
                last = None;
            }
            _ => {}
        }
        if away {
            run.device.now_ms = lands_at;
            if then.contains("three days") {
                run.device.now_ms += THREE_DAYS_MS;
            }
            run.start();
        }
        run.run_past_the_check();
        run.drive.late.lock().expect("requests").clear();
        for line in run.judge() {
            // The harness does not know that the other device took the newer text away.
            if !on_purpose {
                wrong += &format!("\n{then}: {line}");
            }
        }
        let (here, there) = run.both_sides();
        let of_this_file = |files: &Files| -> Files {
            let is_it = |name: &String| name.contains("main") || name.contains("other");
            files
                .iter()
                .filter(|(name, _)| is_it(name))
                .cloned()
                .collect()
        };
        let expected: Files = last
            .map(|name| {
                (
                    name.to_string(),
                    format!("own h0000{}", if on_purpose { 1 } else { 2 }),
                )
            })
            .into_iter()
            .collect();
        for (side, files) in [("here", here), ("cloud", there)] {
            let files = of_this_file(&files);
            if files != expected {
                wrong += &format!("\nNOT THE NEWEST {then}, {side}: {files:?}");
            }
        }
    }
    assert!(wrong.is_empty(), "{wrong}");
}

/// The same after a stop, and the text of the other computer comes down after the
/// check for the late save has ended, at once or on a second try. Vapor finds the tag
/// of the late save again then, which is no second save.
#[test]
#[cfg_attr(windows, ignore = "no number and no change time of a file there yet")]
fn a_late_save_that_is_found_again_gets_no_copy() {
    let mut wrong = String::new();
    for fault in [Fault::None, Fault::NotMade] {
        let mut run = Run::in_sync();
        let object = run.drive.book().at("src/main.rs").expect("an object");
        let change = format!("PATCH files/{object}");
        run.step(Who::Here, &write("src/main.rs", "own h00001"));
        assert!(run.run_up_to(&change, None, 250), "no upload");
        let upload = run.waiting(&change);
        run.let_go(upload, Fault::Late(60_000));
        let lands_at = run.device.now_ms + 60_000;
        run.step(Who::Here, &write("src/main.rs", "own h00002"));
        run.run_for(50_000);
        run.drive.gate.set_open(true);
        run.device.stop();
        run.drive.book().now_ms = lands_at;
        run.drive.do_what_is_late();
        run.drive.book().now_ms = lands_at + 30_000;
        run.drive.book().write(&object, b"own c00001".to_vec());
        run.device.now_ms = lands_at + 60_000;
        run.start();
        let download = run.run_until_it_comes_down("src/main.rs");
        let until = run.device.now_ms + 80_000;
        while run.device.now_ms < until {
            run.let_others_go(Some(download), None);
            if !run.waits_for_a_worker(Some(download)) {
                run.tick(1_000);
            }
        }
        run.let_go(download, fault);
        run.run_past_the_check();
        run.rest("the end");
        let (here, there) = run.both_sides();
        for (side, files) in [("here", here), ("cloud", there)] {
            let of_it = files.iter().filter(|(name, _)| name.contains("main"));
            let of_it: Vec<(&str, &str)> = of_it
                .map(|(name, body)| (name.as_str(), body.as_str()))
                .collect();
            let is_right = matches!(
                of_it[..],
                [("src/main.rs", "own c00001"), (copy, "own h00002")]
                    if copy.starts_with("src/main~conflict-replaced-")
            );
            if !is_right {
                wrong += &format!("\n{fault:?}, {side}: {of_it:?}");
            }
        }
    }
    assert!(wrong.is_empty(), "{wrong}");
}

/// The first save of the file `saved` gets no answer, and a newer one is up. The answer
/// is what still has to land.
fn with_a_newer_save_over_one_with_no_answer(saved: &str) -> (Run, HttpRequest) {
    let mut run = Run::in_sync();
    let object = run.drive.book().at(saved).expect("an object");
    let save = format!("PATCH files/{object}");
    run.step(Who::Here, &write(saved, "own h00001"));
    run.reaches(&save, None, 250);
    run.let_go(run.waiting(&save), Fault::Late(u64::MAX / 4));
    run.step(Who::Here, &write(saved, "own h00002"));
    run.run_for(60_000);
    assert!(run.cloud_has(saved, "own h00002"), "the newer one is up");
    let mut late = std::mem::take(&mut *run.drive.late.lock().expect("requests"));
    let (_, first) = late.pop().expect("the first save is still out");
    assert!(late.is_empty(), "nothing else is out");
    (run, first)
}

/// A save got no answer, and a newer one is up. The first one lands late over it, and
/// then another device gives that file the name of another one. Nobody but this device
/// has the newest text by then, so it stays, whatever name the late save has now. The
/// two files can be in one folder or in two, a scan or the feed can tell of the new
/// name, and the user can have renamed the file or its folder here in the meantime.
#[test]
#[cfg_attr(windows, ignore = "no number and no change time of a file there yet")]
fn the_newest_text_stays_when_a_late_save_gets_the_name_of_another_file() {
    let mut wrong = String::new();
    let path = |name: &str| name.to_string();
    let renames = |from: &str, to: &str| Step::Rename(path(from), path(to));
    let [main, util, index] = ["src/main.rs", "src/util.rs", "lib/a/index.js"];
    for (saved, other, swaps, stops, renamed_here) in [
        (main, util, true, true, None),
        (util, main, true, true, None),
        (main, index, false, true, None),
        (main, index, true, true, Some("src")),
        (main, index, false, true, Some(main)),
        (main, util, true, false, None),
        (util, main, false, false, None),
    ] {
        let (mut run, first) = with_a_newer_save_over_one_with_no_answer(saved);
        if stops {
            run.drive.gate.set_open(true);
            run.device.stop();
        }
        if let Some(name) = renamed_here {
            run.step(Who::Here, &renames(name, "renamed"));
        }
        run.drive.answer(&first);
        let text_of_the_other = run.cloud_text(other);
        if swaps {
            run.step(Who::Cloud, &renames(other, "swap"));
            run.step(Who::Cloud, &renames(saved, other));
            run.step(Who::Cloud, &renames("swap", saved));
        } else {
            run.step(Who::Cloud, &Step::Remove(path(other)));
            run.step(Who::Cloud, &renames(saved, other));
        }
        assert!(
            run.cloud_has(other, "own h00001"),
            "the older text got the name"
        );
        if stops {
            let mut book = run.drive.book();
            book.feed_from = book.log.len();
            drop(book);
            run.start();
        }
        run.run_past_the_check();
        run.rest("the end");
        let ended = run.both_sides();
        run.asks_for_a_scan();
        run.rest("one more scan");
        assert_eq!(run.both_sides(), ended, "it ends");
        let mut wanted = vec!["own h00002".to_string()];
        wanted.extend(swaps.then_some(text_of_the_other));
        let (here, there) = ended;
        for (side, files) in [("here", here), ("cloud", there)] {
            for text in &wanted {
                if !files.iter().any(|(_, body)| body == text) {
                    for line in run.told.lock().expect("lines").iter() {
                        println!("{line}");
                    }
                    wrong += &format!(
                        "\n{saved} saved, {other}, swaps {swaps}, stops {stops}, {renamed_here:?}: {side}: no {text}: {files:?}"
                    );
                }
            }
        }
    }
    assert!(wrong.is_empty(), "{wrong}");
}

/// The same when this device runs. The removal at the old name can go first, or the
/// download at the new one.
#[test]
#[cfg_attr(windows, ignore = "no number and no change time of a file there yet")]
fn the_newest_text_stays_whichever_name_is_worked_on_first() {
    let [saved, other] = ["src/main.rs", "lib/a/index.js"];
    for the_removal_is_first in [true, false] {
        let (mut run, first) = with_a_newer_save_over_one_with_no_answer(saved);
        let object = run.drive.book().at(saved).expect("an object");
        run.reaches("GET changes", None, 250);
        run.drive.answer(&first);
        run.step(Who::Cloud, &Step::Remove(other.to_string()));
        run.step(
            Who::Cloud,
            &Step::Rename(saved.to_string(), other.to_string()),
        );
        run.let_go(run.waiting("GET changes"), Fault::None);
        let last = match the_removal_is_first {
            true => format!("GET files/{object}"),
            false => "name = 'main.rs'".to_string(),
        };
        run.reaches(&last, None, 250);
        let held = run.waiting(&last);
        for _ in 0..30 {
            run.let_others_go(Some(held), None);
            run.tick(1_000);
        }
        let came = std::fs::read(run.device.local(other)).is_ok_and(|text| text == b"own h00001");
        assert_eq!(came, !the_removal_is_first, "the order");
        run.let_go(held, Fault::None);
        run.run_past_the_check();
        run.rest("the end");
        let (here, there) = run.both_sides();
        for (side, files) in [("here", here), ("cloud", there)] {
            let stays = files.iter().any(|(_, body)| body == "own h00002");
            assert!(
                stays,
                "the removal first: {the_removal_is_first}: {side}: {files:?}\n{:#?}",
                run.told
            );
        }
    }
}

/// The feed tells of the new name in two steps, with a name in between that this device
/// never has: work runs at the old name, so no rename follows the first step.
#[test]
#[cfg_attr(windows, ignore = "no number and no change time of a file there yet")]
fn the_newest_text_stays_when_the_feed_tells_of_a_name_in_between() {
    let [saved, between, other] = ["src/main.rs", "src/between.rs", "lib/a/index.js"];
    let renames = |from: &str, to: &str| Step::Rename(from.to_string(), to.to_string());
    let (mut run, first) = with_a_newer_save_over_one_with_no_answer(saved);
    let object = run.drive.book().at(saved).expect("an object");
    // The same text once more is work at the old name.
    run.step(Who::Here, &write(saved, "own h00002"));
    let look = format!("GET files/{object}");
    run.reaches(&look, None, 250);
    let held = run.waiting(&look);
    run.drive.answer(&first);
    run.step(Who::Cloud, &renames(saved, between));
    for next_name in [Some(other), None] {
        run.reaches("GET changes", Some(held), 250);
        run.let_go(run.waiting("GET changes"), Fault::None);
        run.tick(250);
        if let Some(other) = next_name {
            run.step(Who::Cloud, &Step::Remove(other.to_string()));
            run.step(Who::Cloud, &renames(between, other));
        }
    }
    run.let_go(held, Fault::None);
    run.run_past_the_check();
    run.rest("the end");
    let (here, there) = run.both_sides();
    for (side, files) in [("here", here), ("cloud", there)] {
        let stays = files.iter().any(|(_, body)| body == "own h00002");
        assert!(stays, "{side}: {files:?}\n{:#?}", run.told);
    }
}

/// Another device removes a file whose newest save can be under an older one. It cannot
/// have seen the newest text, so the file comes back one time. The next removal takes it.
#[test]
#[cfg_attr(windows, ignore = "no number and no change time of a file there yet")]
fn a_removal_of_a_file_with_a_late_save_is_followed_the_second_time() {
    let file = "src/main.rs";
    for it_landed in [true, false] {
        let (mut run, first) = with_a_newer_save_over_one_with_no_answer(file);
        if it_landed {
            run.drive.answer(&first);
        }
        for comes_back in [true, false] {
            run.step(Who::Cloud, &Step::Remove(file.to_string()));
            run.run_past_the_check();
            run.rest("the removal");
            let is_back = run.cloud_has(file, "own h00002");
            let is_here = run.device.local(file).exists();
            let case = format!("landed {it_landed}, comes back {comes_back}");
            assert_eq!(
                (is_back, is_here),
                (comes_back, comes_back),
                "{case}\n{:#?}",
                run.told
            );
        }
    }
}

/// The names of two files are swapped in the cloud and swapped back, with a scan in
/// between, and only then the first save lands over the newer one.
#[test]
#[cfg_attr(windows, ignore = "no number and no change time of a file there yet")]
fn the_newest_text_stays_when_its_file_loses_its_object_and_gets_it_back() {
    let mut wrong = String::new();
    let renames = |from: &str, to: &str| Step::Rename(from.to_string(), to.to_string());
    for (saved, other) in [
        ("src/main.rs", "src/util.rs"),
        ("src/util.rs", "src/main.rs"),
    ] {
        let (mut run, first) = with_a_newer_save_over_one_with_no_answer(saved);
        let object = run.drive.book().at(saved).expect("an object");
        let swap = |run: &mut Run| {
            run.step(Who::Cloud, &renames(other, "src/swap"));
            run.step(Who::Cloud, &renames(saved, other));
            run.step(Who::Cloud, &renames("src/swap", saved));
        };
        run.drive.gate.set_open(true);
        run.device.stop();
        swap(&mut run);
        let mut book = run.drive.book();
        book.feed_from = book.log.len();
        drop(book);
        run.start();
        // The scan sees the new names, and the daemon stops before anything comes down.
        let file = run.device.local(saved);
        let has_it = |run: &Run| {
            let row = run.device.runtime().state_db().sync_index(&file);
            row.expect("read").and_then(|row| row.remote_id) == Some(object.clone())
        };
        for _ in 0..4_000 {
            if !has_it(&run) {
                break;
            }
            if !run.grant(false) {
                run.tick(250);
            }
            run.tick(20);
        }
        assert!(!has_it(&run), "the scan sees the new names");
        assert_eq!(std::fs::read(&file).expect("the file"), b"own h00002");
        run.drive.gate.set_open(true);
        run.device.stop();
        swap(&mut run);
        run.drive.answer(&first);
        assert!(run.cloud_has(saved, "own h00001"), "over the newer one");
        let mut book = run.drive.book();
        book.feed_from = book.log.len();
        drop(book);
        run.start();
        run.run_past_the_check();
        run.rest("the end");
        let (here, there) = run.both_sides();
        for (side, files) in [("here", here), ("cloud", there)] {
            if !files.iter().any(|(_, body)| body == "own h00002") {
                for line in run.told.lock().expect("lines").iter() {
                    println!("{line}");
                }
                wrong += &format!("\n{saved} saved, {other}: {side}: {files:?}");
            }
        }
    }
    assert!(wrong.is_empty(), "{wrong}");
}

/// Another program puts a new object with the same text in the place of a file. The
/// user saves the file, gets no answer, and puts the old text back. The save lands
/// late, in the new object, and it is one that the user took back.
#[test]
#[cfg_attr(windows, ignore = "no number and no change time of a file there yet")]
fn a_save_that_the_user_took_back_does_not_come_late_into_a_new_object() {
    let (file, text) = ("src/util.rs", "own s00005");
    let mut run = Run::in_sync();
    run.step(Who::Cloud, &Step::Remove(file.to_string()));
    run.step(Who::Cloud, &write(file, text));
    run.run_for(30_000);
    let object = run.drive.book().at(file).expect("the new object");
    let save = format!("PATCH files/{object}");
    run.step(Who::Here, &write(file, "own h00001"));
    run.reaches(&save, None, 250);
    run.let_go(run.waiting(&save), Fault::Late(u64::MAX / 4));
    run.step(Who::Here, &write(file, text));
    run.run_for(60_000);
    let late = std::mem::take(&mut *run.drive.late.lock().expect("requests"));
    assert_eq!(late.len(), 1, "the save is still out");
    for (_, request) in &late {
        run.drive.answer(request);
    }
    run.rest("the late save");
    let (here, there) = run.both_sides();
    let wanted = (file.to_string(), text.to_string());
    for (side, files) in [("here", here), ("cloud", there)] {
        assert!(
            files.contains(&wanted),
            "{side}: {files:?}\n{:#?}",
            run.told
        );
    }
}

/// A save lost its answer and landed. Then another device gives that file the name of
/// another one. The object of the save is at the name of the other file now, and what it
/// holds is no late save there: it is the newest text of its own file. A scan finds the
/// two files under other names after a stop. The feed tells of the new name when the
/// user removed the saved file here in the meantime.
#[test]
#[cfg_attr(windows, ignore = "no number and no change time of a file there yet")]
fn a_save_at_the_name_of_another_file_in_the_cloud_is_no_late_save() {
    let mut wrong = String::new();
    let path = |name: &str| name.to_string();
    let renames = |from: &str, to: &str| Step::Rename(path(from), path(to));
    let [main, util, index] = ["src/main.rs", "src/util.rs", "lib/a/index.js"];
    for (saved, other, text_of_the_other, stops) in [
        (main, util, Some("own s00005"), true),
        (util, main, Some("own s00004"), true),
        (main, util, None, true),
        (main, index, None, false),
    ] {
        let mut run = Run::in_sync();
        let object = run.drive.book().at(saved).expect("an object");
        let save = format!("PATCH files/{object}");
        run.step(Who::Here, &write(saved, "own h00001"));
        run.reaches(&save, None, 250);
        run.let_go(run.waiting(&save), Fault::AnswerLost);
        // Without the word that the save landed, both sides changed since the last sync,
        // and the save gets a copy.
        let knows_it = saved == main;
        if knows_it {
            run.run_for(30_000);
        }
        if stops {
            run.drive.gate.set_open(true);
            run.device.stop();
        } else {
            run.reaches("GET changes", None, 250);
        }
        if text_of_the_other.is_some() {
            run.step(Who::Cloud, &renames(other, "src/swap"));
            run.step(Who::Cloud, &renames(saved, other));
            run.step(Who::Cloud, &renames("src/swap", saved));
        } else {
            run.step(Who::Cloud, &Step::Remove(path(other)));
            run.step(Who::Cloud, &renames(saved, other));
        }
        if stops {
            let mut book = run.drive.book();
            book.feed_from = book.log.len();
            drop(book);
            run.start();
        } else {
            run.step(Who::Here, &Step::Remove(path(saved)));
            let feed = run.waiting("GET changes");
            for _ in 0..10 {
                run.passes(2_000, &|ticket, _| ticket == feed);
            }
            let state_db = run.device.runtime().state_db();
            let row = state_db.sync_index(&run.device.local(saved)).expect("read");
            assert!(row.is_none(), "the feed comes after the removal");
            run.let_go(feed, Fault::None);
        }
        run.run_past_the_check();
        run.rest("the end");
        let mut faults = run.judge();
        if knows_it {
            faults.extend([saved, other].iter().flat_map(|name| run.copies_of(name)));
        }
        let mut wanted = vec![(other, "own h00001")];
        wanted.extend(text_of_the_other.map(|text| (saved, text)));
        let (here, there) = run.both_sides();
        for (side, files) in [("here", here), ("cloud", there)] {
            for (name, body) in &wanted {
                if !files.contains(&(name.to_string(), body.to_string())) {
                    faults.push(format!("{side}: no {body:?} at {name}: {files:?}"));
                }
            }
        }
        if !faults.is_empty() {
            for line in run.told.lock().expect("lines").iter() {
                println!("{line}");
            }
            wrong += &format!(
                "\n{saved} saved, {other}, swaps {}, stops {stops}: {faults:#?}",
                text_of_the_other.is_some()
            );
        }
    }
    assert!(wrong.is_empty(), "{wrong}");
}

/// The user gives a file another name, and the daemon stops before the answer of the
/// move. The user puts another file at the old name, and another device makes one there
/// too, with the old text. The row at the old name still tells of the object that moved,
/// so the text of the other device is no base of the file here. Both stay.
#[test]
#[cfg_attr(windows, ignore = "no number and no change time of a file there yet")]
fn a_file_at_the_old_name_of_a_move_goes_over_no_file_of_another_device() {
    let mut wrong = String::new();
    let [old, new] = ["src/main.rs", "moved.rs"];
    let text = "own s00004";
    for (the_other_removes_it, stops) in [(true, true), (false, false)] {
        let mut run = Run::in_sync();
        let object = run.drive.book().at(old).expect("an object");
        run.step(Who::Here, &Step::Rename(old.to_string(), new.to_string()));
        let moves = format!("PATCH files/{object}");
        run.reaches(&moves, None, 250);
        run.let_go(run.waiting(&moves), Fault::AnswerLost);
        if stops {
            run.drive.gate.set_open(true);
            run.device.stop();
        }
        run.step(Who::Here, &write(old, "own h00001"));
        if the_other_removes_it {
            run.step(Who::Cloud, &Step::Remove(new.to_string()));
        }
        run.step(Who::Cloud, &write(old, text));
        let theirs = run.drive.book().at(old).expect("the new object");
        assert_ne!(theirs, object);
        if stops {
            run.start();
        }
        run.run_past_the_check();
        run.rest("the end");
        let (here, there) = run.both_sides();
        let case = format!("removed there {the_other_removes_it}, stops {stops}");
        for (side, files) in [("here", &here), ("cloud", &there)] {
            let at_the_name = |(name, _): &&(String, String)| name.starts_with("src/main");
            let mut texts: Vec<_> = (files.iter().filter(at_the_name))
                .map(|(_, body)| body.as_str())
                .collect();
            texts.sort_unstable();
            if texts != ["own h00001", text] {
                for line in run.told.lock().expect("lines").iter() {
                    println!("{line}");
                }
                wrong += &format!("\n{case}: {side}: {files:?}");
            }
        }
    }
    assert!(wrong.is_empty(), "{wrong}");
}

/// The user saves, closes the lid, and goes on at another computer. The late save has
/// gone over the newer one by then, and the other computer builds on the older text.
/// Both the newest text and the newer save of this device stay.
#[test]
#[cfg_attr(windows, ignore = "no number and no change time of a file there yet")]
fn a_save_under_a_late_one_stays_when_another_device_goes_on() {
    let mut wrong = String::new();
    for stops in [false, true] {
        let mut run = Run::in_sync();
        let object = run.drive.book().at("src/main.rs").expect("an object");
        let change = format!("PATCH files/{object}");
        run.step(Who::Here, &write("src/main.rs", "own h00001"));
        assert!(run.run_up_to(&change, None, 250), "no upload");
        let upload = run.waiting(&change);
        run.let_go(upload, Fault::Late(60_000));
        let lands_at = run.device.now_ms + 60_000;
        run.step(Who::Here, &write("src/main.rs", "own h00002"));
        run.run_for(50_000);
        // The device sleeps, or it is off.
        if stops {
            run.drive.gate.set_open(true);
            run.device.stop();
        }
        run.drive.book().now_ms = lands_at;
        run.drive.do_what_is_late();
        run.drive.book().now_ms = lands_at + 30_000;
        run.drive.book().write(&object, b"own c00001".to_vec());
        run.device.now_ms = lands_at + 60_000;
        if stops {
            run.start();
        }
        run.run_past_the_check();
        run.rest("the end");
        let (here, there) = run.both_sides();
        for (side, files) in [("here", here), ("cloud", there)] {
            let of_it = files.iter().filter(|(name, _)| name.contains("main"));
            let of_it: Vec<(&str, &str)> = of_it
                .map(|(name, body)| (name.as_str(), body.as_str()))
                .collect();
            let is_right = matches!(
                of_it[..],
                [("src/main.rs", "own c00001"), (copy, "own h00002")]
                    if copy.starts_with("src/main~conflict-replaced-")
            );
            if !is_right {
                wrong += &format!("\nstops {stops}, {side}: {of_it:?}");
                if side == "here" {
                    wrong += &format!("\n{}", run.told.lock().expect("lines").join("\n"));
                }
            }
        }
    }
    assert!(wrong.is_empty(), "{wrong}");
}

/// Which answer comes first, and what the daemon reads before the other one.
#[derive(Clone, Copy, Debug)]
enum FirstAnswer {
    /// Both come before the next tick, so the move is known when the list is read.
    List,
    /// The list is read before the move is known.
    ListAndATick,
    /// The list shows the new name already.
    Move,
}

/// A scan asks for the list of a folder, and a rename of this device goes to the cloud
/// at the same moment. The list can show the old name after the rename is made. That
/// is no rename by another device: the entry keeps its new name here, also when an
/// older save of the file lands late in between, and the newer save stays.
#[test]
#[cfg_attr(windows, ignore = "no number and no change time of a file there yet")]
fn a_list_from_before_a_rename_of_this_device_does_not_take_it_back() {
    a_list_and_a_rename_of_this_device(Part::TierOne);
}

fn a_list_and_a_rename_of_this_device(part: Part) {
    // What is renamed, to what, the folder whose list is old, and whether a scan has
    // that list open too when a late save is in the object. A folder that goes into
    // another one waits for the scan that is in it, so no list of it is older.
    let renames = [
        ("src/main.rs", "src/other.rs", "src", true),
        ("src/main.rs", "src/Main.rs", "src", false),
        ("src/main.rs", "lib/main.rs", "src", false),
        ("src/main.rs", "lib/main.rs", "lib", false),
        ("src", "source", "", false),
        ("src", "source", "src", false),
        ("src", "Src", "", false),
    ];
    let answers = [
        FirstAnswer::List,
        FirstAnswer::ListAndATick,
        FirstAnswer::Move,
    ];
    let mut wrong = String::new();
    for (from, to, listed, also_late) in renames {
        for first in answers {
            for is_late in [true, false] {
                // Tier 1 runs the order in which the list is the older one.
                let is_in_tier_one = matches!(first, FirstAnswer::List);
                if part == Part::TierOne && !is_in_tier_one || is_late && !also_late {
                    continue;
                }
                let mut run = Run::in_sync();
                for line in run.a_list_meets_a_rename((from, to, listed), first, is_late) {
                    wrong += &format!(
                        "\n{from} to {to}, list of {listed:?}, first {first:?}, late save {is_late}: {line}"
                    );
                }
            }
        }
    }
    assert!(wrong.is_empty(), "{wrong}");
}

impl Run {
    /// Runs until the request `wanted` waits, and holds the last request `held` that
    /// came before it, or `first`. One that holds everything else up goes on after 40
    /// seconds.
    fn runs_up_to_with(&mut self, wanted: &str, held: &str, first: u64) -> Option<(u64, u64)> {
        let mut holds: Option<(u64, u32)> = Some((first, 0));
        let either = format!("{wanted}|{held}");
        for _ in 0..480 {
            let ticket = holds.map(|(ticket, _)| ticket);
            if self.let_others_go(ticket, Some(&either)) {
                let is_wanted = {
                    let state = self.drive.gate.state();
                    let mut waiting = state.waiting.iter();
                    waiting.any(|(_, one)| is_one_of(&one.label, wanted))
                };
                if is_wanted {
                    let wanted = self.waiting(wanted);
                    return match ticket {
                        Some(held) => Some((held, wanted)),
                        None => self.asked_next_to(wanted, held).map(|held| (held, wanted)),
                    };
                }
                if let Some(before) = ticket {
                    self.let_go(before, Fault::None);
                }
                holds = Some((self.waiting(held), 0));
                continue;
            }
            if self.waits_for_a_worker(ticket) {
                continue;
            }
            self.tick(250);
            if let Some((ticket, ticks)) = &mut holds {
                *ticks += 1;
                if *ticks == 160 {
                    let ticket = *ticket;
                    self.let_go(ticket, Fault::None);
                    holds = None;
                }
            }
        }
        None
    }

    /// The request `held` of a thread that began in the same tick as the one of `next_to`
    /// and gets to the gate later.
    fn asked_next_to(&mut self, next_to: u64, held: &str) -> Option<u64> {
        let until = std::time::Instant::now() + Duration::from_secs(10);
        loop {
            if self.let_others_go(Some(next_to), Some(held)) {
                return Some(self.waiting(held));
            }
            if !self.waits_for_a_worker_until(Some(next_to), until) {
                return None;
            }
        }
    }

    /// The answers of a list and of a move of this device come, `first` first.
    fn answers_come(&mut self, first: FirstAnswer, list: u64, moved: u64) {
        self.tell(format!("{first:?} answers first"));
        match first {
            FirstAnswer::List | FirstAnswer::ListAndATick => {
                self.let_go(list, Fault::None);
                if matches!(first, FirstAnswer::ListAndATick) {
                    self.tick(20);
                }
                self.let_go(moved, Fault::None);
            }
            FirstAnswer::Move => {
                self.let_go(moved, Fault::None);
                self.let_go(list, Fault::None);
            }
        }
    }

    /// What is wrong when `src/main.rs` is to be at `place` alone, on both sides.
    fn is_not_alone_at(&self, place: &str, body: &str) -> Vec<String> {
        let (here, there) = self.both_sides();
        let mut wrong = Vec::new();
        for (side, files) in [("here", here), ("cloud", there)] {
            let of_it = files.iter().filter(|(name, _)| {
                let name = name.to_lowercase();
                name.contains("main") || name.contains("other")
            });
            let of_it: Vec<(&str, &str)> = of_it
                .map(|(name, body)| (name.as_str(), body.as_str()))
                .collect();
            if of_it != [(place, body)] {
                wrong.push(format!("{side}: {of_it:?}"));
            }
        }
        wrong
    }

    /// See [`a_list_from_before_a_rename_of_this_device_does_not_take_it_back`]. Gives
    /// what is wrong.
    fn a_list_meets_a_rename(
        &mut self,
        (from, to, listed): (&str, &str, &str),
        first: FirstAnswer,
        is_late: bool,
    ) -> Vec<String> {
        let id_of = |run: &Self, path: &str| run.drive.book().at(path).expect("an object");
        let list = match listed {
            "" => "'id-vapor' in parents and trashed = false".to_string(),
            folder => format!("'{}' in parents and trashed = false", id_of(self, folder)),
        };
        let moved = id_of(self, from);
        let moved = format!("PATCH files/{moved} name|PATCH files/{moved} to");
        let rename = Step::Rename(from.to_string(), to.to_string());
        let place = match from {
            "src" => format!("{to}/main.rs"),
            _ => to.to_string(),
        };
        let (list, moved) = if is_late {
            let change = format!("PATCH files/{}", id_of(self, "src/main.rs"));
            self.step(Who::Here, &write("src/main.rs", "own h00001"));
            self.reaches(&change, None, 250);
            let upload = self.waiting(&change);
            self.let_go(upload, Fault::Late(60_000));
            let lands_at = self.device.now_ms + 60_000;
            self.step(Who::Here, &write("src/main.rs", "own h00002"));
            self.run_for(50_000);
            // The feed gives nothing before the rest has happened.
            self.drive.book().lag_ms = 8_000;
            self.drive.gate.set_open(true);
            self.device.stop();
            self.drive.book().now_ms = lands_at;
            self.drive.do_what_is_late();
            self.step(Who::Here, &rename);
            self.device.now_ms = lands_at;
            self.start();
            // The scan is asked for when the rename is on its way.
            self.reaches(&moved, None, 250);
            let moved = self.waiting(&moved);
            self.asks_for_a_scan();
            self.reaches(&list, Some(moved), 250);
            (self.waiting(&list), moved)
        } else {
            self.asks_for_a_scan();
            self.reaches(&list, None, 250);
            let open_list = self.waiting(&list);
            if to == "Src" {
                let third = "src-for-a-moment".to_string();
                self.step(Who::Here, &Step::Rename(from.to_string(), third.clone()));
                self.step(Who::Here, &Step::Rename(third, to.to_string()));
            } else {
                self.step(Who::Here, &rename);
            }
            match self.runs_up_to_with(&moved, &list, open_list) {
                Some(both) => both,
                None => return vec!["no list waits when the rename goes out".to_string()],
            }
        };
        let body = Self::bodies_at(&self.device.local(&place)).remove(0);
        let body = String::from_utf8(body).expect("text");
        self.answers_come(first, list, moved);
        self.run_past_the_check();
        self.rest("the end");
        // The judge asks for one more scan, which can repair what a list left out.
        let mut wrong = self.is_not_alone_at(&place, &body);
        wrong.extend(self.judge());
        wrong.extend(self.is_not_alone_at(&place, &body));
        let told = self.told.lock().expect("lines");
        let is_taken_back = |line: &&String| {
            line.contains("Renamed on this device")
                || line.contains("Renamed the local file")
                || line.contains("in work") && line.contains("ApplyRemoteDelete")
        };
        wrong.extend(told.iter().filter(is_taken_back).cloned());
        wrong
    }
}

/// A page of the feed is read, and it names an entry that this device renames before
/// the worker is through with the page. The page shows the old name. That is no rename
/// by another device either, and what that device saved still comes down.
#[test]
#[cfg_attr(windows, ignore = "no number and no change time of a file there yet")]
fn a_page_from_before_a_rename_of_this_device_does_not_take_it_back() {
    let mut wrong = String::new();
    for (from, to) in [
        ("src/main.rs", "src/other.rs"),
        ("src/main.rs", "lib/main.rs"),
        ("src", "source"),
        ("src", "lib/src"),
    ] {
        let mut run = Run::in_sync();
        // The worker looks up the folder of a file that it does not know yet.
        run.step(Who::Cloud, &write("fresh/deep/a.txt", "own c00001"));
        let object = run.drive.book().at(from).expect("an object");
        run.drive.book().note(&object);
        run.reaches("GET changes", None, 250);
        let of_the_page = "name = 'fresh'";
        run.reaches(of_the_page, None, 250);
        let look = run.waiting(of_the_page);
        run.step(Who::Here, &Step::Rename(from.to_string(), to.to_string()));
        let moved = format!("PATCH files/{object} name|PATCH files/{object} to");
        run.reaches(&moved, Some(look), 250);
        let moved = run.waiting(&moved);
        run.let_go(moved, Fault::None);
        // The rename is known before the worker goes on.
        let is_known = |run: &Run| {
            let told = run.told.lock().expect("lines");
            told.iter()
                .any(|line| line.contains("Moved the cloud object"))
        };
        for _ in 0..240 {
            if is_known(&run) {
                break;
            }
            run.let_others_go(Some(look), None);
            if !run.waits_for_a_worker(Some(look)) {
                run.tick(250);
            }
        }
        assert!(is_known(&run), "{from} to {to}: the rename has no answer");
        run.tick(250);
        run.let_go(look, Fault::None);
        run.run_past_the_check();
        run.rest("the end");
        for line in run.judge() {
            wrong += &format!("\n{from} to {to}: {line}");
        }
        let told = run.told.lock().expect("lines").clone();
        for line in told
            .iter()
            .filter(|line| line.contains("Renamed on this device"))
        {
            wrong += &format!("\n{from} to {to}: {line}");
        }
    }
    assert!(wrong.is_empty(), "{wrong}");
}

/// Another device moves a file into another folder and makes a new file at the old
/// name. The scan asks for the lists of both folders, and follows the move by the first
/// one. The second list is older than that, and it shows the new file: it comes down
/// with this scan. The feed says nothing in all that time.
#[test]
#[cfg_attr(windows, ignore = "no number and no change time of a file there yet")]
fn a_new_file_at_the_old_name_of_a_moved_one_comes_down_with_the_same_scan() {
    let mut run = Run::in_sync();
    run.reaches("GET changes", None, 250);
    let feed = run.waiting("GET changes");
    let old = Run::bodies_at(&run.device.local("src/main.rs")).remove(0);
    run.step(
        Who::Cloud,
        &Step::Rename("src/main.rs".to_string(), "lib/moved.rs".to_string()),
    );
    run.step(Who::Cloud, &write("src/main.rs", "own c00001"));
    run.asks_for_a_scan();
    for _ in 0..160 {
        run.let_others_go(Some(feed), None);
        if !run.waits_for_a_worker(Some(feed)) {
            run.tick(250);
        }
    }
    let here = |name: &str| std::fs::read(run.device.local(name)).unwrap_or_default();
    assert_eq!(here("lib/moved.rs"), old);
    assert_eq!(String::from_utf8_lossy(&here("src/main.rs")), "own c00001");
}

/// A package tool gives each file one date. One file takes the place of another
/// one of the same size, and the folder above gets another name before Vapor
/// looks. The cloud gets the content that is there now.
#[test]
#[cfg_attr(windows, ignore = "no number and no change time of a file there yet")]
fn a_file_of_the_same_size_and_date_goes_up_when_its_folder_gets_another_name() {
    let mut wrong = String::new();
    for step_ms in [20, 1_000] {
        let mut run = Run::in_sync();
        let rename = |from: &str, to: &str| Step::Rename(from.to_string(), to.to_string());
        run.step(Who::Here, &rename("lib/a/index.js", "lib/b/index.js"));
        run.step(Who::Here, &rename("lib", "lib-new"));
        run.tick(step_ms);
        for line in run.judge() {
            wrong += &format!("\nfirst tick after {step_ms} ms: {line}");
        }
    }
    assert!(wrong.is_empty(), "{wrong}");
}

/// A tool writes into a file and gives it its old date again, and the folder
/// gets another name before Vapor looks at the file. Only the event of the write
/// says that the content is another one.
#[test]
#[cfg_attr(windows, ignore = "no number and no change time of a file there yet")]
fn a_write_that_keeps_the_date_goes_up_when_its_folder_gets_another_name() {
    let mut wrong = String::new();
    for between_ms in [0, 6_000] {
        for step_ms in [20, 1_000] {
            let mut run = Run::in_sync();
            let (path, body) = ("src/util.rs".to_string(), "own h00001".to_string());
            run.step(Who::Here, &Step::WriteInto { path, body });
            if between_ms > 0 {
                run.tick(between_ms);
            }
            let rename = Step::Rename("src".to_string(), "src-new".to_string());
            run.step(Who::Here, &rename);
            run.tick(step_ms);
            for line in run.judge() {
                wrong += &format!("\n{between_ms} ms, then {step_ms} ms: {line}");
            }
        }
    }
    assert!(wrong.is_empty(), "{wrong}");
}

/// The same write in a folder that took the name of another one, as a package
/// tool does it, and then the folder above gets another name. The row of the
/// file is where its folder was when it went up, and it moves along with that
/// folder. Nothing at the path of the write says where the row is.
#[test]
#[cfg_attr(windows, ignore = "no number and no change time of a file there yet")]
fn a_write_that_keeps_the_date_goes_up_when_its_folder_took_a_name() {
    a_write_with_the_old_date_goes_up_when_its_folder_took_a_name(Part::TierOne);
}

fn a_write_with_the_old_date_goes_up_when_its_folder_took_a_name(part: Part) {
    let path = |name: &str| name.to_string();
    let mut wrong = String::new();
    for old_stays in [true, false] {
        let times = [(0, 0), (250, 0), (0, 250), (3_000, 0), (0, 3_000)];
        for (case, (before_ms, after_ms)) in times.into_iter().enumerate() {
            if !part.takes(case, 2) {
                continue;
            }
            let mut run = Run::in_sync();
            for name in ["index.js", "package.json"] {
                let new = Step::Write {
                    path: format!("lib/b.new/{name}"),
                    body: path("own h00001"),
                    at_one_time: true,
                };
                run.step(Who::Here, &new);
            }
            run.rest("the new folder");
            run.step(Who::Here, &Step::Rename(path("lib/b"), path("lib/b.old")));
            run.rest("the old folder");
            let swap = Step::Rename(path("lib/b.new"), path("lib/b"));
            run.step(Who::Here, &swap);
            if !old_stays {
                run.step(Who::Here, &Step::Remove(path("lib/b.old")));
            }
            if before_ms > 0 {
                run.tick(before_ms);
            }
            let (file, body) = (path("lib/b/index.js"), path("own h00002"));
            run.step(Who::Here, &Step::WriteInto { path: file, body });
            if after_ms > 0 {
                run.tick(after_ms);
            }
            let above = Step::Rename(path("lib"), path("lib-new"));
            run.step(Who::Here, &above);
            run.tick(1_000);
            for line in run.judge() {
                wrong += &format!("\n{old_stays}, {before_ms} ms, {after_ms} ms: {line}");
            }
        }
    }
    assert!(wrong.is_empty(), "{wrong}");
}

/// A folder gives way to a new one of its name. The save at the new path waits, and so
/// does the removal at the old one, which has to go first. Gives both requests. `None`
/// when Vapor takes the new file for a renamed one: then the removal waits for it.
fn a_removal_next_to_a_save(order: u64) -> Option<(Run, u64, u64)> {
    let path = |name: &str| name.to_string();
    let mut run = Run::in_sync_after(order);
    run.step(Who::Here, &write("lib/b.new/index.js", "own h00001"));
    run.rest("the new folder");
    let object = |path: &str| run.drive.book().at(path).expect("the object");
    let (old, new) = (object("lib/b/index.js"), object("lib/b.new/index.js"));
    for step in [
        Step::Rename(path("lib/b"), path("lib/b.old")),
        Step::Rename(path("lib/b.new"), path("lib/b")),
        Step::Remove(path("lib/b.old")),
    ] {
        run.step(Who::Here, &step);
    }
    let save = format!("PATCH files/{old}");
    run.reaches(&save, None, 250);
    let held = run.waiting(&save);
    let removal = format!("PATCH files/{new} into the trash");
    let comes = run.run_up_to(&removal, Some(held), 250);
    comes
        .then(|| run.waiting(&removal))
        .map(|gone| (run, held, gone))
}

/// Vapor removes a file at its old path in the cloud, and the answer is lost.
/// Before it asks again, the cloud folder gets its new name in one move, and the
/// row of the file goes along. The object is in the trash by the request of this
/// device, so nobody removed the file here.
#[test]
#[cfg_attr(windows, ignore = "no number and no change time of a file there yet")]
fn a_removal_with_a_lost_answer_takes_no_file_that_moved() {
    let path = |name: &str| name.to_string();
    let mut wrong = String::new();
    for step_ms in [250, 1_000, 3_000] {
        let mut orders = 1..=20;
        let found = orders.find_map(a_removal_next_to_a_save);
        let (mut run, held, gone) = found.expect("an order with both requests");
        run.step(Who::Here, &Step::Rename(path("lib"), path("lib-new")));
        run.let_go(gone, Fault::AnswerLost);
        run.let_go(held, Fault::NotMade);
        run.tick(step_ms);
        for line in run.judge() {
            wrong += &format!("\n{step_ms} ms: {line}");
        }
    }
    assert!(wrong.is_empty(), "{wrong}");
}

/// A removal of this device lands late. Before that, another device saved the file,
/// and Vapor saw it and brought the new version down. The object is in the trash by
/// the request of this device, so the new version stays on both sides.
#[test]
#[cfg_attr(windows, ignore = "no number and no change time of a file there yet")]
fn a_late_removal_takes_no_version_that_came_after_its_look() {
    let mut wrong = String::new();
    // The device can sleep while the request waits to go out.
    for (step_ms, hours, late_ms) in [
        (250, 0, 40_000),
        (1_000, 0, 40_000),
        (250, 72, 2_000),
        (250, 72, 6_000),
    ] {
        let mut run = Run::in_sync();
        let object = run.drive.book().at("src/main.rs").expect("the object");
        run.step(Who::Here, &Step::Remove("src/main.rs".to_string()));
        let removal = format!("PATCH files/{object} into the trash");
        run.reaches(&removal, None, step_ms);
        run.sleeps_for(hours * 3_600_000);
        run.step(Who::Cloud, &write("src/main.rs", "own c00001"));
        run.let_go(run.waiting(&removal), Fault::Late(late_ms));
        for line in run.judge() {
            wrong += &format!("\n{step_ms} ms, {hours} h, {late_ms} ms late: {line}");
        }
    }
    assert!(wrong.is_empty(), "{wrong}");
}

/// A large file goes up in two requests. Each one can get lost, lose its answer, or be
/// late, with a new save right after it. The newest text is up at the end, and each
/// request of an upload is there.
#[test]
#[cfg_attr(windows, ignore = "no number and no change time of a file there yet")]
fn a_file_that_goes_up_in_parts_is_there_after_each_fault() {
    let mut wrong = String::new();
    for (request, saves_again) in [(0, false), (0, true), (1, false), (1, true)] {
        for fault in [Fault::NotMade, Fault::AnswerLost, Fault::Late(6_000)] {
            let mut run = Run::in_sync();
            run.drive.book().in_parts = true;
            run.restart();
            run.rest("the start");
            let object = run.drive.book().at("src/main.rs").expect("the object");
            let opens = format!("PATCH files/{object}");
            let labels = [opens.clone(), format!("{opens} the content")];
            run.step(Who::Here, &write("src/main.rs", "own h00001"));
            run.reaches(&labels[request], None, 250);
            run.let_go(run.waiting(&labels[request]), fault);
            if saves_again {
                run.step(Who::Here, &write("src/main.rs", "own h00002"));
            }
            let case = format!("request {request}, {fault:?}, again: {saves_again}");
            for line in run.judge() {
                wrong += &format!("\n{case}: {line}");
            }
            let newest = if saves_again {
                "own h00002"
            } else {
                "own h00001"
            };
            let files = run.drive.book().files();
            let is_up = |(path, body): &(String, Vec<u8>)| {
                path == "src/main.rs" && body == newest.as_bytes()
            };
            if !files.iter().any(is_up) {
                wrong += &format!("\n{case}: {files:?}");
            }
        }
    }
    assert!(wrong.is_empty(), "{wrong}");
}

/// A file with two objects under one name, after a late move, and the two requests that
/// clean up: the removal at the old name, which has looked, and the check for doubles.
struct TwoObjects {
    run: Run,
    removal: u64,
    check: u64,
    objects: [String; 2],
}

/// The user moves a file to another folder. The answer of the move is lost, and the
/// device sleeps until each wait is over. The removal at the old name looks at the
/// object there, and the upload at the new name makes a second one. Then Google Drive
/// makes the move after all. `None` when the threads go in another order.
fn two_objects_after_a_late_move(order: u64) -> Option<TwoObjects> {
    let path = |name: &str| name.to_string();
    let mut run = Run::in_sync_after(order);
    run.step(Who::Here, &write("new/package.json", "own h00001"));
    run.rest("the file");
    let first = run.drive.book().at("new/package.json").expect("the object");
    let to = Step::Rename(path("new/package.json"), path("lib/package.json"));
    run.step(Who::Here, &to);
    let moves = format!("PATCH files/{first} to");
    run.reaches(&moves, None, 250);
    // It lands only when the test says so.
    run.let_go(run.waiting(&moves), Fault::Late(u64::MAX / 4));
    run.sleeps_for(600_000);
    // The removal holds the old name, so the upload passes over the object there.
    let look = format!("GET files/{first}");
    if !run.run_up_to(&look, None, 250) {
        return None;
    }
    let held = run.waiting(&look);
    if !run.run_up_to("POST files name package.json", Some(held), 250) {
        return None;
    }
    run.let_go(held, Fault::None);
    let removal = format!("PATCH files/{first} into the trash");
    if !run.run_up_to(&removal, None, 250) {
        return None;
    }
    let removal = run.waiting(&removal);
    // The next poll of the feed looks for doubles. It is no worker of the pool.
    let by_name = "and name = 'package.json' and trashed = false";
    let check = (0..20).find_map(|_| {
        if !run.run_up_to(by_name, Some(removal), 250) {
            return None;
        }
        let (ticket, is_the_check) = {
            let state = run.drive.gate.state();
            let asks = |(ticket, one): &(&u64, &Waiting)| {
                **ticket != removal && is_one_of(&one.label, by_name)
            };
            let one = state.waiting.iter().find(asks);
            one.map(|(ticket, one)| (*ticket, !one.of_the_pool))?
        };
        if !is_the_check {
            run.let_go(ticket, Fault::None);
        }
        is_the_check.then_some(ticket)
    })?;
    let second = run.drive.book().at("lib/package.json")?;
    let late = std::mem::take(&mut *run.drive.late.lock().expect("requests"));
    late.iter()
        .for_each(|(_, request)| _ = run.drive.answer(request));
    Some(TwoObjects {
        run,
        removal,
        check,
        objects: [first, second],
    })
}

/// The removal at the old name and the check for doubles each take one of the two
/// objects. One of them stays, whichever goes first, also when the answer of the removal
/// is lost, or the daemon ends right after it.
#[test]
#[cfg_attr(windows, ignore = "no number and no change time of a file there yet")]
fn a_file_with_two_objects_after_a_late_move_keeps_one() {
    let mut wrong = String::new();
    for clean_up_first in [false, true] {
        for (fault, crashes) in [
            (Fault::None, false),
            (Fault::AnswerLost, false),
            (Fault::None, true),
        ] {
            let mut orders = 1..=20;
            let found = orders.find_map(two_objects_after_a_late_move);
            let found = found.expect("an order with two objects");
            let (mut run, removal, check) = (found.run, found.removal, found.check);
            if clean_up_first {
                run.let_go(check, Fault::None);
                for _ in 0..80 {
                    run.let_others_go(Some(removal), None);
                    let is_gone = |id: &String| run.drive.book().is_in_the_trash(id);
                    if found.objects.iter().any(is_gone) {
                        break;
                    }
                    run.tick(250);
                }
            }
            run.let_go(removal, fault);
            if crashes {
                run.restart();
            }
            let mut lines = run.judge();
            // Two objects with one name and the same text lose nothing.
            let (here, there) = run.both_sides();
            for (side, files) in [("here", here), ("cloud", there)] {
                let file = ("lib/package.json".to_string(), "own h00001".to_string());
                if !files.contains(&file) {
                    lines.push(format!("{side}: {files:?}"));
                }
            }
            for line in lines {
                let case = format!("clean-up first: {clean_up_first}, {fault:?}, crash: {crashes}");
                wrong += &format!("\n{case}: {line}");
            }
        }
    }
    assert!(wrong.is_empty(), "{wrong}");
}

/// Vapor moves a folder into another one, and Google Drive makes that late. Until then
/// the user turned the two around, so the late move would put the folder into itself.
/// Google Drive refuses that, and all files stay.
#[test]
#[cfg_attr(windows, ignore = "no number and no change time of a file there yet")]
fn a_late_move_of_a_folder_into_itself_changes_nothing() {
    let path = |name: &str| name.to_string();
    let mut run = Run::in_sync();
    let object = run.drive.book().at("lib/a").expect("the folder");
    run.step(Who::Here, &Step::Rename(path("lib/a"), path("src/h0")));
    let moves = format!("PATCH files/{object} to");
    run.reaches(&moves, None, 250);
    // It lands only when the test says so.
    run.let_go(run.waiting(&moves), Fault::Late(u64::MAX / 4));
    run.sleeps_for(600_000);
    run.step(Who::Here, &Step::Rename(path("src/h0"), path("lib/a")));
    run.step(Who::Here, &Step::Rename(path("src"), path("lib/a/src")));
    run.run_for(120_000);
    let late = std::mem::take(&mut *run.drive.late.lock().expect("requests"));
    late.iter()
        .for_each(|(_, request)| _ = run.drive.answer(request));
    let writes = run.drive.book().writes.clone();
    let is_refused = |line: &String| line.starts_with("refused");
    assert!(writes.iter().any(is_refused), "{writes:#?}");
    let wrong = run.judge();
    assert!(wrong.is_empty(), "{wrong:#?}");
}

/// The user moves a folder, or a file, into another folder. In the moment when the
/// request goes out, another device replaces that other folder with a new one, and saves
/// a file that moves. The move lands in the old folder, which is in the trash by then.
/// Nobody removed the save, so it stays, and the move of the user is made.
#[test]
#[cfg_attr(windows, ignore = "no number and no change time of a file there yet")]
fn what_moves_into_a_folder_that_leaves_takes_no_save_along() {
    let mut wrong = String::new();
    let path = |name: &str| name.to_string();
    for (from, to) in [("lib/a", "src/h0"), ("lib/a/index.js", "src/h0.js")] {
        for fault in [Fault::None, Fault::AnswerLost, Fault::Late(6_000)] {
            for saves_first in [false, true] {
                let mut run = Run::in_sync();
                let object = run.drive.book().at(from).expect("the object");
                run.step(Who::Here, &Step::Rename(path(from), path(to)));
                let moves = format!("PATCH files/{object} to");
                run.reaches(&moves, None, 250);
                let save = write("lib/a/index.js", "own c00001");
                if saves_first {
                    run.step(Who::Cloud, &save);
                }
                run.step(Who::Cloud, &write("src.new/package.json", "own c00002"));
                run.step(Who::Cloud, &Step::Rename(path("src"), path("src.old")));
                run.step(Who::Cloud, &Step::Rename(path("src.new"), path("src")));
                run.step(Who::Cloud, &Step::Remove(path("src.old")));
                if !saves_first {
                    run.step(Who::Cloud, &save);
                }
                run.let_go(run.waiting(&moves), fault);
                let lines = run.judge();
                let case = format!("{from}, {fault:?}, saves first {saves_first}");
                for line in lines
                    .iter()
                    .filter(|line| line.starts_with("LOST") || line.starts_with("DIFF"))
                {
                    wrong += &format!("\n{case}: {}", line.lines().next().unwrap_or_default());
                }
                // The file itself has a newer save. Whether it keeps its old name then
                // depends on what this device hears of first.
                let is_moved = run.drive.book().at(to) == Some(object);
                if !is_moved && !from.ends_with(".js") {
                    wrong += &format!("\n{case}: it is not at {to}");
                }
            }
        }
    }
    assert!(wrong.is_empty(), "{wrong}");
}

/// The user moves a folder, or a file, into another folder, and the answer of the move
/// does not come. The user takes it out again to a third place, and removes the other
/// folder. The first move lands only after that, in the folder that is in the trash.
/// Nobody removed what moved, so it stays.
#[test]
#[cfg_attr(windows, ignore = "no number and no change time of a file there yet")]
fn a_late_move_into_a_folder_in_the_trash_takes_nothing_along() {
    let mut wrong = String::new();
    let path = |name: &str| name.to_string();
    for (from, to, last) in [
        ("lib/b", "src/h0", "lib/c"),
        ("lib/b/index.js", "src/h0.js", "lib/c.js"),
    ] {
        for stops in [false, true] {
            let mut run = Run::in_sync();
            let object = run.drive.book().at(from).expect("the object");
            run.step(Who::Here, &Step::Rename(path(from), path(to)));
            let moves = format!("PATCH files/{object} to");
            run.reaches(&moves, None, 250);
            // It lands only when the test says so.
            run.let_go(run.waiting(&moves), Fault::Late(u64::MAX / 4));
            if stops {
                run.restart();
            }
            run.step(Who::Here, &Step::Rename(path(to), path(last)));
            run.run_for(60_000);
            run.step(Who::Here, &Step::Remove(path("src")));
            run.run_for(120_000);
            let case = format!("{from}, stops {stops}");
            let there = run.drive.book().at(last) == Some(object.clone());
            let gone = run.drive.book().at("src").is_none();
            if !there || !gone {
                wrong += &format!("\n{case}: NOT FORCED, there {there}, gone {gone}");
                continue;
            }
            run.tell("THE FIRST MOVE LANDS".to_string());
            let late = std::mem::take(&mut *run.drive.late.lock().expect("requests"));
            assert_eq!(late.len(), 1);
            late.iter()
                .for_each(|(_, request)| _ = run.drive.answer(request));
            let lines = run.judge();
            for line in lines
                .iter()
                .filter(|line| line.starts_with("LOST") || line.starts_with("DIFF"))
            {
                wrong += &format!("\n{case}: {}", line.lines().next().unwrap_or_default());
            }
            if run.drive.book().at(last) != Some(object) || !run.device.local(last).exists() {
                wrong += &format!("\n{case}: it is not at {last}");
            }
        }
    }
    assert!(wrong.is_empty(), "{wrong}");
}

/// What moves, where to, and whether the index has its id.
const WHAT_MOVES: [(&str, &str, bool); 4] = [
    ("lib/a", "src/h0", true),
    ("lib/a/index.js", "src/h0.js", true),
    ("lib", "src/h0", true),
    ("lib", "src/h0", false),
];

/// A device in sync. `lib` holds only folders, so some orders of the first sync leave it
/// with no id in the index until the next scan. The engine knows it by its files then.
fn in_sync_where_the_index_has(an_id: bool, name: &str) -> Run {
    (1..=200)
        .map(Run::in_sync_after)
        .find(|run| the_index_has_an_id(run, name) == an_id)
        .expect("a first sync that leaves it so")
}

fn the_index_has_an_id(run: &Run, name: &str) -> bool {
    let state_db = run.device.runtime().state_db();
    let here = run.device.local(name);
    let folder = state_db.synced_folder_id(&here).expect("read");
    let file = state_db.sync_index(&here).expect("read");
    folder.is_some() || file.is_some_and(|row| row.remote_id.is_some())
}

/// The daemon ends in the moment when the request of a move went out, and Google Drive
/// makes the move after the next start. By then another device saved something in what
/// moves, and removed the folder that the move names. The start knows the move, and the
/// save stays.
#[test]
#[cfg_attr(windows, ignore = "no number and no change time of a file there yet")]
fn a_late_move_takes_no_save_along_when_the_daemon_ends_in_that_moment() {
    let mut wrong = String::new();
    let path = |name: &str| name.to_string();
    for (from, to, has_an_id) in WHAT_MOVES {
        for end in ["a crash", "a crash after one tick", "a quit"] {
            let mut run = in_sync_where_the_index_has(has_an_id, from);
            let object = run.drive.book().at(from).expect("the object");
            run.step(Who::Here, &Step::Rename(path(from), path(to)));
            let moves = format!("PATCH files/{object} to");
            run.reaches(&moves, None, 250);
            assert_eq!(the_index_has_an_id(&run, from), has_an_id, "{from}");
            run.step(Who::Cloud, &write("lib/a/index.js", "own c00001"));
            run.step(Who::Cloud, &Step::Remove(path("src")));
            run.let_go(run.waiting(&moves), Fault::Late(6_000));
            match end {
                "a crash after one tick" => _ = run.tick(20),
                "a quit" => run.quits(),
                _ => {}
            }
            run.restart();
            for line in run.judge() {
                wrong += &format!("\n{from}, has an id {has_an_id}, {end}: {line}");
            }
        }
    }
    assert!(wrong.is_empty(), "{wrong}");
}

/// The tick that puts a move on record cannot be saved, as on a full drive. The start
/// after that knows nothing of the move, so its request did not go out.
#[test]
#[cfg_attr(windows, ignore = "no number and no change time of a file there yet")]
fn a_move_leaves_only_when_a_tick_saved_its_record() {
    let path = |name: &str| name.to_string();
    for (from, to, has_an_id) in WHAT_MOVES {
        let mut run = in_sync_where_the_index_has(has_an_id, from);
        let object = run.drive.book().at(from).expect("the object");
        let prefix = constants::state::MOVE_ASKED_KEY_PREFIX;
        let record = constants::state::request_on_record_key(prefix, &object);
        let state_db = run.device.running().runtime.state_db_mut();
        state_db.fail_the_commit_that_writes(&record);
        run.step(Who::Here, &Step::Rename(path(from), path(to)));
        let moves = format!("PATCH files/{object} to");
        let is_not_saved = (0..240).any(|_| {
            assert!(!run.let_others_go(None, Some(&moves)), "{from}: it is out");
            let tick = std::panic::AssertUnwindSafe(|| run.tick(250));
            std::panic::catch_unwind(tick).is_err()
        });
        assert!(is_not_saved, "{from}: no tick puts the move on record");
        run.waits_for_a_worker(None);
        assert!(!run.let_others_go(None, Some(&moves)), "{from}: it is out");
    }
}

/// Google Drive carries out the one request that is on its way.
fn what_was_late_lands(run: &mut Run) {
    run.tell("WHAT WAS LATE LANDS".to_string());
    let late = std::mem::take(&mut *run.drive.late.lock().expect("requests"));
    assert_eq!(late.len(), 1);
    (late.iter()).for_each(|(_, request)| _ = run.drive.answer(request));
}

/// It lands only when the test says so ([`what_was_late_lands`]).
const ON_ITS_WAY: Fault = Fault::Late(u64::MAX / 4);

/// What is not on both sides with this text.
fn not_on_both_sides(run: &Run, files: &[(&str, &str)]) -> String {
    let book = run.drive.book();
    let there = |name: &str| {
        let id = book.at(name)?;
        Some(book.objects[&id].body.clone())
    };
    let here = |name: &str| std::fs::read(run.device.local(name)).ok();
    let is_wrong = |(name, text): &&(&str, &str)| {
        [there(name), here(name)]
            != [Some(text.as_bytes()), Some(text.as_bytes())].map(|text| text.map(<[u8]>::to_vec))
    };
    (files.iter().filter(is_wrong))
        .map(|(name, _)| format!("{name}: there {:?}, here {:?}; ", there(name), here(name)))
        .collect()
}

/// What is wrong when the file at `path` is not the cloud object `id` on both sides: an
/// object that gets another name is no removal and a new file.
fn not_the_object(run: &Run, path: &str, id: &str) -> String {
    let row = (run.device.runtime().state_db()).sync_index(&run.device.local(path));
    let here = row.expect("read").and_then(|row| row.remote_id);
    let there = run.drive.book().at(path);
    match here.as_deref() == Some(id) && there.as_deref() == Some(id) {
        true => String::new(),
        false => format!("{path} is not {id}: here {here:?}, there {there:?}"),
    }
}

/// The user moves a folder into another one, and the answer of the move does not come.
/// Then the other folder gets a new name here, so Vapor moves the first one again and
/// removes the folder at the old name. The first move lands only after that, and takes
/// the folder into the one that is in the trash. Nobody removed what is in it.
#[test]
#[cfg_attr(windows, ignore = "no number and no change time of a file there yet")]
fn a_late_move_into_a_folder_that_is_gone_takes_no_file_along() {
    let mut wrong = String::new();
    let path = |name: &str| name.to_string();
    for sleeps in [true, false] {
        let mut run = Run::in_sync();
        let object = run.drive.book().at("lib/b").expect("the folder");
        run.step(Who::Here, &Step::Rename(path("lib/b"), path("src/h0")));
        let moves = format!("PATCH files/{object} to");
        run.reaches(&moves, None, 250);
        run.let_go(run.waiting(&moves), ON_ITS_WAY);
        if sleeps {
            run.sleeps_for(600_000);
        }
        run.step(Who::Here, &Step::Rename(path("src"), path("src-h1")));
        run.run_for(120_000);
        what_was_late_lands(&mut run);
        let lines = run.judge();
        for line in lines {
            wrong += &format!("\nsleeps {sleeps}: {line}");
        }
    }
    assert!(wrong.is_empty(), "{wrong}");
}

/// The same first move, and the next one gets its answer. The user removes the folder
/// after that, or another device does, and makes a new one with that name. Then the first
/// move brings the old one back, and with it the files that went with it. The first look
/// comes before these are back, or after it. Nobody removed what is in the new one.
#[test]
#[cfg_attr(windows, ignore = "no number and no change time of a file there yet")]
fn a_folder_that_a_late_move_brings_back_takes_no_name_away() {
    let mut wrong = String::new();
    let path = |name: &str| name.to_string();
    for (by_the_user, lands_after_ms) in [(false, 0), (true, 0), (true, 2_000), (true, 4_000)] {
        let who = || if by_the_user { Who::Here } else { Who::Cloud };
        let mut run = Run::in_sync();
        let object = run.drive.book().at("lib/b").expect("the folder");
        let file = run.drive.book().at("lib/b/index.js").expect("the file");
        run.step(Who::Here, &Step::Rename(path("lib/b"), path("src/h0")));
        let moves = format!("PATCH files/{object} to");
        run.reaches(&moves, None, 250);
        run.let_go(run.waiting(&moves), ON_ITS_WAY);
        run.run_for(60_000);
        assert_eq!(run.drive.book().at("src/h0"), Some(object.clone()));
        run.step(who(), &Step::Remove(path("src/h0")));
        run.run_for(60_000);
        assert!(run.drive.book().is_in_the_trash(&object));
        run.step(who(), &write("src/h0/new.txt", "own n00001"));
        run.run_for(60_000 + lands_after_ms);
        what_was_late_lands(&mut run);
        let mut lines = run.judge();
        lines.push(not_on_both_sides(&run, &[("src/h0/new.txt", "own n00001")]));
        let copy = run.drive.book().path_of(&object).unwrap_or_default();
        if !copy.starts_with("src/h0~conflict-replaced") {
            lines.push(format!("the old folder is at {copy:?}"));
        }
        lines.push(not_the_object(&run, &format!("{copy}/index.js"), &file));
        for line in lines.iter().filter(|line| !line.is_empty()) {
            wrong += &format!("\nby the user {by_the_user}, {lands_after_ms} ms: {line}");
        }
    }
    assert!(wrong.is_empty(), "{wrong}");
}

/// The same with a file: the user removes it, and makes a new one with that name. The
/// old one comes back as a copy next to it.
#[test]
#[cfg_attr(windows, ignore = "no number and no change time of a file there yet")]
fn a_file_that_a_late_move_brings_back_takes_no_name_away() {
    let mut run = Run::in_sync();
    let path = |name: &str| name.to_string();
    let object = run.drive.book().at("lib/b/index.js").expect("the file");
    run.step(
        Who::Here,
        &Step::Rename(path("lib/b/index.js"), path("src/h0.js")),
    );
    let moves = format!("PATCH files/{object} to");
    run.reaches(&moves, None, 250);
    run.let_go(run.waiting(&moves), ON_ITS_WAY);
    run.run_for(60_000);
    assert_eq!(run.drive.book().at("src/h0.js"), Some(object));
    run.step(Who::Here, &Step::Remove(path("src/h0.js")));
    run.run_for(60_000);
    run.step(Who::Here, &write("src/h0.js", "own h00001"));
    run.run_for(60_000);
    what_was_late_lands(&mut run);
    assert_eq!(run.judge(), Vec::<String>::new());
    let wrong = not_on_both_sides(&run, &[("src/h0.js", "own h00001")]);
    assert!(wrong.is_empty(), "{wrong}");
}

/// What a move put into a folder in the trash goes home, and in that moment the folder at
/// home goes to the trash too. Nobody removed the save that is in it.
#[test]
#[cfg_attr(windows, ignore = "no number and no change time of a file there yet")]
fn a_folder_that_leaves_during_the_way_home_takes_no_save_along() {
    let mut wrong = String::new();
    let path = |name: &str| name.to_string();
    for (from, to) in [("lib/a", "src/h0"), ("lib/a/index.js", "src/h0.js")] {
        for fault in [Fault::None, Fault::AnswerLost, Fault::Late(6_000)] {
            let mut run = Run::in_sync();
            let object = run.drive.book().at(from).expect("the object");
            run.step(Who::Here, &Step::Rename(path(from), path(to)));
            let moves = format!("PATCH files/{object} to");
            run.reaches(&moves, None, 250);
            run.step(Who::Cloud, &write("lib/a/index.js", "own c00001"));
            run.step(Who::Cloud, &Step::Remove(path("src")));
            run.let_go(run.waiting(&moves), Fault::AnswerLost);
            run.reaches(&moves, None, 250);
            run.step(Who::Cloud, &Step::Remove(path("lib")));
            run.let_go(run.waiting(&moves), fault);
            for line in run.judge() {
                wrong += &format!("\n{from}, {fault:?}: {line}");
            }
        }
    }
    assert!(wrong.is_empty(), "{wrong}");
}

/// The way home gets no answer, and Vapor makes it again. The user moves the folder on,
/// and removes the one that was its home. The first way home lands after that. Nobody
/// removed what moved, so it stays where the user has it.
#[test]
#[cfg_attr(windows, ignore = "no number and no change time of a file there yet")]
fn a_late_way_home_takes_nothing_along() {
    let mut run = Run::in_sync();
    let path = |name: &str| name.to_string();
    let object = run.drive.book().at("lib/a").expect("the folder");
    run.step(Who::Here, &Step::Rename(path("lib/a"), path("src/h0")));
    let moves = format!("PATCH files/{object} to");
    run.reaches(&moves, None, 250);
    run.step(Who::Cloud, &write("lib/a/index.js", "own c00001"));
    run.step(Who::Cloud, &write("src.new/package.json", "own c00002"));
    run.step(Who::Cloud, &Step::Rename(path("src"), path("src.old")));
    run.step(Who::Cloud, &Step::Rename(path("src.new"), path("src")));
    run.step(Who::Cloud, &Step::Remove(path("src.old")));
    run.let_go(run.waiting(&moves), Fault::AnswerLost);
    run.reaches(&moves, None, 250);
    run.let_go(run.waiting(&moves), ON_ITS_WAY);
    run.run_for(120_000);
    // It came home, and the move of the user took it on.
    assert_eq!(run.drive.book().at("src/h0"), Some(object.clone()));
    run.step(Who::Here, &Step::Rename(path("src/h0"), path("docs")));
    run.run_for(60_000);
    assert_eq!(run.drive.book().at("docs"), Some(object.clone()));
    run.step(Who::Here, &Step::Remove(path("lib")));
    run.run_for(120_000);
    assert_eq!(run.drive.book().at("lib"), None);
    what_was_late_lands(&mut run);
    assert_eq!(run.judge(), Vec::<String>::new());
    assert_eq!(run.drive.book().at("docs"), Some(object));
    let wrong = not_on_both_sides(&run, &[("docs/index.js", "own c00001")]);
    assert!(wrong.is_empty(), "{wrong}");
}

/// Google Drive is busy when the object goes home, for a minute or for longer. Once it
/// works again, what moved comes out of the trash with the save in it.
#[test]
#[cfg_attr(windows, ignore = "no number and no change time of a file there yet")]
fn a_way_home_outlasts_a_cloud_that_is_busy() {
    let mut wrong = String::new();
    let path = |name: &str| name.to_string();
    for (from, to, busy_ms) in [
        ("lib/a", "src/h0", 60_000),
        ("lib/a", "src/h0", 900_000),
        ("lib/a/index.js", "src/h0.js", 90_000),
        ("lib/a/index.js", "src/h0.js", 900_000),
    ] {
        let mut run = Run::in_sync();
        let object = run.drive.book().at(from).expect("the object");
        run.step(Who::Here, &Step::Rename(path(from), path(to)));
        let moves = format!("PATCH files/{object} to");
        run.reaches(&moves, None, 250);
        run.step(Who::Cloud, &write("lib/a/index.js", "own c00001"));
        run.step(Who::Cloud, &Step::Remove(path("src")));
        run.let_go(run.waiting(&moves), Fault::AnswerLost);
        let until = run.device.now_ms + busy_ms;
        while run.device.now_ms < until {
            if run.run_up_to(&moves, None, 1_000) {
                run.let_go(run.waiting(&moves), Fault::Busy);
            }
        }
        // The next try comes after at most as long as it was busy.
        run.run_for(busy_ms + 60_000);
        for line in run.judge() {
            wrong += &format!("\n{from}, busy for {busy_ms} ms: {line}");
        }
    }
    assert!(wrong.is_empty(), "{wrong}");
}

/// The device is away for more than a day after the answer was lost. When it is back, the
/// look at the object works, and the first reads of the folder at home fail. The object
/// comes home all the same.
#[test]
#[cfg_attr(windows, ignore = "no number and no change time of a file there yet")]
fn a_way_home_after_a_day_away_outlasts_a_read_that_fails() {
    let mut wrong = String::new();
    let path = |name: &str| name.to_string();
    for (from, to) in [("lib/a", "src/h0"), ("lib/a/index.js", "src/h0.js")] {
        for fault in [Fault::NotMade, Fault::Busy] {
            let mut run = Run::in_sync();
            let object = run.drive.book().at(from).expect("the object");
            let home = format!("GET files/{}", run.drive.book().objects[&object].parent);
            run.step(Who::Here, &Step::Rename(path(from), path(to)));
            let moves = format!("PATCH files/{object} to");
            run.reaches(&moves, None, 250);
            run.step(Who::Cloud, &write("lib/a/index.js", "own c00001"));
            run.step(Who::Cloud, &Step::Remove(path("src")));
            run.let_go(run.waiting(&moves), Fault::AnswerLost);
            run.sleeps_for(40 * 3_600_000);
            let mut failed = 0;
            while failed < 6 && run.run_up_to(&home, None, 1_000) {
                run.let_go(run.waiting(&home), fault);
                failed += 1;
            }
            assert!(failed > 0, "nothing asks for the folder at home");
            run.run_for(120_000);
            for line in run.judge() {
                wrong += &format!("\n{from}, {fault:?}: {line}");
            }
        }
    }
    assert!(wrong.is_empty(), "{wrong}");
}

/// The request of a move waits while the device sleeps for more than a day. It goes out
/// after that and gets its answer, but its folder went to the trash in the meantime. The
/// question about that folder fails, and so do the first reads of the way home.
#[test]
#[cfg_attr(windows, ignore = "no number and no change time of a file there yet")]
fn a_move_that_a_sleep_cut_off_takes_no_save_along() {
    let mut run = Run::in_sync();
    let path = |name: &str| name.to_string();
    let object = run.drive.book().at("lib/a").expect("the folder");
    let [old, home] = ["src", "lib"].map(|name| {
        let id = run.drive.book().at(name).expect("the folder");
        format!("GET files/{id}")
    });
    run.step(Who::Here, &Step::Rename(path("lib/a"), path("src/h0")));
    let moves = format!("PATCH files/{object} to");
    run.reaches(&moves, None, 250);
    let ticket = run.waiting(&moves);
    run.step(Who::Cloud, &write("src.new/package.json", "own c00002"));
    run.step(Who::Cloud, &Step::Rename(path("src"), path("src.old")));
    run.step(Who::Cloud, &Step::Rename(path("src.new"), path("src")));
    run.step(Who::Cloud, &Step::Remove(path("src.old")));
    run.step(Who::Cloud, &write("lib/a/index.js", "own c00001"));
    run.sleeps_for(30 * 3_600_000);
    run.let_go(ticket, Fault::None);
    run.reaches(&old, None, 250);
    run.let_go(run.waiting(&old), Fault::NotMade);
    for _ in 0..6 {
        run.reaches(&home, None, 1_000);
        run.let_go(run.waiting(&home), Fault::NotMade);
    }
    run.run_for(120_000);
    assert_eq!(run.judge(), Vec::<String>::new());
}

/// A late move brings an old folder back while the device sleeps for more than a day. When
/// it is back, the move to the name of a copy asks if that name is free, and gets no
/// answer. The new folder keeps its name and its file.
#[test]
#[cfg_attr(windows, ignore = "no number and no change time of a file there yet")]
fn an_old_folder_that_comes_back_during_a_sleep_takes_no_name_away() {
    let mut run = Run::in_sync();
    let path = |name: &str| name.to_string();
    let object = run.drive.book().at("lib/b").expect("the folder");
    run.step(Who::Here, &Step::Rename(path("lib/b"), path("src/h0")));
    let moves = format!("PATCH files/{object} to");
    run.reaches(&moves, None, 250);
    run.let_go(run.waiting(&moves), ON_ITS_WAY);
    run.run_for(60_000);
    run.step(Who::Here, &Step::Remove(path("src/h0")));
    run.run_for(60_000);
    run.step(Who::Here, &write("src/h0/new.txt", "own n00001"));
    run.run_for(60_000);
    run.sleeps_for(30 * 3_600_000);
    what_was_late_lands(&mut run);
    // The look asks first, and then the move to that name does.
    let asks = "name = 'h0~conflict-replaced-";
    for fault in [Fault::None, Fault::NotMade] {
        run.reaches(asks, None, 1_000);
        run.let_go(run.waiting(asks), fault);
    }
    run.run_for(120_000);
    assert_eq!(run.judge(), Vec::<String>::new());
    let wrong = not_on_both_sides(&run, &[("src/h0/new.txt", "own n00001")]);
    assert!(wrong.is_empty(), "{wrong}");
}

/// The first move of an object gets no answer, and the second one gets its answer. The
/// first one lands right behind it, in a folder in the trash, before Vapor knows whether
/// the folder of the second one is still there. A page of the feed shows the object in
/// that moment, and the feed does not show it again.
#[test]
#[cfg_attr(windows, ignore = "no number and no change time of a file there yet")]
fn a_move_that_lands_right_behind_a_newer_one_takes_no_save_along() {
    let mut wrong = String::new();
    let path = |name: &str| name.to_string();
    for (from, to) in [("lib/a", "src/h0"), ("lib/a/index.js", "src/h0.js")] {
        for feed_is_lost in [false, true] {
            let mut run = Run::in_sync();
            let object = run.drive.book().at(from).expect("the object");
            run.step(Who::Here, &Step::Rename(path(from), path(to)));
            let moves = format!("PATCH files/{object} to");
            run.reaches(&moves, None, 250);
            let first = run.waiting(&moves);
            run.step(Who::Cloud, &write("src.new/package.json", "own c00002"));
            run.step(Who::Cloud, &Step::Rename(path("src"), path("src.old")));
            run.step(Who::Cloud, &Step::Rename(path("src.new"), path("src")));
            run.step(Who::Cloud, &Step::Remove(path("src.old")));
            run.let_go(first, ON_ITS_WAY);
            let new = run.drive.book().at("src").expect("the new folder");
            let to_the_new_one = format!("{moves} {new}");
            run.reaches(&to_the_new_one, None, 1_000);
            run.let_go(run.waiting(&to_the_new_one), Fault::None);
            assert_eq!(run.drive.book().at(to), Some(object));
            let asks = "mimeType = 'application/vnd.google-apps.folder' and ((";
            run.reaches(asks, None, 250);
            let held = run.waiting(asks);
            let saved = match to.ends_with(".js") {
                true => path(to),
                false => format!("{to}/index.js"),
            };
            run.step(Who::Cloud, &write(&saved, "own c00001"));
            what_was_late_lands(&mut run);
            if feed_is_lost {
                let mut book = run.drive.book();
                book.feed_from = book.log.len();
            }
            // The second page is asked for when the first one is worked.
            for _ in 0..2 {
                run.reaches("GET changes", Some(held), 1_000);
                run.let_go(run.waiting("GET changes"), Fault::None);
            }
            run.let_go(held, Fault::None);
            run.run_for(120_000);
            for line in run.judge() {
                wrong += &format!("\n{from}, the feed is lost {feed_is_lost}: {line}");
            }
        }
    }
    assert!(wrong.is_empty(), "{wrong}");
}

/// The first of many tries of a move is the one that Google Drive has in hand. It lands
/// when the user has the folder at another place, in a folder that is in the trash.
#[test]
#[cfg_attr(windows, ignore = "no number and no change time of a file there yet")]
fn the_first_of_many_tries_of_a_move_takes_nothing_along() {
    let mut run = Run::in_sync();
    let path = |name: &str| name.to_string();
    let object = run.drive.book().at("lib/b").expect("the folder");
    run.step(Who::Here, &Step::Rename(path("lib/b"), path("src/h0")));
    let moves = format!("PATCH files/{object} to");
    run.reaches(&moves, None, 250);
    run.let_go(run.waiting(&moves), ON_ITS_WAY);
    for _ in 0..6 {
        run.reaches(&moves, None, 1_000);
        run.let_go(run.waiting(&moves), Fault::NotMade);
    }
    run.run_for(600_000);
    run.step(Who::Here, &Step::Rename(path("src/h0"), path("lib/c")));
    run.run_for(60_000);
    run.step(Who::Here, &Step::Remove(path("src")));
    run.run_for(120_000);
    assert_eq!(run.drive.book().at("lib/c"), Some(object.clone()));
    what_was_late_lands(&mut run);
    assert_eq!(run.judge(), Vec::<String>::new());
    assert_eq!(run.drive.book().at("lib/c"), Some(object));
}

/// Another device of the user has the late move. Its old folder is back at the name of a
/// new one for a moment, with a file that somebody had removed from it, and then it gets
/// the name of a copy. This device follows: the files of the new folder stay, and the
/// old folder is one more.
#[test]
#[cfg_attr(windows, ignore = "no number and no change time of a file there yet")]
fn an_old_folder_that_another_device_brings_back_for_a_moment_takes_no_file_away() {
    let mut wrong = String::new();
    for moment_ms in [2_000, 10_000, 60_000] {
        let mut run = Run::in_sync();
        run.step(Who::Cloud, &write("zz-old/old.txt", "own c00001"));
        run.rest("the old folder");
        let old = run.drive.book().at("zz-old").expect("the old folder");
        let file = run.drive.book().at("zz-old/old.txt").expect("its file");
        run.step(Who::Cloud, &Step::Remove("zz-old".to_string()));
        run.rest("it is gone");
        run.step(Who::Here, &write("lib/fresh/a.txt", "own h00001"));
        run.rest("the new folder");
        let names = |parent: Option<String>, name: &str| {
            let mut book = run.drive.book();
            for each in book.tree(&old) {
                let object = book.objects.get_mut(&each).expect("an object");
                object.trashed = false;
                if each == old {
                    object.name = name.to_string();
                    object.parent = parent.clone().unwrap_or(object.parent.clone());
                }
            }
            book.note_tree(&old);
            book.note_the_places();
        };
        let lib = run.drive.book().at("lib");
        names(lib, "fresh");
        run.run_for(moment_ms);
        let names = |name: &str| {
            let mut book = run.drive.book();
            book.objects.get_mut(&old).expect("it").name = name.to_string();
            book.note(&old);
            book.note_the_places();
        };
        names("fresh~conflict-replaced-1");
        let mut lines = run.judge();
        let kept = [
            ("lib/fresh/a.txt", "own h00001"),
            ("lib/fresh~conflict-replaced-1/old.txt", "own c00001"),
        ];
        lines.push(not_on_both_sides(&run, &kept));
        lines.push(not_the_object(&run, kept[1].0, &file));
        for line in lines.iter().filter(|line| !line.is_empty()) {
            wrong += &format!("\nafter {moment_ms} ms: {line}");
        }
    }
    assert!(wrong.is_empty(), "{wrong}");
}

/// What the model says of a folder that comes out of the trash, as Google Drive was
/// measured (`docs/architecture/provider-onboarding.md`): a file that went by a request of
/// its own comes back one to two seconds after the folder. A new name for a folder that
/// is not in the trash brings nothing back.
#[test]
fn a_folder_out_of_the_trash_brings_its_removed_files_back() {
    let run = Run::in_sync();
    let (folder, file) = {
        let book = run.drive.book();
        (book.at("lib/b"), book.at("lib/b/LICENSE"))
    };
    let (folder, file) = (folder.expect("the folder"), file.expect("the file"));
    let ask = |id: &str, body: Value| {
        let answer = run.drive.answer(&HttpRequest {
            method: "PATCH",
            url: format!("{API}files/{id}?fields=id"),
            headers: Vec::new(),
            body: Arc::new(body.to_string().into_bytes()),
        });
        assert_eq!(answer.status, 200);
    };
    let is_there_after = |ms: u64| {
        run.drive.book().now_ms += ms;
        run.drive.do_what_is_late();
        !run.drive.book().is_in_the_trash(&file)
    };
    ask(&file, json!({"trashed": true}));
    ask(&folder, json!({"name": "c", "trashed": false}));
    assert!(!is_there_after(10_000), "the folder was not in the trash");
    ask(&folder, json!({"trashed": true}));
    is_there_after(10_000);
    ask(&folder, json!({"trashed": false}));
    assert!(!is_there_after(1_000));
    assert!(is_there_after(1_000));
}

/// The move of a folder, or of a file, landed in a folder in the trash, and its answer is
/// lost. Before Vapor looks for the object, another device removes the folder where it
/// belongs, or puts something else at its name there. The object holds a save that nobody
/// removed, so it stays, and nothing else goes for it.
#[test]
#[cfg_attr(windows, ignore = "no number and no change time of a file there yet")]
fn what_comes_home_finds_its_folder_gone_or_its_name_taken() {
    let mut wrong = String::new();
    let path = |name: &str| name.to_string();
    for (from, to, takes_the_name) in [
        ("lib/a", "src/h0", "lib/a/other.txt"),
        ("lib/a/index.js", "src/h0.js", "lib/a/index.js"),
    ] {
        for is_gone in [true, false] {
            let mut run = Run::in_sync();
            let object = run.drive.book().at(from).expect("the object");
            run.step(Who::Here, &Step::Rename(path(from), path(to)));
            let moves = format!("PATCH files/{object} to");
            run.reaches(&moves, None, 250);
            run.step(Who::Cloud, &write("lib/a/index.js", "own c00001"));
            run.step(Who::Cloud, &Step::Remove(path("src")));
            run.let_go(run.waiting(&moves), Fault::AnswerLost);
            match is_gone {
                true => run.step(Who::Cloud, &Step::Remove(path("lib"))),
                false => run.step(Who::Cloud, &write(takes_the_name, "own c00002")),
            }
            let lines = run.judge();
            let case = format!("{from}, its folder is gone {is_gone}");
            for line in lines {
                wrong += &format!("\n{case}: {line}");
            }
        }
    }
    assert!(wrong.is_empty(), "{wrong}");
}

/// A move of this device lands, and its answer is lost. Then another device gives the
/// folder another name, and replaces nothing. What moved is in that folder on both
/// sides, and no folder comes back at the old name, also when this device looks only
/// after a sleep.
#[test]
#[cfg_attr(windows, ignore = "no number and no change time of a file there yet")]
fn what_moves_into_a_folder_that_gets_another_name_goes_along() {
    let mut wrong = String::new();
    let path = |name: &str| name.to_string();
    for (from, to, last) in [
        ("lib/a", "src/h0", "src-c1/h0"),
        ("lib/a/index.js", "src/h0.js", "src-c1/h0.js"),
    ] {
        for sleeps in [false, true] {
            let mut run = Run::in_sync();
            let object = run.drive.book().at(from).expect("the object");
            run.step(Who::Here, &Step::Rename(path(from), path(to)));
            let moves = format!("PATCH files/{object} to");
            run.reaches(&moves, None, 250);
            run.let_go(run.waiting(&moves), Fault::AnswerLost);
            run.step(Who::Cloud, &Step::Rename(path("src"), path("src-c1")));
            if sleeps {
                run.sleeps_for(600_000);
            }
            run.run_for(90_000);
            let blocked = run.device.runtime().state_db().blocked_depth();
            let mut lines = run.judge();
            if blocked.expect("blocked") > 0 {
                lines.push("work ran out of tries for this".to_string());
            }
            let book = run.drive.book();
            if book.at(last) != Some(object) || !run.device.local(last).exists() {
                lines.push(format!("{last} is not there"));
            }
            if book.at("src").is_some() || run.device.local("src").exists() {
                lines.push("the old name is back".to_string());
            }
            drop(book);
            for line in lines {
                wrong += &format!("\n{from}, sleeps {sleeps}: {line}");
            }
        }
    }
    assert!(wrong.is_empty(), "{wrong}");
}

/// The same late removal, and the daemon ends in the moment when its request went out.
/// After the start, Vapor knows that it asked for the removal, and the new version of
/// the other device stays.
#[test]
#[cfg_attr(windows, ignore = "no number and no change time of a file there yet")]
fn a_late_removal_takes_no_new_version_when_the_daemon_ends_in_that_moment() {
    let mut wrong = String::new();
    for end in ["a crash", "a crash after one tick", "a quit"] {
        for step_ms in [250, 1_000] {
            let mut run = Run::in_sync();
            let object = run.drive.book().at("src/main.rs").expect("the object");
            run.step(Who::Here, &Step::Remove("src/main.rs".to_string()));
            let removal = format!("PATCH files/{object} into the trash");
            run.reaches(&removal, None, step_ms);
            run.step(Who::Cloud, &write("src/main.rs", "own c00001"));
            run.let_go(run.waiting(&removal), Fault::Late(6_000));
            match end {
                "a crash after one tick" => _ = run.tick(20),
                "a quit" => run.quits(),
                _ => {}
            }
            run.restart();
            for line in run.judge() {
                wrong += &format!("\n{end}, {step_ms} ms: {line}");
            }
        }
    }
    assert!(wrong.is_empty(), "{wrong}");
}

/// The device sleeps for more than a day when a removal is about to go out. The
/// request goes out after that, its answer is lost, and Google Drive makes it later,
/// maybe only after the next scan. The user has the file again before that. Nobody
/// removed that one, so it stays, also when the daemon stops before the answer, and
/// when the outcome of the upload of the file was never known.
#[test]
#[cfg_attr(windows, ignore = "no number and no change time of a file there yet")]
fn a_file_put_back_after_a_removal_that_went_out_a_day_later_stays() {
    let mut wrong = String::new();
    for (is_known, stops) in [(true, false), (true, true), (false, false), (false, true)] {
        // The second scan runs a quarter of an hour after the first one.
        for (late_ms, step_ms) in [(60_000, 250), (60_000, 1_000), (3_000_000, 1_000)] {
            let mut run = Run::in_sync();
            run.step(Who::Here, &write("fresh.txt", "own h00001"));
            let upload = "POST files name fresh.txt";
            run.reaches(upload, None, step_ms);
            if is_known {
                run.let_go(run.waiting(upload), Fault::None);
                run.rest("the upload");
            } else {
                run.let_go(run.waiting(upload), Fault::AnswerLost);
            }
            let object = run.drive.book().at("fresh.txt").expect("the object");
            run.step(Who::Here, &Step::Remove("fresh.txt".to_string()));
            let removal = format!("PATCH files/{object} into the trash");
            let case =
                format!("known: {is_known}, stops: {stops}, {late_ms} ms late, {step_ms} ms");
            run.reaches(&removal, None, step_ms);
            run.sleeps_for(30 * 3_600_000);
            run.let_go(run.waiting(&removal), Fault::Late(late_ms));
            run.step(Who::Here, &write("fresh.txt", "own h00001"));
            if stops {
                run.restart();
            }
            // The late removal lands in this time. A step reads both sides, so an hour
            // goes by in steps of a minute.
            let step_ms = (late_ms / 50).max(6_000);
            for _ in 0..=late_ms / step_ms {
                run.let_others_go(None, None);
                run.tick(step_ms);
            }
            run.rest("the file that is back");
            run.asks_for_a_scan();
            for _ in 0..5 {
                run.let_others_go(None, None);
                run.tick(6_000);
            }
            for line in run.judge() {
                wrong += &format!("\n{case}: {line}");
            }
        }
    }
    assert!(wrong.is_empty(), "{wrong}");
}

/// The same write, and another device saved the file: its version is on its way
/// down. Both versions stay.
#[test]
#[cfg_attr(windows, ignore = "no number and no change time of a file there yet")]
fn a_write_that_keeps_the_date_stays_next_to_a_version_that_comes_down() {
    let mut wrong = String::new();
    for ticks in [0, 3] {
        for step_ms in [20, 1_000] {
            let mut run = Run::in_sync();
            run.step(Who::Cloud, &write("src/util.rs", "own c00001"));
            let held = run.run_until_it_comes_down("src/util.rs");
            let (path, body) = ("src/util.rs".to_string(), "own h00001".to_string());
            run.step(Who::Here, &Step::WriteInto { path, body });
            for _ in 0..ticks {
                run.let_others_go(Some(held), None);
                run.tick(step_ms);
            }
            for line in run.judge() {
                wrong += &format!("\n{ticks} ticks of {step_ms} ms: {line}");
            }
        }
    }
    assert!(wrong.is_empty(), "{wrong}");
}

/// Google Drive has two files with one name. The user removes the folder and
/// puts a copy of it in its place, and the daemon stops between the request of
/// the removal and its record. The file that the user put back stays, next to
/// the other one of the cloud.
#[test]
#[cfg_attr(windows, ignore = "no number and no change time of a file there yet")]
fn a_file_put_back_after_a_removal_with_no_record_stays() {
    let mut wrong = String::new();
    for (twin, step_ms) in [(true, 250), (true, 1_000), (false, 250), (false, 1_000)] {
        let mut run = Run::in_sync();
        let (path, body) = ("src/main.rs".to_string(), "own c00001".to_string());
        if twin {
            let (path, body) = (path.clone(), body.clone());
            run.step(Who::Cloud, &Step::WriteNextTo { path, body });
        }
        let copy = Step::Copy("src".to_string(), "backup".to_string());
        run.step(Who::Here, &copy);
        run.rest("the copy");
        let object = run.drive.book().at("src/main.rs").expect("an object");
        run.step(Who::Here, &Step::Remove("src".to_string()));
        let removal = format!("PATCH files/{object} into the trash");
        run.reaches(&removal, None, step_ms);
        // The stop lets the request go, and nothing reads its answer.
        run.step(Who::Here, &Step::Restart);
        let back = Step::Rename("backup".to_string(), "src".to_string());
        run.step(Who::Here, &back);
        if !twin {
            // Another device makes a file with that name in that moment.
            run.step(Who::Cloud, &write(&path, &body));
        }
        for line in run.judge() {
            wrong += &format!("\ntwin {twin}, {step_ms} ms: {line}");
        }
    }
    assert!(wrong.is_empty(), "{wrong}");
}

/// The removal of a file gets no answer, and the user makes a new file at the name. While
/// that one goes up, the removal lands, and another device gives an equal file of its own
/// that name. The feed is late. That comes at each request of the upload in turn: at the
/// look of its plan, at its begin, at the last look before it sends, and when the save
/// itself is about to land. Both files stay each time.
#[test]
#[cfg_attr(windows, ignore = "no number and no change time of a file there yet")]
fn an_upload_takes_no_equal_file_that_came_while_it_was_on_its_way() {
    const FILE: &str = "lib/b/LICENSE";
    let path = |name: &str| name.to_string();
    let mut wrong = String::new();
    let mut moments = Vec::new();
    loop {
        let mut run = Run::in_sync();
        let text = String::from_utf8(Run::bodies_at(&run.device.local(FILE)).remove(0));
        let text = text.expect("text");
        let old = run.drive.book().at(FILE).expect("the object");
        run.step(Who::Here, &Step::Remove(path(FILE)));
        let removal = format!("PATCH files/{old} into the trash");
        run.reaches(&removal, None, 250);
        run.let_go(run.waiting(&removal), Fault::Late(u64::MAX / 4));
        run.drive.book().lag_ms = 60_000;
        run.step(Who::Here, &write(FILE, "own h00001"));
        // The first `moments` requests go, and the next one waits.
        let save = format!("PATCH files/{old}");
        let mut left = moments.len();
        let (held, is_the_last) = loop {
            let next = (run.drive.gate.state().waiting.iter().next())
                .map(|(ticket, one)| (*ticket, one.label.clone()));
            match next {
                Some((_, label)) if label.ends_with(&save) => break (label, true),
                Some((_, label)) if left == 0 => break (label, false),
                Some((ticket, _)) => {
                    run.let_go(ticket, Fault::None);
                    left -= 1;
                }
                None if run.waits_for_a_worker(None) => {}
                None => _ = run.tick(250),
            }
        };
        let late = std::mem::take(&mut *run.drive.late.lock().expect("requests"));
        late.iter()
            .for_each(|(_, request)| _ = run.drive.answer(request));
        let between = path("lib/a/LICENSE-moves");
        let to_between = Step::Rename(path("lib/a/LICENSE"), between.clone());
        run.step(Who::Cloud, &to_between);
        run.step(Who::Cloud, &Step::Rename(between, path(FILE)));
        let mut lines = run.judge();
        let (here, there) = run.both_sides();
        for (side, files) in [("here", here), ("cloud", there)] {
            for wanted in ["own h00001", &text] {
                let is_it = |(name, body): &(String, String)| {
                    name.starts_with("lib/b/LICENSE") && body == wanted
                };
                if !files.iter().any(is_it) {
                    lines.push(format!("{side}, no {wanted:?}: {files:?}"));
                }
            }
        }
        for line in lines {
            wrong += &format!("\nat request {}, {held}: {line}", moments.len());
        }
        moments.push((held, format!("GET files/{old}")));
        if is_the_last {
            break;
        }
    }
    let looks = (moments.iter()).filter(|(held, look)| is_one_of(held, look));
    assert!(
        looks.count() > 1,
        "not at each look at the object: {moments:?}"
    );
    assert!(wrong.is_empty(), "{wrong}");
}

/// The same crash when a folder goes, and another device puts a file into the folder in
/// that moment. Nobody removed that file.
#[test]
#[cfg_attr(windows, ignore = "no number and no change time of a file there yet")]
fn a_late_removal_of_a_folder_takes_no_new_file_when_the_daemon_ends_in_that_moment() {
    let mut wrong = String::new();
    for end in ["a crash", "a crash after one tick", "no end"] {
        for late_ms in [None, Some(6_000)] {
            let mut run = Run::in_sync();
            let object = run.drive.book().at("lib/a").expect("the folder");
            run.step(Who::Here, &Step::Remove("lib/a".to_string()));
            let removal = format!("PATCH files/{object} into the trash");
            run.reaches(&removal, None, 250);
            run.step(Who::Cloud, &write("lib/a/new.txt", "own c00001"));
            let fault = late_ms.map_or(Fault::AnswerLost, Fault::Late);
            run.let_go(run.waiting(&removal), fault);
            if end == "a crash after one tick" {
                run.tick(20);
            }
            if end != "no end" {
                run.restart();
            }
            for line in run.judge() {
                wrong += &format!("\n{end}, {late_ms:?}: {line}");
            }
        }
    }
    assert!(wrong.is_empty(), "{wrong}");
}

/// The user removes a file, and another device gives it another name or folder between
/// the look of the removal and its request. The file stays in the cloud under its new
/// name and comes down here, as it does when the new name comes first. A folder above
/// it with another name keeps its files in the same folder, so the removal holds.
#[test]
#[cfg_attr(windows, ignore = "no number and no change time of a file there yet")]
fn a_removal_takes_no_file_that_got_another_name_since_its_look() {
    let mut wrong = String::new();
    for (from, to, now_at, stays) in [
        ("src/main.rs", "src/kept.rs", "src/kept.rs", true),
        ("src/main.rs", "lib/kept.rs", "lib/kept.rs", true),
        ("src", "src-new", "src-new/main.rs", false),
    ] {
        for is_lost in [false, true] {
            let mut run = Run::in_sync();
            let object = run.drive.book().at("src/main.rs").expect("the object");
            run.step(Who::Here, &Step::Remove("src/main.rs".to_string()));
            let removal = format!("PATCH files/{object} into the trash");
            run.reaches(&removal, None, 250);
            run.step(Who::Cloud, &Step::Rename(from.to_string(), to.to_string()));
            let fault = match is_lost {
                true => Fault::AnswerLost,
                false => Fault::None,
            };
            run.let_go(run.waiting(&removal), fault);
            let mut lines = run.judge();
            let (here, there) = run.both_sides();
            for (side, files) in [("here", here), ("cloud", there)] {
                if files.iter().any(|(name, _)| name == now_at) != stays {
                    lines.push(format!("{side}: {files:?}"));
                }
            }
            for line in lines {
                wrong += &format!("\n{to}, lost: {is_lost}: {line}");
            }
        }
    }
    assert!(wrong.is_empty(), "{wrong}");
}

/// How long one run can take. The longest ones take some seconds.
const NO_END: Duration = Duration::from_secs(120);

/// The runs that go on: which thread, since when, the words, and what happened.
type Runs = Mutex<BTreeMap<u64, (std::time::Instant, String, Told)>>;

/// Runs the plans of `next` on some threads until it has no more. Gives how many
/// ran, and the red ones: the words of the plan, and all that happened in it. A
/// second run of the same words can have another order, because the threads of
/// the daemon take part.
///
/// A run with no end is red too. Its thread stays behind, and a new one takes its place.
fn red_runs(
    threads: u64,
    next: impl Fn(u64) -> Option<Plan> + Send + Sync + 'static,
) -> (u64, Vec<String>) {
    red_runs_of(threads, NO_END, next, run)
}

/// See [`red_runs`]. `run` runs one plan, and `no_end` is how long that can take.
fn red_runs_of(
    threads: u64,
    no_end: Duration,
    next: impl Fn(u64) -> Option<Plan> + Send + Sync + 'static,
    run: fn(&Plan, Told) -> Ran,
) -> (u64, Vec<String>) {
    let late = std::env::var(LATE).is_ok();
    let red: Arc<Mutex<Red>> = Arc::default();
    let counts: Arc<[AtomicU64; 2]> = Arc::default();
    let moves: Arc<[AtomicU64; 3]> = Arc::default();
    let (runs, next): (Arc<Runs>, _) = (Arc::default(), Arc::new(next));
    let (ended, ends) = std::sync::mpsc::channel();
    let starts = |worker: u64| {
        let (red, counts, runs) = (red.clone(), counts.clone(), runs.clone());
        let moves = moves.clone();
        let (next, ended) = (next.clone(), ended.clone());
        std::thread::spawn(move || {
            while let Some(plan) = next(counts[0].fetch_add(1, Ordering::Relaxed)) {
                counts[1].fetch_add(1, Ordering::Relaxed);
                let told: Told = Arc::default();
                let since = std::time::Instant::now();
                let goes_on = (since, plan.to_string(), told.clone());
                runs.lock().expect("runs").insert(worker, goes_on);
                let (wrong, told) = run(&plan, told);
                // How many folders the runs listed, how many runs kept two versions of a file,
                // and how many times.
                let lists = |line: &&String| {
                    line.contains("GET files 'id-")
                        && line.contains("' in parents and trashed = false")
                };
                let listed = told.iter().filter(lists).count() as u64;
                // How many runs gave a file the object of another one, in milliards.
                if number(BACKUPS).is_some() {
                    let shape = told.iter().find(|line| line.starts_with("SHAPE"));
                    if let Some(shape) = shape {
                        let took = told.iter().filter(|line| line.starts_with("TAKES"));
                        let took: Vec<&str> = took
                            .map(|line| line.split(": another one ").last().unwrap_or_default())
                            .collect();
                        println!("\n{shape} took {took:?} of {plan}");
                    }
                }
                let traded = told.iter().any(|line| line.starts_with("TRADED"));
                if traded {
                    println!("\nTRADED {plan}");
                }
                let listed = listed + u64::from(traded) * 1_000_000_000;
                moves[0].fetch_add(listed, Ordering::Relaxed);
                let both = |line: &&String| line.contains("keeping both versions");
                let both = told.iter().filter(both).count() as u64;
                moves[1].fetch_add(u64::from(both > 0), Ordering::Relaxed);
                moves[2].fetch_add(both, Ordering::Relaxed);
                if runs.lock().expect("runs").remove(&worker).is_none() {
                    // It came to an end after all, and is red already.
                    return;
                }
                let is_late = told.iter().any(|line| line.starts_with("LATE"));
                if !wrong.is_empty() || late && is_late {
                    says_red(&red, &plan.to_string(), &wrong.join("\n  "), &told);
                }
            }
            _ = ended.send(worker);
        });
    };
    let mut at_work: BTreeSet<u64> = (0..threads).collect();
    at_work.iter().for_each(|worker| starts(*worker));
    let mut worker = threads;
    while !at_work.is_empty() {
        if let Ok(worker) = ends.recv_timeout(Duration::from_secs(1).min(no_end)) {
            at_work.remove(&worker);
        }
        let mut goes_on = runs.lock().expect("runs");
        let has_no_end = |since: &std::time::Instant| since.elapsed() > no_end;
        let stuck = goes_on.iter().filter(|(_, (since, ..))| has_no_end(since));
        let stuck: Vec<u64> = stuck.map(|(worker, _)| *worker).collect();
        for stuck in stuck {
            let (_, words, told) = goes_on.remove(&stuck).expect("the run");
            let told = told.try_lock().map(|told| told.clone()).unwrap_or_default();
            let why = format!("NO END after {no_end:?}\n{}", what_the_threads_do());
            says_red(&red, &words, &why, &told);
            at_work.remove(&stuck);
            at_work.insert(worker);
            starts(worker);
            worker += 1;
        }
    }
    let all = std::mem::take(&mut *red.lock().expect("reports"));
    let all = all.into_iter().map(|(_, said)| said);
    let (red, known): (Vec<String>, _) = all.partition(|said| said.starts_with("RED "));
    if !known.is_empty() {
        eprintln!("{} runs with a known fault", known.len());
    }
    let [all, no_answer, stopped] = [0, 1, 2].map(|nth: usize| moves[nth].load(Ordering::Relaxed));
    eprintln!(
        "{all} runs moved a folder that only its files tell, {no_answer} got no answer, and \
         {stopped} stopped after that"
    );
    (counts[1].load(Ordering::Relaxed), red)
}

#[allow(dead_code)]
/// Whether a run moved a folder that has no id in the index, whether such a move got no
/// answer, and whether the daemon stopped after that.
fn folder_moves(moved: &[PathBuf], told: &[String]) -> [bool; 3] {
    let names = moved.iter().filter_map(|folder| folder.file_name());
    let names: Vec<String> = names
        .map(|name| format!(" name {} (", name.to_string_lossy()))
        .collect();
    let at = told.iter().position(|line| {
        line.trim_start().starts_with("PATCH ")
            && (line.contains("(Late") || line.contains("(AnswerLost"))
            && names.iter().any(|name| line.contains(name.as_str()))
    });
    let starts = |line: &String| line.contains("Initialized daemon app state");
    let stopped = at.is_some_and(|at| told[at..].iter().any(starts));
    [!moved.is_empty(), at.is_some(), stopped]
}

/// What each red run says, with its program and the kinds of its faults before it.
type Red = Vec<(String, String)>;

fn says_red(red: &Mutex<Red>, words: &str, wrong: &str, told: &[String]) {
    // One program can be red in hundreds of orders. Its order is the second word.
    let mut program: Vec<&str> = words.split(':').collect();
    program.remove(1);
    // Each fault, with the text that is missing: `LOST "own s00005"`.
    let faults = wrong.lines().filter_map(|line| {
        let line = line.trim_start();
        let word = line.split([' ', ':']).next()?;
        let is_a_fault = word.len() > 1 && word.chars().all(|one| one.is_ascii_uppercase());
        is_a_fault.then(|| line.split(": ").next().unwrap_or(line))
    });
    let faults: BTreeSet<&str> = faults.collect();
    let of_two_equal = |fault: &&str| fault.starts_with(SWAPPED) || fault.starts_with(TRASHED);
    let is_known = !faults.is_empty() && faults.iter().all(of_two_equal);
    let kind = format!("{program:?} {faults:?}");
    let mut red = red.lock().expect("reports");
    let known = red.iter().filter(|(known, _)| *known == kind).count();
    let told = match known < TOLD_IN_FULL {
        true => told.join("\n"),
        false => {
            format!("(the first {TOLD_IN_FULL} runs of this program with this fault tell all)")
        }
    };
    let head = if is_known { "KNOWN" } else { "RED" };
    let said = format!("{head} {words}\n  {wrong}\n{told}\nEND {words}\n");
    eprintln!("{said}");
    red.push((kind, said));
}

/// The threads of this process where the system tells it: the name, whether each one runs
/// or waits, where in the system it waits, and how long it ran.
fn what_the_threads_do() -> String {
    let Ok(threads) = std::fs::read_dir("/proc/self/task") else {
        return "  the system does not tell what the threads do".to_string();
    };
    let tells = |thread: std::fs::DirEntry| {
        let read = |name: &str| std::fs::read_to_string(thread.path().join(name)).ok();
        let stat = read("stat")?;
        let of_it: Vec<&str> = stat.rsplit_once(')')?.1.split_whitespace().collect();
        let (state, ran) = (of_it.first()?, of_it.get(11)?);
        let (name, waits) = (read("comm")?, read("wchan").unwrap_or_default());
        Some(format!(
            "  thread {} {state} {waits} ran {ran}",
            name.trim()
        ))
    };
    let lines: Vec<String> = threads.flatten().filter_map(tells).collect();
    lines.join("\n")
}

/// One run has no end. The search says which one, and goes on with the others.
#[test]
fn a_run_with_no_end_is_red_and_the_others_go_on() {
    let next = |count: u64| (count < 6).then(|| Plan::of(count, false, false, false));
    let runs = |plan: &Plan, told: Told| {
        told.lock()
            .expect("lines")
            .push(format!("step {}", plan.from));
        if plan.from == 1 {
            loop {
                std::thread::park();
            }
        }
        (Vec::new(), Vec::new())
    };
    let (ran, red) = red_runs_of(2, Duration::from_millis(200), next, runs);
    assert_eq!((ran, red.len()), (6, 1), "{red:?}");
    let begins = red[0].starts_with(&format!(
        "RED {}\n  NO END",
        Plan::of(1, false, false, false)
    ));
    assert!(begins && red[0].contains("\nstep 1\n"), "{red:?}");
}

/// Runs the words of a report some times, each time in another order.
#[test]
#[cfg_attr(windows, ignore = "no number and no change time of a file there yet")]
fn a_report_runs_again() {
    let Ok(words) = std::env::var(REPLAY) else {
        return;
    };
    let runs = number(RUNS).unwrap_or(100);
    let (ran, red) = red_runs(number(THREADS).unwrap_or(4), move |count| {
        (count < runs).then(|| Plan::read(&words).in_order(count))
    });
    eprintln!("{} of {ran} red", red.len());
    assert!(ran > 0 && red.is_empty(), "{} of {ran} red", red.len());
}

/// Tools work on both sides, with requests that fail, get lost, or come late.
/// Tier 1 runs a few seeds. The release gate runs seeds for minutes
/// (`scripts/perf.sh`).
#[test]
#[cfg_attr(windows, ignore = "no number and no change time of a file there yet")]
fn the_work_of_real_tools_loses_no_file_on_google_drive() {
    let first = number(SEED).unwrap_or(1);
    let began = std::time::Instant::now();
    let until = number(SECONDS).map(|seconds| began + Duration::from_secs(seconds));
    let seeds = number(SEEDS).unwrap_or(SEEDS_IN_TIER_1);
    let orders = number(ORDERS).unwrap_or(1);
    // Many orders are for seeds with much to order.
    let busy: Vec<u64> = match orders {
        1 => Vec::new(),
        _ => (first..)
            .filter(|seed| Plan::from(*seed).is_busy())
            .take(5_000)
            .collect(),
    };
    let with_a_backup: Option<Vec<u64>> = number(BACKUPS).map(|of| {
        let all = (first..first + of).filter(|seed| Plan::from(*seed).saves_a_file_with_a_backup());
        let all: Vec<u64> = all.collect();
        eprintln!("{} of {of} programs save a file with a backup", all.len());
        all
    });
    let nth_seed = move |nth: u64| match orders {
        1 => Some(first + nth),
        _ => busy.get(nth as usize).copied(),
    };
    let (ran, red) = red_runs(number(THREADS).unwrap_or(2), move |count| {
        let goes_on = match until {
            Some(until) => std::time::Instant::now() < until,
            None => count < seeds * orders,
        };
        if let Some(all) = &with_a_backup {
            let nth = count % all.len() as u64;
            let plan = goes_on.then(|| Plan::from(all[nth as usize]));
            return plan.map(|plan| plan.in_order(count / all.len() as u64));
        }
        let seed = nth_seed(count / orders).filter(|_| goes_on)?;
        Some(Plan::from(seed).in_order(count % orders))
    });
    let took = began.elapsed();
    let of_each = match orders {
        1 => String::new(),
        orders => format!(", {orders} orders of each"),
    };
    eprintln!(
        "{ran} seeds from {first}{of_each} in {took:?}, {} red",
        red.len()
    );
    assert!(ran > 0, "no seed ran");
    assert!(red.is_empty(), "{}", red.join("\n"));
}

/// Runs each line of [`LIST`] in many orders. First each program runs in one order, then
/// each in the next one. So all have the same number when the time ends first.
#[test]
fn each_run_that_was_red_runs_again() {
    let Ok(file) = std::env::var(LIST) else {
        return;
    };
    let part = std::env::var(LIST_PART).unwrap_or("0/1".to_string());
    let part = part.split_once('/').and_then(|(nth, of)| {
        let part: (u64, u64) = (nth.parse().ok()?, of.parse().ok()?);
        (part.0 < part.1).then_some(part)
    });
    let (nth, of) = part.expect("a part, as 3/10");
    let all = std::fs::read_to_string(&file).expect("the list");
    let all = all.lines().filter(|line| !line.starts_with('#'));
    // A line that nobody can read is red here, and not in a thread of the search.
    let all: Vec<Plan> = all.map(Plan::read).collect();
    let programs = all.len() as u64;
    assert!(programs > 0, "the list has no line");
    let orders = number(ORDERS).unwrap_or(1);
    let began = std::time::Instant::now();
    let until = number(SECONDS).map(|seconds| began + Duration::from_secs(seconds));
    let (ran, red) = red_runs(number(THREADS).unwrap_or(2), move |count| {
        let is_over = until.is_some_and(|until| std::time::Instant::now() >= until);
        let order = nth + count / programs * of;
        let goes_on = !is_over && order < orders;
        goes_on.then(|| all[(count % programs) as usize].clone().in_order(order))
    });
    eprintln!(
        "{ran} runs of {programs} programs, {} orders of each, in {:?}, {} red",
        ran / programs,
        began.elapsed(),
        red.len()
    );
    let left = programs.saturating_sub(ran);
    assert!(left == 0, "{left} of {programs} programs did not run");
    assert!(red.is_empty(), "{}", red.join("\n"));
}

/// The first red runs of a program tell all, for each kind of fault and each text that is
/// missing. So a loss that comes after three other faults has its trace too.
#[test]
fn each_kind_of_fault_tells_all() {
    let red = Mutex::default();
    let told = ["  -- 1.000 s".to_string()];
    let runs = [
        "DIFFERENT: only here",
        "DIFFERENT: only here\n  LOST \"x\": 1 made",
        "LOST \"x\": 1 made",
        "LOST \"y\": 1 made",
    ];
    for wrong in runs {
        for order in 0..5 {
            says_red(&red, &format!("7:{order}:0:true4:0,1"), wrong, &told);
        }
    }
    says_red(&red, "7:9:0:false:0,1", runs[0], &told);
    let red = red.into_inner().expect("reports");
    let full = |said: &&(String, String)| said.1.contains(&told[0]);
    assert_eq!(red.iter().filter(full).count(), 4 * 3 + 1);
    assert!(red.iter().all(|(_, said)| said.starts_with("RED ")));
}

/// A run with the known fault of two equal files is not red. With another fault it is.
#[test]
fn a_known_fault_hides_no_other_one() {
    let red = Mutex::default();
    let swapped = "SWAPPED: a has id-1, the object of b";
    let trashed = "TRASHED \"x\": 2 made, 0 removed or replaced, 1 left\n    file 1:";
    for (wrong, head) in [
        (swapped.to_string(), "KNOWN "),
        (format!("{trashed}\n  {swapped}"), "KNOWN "),
        (format!("{trashed}\n  LOST \"y\": 1 made"), "RED "),
        (format!("{swapped}\n  DIFFERENT: only here"), "RED "),
    ] {
        says_red(&red, "7:7:0:true4:0,1", &wrong, &[]);
        let said = red.lock().expect("reports").pop().expect("a report").1;
        assert!(said.starts_with(head), "{said}");
    }
}

/// The words of a run say all that it needs, also how many of its writes get no answer.
/// And the test can read each line of the list.
#[test]
fn the_words_of_a_run_are_the_run() {
    for words in [
        "14015888:14118835:8000:true4:0,1,2:1-1-Stopped-lost",
        "38015733:38015733:0:false+again+parts:0,1,2,3:2-1-Asleep-kept",
        "33195:5033210:2000:true:0,1,2,20",
    ] {
        assert_eq!(Plan::read(words).to_string(), words);
    }
    let all = include_str!("../tests/drive_model_red_runs.txt").lines();
    for words in all.filter(|line| !line.starts_with('#')) {
        assert!(!Plan::read(words).script.is_empty(), "{words}");
    }
}

// -- The acts of the web page, one by one -----------------------------------

/// Names the folder that gets a table of what each act of the web page does to the files of
/// this device: [`Page`].
const PAGE_TABLE: &str = "VAPOR_DRIVE_MODEL_PAGE_TABLE";

/// One act of a person on the web page, with what is there before it.
struct OnePage {
    name: &'static str,
    before: Script,
    /// The device comes to rest after each part.
    parts: Vec<Script>,
    /// The texts that this person, or the user, takes away.
    goes: Vec<&'static str>,
    /// The file that the user saves in the same moment.
    save: Option<&'static str>,
}

/// What the user and the daemon do in the moment of the act.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum PageMoment {
    AtRest,
    /// The user saves one of the files, and mostly that save is on its way.
    WithASave,
    /// The user saves it when all is over.
    ASaveAfter,
    /// No daemon runs for an hour.
    NoDaemon,
}

fn the_acts_of_the_page() -> Vec<OnePage> {
    let text = |name: &str| name.to_string();
    let files = |of: &[(&str, &str)]| -> Files {
        let of = of.iter();
        of.map(|(name, body)| (name.to_string(), body.to_string()))
            .collect()
    };
    let page = |act: Page| (Who::Cloud, Step::OnThePage(act));
    let theirs = || files(&[("index.js", "their index"), ("extra.txt", "their extra")]);
    let brings = |path: &str, files: Files, older: bool| {
        page(Page::Bring {
            path: path.to_string(),
            files,
            older,
        })
    };
    let one = |body: &str| files(&[("", body)]);
    let takes = |from: &str, to: &str| {
        page(Page::Take {
            from: from.to_string(),
            to: to.to_string(),
        })
    };
    let parts = |path: &str, has_the_path: bool, to: Option<&str>| {
        page(Page::Part {
            path: path.to_string(),
            has_the_path,
            to: to.map(str::to_string),
        })
    };
    let removes = |who: Who, path: &str| (who, Step::Remove(path.to_string()));
    let restores = |path: &str| page(Page::Restore(path.to_string()));
    let for_good = |path: &str| page(Page::ForGood(path.to_string()));
    let out = |path: &str| {
        page(Page::Out {
            path: path.to_string(),
            aside: "aside".to_string(),
        })
    };
    let back = |path: &str| {
        page(Page::Back {
            path: path.to_string(),
            aside: "aside".to_string(),
        })
    };
    let copies = |from: &str, to: &str| (Who::Cloud, Step::Copy(from.to_string(), to.to_string()));
    let ours = vec!["own s00000", "own license a"];
    let act = |name, before: Script, parts: Vec<Script>| OnePage {
        name,
        before,
        parts,
        goes: Vec::new(),
        save: Some("lib/a/index.js"),
    };
    let of_a_file = |act: OnePage| OnePage {
        save: Some("notes.txt"),
        ..act
    };
    let with_no_save = |act: OnePage| OnePage { save: None, ..act };
    let gone = |act: OnePage, goes: Vec<&'static str>| OnePage { goes, ..act };
    let write_here = |path: &str, body: &str| (Who::Here, write(path, body));
    let old = || vec![brings("other", theirs(), true)];
    let young = || vec![brings("other", theirs(), false)];
    let same = || takes("other", "lib/a");
    vec![
        act(
            "W1a. A YOUNGER folder gets the name of ours",
            young(),
            vec![vec![same()]],
        ),
        act(
            "W1b. An OLDER folder gets the name of ours",
            old(),
            vec![vec![same()]],
        ),
        of_a_file(act(
            "W1c. A younger file gets the name of ours",
            vec![brings("other.txt", one("their notes"), false)],
            vec![vec![takes("other.txt", "notes.txt")]],
        )),
        of_a_file(act(
            "W1d. An older file gets the name of ours",
            vec![brings("other.txt", one("their notes"), true)],
            vec![vec![takes("other.txt", "notes.txt")]],
        )),
        act(
            "W2a. A second folder is made next to ours",
            vec![],
            vec![vec![page(Page::Folder {
                path: text("lib/a"),
                files: theirs(),
            })]],
        ),
        act(
            "W3a. An older folder of our name comes from My Drive",
            vec![],
            vec![vec![brings("lib/a", theirs(), true)]],
        ),
        act(
            "W3b. A younger folder of our name comes from My Drive",
            vec![],
            vec![vec![brings("lib/a", theirs(), false)]],
        ),
        of_a_file(act(
            "W3c. An older file of our name comes from My Drive",
            vec![],
            vec![vec![brings("notes.txt", one("their notes"), true)]],
        )),
        act(
            "W4a. W1b, and later the older folder gets another name",
            old(),
            vec![vec![same()], vec![parts("lib/a", true, Some("lib/a-2"))]],
        ),
        act(
            "W4b. W1b, and later OUR folder gets another name",
            old(),
            vec![vec![same()], vec![parts("lib/a", false, Some("lib/a-2"))]],
        ),
        act(
            "W4c. W1a, and later OUR folder gets another name",
            young(),
            vec![vec![same()], vec![parts("lib/a", true, Some("lib/a-2"))]],
        ),
        gone(
            act(
                "W4d. W1b, and later the older folder goes into the trash",
                old(),
                vec![vec![same()], vec![parts("lib/a", true, None)]],
            ),
            vec!["their index", "their extra"],
        ),
        gone(
            with_no_save(act(
                "W4e. W1a, and later OUR folder goes into the trash",
                young(),
                vec![vec![same()], vec![parts("lib/a", true, None)]],
            )),
            ours.clone(),
        ),
        act(
            "W4f. W1b, and seconds later the older folder has its old name again",
            old(),
            vec![vec![same(), parts("lib/a", true, Some("other"))]],
        ),
        act(
            "W5a. A younger file has the name of our folder",
            vec![],
            vec![vec![brings("lib/a", one("their file"), false)]],
        ),
        act(
            "W5b. An older file has the name of our folder",
            vec![],
            vec![vec![brings("lib/a", one("their file"), true)]],
        ),
        of_a_file(act(
            "W5c. A younger folder has the name of our file",
            vec![],
            vec![vec![brings("notes.txt", theirs(), false)]],
        )),
        of_a_file(act(
            "W5d. An older folder has the name of our file",
            vec![],
            vec![vec![brings("notes.txt", theirs(), true)]],
        )),
        of_a_file(act(
            "W6a. A file goes into the trash and comes back later",
            vec![],
            vec![
                vec![removes(Who::Cloud, "notes.txt")],
                vec![restores("notes.txt")],
            ],
        )),
        of_a_file(act(
            "W6b. The same in some seconds (Undo)",
            vec![],
            vec![vec![
                removes(Who::Cloud, "notes.txt"),
                restores("notes.txt"),
            ]],
        )),
        act(
            "W6c. A folder goes into the trash and comes back later",
            vec![],
            vec![vec![removes(Who::Cloud, "lib/a")], vec![restores("lib/a")]],
        ),
        act(
            "W6d. The same in some seconds (Undo)",
            vec![],
            vec![vec![removes(Who::Cloud, "lib/a"), restores("lib/a")]],
        ),
        with_no_save(act(
            "W6e. The user removes a folder here, and somebody restores it",
            vec![],
            vec![vec![removes(Who::Here, "lib/a")], vec![restores("lib/a")]],
        )),
        with_no_save(act(
            "W6f. A file goes, the user makes a new one of the name, and the old one comes back",
            vec![],
            vec![
                vec![removes(Who::Cloud, "notes.txt")],
                vec![write_here("notes.txt", "own new notes")],
                vec![restores("notes.txt")],
            ],
        )),
        with_no_save(act(
            "W6g. A folder goes, the user makes a new one of the name, and the old one comes back",
            vec![],
            vec![
                vec![removes(Who::Cloud, "lib/a")],
                vec![
                    write_here("lib/a/index.js", "own new index"),
                    write_here("lib/a/more.txt", "own new more"),
                ],
                vec![restores("lib/a")],
            ],
        )),
        gone(
            of_a_file(act(
                "W7a. A file is deleted for good",
                vec![],
                vec![vec![
                    removes(Who::Cloud, "notes.txt"),
                    for_good("notes.txt"),
                ]],
            )),
            vec!["own s00007"],
        ),
        gone(
            act(
                "W7b. A folder is deleted for good",
                vec![],
                vec![vec![removes(Who::Cloud, "lib/a"), for_good("lib/a")]],
            ),
            ours.clone(),
        ),
        gone(
            with_no_save(act(
                "W7c. The user removes a folder here, and somebody empties the trash",
                vec![],
                vec![vec![removes(Who::Here, "lib/a")], vec![for_good("lib/a")]],
            )),
            ours.clone(),
        ),
        gone(
            of_a_file(act(
                "W8a. A file moves out of the Vapor folder",
                vec![],
                vec![vec![out("notes.txt")]],
            )),
            vec!["own s00007"],
        ),
        gone(
            act(
                "W8b. A folder moves out of the Vapor folder",
                vec![],
                vec![vec![out("lib/a")]],
            ),
            ours.clone(),
        ),
        act(
            "W8c. A folder moves out, and comes back later",
            vec![],
            vec![vec![out("lib/a")], vec![back("lib/a")]],
        ),
        act(
            "W8d. A folder moves out, and comes back in some seconds",
            vec![],
            vec![vec![out("lib/a"), back("lib/a")]],
        ),
        with_no_save(act(
            "W8e. A folder moves out, the user makes a new one of the name, and the old one comes back",
            vec![],
            vec![
                vec![out("lib/a")],
                vec![write_here("lib/a/index.js", "own new index")],
                vec![back("lib/a")],
            ],
        )),
        act(
            "W9a. A folder with a free name comes from My Drive",
            vec![],
            vec![vec![brings("lib/new", theirs(), true)]],
        ),
        act(
            "W10a. A copy of our folder",
            vec![],
            vec![vec![copies("lib/a", "lib/copy")]],
        ),
        act(
            "W10b. The same, and the copy gets the name of ours",
            vec![],
            vec![
                vec![copies("lib/a", "lib/copy")],
                vec![takes("lib/copy", "lib/a")],
            ],
        ),
        of_a_file(act(
            "W10c. A copy of our file gets the name of ours",
            vec![],
            vec![
                vec![copies("notes.txt", "copy.txt")],
                vec![takes("copy.txt", "notes.txt")],
            ],
        )),
        gone(
            of_a_file(act(
                "W12. Somebody deletes the newest version of a file",
                vec![(Who::Cloud, write("notes.txt", "their newer notes"))],
                vec![vec![page(Page::DeleteVersion(text("notes.txt")))]],
            )),
            vec!["their newer notes"],
        ),
        gone(
            with_no_save(act(
                "W12b. The same, and the newest version was a save of the user",
                vec![write_here("notes.txt", "own newer notes")],
                vec![vec![page(Page::DeleteVersion(text("notes.txt")))]],
            )),
            vec!["own newer notes"],
        ),
        gone(
            with_no_save(act(
                "W13a. Somebody locks a file, and the user saves it",
                vec![],
                vec![
                    vec![page(Page::Lock(text("notes.txt")))],
                    vec![write_here("notes.txt", "own save")],
                ],
            )),
            vec!["own s00007"],
        ),
        gone(
            with_no_save(act(
                "W13b. The same, and later it is unlocked",
                vec![],
                vec![
                    vec![page(Page::Lock(text("notes.txt")))],
                    vec![write_here("notes.txt", "own save")],
                    vec![page(Page::Unlock(text("notes.txt")))],
                ],
            )),
            vec!["own s00007"],
        ),
        with_no_save(act(
            "W13c. Somebody locks a file, and the user gives it another name",
            vec![],
            vec![
                vec![page(Page::Lock(text("notes.txt")))],
                vec![(
                    Who::Here,
                    Step::Rename(text("notes.txt"), text("new-name.txt")),
                )],
            ],
        )),
        gone(
            act(
                "W6h. A file goes into the trash, then its folder, and the file comes back",
                vec![],
                vec![
                    vec![removes(Who::Cloud, "lib/a/index.js")],
                    vec![removes(Who::Cloud, "lib/a")],
                    vec![restores("lib/a/index.js")],
                ],
            ),
            ours.clone(),
        ),
        of_a_file(act(
            "W14a. Our file gets a name with a / in it",
            vec![],
            vec![vec![page(Page::Slash(text("notes.txt")))]],
        )),
        act(
            "W14b. Our folder gets a name with a / in it",
            vec![],
            vec![vec![page(Page::Slash(text("lib/a")))]],
        ),
        of_a_file(act(
            "W15a. An older Google Doc has the name of our file",
            vec![],
            vec![vec![page(Page::Document {
                path: text("notes.txt"),
                kind: "application/vnd.google-apps.document",
            })]],
        )),
        act(
            "W15b. An older shortcut has the name of our folder",
            vec![],
            vec![vec![page(Page::Document {
                path: text("lib/a"),
                kind: "application/vnd.google-apps.shortcut",
            })]],
        ),
        gone(
            with_no_save(act(
                "W16a. Our file takes the name of its folder, and the folder goes into the trash",
                vec![],
                vec![vec![
                    takes("lib/a/LICENSE", "lib/a"),
                    parts("lib/a", true, None),
                ]],
            )),
            vec!["own s00000"],
        ),
        gone(
            with_no_save(act(
                "W16b. The same, and the folder goes later",
                vec![],
                vec![
                    vec![takes("lib/a/LICENSE", "lib/a")],
                    vec![parts("lib/a", true, None)],
                ],
            )),
            vec!["own s00000"],
        ),
        with_no_save(act(
            "W16c. The same, and the folder gets another name",
            vec![],
            vec![vec![
                takes("lib/a/LICENSE", "lib/a"),
                parts("lib/a", true, Some("lib/a-2")),
            ]],
        )),
        gone(
            with_no_save(act(
                "W16d. A younger folder has the name of our file, and our file goes",
                vec![],
                vec![vec![
                    brings("notes.txt", theirs(), false),
                    parts("notes.txt", true, None),
                ]],
            )),
            vec!["own s00007"],
        ),
        act(
            "W11. A star on a folder and on a file in it",
            vec![],
            vec![vec![
                page(Page::Star(text("lib/a"))),
                page(Page::Star(text("lib/a/index.js"))),
            ]],
        ),
    ]
}

impl Run {
    /// Which texts are not where they should be, one line of a kind for each. `held` are
    /// the texts that this device had before, and `new` the ones that came with the act.
    fn is_missing(&self, held: &Count, new: &Count) -> BTreeSet<String> {
        let (here, there) = self.both_sides();
        let count = |files: &Files, body: &str| files.iter().filter(|(_, of)| of == body).count();
        let asked: Vec<String> = open_questions(&self.device)
            .into_iter()
            .filter_map(|question| Some(self.name_of(&question.path?)))
            // A question shows a `/` in a name as the division slash.
            .map(|path| path.replace('\u{2215}', "/"))
            .collect();
        let is_asked = |files: &Files, body: &str| {
            let mut places = files.iter().filter(|(_, of)| of == body);
            places.any(|(path, _)| {
                asked.iter().any(|of| {
                    path.strip_prefix(of.as_str())
                        .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
                })
            })
        };
        let trash = Self::bodies_at(&self.device.temp.path().join("trash/default"));
        let mut kinds = BTreeSet::new();
        let names: BTreeSet<&String> = there.iter().map(|(name, _)| name).collect();
        if here != there && asked.is_empty() && names.len() == there.len() {
            kinds.insert("the two sides differ, NOT asked".to_string());
        }
        let all: BTreeSet<&String> = held.keys().chain(new.keys()).collect();
        for body in all {
            let of = |count: &Count| count.get(body).copied().unwrap_or_default();
            let (was_here, want) = (of(held) > 0, of(held) + of(new));
            let (on_mac, in_cloud) = (count(&here, body), count(&there, body));
            let says = |files: &Files| match is_asked(files, body) {
                true => "asked",
                false => "NOT asked",
            };
            if on_mac < want && in_cloud < want {
                let in_trash = trash.iter().any(|of| of == body.as_bytes());
                kinds.insert(match (on_mac + in_cloud, in_trash) {
                    (0, true) => "LOST on both sides, in the trash of the Mac".to_string(),
                    (0, false) => "LOST on both sides, and not in the trash of the Mac".to_string(),
                    _ => "one of two equal files is gone".to_string(),
                });
            } else if on_mac < want {
                let says = says(&there);
                kinds.insert(match was_here {
                    true => format!("LEFT the Mac, {says}"),
                    false => format!("never came to the Mac, {says}"),
                });
            } else if in_cloud < want {
                kinds.insert(format!("only on the Mac, {}", says(&here)));
            }
        }
        kinds
    }
}

/// The first piece of work that waits, in few words.
fn no_rest(why: &str) -> String {
    let from = why.find("queue [").map_or(0, |at| at + 7);
    let said: String = why[from..].chars().take(150).collect();
    let is_a_number = |one: char| one.is_ascii_digit();
    format!("NO REST: {}", said.replace(is_a_number, "N"))
}

/// What one act did in one order.
fn does_one_page(act: &OnePage, moment: PageMoment, order: u64) -> (BTreeSet<String>, Vec<String>) {
    let told = Told::default();
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let plan = Plan {
            from: 0,
            kept: Vec::new(),
            seed: order,
            script: Vec::new(),
            lag_ms: [0, 2_000, 8_000][(order % 3) as usize],
            faults: false,
            one_write_in: None,
            in_parts: false,
            saves_again: false,
            has_the_page: false,
            has_an_empty_one: false,
            has_equal_ones: false,
            has_rules: false,
            has_moves: None,
            away: None,
        };
        let mut run = Run::new(&plan, told.clone());
        for (path, body) in [
            ("lib/a/LICENSE", "own license a"),
            ("lib/b/LICENSE", "own license b"),
            ("src/same.rs", "own same"),
        ] {
            run.step(Who::Here, &write(path, body));
        }
        for (who, step) in &act.before {
            run.step(*who, step);
        }
        run.rest("before the act");
        let count = |files: &Files| {
            let mut count = Count::new();
            for (_, body) in files {
                *count.entry(body.clone()).or_default() += 1;
            }
            count
        };
        let (here, there) = run.both_sides();
        assert_eq!(here, there, "the start");
        let mut held = count(&here);
        run.tell("== the act".to_string());
        let mut goes: BTreeSet<String> = act.goes.iter().map(|body| body.to_string()).collect();
        let mut new = Count::new();
        let mut restless = BTreeSet::new();
        for (nth, part) in act.parts.iter().enumerate() {
            if moment == PageMoment::NoDaemon {
                run.drive.gate.set_open(true);
                run.device.stop();
            }
            let mut part = part.clone();
            if let Some(save) = act
                .save
                .filter(|_| moment == PageMoment::WithASave && nth == 0)
            {
                let old = here.iter().find(|(path, _)| path == save);
                goes.extend(old.map(|(_, body)| body.clone()));
                part.insert(0, (Who::Here, write(save, "own save")));
            }
            for (who, step) in &part {
                match step {
                    Step::Write { body, .. } => *held.entry(body.clone()).or_default() += 1,
                    Step::OnThePage(Page::Bring { files, .. } | Page::Folder { files, .. }) => {
                        for (_, body) in files {
                            *new.entry(body.clone()).or_default() += 1;
                        }
                    }
                    Step::OnThePage(Page::DeleteVersion(path)) => {
                        let book = run.drive.book();
                        let id = book.at(path).expect("the file");
                        let versions = &book.objects[&id].versions;
                        let old = versions.iter().rev().nth(1).expect("an older version");
                        let old = String::from_utf8_lossy(&old.1).into_owned();
                        *new.entry(old).or_default() += 1;
                    }
                    Step::Copy(from, _) => {
                        for (path, body) in run.both_sides().1 {
                            if path == *from || path.starts_with(&format!("{from}/")) {
                                *new.entry(body).or_default() += 1;
                            }
                        }
                    }
                    _ => {}
                }
                let is_the_save =
                    |step: &Step| matches!(step, Step::Write { body, .. } if body == "own save");
                match moment {
                    PageMoment::NoDaemon => {
                        run.sleeps_for(1_200_000);
                        run.step(*who, step);
                    }
                    PageMoment::WithASave if is_the_save(step) => {
                        run.step(*who, step);
                        for _ in 0..run.rng.below(30) {
                            if run.rng.one_in(3) || !run.grant(false) {
                                let step = run.rng.pick(&[100, 250, 1_000, 2_000]);
                                run.tick(step);
                            }
                        }
                        // One that is up goes with a file that this person removes.
                        let is_up = run
                            .both_sides()
                            .1
                            .iter()
                            .any(|(_, body)| body == "own save");
                        let old = here
                            .iter()
                            .find(|(path, _)| Some(path.as_str()) == act.save);
                        let removes =
                            old.is_some_and(|(_, body)| act.goes.contains(&body.as_str()));
                        if is_up && removes {
                            goes.insert("own save".to_string());
                        }
                    }
                    _ => run.work(&vec![(*who, step.clone())], None),
                }
            }
            if moment == PageMoment::NoDaemon {
                run.sleeps_for(1_200_000);
                run.start();
            }
            if let Err(why) = run.come_to_rest() {
                restless.insert(no_rest(&why));
            }
        }
        if let Some(save) = act.save.filter(|_| moment == PageMoment::ASaveAfter) {
            let (here, _) = run.both_sides();
            let old = here.iter().find(|(path, _)| path == save);
            goes.extend(old.map(|(_, body)| body.clone()));
            *held.entry("own save".to_string()).or_default() += 1;
            run.work(&vec![(Who::Here, write(save, "own save"))], None);
            if let Err(why) = run.come_to_rest() {
                restless.insert(no_rest(&why));
            }
        }
        for body in &goes {
            held.remove(body);
            new.remove(body);
        }
        let first = run.is_missing(&held, &new);
        run.tell("== at rest".to_string());
        let (here, there) = run.both_sides();
        run.tell(format!("here {here:?}"));
        run.tell(format!("cloud {there:?}"));
        for _ in 0..150 {
            run.tick(6_000);
            while run.grant(false) {}
        }
        run.asks_for_a_scan();
        if let Err(why) = run.come_to_rest() {
            restless.insert(no_rest(&why));
        }
        let last = run.is_missing(&held, &new);
        let mut said: BTreeSet<String> = first
            .iter()
            .map(|kind| match last.contains(kind) {
                true => kind.clone(),
                false => format!("{kind} (only at first)"),
            })
            .collect();
        let later = last.iter().filter(|kind| !first.contains(*kind));
        said.extend(later.map(|kind| format!("{kind} (after 15 minutes and a scan)")));
        said.extend(restless);
        let (here, there) = run.both_sides();
        let stays = |files: &Files| files.iter().any(|(_, body)| goes.contains(body));
        if stays(&here) {
            said.insert("a removed file is still on the Mac".to_string());
        }
        if stays(&there) {
            said.insert("a removed file is still in the cloud".to_string());
        }
        let questions = open_questions(&run.device).into_iter();
        let questions: Vec<String> = questions
            .map(|of| {
                let path = of.path.map(|path| run.name_of(&path));
                format!("{} {}", of.kind, path.unwrap_or_default())
            })
            .collect();
        run.tell("== after 15 minutes and a scan".to_string());
        run.tell(format!("here {here:?}"));
        run.tell(format!("cloud {there:?}"));
        run.tell(format!("questions {questions:?}"));
        said
    }));
    let said = result.unwrap_or_else(|panic| {
        let said = panic.downcast_ref::<String>().cloned();
        let said = said.or_else(|| panic.downcast_ref::<&str>().map(|said| said.to_string()));
        let said = said.unwrap_or_default();
        BTreeSet::from([format!(
            "PANIC: {}",
            said.chars().take(80).collect::<String>()
        )])
    });
    let told = told.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    (said, told.clone())
}

/// Each act of the web page on its own, in [`ORDERS`] orders: a table for a person to read,
/// and the log of the first run of each kind.
#[test]
fn a_table_of_the_acts_of_the_web_page() {
    let Ok(folder) = std::env::var(PAGE_TABLE) else {
        return;
    };
    let only = std::env::var("VAPOR_DRIVE_MODEL_PAGE_ONLY").unwrap_or_default();
    let mut acts = the_acts_of_the_page();
    acts.retain(|act| only.is_empty() || only.split(',').any(|one| act.name.starts_with(one)));
    let orders = number(ORDERS).unwrap_or(12);
    let moments = [
        PageMoment::AtRest,
        PageMoment::WithASave,
        PageMoment::ASaveAfter,
        PageMoment::NoDaemon,
    ];
    let mut all: Vec<(usize, PageMoment, u64)> = Vec::new();
    for order in 1..=orders {
        for (at, act) in acts.iter().enumerate() {
            for moment in moments {
                let has_a_save = matches!(moment, PageMoment::WithASave | PageMoment::ASaveAfter);
                if !has_a_save || act.save.is_some() {
                    all.push((at, moment, order));
                }
            }
        }
    }
    let next = AtomicU64::new(0);
    type Found = BTreeMap<(usize, PageMoment), (u64, BTreeMap<String, u64>)>;
    let found: Mutex<Found> = Mutex::default();
    std::thread::scope(|scope| {
        for _ in 0..number(THREADS).unwrap_or(4) {
            scope.spawn(|| {
                while let Some((at, moment, order)) = all
                    .get(next.fetch_add(1, Ordering::Relaxed) as usize)
                    .copied()
                {
                    let (kinds, told) = does_one_page(&acts[at], moment, order);
                    let mut found = found.lock().expect("the table");
                    let (runs, count) = found.entry((at, moment)).or_default();
                    *runs += 1;
                    for kind in kinds {
                        let count = count.entry(kind.clone()).or_default();
                        *count += 1;
                        if *count == 1 {
                            let words = acts[at].name.split('.').next().unwrap_or_default();
                            let kind: String = kind
                                .chars()
                                .map(|one| {
                                    if one.is_ascii_alphanumeric() {
                                        one
                                    } else {
                                        '-'
                                    }
                                })
                                .take(60)
                                .collect();
                            let name = format!("{folder}/{words}-{moment:?}-{order}-{kind}.txt");
                            let text = format!("{}\n{}\n", acts[at].name, told.join("\n"));
                            std::fs::write(name, text).expect("a log");
                        }
                    }
                }
            });
        }
    });
    let mut table =
        "| Act | PageMoment | Runs | What is wrong, in how many runs |\n|---|---|---|---|\n"
            .to_string();
    for ((at, moment), (runs, count)) in found.into_inner().expect("the table") {
        let count = count
            .into_iter()
            .map(|(kind, runs)| format!("{runs}: {kind}"));
        let count: Vec<String> = count.collect();
        let count = match count.is_empty() {
            true => "nothing".to_string(),
            false => count.join("; "),
        };
        table += &format!("| {} | {moment:?} | {runs} | {count} |\n", acts[at].name);
    }
    std::fs::write(format!("{folder}/table.md"), &table).expect("the table");
    println!("{table}");
}

/// The number in a variable. A value that is no number must not pass for none.
fn number(name: &str) -> Option<u64> {
    let said = std::env::var(name).ok()?;
    Some(
        said.parse()
            .unwrap_or_else(|_| panic!("{name}={said} is no number")),
    )
}

/// The user gives a folder another name, and the answer of that move is lost. Another
/// device puts a copy of the folder at the old name after the move. Nobody removed what
/// is in the copy, so both folders are on both sides at the end.
#[test]
#[cfg_attr(windows, ignore = "no number and no change time of a file there yet")]
fn a_folder_that_comes_to_the_old_name_of_a_renamed_one_stays() {
    let mut wrong = String::new();
    let path = |name: &str| name.to_string();
    for fault in [Fault::None, Fault::AnswerLost, Fault::Late(6_000)] {
        for (sleeps, wait_ms) in [(false, 0), (true, 0), (false, 20_000)] {
            let mut run = Run::in_sync();
            let object = run.drive.book().at("lib/b").expect("the folder");
            run.step(Who::Cloud, &Step::Copy(path("lib/b"), path("backup")));
            run.step(Who::Here, &Step::Rename(path("lib/b"), path("lib/b-h0")));
            let moves = format!("PATCH files/{object} name");
            run.reaches(&moves, None, 250);
            run.let_go(run.waiting(&moves), fault);
            if matches!(fault, Fault::Late(_)) {
                run.run_for(8_000);
            }
            let comes = Step::Rename(path("backup"), path("lib/b"));
            run.run_for(wait_ms);
            run.step(Who::Cloud, &comes);
            if sleeps {
                run.sleeps_for(3_600_000);
            }
            let mut lines = run.judge();
            let (here, there) = run.both_sides();
            for (side, files) in [("here", here), ("cloud", there)] {
                for name in ["lib/b/index.js", "lib/b-h0/index.js"] {
                    if !files.iter().any(|(path, _)| path == name) {
                        lines.push(format!("{side}: no {name}"));
                    }
                }
            }
            for line in lines {
                wrong += &format!("\n{fault:?}, sleeps {sleeps}, {wait_ms} ms: {line}");
            }
        }
    }
    assert!(wrong.is_empty(), "{wrong}");
}

/// Two files have the same text. The user gives the folder of one of them another name
/// while Vapor plans the new name of the other one, or the folder of both while it plans
/// other work in there. Each file has its own cloud object after that. With the object of
/// the other one, a file that nobody removed would have none, and a stop or a lost
/// answer in that moment would read as its removal.
#[test]
#[cfg_attr(windows, ignore = "no number and no change time of a file there yet")]
fn each_of_two_equal_files_keeps_its_object_when_a_folder_gets_another_name() {
    each_of_two_equal_files_keeps_its_object(Part::TierOne);
}

fn each_of_two_equal_files_keeps_its_object(part: Part) {
    let path = |name: &str| name.to_string();
    let rename = |from: &str, to: &str| Step::Rename(path(from), path(to));
    // What the user does first, the request that waits then, the rename of the folder,
    // where the two files are at the end, and the runs of Tier 1: the order of the work,
    // and the writes before a stop.
    let cases = [
        (
            vec![rename("lib/b/LICENSE", "lib/b/h0.txt")],
            "and name = 'h0.txt'",
            rename("lib/a", "src/h1"),
            ["src/h1/LICENSE", "lib/b/h0.txt"],
            vec![(1, None), (1, Some(0))],
        ),
        (
            vec![
                Step::Copy(path("lib/b/index.js"), path("lib/b/copy.js")),
                Step::Remove(path("lib/b/index.js")),
            ],
            "GET files",
            rename("lib", "lib-h1"),
            ["lib-h1/a/LICENSE", "lib-h1/b/LICENSE"],
            vec![(4, None)],
        ),
    ];
    let mut wrong = String::new();
    for (first, held, moves, now_at, in_tier_one) in &cases {
        for order in 1..=6 {
            // The daemon goes on, or it starts again with a write out whose answer is lost.
            for writes_before_a_stop in [None, Some(0), Some(1)] {
                let is_in_tier_one = in_tier_one.contains(&(order, writes_before_a_stop));
                if part == Part::TierOne && !is_in_tier_one {
                    continue;
                }
                let mut run = Run::in_sync_after(order);
                let files = ["lib/a/LICENSE", "lib/b/LICENSE"];
                let objects = files.map(|name| run.drive.book().at(name));
                for step in first {
                    run.step(Who::Here, step);
                }
                run.reaches(held, None, 250);
                run.step(Who::Here, moves);
                let writes = "PATCH |POST ";
                for write in 0..=writes_before_a_stop.unwrap_or_default() {
                    let Some(last) = writes_before_a_stop else {
                        break;
                    };
                    if !run.run_up_to(writes, None, 250) {
                        break;
                    }
                    let lost = if write == last {
                        Fault::AnswerLost
                    } else {
                        Fault::None
                    };
                    run.let_go(run.waiting(writes), lost);
                }
                if writes_before_a_stop.is_some() {
                    run.restart();
                }
                let mut lines = run.judge();
                let (here, _) = run.both_sides();
                for (name, object) in now_at.iter().zip(&objects) {
                    if !here.iter().any(|(path, _)| path == name) {
                        lines.push(format!("{name} is gone here"));
                    }
                    if run.drive.book().at(name) != *object {
                        lines.push(format!("{name} has another object"));
                    }
                }
                for line in lines {
                    let stop = format!("stops after {writes_before_a_stop:?} writes");
                    wrong += &format!("\n{}, order {order}, {stop}: {line}", now_at[0]);
                }
            }
        }
    }
    assert!(wrong.is_empty(), "{wrong}");
}

/// Two files have the same text. The user gives one of them another name, and the folder
/// of the other one while Vapor plans that. macOS can report the old name together with a
/// write from some seconds before, which was synced long ago. Each file keeps its cloud
/// object also then.
#[test]
#[cfg_attr(windows, ignore = "no number of a file there yet")]
fn each_of_two_equal_files_keeps_its_object_when_the_rename_comes_with_an_old_write() {
    let mut wrong = String::new();
    for order in 1..=6 {
        let mut run = Run::in_sync_after(order);
        let objects = ["lib/b/LICENSE", "lib/a/LICENSE"].map(|name| run.drive.book().at(name));
        let old_name = run.device.local("lib/b/LICENSE");
        let rename = |from: &str, to: &str| Step::Rename(from.to_string(), to.to_string());
        run.step(Who::Here, &rename("lib/b/LICENSE", "lib/b/own.txt"));
        run.touched(&old_name, FsEventKind::Modified);
        run.reaches("and name = 'own.txt'", None, 250);
        run.step(Who::Here, &rename("lib/a", "pictures"));
        let mut lines = run.judge();
        for (name, object) in ["lib/b/own.txt", "pictures/LICENSE"].iter().zip(&objects) {
            if run.drive.book().at(name) != *object {
                lines.push(format!("{name} has another object"));
            }
        }
        for line in lines {
            wrong += &format!("\norder {order}: {line}");
        }
    }
    assert!(wrong.is_empty(), "{wrong}");
}

/// Somebody gives the object `id` the path `to` in Google Drive, which another object can
/// have: Google Drive takes it. A `=` before it says that it is one name in the cloud root,
/// also with a `/` in it.
fn somebody_gives_the_path(run: &mut Run, id: &str, to: &str) {
    run.tell(format!("Cloud gives {id} the path {to}"));
    let mut book = run.drive.book();
    let (folder, name) = match (to.strip_prefix('='), to.rsplit_once('/')) {
        (Some(name), _) => (ROOT.to_string(), name),
        (None, Some((folder, name))) => (book.at(folder).expect("the folder"), name),
        (None, None) => (ROOT.to_string(), to),
    };
    let object = book.objects.get_mut(id).expect("an object");
    (object.parent, object.name) = (folder, name.to_string());
    book.note(id);
}

/// Ten minutes and more go by: from then on, two folders of one name are a question.
fn grow_old(run: &mut Run) {
    for _ in 0..110 {
        run.tick(6_000);
        while run.grant(false) {}
    }
}

/// Says which of `texts` no file has here, before a whole scan and after it, and what else is
/// wrong at the end of the work.
fn texts_that_left(run: &mut Run, texts: &BTreeSet<String>) -> String {
    let missing = |run: &Run, when: &str| -> Vec<String> {
        let (here, _) = run.both_sides();
        let has = |text: &&String| here.iter().any(|(_, body)| body == *text);
        let missing = texts.iter().filter(|text| !has(text));
        let line = |text: &String| format!("no file here has {text:?} {when}: {here:?}");
        missing.map(line).collect()
    };
    run.run_for(60_000);
    let mut lines = missing(run, "with no scan");
    lines.extend(run.judge());
    lines.extend(missing(run, "after a scan"));
    lines.iter().map(|line| format!("\n  {line}")).collect()
}

/// Somebody gives a folder or a file a name that another one next to it has. The path stands
/// for the one that Google Drive made first. The other one is alive, and nobody can sync it, so
/// no text leaves this device, and the user is asked about the name. With a free name for one of
/// the two, both sides are the same again.
#[test]
fn no_text_leaves_when_two_folders_in_the_cloud_get_one_name() {
    // What gets the name, the name, whether it is the older one, and whether the daemon runs.
    // `docs` is a new folder of this device.
    let wrong = [
        ("lib/b", "docs", true, true),
        ("docs", "lib/b", false, true),
        ("lib/b", "d\u{ed}as", true, false),
        ("lib", "src", true, true),
        ("lib", "src", false, false),
        ("lib/a", "lib/b", true, true),
        ("lib/a", "lib/b", false, true),
        // A name in the cloud root that no path can carry.
        ("src", "=src/old", false, true),
    ]
    .map(what_a_name_in_use_does);
    assert!(wrong.concat().is_empty(), "{}", wrong.concat());
}

/// The same for two files, and for a file and a folder.
#[test]
fn no_text_leaves_when_a_file_in_the_cloud_gets_a_name_in_use() {
    let wrong = [
        ("src/main.rs", "src/util.rs", true, true),
        ("src/main.rs", "src/util.rs", false, true),
        ("lib/a/index.js", "notes.txt", true, false),
        ("notes.txt", "=notes 1/2.txt", false, true),
        ("lib/b", "notes.txt", true, true),
        ("lib/b", "notes.txt", false, true),
        ("notes.txt", "lib/b", true, true),
        ("notes.txt", "lib/b", false, true),
    ]
    .map(what_a_name_in_use_does);
    assert!(wrong.concat().is_empty(), "{}", wrong.concat());
}

/// A folder in the cloud has the name of a synced file, and a rule hides it. The question names that
/// folder, and an edit of the file ends with it: nothing waits.
#[test]
fn an_edit_under_the_name_of_a_hidden_folder_ends_with_the_question() {
    let mut run = Run::in_sync();
    run.step(Who::Here, &write("build", "own h00001"));
    grow_old(&mut run);
    {
        let mut book = run.drive.book();
        let folder = book.make(ROOT, "build", true, Vec::new(), BTreeMap::new());
        book.objects.get_mut(&folder).expect("it").made_ms -= 86_400_000;
        let text = b"own c00003".to_vec();
        let file = book.make(&folder, "new.txt", false, text, BTreeMap::new());
        book.other_makes(&file);
    }
    run.asks_for_a_scan();
    run.run_for(60_000);
    let hidden = |run: &Run| {
        let questions = open_questions(&run.device);
        questions
            .iter()
            .any(|one| one.question.contains("which an ignore rule hides"))
    };
    assert!(hidden(&run), "{:#?}", open_questions(&run.device));
    run.step(Who::Here, &write("build", "own h00002"));
    run.run_for(60_000);
    run.rest("the edit");
    let waits = run.device.runtime().state_db().list_queue_intents(10);
    assert!(waits.expect("the queue").is_empty(), "{:#?}", run.told);
    assert!(hidden(&run), "{:#?}", open_questions(&run.device));
}

fn what_a_name_in_use_does(story: (&str, &str, bool, bool)) -> String {
    let (from, to, is_older, daemon_runs) = story;
    let mut wrong = String::new();
    let case = format!("\n{from} gets the name {to}, older {is_older}, running {daemon_runs}");
    let mut run = Run::in_sync();
    for new in [from, to].iter().filter(|name| name.starts_with('d')) {
        run.step(Who::Here, &write(&format!("{new}/new.txt"), "own h00001"));
    }
    run.run_for(5_000);
    if !to.starts_with('=') {
        let (older, other) = if is_older { (from, to) } else { (to, from) };
        the_older_of(&mut run, older, other);
    }
    grow_old(&mut run);
    let (here, _) = run.both_sides();
    let texts: BTreeSet<String> = here.into_iter().map(|(_, body)| body).collect();
    let moves = run.drive.book().at(from).expect("the object");
    let is_taken = to.starts_with('=') || run.drive.book().at(to).is_some();
    assert!(is_taken, "{case}: the name is in use");
    if !daemon_runs {
        run.drive.gate.set_open(true);
        run.device.stop();
    }
    somebody_gives_the_path(&mut run, &moves, to);
    if !daemon_runs {
        run.start();
    }
    wrong += &tagged(&case, texts_that_left(&mut run, &texts));
    if !asks_about_a_name(&run) {
        wrong += &format!("{case}: nobody asks about the name");
    }
    // A name after the shared one: then the folder with the shared name is compared first.
    somebody_gives_the_path(&mut run, &moves, "zfree");
    let case = format!("{case}, a free name");
    wrong += &tagged(&case, texts_that_left(&mut run, &texts));
    let (here, there) = run.both_sides();
    if here != there || asks_about_a_name(&run) {
        wrong += &format!("{case}: here {here:?}, there {there:?}, or a question stays");
    }
    wrong
}

/// Somebody brings an old file into a synced folder, and it has the name of a folder there. Only
/// the feed tells of it. The files of the folder stay, the file waits with the question about the
/// name, and nothing asks for it again and again. With a free name it comes down.
#[test]
fn an_older_file_with_the_name_of_a_folder_waits_for_the_name() {
    let mut run = Run::in_sync();
    grow_old(&mut run);
    let (here, _) = run.both_sides();
    let mut texts: BTreeSet<String> = here.into_iter().map(|(_, body)| body).collect();
    let file = {
        let mut book = run.drive.book();
        let above = book.at("lib").expect("the folder above");
        let body = b"own c00001".to_vec();
        let id = book.make(&above, "a", false, body, BTreeMap::new());
        book.objects.get_mut(&id).expect("it").made_ms -= 86_400_000;
        book.other_makes(&id);
        id
    };
    let mut wrong = tagged("\nthe file is there", texts_that_left(&mut run, &texts));
    if !asks_about_a_name(&run) {
        wrong += "\nnobody asks about the name";
    }
    run.told.lock().expect("lines").clear();
    run.run_for(3_600_000);
    let looks = format!("GET files/{file}");
    let told = run.told.lock().expect("lines").clone();
    let looks = told.iter().filter(|line| line.contains(&looks)).count();
    if looks > 0 {
        wrong += &format!("\n{looks} looks at the file in an hour");
    }

    somebody_gives_the_path(&mut run, &file, "free");
    texts.insert("own c00001".to_string());
    wrong += &tagged("\na free name", texts_that_left(&mut run, &texts));
    let (here, there) = run.both_sides();
    if here != there || asks_about_a_name(&run) {
        wrong += &format!("\na free name: here {here:?}, there {there:?}, or a question stays");
    }
    assert!(wrong.is_empty(), "{wrong}");
}

fn asks_about_a_name(run: &Run) -> bool {
    let kind = vapor_shared::constants::decision::KIND_UNSYNCABLE_NAME;
    open_questions(&run.device)
        .iter()
        .any(|one| one.kind == kind)
}

fn tagged(case: &str, lines: String) -> String {
    match lines.is_empty() {
        true => lines,
        false => format!("{case}{lines}"),
    }
}

/// Somebody removes a file of the older folder, and then gives that folder the name of another
/// one, which has a file of the same name. What the feed says of the first file is no word about
/// the second one.
#[test]
fn a_removed_file_says_nothing_of_the_file_with_its_name_in_the_second_folder() {
    let mut run = Run::in_sync();
    let first = the_older_of(&mut run, "lib", "src");
    run.step(Who::Here, &write("lib/main.rs", "own h00001"));
    grow_old(&mut run);
    let (here, _) = run.both_sides();
    let texts = here.into_iter().map(|(_, body)| body);
    let texts = texts.filter(|body| body != "own h00001").collect();
    run.step(Who::Cloud, &Step::Remove("lib/main.rs".to_string()));
    somebody_gives_the_path(&mut run, &first, "src");
    assert_eq!(texts_that_left(&mut run, &texts), "");
}

/// The two folders of one name each have a folder `sub`, so the files of both are in one folder
/// here. Somebody removes the one of the older folder. Only its own files go, also when the user
/// gave a folder above another name before.
#[test]
fn a_removed_folder_takes_no_file_of_the_second_folder_of_its_name() {
    for user_renames in [false, true] {
        let mut run = Run::in_sync();
        for (name, text) in [("first", "own h00001"), ("second", "own h00002")] {
            run.step(
                Who::Here,
                &write(&format!("top/{name}/sub/{name}.txt"), text),
            );
        }
        run.run_for(20_000);
        let first = the_older_of(&mut run, "top/first", "top/second");
        grow_old(&mut run);
        somebody_gives_the_path(&mut run, &first, "top/second");
        let both = ["own h00001", "own h00002"].map(str::to_string).into();
        assert_eq!(texts_that_left(&mut run, &both), "", "{user_renames}");
        let top = if user_renames { "top2" } else { "top" };
        if user_renames {
            let rename = Step::Rename("top".to_string(), top.to_string());
            run.step(Who::Here, &rename);
            run.run_for(60_000);
        }
        run.step(Who::Cloud, &Step::Remove(format!("{top}/second/sub")));
        run.run_for(60_000);
        let is_here = |name: &str| {
            run.device
                .local(&format!("{top}/second/sub/{name}.txt"))
                .exists()
        };
        let here = (is_here("first"), is_here("second"));
        assert_eq!(here, (false, true), "{user_renames}: {:#?}", run.told);
    }
}

/// While no daemon runs, a file gets another date, and an older file gets its name. The text is
/// the one that synced, so the file is no save. It stays all the same.
#[test]
fn a_file_with_only_another_date_stays_when_an_older_one_gets_its_name() {
    let mut run = Run::in_sync();
    let first = the_older_of(&mut run, "src/main.rs", "src/util.rs");
    grow_old(&mut run);
    run.drive.gate.set_open(true);
    run.device.stop();
    run.step(Who::Here, &write("src/util.rs", "own s00005"));
    somebody_gives_the_path(&mut run, &first, "src/util.rs");
    run.start();
    let both = ["own s00004", "own s00005"].map(str::to_string).into();
    assert_eq!(texts_that_left(&mut run, &both), "");
}

/// Makes `older` older than `other`, which the first sync makes at the same moment, and gives its
/// id.
fn the_older_of(run: &mut Run, older: &str, other: &str) -> String {
    let mut book = run.drive.book();
    let ids = [older, other].map(|path| book.at(path).expect("a folder"));
    let made_ms = book.objects[&ids[1]].made_ms;
    book.objects.get_mut(&ids[0]).expect("it").made_ms = made_ms - 60_000;
    ids.into_iter().next().expect("the older one")
}

/// In `pull-only`, the user saves a file of the second folder, and the look at the cloud gets no
/// answer. The download then finds nothing at the path. The file stays all the same. When
/// somebody removes the second folder, its files go, and nothing keeps their folder.
#[test]
fn a_pull_only_device_asks_for_each_file_of_the_second_folder() {
    let (mut run, first, second) = with_a_second_folder(SyncMode::PullOnly);
    let file = files_with_their_ids(&run, &second)["main.rs"].clone();
    run.step(Who::Here, &write("src/main.rs", "own h00001"));
    let look = format!("GET files/{file}");
    let mut failed = 0;
    for _ in 0..60 {
        for ticket in run.all_waiting(&look) {
            if failed < 3 {
                failed += 1;
                run.let_go(ticket, Fault::NotMade);
            }
        }
        run.passes(1_000, &|_, words| failed < 3 && words.contains(&look));
    }
    assert!(failed > 0, "a look at the object: {:#?}", run.told);
    run.rest("the look that failed");
    assert!(run.device.local("src/main.rs").exists(), "{:#?}", run.told);

    let mut book = run.drive.book();
    book.objects.get_mut(&second).expect("it").trashed = true;
    let now = book.now_ms;
    book.gone_at.insert(second.clone(), now);
    book.note_tree(&second);
    drop(book);
    for _ in 0..2 {
        run.asks_for_a_scan();
        run.run_for(60_000);
        run.rest("the second folder is gone");
    }
    let (here, there) = run.both_sides();
    assert_eq!(here, there, "{first}: {:#?}", run.told);
}

/// The ids of the live files that the cloud folder `id` holds itself, by their names.
fn files_with_their_ids(run: &Run, id: &str) -> BTreeMap<String, String> {
    let book = run.drive.book();
    let children = book.children(id).into_iter();
    let files = children.filter(|child| !child.folder && !child.trashed);
    files
        .map(|file| (file.name.clone(), file.id.clone()))
        .collect()
}

/// The user gives a folder a new name, and the answer of Google Drive does not come. Vapor makes
/// a new folder of that name and works file by file. Then Google Drive carries out the late
/// rename, so the two folders have one name. No text leaves this device.
#[test]
fn no_text_leaves_when_a_late_name_meets_the_new_folder() {
    let mut wrong = String::new();
    for lands_after_ms in [6_000, 20_000] {
        let mut run = Run::in_sync();
        let (here, _) = run.both_sides();
        let texts: BTreeSet<String> = here.into_iter().map(|(_, body)| body).collect();
        let folder = run.drive.book().at("lib/a").expect("the folder");
        let rename = |from: &str, to: &str| Step::Rename(from.to_string(), to.to_string());
        run.step(Who::Here, &rename("lib/a", "lib/a-h0"));
        let moves = format!("PATCH files/{folder}");
        run.reaches(&moves, None, 250);
        run.let_go(run.waiting(&moves), Fault::Late(lands_after_ms));
        // A new folder comes to the old name, so the old one does not go as one move.
        run.step(Who::Here, &rename("lib/b", "lib/a/h1"));
        let case = format!("\nlands after {lands_after_ms} ms");
        wrong += &tagged(&case, texts_that_left(&mut run, &texts));
        let (here, _) = run.both_sides();
        for name in ["lib/a-h0/LICENSE", "lib/a-h0/index.js"] {
            if !here.iter().any(|(path, _)| path == name) {
                wrong += &format!("{case}: {name} is gone here");
            }
        }
    }
    assert!(wrong.is_empty(), "{wrong}");
}

/// `lib` gets the name `src` in the cloud, and it is the older one. The files that were in
/// `src` are in the second folder of that name, with the id that is the answer.
fn with_a_second_folder(mode: SyncMode) -> (Run, String, String) {
    let mut run = Run::in_sync();
    let first = the_older_of(&mut run, "lib", "src");
    let second = run.drive.book().at("src").expect("the folder");
    grow_old(&mut run);
    if mode != SyncMode::TwoWay {
        run.quits();
        run.drive.gate.set_open(true);
        run.device.stop();
        run.device.sync_mode = mode;
        run.start();
        run.rest("the mirror");
    }
    somebody_gives_the_path(&mut run, &first, "src");
    run.run_for(60_000);
    run.rest("two folders of one name");
    (run, first, second)
}

/// The live files that the cloud folder `id` holds itself, by their names.
fn files_in_the_cloud_folder(run: &Run, id: &str) -> BTreeMap<String, String> {
    let book = run.drive.book();
    let children = book.children(id).into_iter();
    let files = children.filter(|child| !child.folder && !child.trashed);
    let text = |body: &[u8]| String::from_utf8_lossy(body).into_owned();
    files
        .map(|file| (file.name.clone(), text(&file.body)))
        .collect()
}

/// An edit of a file in the second folder waits with a reason: by its path it would go into the
/// other folder. With two names again it goes up into its own object.
#[test]
fn an_edit_in_the_second_folder_of_a_name_waits_for_the_name() {
    let (mut run, first, second) = with_a_second_folder(SyncMode::TwoWay);
    run.step(Who::Here, &write("src/main.rs", "own h00001"));
    let here = run.device.local("src/main.rs");
    let reason = vapor_shared::constants::engine::CLOUD_NAME_WAIT_REASON;
    let mut waited = 0;
    for _ in 0..60 {
        run.run_for(10_000);
        let queued = run.device.runtime().state_db().list_queue_intents(8);
        let mut at_the_file = queued.expect("the queue").into_iter();
        let Some(intent) = at_the_file.find(|intent| intent.path == here) else {
            continue;
        };
        assert_eq!(intent.attempt_count, 0);
        waited += usize::from(intent.last_error.as_deref() == Some(reason));
    }
    assert!(
        waited > 40,
        "{waited} of 60 looks at the queue: {:#?}",
        run.told
    );
    let texts_of = |run: &Run, id: &str| files_in_the_cloud_folder(run, id);
    assert_eq!(texts_of(&run, &second)["main.rs"], "own s00004");
    assert!(!texts_of(&run, &first).contains_key("main.rs"));

    run.told.lock().expect("lines").clear();
    somebody_gives_the_path(&mut run, &first, "free");
    run.run_for(2_000_000);
    let lines = run.judge();
    let (here, there) = run.both_sides();
    let told = format!("{lines:?}\n{here:?}\n{there:?}\n{:#?}", run.told);
    assert!(lines.is_empty() && here == there, "{told}");
    let with_the_edit = there.iter().filter(|(_, body)| body == "own h00001");
    let with_the_edit: Vec<&str> = with_the_edit.map(|(name, _)| name.as_str()).collect();
    assert_eq!(with_the_edit, ["src/main.rs"], "{told}");
    assert_eq!(texts_of(&run, &second)["main.rs"], "own h00001", "{told}");
}

/// What somebody removes in the second folder goes here too: one file, and then the folder.
/// What the user removes here stays there, because nothing is at its path.
#[test]
fn a_removal_in_the_second_folder_of_a_name_goes_here() {
    let (mut run, first, second) = with_a_second_folder(SyncMode::TwoWay);
    let is_here = |run: &Run, name: &str| run.device.local(name).exists();
    let remove = |run: &mut Run, id: &str| {
        run.tell(format!("Cloud removes {id}"));
        let mut book = run.drive.book();
        book.objects.get_mut(id).expect("an object").trashed = true;
        let now = book.now_ms;
        book.gone_at.insert(id.to_string(), now);
        book.note_tree(id);
        drop(book);
        run.run_for(60_000);
        run.asks_for_a_scan();
        run.rest("a removal in the cloud");
    };
    let file = {
        let book = run.drive.book();
        let children = book.children(&second).into_iter();
        let mut named = children.filter(|child| child.name == "util.rs");
        named.next().expect("the file").id.clone()
    };
    remove(&mut run, &file);
    assert!(!is_here(&run, "src/util.rs") && is_here(&run, "src/main.rs"));

    run.told.lock().expect("lines").clear();
    run.step(Who::Here, &Step::Remove("src/same.rs".to_string()));
    run.run_for(60_000);
    run.asks_for_a_scan();
    run.rest("a removal here");
    assert!(!is_here(&run, "src/same.rs"));
    let stays = files_in_the_cloud_folder(&run, &second);
    assert!(stays.contains_key("same.rs"), "{:#?}", run.told);

    remove(&mut run, &second);
    assert!(!is_here(&run, "src/main.rs"), "{:#?}", run.told);
    // The folder that has the path is as before.
    assert!(is_here(&run, "src/a/index.js") && !run.drive.book().is_in_the_trash(&first));
}

/// A mirror removes no file here for a name either. In `push-only` the names of this device
/// hold, so the folder that got the name gets its own one back.
#[test]
fn a_mirror_keeps_the_files_of_the_second_folder_of_a_name() {
    for mode in [SyncMode::PullOnly, SyncMode::PushOnly] {
        let (run, first, second) = with_a_second_folder(mode);
        for (name, text) in [("main.rs", "own s00004"), ("util.rs", "own s00005")] {
            let body = std::fs::read_to_string(run.device.local(&format!("src/{name}")));
            assert_eq!(
                body.ok().as_deref(),
                Some(text),
                "{mode:?} {name}: {:#?}",
                run.told
            );
            assert_eq!(
                files_in_the_cloud_folder(&run, &second)[name],
                text,
                "{mode:?}"
            );
        }
        let own = if mode == SyncMode::PushOnly {
            "lib"
        } else {
            "src"
        };
        assert_eq!(run.drive.book().at(own), Some(first), "{mode:?}");
    }
}
