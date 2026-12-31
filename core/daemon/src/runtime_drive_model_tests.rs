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
use std::cell::RefCell;
use std::collections::{BTreeSet, VecDeque};
use std::sync::Condvar;
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread::ThreadId;
use vapor_providers::GoogleDriveProvider;
use vapor_providers::http::{HttpRequest, HttpResponse, HttpTransport, HttpTransportError};

#[path = "runtime_second_spellings_tests.rs"]
mod second_spellings;

#[path = "runtime_late_report_tests.rs"]
mod late_reports;
#[path = "runtime_names_tests.rs"]
mod names;
#[path = "runtime_twins_tests.rs"]
mod twins;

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
/// With `3/10` in the other variable, only the fourth of ten lines runs, the fourteenth,
/// and so on.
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
/// How many red runs of one program with one kind of fault tell all that happened.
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
    /// The objects that belong to another account, and those that a link opens.
    of_others: BTreeSet<String>,
    shared: BTreeSet<String>,
    /// How many objects one page of a listing holds. `None` for all of them.
    page: Option<usize>,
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
            return self.is_in_the_trash(id);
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
            // Vapor still has to empty the place of an earlier copy that the user moved.
            Who::Here => {
                (ledger.left_here).retain(|(at, _), act| is_another(act) || act.moved && at != path)
            }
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
        let of_a_copy = file.filter(|_| name_of_the_older_version(path).is_some());
        self.ledger.removed_copies.extend(of_a_copy);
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
            // A copy that moves with its folder is still the copy.
            let is_the_copy = |path| name_of_the_older_version(path).is_some();
            if is_the_copy(from) && !is_the_copy(to) {
                self.ledger.kept.remove(&file);
            }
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
        self.ledger.forgets_what_came_back();
        if let Some(file) = there.filter(|file| self.is_kept_apart_from(*file, id)) {
            let both_took_it = self.ledger.removed_copies.contains(&file);
            let why = format!("the user removed its copy, and the other device took {id}");
            self.ledger.is_gone(both_took_it.then_some(file), &why);
            return;
        }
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
                    // A copy that moves with its folder is still the copy.
                    if each == id && name_of_the_older_version(&path).is_some() {
                        self.ledger.kept.remove(&file);
                    }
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
        let of_the_path = of_the_path && !self.is_kept_apart_from(file, id);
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

    /// Vapor made the conflict copy at `copy` of the version of the cloud, because the file of
    /// this device is newer. From then on the user has that version there. `is_there` says
    /// whether the copy has a text.
    fn keeps_the_older_version(&mut self, copy: &str, is_there: impl Fn(&[u8]) -> bool) {
        let Some(name) = name_of_the_older_version(copy) else {
            return;
        };
        let mut was_at = self.ledger.was_at.iter();
        let version = was_at.find(|((at, text), _)| *at == name && is_there(text));
        let version = version.map(|(_, file)| *file);
        if let Some(file) = version.filter(|_| !self.ledger.here.contains_key(copy)) {
            self.ledger.here.insert(copy.to_string(), file);
            self.ledger.kept.insert(file);
            self.ledger
                .says(file, format!("Vapor keeps it here at {copy}"));
        }
    }

    /// Whether Vapor kept the file as a conflict copy, and `id` is not the object of the copy.
    /// What happens to that object takes nothing from the copy.
    fn is_kept_apart_from(&self, file: usize, id: &str) -> bool {
        let path = self.path_of(id).unwrap_or_default();
        self.ledger.kept.contains(&file) && name_of_the_older_version(&path).is_none()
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

    fn is_a_file(&self, id: &str) -> bool {
        self.objects.get(id).is_some_and(|object| !object.folder)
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
        if self.is_in_the_trash(id) && !self.reads_as_trashed(id) {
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
        vapor_shared::logging::given_out::note(&id);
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
            "ownedByMe": !self.of_others.contains(&object.id),
            "shared": self.shared.contains(&object.id),
            "createdTime": rfc3339(object.made_ms),
            "modifiedTime": rfc3339(object.changed_ms),
        });
        if !object.folder {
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
        let mut at = ROOT.to_string();
        for name in path.split('/').filter(|name| !name.is_empty()) {
            at = self
                .children(&at)
                .into_iter()
                .filter(|object| !object.trashed && object.name == name)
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
                if object.trashed {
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

/// What Google Drive answers to a create or a move into a file.
fn a_file_is_no_parent() -> HttpResponse {
    let errors = json!([{"domain": "global", "reason": "parentNotAFolder"}]);
    json_answer(403, &json!({"error": {"code": 403, "errors": errors}}))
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
        vapor_shared::logging::given_out::note(ROOT);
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
                    .map(|id| json!({"fileId": id, "file": book.describe(&book.objects[id])}))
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
                let from =
                    parameter(query, "pageToken").map_or(0, |at| at.parse().expect("a place"));
                let to = book
                    .page
                    .map_or(files.len(), |page| files.len().min(from + page));
                let mut answer = json!({"files": files[from..to]});
                if to < files.len() {
                    answer["nextPageToken"] = json!(to.to_string());
                }
                json_answer(200, &answer)
            }
            ("GET", ["files", "root"]) => json_answer(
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
                if book.is_a_file(&parent) {
                    return a_file_is_no_parent();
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
                // Google Drive refuses to move a folder into itself or below itself.
                if let Some(parent) = parameter(query, "addParents")
                    && book.tree(&id).contains(&parent)
                {
                    book.writes.push(format!("refused: {id} into itself"));
                    let errors = json!([{"domain": "global", "reason": "badRequest"}]);
                    return json_answer(400, &json!({"error": {"code": 400, "errors": errors}}));
                }
                if parameter(query, "addParents").is_some_and(|parent| book.is_a_file(&parent)) {
                    return a_file_is_no_parent();
                }
                // Only the owner puts a file into the trash.
                if said["trashed"].as_bool() == Some(true) && book.of_others.contains(&id) {
                    book.writes
                        .push(format!("refused: {id} is of somebody else"));
                    let errors =
                        json!([{"domain": "global", "reason": "insufficientFilePermissions"}]);
                    return json_answer(403, &json!({"error": {"code": 403, "errors": errors}}));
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
                if was_marked && !book.is_in_the_trash(&id) {
                    book.brings_back_what_it_held(&id);
                }
                if before.is_some() {
                    book.sent(&id);
                }
                match (folder, is_gone) {
                    (false, false) => book.vapor_wrote(&id, before, from),
                    (false, true) => book.vapor_removed(&id),
                    (true, false) => book.vapor_moved_the_folder(&id, from),
                    (true, true) => {}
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
    /// Google Drive refuses it for good.
    Refused,
}

#[derive(Default)]
struct GateState {
    /// Every request goes on: the daemon ends.
    open: bool,
    /// No request goes out any more: the daemon is killed.
    is_killed: bool,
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
        if std::thread::current().id() == self.owner {
            return Fault::None;
        }
        if state.is_killed {
            return Fault::NotMade;
        }
        if state.open {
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
    if parameter(query, "alt").as_deref() == Some("media") {
        label += " for its content";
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
            Fault::Refused => Ok(json_answer(403, &json!({"error": {"code": 403}}))),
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

/// The name of the file of which `path` is a conflict copy with the older version.
fn name_of_the_older_version(path: &str) -> Option<String> {
    let (folder, name) = path.rsplit_once('/').unwrap_or(("", path));
    let copy = crate::conflict::parse_conflict_copy_name(name)?;
    let is_older = copy.device_id == vapor_shared::constants::conflict::OLDER_VERSION;
    let name = format!("{folder}/{}", copy.canonical_file_name);
    is_older.then(|| name.trim_start_matches('/').to_string())
}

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
    /// The versions of the cloud that Vapor kept as a conflict copy, until a person gives the
    /// copy another name.
    kept: BTreeSet<usize>,
    /// Those of which the user removed the copy, until the version is on this device again. The
    /// next act of the other device on the object of the version ends it.
    removed_copies: BTreeSet<usize>,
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

    /// The version is on this device again, by a backup or by Vapor. So what the user removed
    /// before was not the last copy of it.
    fn forgets_what_came_back(&mut self) {
        let is_here = |file: &usize| {
            self.came_down.contains(file) || self.here.values().any(|held| held == file)
        };
        self.removed_copies.retain(|file| !is_here(file));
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
        Self::of(seed, number(AGAIN).is_some_and(is_one))
    }

    fn of(seed: u64, saves_again: bool) -> Self {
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
        let of_its_own = || Away::of(seed, number(AWAY)?, script.len());
        Self {
            from: seed,
            saves_again,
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
        let parts = if self.in_parts { "+parts" } else { "" };
        let share = self.one_write_in.filter(|_| faults);
        let share = share.map(|one_in| one_in.to_string());
        let faults = format!("{faults}{}{again}{parts}", share.unwrap_or_default());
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
        let mut plan = Self::of(seed, parts[3].contains("+again"));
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

/// The texts of the files on this device at one moment. Each file is read one time.
struct Texts<'run> {
    device: &'run Device,
    read: RefCell<BTreeMap<String, Option<Vec<u8>>>>,
}

impl<'run> Texts<'run> {
    fn of(device: &'run Device) -> Self {
        Self {
            device,
            read: RefCell::default(),
        }
    }

    fn is_at(&self, path: &str, text: &[u8]) -> bool {
        let mut read = self.read.borrow_mut();
        let read_it = || std::fs::read(self.device.local(path)).ok();
        let here = read.entry(path.to_string()).or_insert_with(read_it);
        here.as_deref() == Some(text)
    }
}

struct Run {
    device: Device,
    drive: Arc<Drive>,
    rng: Rng,
    faults: bool,
    /// See [`FAULTS`].
    one_write_in: Option<u64>,
    /// What happens to such a write.
    unanswered: Vec<Fault>,
    told: Told,
    /// See [`STRICT`].
    strict: bool,
    /// How many files the user wrote: no two have the same time.
    written: u32,
    /// What becomes of a request that waits, and when ([`Self::run_on_a_network`]).
    on_the_way: BTreeMap<u64, (u64, Fault)>,
    /// It counts the workers of the daemon that runs.
    waker: Arc<TickWaker>,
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
            unanswered: vec![Fault::AnswerLost, Fault::Late(200), Fault::Late(6_000)],
            told,
            strict: true,
            written: 0,
            on_the_way: BTreeMap::new(),
            waker: Arc::default(),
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
        self.drive.gate.state().is_killed = false;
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

    /// The daemon is killed and starts again. What is on its way still arrives.
    fn is_killed_and_starts(&mut self) {
        self.drive.gate.state().is_killed = true;
        self.restart();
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
        let report = self.device.tick(advance_ms);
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
    fn came_down(&self, book: &Book, texts: &Texts<'_>) -> BTreeSet<usize> {
        let held = book.ledger.there.iter();
        let held = held.filter(|(id, _)| !book.is_in_the_trash(id));
        let is_here = |(id, file): &(&String, &usize)| {
            let path = book.path_of(id).unwrap_or_default();
            texts.is_at(&path, &book.ledger.files[**file].0)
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
        let texts = Texts::of(&self.device);
        let mut book = self.drive.book();
        for copy in &busy {
            book.keeps_the_older_version(copy, |text| texts.is_at(copy, text));
        }
        let places: Vec<String> = book.ledger.here.keys().cloned().collect();
        for path in &places {
            book.joins(path);
        }
        let taken = std::mem::take(&mut book.ledger.taken).into_iter();
        let is_on_both_sides = |(path, body): &(String, Vec<u8>)| {
            let there = book.at(path).map(|id| &book.objects[&id].body);
            texts.is_at(path, body) && there == Some(body)
        };
        let taken = taken.filter(|at| !is_on_both_sides(at)).collect();
        book.ledger.taken = taken;
        // A removal is over when the file is there again, or when Vapor has nothing to
        // carry any more: the index has the file no more.
        book.ledger.came_down = self.came_down(&book, &texts);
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
            .filter(|(path, file)| !texts.is_at(path, &book.ledger.files[**file].0))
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
            let has_it = |at: &String| !book.ledger.here.contains_key(at) && texts.is_at(at, body);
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
        ledger.forgets_what_came_back();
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
            true if many.is_some() => self.rng.pick(&self.unanswered),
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

    /// As [`Self::run_for`], for a time in which the test only waits for the outcome. While
    /// nothing is in work, the clock goes in the long steps of [`Self::come_to_rest`].
    fn run_out(&mut self, ms: u64) {
        self.run_out_by(ms, 6_000);
    }

    /// [`Self::run_out`] with long steps of `long_ms`.
    fn run_out_by(&mut self, ms: u64, long_ms: u64) {
        let until = self.device.now_ms + ms;
        let mut quiet = 0;
        while self.device.now_ms < until {
            self.let_others_go(None, None);
            if self.waits_for_a_worker(None) {
                continue;
            }
            let step = if quiet < 2 { 1_000 } else { long_ms };
            let nothing_active = self.tick((until - self.device.now_ms).min(step));
            let walks = self.device.runtime().running_reconcile_intent_id.is_some();
            quiet = if nothing_active && !walks {
                quiet + 1
            } else {
                0
            };
        }
    }

    /// Makes `steps` with the ignore files here, and waits until their rules are in force.
    /// Vapor reads these files on a thread of its own, and it asks the feed nothing
    /// meanwhile. The first tick is longer than the time between two polls, so one is due
    /// when the rules come, on a slow machine as on a fast one. It goes out in that tick or,
    /// after an answer that is still to be taken, in the next one. Its news counts before
    /// what a scan finds.
    fn changes_the_rules_with_a_poll(&mut self, steps: &[Step]) {
        let filter = self.device.runtime().path_filter.clone().expect("a filter");
        let landed = filter.rebuilds_landed();
        for step in steps {
            self.step(Who::Here, step);
        }
        self.tick(120_000);
        crate::test_wait::until("the new rules", || {
            let are_in_force = filter.rebuilds_landed() > landed && !filter.rebuild_pending();
            if !are_in_force {
                self.tick(1);
            }
            are_in_force
        });
    }

    /// The feed tells of the object at `path` now, and of nothing else that it kept back.
    fn the_feed_tells_of(&mut self, path: &str) {
        let mut book = self.drive.book();
        let (now, id) = (book.now_ms, book.at(path).expect("the object"));
        book.lag_ms = 0;
        book.log.retain(|(at, _)| *at <= now);
        book.note(&id);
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

    /// The user makes `count` files with names that begin with `new-`.
    fn has_new_files(&mut self, count: usize) {
        for file in 0..count {
            self.here(&Step::Write {
                path: format!("new/new-{file}.txt"),
                body: format!("own n{file:05}"),
                at_one_time: false,
            });
        }
    }

    /// How many of them are in the cloud.
    fn new_files_up(&self) -> usize {
        let book = self.drive.book();
        let all = book.objects.values();
        all.filter(|object| object.name.starts_with("new-")).count()
    }

    /// Runs on a network where `fate` says what becomes of each request, and at what
    /// time the device knows: an answer takes one tick. Ends when `is_over`, and gives
    /// how many seconds that took. `None` after `limit_s` seconds.
    fn run_on_a_network(
        &mut self,
        limit_s: u64,
        mut fate: impl FnMut(&mut Rng, u64, &str) -> (u64, Fault),
        is_over: impl Fn(&Self) -> bool,
    ) -> Option<u64> {
        let began = self.device.now_ms;
        while self.device.now_ms < began + limit_s * 1_000 {
            self.tick(constants::engine::DEBOUNCE_TICK_MILLIS);
            let now = self.device.now_ms;
            let mut waiting: Vec<(String, u64)> = {
                let state = self.drive.gate.state();
                let all = state.waiting.iter();
                all.map(|(ticket, waiting)| (waiting.label.clone(), *ticket))
                    .collect()
            };
            waiting.sort();
            for (label, ticket) in waiting {
                let (at, fault) = match self.on_the_way.get(&ticket) {
                    Some(known) => *known,
                    None => fate(&mut self.rng, now, &label),
                };
                self.on_the_way.insert(ticket, (at, fault));
                if at <= now {
                    self.on_the_way.remove(&ticket);
                    self.let_go(ticket, fault);
                }
            }
            if is_over(self) {
                return Some((self.device.now_ms - began) / 1_000);
            }
        }
        None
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
            Step::WriteNextTo { .. } => false,
            Step::Remove(path) => {
                let target = self.device.local(path);
                if target.symlink_metadata().is_err() {
                    return false;
                }
                let gone = self.files_at(&target);
                let mut paths = vec![target.clone()];
                paths.extend(local_tree_state(&target).into_keys());
                let is_whole = match target.is_dir() {
                    true => std::fs::remove_dir_all(&target).is_ok(),
                    false => std::fs::remove_file(&target).is_ok(),
                };
                self.user_removed(gone, paths, is_whole)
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
                book.ledger.came_down = self.came_down(&book, &Texts::of(&self.device));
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
                at = match book.at(&walked) {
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
            Step::WriteInto { .. } | Step::Restart => false,
        }
    }

    /// The user removed `files`, and `paths` is all that the removal had to take. The removal
    /// of a folder stops when a worker of Vapor makes a file in it at that moment. What went
    /// before that is gone all the same. `false` when nothing is.
    fn user_removed(
        &mut self,
        mut files: Vec<(String, Vec<u8>)>,
        mut paths: Vec<PathBuf>,
        is_whole: bool,
    ) -> bool {
        if !is_whole {
            let all = files.len();
            let stays = |path: &Path| path.symlink_metadata().is_ok();
            files.retain(|(name, _)| !stays(&self.device.local(name)));
            paths.retain(|path| !stays(path));
            let went = files.len();
            self.tell(format!(
                "     the removal stops: {went} of {all} files went"
            ));
        }
        let mut book = self.drive.book();
        for (name, body) in &files {
            book.user_takes(name, body);
        }
        drop(book);
        for path in paths.iter().rev() {
            self.touched(path, FsEventKind::Removed);
        }
        !paths.is_empty()
    }

    fn step(&mut self, who: Who, step: &Step) {
        let made = match who {
            Who::Here => self.here(step),
            Who::Cloud => self.there(step),
        };
        let mut book = self.drive.book();
        let changes = book.log.len();
        book.ledger.are_in_the_feed(changes);
        drop(book);
        let shown = if made { "" } else { " (not possible)" };
        self.tell(format!("{who:?} {step:?}{shown}"));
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
                wrong.push(format!("RESTLESS {pass}: {why}"));
                return wrong;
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
        let only_here: Vec<_> = one.difference(&other).collect();
        let only_there: Vec<_> = other.difference(&one).collect();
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

/// Loses a file of both sides, with no step of a person: as if Vapor removed it. Google
/// Drive can have several objects of that name, and each one goes.
fn lose(run: &Run, path: &str) {
    std::fs::remove_file(run.device.local(path)).expect("the file here");
    let mut book = run.drive.book();
    let mut object = Some(book.at(path).expect("the object"));
    while let Some(id) = object {
        book.objects.get_mut(&id).expect("the object").trashed = true;
        book.vapor_removed(&id);
        object = book.at(path);
    }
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
    two_devices_make_one_new_folder(Part::All);
    twins::an_equal_file_when_the_first_one_leaves(Part::All);
    a_removal_while_two_folders_become_one(Part::All);
    new_folders_with_lost_answers_and_stops(Part::All);
    a_new_folder_at_the_place_of_a_moved_one(Part::All);
    a_write_with_the_old_date_goes_up_when_its_folder_took_a_name(Part::All);
    a_list_and_a_rename_of_this_device(Part::All);
    a_save_with_no_answer_that_lands_in_the_trash(Part::All);
    each_of_two_equal_files_keeps_its_object(Part::All);
    swap_two_names_and_swap_back(Part::All);
}

/// An answer within one tick, for each request.
fn a_good_network(_: &mut Rng, now: u64, _: &str) -> (u64, Fault) {
    (now, Fault::None)
}

/// For ten minutes no request gets an answer, and none is refused: each one hangs until
/// its time is over. The next file is up soon after the network is back, though a check
/// of the cloud folder hangs then. On a network that is slow from then on, the status
/// says no longer that the cloud is away.
#[test]
#[cfg_attr(windows, ignore = "no number and no change time of a file there yet")]
fn files_go_up_soon_after_a_time_with_no_answer() {
    let mut run = Run::in_sync();
    run.has_new_files(20);
    let limit_ms = constants::provider::HTTP_SOCKET_TIMEOUT_SECONDS * 1_000;
    let silent = |_: &mut Rng, now: u64, _: &str| (now + limit_ms, Fault::NotMade);
    run.run_on_a_network(600, silent, |_| false);
    assert_eq!(run.new_files_up(), 0);
    let runtime = run.device.runtime();
    let blocked = runtime.state_db().blocked_depth();
    assert_eq!(blocked.expect("count"), 0, "an outage blocks no file");
    assert!(runtime.cloud_unreachable(), "the status says so");

    let took = run.run_on_a_network(600, a_good_network, |run| run.new_files_up() > 0);
    assert!(took.is_some_and(|seconds| seconds <= 20), "{took:?}");

    run.run_on_a_network(600, silent, |run| run.device.runtime().cloud_unreachable());
    let slow = |_: &mut Rng, now: u64, _: &str| (now + 8_000, Fault::None);
    let says_no_more = |run: &Run| !run.device.runtime().cloud_unreachable();
    let took = run.run_on_a_network(600, slow, says_no_more);
    assert!(took.is_some_and(|seconds| seconds <= 180), "{took:?}");
}

/// An upload gets no answer, and no request after it ends at all, as when each one waits
/// for the one before it. The checks of the cloud folder do not pile up.
#[test]
#[cfg_attr(windows, ignore = "no number and no change time of a file there yet")]
fn checks_that_never_end_do_not_pile_up() {
    let mut run = Run::in_sync();
    run.has_new_files(1);
    let is_silent = std::cell::Cell::new(false);
    let fate = |_: &mut Rng, now: u64, label: &str| {
        if is_silent.get() {
            return (now + 86_400_000, Fault::NotMade);
        }
        is_silent.set(label.starts_with("POST"));
        let is_lost = is_silent.get();
        (now, if is_lost { Fault::NotMade } else { Fault::None })
    };
    run.run_on_a_network(600, fate, |_| false);
    let hung = run.device.runtime().hung_checks.len();
    assert_eq!(hung, constants::engine::HUNG_CLOUD_CHECKS_KEPT);
}

/// The uploads of one file never get an answer, and all other requests do. That file
/// counts as one that cannot sync, and it stops no other file.
#[test]
#[cfg_attr(windows, ignore = "no number and no change time of a file there yet")]
fn a_file_whose_uploads_get_no_answer_cannot_sync_and_stops_no_other() {
    const FILES: usize = 20;
    let mut run = Run::in_sync();
    run.has_new_files(FILES);
    let fate = |_: &mut Rng, now: u64, label: &str| {
        let is_it = label.starts_with("POST") && label.ends_with("name new-0.txt");
        (now, if is_it { Fault::NotMade } else { Fault::None })
    };
    let others = |run: &Run| run.new_files_up() == FILES - 1;
    let took = run.run_on_a_network(300, fate, others);
    assert!(took.is_some_and(|seconds| seconds <= 60), "{took:?}");
    let cannot = |run: &Run| {
        run.device
            .runtime()
            .state_db()
            .blocked_depth()
            .expect("count")
            == 1
    };
    let took = run.run_on_a_network(300, fate, cannot);
    assert!(
        took.is_some(),
        "the file never counted as one that cannot sync"
    );
}

/// The network goes while a scan has asked for folders. Their failures come after the
/// network is back, and say nothing about that moment: the scan asks again, and finds
/// what no feed told.
#[test]
#[cfg_attr(windows, ignore = "no number and no change time of a file there yet")]
fn a_scan_asks_again_for_the_folders_of_a_time_with_no_answer() {
    let mut run = Run::in_sync();
    {
        let mut book = run.drive.book();
        for folder in ["lib/a", "lib/b", "src"] {
            let parent = book.at(folder).expect("a folder");
            let body = format!("found in {folder}").into_bytes();
            book.make(&parent, "found.txt", false, body, BTreeMap::new());
            book.log.pop();
        }
    }
    let now = run.now();
    let runtime = &mut run.device.running().runtime;
    runtime.enqueue_whole_scope_reconcile(now).expect("a scan");
    // The scan has the list of the root, and the lists of its folders hang.
    let began = run.device.now_ms;
    let of_the_root = format!("'{ROOT}' in parents");
    let hung = std::cell::Cell::new(0);
    let the_lists_hang = |_: &mut Rng, now: u64, label: &str| {
        let of_the_scan = label.contains("in parents") && !label.contains("name = ");
        if !of_the_scan || label.contains(&of_the_root) {
            return (now, Fault::None);
        }
        hung.set(hung.get() + 1);
        (began + 60_000, Fault::NotMade)
    };
    run.run_on_a_network(20, the_lists_hang, |_| hung.get() > 1);
    assert!(hung.get() > 1, "lists on their way: {}", hung.get());

    // Now an upload meets the outage, which ends long before these lists do.
    run.has_new_files(5);
    let outage = |_: &mut Rng, now: u64, _: &str| (now, Fault::NotMade);
    let is_away = |run: &Run| run.device.runtime().the_cloud_is_away();
    let took = run.run_on_a_network(20, outage, is_away);
    assert!(took.is_some(), "the cloud is away");
    run.run_on_a_network(120, a_good_network, |_| false);
    for folder in ["lib/a", "lib/b", "src"] {
        let found = run.device.local(&format!("{folder}/found.txt"));
        assert!(found.is_file(), "the scan compared {folder}");
    }
    let queued = run.device.runtime().state_db().queue_depth();
    assert_eq!(queued.expect("depth"), 0, "the scan ended");
    let told = run.told.lock().expect("lines").clone();
    let failed = |line: &&String| line.contains("log:") && line.contains("scan");
    let failed: Vec<_> = told.iter().filter(failed).collect();
    assert!(failed.is_empty(), "{failed:#?}");
}

/// One request of ten gets no answer, as on a weak network, and the others go on. New work
/// does not wait for the ones that are lost: nine files of ten are up nearly as soon as on a
/// good network, which takes 9 seconds. A wait for the next check at each lost one takes 15 to
/// 40.
#[test]
#[cfg_attr(windows, ignore = "no number and no change time of a file there yet")]
fn a_weak_network_holds_no_new_work_back() {
    const FILES: usize = 200;
    for order in 1..=3 {
        let mut run = Run::in_sync_after(order);
        run.has_new_files(FILES);
        let weak = |rng: &mut Rng, now: u64, _: &str| match rng.one_in(10) {
            true => (now, Fault::NotMade),
            false => (now, Fault::None),
        };
        let most_are_up = |run: &Run| run.new_files_up() >= FILES * 9 / 10;
        let took = run.run_on_a_network(300, weak, most_are_up);
        assert!(took.is_some_and(|seconds| seconds <= 20), "{took:?}");
    }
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

/// The user makes a file, and another device made an older one with that name and `text`. So
/// Vapor keeps the version of the cloud as a conflict copy. With it comes the name of the copy
/// and its upload, which waits.
fn a_copy_of_the_cloud_version(text: &str) -> (Run, String, u64) {
    let mut run = two_saves(text);
    let upload = "POST files name new~conflict-";
    run.reaches(upload, None, 250);
    let copy = the_copy(&run, text);
    let held = run.waiting(upload);
    (run, copy, held)
}

/// The same, but the save of the user waits next to the upload of the copy. It found the
/// version in its place.
fn a_copy_next_to_the_save(mut run: Run, text: &str) -> (Run, String, [u64; 2]) {
    let version = run.drive.book().at("src/new.rs").expect("the object");
    let save = format!("PATCH files/{version}");
    let both = ["POST files name new~conflict-", &save];
    // Any of the two can come first.
    run.reaches(&both.join("|"), None, 250);
    let first = run.waiting(&both.join("|"));
    let waits = |label: &&str| {
        let state = run.drive.gate.state();
        let mut waiting = state.waiting.values();
        waiting.any(|waiting| waiting.label.contains(*label))
    };
    if let Some(other) = both.into_iter().find(|label| !waits(label)) {
        run.reaches(other, Some(first), 250);
    }
    let copy = the_copy(&run, text);
    let held = both.map(|label| run.waiting(label));
    (run, copy, held)
}

/// The other device saves `text` at `src/new.rs`, and the user another text.
fn two_saves(text: &str) -> Run {
    let mut run = Run::in_sync();
    run.step(Who::Cloud, &write("src/new.rs", text));
    run.tick(3_000);
    run.step(Who::Here, &write("src/new.rs", "own h00001"));
    run
}

/// The name of the copy that Vapor made of the version with `text`.
fn the_copy(run: &Run, text: &str) -> String {
    let copy = run.copies_of("src/new.rs").remove(0);
    let kept = std::fs::read(run.device.local(&copy)).expect("the copy");
    assert_eq!(kept, text.as_bytes());
    copy
}

/// Nothing is wrong, and then Vapor loses the file at `path`: that has to count.
fn is_right_until_vapor_loses(mut run: Run, path: &str, case: &str) {
    assert_eq!(run.judge(), Vec::<String>::new(), "{case}");
    lose(&run, path);
    a_file_is_lost(
        run,
        "the licence of all",
        &format!("{case}, and {path} is lost"),
    );
}

fn a_file_is_lost(mut run: Run, text: &str, case: &str) {
    let wrong = run.judge();
    let lost = format!("LOST {text:?}");
    let is_red = wrong.iter().any(|line| line.starts_with(&lost));
    assert!(is_red, "{case}: {wrong:?}");
}

/// The version of the cloud that Vapor keeps as a conflict copy has the text of three more
/// files. The user replaces or removes one of them, or the copy, also before the copy is up,
/// and no file is lost. When Vapor then loses another one, that counts.
#[test]
#[cfg_attr(windows, ignore = "no number and no change time of a file there yet")]
fn a_copy_of_the_cloud_version_stands_for_no_other_equal_file() {
    let (one, other) = ("lib/a/LICENSE", "lib/b/LICENSE");
    for (saves, takes, is_early) in [
        (true, one, false),
        (true, one, true),
        (false, one, false),
        (false, one, true),
        (true, "the copy", true),
        (false, "the copy", true),
    ] {
        for loses in [other, "the copy"] {
            if takes == loses {
                continue;
            }
            let case = format!("saves: {saves}, {takes}, early: {is_early}");
            let (mut run, copy, upload) = a_copy_of_the_cloud_version("the licence of all");
            assert!(run.cloud_has("src/new.rs", "the licence of all"), "{case}");
            let at = |name: &str| if name == "the copy" { &copy } else { name }.to_string();
            if !is_early {
                run.let_go(upload, Fault::None);
                run.rest(&case);
            }
            run.step(
                Who::Here,
                &match saves {
                    true => write(&at(takes), "own h00002"),
                    false => Step::Remove(at(takes)),
                },
            );
            if is_early {
                run.let_go(upload, Fault::None);
            }
            is_right_until_vapor_loses(run, &at(loses), &case);
        }
    }
}

/// The save of the user is up before the copy of the version, so the copy is the last place of
/// that version. It counts, whatever comes to the name before the copy is up: the next save of
/// the user, the same text again, or an equal file.
#[test]
#[cfg_attr(windows, ignore = "no number and no change time of a file there yet")]
fn a_copy_that_is_the_last_place_of_the_cloud_version_counts() {
    let text = "the licence of all";
    let path = |name: &str| name.to_string();
    let user = |step: Step| (Who::Here, step);
    let other = |step: Step| (Who::Cloud, step);
    let next_save = || user(write("src/new.rs", "own h00002"));
    let equal_file = [
        other(Step::Remove(path("src/new.rs"))),
        other(Step::Rename(path("lib/b/LICENSE"), path("src/new.rs"))),
    ];
    let same_text = other(write("src/new.rs", text));
    // What comes before the save is up, before the copy is up, and at the end. And what Vapor
    // loses then.
    for (case, first, then, last, loses) in [
        (
            "a save before",
            vec![next_save()],
            vec![],
            vec![],
            "the copy",
        ),
        (
            "a save after",
            vec![],
            vec![next_save()],
            vec![],
            "the copy",
        ),
        (
            "the same text",
            vec![],
            vec![same_text],
            vec![user(write("lib/a/LICENSE", "own h00003"))],
            "src/new.rs",
        ),
        (
            "an equal file",
            vec![],
            equal_file.to_vec(),
            vec![other(write("src/new.rs", "own c00001"))],
            "the copy",
        ),
    ] {
        let (mut run, copy, upload) = a_copy_of_the_cloud_version(text);
        let object = run.drive.book().at("src/new.rs").expect("the object");
        let does = |run: &mut Run, steps: Vec<(Who, Step)>| {
            for (who, step) in steps {
                run.step(who, &step);
            }
        };
        does(&mut run, first);
        let save = format!("PATCH files/{object}");
        run.reaches(&save, Some(upload), 250);
        run.let_go(run.waiting(&save), Fault::None);
        assert!(!run.cloud_has("src/new.rs", text), "{case}");
        does(&mut run, then);
        run.tick(250);
        run.let_go(upload, Fault::None);
        run.rest(case);
        does(&mut run, last);
        let loses = if loses == "the copy" { &copy } else { loses };
        is_right_until_vapor_loses(run, loses, case);
    }
}

/// Vapor loses the conflict copy that it made of the version of the cloud. That counts, also
/// when the user or the other device saves over the version at the name in that moment.
#[test]
#[cfg_attr(windows, ignore = "no number and no change time of a file there yet")]
fn a_lost_copy_counts_when_a_save_takes_the_version_at_the_name() {
    let text = "own c00001";
    for (who, is_up) in [(Who::Here, false), (Who::Cloud, false), (Who::Cloud, true)] {
        let (mut run, copy, upload) = a_copy_of_the_cloud_version(text);
        let next = write("src/new.rs", "the next save");
        if is_up {
            run.let_go(upload, Fault::None);
            run.tick(250);
            run.step(who, &next);
            lose(&run, &copy);
        } else {
            run.step(who, &next);
            vapor_takes_here(&run, &copy);
            run.let_go(upload, Fault::NotMade);
        }
        a_file_is_lost(
            run,
            text,
            &format!("{who:?} saves, the copy is up: {is_up}"),
        );
    }
}

/// The user removes a folder, and the removal stops in the middle of it. The files that went are
/// removed by the user, and those that are still there are not: a loss of one of them counts.
#[test]
fn a_removal_that_stops_counts_for_what_went() {
    for loses_one in [false, true] {
        let mut run = Run::in_sync();
        let folder = run.device.local("lib");
        let files = run.files_at(&folder);
        let mut paths = vec![folder.clone()];
        paths.extend(local_tree_state(&folder).into_keys());
        std::fs::remove_dir_all(folder.join("a")).expect("the first half");
        assert!(run.user_removed(files, paths, false));
        if loses_one {
            lose(&run, "lib/b/index.js");
            a_file_is_lost(run, "own s00002", "the half that stayed");
            continue;
        }
        assert_eq!(run.judge(), Vec::<String>::new());
        let (_, there) = run.both_sides();
        let has = |folder: &str| there.iter().any(|(name, _)| name.starts_with(folder));
        assert_eq!(["lib/a/", "lib/b/"].map(has), [false, true]);
    }
}

/// The same in a step of a program. The folder above takes no change, so the files go and the
/// folder of them stays.
#[test]
#[cfg(unix)]
fn a_step_whose_removal_stops_counts_for_what_went() {
    use std::os::unix::fs::PermissionsExt;
    for loses_one in [false, true] {
        let mut run = Run::in_sync();
        let above = run.device.local("lib");
        let allow = |mode: u32| {
            let mode = std::fs::Permissions::from_mode(mode);
            std::fs::set_permissions(&above, mode).expect("its mode");
        };
        allow(0o555);
        run.step(Who::Here, &Step::Remove("lib/b".to_string()));
        allow(0o755);
        assert!(run.device.local("lib/b").is_dir());
        let told = run.told.lock().expect("lines").join("\n");
        assert!(told.contains("the removal stops: 2 of 2 files went"));
        if loses_one {
            lose(&run, "lib/a/index.js");
            a_file_is_lost(run, "own s00000", "a file next to that folder");
            continue;
        }
        assert_eq!(run.judge(), Vec::<String>::new());
        let (_, there) = run.both_sides();
        let has = |folder: &str| there.iter().any(|(name, _)| name.starts_with(folder));
        assert_eq!(["lib/a/", "lib/b/"].map(has), [true, false]);
    }
}

/// The user removes the folder with the conflict copy in it before the copy is up, and the other
/// device saves over its own version. Two persons took that version away, so it is not lost.
#[test]
#[cfg_attr(windows, ignore = "no number and no change time of a file there yet")]
fn a_version_is_gone_when_the_user_removes_its_copy_and_the_other_device_saves_over_it() {
    let (mut run, _, upload) = a_copy_of_the_cloud_version("own c00001");
    run.step(Who::Here, &Step::Remove("src".to_string()));
    run.step(Who::Cloud, &write("src/new.rs", "own c00002"));
    run.let_go(upload, Fault::NotMade);
    assert_eq!(run.judge(), Vec::<String>::new());
}

/// The other device saves over, removes, or moves the version of which Vapor has a copy. The user
/// gives that copy another place, makes a new file from it, or puts it back with its folder, or
/// a person renames the folder. The text stays there. When Vapor then takes it away on both
/// sides, that counts.
#[test]
#[cfg_attr(windows, ignore = "no number and no change time of a file there yet")]
fn the_copy_of_a_version_counts_wherever_the_user_puts_it() {
    let text = "own c00001";
    let path = |name: &str| name.to_string();
    let user = |step: Step| (Who::Here, step);
    let other = |step: Step| (Who::Cloud, step);
    let moves = |from: &str, to: &str| user(Step::Rename(path(from), path(to)));
    let saves = || other(write("src/new.rs", "own c00002"));
    let removes = || other(Step::Remove(path("src/new.rs")));
    for (case, is_here_first) in (0..20).map(|nth| (nth / 2, nth % 2 == 0)) {
        let (mut run, copy, save) = a_copy_that_is_up(two_saves(text), text);
        let to_the_name = moves(&copy, "src/new.rs");
        let away = user(Step::Remove(copy.clone()));
        let (acts, at) = match case {
            0 => (vec![saves(), to_the_name], "src/new.rs"),
            1 => (vec![removes(), to_the_name], "src/new.rs"),
            2 => {
                let to_another_name = Step::Rename(path("src/new.rs"), path("src/other.rs"));
                (vec![other(to_another_name), to_the_name], "src/new.rs")
            }
            3 => {
                let and_on = moves("src/new.rs", "kept.txt");
                (vec![saves(), to_the_name, and_on], "kept.txt")
            }
            4 => {
                let free = user(Step::Remove(path("src/new.rs")));
                let again = user(Step::Copy(copy.clone(), path("src/new.rs")));
                (vec![saves(), free, again, away], "src/new.rs")
            }
            5 => {
                let again = user(write("src/new.rs", text));
                (vec![removes(), again, away], "src/new.rs")
            }
            6 => {
                let backup = user(Step::Copy(path("src"), path("backup")));
                let free = user(Step::Remove(path("src")));
                (
                    vec![backup, free, moves("backup", "src"), saves()],
                    copy.as_str(),
                )
            }
            7 => {
                let backup = user(Step::Copy(path("src"), path("backup")));
                let free = user(Step::Remove(path("src")));
                (
                    vec![backup, free, saves(), moves("backup", "src")],
                    copy.as_str(),
                )
            }
            8 => {
                let its_folder = other(Step::Rename(path("src"), path("code")));
                let and_saves = other(write("code/new.rs", "own c00002"));
                (vec![its_folder, and_saves], copy.as_str())
            }
            _ => (vec![moves("src", "code"), saves()], "the copy in code"),
        };
        let at = match at {
            "the copy in code" => copy.replacen("src", "code", 1),
            at => path(at),
        };
        for (who, step) in &acts {
            run.step(*who, step);
        }
        vapor_takes_all(&run, &at, text, is_here_first);
        run.let_go(save, Fault::NotMade);
        a_file_is_lost(run, text, &format!("{acts:?}, here first: {is_here_first}"));
    }
}

/// The conflict copy of the version with `text` is up, and the save of the user still waits. So
/// that save cannot land on the version, which Vapor would then keep once more.
fn a_copy_that_is_up(run: Run, text: &str) -> (Run, String, u64) {
    let (mut run, copy, [upload, save]) = a_copy_next_to_the_save(run, text);
    run.let_go(upload, Fault::None);
    goes_until(&mut run, save, |run| run.cloud_has(&copy, text));
    (run, copy, save)
}

/// Lets each request but `held` go on until `is_done`.
fn goes_until(run: &mut Run, held: u64, is_done: impl Fn(&Run) -> bool) {
    let mut rounds = 0..80;
    while !is_done(run) {
        rounds.next().expect("an end");
        run.let_others_go(Some(held), None);
        run.tick(250);
    }
}

/// The user removes the conflict copy. Then the version gets another name in the cloud, where
/// the user has an own file too, so Vapor makes a second copy of the same version. Nobody
/// removed that one, so it counts when the other device acts on the version and Vapor then
/// loses the copy.
#[test]
#[cfg_attr(windows, ignore = "no number and no change time of a file there yet")]
fn the_second_copy_of_a_version_counts() {
    let text = "own c00001";
    let path = |name: &str| name.to_string();
    for (saves, is_here_first) in [(true, true), (true, false), (false, true), (false, false)] {
        let (mut run, copy, save) = a_copy_that_is_up(two_saves(text), text);
        run.step(Who::Here, &Step::Remove(copy.clone()));
        goes_until(&mut run, save, |run| !run.cloud_has(&copy, text));
        let to_another_name = Step::Rename(path("src/new.rs"), path("src/other.rs"));
        run.step(Who::Cloud, &to_another_name);
        run.step(Who::Here, &write("src/other.rs", "own h00002"));
        goes_until(&mut run, save, |run| {
            !run.copies_of("src/other.rs").is_empty()
        });
        let second = run.copies_of("src/other.rs").remove(0);
        let act = match saves {
            true => write("src/other.rs", "own c00002"),
            false => Step::Remove(path("src/other.rs")),
        };
        run.step(Who::Cloud, &act);
        vapor_takes_all(&run, &second, text, is_here_first);
        run.let_go(save, Fault::NotMade);
        a_file_is_lost(run, text, &format!("{act:?}, here first: {is_here_first}"));
    }
}

/// Vapor takes `text` away on both sides: the file at `at` here, and each object with it.
fn vapor_takes_all(run: &Run, at: &str, text: &str, is_here_first: bool) {
    if is_here_first {
        vapor_takes_here(run, at);
    }
    let there = run.both_sides().1;
    for (held, _) in there.iter().filter(|(_, body)| body == text) {
        vapor_takes(run, held);
    }
    if !is_here_first {
        vapor_takes_here(run, at);
    }
}

/// The user puts a backup of the folder `lib` in its place, two times, and the other device does
/// the same with a backup of `lib/a`. Both have the files that they had before. The object of the
/// first backup stands at its old place until Vapor removes it, and it is no file of its own.
#[test]
#[cfg_attr(windows, ignore = "no number and no change time of a file there yet")]
fn a_folder_that_both_sides_replace_by_a_copy_has_its_files_one_time() {
    let path = |name: &str| name.to_string();
    let mut run = Run::in_sync();
    for backup in ["backup", "backup-2"] {
        run.step(Who::Here, &Step::Copy(path("lib"), path(backup)));
        if backup == "backup" {
            run.rest("the first backup");
        }
        run.step(Who::Here, &Step::Remove(path("lib")));
        run.step(Who::Here, &Step::Rename(path(backup), path("lib")));
    }
    run.step(Who::Cloud, &Step::Copy(path("lib/a"), path("other")));
    run.step(Who::Cloud, &Step::Remove(path("lib/a")));
    run.step(Who::Cloud, &Step::Rename(path("other"), path("lib/a")));
    is_right_until_vapor_loses(run, "lib/a/LICENSE", "both sides");
}

/// A person gives the conflict copy another name, on any side. From then on it is a file as
/// each other, and the other device can remove it.
#[test]
#[cfg_attr(windows, ignore = "no number and no change time of a file there yet")]
fn a_copy_of_the_cloud_version_with_a_new_name_can_be_removed() {
    let name = || "kept.rs".to_string();
    for who in [Who::Here, Who::Cloud] {
        let (mut run, copy, upload) = a_copy_of_the_cloud_version("own c00001");
        run.let_go(upload, Fault::None);
        run.rest("the copy");
        run.step(who, &Step::Rename(copy, name()));
        run.rest("the new name");
        run.step(Who::Cloud, &Step::Remove(name()));
        assert_eq!(run.judge(), Vec::<String>::new(), "{who:?} moves it");
    }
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

/// A scan asks for a file while a try of it runs, and that try fails: the file cannot be
/// read. The queue holds one row for it, so the user sees one file that cannot sync.
#[cfg(unix)]
#[test]
fn a_file_that_cannot_be_read_stands_in_the_queue_one_time() {
    use std::os::unix::fs::PermissionsExt;
    let mut run = Run::in_sync();
    let file = run.device.local("lib/closed.txt");
    let mode = |mode: u32| {
        let mode = std::fs::Permissions::from_mode(mode);
        std::fs::set_permissions(&file, mode).expect("the permissions");
    };
    let rows = |run: &Run| {
        let queue = run.device.runtime().state_db().list_queue_intents(100);
        let queue = queue.expect("the queue").into_iter();
        queue.filter(|row| row.path == file).collect::<Vec<_>>()
    };
    run.step(Who::Here, &write("lib/closed.txt", "own h00001"));
    mode(0o000);
    if std::fs::read(&file).is_ok() {
        // Permissions do not stop this user.
        return;
    }
    let look = "and name = 'closed.txt'";
    run.reaches(look, None, 250);
    let held = run.waiting(look);
    run.asks_for_a_scan();
    for _ in 0..240 {
        if rows(&run).len() == 2 {
            break;
        }
        run.let_others_go(Some(held), None);
        if !run.waits_for_a_worker(Some(held)) {
            run.tick(250);
        }
    }
    let asked = rows(&run);
    assert_eq!(asked.len(), 2, "a scan asks during the try: {asked:?}");
    run.let_go(held, Fault::None);
    for _ in 0..20 {
        run.run_for(5_000);
        let left = rows(&run);
        assert_eq!(left.len(), 1, "{left:?}");
    }
    let cannot_sync = (run.device.runtime().state_db()).files_that_cannot_sync(8);
    let cannot_sync = cannot_sync.expect("the list");
    assert_eq!((cannot_sync.blocked, cannot_sync.files.len()), (1, 1));

    mode(0o644);
    assert_eq!(run.judge(), Vec::<String>::new());
    assert!(run.cloud_has("lib/closed.txt", "own h00001"));
    assert_eq!(rows(&run), Vec::new());
}

/// The user saves a file again while its upload runs, and the upload fails. The queue has
/// one row for the file, and that one sends the new text.
#[test]
#[cfg_attr(windows, ignore = "no number and no change time of a file there yet")]
fn a_save_during_a_try_that_fails_goes_up_from_one_row() {
    let mut run = Run::in_sync();
    let file = run.device.local("lib/x.txt");
    let rows = |run: &Run| {
        let queue = run.device.runtime().state_db().list_queue_intents(100);
        let queue = queue.expect("the queue").into_iter();
        queue.filter(|row| row.path == file).count()
    };
    run.step(Who::Here, &write("lib/x.txt", "own h00001"));
    let makes = "POST files name x.txt";
    run.reaches(makes, None, 250);
    let held = run.waiting(makes);
    run.step(Who::Here, &write("lib/x.txt", "own h00002"));
    for _ in 0..240 {
        if rows(&run) == 2 {
            break;
        }
        run.let_others_go(Some(held), None);
        if !run.waits_for_a_worker(Some(held)) {
            run.tick(250);
        }
    }
    assert_eq!(rows(&run), 2, "the save waits for the end of the try");
    run.let_go(held, Fault::NotMade);
    run.tick(250);
    assert_eq!(rows(&run), 1);
    assert_eq!(run.judge(), Vec::<String>::new());
    assert!(run.cloud_has("lib/x.txt", "own h00002"));
    assert_eq!(run.copies_of("lib/x.txt"), [""; 0]);
}

/// The write of a new file lands late, and Vapor sent it again: Google Drive has two
/// objects of one name then. The feed tells of the late one, and Vapor takes one of the
/// two out. When the other one goes too, the file is lost.
#[test]
#[cfg_attr(windows, ignore = "no number and no change time of a file there yet")]
fn a_late_new_file_leaves_one_object_and_is_lost_with_it() {
    let mut run = Run::in_sync();
    run.step(Who::Here, &write("lib/x.txt", "own h00001"));
    let makes = "POST files name x.txt";
    run.reaches(makes, None, 250);
    run.let_go(run.waiting(makes), Fault::Late(60_000));
    run.rest("the late write");
    assert_eq!(run.judge(), Vec::<String>::new());
    let (_, there) = run.both_sides();
    let objects = there.iter().filter(|(name, _)| name == "lib/x.txt");
    assert_eq!(objects.count(), 1, "{there:?}");
    lose(&run, "lib/x.txt");
    let wrong = run.judge();
    let is_red = wrong
        .iter()
        .any(|line| line.starts_with("LOST \"own h00001\""));
    assert!(is_red, "{wrong:?}");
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

/// The user removes a folder with one file. Vapor looks into the folder before the removal of
/// the file is in the queue. With the run come the look and the removal, which wait, and the id
/// of the file.
fn a_folder_that_goes_with_its_file() -> (Run, u64, u64, String) {
    let path = |name: &str| name.to_string();
    let mut run = Run::in_sync();
    run.step(Who::Here, &Step::MakeFolder(path("box")));
    run.step(Who::Here, &write("box/one.txt", "own h00001"));
    run.rest("the folder");
    let folder = run.drive.book().at("box").expect("the folder");
    let file = run.drive.book().at("box/one.txt").expect("the file");
    run.step(Who::Here, &Step::Remove(path("box")));
    let look = format!("GET files '{folder}' in parents and trashed = false");
    run.reaches(&look, None, 250);
    let look = run.waiting(&look);
    let removal = format!("PATCH files/{file} into the trash");
    run.reaches(&removal, Some(look), 250);
    let removal = run.waiting(&removal);
    (run, look, removal, file)
}

/// Another device saves the file in the moment in which Vapor puts it into the trash, and Vapor
/// takes the save out again. Until that is over the folder is empty in each list. It stays, so
/// the save is on both sides at the end.
#[test]
#[cfg_attr(windows, ignore = "no number and no change time of a file there yet")]
fn a_removed_folder_stays_while_a_save_in_it_comes_out_of_the_trash() {
    let (mut run, look, removal, file) = a_folder_that_goes_with_its_file();
    run.step(Who::Cloud, &write("box/one.txt", "own c00001"));
    run.let_go(removal, Fault::None);
    let way_back = format!("PATCH files/{file}");
    run.reaches(&way_back, Some(look), 250);
    let way_back = run.waiting(&way_back);
    run.let_go(look, Fault::None);
    for _ in 0..20 {
        run.let_others_go(Some(way_back), None);
        run.tick(1_000);
    }
    run.let_go(way_back, Fault::None);
    assert_eq!(run.judge(), Vec::<String>::new());
    assert!(run.cloud_has("box/one.txt", "own c00001"));
}

/// The removal of the file is done, but for ten minutes no question about that file gets an
/// answer. The folder is empty and waits for so long. Then it goes.
#[test]
#[cfg_attr(windows, ignore = "no number and no change time of a file there yet")]
fn a_removed_folder_goes_when_a_long_removal_in_it_ends() {
    let (mut run, look, removal, file) = a_folder_that_goes_with_its_file();
    run.let_go(removal, Fault::AnswerLost);
    run.let_go(look, Fault::None);
    let of_the_file = format!("files/{file}|name = 'one.txt'");
    let until = run.device.now_ms + 600_000;
    while run.device.now_ms < until {
        if run.let_others_go(None, Some(&of_the_file)) {
            run.let_go(run.waiting(&of_the_file), Fault::NotMade);
        } else if !run.waits_for_a_worker(None) {
            run.tick(2_000);
        }
    }
    assert!(run.drive.book().at("box").is_some(), "the folder waits");
    assert_eq!(run.judge(), Vec::<String>::new());
    assert_eq!(run.drive.book().at("box"), None);
}

/// A repository that is in sync, with a folder for its objects of `81`.
fn a_repository_in_sync() -> Run {
    let mut run = Run::in_sync();
    for folder in [
        "",
        "/objects",
        "/objects/pack",
        "/objects/81",
        "/refs",
        "/refs/heads",
    ] {
        let folder = format!("code/.git{folder}");
        run.step(Who::Here, &Step::MakeFolder(folder));
    }
    run.step(
        Who::Here,
        &write("code/.git/HEAD", "ref: refs/heads/main\n"),
    );
    run.rest("the repository");
    run
}

/// An object left the cloud, and it stayed here. Another device makes the same one again, and
/// git throws it away here: before that, or after a scan saw the new object and before its
/// download. It comes down, because the commit of the other device can need it.
#[test]
#[cfg_attr(windows, ignore = "no number and no change time of a file there yet")]
fn an_object_that_another_device_makes_again_comes_down() {
    let object = "code/.git/objects/81/302d5876b653484b503e8ea00b10629524a427";
    for a_scan_saw_it in [false, true] {
        let case = format!("a scan saw it: {a_scan_saw_it}");
        let mut run = a_repository_in_sync();
        run.step(Who::Here, &write(object, "own h00001"));
        run.rest("the object");
        let first = run.drive.book().at(object).expect("the object");
        run.step(Who::Cloud, &Step::Remove(object.to_string()));
        run.rest("it left the cloud");
        assert!(run.device.local(object).exists(), "{case}: it stays here");
        if a_scan_saw_it {
            run.step(Who::Cloud, &write(object, "own h00001"));
            let again = run.drive.book().at(object).expect("the new object");
            assert_ne!(first, again, "{case}");
            // The feed is slow, so the scan is the one that finds it.
            run.asks_for_a_scan();
            let waits = |words: &str| words.starts_with("GET changes") || words.contains(&again);
            let mut looks = 0;
            while run.all_waiting(&again).is_empty() && looks < 200 {
                run.passes(250, &|_, words| waits(words));
                looks += 1;
            }
            assert!(
                !run.all_waiting(&again).is_empty(),
                "{case}: no download is planned"
            );
            run.step(Who::Here, &Step::Remove(object.to_string()));
            for _ in 0..8 {
                run.passes(250, &|_, words| waits(words));
            }
        } else {
            run.step(Who::Here, &Step::Remove(object.to_string()));
            run.rest("git threw it away here");
            run.step(Who::Cloud, &write(object, "own h00001"));
        }
        run.rest(&case);
        let text = std::fs::read(run.device.local(object)).ok();
        assert_eq!(text.as_deref(), Some(&b"own h00001"[..]), "{case}");
        assert!(run.cloud_has(object, "own h00001"), "{case}");
    }
}

/// A new object of git goes up, and the look at its folder after that is slow. In that time the
/// changes feed names the object, and git puts it into a pack and removes it here. Its removal
/// in the cloud waits for the pack. The report brings nothing back, as for each other file.
#[test]
#[cfg_attr(windows, ignore = "no number and no change time of a file there yet")]
fn a_late_report_brings_no_object_back_that_git_removed() {
    let object = "code/.git/objects/81/302d5876b653484b503e8ea00b10629524a427";
    for (file, goes) in [
        (object, "code/.git/objects/81"),
        ("src/new.txt", "src/new.txt"),
    ] {
        let is_of_git = file == object;
        let mut run = if is_of_git {
            a_repository_in_sync()
        } else {
            Run::in_sync()
        };
        run.step(Who::Here, &write(file, "own h00001"));
        let upload = format!(
            "POST files name {}",
            file.rsplit('/').next().unwrap_or(file)
        );
        run.reaches(&upload, None, 250);
        run.let_go(run.waiting(&upload), Fault::None);
        let id = run.drive.book().at(file).expect("the object");
        let waits = [
            format!("PATCH files/{id}"),
            "POST files name pack-1".to_string(),
            "GET files trashed = false and (".to_string(),
        ];
        assert_eq!(run.all_waiting(&waits[2]).len(), 1, "{file}: the slow look");
        if is_of_git {
            for (name, text) in [("pack-1.pack", "own h00002"), ("pack-1.idx", "own h00003")] {
                run.step(
                    Who::Here,
                    &write(&format!("code/.git/objects/pack/{name}"), text),
                );
            }
        }
        run.step(Who::Here, &Step::Remove(goes.to_string()));
        // First all three wait, and then the look has its answer.
        for (kept, steps) in [(&waits[..], 40), (&waits[..2], 160)] {
            for _ in 0..steps {
                run.passes(250, &|_, words| {
                    kept.iter().any(|kept| words.starts_with(kept.as_str()))
                });
            }
        }
        assert!(!run.device.local(file).exists(), "{file} came down again");
        run.rest(file);
        let (here, there) = run.both_sides();
        let has_it = |side: &Files| side.iter().any(|(name, _)| name == file);
        assert_eq!((has_it(&here), has_it(&there)), (false, false), "{file}");
    }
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
                // one. With no such file, it stays under the name that it has here: the one
                // of the backup, or its own after a stop and when a rule hides the backup.
                let saves = here.iter().filter(|(_, body)| body == "own h00001");
                let saves: Vec<&str> = saves.map(|(name, _)| name.as_str()).collect();
                let is_one_copy = matches!(&*saves, [name] if name.starts_with("src/main~"));
                let has_its_own = stops || aside.ends_with(".bak");
                let its_name = if has_its_own { file } else { aside };
                let asks = !open_questions(&run.device).is_empty();
                let has_its_name = match new_one {
                    Some(_) => is_one_copy && asks,
                    None => saves == [its_name] && !asks,
                };
                if !lines.is_empty() || here != there || !all_are_here || !has_its_name {
                    wrong += &format!("\n{case}: {lines:?}, here {here:?}, in the cloud {there:?}");
                }
            }
        }
    }
    assert!(wrong.is_empty(), "{wrong}");
}

/// The text of the new file of the other device in [`a_save_lands_in_a_backup`].
const LONGER: &str = "own c00001, and more of it";

/// A save of `file` is on its way when another device puts the file aside and writes a new
/// one. The save lands in the file aside. The answer is the object of the new file.
fn a_save_lands_in_a_backup(run: &mut Run, file: &str, aside: &str) -> String {
    let object = run.drive.book().at(file).expect("the object");
    let upload = format!("PATCH files/{object}");
    run.step(Who::Here, &write(file, "own h00001"));
    run.reaches(&upload, None, 250);
    let moves = Step::Rename(file.to_string(), aside.to_string());
    run.step(Who::Cloud, &moves);
    run.let_go(run.waiting(&upload), Fault::None);
    run.step(Who::Cloud, &write(file, LONGER));
    run.drive.book().at(file).expect("the new object")
}

/// The files of a side that hold `text`.
fn names_with(files: &[(String, String)], text: &str) -> Vec<String> {
    let these = files.iter().filter(|(_, body)| body == text);
    these.map(|(name, _)| name.clone()).collect()
}

/// The backup goes while the new file is still on its way down. The save is a second
/// version of that file all the same. The new file has another size: with the same one the
/// removal first waits for it, because it could be the old file under its new name.
#[test]
#[cfg_attr(windows, ignore = "no number and no change time of a file there yet")]
fn a_save_from_a_backup_is_a_copy_of_a_file_that_still_comes_down() {
    let (file, aside) = ("src/main.rs", "src/main.rs.old");
    let mut run = Run::in_sync();
    let new = a_save_lands_in_a_backup(&mut run, file, aside);
    let comes_down = format!("GET files/{new}");
    let holds = |run: &mut Run, passes: usize| {
        for _ in 0..passes {
            run.passes(1_000, &|_, words| words.contains(&comes_down));
        }
    };
    holds(&mut run, 20);
    let is_aside = run.device.local(aside).exists() && !run.device.local(file).exists();
    assert!(is_aside, "the file followed, and nothing has its old name");
    run.step(Who::Cloud, &Step::Remove(aside.to_string()));
    holds(&mut run, 90);
    let is_worked = !run.device.local(aside).exists() && !run.device.local(file).exists();
    assert!(
        is_worked,
        "the backup went, and the new file is not here yet"
    );
    let lines = run.judge();
    assert!(lines.is_empty(), "{lines:?}");
    let (here, there) = run.both_sides();
    let saves = names_with(&here, "own h00001");
    assert!(
        matches!(&*saves, [name] if name.starts_with("src/main~conflict-")),
        "{saves:?}"
    );
    assert_eq!(names_with(&here, LONGER), [file]);
    assert_eq!(here, there);
}

/// The name of the file has no room for the name of a copy. The save goes up under the name
/// of the backup then, within a minute.
#[test]
#[cfg_attr(windows, ignore = "no number and no change time of a file there yet")]
fn a_save_from_a_backup_with_a_name_too_long_for_a_copy_goes_up_as_it_is() {
    let file = format!("src/{}.rs", "n".repeat(230));
    let aside = format!("{file}.old");
    let mut run = Run::in_sync();
    run.step(Who::Here, &write(&file, "own h00009"));
    run.run_for(20_000);
    a_save_lands_in_a_backup(&mut run, &file, &aside);
    run.run_for(20_000);
    run.step(Who::Cloud, &Step::Remove(aside.clone()));
    run.run_for(60_000);
    let (_, there) = run.both_sides();
    assert_eq!(names_with(&there, "own h00001"), [aside]);
    // No work is left for a name that no file can have.
    let lines = run.judge();
    assert!(lines.is_empty(), "{lines:?}");
}

/// The folder takes no new name at the moment, so the save does not get the name of a copy.
/// It goes up under the name of the backup, within a minute.
#[test]
#[cfg(unix)]
fn a_save_from_a_backup_that_gets_no_new_name_goes_up_as_it_is() {
    use std::os::unix::fs::PermissionsExt;
    let (file, aside) = ("src/main.rs", "src/main.rs.old");
    let mut run = Run::in_sync();
    a_save_lands_in_a_backup(&mut run, file, aside);
    run.run_for(20_000);
    let folder = run.device.local("src");
    let allow = |mode: u32| {
        let mode = std::fs::Permissions::from_mode(mode);
        std::fs::set_permissions(&folder, mode).expect("its mode");
    };
    allow(0o555);
    run.step(Who::Cloud, &Step::Remove(aside.to_string()));
    run.run_for(90_000);
    allow(0o755);
    let (_, there) = run.both_sides();
    assert_eq!(names_with(&there, "own h00001"), [aside]);
}

/// A rule of the user hides each conflict copy. As a copy the save would never reach the
/// cloud, so it goes up under the name of the backup.
#[test]
#[cfg_attr(windows, ignore = "no number and no change time of a file there yet")]
fn a_save_from_a_backup_is_no_copy_when_a_rule_hides_copies() {
    let (file, aside) = ("src/main.rs", "src/main.rs.old");
    let mut run = Run::in_sync();
    run.step(Who::Here, &write(".vaporignore", "*~conflict-*\n"));
    run.run_for(20_000);
    a_save_lands_in_a_backup(&mut run, file, aside);
    run.run_for(20_000);
    run.step(Who::Cloud, &Step::Remove(aside.to_string()));
    run.run_for(90_000);
    let (_, there) = run.both_sides();
    assert_eq!(names_with(&there, "own h00001"), [aside]);
}

/// A backup with a save goes only when another file holds the save: the file that the user
/// saved, or a conflict copy of it, here and in the cloud. When the copy is another one by
/// then, or nobody can say so, the save comes back.
#[test]
#[cfg_attr(windows, ignore = "no number and no change time of a file there yet")]
fn a_backup_goes_only_when_another_file_holds_its_save() {
    let (file, aside) = ("src/main.rs", "src/main.rs.old");
    let mut wrong = String::new();
    for what in [
        "nothing",
        "the user takes the copy",
        "the user edits the copy",
        "the user removes the copy",
        "the other device edits the copy",
        "the other device removes the copy",
    ] {
        let mut run = Run::in_sync();
        // The new file is there before the save lands, so the save is a copy at once, and
        // the backup comes down next to it.
        let object = run.drive.book().at(file).expect("the object");
        let upload = format!("PATCH files/{object}");
        run.step(Who::Here, &write(file, "own h00001"));
        run.reaches(&upload, None, 250);
        run.step(
            Who::Cloud,
            &Step::Rename(file.to_string(), aside.to_string()),
        );
        run.step(Who::Cloud, &write(file, "own c00001"));
        run.let_go(run.waiting(&upload), Fault::None);
        run.run_for(60_000);
        let (here, _) = run.both_sides();
        let saves = names_with(&here, "own h00001");
        let [aside_here, copy] = &*saves else {
            panic!("{what}: a backup and a copy: {here:?}");
        };
        assert!(aside_here == aside && copy.starts_with("src/main~conflict-"));
        match what {
            "the user takes the copy" => {
                run.step(Who::Here, &Step::Remove(copy.clone()));
                run.step(Who::Here, &write(file, "own h00001"));
                run.run_for(20_000);
            }
            "the user edits the copy" => {
                run.step(Who::Here, &write(copy, "own h00002"));
            }
            "the user removes the copy" => {
                run.step(Who::Here, &Step::Remove(copy.clone()));
            }
            "the other device edits the copy" => {
                run.step(Who::Cloud, &write(copy, "own c00002"));
            }
            "the other device removes the copy" => {
                run.step(Who::Cloud, &Step::Remove(copy.clone()));
            }
            _ => {}
        }
        run.step(Who::Cloud, &Step::Remove(aside.to_string()));
        let lines = run.judge();
        let (here, there) = run.both_sides();
        let saves = names_with(&here, "own h00001");
        let is_right = match what {
            "nothing" => saves == [copy.clone()],
            "the user takes the copy" => saves == [file],
            _ => matches!(&*saves, [name] if name != aside && name != file),
        };
        if !lines.is_empty() || !is_right || here != there {
            wrong += &format!("\n{what}: {lines:?}, here {here:?}, in the cloud {there:?}");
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
/// still there. The answer is the run, the number of looks that failed, and each reason
/// that a row of the file with a try had after a step.
fn a_save_with_no_word_of_its_object(
    file: &str,
    other: &str,
    ms: u64,
) -> (Run, usize, BTreeSet<String>) {
    let path = |name: &str| name.to_string();
    let mut run = Run::in_sync();
    let object = run.drive.book().at(file).expect("the object");
    run.step(Who::Here, &write(file, "own h00001"));
    run.step(Who::Cloud, &Step::Rename(path(file), format!("{file}.old")));
    run.step(Who::Cloud, &Step::Rename(path(other), path(file)));
    let look = format!("GET files/{object}");
    let until = run.device.now_ms + ms;
    let mut failed = 0;
    let mut reasons = BTreeSet::new();
    while run.device.now_ms < until {
        for ticket in run.all_waiting(&look) {
            failed += 1;
            run.let_go(ticket, Fault::NotMade);
        }
        run.passes(10_000, &|_, words| words.contains(&look));
        let queue = run.device.runtime().state_db().list_queue_intents(8);
        let tried = (queue.expect("queue").into_iter())
            .filter(|intent| intent.path == run.device.local(file) && intent.attempt_count > 0);
        reasons.extend(tried.map(|intent| intent.last_error.unwrap_or_default()));
    }
    (run, failed, reasons)
}

/// Google Drive does not say for an hour whether the object of a saved file is still there,
/// and another file has its name. The save waits, with that reason and few tries, and the
/// file here stays. A row that waits because another row of the file is in work keeps the
/// reason too. Then both texts stay.
#[test]
#[cfg_attr(windows, ignore = "no number and no change time of a file there yet")]
fn a_save_waits_while_nobody_says_whether_its_object_is_there() {
    let file = "lib/a/LICENSE";
    let (mut run, failed, reasons) =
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
    assert!(
        reasons.iter().all(|reason| reason.starts_with(why)),
        "{reasons:?}"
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
    let (mut run, failed, _) = a_save_with_no_word_of_its_object(file, "lib/b/LICENSE", 60_000);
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
/// does the removal at the old one, whichever comes first. Gives both requests. `None`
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
    let removal = format!("PATCH files/{new} into the trash");
    let either = format!("{save}|{removal}");
    run.reaches(&either, None, 250);
    let first = run.waiting(&either);
    let came_first = run.drive.gate.state().waiting[&first].label.clone();
    let mut both = [first; 2];
    for (request, ticket) in [&save, &removal].into_iter().zip(&mut both) {
        if !is_one_of(&came_first, request) {
            if !run.run_up_to(request, Some(first), 250) {
                return None;
            }
            *ticket = run.waiting(request);
        }
    }
    let [held, gone] = both;
    Some((run, held, gone))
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

/// A device in sync. A folder can have no id in the index until the next scan. The
/// engine knows it by its files then.
fn in_sync_where_the_index_has(an_id: bool, name: &str) -> Run {
    let mut run = Run::in_sync();
    if !an_id {
        let here = run.device.local(name);
        let state_db = run.device.running().runtime.state_db_mut();
        state_db.forget_the_record_of(&here);
    }
    assert_eq!(the_index_has_an_id(&run, name), an_id, "{name}");
    run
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

/// When the late removal lands, next to the way of the file to its new name.
#[derive(Clone, Copy, Debug)]
enum Lands {
    BeforeTheFolderMoves,
    AfterTheFolderMoved,
    BeforeTheLastLook,
    AfterTheFileCounts,
}

impl Run {
    /// Whether the upload of `path` is at its last look, or waits for it.
    fn is_at_the_last_look(&self, path: &str) -> bool {
        let here = self.device.local(path);
        let stages = self.device.runtime().staged_executor.active_stages();
        stages.iter().any(|(_, at, kind, stage, ..)| {
            *at == here
                && *kind == PendingIntentKind::Upload
                && *stage == crate::executor::ExecutionStage::WaitingForUpload
        })
    }

    fn a_request_waits(&self, label: &str) -> bool {
        let state = self.drive.gate.state();
        let mut waiting = state.waiting.values();
        waiting.any(|waiting| waiting.label == label)
    }

    /// Lets every request go on until `is_it`. The first one at the last look before the
    /// upload of the file `path`, for its object `id`, gets what `look` holds.
    fn run_with_the_look(
        &mut self,
        (path, id): (&str, &str),
        look: &mut Fault,
        is_it: impl Fn(&Self) -> bool,
    ) {
        let label = format!("GET files/{id}");
        for _ in 0..2_000 {
            if is_it(self) {
                return;
            }
            let next = {
                let state = self.drive.gate.state();
                let mut waiting = state.waiting.iter();
                waiting.next().map(|(at, one)| (*at, one.label.clone()))
            };
            match next {
                Some((ticket, words)) => {
                    let fault = match words == label && self.is_at_the_last_look(path) {
                        true => std::mem::replace(look, Fault::None),
                        false => Fault::None,
                    };
                    self.tell(format!("    {words} ({fault:?})"));
                    self.let_go(ticket, fault);
                }
                None if self.waits_for_a_worker(None) => {}
                None => _ = self.tick(250),
            }
        }
        panic!("it does not come: {:#?}", self.told.lock().expect("lines"));
    }
}

/// The upload of the new file `draft/a.txt` gets no answer, and the daemon stops. After
/// the start the user gives the folder the name `final`. The looks at that name take
/// long, so Vapor first asks for the removal of the object at the old one. That is on its
/// way. Gives the ids of the object and of its folder. `None` when the threads go in
/// another order, and the folder moves first.
fn a_removal_before_its_folder_moves(order: u64) -> Option<(Run, String, String)> {
    let path = |name: &str| name.to_string();
    let mut run = Run::in_sync_after(order);
    // With two more files, the work of the files fills the first batch of the queue. The
    // removal of the folder, which moves it in the cloud, has its turn in the next one.
    run.step(Who::Here, &write("draft/b.txt", "own h00002"));
    run.step(Who::Here, &write("draft/c.txt", "own h00003"));
    run.rest("the folder");
    run.step(Who::Here, &write("draft/a.txt", "own h00001"));
    let upload = "POST files name a.txt";
    run.reaches(upload, None, 250);
    run.let_go(run.waiting(upload), Fault::AnswerLost);
    let object = |name: &str| run.drive.book().at(name).expect("an object");
    let (id, folder) = (object("draft/a.txt"), object("draft"));
    run.restart();
    run.step(Who::Here, &Step::Rename(path("draft"), path("final")));
    let removal = format!("PATCH files/{id} into the trash");
    let new_place = run.device.local("final");
    for _ in 0..120 {
        if run.a_request_waits(&removal) {
            run.let_go(run.waiting(&removal), ON_ITS_WAY);
            return Some((run, id, folder));
        }
        let stages = run.device.runtime().staged_executor.active_stages();
        let comes_up = stages.iter().any(|(_, at, ..)| at.starts_with(&new_place));
        let next = {
            let state = run.drive.gate.state();
            let mut waiting = state.waiting.iter();
            let goes_on = |one: &Waiting| {
                !comes_up || !one.label.ends_with("name = 'final' and trashed = false")
            };
            waiting.find(|(_, one)| goes_on(one)).map(|(at, _)| *at)
        };
        match next {
            Some(ticket) => run.let_go(ticket, Fault::None),
            None if !comes_up && run.waits_for_a_worker(None) => {}
            None => _ = run.tick(2_000),
        }
    }
    None
}

/// The folder of [`a_removal_before_its_folder_moves`] gets its new name in the cloud, and
/// Vapor finds the object there with the text of the file. The first request of that look
/// can fail. The removal lands at one moment of this or another, and another device can take
/// the object out of the trash again. Nobody removed the file, so it is on both sides each
/// time.
#[test]
#[cfg_attr(windows, ignore = "no number and no change time of a file there yet")]
fn a_late_removal_takes_no_file_whose_folder_got_another_name() {
    const FILE: &str = "final/a.txt";
    let mut wrong = String::new();
    let (soon, later) = (Some(2_000), Some(60_000));
    for (lands, look, comes_back) in [
        (Lands::BeforeTheFolderMoves, Fault::None, &[None, soon][..]),
        (Lands::AfterTheFolderMoved, Fault::None, &[None, soon]),
        (Lands::BeforeTheLastLook, Fault::NotMade, &[None, soon]),
        (Lands::AfterTheFileCounts, Fault::None, &[None]),
        (
            Lands::AfterTheFileCounts,
            Fault::NotMade,
            &[None, soon, later],
        ),
        (Lands::AfterTheFileCounts, Fault::Busy, &[None]),
    ] {
        for comes_back_after_ms in comes_back.iter().copied() {
            let found = (1..=20).find_map(a_removal_before_its_folder_moves);
            let (mut run, id, folder) = found.expect("an order with the removal first");
            let (about, mut the_look) = ((FILE, id.as_str()), look);
            let moved = |run: &Run| run.drive.book().at("final").as_ref() == Some(&folder);
            let looks = |run: &Run| {
                run.is_at_the_last_look(FILE) && run.a_request_waits(&format!("GET files/{id}"))
            };
            let counts = |run: &Run| {
                let row = (run.device.runtime().state_db()).sync_index(&run.device.local(FILE));
                row.expect("read").is_some()
            };
            match lands {
                Lands::BeforeTheFolderMoves => {}
                Lands::AfterTheFolderMoved => run.run_with_the_look(about, &mut the_look, moved),
                Lands::BeforeTheLastLook => run.run_with_the_look(about, &mut the_look, looks),
                Lands::AfterTheFileCounts => run.run_with_the_look(about, &mut the_look, counts),
            }
            assert!(!run.drive.book().is_in_the_trash(&id), "it lands only now");
            what_was_late_lands(&mut run);
            run.run_with_the_look(about, &mut the_look, counts);
            assert_eq!(
                the_look,
                Fault::None,
                "{lands:?}: a last look had the fault"
            );
            if let Some(after_ms) = comes_back_after_ms {
                run.run_for(after_ms);
                let mut book = run.drive.book();
                let now = book.now_ms;
                book.comes_back.push((now, id.clone()));
            }
            let mut lines = run.judge();
            let files = [
                (FILE, "own h00001"),
                ("final/b.txt", "own h00002"),
                ("final/c.txt", "own h00003"),
            ];
            lines.push(not_on_both_sides(&run, &files));
            for line in lines.iter().filter(|line| !line.is_empty()) {
                wrong += &format!("\n{lands:?}, {look:?}, back {comes_back_after_ms:?}: {line}");
            }
        }
    }
    assert!(wrong.is_empty(), "{wrong}");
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
    run.sleeps_for(3_600_000);
    what_was_late_lands(&mut run);
    run.sleeps_for(29 * 3_600_000);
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
            let asks = "trashed = false and ((";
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
    let (runs, next): (Arc<Runs>, _) = (Arc::default(), Arc::new(next));
    let (ended, ends) = std::sync::mpsc::channel();
    let starts = |worker: u64| {
        let (red, counts, runs) = (red.clone(), counts.clone(), runs.clone());
        let (next, ended) = (next.clone(), ended.clone());
        std::thread::spawn(move || {
            while let Some(plan) = next(counts[0].fetch_add(1, Ordering::Relaxed)) {
                counts[1].fetch_add(1, Ordering::Relaxed);
                let told: Told = Arc::default();
                let since = std::time::Instant::now();
                let goes_on = (since, plan.to_string(), told.clone());
                runs.lock().expect("runs").insert(worker, goes_on);
                let (wrong, told) = run(&plan, told);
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
    (counts[1].load(Ordering::Relaxed), red)
}

/// What each red run says, with its program and the kinds of its faults before it.
type Red = Vec<(String, String)>;

fn says_red(red: &Mutex<Red>, words: &str, wrong: &str, told: &[String]) {
    // One program can be red in hundreds of orders. Its order is the second word.
    let mut program: Vec<&str> = words.split(':').collect();
    program.remove(1);
    let kinds = wrong
        .lines()
        .filter_map(|line| line.split([' ', ':']).find(|word| !word.is_empty()));
    let is_a_kind =
        |word: &&str| word.len() > 1 && word.chars().all(|one| one.is_ascii_uppercase());
    let kinds: BTreeSet<&str> = kinds.filter(is_a_kind).collect();
    let is_known = !kinds.is_empty() && kinds.is_subset(&BTreeSet::from([SWAPPED, TRASHED]));
    let kind = format!("{program:?} {kinds:?}");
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
    let next = |count: u64| (count < 6).then(|| Plan::of(count, false));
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
    let begins = red[0].starts_with(&format!("RED {}\n  NO END", Plan::of(1, false)));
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
    let nth_seed = move |nth: u64| match orders {
        1 => Some(first + nth),
        _ => busy.get(nth as usize).copied(),
    };
    let (ran, red) = red_runs(number(THREADS).unwrap_or(2), move |count| {
        let goes_on = match until {
            Some(until) => std::time::Instant::now() < until,
            None => count < seeds * orders,
        };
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
        let part: (usize, usize) = (nth.parse().ok()?, of.parse().ok()?);
        (part.0 < part.1).then_some(part)
    });
    let (nth, of) = part.expect("a part, as 3/10");
    let all = std::fs::read_to_string(&file).expect("the list");
    let all = all.lines().filter(|line| !line.starts_with('#'));
    // A line that nobody can read is red here, and not in a thread of the search.
    let of_this_part: Vec<Plan> = all.skip(nth).step_by(of).map(Plan::read).collect();
    let programs = of_this_part.len() as u64;
    assert!(programs > 0, "no line of the list for the part {nth}/{of}");
    let orders = number(ORDERS).unwrap_or(1);
    let began = std::time::Instant::now();
    let until = number(SECONDS).map(|seconds| began + Duration::from_secs(seconds));
    let (ran, red) = red_runs(number(THREADS).unwrap_or(2), move |count| {
        let is_over = until.is_some_and(|until| std::time::Instant::now() >= until);
        let goes_on = !is_over && count < programs * orders;
        goes_on.then(|| {
            let plan = of_this_part[(count % programs) as usize].clone();
            plan.in_order(count / programs)
        })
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

/// The first red runs of a program tell all, for each kind of fault. So a loss that comes
/// after three other faults has its trace too.
#[test]
fn each_kind_of_fault_tells_all() {
    let red = Mutex::default();
    let told = ["  -- 1.000 s".to_string()];
    let runs = [
        "DIFFERENT: only here",
        "DIFFERENT: only here\n  LOST \"x\": 1 made",
    ];
    for wrong in runs {
        for order in 0..5 {
            says_red(&red, &format!("7:{order}:0:true4:0,1"), wrong, &told);
        }
    }
    says_red(&red, "7:9:0:false:0,1", runs[0], &told);
    let red = red.into_inner().expect("reports");
    let full = |said: &&(String, String)| said.1.contains(&told[0]);
    assert_eq!(red.iter().filter(full).count(), 3 + 3 + 1);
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

/// When the user edits a file whose object an answer about another name removes.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Edited {
    Never,
    /// The edit waits for its name in the cloud, each time longer. At the answer the next look is
    /// 20 minutes away.
    LongBeforeTheAnswer,
    BeforeTheAnswer,
    RightAfterIt,
    SomeSecondsLater,
}

/// Somebody gives `notes.txt` in the cloud the name of the folder `lib/b`, and removes that folder
/// there. The user has a new file in it here, so `notes.txt` has no room at its new name, and stays at
/// its old one here. The user is asked about `lib/b`, and answers `choice`. Gives the text of
/// `notes.txt` too, and what the cloud holds three minutes after the answer, before the scan that
/// the test asks for.
fn an_answer_about_a_file_that_moved(edited: Edited, choice: &str) -> (Run, String, Files) {
    let mut run = Run::in_sync();
    let ids = ["notes.txt", "lib/b"].map(|path| run.drive.book().at(path));
    let [file, folder] = ids.map(|id| id.expect("an object"));
    let mut text = run.cloud_text("notes.txt");
    grow_old(&mut run);
    somebody_removes(&mut run, &folder);
    somebody_gives_the_path(&mut run, &file, "lib/b");
    run.step(Who::Here, &write("lib/b/new.txt", "own h00001"));
    run.run_for(60_000);
    let edit = |run: &mut Run, text: &mut String| {
        *text = "own h00002".to_string();
        run.step(Who::Here, &write("notes.txt", text));
    };
    match edited {
        Edited::LongBeforeTheAnswer => {
            edit(&mut run, &mut text);
            run.run_for(2_400_000);
        }
        Edited::BeforeTheAnswer => {
            edit(&mut run, &mut text);
            run.run_for(30_000);
        }
        _ => {}
    }
    let asked = the_question_about_the_folder(&run);
    let asked = asked.unwrap_or_else(|| panic!("{edited:?}: no question: {:#?}", run.told));
    run.told.lock().expect("lines").clear();
    let now = run.now();
    let database = run.device.running().runtime.state_db_mut();
    (database.resolve_decision(asked, choice, now)).expect("the answer");
    match edited {
        Edited::RightAfterIt => edit(&mut run, &mut text),
        Edited::SomeSecondsLater => {
            run.run_for(20_000);
            edit(&mut run, &mut text);
        }
        _ => {}
    }
    run.run_for(180_000);
    let (_, soon) = run.both_sides();
    run.asks_for_a_scan();
    run.run_for(60_000);
    run.rest("after the answer");
    (run, text, soon)
}

/// The answer that keeps the folder removes the file in the cloud. The question did not name the old
/// place, so the file stays there, on both sides, and it goes up one time.
#[test]
fn a_file_stays_at_its_old_place_when_an_answer_removes_its_object() {
    let mut wrong = String::new();
    for edited in [
        Edited::Never,
        Edited::LongBeforeTheAnswer,
        Edited::BeforeTheAnswer,
        Edited::RightAfterIt,
        Edited::SomeSecondsLater,
    ] {
        let keeps = crate::type_mismatch::OPTION_PREFER_LOCAL;
        let (run, text, soon) = an_answer_about_a_file_that_moved(edited, keeps);
        let (here, there) = run.both_sides();
        let new = ("lib/b/new.txt".to_string(), "own h00001".to_string());
        for kept in [("notes.txt".to_string(), text.clone()), new] {
            if !here.contains(&kept) || !there.contains(&kept) {
                wrong += &format!("\n{edited:?}, {kept:?}: here {here:?}, there {there:?}");
            }
            if !soon.contains(&kept) {
                wrong += &format!(
                    "\n{edited:?}, {kept:?}: not in the cloud after three minutes: {soon:?}"
                );
            }
        }
        if here != there {
            wrong += &format!("\n{edited:?}: here {here:?}, there {there:?}");
        }
        // The text of the file goes up one time, and so does the one of a later save.
        let told = run.told.lock().expect("lines");
        let count = |request: &str| told.iter().filter(|line| line.contains(request)).count();
        let made = count("POST files name notes.txt");
        let object = run.drive.book().at("notes.txt").unwrap_or_default();
        let saves = count(&format!("PATCH files/{object}"));
        let later = usize::from(edited == Edited::SomeSecondsLater);
        if (made, saves) != (1, later) {
            wrong += &format!("\n{edited:?}: made {made} times, saved {saves} times");
        }
    }
    assert!(wrong.is_empty(), "{wrong}");
}

/// The other way round: somebody gives the folder `lib/b` the name of `notes.txt`, which the user saves
/// here. The answer that keeps the file removes the folder in the cloud, and its files stay here. The
/// first question does not name the files in the folder, so Vapor asks a second time.
#[test]
fn a_folder_stays_at_its_old_place_when_an_answer_removes_its_objects() {
    let mut run = Run::in_sync();
    let ids = ["notes.txt", "lib/b"].map(|path| run.drive.book().at(path));
    let [file, folder] = ids.map(|id| id.expect("an object"));
    let (mut kept, _) = run.both_sides();
    let saved = "own h00001".to_string();
    kept.retain(|(name, _)| name != "notes.txt");
    kept.push(("notes.txt".to_string(), saved.clone()));
    kept.sort();
    grow_old(&mut run);
    somebody_removes(&mut run, &file);
    somebody_gives_the_path(&mut run, &folder, "notes.txt");
    run.step(Who::Here, &write("notes.txt", &saved));
    run.run_for(60_000);
    let mut answers = 0;
    while let Some(asked) = the_question_about_the_folder(&run) {
        let (now, keeps) = (run.now(), crate::type_mismatch::OPTION_PREFER_LOCAL);
        let database = run.device.running().runtime.state_db_mut();
        (database.resolve_decision(asked, keeps, now)).expect("the answer");
        answers += 1;
        run.run_for(60_000);
    }
    assert_eq!(answers, 2, "{:#?}", run.told);
    run.run_for(180_000);
    run.asks_for_a_scan();
    run.run_for(60_000);
    run.rest("after the answer");
    let (here, there) = run.both_sides();
    assert_eq!(here, kept, "this device");
    assert_eq!(there, kept, "the cloud");
}

/// The user puts a file in the place of the folder `lib/b`. In the cloud somebody removes the file
/// `LICENSE` of that folder and moves `src/same.rs` there, which has the same content, and adds a
/// file. The index vouches for the content, so the question names the added file only. The answer
/// removes the folder in the cloud, and `src/same.rs` stays at its old place.
#[test]
fn a_file_that_nobody_named_stays_when_an_answer_removes_its_folder() {
    let mut run = Run::in_sync();
    let ids = ["lib/b/LICENSE", "src/same.rs", "lib/b"].map(|path| run.drive.book().at(path));
    let [before, moved, folder] = ids.map(|id| id.expect("an object"));
    let (mut kept, _) = run.both_sides();
    kept.retain(|(name, _)| !name.starts_with("lib/b/"));
    kept.push(("lib/b".to_string(), "own h00001".to_string()));
    kept.sort();
    grow_old(&mut run);
    run.step(Who::Here, &Step::Remove("lib/b".to_string()));
    run.step(Who::Here, &write("lib/b", "own h00001"));
    somebody_removes(&mut run, &before);
    somebody_gives_the_path(&mut run, &moved, "lib/b/LICENSE");
    an_older_file(&mut run, &folder, "added.txt");
    run.run_for(60_000);
    let mut answers = 0;
    while let Some(asked) = the_question_about_the_folder(&run) {
        let questions = open_questions(&run.device);
        let names = |name: &str| questions.iter().any(|one| one.question.contains(name));
        assert!(names("added.txt") && !names("LICENSE"), "{questions:#?}");
        let (now, keeps) = (run.now(), crate::type_mismatch::OPTION_PREFER_LOCAL);
        let database = run.device.running().runtime.state_db_mut();
        (database.resolve_decision(asked, keeps, now)).expect("the answer");
        answers += 1;
        run.run_for(60_000);
    }
    assert_ne!(answers, 0, "{:#?}", run.told);
    run.run_for(180_000);
    run.asks_for_a_scan();
    run.run_for(60_000);
    run.rest("after the answer");
    let (here, there) = run.both_sides();
    assert_eq!(here, kept, "this device: {:#?}", run.told);
    assert_eq!(there, kept, "the cloud");
}

/// The user puts a file in the place of the folder `lib`. In the cloud two files in it with one content
/// trade their places, and somebody adds a file. The rows of the two are under the name of the
/// question, so they stay for the removal: one answer is enough, and nothing of the folder is left.
#[test]
fn one_answer_removes_a_folder_in_which_two_equal_files_traded_places() {
    let mut run = Run::in_sync();
    let ids = ["lib/a/LICENSE", "lib/b/LICENSE", "lib"].map(|path| run.drive.book().at(path));
    let [first, second, folder] = ids.map(|id| id.expect("an object"));
    let (mut kept, _) = run.both_sides();
    kept.retain(|(name, _)| !name.starts_with("lib/"));
    kept.push(("lib".to_string(), "own h00001".to_string()));
    kept.sort();
    grow_old(&mut run);
    run.step(Who::Here, &Step::Remove("lib".to_string()));
    run.step(Who::Here, &write("lib", "own h00001"));
    somebody_gives_the_path(&mut run, &first, "lib/b/LICENSE");
    somebody_gives_the_path(&mut run, &second, "lib/a/LICENSE");
    an_older_file(&mut run, &folder, "added.txt");
    run.run_for(60_000);
    let asked = the_question_about_the_folder(&run);
    let asked = asked.unwrap_or_else(|| panic!("no question: {:#?}", run.told));
    let (now, keeps) = (run.now(), crate::type_mismatch::OPTION_PREFER_LOCAL);
    let database = run.device.running().runtime.state_db_mut();
    (database.resolve_decision(asked, keeps, now)).expect("the answer");
    run.run_for(180_000);
    assert_eq!(the_question_about_the_folder(&run), None, "{:#?}", run.told);
    run.rest("after the answer");
    let (here, there) = run.both_sides();
    assert_eq!(here, kept, "this device");
    assert_eq!(there, kept, "the cloud");
}

/// The other two answers keep the file in the cloud, and nothing goes up again.
#[test]
fn the_other_answers_about_a_file_that_moved_send_nothing_again() {
    use crate::type_mismatch::{OPTION_KEEP_BOTH, OPTION_PREFER_CLOUD};
    for choice in [OPTION_KEEP_BOTH, OPTION_PREFER_CLOUD] {
        let (run, text, _) = an_answer_about_a_file_that_moved(Edited::Never, choice);
        let (here, there) = run.both_sides();
        assert_eq!(here, there, "{choice}");
        let held = here.iter().filter(|(_, body)| *body == text).count();
        assert_eq!(held, 1, "{choice}: {here:?}");
        let told = run.told.lock().expect("lines");
        let sent = told.iter().any(|line| {
            line.ends_with("POST files name notes.txt") || line.ends_with("POST files name b")
        });
        assert!(!sent, "{choice}: the file went up again: {told:#?}");
        let object = run.drive.book().at("lib/b");
        let first = object.map(|id| run.drive.book().objects[&id].versions.len());
        assert_eq!(
            first,
            Some(1),
            "{choice}: another object, or one more version"
        );
    }
}

/// Ten minutes and more go by: from then on, two folders of one name are a question.
fn grow_old(run: &mut Run) {
    for _ in 0..11 {
        run.tick(60_000);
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

fn what_a_name_in_use_does(story: (&str, &str, bool, bool)) -> String {
    a_name_in_use_until(story, NameEnd::ItGetsAFreeName, Moment::Later)
}

/// What somebody does with the entry that got the name of another one (`It`), or with that
/// other one, to end the shared name.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum NameEnd {
    ItGetsAFreeName,
    TheOtherGetsAFreeName,
    ItIsRemoved,
    TheOtherIsRemoved,
}

/// Somebody ends a shared name with the entry that had it first: it gets another name, or it goes.
/// What had to stay until then follows the cloud, and no question stays.
#[test]
fn a_shared_name_ends_when_the_other_entry_leaves_it() {
    let wrong = [
        (
            "notes.txt",
            "lib/b",
            true,
            Moment::Later,
            NameEnd::TheOtherGetsAFreeName,
        ),
        (
            "src/util.rs",
            "lib/a",
            false,
            Moment::AtOnce,
            NameEnd::TheOtherIsRemoved,
        ),
        (
            "lib/b/LICENSE",
            "lib/b",
            false,
            Moment::AtOnce,
            NameEnd::TheOtherIsRemoved,
        ),
        (
            "lib/b",
            "notes.txt",
            true,
            Moment::Later,
            NameEnd::TheOtherIsRemoved,
        ),
        (
            "theirs",
            "lib/b/LICENSE",
            true,
            Moment::Later,
            NameEnd::TheOtherGetsAFreeName,
        ),
    ]
    .map(|(from, to, is_older, moment, end)| {
        a_name_in_use_until((from, to, is_older, true), end, moment)
    });
    assert!(wrong.concat().is_empty(), "{}", wrong.concat());
}

/// A device whose file `lib/b/index.js` has the name `lib/b` in the cloud and is alone in its folder
/// here, with the question about a file against a folder. Gives the id of the file.
fn with_a_file_alone_in_the_folder_of_its_name() -> (Run, String) {
    let mut run = Run::in_sync();
    let file = the_older_of(&mut run, "lib/b/index.js", "lib/b");
    grow_old(&mut run);
    somebody_gives_the_path(&mut run, &file, "lib/b");
    run.run_for(60_000);
    run.asks_for_a_scan();
    run.run_for(60_000);
    let neighbour = Step::Remove("lib/b/LICENSE".to_string());
    run.step(Who::Here, &neighbour);
    run.run_for(60_000);
    (run, file)
}

/// A removal of the file in the folder asks the cloud. Meanwhile the user is asked, and answers that
/// the folder of this device stays. The file stays: the answer removes the one in the cloud, and the
/// text would be nowhere.
#[test]
fn a_file_stays_while_an_answer_about_its_folder_waits() {
    let (mut run, file) = with_a_file_alone_in_the_folder_of_its_name();
    let kind = crate::type_mismatch::DECISION_KIND;
    let questions = open_questions(&run.device);
    let asked = questions.iter().find(|one| one.kind == kind);
    let asked = asked.expect("the question");
    let (path, now) = (run.device.local("lib/b/index.js"), run.now());
    let removal = [(path.clone(), PendingIntentKind::ApplyRemoteDelete, now)];
    let fresh = crate::safeguards::IntentSource::Fresh;
    // The question comes after the removal began.
    let database = run.device.running().runtime.state_db_mut();
    (database.withdraw_decision(asked.id, now)).expect("no question");
    (database.enqueue_intents_coalesced(&removal, fresh)).expect("the removal");
    run.reaches(&format!("GET files/{file}"), None, 250);
    let keeps = crate::type_mismatch::OPTION_PREFER_LOCAL;
    let database = run.device.running().runtime.state_db_mut();
    let question = database.create_decision(
        kind,
        asked.scope,
        asked.path.as_deref(),
        &asked.question,
        &asked.options,
        &asked.evidence,
        now,
    );
    let question = question.expect("the question");
    (database.resolve_decision(question, keeps, now)).expect("the answer");
    // The removal gets all its answers before the next tick, which starts the look of the answer.
    while run.let_others_go(None, None) || run.waits_for_a_worker(None) {}
    for _ in 0..4 {
        run.tick(250);
    }
    assert!(path.exists(), "{:#?}", run.told);
    run.rest("the answer");
    let (here, _) = run.both_sides();
    let kept = ("lib/b/index.js".to_string(), "own s00002".to_string());
    assert!(here.contains(&kept), "{here:?}");
}

/// A file is alone in its folder and takes the name of that folder in the cloud, and the user saves
/// it here at about the same moment. By its path the save would go into the file of the cloud as into
/// a folder, which Google Drive refuses. It waits with its reason, or for the answer to the question.
#[test]
fn a_save_of_a_file_alone_in_the_folder_of_its_name_waits() {
    for later_ms in [0, 1_000, 3_000, 6_000, 9_000] {
        let mut run = Run::in_sync();
        let neighbour = Step::Remove("lib/b/LICENSE".to_string());
        run.step(Who::Here, &neighbour);
        run.run_for(60_000);
        let file = the_older_of(&mut run, "lib/b/index.js", "lib/b");
        grow_old(&mut run);
        somebody_gives_the_path(&mut run, &file, "lib/b");
        run.run_for(later_ms);
        if !run.device.local("lib/b/index.js").exists() {
            continue;
        }
        run.step(Who::Here, &write("lib/b/index.js", "own h00001"));
        run.run_for(60_000);
        let database = run.device.runtime().state_db();
        let failed = database.failed_depth().expect("failed");
        assert_eq!(failed, 0, "{later_ms}: {:#?}", run.told);
        let waits = database.list_queue_intents(10).expect("the queue");
        let reason = vapor_shared::constants::engine::CLOUD_NAME_WAIT_REASON;
        let waits = waits
            .iter()
            .any(|one| one.last_error.as_deref() == Some(reason));
        let (here, there) = run.both_sides();
        let has = |files: &Files| files.iter().any(|(_, text)| text == "own h00001");
        let asked = open_questions(&run.device);
        assert!(has(&here), "{later_ms}: {here:?}");
        assert!(
            waits || !asked.is_empty() || has(&there),
            "{later_ms}: {:#?}",
            run.told
        );
    }
}

/// A file takes the name of a folder two levels above it, and that folder goes. The folders between
/// the two are here, so the file has no room at its new name. It stays, and the user is asked.
#[test]
fn a_file_from_deeper_in_the_folder_of_its_name_is_a_question() {
    let mut run = Run::in_sync();
    let file = the_older_of(&mut run, "lib/b/index.js", "lib");
    let folder = run.drive.book().at("lib").expect("the folder");
    grow_old(&mut run);
    somebody_gives_the_path(&mut run, &file, "lib");
    run.run_for(60_000);
    somebody_removes(&mut run, &folder);
    run.run_for(60_000);
    for _ in 0..2 {
        run.asks_for_a_scan();
        run.run_for(60_000);
        run.rest("a scan");
        let (here, there) = run.both_sides();
        let has = |files: &Files| files.iter().any(|(_, text)| text == "own s00002");
        assert!(has(&here) && has(&there), "{here:?} {there:?}");
        let asked = open_questions(&run.device);
        assert!(here == there || !asked.is_empty(), "{here:?} {there:?}");
    }
}

/// Somebody gives a file the name of its own folder, and removes that folder later, while the daemon
/// runs. When the last neighbour of the file has left here, the folder above is scanned at once, so
/// both sides are the same in a minute, and not only with the next whole scan.
#[test]
fn the_folder_above_is_scanned_when_a_file_with_the_name_of_its_folder_is_alone() {
    for (is_older, later_ms) in [(true, 0), (true, 60_000), (false, 0), (false, 60_000)] {
        let case = format!("older {is_older}, {later_ms} ms");
        let mut run = Run::in_sync();
        let (older, other) = match is_older {
            true => ("lib/b/index.js", "lib/b"),
            false => ("lib/b", "lib/b/index.js"),
        };
        the_older_of(&mut run, older, other);
        let [file, folder] = ["lib/b/index.js", "lib/b"].map(|path| run.drive.book().at(path));
        grow_old(&mut run);
        somebody_gives_the_path(&mut run, &file.expect("the file"), "lib/b");
        run.run_for(later_ms);
        somebody_removes(&mut run, &folder.expect("the folder"));
        run.told.lock().expect("lines").clear();
        run.run_out(120_000);
        let (here, there) = run.both_sides();
        assert_eq!(here, there, "{case}: {:#?}", run.told);
        // A walk can see the folder empty here while the file is on its way down, and ask about the two.
        // Nothing is left to decide then. The next whole scan ends that question, and the one about the
        // shared name.
        run.asks_for_a_scan();
        run.run_out(60_000);
        let kind = crate::type_mismatch::DECISION_KIND;
        let questions = open_questions(&run.device);
        assert!(questions.iter().all(|one| one.kind != kind), "{case}");
    }
}

/// The user puts a copy of a folder back in its place, so each file in it is another one than the one
/// of its row, with the same text. In the same seconds a folder in the cloud gets the name of one of
/// them, and that file gets another name there. The row lets no removal of the file here go on. The
/// two sides are the same at the end, or the user is asked.
#[test]
fn a_file_of_a_copy_that_was_put_back_is_no_silent_difference() {
    let mut wrong = String::new();
    for (copied_ms, second_ms) in [
        (1_000, 3_000),
        (1_000, 5_500),
        (1_000, 9_000),
        (15_000, 3_000),
        (15_000, 5_500),
        (15_000, 9_000),
    ] {
        let mut run = Run::in_sync();
        grow_old(&mut run);
        let file = run.drive.book().at("lib/b/LICENSE").expect("the file");
        let theirs = {
            let mut book = run.drive.book();
            let folder = book.make(ROOT, "theirs", true, Vec::new(), BTreeMap::new());
            let text = b"own c00003".to_vec();
            let inside = book.make(&folder, "new.txt", false, text, BTreeMap::new());
            book.other_makes(&inside);
            folder
        };
        let [folder, copy] = ["lib/b", "backup"].map(str::to_string);
        run.step(Who::Here, &Step::Copy(folder.clone(), copy.clone()));
        run.run_for(copied_ms);
        run.step(Who::Here, &Step::Remove(folder.clone()));
        run.tick(20);
        run.step(Who::Here, &Step::Rename(copy, folder));
        somebody_gives_the_path(&mut run, &theirs, "lib/b/LICENSE");
        run.run_for(second_ms);
        somebody_gives_the_path(&mut run, &file, "zfree");
        for _ in 0..2 {
            run.run_out(60_000);
            run.asks_for_a_scan();
        }
        run.rest("a scan");
        let (here, there) = run.both_sides();
        if here != there && open_questions(&run.device).is_empty() {
            wrong += &format!("\n{copied_ms}, {second_ms}: here {here:?}, there {there:?}");
        }
    }
    assert!(wrong.is_empty(), "{wrong}");
}

/// What else is in the folder when a file takes its name and the folder goes: an empty folder, a file
/// that macOS writes, or a neighbour that the user saves when its removal is already queued. The two
/// sides are the same after a scan, or the user is asked. No text goes, and no work fails for good.
#[test]
fn what_else_is_in_the_folder_of_the_name_is_no_silent_difference() {
    for (what, may_ask) in [("empty", false), ("macos", true), ("saved", true)] {
        let mut run = Run::in_sync();
        match what {
            "empty" => run.step(Who::Here, &Step::MakeFolder("lib/b/tmp/deep".to_string())),
            "macos" => run.step(Who::Here, &write("lib/b/.DS_Store", "finder")),
            _ => {}
        }
        run.run_for(30_000);
        the_older_of(&mut run, "lib/b/index.js", "lib/b");
        let [file, folder] = ["lib/b/index.js", "lib/b"].map(|path| run.drive.book().at(path));
        grow_old(&mut run);
        somebody_gives_the_path(&mut run, &file.expect("the file"), "lib/b");
        run.run_for(60_000);
        somebody_removes(&mut run, &folder.expect("the folder"));
        if what == "saved" {
            let neighbour = run.device.local("lib/b/LICENSE");
            let is_queued = |run: &Run| {
                let queue = run.device.runtime().state_db().list_queue_intents(20);
                let queue = queue.expect("the queue");
                queue.iter().any(|one| one.path == neighbour)
            };
            let waits = (0..400).any(|_| {
                run.let_others_go(None, None);
                run.tick(250);
                is_queued(&run)
            });
            assert!(waits, "the removal of the neighbour: {:#?}", run.told);
            run.step(Who::Here, &write("lib/b/LICENSE", "own h00001"));
        }
        run.run_for(120_000);
        run.asks_for_a_scan();
        run.run_for(120_000);
        run.rest(what);
        let (here, there) = run.both_sides();
        let asked = !open_questions(&run.device).is_empty();
        assert!(
            here == there || asked && may_ask,
            "{what}: {here:?} {there:?}"
        );
        let failed = run.device.runtime().state_db().failed_depth();
        assert_eq!(failed.expect("failed"), 0, "{what}: {:#?}", run.told);
        let has = |text: &str| here.iter().any(|(_, body)| body == text);
        assert!(has("own s00002"), "{what}: {here:?}");
        assert!(what != "saved" || has("own h00001"), "{what}: {here:?}");
    }
}

/// The open question about a file against a folder, by its number.
fn the_question_about_the_folder(run: &Run) -> Option<i64> {
    let kind = crate::type_mismatch::DECISION_KIND;
    let questions = open_questions(&run.device);
    let asked = questions.iter().find(|one| one.kind == kind);
    asked.map(|asked| asked.id)
}

/// A file takes the name of its folder, and the folder goes. The look at the neighbour takes longer
/// than all the rest, and the user saves the neighbour before it ends. The neighbour stays, no removal
/// and no walk is on its way any more, and so the download asks. The first answer counts: this device
/// keeps its folder, the file in the cloud goes, and the same question does not come again.
#[test]
fn the_first_answer_to_a_question_of_a_download_counts() {
    let mut run = Run::in_sync();
    the_older_of(&mut run, "lib/b/index.js", "lib/b");
    let [file, folder, neighbour] =
        ["lib/b/index.js", "lib/b", "lib/b/LICENSE"].map(|path| run.drive.book().at(path));
    grow_old(&mut run);
    somebody_gives_the_path(&mut run, &file.expect("the file"), "lib/b");
    run.run_for(60_000);
    somebody_removes(&mut run, &folder.expect("the folder"));
    let look = format!("GET files/{}", neighbour.expect("the neighbour"));
    let here = run.device.local("lib/b");
    let is_quiet = |run: &Run| {
        let queue = run.device.runtime().state_db().list_queue_intents(20);
        let queue = queue.expect("the queue");
        !queue.iter().any(|one| {
            one.path == here
                && matches!(
                    one.kind,
                    PendingIntentKind::ApplyRemoteDelete | PendingIntentKind::ReconcileSubtree
                )
        })
    };
    let is_held = (0..240).any(|_| {
        run.passes(1_000, &|_, words| words.contains(&look));
        !run.all_waiting(&look).is_empty() && is_quiet(&run)
    });
    assert!(is_held, "the look at the neighbour: {:#?}", run.told);
    run.step(Who::Here, &write("lib/b/LICENSE", "own h00001"));
    run.run_for(180_000);
    let asked = the_question_about_the_folder(&run);
    let asked = asked.unwrap_or_else(|| panic!("the question: {:#?}", run.told));
    let (now, keeps) = (run.now(), crate::type_mismatch::OPTION_PREFER_LOCAL);
    let database = run.device.running().runtime.state_db_mut();
    (database.resolve_decision(asked, keeps, now)).expect("the answer");
    run.run_for(180_000);
    assert_eq!(the_question_about_the_folder(&run), None, "{:#?}", run.told);
    run.rest("the answer");
    let (here, there) = run.both_sides();
    assert_eq!(here, there);
    for (name, text) in [("index.js", "own s00002"), ("LICENSE", "own h00001")] {
        let kept = (format!("lib/b/{name}"), text.to_string());
        assert!(here.contains(&kept), "{here:?}");
    }
}

/// The folder is older than the file that gets its name, so no file in it has a mark. Somebody removes
/// the folder in the cloud, and the user adds a file to it when that news is here. The name is
/// compared at once: the user is asked in two minutes, and not with the next whole scan.
#[test]
fn a_removed_folder_with_a_new_file_and_a_file_at_its_name_asks_at_once() {
    let mut run = Run::in_sync();
    let folder = the_older_of(&mut run, "lib/b", "notes.txt");
    let file = run.drive.book().at("notes.txt").expect("the file");
    grow_old(&mut run);
    somebody_gives_the_path(&mut run, &file, "lib/b");
    run.run_for(20_000);
    somebody_removes(&mut run, &folder);
    let here = run.device.local("lib/b");
    let is_told = |run: &Run| {
        let queue = run.device.runtime().state_db().list_queue_intents(20);
        let queue = queue.expect("the queue");
        (queue.iter())
            .any(|one| one.path == here && one.kind == PendingIntentKind::ApplyRemoteDelete)
    };
    let told = (0..400).any(|_| {
        run.let_others_go(None, None);
        run.tick(50);
        is_told(&run)
    });
    assert!(told, "the removal of the folder: {:#?}", run.told);
    run.step(Who::Here, &write("lib/b/new.txt", "own h00001"));
    run.run_for(120_000);
    let asked = the_question_about_the_folder(&run);
    assert!(asked.is_some(), "{:#?}", run.told);
    let (here, _) = run.both_sides();
    let added = ("lib/b/new.txt".to_string(), "own h00001".to_string());
    assert!(here.contains(&added), "{here:?}");
}

/// A file takes the name of the folder, and the folder goes. The removal of the one file in it,
/// `lib/b/LICENSE`, asks the cloud, and the answer takes long. Meanwhile the user puts a new file into
/// the folder, and a scan asks about the two. Gives the file that took the name, and the question.
fn a_removal_is_on_its_way_when_the_user_is_asked(run: &mut Run) -> (String, i64) {
    run.step(Who::Here, &Step::Remove("lib/b/index.js".to_string()));
    run.run_for(60_000);
    let folder = the_older_of(run, "lib/b", "notes.txt");
    let file = run.drive.book().at("notes.txt").expect("the file");
    grow_old(run);
    somebody_gives_the_path(run, &file, "lib/b");
    run.run_for(20_000);
    somebody_removes(run, &folder);
    run.asks_for_a_scan();
    // The look of the removal at the name of its file.
    let look = "name = 'LICENSE'";
    run.reaches(look, None, 250);
    let held = run.waiting(look);
    run.step(Who::Here, &write("lib/b/new.txt", "own h00001"));
    run.asks_for_a_scan();
    let asked = (0..2_400).find_map(|_| {
        run.let_others_go(Some(held), None);
        run.tick(50);
        the_question_about_the_folder(run)
    });
    let asked = asked.unwrap_or_else(|| panic!("no question: {:#?}", run.told));
    run.let_go(held, Fault::None);
    run.run_for(60_000);
    let stays = run.device.local("lib/b/LICENSE").exists();
    assert!(stays, "{:#?}", run.told);
    (file, asked)
}

/// The file stays until the answer, and the user keeps the folder with every file in it.
#[test]
fn a_removal_on_its_way_takes_nothing_from_a_folder_that_the_user_is_asked_about() {
    let mut run = Run::in_sync();
    let text = run.cloud_text("lib/b/LICENSE");
    let (_, asked) = a_removal_is_on_its_way_when_the_user_is_asked(&mut run);

    let (now, keeps) = (run.now(), crate::type_mismatch::OPTION_PREFER_LOCAL);
    let database = run.device.running().runtime.state_db_mut();
    (database.resolve_decision(asked, keeps, now)).expect("the answer");
    run.run_for(180_000);
    // The file under its old name here had no room for the new one. The next
    // whole scan finds that its object went with the answer.
    run.asks_for_a_scan();
    run.run_for(60_000);
    run.rest("after the answer");
    let (here, there) = run.both_sides();
    assert_eq!(here, there, "{:#?}", run.told);
    let new = ("lib/b/new.txt".to_string(), "own h00001".to_string());
    for file in [("lib/b/LICENSE".to_string(), text), new] {
        assert!(here.contains(&file), "{file:?}: {here:?}");
    }
}

/// Nobody answers, and the device rests with the question open, also after more scans. Then the file
/// leaves the name in the cloud. The question closes, and the removal comes again.
#[test]
fn a_removal_that_a_question_ended_comes_again_when_the_question_closes() {
    let mut run = Run::in_sync();
    let (file, asked) = a_removal_is_on_its_way_when_the_user_is_asked(&mut run);
    let removed = run.device.local("lib/b/LICENSE");
    for _ in 0..2 {
        run.asks_for_a_scan();
        run.rest("with the question");
        assert_eq!(the_question_about_the_folder(&run), Some(asked));
        assert!(removed.exists(), "{:#?}", run.told);
    }

    somebody_gives_the_path(&mut run, &file, "notes.txt");
    run.rest("after the question");
    assert_eq!(the_question_about_the_folder(&run), None);
    assert!(!removed.exists(), "{:#?}", run.told);
    let (here, there) = run.both_sides();
    assert_eq!(here, there);
    let new = ("lib/b/new.txt".to_string(), "own h00001".to_string());
    assert!(here.contains(&new), "{here:?}");
}

/// An older file in the cloud gets the name of a folder. Before the news of it is here, the user puts a
/// new file into that folder. Google Drive takes nothing into a file. Nothing fails: the user is asked
/// about the two, and the device rests. The file goes up when the name is free, with no scan.
#[test]
fn a_new_file_goes_up_when_no_file_has_the_name_of_its_folder_any_more() {
    for (later_ms, deeper) in [
        (0, ""),
        (0, "more/"),
        (1_000, ""),
        (3_000, ""),
        (3_000, "more/"),
    ] {
        let new = format!("lib/b/{deeper}new.txt");
        let case = format!("{new}, {later_ms}");
        let mut run = Run::in_sync();
        grow_old(&mut run);
        let above = run.drive.book().at("lib").expect("the folder above");
        let file = an_older_file(&mut run, &above, "b");
        run.run_for(later_ms);
        run.step(Who::Here, &write(&new, "own h00001"));
        run.run_out(180_000);
        let failed = run.device.runtime().state_db().failed_depth();
        assert_eq!(failed.expect("failed"), 0, "{case}: {:#?}", run.told);
        run.rest("with the question");
        assert!(
            the_question_about_the_folder(&run).is_some(),
            "{case}: {:#?}",
            run.told
        );

        somebody_gives_the_path(&mut run, &file, "free");
        run.run_out(180_000);
        let (here, there) = run.both_sides();
        assert_eq!(here, there, "{case}: {:#?}", run.told);
        assert!(
            there.contains(&(new, "own h00001".to_string())),
            "{case}: {there:?}"
        );
        assert!(
            open_questions(&run.device).is_empty(),
            "{case}: {:#?}",
            run.told
        );
    }
}

/// Whether the file `name` here waits because of its name in the cloud. No try failed.
fn waits_for_its_name(run: &Run, name: &str) -> bool {
    let queue = run.device.runtime().state_db().list_queue_intents(20);
    let (path, reason) = (
        run.device.local(name),
        vapor_shared::constants::engine::CLOUD_NAME_WAIT_REASON,
    );
    (queue.expect("the queue").iter()).any(|one| {
        one.path == path && one.last_error.as_deref() == Some(reason) && one.attempt_count == 0
    })
}

/// An older file gets the name of a folder, and the news of it takes long. Meanwhile the user puts a new
/// file into the folder, and the older file leaves the name again. Nobody is asked, and no walk comes.
/// The new file waits with its reason, and goes up when the name is free.
#[test]
fn a_new_file_waits_for_a_name_that_no_news_tells_of() {
    let mut run = Run::in_sync();
    grow_old(&mut run);
    run.drive.book().lag_ms = 36_000_000;
    let above = run.drive.book().at("lib").expect("the folder above");
    let file = an_older_file(&mut run, &above, "b");
    run.step(Who::Here, &write("lib/b/new.txt", "own h00001"));
    run.run_for(40_000);
    assert!(waits_for_its_name(&run, "lib/b/new.txt"), "{:#?}", run.told);
    assert!(open_questions(&run.device).is_empty(), "{:#?}", run.told);
    somebody_gives_the_path(&mut run, &file, "free");
    run.run_for(330_000);
    let new = run.drive.book().at("lib/b/new.txt");
    assert!(new.is_some(), "{:#?}", run.told);
}

/// In `push-only`, the news of the file with the name of a folder takes 45 minutes. A new file in that
/// folder waits, and looks less and less often. Then the mirror removes the file in its way, and the new
/// one goes up at once.
#[test]
fn a_new_file_that_waited_long_goes_up_when_a_mirror_makes_room() {
    let mut run = Run::in_sync();
    grow_old(&mut run);
    run.quits();
    run.drive.gate.set_open(true);
    run.device.stop();
    run.device.sync_mode = SyncMode::PushOnly;
    run.start();
    run.rest("the mirror");
    run.drive.book().lag_ms = 360_000_000;
    let above = run.drive.book().at("lib").expect("the folder above");
    let file = an_older_file(&mut run, &above, "b");
    run.step(Who::Here, &write("lib/b/new.txt", "own h00001"));
    run.run_out(2_700_000);
    assert!(waits_for_its_name(&run, "lib/b/new.txt"), "{:#?}", run.told);
    {
        let mut book = run.drive.book();
        book.lag_ms = 0;
        let now = book.now_ms;
        book.log.retain(|(at, _)| *at <= now);
        book.note(&file);
    }
    run.run_out(180_000);
    let new = run.drive.book().at("lib/b/new.txt");
    assert!(new.is_some(), "{:#?}", run.told);
}

/// The user keeps the folder, and before Vapor removes the file with its name, that file gets another
/// name. Nothing is left to remove. The new file in the folder goes up all the same.
#[test]
fn a_new_file_goes_up_when_the_file_left_before_its_removal() {
    let mut run = Run::in_sync();
    let file = the_older_of(&mut run, "lib/b/index.js", "lib/b");
    let folder = run.drive.book().at("lib/b").expect("the folder");
    grow_old(&mut run);
    somebody_gives_the_path(&mut run, &file, "lib/b");
    somebody_removes(&mut run, &folder);
    run.step(Who::Here, &write("lib/b/new.txt", "own h00001"));
    run.run_for(120_000);
    let asked = the_question_about_the_folder(&run).expect("the question");
    let (now, keeps) = (run.now(), crate::type_mismatch::OPTION_PREFER_LOCAL);
    let database = run.device.running().runtime.state_db_mut();
    (database.resolve_decision(asked, keeps, now)).expect("the answer");
    // The look of the answer still finds the file. The one of the removal does not.
    run.reaches("name = 'b'", None, 250);
    let held = run.waiting("name = 'b'");
    run.let_go(held, Fault::None);
    run.drive.book().lag_ms = 36_000_000;
    somebody_gives_the_path(&mut run, &file, "free");
    run.run_for(180_000);
    let new = run.drive.book().at("lib/b/new.txt");
    assert!(new.is_some(), "{:#?}", run.told);
}

/// A rule of a folder hides a synced file, and another device gives the object of the file a
/// place in another folder, where a rule can hide it too. Then the rules go, and each folder
/// gets a scan of its own. When the feed tells of the new place as the rules go, the file is
/// there and nowhere else. When it tells before, or while the file goes up under its old name,
/// or not for hours, Vapor can take the two names for two files.
/// The text is at the new place in each order, and the two sides are equal, with no conflict
/// copy.
#[test]
#[cfg_attr(windows, ignore = "no number and no change time of a file there yet")]
fn a_file_that_a_rule_frees_is_at_the_place_that_the_cloud_gave_it() {
    let rule = |folder: &str| format!("{folder}/.vaporignore");
    let orders = [
        "the feed",
        "the feed before",
        "the feed during the upload",
        "a scan before",
        "a scan after",
    ];
    let (mut wrong, mut during_an_upload) = (String::new(), 0);
    for (from, to) in [("lib", "src"), ("src", "lib")] {
        for hides_the_new_name in [false, true] {
            for found_by in orders {
                let mut run = Run::in_sync();
                let (old, new) = (format!("{from}/x.txt"), format!("{to}/x.txt"));
                run.step(Who::Here, &write(&old, "own h00001"));
                run.rest("the file");
                run.step(Who::Here, &write(&rule(from), "x.txt\n"));
                if hides_the_new_name {
                    run.step(Who::Here, &write(&rule(to), "x.txt\n"));
                }
                run.rest("the rule");
                if !["the feed", "the feed before"].contains(&found_by) {
                    run.drive.book().lag_ms = 36_000_000;
                }
                run.step(Who::Cloud, &Step::Rename(old.clone(), new.clone()));
                if found_by == "a scan before" {
                    run.asks_for_a_scan();
                }
                if ["the feed before", "a scan before"].contains(&found_by) {
                    run.run_out(60_000);
                }
                run.told.lock().expect("lines").clear();
                let mut others = vec![write(&rule(from), "another.txt\n")];
                if hides_the_new_name {
                    others.push(write(&rule(to), "another.txt\n"));
                }
                run.changes_the_rules_with_a_poll(&others);
                if found_by == "the feed during the upload" {
                    let upload = "POST files name x.txt";
                    let is_held = |_, words: &str| words.contains(upload);
                    let goes_up = |run: &Run| !run.all_waiting(upload).is_empty();
                    for _ in 0..20 {
                        if goes_up(&run) {
                            break;
                        }
                        run.passes(1_000, &is_held);
                    }
                    run.the_feed_tells_of(&new);
                    for _ in 0..10 {
                        run.passes(1_000, &is_held);
                    }
                    let is_the_news = |line: &String| {
                        line.contains("Enqueuing remote change") && line.contains("x.txt")
                    };
                    let news_came = run.told.lock().expect("lines").iter().any(is_the_news);
                    during_an_upload += usize::from(goes_up(&run) && news_came);
                }
                run.run_out(60_000);
                let told = run.told.lock().expect("lines").join("\n");
                assert!(told.contains("a scan of each one"), "{told}");
                run.asks_for_a_scan();
                run.run_out(60_000);

                let (here, there) = run.both_sides();
                let [here, there] = [here, there].map(|files| names_with(&files, "own h00001"));
                let is_right = here == there
                    && here.contains(&new)
                    && (here.len() == 1 || (found_by != "the feed" && here.contains(&old)));
                if !is_right || here.len() > 2 {
                    wrong += &format!(
                        "\n{old} to {new}, hidden there too: {hides_the_new_name}, {found_by}: \
                         here {here:?}, in the cloud {there:?}"
                    );
                }
            }
        }
    }
    assert!(wrong.is_empty(), "{wrong}");
    // When both names are hidden and the new one is in `lib`, the scan of `lib` is first and
    // finds it. Then nothing goes up under the old name.
    assert_eq!(during_an_upload, 3, "how often the news met the upload");
}

/// An ignore rule hides the older file that has the name of a folder, and not the folder. The user is
/// asked about the name only. The new file in the folder waits, and it is not tried again and again. It
/// goes up when the name is free, with no scan.
#[test]
fn a_new_file_is_not_tried_again_and_again_next_to_a_hidden_file() {
    let mut run = Run::in_sync();
    run.step(Who::Here, &write(".vaporignore", "b\n!b/\n"));
    run.run_for(60_000);
    run.restart();
    run.rest("with the rule");
    grow_old(&mut run);
    let above = run.drive.book().at("lib").expect("the folder above");
    let file = an_older_file(&mut run, &above, "b");
    run.run_for(60_000);
    run.step(Who::Here, &write("lib/b/new.txt", "own h00001"));
    run.told.lock().expect("lines").clear();
    run.run_for(1_800_000);
    let told = run.told.lock().expect("lines").join("\n");
    let looks = told.matches("name = 'b'").count();
    assert!((1..100).contains(&looks), "{looks} looks: {told}");
    assert!(waits_for_its_name(&run, "lib/b/new.txt"), "{told}");
    let failed = run.device.runtime().state_db().failed_depth();
    assert_eq!(failed.expect("failed"), 0, "{told}");
    assert!(asks_about_a_name(&run), "{told}");
    assert_eq!(the_question_about_the_folder(&run), None, "{told}");

    somebody_gives_the_path(&mut run, &file, "free");
    run.run_for(180_000);
    let new = run.drive.book().at("lib/b/new.txt");
    assert!(new.is_some(), "{:#?}", run.told);
    assert!(open_questions(&run.device).is_empty(), "{:#?}", run.told);
}

/// A file takes the name of its own folder, and the folder goes. The user puts a new file into the
/// folder before that news is here. Nothing fails: the user is asked soon, with no scan, and with the
/// answer the new file is on both sides.
#[test]
fn a_new_file_in_a_folder_whose_name_a_file_took_is_a_question() {
    for later_ms in [0, 1_000, 3_000, 6_000] {
        let mut run = Run::in_sync();
        let file = the_older_of(&mut run, "lib/b/index.js", "lib/b");
        let folder = run.drive.book().at("lib/b").expect("the folder");
        grow_old(&mut run);
        somebody_gives_the_path(&mut run, &file, "lib/b");
        somebody_removes(&mut run, &folder);
        run.run_for(later_ms);
        run.step(Who::Here, &write("lib/b/new.txt", "own h00001"));
        run.run_out(120_000);
        let failed = run.device.runtime().state_db().failed_depth();
        assert_eq!(failed.expect("failed"), 0, "{later_ms}: {:#?}", run.told);
        let asked = the_question_about_the_folder(&run);
        let asked = asked.unwrap_or_else(|| panic!("{later_ms}: no question: {:#?}", run.told));
        let (now, both) = (run.now(), crate::type_mismatch::OPTION_KEEP_BOTH);
        let database = run.device.running().runtime.state_db_mut();
        (database.resolve_decision(asked, both, now)).expect("the answer");
        run.run_out(180_000);
        run.asks_for_a_scan();
        run.rest("after the answer");
        let (here, there) = run.both_sides();
        assert_eq!(here, there, "{later_ms}: {:#?}", run.told);
        let has_it = there.iter().any(|(_, text)| text == "own h00001");
        assert!(has_it, "{later_ms}: {there:?}");
    }
}

/// An empty folder that an ignore rule hides is in the folder of the name. No removal takes it, so the
/// file has no room. The question stays one question, also after more scans.
#[test]
fn an_empty_hidden_folder_keeps_the_one_question() {
    let mut run = Run::in_sync();
    let build = Step::MakeFolder("lib/b/build".to_string());
    run.step(Who::Here, &build);
    run.run_for(30_000);
    the_older_of(&mut run, "lib/b/index.js", "lib/b");
    let [file, folder] = ["lib/b/index.js", "lib/b"].map(|path| run.drive.book().at(path));
    grow_old(&mut run);
    somebody_gives_the_path(&mut run, &file.expect("the file"), "lib/b");
    run.run_for(60_000);
    let first = the_question_about_the_folder(&run);
    assert!(first.is_some(), "{:#?}", run.told);
    somebody_removes(&mut run, &folder.expect("the folder"));
    for _ in 0..3 {
        run.run_for(60_000);
        run.asks_for_a_scan();
        run.run_for(60_000);
        assert_eq!(
            the_question_about_the_folder(&run),
            first,
            "{:#?}",
            run.told
        );
    }
    assert!(run.device.local("lib/b/index.js").exists());
}

/// Two folders of one name, and one file here is of the second one. Another device adds a file to the
/// first folder and removes it, again and again. Each time that file is alone here again. The walk
/// that looks at the name lists this folder and the one above it, and not the whole profile.
#[test]
fn a_file_that_is_alone_again_and_again_lists_two_folders() {
    let mut run = Run::in_sync();
    run.step(Who::Here, &write("docs/new.txt", "own h00001"));
    run.run_for(30_000);
    let second = run.drive.book().at("docs").expect("the folder");
    grow_old(&mut run);
    let first = {
        let mut book = run.drive.book();
        let folder = book.make(ROOT, "docs", true, Vec::new(), BTreeMap::new());
        book.objects.get_mut(&folder).expect("it").made_ms -= 86_400_000;
        let text = b"own c00001".to_vec();
        let inside = book.make(&folder, "first.txt", false, text, BTreeMap::new());
        book.other_makes(&inside);
        book.note(&folder);
        inside
    };
    run.run_for(60_000);
    run.asks_for_a_scan();
    run.run_for(60_000);
    somebody_removes(&mut run, &first);
    run.told.lock().expect("lines").clear();
    run.run_for(60_000);
    let told = run.told.lock().expect("lines").clone();
    let lists = |line: &&String| line.contains("in parents and trashed = false");
    let lists: Vec<_> = told.iter().filter(lists).collect();
    assert!(lists.len() <= 3, "{second}: {lists:#?}");
    assert!(run.device.local("docs/new.txt").exists(), "{told:#?}");
}

/// Somebody gives a file the name of its own folder, and removes the folder while no daemon runs. The
/// scan finds both files of the folder to remove, and the look at the other one takes longer. The
/// file goes last, so one scan is enough.
#[test]
fn a_file_that_takes_the_name_of_its_folder_goes_after_the_others() {
    let mut run = Run::in_sync();
    let file = the_older_of(&mut run, "lib/b/index.js", "lib/b");
    let [folder, other] = ["lib/b", "lib/b/LICENSE"].map(|path| run.drive.book().at(path));
    let (folder, other) = (folder.expect("the folder"), other.expect("the other file"));
    grow_old(&mut run);
    somebody_gives_the_path(&mut run, &file, "lib/b");
    run.run_for(60_000);
    run.drive.gate.set_open(true);
    run.device.stop();
    somebody_removes(&mut run, &folder);
    run.start();
    let look = format!("GET files/{other}");
    for _ in 0..60 {
        run.passes(1_000, &|_, words| words.contains(&look));
    }
    assert!(!run.all_waiting(&look).is_empty(), "{:#?}", run.told);
    run.rest("the scan");
    let (here, there) = run.both_sides();
    assert_eq!(here, there, "{:#?}", run.told);
}

/// The user made the folder of a file again, so the row of the file says nothing about the one that
/// is there. When the cloud has a folder at its name, the file stays, and the user is asked.
#[test]
fn a_file_that_no_row_vouches_for_is_a_question() {
    let mut run = Run::in_sync();
    grow_old(&mut run);
    let rename = Step::Rename("lib/b".to_string(), "backup".to_string());
    run.step(Who::Here, &rename);
    run.step(Who::Here, &write("lib/b/LICENSE", "the licence of all"));
    let file = run.drive.book().at("lib/b/LICENSE").expect("the file");
    somebody_gives_the_path(&mut run, &file, "zfree");
    let theirs = {
        let mut book = run.drive.book();
        let above = book.at("lib/b").expect("the folder above");
        let folder = book.make(&above, "LICENSE", true, Vec::new(), BTreeMap::new());
        let text = b"own c00003".to_vec();
        let file = book.make(&folder, "new.txt", false, text, BTreeMap::new());
        book.other_makes(&file);
        folder
    };
    let texts = ["the licence of all".to_string()].into();
    let mut wrong = texts_that_left(&mut run, &texts);
    let (here, there) = run.both_sides();
    if here != there && open_questions(&run.device).is_empty() {
        wrong += &format!("\nhere {here:?}, there {there:?}, and no question");
    }
    assert!(wrong.is_empty(), "{theirs}: {wrong}\n{:#?}", run.told);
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

/// Two entries of the cloud share a name, and one of the two leaves it. The feed tells of that one
/// only. This device and the cloud are the same again with no scan, and nobody is asked any more.
#[test]
fn the_end_of_a_shared_name_needs_no_scan() {
    let names = [
        ("src/main.rs", "src/util.rs"),
        ("lib/a", "lib/b"),
        ("notes.txt", "lib/b"),
    ];
    let ends = [
        NameEnd::ItGetsAFreeName,
        NameEnd::TheOtherGetsAFreeName,
        NameEnd::ItIsRemoved,
        NameEnd::TheOtherIsRemoved,
    ];
    let of_a_name = |(from, to): (&'static str, &'static str)| {
        let mut wrong = String::new();
        for (end, is_older) in ends.iter().flat_map(|end| [(*end, true), (*end, false)]) {
            let case = format!("\n{from} gets {to}, older {is_older}, {end:?}");
            let mut run = Run::in_sync();
            let (older, other) = if is_older { (from, to) } else { (to, from) };
            the_older_of(&mut run, older, other);
            grow_old(&mut run);
            let ids = [from, to].map(|path| run.drive.book().at(path));
            let [it, the_other] = ids.map(|id| id.expect("an object"));
            somebody_gives_the_path(&mut run, &it, to);
            run.run_for(20_000);
            run.asks_for_a_scan();
            run.run_out(60_000);
            if !asks_about_a_name(&run) {
                wrong += &format!("{case}: nobody asks about the name");
            }
            match end {
                NameEnd::ItGetsAFreeName => somebody_gives_the_path(&mut run, &it, "zfree"),
                NameEnd::TheOtherGetsAFreeName => {
                    somebody_gives_the_path(&mut run, &the_other, "zfree");
                }
                NameEnd::ItIsRemoved => _ = somebody_removes(&mut run, &it),
                NameEnd::TheOtherIsRemoved => _ = somebody_removes(&mut run, &the_other),
            }
            run.run_out(180_000);
            if asks_about_a_name(&run) {
                wrong += &format!("{case}: the question stays");
            }
            // The object that went can have a file here under the name that it had before it
            // shared one. The news of Google Drive says nothing of that name.
            if matches!(end, NameEnd::ItIsRemoved) {
                run.asks_for_a_scan();
                run.run_out(60_000);
            }
            let (here, there) = run.both_sides();
            if here != there {
                wrong += &format!("{case}: here {here:?}, there {there:?}");
            }
        }
        wrong
    };
    let wrong: String = std::thread::scope(|all| {
        let runs = names.map(|name| all.spawn(move || of_a_name(name)));
        let ends = runs.into_iter().map(|run| run.join().expect("a run"));
        ends.collect()
    });
    assert!(wrong.is_empty(), "{wrong}");
}

/// Two files in the cloud have one name, and the user is asked. A walk of another name in the same
/// folder, and a walk of the name itself while both have it, leave the question open.
#[test]
fn the_question_about_a_shared_name_stays_while_two_have_it() {
    let mut run = Run::in_sync();
    grow_old(&mut run);
    an_older_file(&mut run, ROOT, "notes.txt");
    run.run_for(20_000);
    run.asks_for_a_scan();
    run.run_for(60_000);
    assert!(asks_about_a_name(&run), "{:#?}", run.told);
    let ids = |run: &Run| -> Vec<i64> {
        let questions = open_questions(&run.device);
        questions.into_iter().map(|question| question.id).collect()
    };
    let asked = ids(&run);
    for name in ["src", "notes.txt"] {
        let (path, now) = (run.device.local(name), run.now());
        let runtime = &mut run.device.running().runtime;
        // The walk compares the name in the folder above first.
        runtime.give_a_holder_pass(&path);
        let walk = [(path, PendingIntentKind::ReconcileSubtree, now)];
        let fresh = crate::safeguards::IntentSource::Fresh;
        (runtime
            .state_db_mut()
            .enqueue_intents_coalesced(&walk, fresh))
        .expect("queue a walk");
        run.run_for(60_000);
        // The same question, and not a new one in its place.
        assert_eq!(ids(&run), asked, "{name}: {:#?}", run.told);
    }
}

/// Another device puts a second file of one name into a folder, next to an older one or next to a
/// younger one. The feed tells of it, and no scan runs. An hour later the one that Vapor syncs goes.
/// The folder above got another name meanwhile, or not. The other file comes with no scan.
#[test]
fn a_second_file_that_only_the_feed_showed_comes_when_the_first_one_goes() {
    let mut wrong = String::new();
    for (is_older, is_moved) in [(false, false), (true, false), (false, true)] {
        let mut run = Run::in_sync();
        grow_old(&mut run);
        let folder = run.drive.book().at("src").expect("the folder");
        let first = run.drive.book().at("src/util.rs").expect("the first one");
        let second = {
            let mut book = run.drive.book();
            let text = b"of another device".to_vec();
            let second = book.make(&folder, "util.rs", false, text, BTreeMap::new());
            let made_ms = book.objects[&first].made_ms;
            let made_ms = if is_older {
                made_ms - 86_400_000
            } else {
                made_ms + 60_000
            };
            book.objects.get_mut(&second).expect("it").made_ms = made_ms;
            book.other_makes(&second);
            second
        };
        run.run_out(600_000);
        if is_moved {
            somebody_gives_the_path(&mut run, &folder, "source");
            run.run_out(120_000);
        }
        let (goes, stays) = if is_older {
            (&second, &first)
        } else {
            (&first, &second)
        };
        somebody_removes(&mut run, goes);
        run.run_out(180_000);
        let text = String::from_utf8_lossy(&run.drive.book().objects[stays].body).into_owned();
        let folder = if is_moved { "source" } else { "src" };
        let (here, there) = run.both_sides();
        if here != there || !here.contains(&(format!("{folder}/util.rs"), text)) {
            wrong +=
                &format!("\nolder {is_older}, moved {is_moved}: here {here:?}, there {there:?}");
        }
    }
    assert!(wrong.is_empty(), "{wrong}");
}

/// Each end of each shared name, at each moment.
#[test]
#[ignore = "a table of 288 runs"]
fn each_end_of_a_shared_name() {
    let names = [
        ("lib/b", "docs"),
        ("lib", "src"),
        ("lib/a", "lib/b"),
        ("src/main.rs", "src/util.rs"),
        ("lib/b", "notes.txt"),
        ("notes.txt", "lib/b"),
        ("lib/b/LICENSE", "lib/b"),
        ("lib/a", "lib/b/LICENSE"),
        ("theirs", "lib/b/LICENSE"),
        ("theirs", "notes.txt"),
        ("theirs", "lib/b"),
        ("src/util.rs", "lib/a"),
    ];
    let ends = [
        NameEnd::ItGetsAFreeName,
        NameEnd::TheOtherGetsAFreeName,
        NameEnd::ItIsRemoved,
        NameEnd::TheOtherIsRemoved,
    ];
    let of_a_name = |(from, to): (&'static str, &'static str)| {
        let mut wrong = String::new();
        let moments = [Moment::AtOnce, Moment::Later, Moment::WhileNoDaemonRuns];
        let ends = ends.iter().flat_map(|end| [(*end, true), (*end, false)]);
        let runs = ends.flat_map(|(end, older)| moments.map(|moment| (end, older, moment)));
        for (end, is_older, moment) in runs {
            let found = a_name_in_use_until((from, to, is_older, true), end, moment);
            let state = if found.is_empty() { "ok " } else { "RED" };
            eprintln!("{state} {from} gets {to}, older {is_older}, {moment:?}, {end:?}");
            wrong += &found;
        }
        wrong
    };
    let wrong: String = std::thread::scope(|all| {
        let runs = names.map(|name| all.spawn(move || of_a_name(name)));
        let ends = runs.into_iter().map(|run| run.join().expect("a run"));
        ends.collect()
    });
    assert!(wrong.is_empty(), "{wrong}");
}

/// Somebody puts the object `id` into the trash, with what it holds. Gives the texts of it.
fn somebody_removes(run: &mut Run, id: &str) -> BTreeSet<String> {
    run.tell(format!("Cloud removes {id}"));
    let mut book = run.drive.book();
    let mut texts = BTreeSet::new();
    for each in book.tree(id) {
        if !book.objects[&each].folder {
            texts.insert(String::from_utf8_lossy(&book.objects[&each].body).into_owned());
            book.other_takes(&each);
        }
    }
    book.objects.get_mut(id).expect("an object").trashed = true;
    let now = book.now_ms;
    book.gone_at.insert(id.to_string(), now);
    book.note_tree(id);
    texts
}

/// When somebody ends a shared name: right after it began, or when all the work for it is done, with
/// the daemon running or not.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Moment {
    AtOnce,
    Later,
    WhileNoDaemonRuns,
}

fn a_name_in_use_until(story: (&str, &str, bool, bool), end: NameEnd, moment: Moment) -> String {
    let (from, to, is_older, daemon_runs) = story;
    let mut wrong = String::new();
    let case = format!("\n{from} gets the name {to}, older {is_older}, running {daemon_runs}");
    let mut run = Run::in_sync();
    for new in [from, to].iter().filter(|name| name.starts_with('d')) {
        run.step(Who::Here, &write(&format!("{new}/new.txt"), "own h00001"));
    }
    run.run_for(5_000);
    if from == "theirs" {
        grow_old(&mut run);
        let mut book = run.drive.book();
        let folder = book.make(ROOT, from, true, Vec::new(), BTreeMap::new());
        let text = b"own c00003".to_vec();
        let file = book.make(&folder, "new.txt", false, text, BTreeMap::new());
        book.other_makes(&file);
    }
    if !to.starts_with('=') {
        let (older, other) = if is_older { (from, to) } else { (to, from) };
        the_older_of(&mut run, older, other);
    }
    if from != "theirs" {
        grow_old(&mut run);
    }
    let (here, _) = run.both_sides();
    let texts: BTreeSet<String> = here.into_iter().map(|(_, body)| body).collect();
    let moves = run.drive.book().at(from).expect("the object");
    let the_other = run.drive.book().at(to);
    assert!(
        to.starts_with('=') || the_other.is_some(),
        "{case}: the name is in use"
    );
    if !daemon_runs {
        run.drive.gate.set_open(true);
        run.device.stop();
    }
    somebody_gives_the_path(&mut run, &moves, to);
    if !daemon_runs {
        run.start();
    }
    if moment != Moment::AtOnce {
        wrong += &tagged(&case, texts_that_left(&mut run, &texts));
        if !asks_about_a_name(&run) {
            wrong += &format!("{case}: nobody asks about the name");
        }
    } else {
        run.run_for(20_000);
    }
    // A name after the shared one: then the folder with the shared name is compared first.
    let mut texts = texts;
    let the_one = match end {
        NameEnd::ItGetsAFreeName | NameEnd::ItIsRemoved => moves,
        NameEnd::TheOtherGetsAFreeName | NameEnd::TheOtherIsRemoved => {
            the_other.expect("the other one")
        }
    };
    if moment == Moment::WhileNoDaemonRuns {
        run.drive.gate.set_open(true);
        run.device.stop();
    }
    if matches!(end, NameEnd::ItIsRemoved | NameEnd::TheOtherIsRemoved) {
        let removed = somebody_removes(&mut run, &the_one);
        texts.retain(|text| !removed.contains(text));
    } else {
        somebody_gives_the_path(&mut run, &the_one, "zfree");
    }
    if moment == Moment::WhileNoDaemonRuns {
        run.start();
    }
    let case = format!("{case}, {moment:?}, {end:?}");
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
    let above = run.drive.book().at("lib").expect("the folder above");
    let file = an_older_file(&mut run, &above, "a");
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

/// Somebody brings a file into the cloud folder `above` that is a day older than all that is there.
fn an_older_file(run: &mut Run, above: &str, name: &str) -> String {
    let mut book = run.drive.book();
    let id = book.make(above, name, false, b"own c00001".to_vec(), BTreeMap::new());
    book.objects.get_mut(&id).expect("it").made_ms -= 86_400_000;
    book.other_makes(&id);
    id
}

/// While no daemon runs, somebody removes a folder, and an older file gets its name. The scan takes the
/// files of the folder away, and the user saves one before the look at it ends. No file has a mark, and
/// nothing leaves the folder any more. The user is asked, with no other scan, and the save stays.
#[test]
fn a_download_over_a_folder_with_a_late_save_asks_with_no_scan() {
    let mut run = Run::in_sync();
    let ids = ["lib", "lib/b", "lib/b/LICENSE"].map(|path| run.drive.book().at(path));
    let [above, folder, other] = ids.map(|id| id.expect("it is in the cloud"));
    grow_old(&mut run);
    run.drive.gate.set_open(true);
    run.device.stop();
    somebody_removes(&mut run, &folder);
    an_older_file(&mut run, &above, "b");
    run.start();
    let look = format!("GET files/{other}");
    for _ in 0..60 {
        run.passes(1_000, &|_, words| words.contains(&look));
    }
    assert!(!run.all_waiting(&look).is_empty(), "{:#?}", run.told);
    run.step(Who::Here, &write("lib/b/LICENSE", "own h00001"));
    run.run_for(600_000);
    let asked = the_question_about_the_folder(&run);
    assert!(asked.is_some(), "{:#?}", run.told);
    let (here, _) = run.both_sides();
    let save = ("lib/b/LICENSE".to_string(), "own h00001".to_string());
    assert!(here.contains(&save), "{here:?}");
}

/// The scan finds a file with the name of a folder here and asks the user, and only then the feed
/// tells of the file. The index does not know which cloud folder the folder is. The download ends
/// with the question: nothing takes the files away before the answer. With the answer it comes down.
#[test]
fn a_download_ends_when_the_user_is_asked_about_its_name() {
    let mut run = Run::in_sync();
    grow_old(&mut run);
    let (folder, now) = (run.device.local("lib"), run.now());
    let database = run.device.running().runtime.state_db_mut();
    (database.forget_synced_folder_id(&folder, now)).expect("the id goes");
    let file = an_older_file(&mut run, ROOT, "lib");
    run.asks_for_a_scan();
    for _ in 0..30 {
        run.passes(1_000, &|_, words| words.contains("GET changes"));
    }
    let kind = crate::type_mismatch::DECISION_KIND;
    let asked = |run: &Run| {
        let questions = open_questions(&run.device);
        questions
            .iter()
            .find(|one| one.kind == kind)
            .map(|one| one.id)
    };
    let question = asked(&run).expect("the question");
    run.run_for(60_000);
    run.told.lock().expect("lines").clear();
    run.run_for(600_000);
    let told = run.told.lock().expect("lines").clone();
    let looks = told.iter().filter(|line| line.contains(&file)).count();
    let waits = (run.device.runtime().state_db()).list_queue_intents(10);
    let waits = waits.expect("the queue");
    assert!(waits.is_empty() && looks == 0, "{looks}: {waits:#?}");

    let (now, takes) = (run.now(), crate::type_mismatch::OPTION_PREFER_CLOUD);
    let database = run.device.running().runtime.state_db_mut();
    (database.resolve_decision(question, takes, now)).expect("the answer");
    run.run_for(120_000);
    let (here, _) = run.both_sides();
    let came = ("lib".to_string(), "own c00001".to_string());
    assert!(here.contains(&came), "{here:?}");
}

/// The user saves both files of a folder. While the saves are on their way, one of the files takes
/// the name of the folder in the cloud, and the folder goes. Nothing takes the two files away here,
/// so the download of the file does not wait for that. The user is asked, and the save stays.
#[test]
fn a_download_over_a_folder_with_two_saves_is_a_question() {
    for held_ms in [250, 1_000, 5_000] {
        let mut run = Run::in_sync();
        the_older_of(&mut run, "lib/b/index.js", "lib/b");
        let [file, folder] = ["lib/b/index.js", "lib/b"].map(|path| run.drive.book().at(path));
        grow_old(&mut run);
        run.step(Who::Here, &write("lib/b/index.js", "own h00001"));
        run.step(Who::Here, &write("lib/b/LICENSE", "own h00002"));
        run.reaches("PATCH ", None, 250);
        somebody_gives_the_path(&mut run, &file.expect("the file"), "lib/b");
        somebody_removes(&mut run, &folder.expect("the folder"));
        for _ in 0..held_ms / 250 {
            run.passes(250, &|_, words| words.contains("PATCH "));
        }
        // The save of the neighbour finds no folder in the cloud, and work there waits for news of
        // it for some minutes.
        run.run_out(900_000);
        let queue = run.device.runtime().state_db().list_queue_intents(20);
        let waits = queue.expect("the queue").into_iter().filter(|one| {
            one.kind == PendingIntentKind::Download && one.path == run.device.local("lib/b")
        });
        assert_eq!(waits.count(), 0, "{held_ms}: {:#?}", run.told);
        let (here, there) = run.both_sides();
        let asked = !open_questions(&run.device).is_empty();
        assert!(here == there || asked, "{held_ms}: {here:?} {there:?}");
        let is_here = here.iter().any(|(_, body)| body == "own h00001");
        assert!(is_here, "{held_ms}: {here:?}");
    }
}

/// Somebody removes a file, an older file comes with the name of a folder above it, and the first file
/// comes back out of the trash in the same seconds. The user does nothing here. No removal is on its
/// way at the end, so the download of the file does not wait for one, and the user is asked.
#[test]
fn a_download_over_a_folder_whose_file_comes_back_is_a_question() {
    for (first_ms, second_ms) in [
        (0, 0),
        (0, 3_000),
        (3_000, 0),
        (3_000, 3_000),
        (8_000, 3_000),
    ] {
        let case = format!("{first_ms}, {second_ms}");
        let mut run = Run::in_sync();
        grow_old(&mut run);
        let file = run.drive.book().at("lib/a/LICENSE").expect("the file");
        somebody_removes(&mut run, &file);
        run.run_for(first_ms);
        an_older_file(&mut run, ROOT, "lib");
        run.run_for(second_ms);
        {
            let mut book = run.drive.book();
            book.objects.get_mut(&file).expect("it").trashed = false;
            book.gone_at.remove(&file);
            book.other_makes(&file);
            book.note(&file);
        }
        run.run_out(300_000);
        let queue = run.device.runtime().state_db().list_queue_intents(20);
        let waits = queue.expect("the queue").into_iter().filter(|one| {
            one.kind == PendingIntentKind::Download && one.path == run.device.local("lib")
        });
        assert_eq!(waits.count(), 0, "{case}: {:#?}", run.told);
        let (here, there) = run.both_sides();
        let asked = !open_questions(&run.device).is_empty();
        assert!(here == there || asked, "{case}: {here:?} {there:?}");
    }
}

fn asks_about_a_name(run: &Run) -> bool {
    use vapor_shared::constants::decision::{
        KIND_FOLDER_NAMES, KIND_FOLDER_TWINS, KIND_UNSYNCABLE_NAME,
    };
    open_questions(&run.device).iter().any(|one| {
        [KIND_FOLDER_NAMES, KIND_FOLDER_TWINS, KIND_UNSYNCABLE_NAME].contains(&one.kind.as_str())
    })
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

/// This device makes the folder `docs` with the files `here`. Another device made one of the same name a
/// moment before, with the files `there`, and Google Drive shows it when the files of this device are
/// in the later folder. The poll that finds the two waits until then. The other device writes one file
/// into the later folder too. Gives the run before the first write of the join, the first folder, and
/// the later one.
fn with_two_new_folders(here: &[(&str, &str)], there: &[(&str, &str)]) -> (Run, String, String) {
    let mut run = Run::in_sync();
    grow_old(&mut run);
    run.reaches("GET changes", None, 250);
    let poll = run.waiting("GET changes");
    for (path, text) in here {
        run.step(Who::Here, &write(path, text));
    }
    let are_up = (0..400).any(|_| {
        run.let_others_go(Some(poll), None);
        run.tick(250);
        let there = run.drive.book().files();
        here.iter()
            .all(|(path, _)| there.iter().any(|(up, _)| up == path))
    });
    assert!(are_up, "the files of this device: {:#?}", run.told);
    let (first, later) = {
        let mut book = run.drive.book();
        let later = book.at("docs").expect("the later folder");
        let before = book.objects[&later].made_ms - 500;
        let mut make = |above: &str, name: &str, text: Option<&str>| {
            let body = text.unwrap_or_default().as_bytes().to_vec();
            let id = book.make(above, name, text.is_none(), body, BTreeMap::new());
            book.objects.get_mut(&id).expect("it").made_ms = before;
            if text.is_some() {
                book.other_makes(&id);
            }
            id
        };
        let first = make(ROOT, "docs", None);
        let mut inner = None;
        for (path, text) in there {
            match path.strip_prefix("sub/") {
                None => _ = make(&first, path, Some(text)),
                Some(name) => {
                    let sub = inner
                        .get_or_insert_with(|| make(&first, "sub", None))
                        .clone();
                    make(&sub, name, Some(text));
                }
            }
        }
        let theirs = make(&later, "theirs.txt", Some("own c00002"));
        book.note(&theirs);
        (first, later)
    };
    run.let_go(poll, Fault::None);
    (run, first, later)
}

/// A join of two folders ([`with_two_new_folders`]) that waits before its first move. Gives the first
/// folder.
fn with_a_join_under_way() -> (Run, String) {
    let here = [("docs/a.txt", "own h00001"), ("docs/b.txt", "own h00002")];
    let (mut run, first, _) = with_two_new_folders(&here, &[("first.txt", "own c00001")]);
    run.reaches(&format!(" to {first}"), None, 250);
    (run, first)
}

/// How a write of a join ends in [`the_first_folder_goes_at_each_write`].
#[derive(Clone, Copy, PartialEq)]
enum JoinWrite {
    Answered,
    AnswerLost,
    Stopped,
}

/// Somebody removes the first of two folders of one name while Vapor joins them, before each write of
/// the join, and that write ends with `end`. The person removed that folder, and not what came into it
/// or gave way to it in that moment. The files of the later folder stand on both sides at the end: the
/// one of the other device, one that both sides have, and one in a folder that is joined by itself.
fn the_first_folder_goes_at_each_write(end: JoinWrite) {
    const WRITE: &str = "PATCH files/";
    let here = [
        ("docs/a.txt", "own h00001"),
        ("docs/same.txt", "own h00003"),
        ("docs/sub/b.txt", "own h00002"),
    ];
    let there = [
        ("first.txt", "own c00001"),
        ("same.txt", "own h00003"),
        ("sub/c.txt", "own c00003"),
    ];
    let mut wrong = String::new();
    let mut writes = 0;
    loop {
        let (mut run, first, _) = with_two_new_folders(&here, &there);
        for _ in 0..writes {
            run.reaches(WRITE, None, 250);
            let one = run.waiting(WRITE);
            run.let_go(one, Fault::None);
        }
        if !run.run_up_to(WRITE, None, 250) {
            break;
        }
        somebody_removes(&mut run, &first);
        let next = run.waiting(WRITE);
        let words = run.drive.gate.state().waiting[&next].label.clone();
        run.let_go(
            next,
            match end {
                JoinWrite::Answered => Fault::None,
                JoinWrite::AnswerLost | JoinWrite::Stopped => Fault::AnswerLost,
            },
        );
        if end == JoinWrite::Stopped {
            run.restart();
        }
        run.run_out(180_000);
        run.asks_for_a_scan();
        run.run_out(60_000);
        run.rest(&words);
        let (here, there) = run.both_sides();
        for text in ["own h00001", "own h00002", "own h00003", "own c00002"] {
            let has = |files: &Files| files.iter().any(|(_, body)| body == text);
            if !has(&here) || !has(&there) {
                wrong += &format!("\n{writes} writes, then {words}: {text}: {here:?} {there:?}");
                if wrong.len() < 20_000 {
                    wrong += &format!("\n{:#?}", run.told);
                }
            }
        }
        writes += 1;
    }
    assert!(wrong.is_empty(), "{wrong}");
    // The two notes, the two moves of `docs`, the one of `sub`, `same.txt`, and the two folders.
    assert_eq!(writes, 8, "the writes of the join");
}

#[test]
fn what_left_a_folder_in_a_join_comes_back_when_the_first_one_goes() {
    the_first_folder_goes_at_each_write(JoinWrite::Answered);
}

#[test]
fn what_left_a_folder_in_a_join_comes_back_after_a_lost_answer() {
    the_first_folder_goes_at_each_write(JoinWrite::AnswerLost);
}

#[test]
fn what_left_a_folder_in_a_join_comes_back_after_a_stop() {
    the_first_folder_goes_at_each_write(JoinWrite::Stopped);
}

/// What somebody did with a file that a join moved stays so. They put the file into the trash by
/// itself, or made a copy of it in another place, which carries the note of the join too, and then
/// removed the first folder. A first folder that only gets another name keeps what came into it.
#[test]
fn a_join_takes_back_only_what_went_with_the_first_folder() {
    for what in ["the trash", "a copy", "another name"] {
        let (mut run, first) = with_a_join_under_way();
        let label = format!(" to {first}");
        let one = run.waiting(&label);
        run.let_go(one, Fault::None);
        run.reaches(&label, None, 250);
        let moved = {
            let book = run.drive.book();
            let came_in = |one: &&Object| one.parent == first && one.name != "first.txt";
            let moved = book.objects.values().find(came_in);
            moved.expect("a file that the join moved").clone()
        };
        let mut copy = None;
        match what {
            "the trash" => _ = somebody_removes(&mut run, &moved.id),
            "a copy" => {
                let mut book = run.drive.book();
                let (text, notes) = (moved.body.clone(), moved.properties.clone());
                copy = Some(book.make(ROOT, "a copy.txt", false, text, notes));
                book.other_makes(copy.as_deref().expect("the copy"));
            }
            _ => somebody_gives_the_path(&mut run, &first, "old"),
        }
        if what != "another name" {
            somebody_removes(&mut run, &first);
        }
        run.run_out(180_000);
        run.asks_for_a_scan();
        run.run_out(60_000);
        run.rest(what);
        let (here, there) = run.both_sides();
        assert_eq!(here, there, "{what}");
        let name = moved.name.as_str();
        let has = |name: &str| there.iter().any(|(path, _)| path == name);
        let (back, kept) = (has(&format!("docs/{name}")), has(&format!("old/{name}")));
        match what {
            "the trash" => assert!(!back, "it came back out of the trash: {there:?}"),
            "a copy" => assert!(back && has("a copy.txt"), "{there:?}"),
            _ => assert!(kept && !back, "{there:?}"),
        }
        if let Some(copy) = copy {
            let book = run.drive.book();
            assert_eq!(book.objects[&copy].parent, ROOT, "the copy moved");
        }
    }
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

/// The user gives a folder another name, and removes or renames a file in it while Google Drive
/// still works on that move. They can also take the folder back in that time. What they did with
/// the file stands.
#[test]
#[cfg_attr(windows, ignore = "no number and no change time of a file there yet")]
fn what_the_user_does_in_a_folder_while_google_drive_moves_it_stands() {
    let mut wrong = String::new();
    for is_back in [false, true] {
        for renames in [false, true] {
            for (before_ms, after_ms) in [(0, 0), (1_000, 5_000)] {
                let case = format!("back {is_back}, renames {renames}, {before_ms}+{after_ms} ms");
                let mut run = Run::in_sync();
                let folder = run.drive.book().at("src").expect("the folder");
                let change = format!("PATCH files/{folder}");
                let gives = |from: &str, to: &str| Step::Rename(from.to_string(), to.to_string());
                run.step(Who::Here, &gives("src", "moved"));
                run.reaches(&change, None, 250);
                let held = run.waiting(&change);
                let goes_on = |run: &mut Run, ms: u64| {
                    let until = run.device.now_ms + ms;
                    while run.device.now_ms < until {
                        run.let_others_go(Some(held), None);
                        if !run.waits_for_a_worker(Some(held)) {
                            run.tick(250);
                        }
                    }
                };
                goes_on(&mut run, before_ms);
                let place = if is_back { "src" } else { "moved" };
                if is_back {
                    run.step(Who::Here, &gives("moved", "src"));
                }
                let (old, new) = (format!("{place}/util.rs"), format!("{place}/new.rs"));
                match renames {
                    true => run.step(Who::Here, &gives(&old, &new)),
                    false => run.step(Who::Here, &Step::Remove(old.clone())),
                }
                goes_on(&mut run, after_ms);
                run.let_go(held, Fault::None);
                run.run_for(60_000);
                run.rest(&case);
                let (here, there) = run.both_sides();
                let has = |files: &Files, name: &str| files.iter().any(|(path, _)| path == name);
                let of_the_folder =
                    |name: &str| ["moved", "src"].map(|folder| format!("{folder}/{name}"));
                let is_right = here == there
                    && !of_the_folder("util.rs").iter().any(|old| has(&here, old))
                    && has(&here, &new) == renames
                    && has(&here, &format!("{place}/main.rs"));
                if !is_right {
                    wrong += &format!("\n{case}: here {here:?}, in the cloud {there:?}");
                }
            }
        }
    }
    assert!(wrong.is_empty(), "{wrong}");
}

/// The first start of a profile. The logger of the tests ends the program at the first line
/// with an id of the Drive, and the id of the folder that the daemon adopts is one.
#[test]
fn a_daemon_that_adopts_its_folder_in_the_cloud_writes_no_id_to_the_log() {
    let run = Run::in_sync();
    run.drive.gate.set_open(true);
    let mut now_ms = run.device.now_ms;
    let temp = TempDir::new().expect("temp");
    let watch_root = temp.path().join("local");
    std::fs::create_dir(&watch_root).expect("local folder");
    let database = temp.path().join("state/vapor.sqlite");
    let clock = Arc::new(crate::clock::ManualClock::new(
        std::time::Instant::now(),
        timestamp_ms(now_ms),
    ));
    let mut runtime = DaemonRuntime::build_with_app(
        SyncScope {
            local_root: Some(watch_root),
            cloud_root: "/Vapor".to_string(),
            sync_mode: SyncMode::TwoWay,
        },
        EventPathFilterOptions::default(),
        DurableStateDb::open(&database).expect("open"),
        DaemonApp::new_with_clock(Box::new(run.drive.provider()), clock.clone()),
        Arc::new(StaticMetricsSampler::default()),
        clock.clone(),
        Startup::DaemonProfile {
            neighbour_mirror: None,
        },
    )
    .expect("runtime");
    for _ in 0..20 {
        clock.advance(Duration::from_secs(1));
        now_ms += 1_000;
        runtime
            .tick_with_inputs(timestamp_ms(now_ms), ThrottleInputs::default())
            .expect("a tick");
    }
    assert!(runtime.cloud_root_ready);
    drop(runtime);
    let side = crate::root_identity::RootSide::Cloud;
    let adopted = crate::root_identity::stored_identity(&database, side)
        .expect("a read")
        .expect("an identity");
    assert_eq!(adopted, ROOT);
    assert_eq!(
        vapor_shared::logging::given_out::find(&format!("identity={adopted}")),
        Some(adopted)
    );
}

/// The files of the cloud folder `from` go into the folder `to` of the same name, as the
/// other device moves them when its folder is the later one.
fn the_other_device_gives_way(book: &mut Book, from: &str, to: &str) {
    let of = |book: &Book, parent: &str| -> Vec<(String, String, bool)> {
        let children = book.children(parent).into_iter();
        let live = children.filter(|child| !child.trashed);
        live.map(|child| (child.id.clone(), child.name.clone(), child.folder))
            .collect()
    };
    for (id, name, is_folder) in of(book, from) {
        let there = (of(book, to).into_iter())
            .find(|(_, other, other_is_folder)| *other == name && is_folder && *other_is_folder);
        match there {
            Some((there, ..)) => the_other_device_gives_way(book, &id, &there),
            None => book.objects.get_mut(&id).expect("the child").parent = to.to_string(),
        }
        book.note_tree(&id);
    }
    book.objects.get_mut(from).expect("the folder").trashed = true;
    book.note_tree(from);
}

/// This device and another one make the same new folder, and the first files of both are
/// on their way. The folder that was made first stays, and the device of the later one
/// moves its files over. The other device comes in after each number of requests, so
/// before the first look of this one, between the look and the folder, and long after.
fn two_devices_make_one_new_folder(part: Part) {
    let made_by_vapor =
        || BTreeMap::from([("vaporMade".to_string(), "the-other-device".to_string())]);
    let (mut wrong, mut ours_stayed, mut theirs_stayed) = (String::new(), 0, 0);
    for order in (0..100).filter(|order| part.takes(*order, 31)) {
        let mut run = Run::in_sync_after(order as u64 + 1);
        let mut expected = run.both_sides().0;
        for file in 0..6 {
            let (path, body) = (
                format!("fresh/deep/own{file}.txt"),
                format!("own h{file:05}"),
            );
            run.step(Who::Here, &write(&path, &body));
            expected.push((path, body));
        }
        let pass = |run: &mut Run, mut requests: usize| {
            for _ in 0..4_000 {
                if requests == 0 {
                    return;
                }
                if run.grant(false) {
                    requests -= 1;
                } else if !run.waits_for_a_worker(None) {
                    run.tick(250);
                }
            }
        };
        pass(&mut run, order % 34);
        let (theirs, deep) = {
            let mut book = run.drive.book();
            let theirs = book.make(ROOT, "fresh", true, Vec::new(), made_by_vapor());
            let deep = book.make(&theirs, "deep", true, Vec::new(), made_by_vapor());
            book.note_tree(&theirs);
            (theirs, deep)
        };
        for (file, folder) in [&theirs, &deep, &theirs, &deep].into_iter().enumerate() {
            let (name, body) = (format!("their{file}.txt"), format!("own c{file:05}"));
            let mut book = run.drive.book();
            let id = book.make(
                folder,
                &name,
                false,
                body.clone().into_bytes(),
                BTreeMap::new(),
            );
            book.note(&id);
            drop(book);
            let above = if *folder == deep {
                "fresh/deep"
            } else {
                "fresh"
            };
            expected.push((format!("{above}/{name}"), body));
            pass(&mut run, order % 5);
        }
        let folders = |run: &Run| -> Vec<(u64, String)> {
            let book = run.drive.book();
            let all = book.children(ROOT).into_iter();
            let live = all.filter(|one| one.name == "fresh" && !one.trashed);
            live.map(|one| (one.made_ms, one.id.clone())).collect()
        };
        run.run_for(20_000);
        let mut both = folders(&run);
        both.sort();
        if let [(_, first), (_, later)] = &both[..]
            && *later == theirs
        {
            the_other_device_gives_way(&mut run.drive.book(), later, first);
        }
        run.run_for(300_000);
        run.rest("the merge");
        run.asks_for_a_scan();
        run.rest("the scan");
        expected.sort();
        let ((here, there), left) = (run.both_sides(), folders(&run));
        match &left[..] {
            [(_, id)] if *id == theirs => theirs_stayed += 1,
            [_] => ours_stayed += 1,
            _ => {}
        }
        if here != expected || there != expected || left.len() != 1 {
            wrong += &format!("\n{order}: {left:?}\nhere {here:?}\nthere {there:?}");
        }
    }
    assert!(wrong.is_empty(), "{wrong}");
    assert!(
        ours_stayed > 0 && theirs_stayed > 0,
        "{ours_stayed} {theirs_stayed}"
    );
}

#[test]
fn two_devices_that_make_one_new_folder_end_with_one_folder_and_every_file() {
    // With [`ORDERS`] the test runs each order, as the release gate does.
    two_devices_make_one_new_folder(match std::env::var(ORDERS) {
        Ok(_) => Part::All,
        Err(_) => Part::TierOne,
    });
}

/// The other device made its folder first, and the files of this device move there over
/// some polls. The user removes one that has not moved yet, after a file of the other
/// device came down: that look read the folder that stays, and not the one that the file
/// is in. The removal reaches the cloud all the same.
fn a_removal_while_two_folders_become_one(part: Part) {
    let (mut wrong, mut halfway) = (String::new(), 0);
    for moment in (0..48).filter(|moment| part.takes(*moment, 13)) {
        let mut run = Run::in_sync_after(moment as u64 + 1);
        let mut expected = run.both_sides().0;
        for file in 0..10 {
            let (path, body) = (format!("fresh/own{file}.txt"), format!("own h{file:05}"));
            run.step(Who::Here, &write(&path, &body));
            expected.push((path, body));
        }
        run.reaches("POST files name fresh", None, 250);
        let mark = BTreeMap::from([("vaporMade".to_string(), "the-other-device".to_string())]);
        let theirs = run.drive.book().make(ROOT, "fresh", true, Vec::new(), mark);
        run.drive.book().note_tree(&theirs);
        let own_files_in = |run: &Run, folder: &str| -> Vec<String> {
            let book = run.drive.book();
            let own = (book.children(folder).into_iter())
                .filter(|one| !one.trashed && one.name.starts_with("own"));
            own.map(|one| one.name.clone()).collect()
        };
        for _ in 0..4_000 {
            if !own_files_in(&run, &theirs).is_empty() {
                break;
            }
            if !run.grant(false) {
                run.tick(250);
            }
        }
        {
            let mut book = run.drive.book();
            let body = "own c00001".to_string();
            let content = body.clone().into_bytes();
            let id = book.make(&theirs, "theirs.txt", false, content, BTreeMap::new());
            book.note(&id);
            expected.push(("fresh/theirs.txt".to_string(), body));
        }
        for _ in 0..moment {
            if !run.grant(false) {
                run.tick(250);
            }
        }
        let moved = own_files_in(&run, &theirs);
        halfway += usize::from((1..10).contains(&moved.len()));
        let one_that_waits = (0..10).rev().map(|file| format!("own{file}.txt"));
        let removed = (one_that_waits.into_iter()).find(|name| !moved.contains(name));
        let removed = format!("fresh/{}", removed.unwrap_or("own9.txt".to_string()));
        run.step(Who::Here, &Step::Remove(removed.clone()));
        expected.retain(|(path, _)| *path != removed);
        run.run_for(300_000);
        run.rest("the merge");
        run.asks_for_a_scan();
        run.rest("the scan");
        expected.sort();
        let (here, there) = run.both_sides();
        if here != expected || there != expected {
            wrong += &format!("\n{moment}: {removed}\nhere {here:?}\nthere {there:?}");
        }
    }
    assert!(wrong.is_empty(), "{wrong}");
    let least = if part == Part::All { 3 } else { 1 };
    assert!(halfway >= least, "the merge was halfway {halfway} times");
}

/// Another device makes the same new folder a moment before this one. The own folder is on
/// its way for a file in a subfolder when the looks for two more files find the first one,
/// so these go into that one. The own folder is there before they are. Right after, and
/// before the two folders become one, the user acts on one of them. When they are one, the
/// user removes a file that was in each.
fn after_an_act_in_the_first_of_two_new_folders(act: &str) {
    /// Lets every request go on, but those in `held` and those with `label` in their words,
    /// until each other worker has ended. `false` when one runs for `limit` with no request:
    /// it can wait for a lock of a worker that is held.
    fn all_go_but(run: &mut Run, held: &BTreeSet<u64>, label: &str, limit: Duration) -> bool {
        let mut since = std::time::Instant::now();
        while since.elapsed() < limit {
            let at_work = run.waker.workers_at_work();
            let (stay, other) = {
                let state = run.drive.gate.state();
                let stays = |ticket: &u64, one: &Waiting| {
                    held.contains(ticket) || (!label.is_empty() && is_one_of(&one.label, label))
                };
                let mut others = state.waiting.iter().filter(|(at, one)| !stays(at, one));
                let other = others.next().map(|(at, one)| (*at, one.label.clone()));
                (state.waiting.len(), other)
            };
            match other {
                Some((ticket, words)) => {
                    run.tell(format!("    {words}"));
                    run.let_go(ticket, Fault::None);
                    since = std::time::Instant::now();
                }
                None if at_work <= stay => return true,
                None => std::thread::yield_now(),
            }
        }
        false
    }
    let slow_machine = Duration::from_secs(30);
    let mut run = Run::in_sync();
    let mut expected = BTreeMap::from_iter(run.both_sides().0);
    let mut save = |run: &mut Run, path: &str, body: &str| {
        run.step(Who::Here, &write(path, body));
        expected.insert(path.to_string(), body.to_string());
    };
    save(&mut run, "fresh/a/own0.txt", "own h00010");
    let make = "POST files name fresh";
    run.reaches(make, None, 250);
    let own = run.waiting(make);
    let mark = BTreeMap::from([("vaporMade".to_string(), "the-other-device".to_string())]);
    let theirs = run.drive.book().make(ROOT, "fresh", true, Vec::new(), mark);
    run.drive.book().note_tree(&theirs);
    save(&mut run, "fresh/own1.txt", "own h00011");
    save(&mut run, "fresh/own2.txt", "own h00012");
    let mut held = BTreeSet::from([own]);
    let uploads = "POST files name own1.txt|POST files name own2.txt";
    for _ in 0..40 {
        assert!(all_go_but(&mut run, &held, uploads, slow_machine));
        if run.all_waiting(uploads).len() == 2 {
            break;
        }
        run.tick(250);
    }
    assert_eq!(run.all_waiting(uploads).len(), 2, "{:?}", run.told);
    run.let_go(own, Fault::None);
    // The next look for the first file starts at the top and sees both folders. It is slow.
    let look = "GET files 'id-vapor' in parents and name = 'fresh'";
    held.clear();
    let too = format!("{uploads}|{look}");
    assert!(all_go_but(&mut run, &held, &too, slow_machine));
    assert!(all_go_but(&mut run, &held, look, slow_machine));
    let in_theirs: BTreeSet<String> = {
        let book = run.drive.book();
        let files = book.children(&theirs).into_iter();
        files.map(|file| file.name.clone()).collect()
    };
    let both = ["own1.txt", "own2.txt"].map(String::from);
    assert_eq!(in_theirs, BTreeSet::from(both), "{:?}", run.told);

    let path = "fresh/own1.txt".to_string();
    match act {
        "remove" => {
            run.step(Who::Here, &Step::Remove(path.clone()));
            expected.remove(&path);
        }
        "rename" => {
            let new = "fresh/new name.txt".to_string();
            run.step(Who::Here, &Step::Rename(path.clone(), new.clone()));
            let body = expected.remove(&path).expect("the file");
            expected.insert(new, body);
        }
        _ => {
            run.step(Who::Here, &write(&path, "own h00099"));
            expected.insert(path, "own h00099".to_string());
        }
    }
    let is_so = |run: &Run, expected: &BTreeMap<String, String>, when: &str| {
        let expected: Vec<_> = expected.clone().into_iter().collect();
        assert_eq!(
            run.both_sides(),
            (expected.clone(), expected),
            "{act}, {when}"
        );
    };
    // The work for the act can wait for the held look, so a moment is enough here. No
    // assertion rests on it.
    let a_moment = Duration::from_millis(50);
    for _ in 0..12 {
        if held.is_empty() {
            all_go_but(&mut run, &held, look, slow_machine);
            held = run.all_waiting(look).into_iter().take(1).collect();
        }
        all_go_but(&mut run, &held, "", a_moment);
        run.tick(250);
    }
    run.run_for(300_000);
    run.rest("the join");
    is_so(&run, &expected, "after the join");
    let left = {
        let book = run.drive.book();
        let all = book.children(ROOT).into_iter();
        all.filter(|one| one.name == "fresh" && !one.trashed)
            .count()
    };
    assert_eq!(left, 1, "the two folders are one: {:?}", run.told);

    for path in ["fresh/a/own0.txt", "fresh/own2.txt"] {
        run.step(Who::Here, &Step::Remove(path.to_string()));
        expected.remove(path);
    }
    run.run_for(60_000);
    run.rest("the removals after the join");
    is_so(&run, &expected, "after two more removals");
}

#[test]
fn a_removal_in_the_first_of_two_new_folders_stands() {
    after_an_act_in_the_first_of_two_new_folders("remove");
}

#[test]
fn a_new_name_in_the_first_of_two_new_folders_stands() {
    after_an_act_in_the_first_of_two_new_folders("rename");
}

#[test]
fn a_save_in_the_first_of_two_new_folders_stands() {
    after_an_act_in_the_first_of_two_new_folders("write");
}

#[test]
fn a_file_that_the_user_removes_while_two_folders_become_one_stays_removed() {
    a_removal_while_two_folders_become_one(match std::env::var(ORDERS) {
        Ok(_) => Part::All,
        Err(_) => Part::TierOne,
    });
}

/// Files went into two folders some seconds ago. Vapor is paused, another device moves
/// both folders, and the user makes new ones of the old names here. The files of the new
/// folders stay at their place, and the moved folders keep what they had. The feed tells
/// of the move some seconds after the pause, and the upload comes before that. In the
/// second case Vapor is not paused, and the feed is a minute late. The old file and the
/// new one have one size, so the removal of the old one waits for the upload and does not
/// look at the folder first.
fn a_new_folder_at_the_place_of_a_moved_one(part: Part) {
    let mut wrong = String::new();
    for is_paused in [true, false] {
        for seconds in (6..12u64).filter(|seconds| part.takes(*seconds as usize - 6, 5)) {
            let mut run = Run::in_sync();
            let kept = run.both_sides().0;
            let step = |run: &mut Run, who, path: &str, body: &str| {
                run.step(who, &write(path, body));
            };
            step(&mut run, Who::Here, "kept/stays.txt", "own h00001");
            step(&mut run, Who::Here, "new/a.txt", "own h00002");
            while !run.cloud_has("new/a.txt", "own h00002") {
                run.tick(250);
                run.grant(false);
            }
            // The first poll after a pause shows each object that it did not tell of yet
            // at its place of now. So the pause starts when the feed told of the folder.
            run.run_for(if is_paused { 15_000 } else { 1_000 });
            let pause = |run: &mut Run, state| {
                let app = &mut run.device.running().runtime.app;
                app.set_run_state(state, "the test");
            };
            if is_paused {
                pause(&mut run, RunState::Paused);
            }
            run.run_for(seconds * 1_000);
            let told_before = run.drive.book().log.len();
            let away = Step::Rename("new".to_string(), "kept/new".to_string());
            run.step(Who::Cloud, &away);
            let told_at = run.device.now_ms + if is_paused { 20_000 } else { 60_000 };
            for (at, _) in &mut run.drive.book().log[told_before..] {
                *at = told_at;
            }
            run.step(Who::Here, &Step::Remove("new".to_string()));
            step(&mut run, Who::Here, "new/later.txt", "own h00003");
            if is_paused {
                pause(&mut run, RunState::Running);
            }
            let case = format!("paused {is_paused}, {seconds} s");
            run.run_for(90_000);
            run.rest(&case);
            let mut expected = kept;
            for (path, body) in [
                ("kept/new/a.txt", "own h00002"),
                ("kept/stays.txt", "own h00001"),
                ("new/later.txt", "own h00003"),
            ] {
                expected.push((path.to_string(), body.to_string()));
            }
            expected.sort();
            let (here, there) = run.both_sides();
            if here != expected || there != expected {
                let is_new = |(path, _): &&(String, String)| path.contains("new/");
                let new_here: Vec<_> = here.iter().filter(is_new).collect();
                let new_there: Vec<_> = there.iter().filter(is_new).collect();
                wrong += &format!("\n{case}: here {new_here:?}, there {new_there:?}");
            }
        }
    }
    assert!(wrong.is_empty(), "{wrong}");
}

#[test]
fn a_new_folder_at_the_place_of_a_moved_one_keeps_its_files() {
    a_new_folder_at_the_place_of_a_moved_one(match std::env::var(ORDERS) {
        Ok(_) => Part::All,
        Err(_) => Part::TierOne,
    });
}

/// The upload of one file hangs before it says anything about its folder. The other
/// files of the folder wait some seconds for it, the status says why, and then they go.
#[test]
fn a_request_that_hangs_holds_the_files_of_its_folder_for_some_seconds_only() {
    let mut run = Run::in_sync();
    run.step(Who::Here, &write("docs/first.txt", "own h00001"));
    run.rest("the first file is up");
    run.run_for(60_000);
    let mut expected = run.both_sides().0;
    expected.retain(|(path, _)| path != "docs/first.txt");
    expected.push(("docs/first.txt".to_string(), "own h00002".to_string()));
    run.step(Who::Here, &write("docs/first.txt", "own h00002"));
    let others: Vec<_> = (3..9)
        .map(|file| (format!("docs/g{file}.txt"), format!("own h0000{file}")))
        .collect();
    for (path, body) in &others {
        run.step(Who::Here, &write(path, body));
    }
    let uploads = |run: &Run| {
        let active = run.device.runtime().staged_executor.active_stages();
        let is_up = |one: &&crate::executor::ActiveStageDiagnostic| {
            one.3 == crate::executor::ExecutionStage::Upload
        };
        active.iter().filter(is_up).count()
    };
    // The plans of the others wait, so the first one looks for the folder. The look of
    // its own plan can confirm the folder, and that is over when the upload begins.
    while uploads(&run) == 0 {
        run.let_all_go_but("name = 'g");
        run.tick(6_000);
    }
    let its_object = run.drive.book().at("docs/first.txt").expect("its object");
    let its_look = run.all_waiting(&format!("GET files/{its_object}"));
    let hangs = its_look.into_iter().next();
    assert!(hangs.is_some(), "{:?}", run.told);
    let mut is_told = false;
    for _ in 0..60 {
        run.let_others_go(hangs, None);
        run.tick(250);
        let now = run.now();
        let items = run.device.runtime().work_items("", 100, now);
        is_told |= items
            .iter()
            .any(|item| item.reason.contains("looks for the cloud folder"));
    }
    for (path, body) in &others {
        assert!(run.cloud_has(path, body), "{path}: {:?}", run.told);
    }
    assert!(is_told, "the status never named the wait: {:?}", run.told);
    expected.extend(others);
    run.rest("the request ends");
    expected.sort();
    assert_eq!(run.both_sides(), (expected.clone(), expected));
}

/// The request that makes a folder hangs, with a user at the device. Two uploads wait
/// for its end with a lane, the others of the folder with none, and the files of
/// another folder go up.
#[test]
fn a_folder_whose_create_hangs_leaves_lanes_for_the_others() {
    let mut run = Run::in_sync();
    run.step(Who::Here, &write("known/first.txt", "own h00001"));
    run.rest("the first file is up");
    run.device.host.user_active = true;
    let files = |folder: &str, from: usize| -> Vec<(String, String)> {
        let name = |file| (format!("{folder}/f{file}.txt"), format!("own h{file:05}"));
        (from..from + 10).map(name).collect()
    };
    let (new, known) = (files("hangs", 10), files("known", 20));
    let mut expected = run.both_sides().0;
    for (path, body) in &new {
        run.step(Who::Here, &write(path, body));
    }
    let mut hangs = None;
    for _ in 0..60 {
        if run.let_others_go(None, Some("POST files name hangs")) {
            hangs = run.all_waiting("POST files name hangs").into_iter().next();
            break;
        }
        run.tick(250);
    }
    assert!(hangs.is_some(), "{:?}", run.told);
    let wait = |run: &mut Run, seconds: usize| {
        for _ in 0..seconds {
            run.let_others_go(hangs, None);
            run.tick(1_000);
        }
    };
    wait(&mut run, 40);
    for (path, body) in &known {
        run.step(Who::Here, &write(path, body));
    }
    wait(&mut run, 30);
    for (path, body) in &known {
        assert!(run.cloud_has(path, body), "{path}: {:?}", run.told);
    }
    expected.extend(new);
    expected.extend(known);
    run.rest("the request ends");
    expected.sort();
    assert_eq!(run.both_sides(), (expected.clone(), expected));
}

/// Files in many new folders: some branches, each with some folders, each with files.
/// The name of a folder is there one time only.
fn a_new_tree(
    run: &mut Run,
    branches: usize,
    folders: usize,
    files: usize,
) -> Vec<(String, String)> {
    let mut made = Vec::new();
    for branch in 0..branches {
        for folder in 0..folders {
            for file in 0..files {
                let path = format!("tree/b{branch}/b{branch}n{folder}/f{file}.txt");
                let body = format!("own t{branch}{folder}{file:03}");
                run.step(Who::Here, &write(&path, &body));
                made.push((path, body));
            }
        }
    }
    made
}

/// The requests that make a folder of [`a_new_tree`] and that wait now, by its name.
fn folders_on_their_way(run: &Run) -> Vec<String> {
    let state = run.drive.gate.state();
    let names = (state.waiting.values()).filter_map(|one| {
        let (_, name) = one.label.split_once("POST files name ")?;
        (!name.contains('.')).then(|| name.to_string())
    });
    names.collect()
}

/// The paths at which the cloud has more than one live folder.
fn folders_of_one_name(run: &Run) -> Vec<String> {
    let book = run.drive.book();
    let live = (book.objects.values()).filter(|one| one.folder && !one.trashed);
    let mut paths: Vec<String> = live.filter_map(|one| book.path_of(&one.id)).collect();
    paths.sort();
    let mut twice = paths.clone();
    twice.dedup();
    for path in twice {
        let at = paths
            .iter()
            .position(|one| *one == path)
            .expect("it is there");
        paths.remove(at);
    }
    paths
}

/// Each folder is made one time, the ones next to each other at one time, and one inside
/// another when that one is there. The upload that makes a folder has a lane, and the
/// other files of the folder leave theirs to the files of other folders. With a user at
/// the device six lanes are open and 24 files are planned at one time. Those are four
/// folders here, with six files each: one after the other they would fill every lane.
#[test]
fn new_folders_are_made_next_to_each_other_and_each_one_time() {
    let all: &[&str] = &["b0", "b1", "b2"];
    for (user_active, first, at_one_time) in [(false, all, 12), (true, &all[..1], 4)] {
        let mut run = Run::in_sync();
        run.device.host.user_active = user_active;
        let mut expected = run.both_sides().0;
        expected.extend(a_new_tree(&mut run, 3, 4, 6));
        let folders_that_wait = |run: &mut Run| {
            for _ in 0..60 {
                run.tick(250);
                run.let_all_go_but("POST files name b");
            }
            let mut names = folders_on_their_way(run);
            names.sort();
            names
        };
        let branches = folders_that_wait(&mut run);
        assert_eq!(branches, first, "{user_active}");
        for ticket in run.all_waiting("POST files name b") {
            run.let_go(ticket, Fault::None);
        }
        let folders = folders_that_wait(&mut run);
        assert_eq!(folders.len(), at_one_time, "{user_active}: {folders:?}");
        run.rest("the tree is up");
        expected.sort();
        assert_eq!(
            run.both_sides(),
            (expected.clone(), expected),
            "{user_active}"
        );
        // A second request would have made a second object.
        let book = run.drive.book();
        let of_the_tree = book.objects.values().filter(|one| one.folder);
        let mut names: Vec<&String> = of_the_tree.map(|one| &one.name).collect();
        let count = names.len();
        names.sort();
        names.dedup();
        assert_eq!(names.len(), count, "{names:?}");
    }
}

/// Requests with no answer, requests that Google Drive does later, and a stop with
/// several folders on their way. In the end each folder is there one time.
fn new_folders_with_lost_answers_and_stops(part: Part) {
    let (mut wrong, mut most_at_a_stop) = (String::new(), 0);
    for order in (0..120).filter(|order| part.takes(*order, 29)) {
        let mut run = Run::in_sync_after(order as u64 + 1);
        let mut expected = run.both_sides().0;
        expected.extend(a_new_tree(&mut run, 3, 3, 2));
        run.faults = true;
        run.one_write_in = Some(4);
        run.unanswered.push(Fault::NotMade);
        let stop_after = (order % 5 != 0).then_some(4 + order % 41);
        for granted in 0..160 {
            if Some(granted) == stop_after {
                // Every second stop comes when each folder that can be made is on its way.
                for _ in 0..if order % 2 == 0 { 40 } else { 0 } {
                    run.tick(250);
                    run.let_all_go_but("POST files name b");
                }
                most_at_a_stop = most_at_a_stop.max(folders_on_their_way(&run).len());
                // A tick stores the record of each request that is out. One that is not
                // stored yet cannot help after a crash.
                run.tick(250);
                run.is_killed_and_starts();
            }
            if !run.grant(true) {
                run.tick(250);
            }
        }
        run.faults = false;
        run.rest("the tree is up");
        run.run_for(300_000);
        run.asks_for_a_scan();
        run.rest("the scan");
        expected.sort();
        let (here, there) = run.both_sides();
        let twice = folders_of_one_name(&run);
        if here != expected || there != expected || !twice.is_empty() {
            wrong += &format!("\n{order}: twice {twice:?}\nhere {here:?}\nthere {there:?}");
        }
    }
    assert!(wrong.is_empty(), "{wrong}");
    assert!(
        most_at_a_stop > 2,
        "at most {most_at_a_stop} folders on their way at a stop"
    );
}

#[test]
fn new_folders_are_there_one_time_after_lost_answers_and_stops() {
    new_folders_with_lost_answers_and_stops(match std::env::var(ORDERS) {
        Ok(_) => Part::All,
        Err(_) => Part::TierOne,
    });
}

/// Google Drive refuses one folder again and again. Its files wait as after any failure,
/// and the files of the other folders go up meanwhile.
#[test]
fn a_folder_that_is_refused_again_and_again_holds_no_other_file() {
    for refusal in [Fault::NotMade, Fault::Busy] {
        let mut run = Run::in_sync();
        let mut expected = run.both_sides().0;
        for file in 0..60 {
            let (path, body) = (format!("refused/f{file}.txt"), format!("own r{file:05}"));
            run.step(Who::Here, &write(&path, &body));
            expected.push((path, body));
        }
        let others = a_new_tree(&mut run, 2, 4, 3);
        expected.extend(others.clone());
        let (mut refused, mut ticks) = (0, 0);
        while !others.iter().all(|(path, body)| run.cloud_has(path, body)) {
            ticks += 1;
            assert!(ticks < 400, "{refusal:?}: the others stand still");
            run.tick(1_000);
            while let Some((ticket, is_the_one)) = {
                let state = run.drive.gate.state();
                let next = state.waiting.iter().next();
                next.map(|(ticket, one)| (*ticket, one.label.ends_with("POST files name refused")))
            } {
                refused += usize::from(is_the_one);
                run.let_go(ticket, if is_the_one { refusal } else { Fault::None });
            }
        }
        assert!(refused >= 2, "{refusal:?}: refused {refused} times");
        // Each file asks one time, and then it waits longer from time to time.
        assert!(refused <= ticks + 60, "{refused} requests in {ticks} s");
        // Google Drive takes it from now on.
        run.rest("the folder is there");
        expected.sort();
        assert_eq!(
            run.both_sides(),
            (expected.clone(), expected),
            "{refusal:?}"
        );
        assert_eq!(folders_of_one_name(&run), Vec::<String>::new());
    }
}

/// Many small files in deep folders. Each one costs the planner a list for its name, the
/// upload another one, and a share of the one that looks after its folders. The way to
/// the folder costs nothing more, however deep it is.
#[test]
fn small_files_in_deep_folders_cost_few_lists() {
    let mut run = Run::in_sync();
    let mut lists_for = |batch: usize, files: usize| {
        run.told.lock().expect("lines").clear();
        for file in 0..files {
            let path = format!("deep/a/b/c/d/e{}/f{batch}-{file}.txt", file % 6);
            run.step(Who::Here, &write(&path, &format!("own h{batch}{file:04}")));
        }
        // No long rest: the next files come while the folders are known.
        while run
            .device
            .runtime()
            .state_db()
            .queue_depth()
            .expect("depth")
            > 0
            || !run
                .device
                .runtime()
                .staged_executor
                .active_stages()
                .is_empty()
        {
            run.tick(250);
            while run.grant(false) {}
        }
        let told = run.told.lock().expect("lines");
        let lists = |line: &&String| line.trim_start().starts_with("GET files ");
        told.iter().filter(lists).count()
    };
    let new = lists_for(1, 48);
    assert!(new <= 4 * 48, "{new} lists for 48 files in new folders");
    // One file in each folder, and the others right after it.
    lists_for(2, 6);
    let known = lists_for(3, 48);
    assert!(
        known <= 3 * 48,
        "{known} lists for 48 files in known folders"
    );
}

/// Another device removes a folder while a file of it comes down here. The other files of
/// the folder leave this device at once. The folder and the file that came down leave it
/// after the end of the download. The feed can tell of the folder alone.
#[test]
fn a_folder_that_left_the_cloud_during_a_download_leaves_this_device_too() {
    let mut wrong = Vec::new();
    for (sync_mode, tells_of_the_folder_alone) in [
        (SyncMode::TwoWay, true),
        (SyncMode::TwoWay, false),
        (SyncMode::PullOnly, true),
        (SyncMode::PullOnly, false),
    ] {
        let case = format!("{sync_mode:?}, the folder alone: {tells_of_the_folder_alone}");
        let mut run = Run::in_sync();
        if sync_mode != SyncMode::TwoWay {
            run.quits();
            run.drive.gate.set_open(true);
            run.device.stop();
            run.device.sync_mode = sync_mode;
            run.start();
            run.rest("the mirror");
        }
        run.step(Who::Cloud, &write("trip/photo.jpg", "own h00010"));
        run.run_for(60_000);
        run.rest("the photo");
        run.step(Who::Cloud, &write("trip/film.mov", "own h00011"));
        run.drive.gate.set_open(false);
        run.reaches("for its content", None, 250);
        let download = run.waiting("for its content");
        {
            let mut book = run.drive.book();
            let folder = book.at("trip").expect("the folder");
            book.objects.get_mut(&folder).expect("an object").trashed = true;
            let now = book.now_ms;
            book.gone_at.insert(folder.clone(), now);
            match tells_of_the_folder_alone {
                true => book.note(&folder),
                false => book.note_tree(&folder),
            }
        }
        for _ in 0..120 {
            run.passes(250, &|ticket, _| ticket == download);
        }
        if run.device.local("trip/photo.jpg").exists() {
            wrong.push(format!("{case}: the photo waits for the film"));
        }
        if sync_mode == SyncMode::TwoWay && !run.device.local("trip").exists() {
            wrong.push(format!(
                "{case}: the folder left before the end, which proves nothing"
            ));
        }
        run.let_go(download, Fault::None);
        run.run_for(300_000);
        run.rest("the removal");
        if run.device.local("trip").exists() {
            let is_here = files_under(&run.device.local("trip"));
            wrong.push(format!("{case}: the folder is still here with {is_here:?}"));
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}
