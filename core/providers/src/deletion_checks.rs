//! The checks of compared deletions whose comparison did not end.
//!
//! A deletion that the engine compared takes its object out of the
//! name first, and then compares what left with what the engine saw:
//! an object that is not the one compared goes back. When that end is
//! lost (a request whose answer did not come, a put-back that failed,
//! a stop of the daemon in between), the object stays in the trash of
//! the provider, where no listing shows it to any device. So each such
//! deletion leaves a record with the daemon
//! ([`crate::Provider::take_follow_up_changes`]), and a changes poll
//! ends the comparison of each record that is left.
//!
//! A cloud can carry out a request after its answer was lost. So a
//! look that finds the object still at its place ends nothing: the
//! check waits with no look until the feed names the object
//! ([`look_again_at`]), and [`LANDS_WITHIN`] at most.
//!
//! Every record ends: when its comparison is done, when its object is
//! gone for good, after [`ATTEMPTS`] tries that failed for another
//! reason than a cloud that cannot be reached, and at [`MAX_AGE`].

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, SystemTime};

use serde::Serialize;
use serde::de::DeserializeOwned;

use crate::{FollowUpChange, ProviderError, logging};

/// How many checks one provider holds open. A compared deletion that
/// needs one more is refused before it takes anything out, and the
/// engine tries it again later.
const OPEN_MAX: usize = 4096;
/// The most checks that one changes poll works on. The poll is the
/// feed, and it must stay quick.
pub(crate) const PER_POLL: usize = 8;
/// The tries of one check that may fail for another reason than a
/// cloud that cannot be reached.
const ATTEMPTS: u32 = 20;
/// How long a check stays worth making. Google Drive removes what is
/// in its trash after 30 days. A check that can never be made ends
/// here too: a sign-in that never comes back spends no tries.
const MAX_AGE: Duration = Duration::from_secs(30 * 24 * 60 * 60);
/// How long the cloud can still carry out a request whose answer was
/// lost. The engine counts with the same time.
const LANDS_WITHIN: Duration =
    Duration::from_millis(vapor_shared::constants::state::REQUEST_LANDS_WITHIN_MILLIS);
/// A request with no answer that took longer than this gets the time of its end: the
/// device slept before it went out. A shorter one keeps its time, which costs some
/// minutes of its day, and no second record.
const TOOK_LONG: Duration = Duration::from_secs(5 * 60);
/// The first and the longest time without a look after work that failed: a cloud can
/// refuse the requests of an account for a minute, or fail for hours.
pub(crate) const FIRST_REST: Duration = Duration::from_secs(5);
const LONGEST_REST: Duration = Duration::from_secs(60 * 60);

/// What a provider stores for one compared deletion.
pub(crate) trait DeletionRecord: Clone + Serialize + DeserializeOwned {
    /// The object that the deletion takes out, when a later deletion
    /// can take out the same one. One such object has one open check:
    /// a new deletion of it ends the check of the one before, and
    /// waits while a poll works on it.
    fn object(&self) -> Option<&str>;
    /// The sync path, for the log.
    fn path(&self) -> &str;
    /// When the deletion started, in milliseconds since the Unix epoch. For one with no
    /// answer it can be the end of its request, or the start after a stop.
    fn noted_at_ms(&self) -> u64;
    /// How many deletions of the object before this one got no answer: the cloud
    /// can still carry out the request of each of them. The record holds the count,
    /// so a stop keeps it.
    fn earlier(&self) -> u32 {
        0
    }
    fn set_earlier(&mut self, _earlier: u32) {}
    /// Whether both records are of one deletion.
    fn is_of_the_deletion_of(&self, _other: &Self) -> bool {
        false
    }
    fn set_noted_at_ms(&mut self, _noted_at_ms: u64) {}
    /// Logs that the check ends with its object maybe still in the trash of the
    /// cloud, and `why` it ends.
    fn log_the_end(&self, why: &str) {
        log_left_in_the_trash(self.path(), why);
    }
}

#[derive(Debug)]
struct Open<R> {
    record: R,
    attempts: u32,
    /// A deletion or a poll works on the object at this moment.
    busy: bool,
    /// The last look found the object at its place, so the request can
    /// still land. No look is made until the feed names the object.
    waits: bool,
    /// A look came due while something worked on the object, or right before that. The
    /// feed shows a change one time, so the look is made when the work is over.
    named: bool,
    /// Since when, and for how long, no look is made ([`rest_after_a_failure`]).
    rests: Option<(u64, Duration)>,
}

impl<R> Open<R> {
    /// The work is over, and no look is due until the feed names the object. When it did
    /// that during the work, one is due now.
    fn rests_until_named(&mut self) {
        self.busy = false;
        self.waits = !std::mem::take(&mut self.named);
    }
}

/// What a look at the object of a check found.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Look<R> {
    /// The comparison ended, or it has nothing to compare any more.
    Ended,
    /// The request of a deletion took out what nobody compared, and the comparison
    /// put that back. The request of an earlier deletion can still land.
    CameBack,
    /// The object is not in the trash by a request. The request of the
    /// deletion did not land, or it lands later.
    CanStillLand,
    /// The same, and the check goes on with this record.
    GoesOnAs(R),
    /// The object is not where it belongs, and the caller acts on that after the look.
    /// Until then the record stays, however old it is: the work can fail, and the daemon
    /// can stop.
    HasWork,
}

/// The open checks of one provider, and what the daemon has not been
/// told about them yet. One lock holds both, so a record is reported
/// as started before it can be reported as finished.
#[derive(Debug)]
pub(crate) struct DeletionChecks<R> {
    changes: Vec<FollowUpChange>,
    /// By the text of the record, which is the key of its entry with
    /// the daemon.
    open: BTreeMap<String, Open<R>>,
    /// The last check that a poll worked on. The next poll starts
    /// after it, so a check that keeps failing does not keep the
    /// others waiting.
    turn: Option<String>,
}

impl<R> Default for DeletionChecks<R> {
    fn default() -> Self {
        Self {
            changes: Vec::new(),
            open: BTreeMap::new(),
            turn: None,
        }
    }
}

/// The shared handle of a provider's checks.
pub(crate) type SharedChecks<R> = Arc<Mutex<DeletionChecks<R>>>;

pub(crate) fn lock<R>(checks: &SharedChecks<R>) -> MutexGuard<'_, DeletionChecks<R>> {
    checks
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// The text of `record`, as the daemon stores it.
pub(crate) fn text_of<R: Serialize>(record: &R) -> String {
    serde_json::to_string(record).expect("a record serializes")
}

/// Whether `error` says that the cloud cannot be reached or cannot
/// take the request now. Such a failure spends no try.
pub(crate) fn waits_for_the_cloud(error: &ProviderError) -> bool {
    matches!(
        error.kind,
        vapor_shared::ProviderErrorKind::Transient
            | vapor_shared::ProviderErrorKind::RateLimited { .. }
            | vapor_shared::ProviderErrorKind::Authentication
            | vapor_shared::ProviderErrorKind::StoreUnavailable
            | vapor_shared::ProviderErrorKind::CloudRootUnavailable
            | vapor_shared::ProviderErrorKind::StorageFull
    )
}

pub(crate) fn millis_of(at: SystemTime) -> u64 {
    at.duration_since(SystemTime::UNIX_EPOCH)
        .map(|since| u64::try_from(since.as_millis()).unwrap_or(u64::MAX))
        .unwrap_or_default()
}

fn is_out_of_date(noted_at_ms: u64, now: SystemTime) -> bool {
    is_older_than(MAX_AGE, noted_at_ms, now)
}

fn is_older_than(age: Duration, noted_at_ms: u64, now: SystemTime) -> bool {
    let Some(since) = SystemTime::UNIX_EPOCH.checked_add(Duration::from_millis(noted_at_ms)) else {
        return true;
    };
    let apart = match now.duration_since(since) {
        Ok(age) => age,
        Err(ahead) => ahead.duration(),
    };
    apart > age
}

impl<R: DeletionRecord> DeletionChecks<R> {
    pub(crate) fn take_changes(&mut self) -> Vec<FollowUpChange> {
        std::mem::take(&mut self.changes)
    }

    /// Whether no more check can open.
    pub(crate) fn is_full(&self) -> bool {
        self.open.len() >= OPEN_MAX
    }

    /// The records of the checks that are open.
    pub(crate) fn records(&self) -> impl Iterator<Item = &R> {
        self.open.values().map(|open| &open.record)
    }

    /// Takes back a record that an earlier run left. `Err` with the
    /// text when it is none of this provider, too old, or older than
    /// another record of its object.
    pub(crate) fn resume(&mut self, text: String) -> Result<(), String> {
        let Ok(record) = serde_json::from_str::<R>(&text) else {
            return Err(text);
        };
        if is_out_of_date(record.noted_at_ms(), crate::time::wall()) {
            log_out_of_date(&record);
            return Err(text);
        }
        if self.open.contains_key(&text) {
            return Ok(());
        }
        // The daemon stores a record that replaces another one and
        // removes the one before in two writes, and a stop can come
        // between them. The newer deletion found the object under its
        // name, and its record counts the request of the older one. The
        // comparison of the older one would put back what the newer one
        // removed.
        if let Some(object) = record.object() {
            let same: Vec<(String, u64)> = self
                .open
                .iter()
                .filter(|(_, open)| open.record.object() == Some(object))
                .map(|(key, open)| (key.clone(), open.record.noted_at_ms()))
                .collect();
            if same
                .iter()
                .any(|(_, noted_at_ms)| *noted_at_ms >= record.noted_at_ms())
            {
                return Err(text);
            }
            for (key, _) in same {
                self.end(&key);
            }
        }
        // The text is kept as it came: the daemon finds its entry by
        // it.
        self.open.entry(text).or_insert(Open {
            record,
            attempts: 0,
            busy: false,
            waits: false,
            named: false,
            rests: None,
        });
        Ok(())
    }

    fn end(&mut self, key: &str) {
        if self.open.remove(key).is_some() {
            self.changes.push(FollowUpChange::Finished(key.to_string()));
        }
    }

    /// One request of the record `key` is done, and the object is in the cloud.
    /// The record ends, or it waits for the request of an earlier deletion.
    fn one_is_done(&mut self, key: &str) {
        let Some(mut open) = self.open.remove(key) else {
            return;
        };
        if let Some(earlier) = open.record.earlier().checked_sub(1) {
            open.record.set_earlier(earlier);
            open.rests_until_named();
            let left = text_of(&open.record);
            self.changes.push(FollowUpChange::Started(left.clone()));
            self.open.insert(left, open);
        }
        self.changes.push(FollowUpChange::Finished(key.to_string()));
    }

    /// The check `key` waits on, as `record` from now on. The new record is told first,
    /// so a stop between the two finds one.
    fn goes_on_as(&mut self, key: &str, record: R) {
        let Some(mut open) = self.open.remove(key) else {
            return;
        };
        let new_key = text_of(&record);
        open.record = record;
        open.rests_until_named();
        if new_key != key {
            self.changes.push(FollowUpChange::Started(new_key.clone()));
            self.changes.push(FollowUpChange::Finished(key.to_string()));
        }
        self.open.insert(new_key, open);
    }

    fn release(&mut self, key: &str) {
        if let Some(open) = self.open.get_mut(key) {
            open.busy = false;
        }
    }
}

/// The check of one deletion while the deletion runs. It ends with
/// [`OpenCheck::done`]; dropped without it, the record stays for a
/// changes poll.
pub(crate) struct OpenCheck<R: DeletionRecord> {
    checks: SharedChecks<R>,
    key: String,
    record: R,
}

impl<R: DeletionRecord> OpenCheck<R> {
    /// Opens the check of a deletion that is about to take its object
    /// out. Refused while a poll works on the object, and when
    /// [`OPEN_MAX`] checks are open: the deletion then takes nothing
    /// out, and the engine tries it again later.
    pub(crate) fn begin(checks: &SharedChecks<R>, mut record: R) -> Result<Self, ProviderError> {
        let mut key = text_of(&record);
        let mut state = lock(checks);
        // The open checks of the object, and one of the same record.
        let before: Vec<(String, bool, u32)> = state
            .open
            .iter()
            .filter(|(open_key, open)| {
                **open_key == key
                    || record
                        .object()
                        .is_some_and(|object| open.record.object() == Some(object))
            })
            .map(|(open_key, open)| {
                // The one of this deletion itself is no earlier one.
                let is_another = !open.record.is_of_the_deletion_of(&record);
                let counted = open.record.earlier() + u32::from(is_another);
                (open_key.clone(), open.busy, counted)
            })
            .collect();
        if before.iter().any(|(_, busy, _)| *busy) {
            return Err(ProviderError::transient(
                "the check of an earlier request for this object runs; the new one waits",
            ));
        }
        if before.is_empty() && state.is_full() {
            return Err(ProviderError::transient(
                "too many requests wait for the end of their check; the new one waits",
            ));
        }
        // The deletion found the object under its name, so it is out
        // of the trash: this check takes the place of the one of a
        // deletion before, and counts its request. The new record is told
        // first, so a stop between the two finds a record of the object. A
        // record that is open already is stored already, and its entry stays.
        record.set_earlier(before.iter().map(|(_, _, counted)| counted).sum());
        key = text_of(&record);
        let a_look_is_due = (before.iter())
            .filter_map(|(open_key, ..)| state.open.get(open_key))
            .any(|open| !open.waits);
        if !before.iter().any(|(open_key, _, _)| *open_key == key) {
            state.changes.push(FollowUpChange::Started(key.clone()));
        }
        for (open_key, _, _) in before {
            if open_key != key {
                state.end(&open_key);
            }
        }
        state.open.insert(
            key.clone(),
            Open {
                record: record.clone(),
                attempts: 0,
                busy: true,
                waits: false,
                named: a_look_is_due,
                rests: None,
            },
        );
        Ok(Self {
            checks: checks.clone(),
            key,
            record,
        })
    }

    pub(crate) fn record(&self) -> &R {
        &self.record
    }

    /// Puts `record` in the place of the record of this check. The
    /// daemon is told of the new record first and of the end of the
    /// old one after it, so a stop between the two finds a record.
    pub(crate) fn update(&mut self, record: R) {
        let key = text_of(&record);
        if key == self.key {
            return;
        }
        let mut state = lock(&self.checks);
        let Some(mut open) = state.open.remove(&self.key) else {
            return;
        };
        open.record = record.clone();
        self.record = record;
        state.changes.push(FollowUpChange::Started(key.clone()));
        state
            .changes
            .push(FollowUpChange::Finished(std::mem::replace(
                &mut self.key,
                key.clone(),
            )));
        state.open.insert(key, open);
    }

    /// The request got no answer, so the check stays. The request went out at this
    /// moment at the latest.
    pub(crate) fn has_no_answer(mut self) {
        let now = crate::time::wall();
        if is_older_than(TOOK_LONG, self.record.noted_at_ms(), now) {
            let mut record = self.record.clone();
            record.set_noted_at_ms(millis_of(now));
            self.update(record);
        }
    }

    /// The comparison ended: the record ends.
    pub(crate) fn done(self) {
        lock(&self.checks).end(&self.key);
    }

    /// The request is done, and the object is in the cloud. The record ends, unless
    /// the request of an earlier deletion can still land.
    pub(crate) fn done_and_it_stays(self) {
        lock(&self.checks).one_is_done(&self.key);
    }
}

impl<R: DeletionRecord> Drop for OpenCheck<R> {
    fn drop(&mut self) {
        lock(&self.checks).release(&self.key);
    }
}

/// The checks that a poll works on. Dropped, it lets the poll after
/// work on each one that it did not end, also after a panic.
struct Due<'a, R: DeletionRecord> {
    checks: &'a SharedChecks<R>,
    left: Vec<String>,
}

impl<R: DeletionRecord> Drop for Due<'_, R> {
    fn drop(&mut self) {
        let mut state = lock(self.checks);
        for key in &self.left {
            state.release(key);
        }
    }
}

/// Opens the check of a deletion that was out when the daemon stopped. Its request
/// went out at this moment at the latest. A record of it that was stored already knows
/// more of the look than `record`, so that one goes on with the new time. Called before
/// the first poll, so nothing works on a check.
pub(crate) fn begin_after_a_stop<R: DeletionRecord>(
    checks: &SharedChecks<R>,
    mut record: R,
) -> Result<(), ProviderError> {
    let stored = (lock(checks).records())
        .find(|stored| stored.is_of_the_deletion_of(&record))
        .cloned();
    if let Some(mut stored) = stored {
        stored.set_noted_at_ms(record.noted_at_ms());
        record = stored;
    }
    OpenCheck::begin(checks, record).map(drop)
}

/// Makes each check that waits due again when `is_named` says so of its
/// object: the feed named it, or lost what it had to say. Whether one is. A check that
/// something works on gets its look after that, and does not count here.
pub(crate) fn look_again_at<R: DeletionRecord>(
    checks: &SharedChecks<R>,
    is_named: impl Fn(&str) -> bool,
) -> bool {
    let mut any = false;
    for open in lock(checks).open.values_mut() {
        if !open.record.object().is_some_and(&is_named) {
            continue;
        }
        open.named |= open.busy;
        any |= std::mem::take(&mut open.waits);
    }
    any
}

/// The work that a look at `object` found failed ([`Look::HasWork`]). Its check goes on as
/// `record` says. No look is made for the time that comes with it, also when the feed
/// names the object. After failures in a row the wait doubles, up to [`LONGEST_REST`].
pub(crate) fn rest_after_a_failure<R: DeletionRecord>(
    checks: &SharedChecks<R>,
    object: &str,
    record: impl FnOnce(&R) -> (R, Duration),
) {
    let mut state = lock(checks);
    let is_of_it = |open: &Open<R>| !open.busy && open.record.object() == Some(object);
    let of_it = (state.open.iter()).find(|(_, open)| is_of_it(open));
    let Some((key, last, (record, at_least))) =
        of_it.map(|(key, open)| (key.clone(), open.rests, record(&open.record)))
    else {
        return;
    };
    let doubled = last.map_or(FIRST_REST, |(_, last)| last.saturating_mul(2));
    let rest = doubled.max(at_least).min(LONGEST_REST);
    let new_key = text_of(&record);
    state.goes_on_as(&key, record);
    if let Some(open) = state.open.get_mut(&new_key) {
        open.waits = false;
        open.rests = Some((millis_of(crate::time::wall()), rest));
    }
}

/// Works on the checks that are due, at most [`PER_POLL`], from the
/// one after the last check of the poll before: `check` ends the
/// comparison of one record, or finds that a request can still land
/// ([`Look`]). A changes poll calls it, on a worker.
pub(crate) fn settle<R: DeletionRecord>(
    checks: &SharedChecks<R>,
    mut check: impl FnMut(&R) -> Result<Look<R>, ProviderError>,
) {
    let now = crate::time::wall();
    let due: Vec<(String, R)> = {
        let mut state = lock(checks);
        let out_of_date: Vec<String> = state
            .open
            .iter()
            .filter(|(_, open)| !open.busy && is_out_of_date(open.record.noted_at_ms(), now))
            .map(|(key, _)| key.clone())
            .collect();
        for key in out_of_date {
            if let Some(open) = state.open.get(&key) {
                log_out_of_date(&open.record);
            }
            state.end(&key);
        }
        let mut free: Vec<String> = state
            .open
            .iter()
            .filter(|(_, open)| {
                let is_over = is_older_than(LANDS_WITHIN, open.record.noted_at_ms(), now);
                let rests =
                    (open.rests).is_some_and(|(since, wait)| !is_older_than(wait, since, now));
                !open.busy && !rests && (!open.waits || is_over)
            })
            .map(|(key, _)| key.clone())
            .collect();
        if let Some(turn) = &state.turn {
            let after = free.partition_point(|key| key <= turn);
            free.rotate_left(after);
        }
        free.truncate(PER_POLL);
        if let Some(last) = free.last() {
            state.turn = Some(last.clone());
        }
        free.into_iter()
            .filter_map(|key| {
                let open = state.open.get_mut(&key)?;
                // This look answers each page before it.
                (open.busy, open.named) = (true, false);
                let record = open.record.clone();
                Some((key, record))
            })
            .collect()
    };
    let mut working = Due {
        checks,
        left: due.iter().rev().map(|(key, _)| key.clone()).collect(),
    };
    for (key, record) in due {
        let checked = check(&record);
        working.left.pop();
        let mut state = lock(checks);
        match checked {
            Ok(Look::Ended) => state.end(&key),
            Ok(Look::HasWork) => state.release(&key),
            Ok(_) if is_older_than(LANDS_WITHIN, record.noted_at_ms(), now) => state.end(&key),
            Ok(Look::CameBack) => state.one_is_done(&key),
            Ok(Look::GoesOnAs(record)) => state.goes_on_as(&key, record),
            Ok(Look::CanStillLand) => {
                if let Some(open) = state.open.get_mut(&key) {
                    open.rests_until_named();
                }
            }
            Err(error) => {
                logging::debug(
                    "Could not end the comparison of a deletion; trying again at a later poll",
                    &[("error", error.message.clone())],
                );
                let Some(open) = state.open.get_mut(&key) else {
                    continue;
                };
                open.busy = false;
                if !waits_for_the_cloud(&error) {
                    open.attempts += 1;
                }
                if open.attempts >= ATTEMPTS {
                    record.log_the_end(&format!(
                        "it failed {ATTEMPTS} times, the last time with: {}",
                        error.message
                    ));
                    state.end(&key);
                }
            }
        }
    }
}

/// The one line for an object that a deletion took out and that is
/// gone for good before the end of its comparison.
pub(crate) fn log_gone_for_good(path: &str) {
    logging::warning(
        "An object that a deletion took out is gone for good before the end of its comparison: if it was not the version that the deletion compared, that version is lost",
        &[("path", path.to_string())],
    );
}

/// The one line for a check that ends with its object maybe still in
/// the trash of the cloud, and `why` it ends.
pub(crate) fn log_left_in_the_trash(path: &str, why: &str) {
    logging::warning(
        "Ended the comparison of a deletion before its end: if the object in the trash of the cloud is not the version that the deletion compared, take it back out by hand",
        &[("path", path.to_string()), ("why", why.to_string())],
    );
}

fn log_out_of_date<R: DeletionRecord>(record: &R) {
    record.log_the_end("it is 30 days old");
}

#[cfg(test)]
mod tests {
    use serde::Deserialize;

    use super::*;

    #[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
    struct Note {
        object: Option<String>,
        number: usize,
        at: u64,
        earlier: u32,
    }

    impl DeletionRecord for Note {
        fn object(&self) -> Option<&str> {
            self.object.as_deref()
        }

        fn path(&self) -> &str {
            "a.txt"
        }

        fn noted_at_ms(&self) -> u64 {
            self.at
        }

        fn earlier(&self) -> u32 {
            self.earlier
        }

        fn set_earlier(&mut self, earlier: u32) {
            self.earlier = if self.object.is_some() { earlier } else { 0 };
        }
    }

    fn now_ms() -> u64 {
        SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .expect("after the epoch")
            .as_millis() as u64
    }

    fn note(object: Option<&str>, number: usize) -> Note {
        Note {
            object: object.map(str::to_string),
            number,
            at: now_ms(),
            earlier: 0,
        }
    }

    /// Opens the check of `record` and leaves it for a poll, as a
    /// deletion whose comparison failed does.
    fn leave(checks: &SharedChecks<Note>, record: Note) -> String {
        let check = OpenCheck::begin(checks, record).expect("open");
        check.key.clone()
    }

    fn open_keys(checks: &SharedChecks<Note>) -> Vec<String> {
        lock(checks).open.keys().cloned().collect()
    }

    /// The feed names the object of an earlier request right before a new request of it,
    /// or while that one runs. One look follows when the new one is over.
    #[test]
    fn a_look_that_came_due_around_a_request_is_made_after_it() {
        let is_it = |object: &str| object == "x";
        for (before, during) in [(false, false), (true, false), (false, true), (true, true)] {
            let checks = SharedChecks::<Note>::default();
            let looks = || {
                let mut looks = 0;
                settle(&checks, |_| {
                    looks += 1;
                    Ok(Look::CanStillLand)
                });
                looks
            };
            leave(&checks, note(Some("x"), 1));
            assert_eq!([looks(), looks()], [1, 0], "it waits for the feed");
            assert_eq!(before && look_again_at(&checks, is_it), before);
            let request = OpenCheck::begin(&checks, note(Some("x"), 2)).expect("open");
            assert!(!(during && look_again_at(&checks, is_it)), "it is at work");
            assert_eq!(looks(), 0);
            request.done_and_it_stays();
            let due = usize::from(before || during);
            assert_eq!([looks(), looks()], [due, 0], "{before} {during}");
        }
    }

    #[test]
    fn a_new_deletion_of_one_object_ends_the_check_of_the_one_before() {
        let checks = SharedChecks::<Note>::default();
        let first = leave(&checks, note(Some("x"), 1));
        let second = leave(&checks, note(Some("x"), 2));
        assert_eq!(open_keys(&checks), vec![second.clone()]);
        assert_eq!(
            lock(&checks).take_changes(),
            vec![
                FollowUpChange::Started(first.clone()),
                FollowUpChange::Started(second),
                FollowUpChange::Finished(first),
            ],
            "the new record is told before the end of the old one"
        );

        // Two records that name no object never end each other.
        let checks = SharedChecks::<Note>::default();
        leave(&checks, note(None, 1));
        leave(&checks, note(None, 2));
        assert_eq!(open_keys(&checks).len(), 2);
    }

    /// The records that the daemon holds after it applied `changes`
    /// in their order to the records `held`.
    fn stored_after(mut held: Vec<String>, changes: Vec<FollowUpChange>) -> Vec<String> {
        for change in changes {
            match change {
                FollowUpChange::Started(record) => {
                    if !held.contains(&record) {
                        held.push(record);
                    }
                }
                FollowUpChange::Finished(record) => held.retain(|kept| kept != &record),
            }
        }
        held
    }

    #[test]
    fn a_new_deletion_with_the_record_of_an_open_check_keeps_its_entry() {
        let checks = SharedChecks::<Note>::default();
        let record = note(None, 1);
        let key = leave(&checks, record.clone());
        let held = stored_after(Vec::new(), lock(&checks).take_changes());
        assert_eq!(held, vec![key.clone()]);

        let again = OpenCheck::begin(&checks, record).expect("open");
        assert_eq!(
            stored_after(held, lock(&checks).take_changes()),
            vec![key.clone()],
            "the entry stays while its check is open"
        );
        again.done();
        assert_eq!(
            lock(&checks).take_changes(),
            vec![FollowUpChange::Finished(key)]
        );
    }

    #[test]
    fn of_two_stored_records_of_one_object_only_the_newer_is_taken_back() {
        let older = text_of(&Note {
            at: now_ms() - 60_000,
            ..note(Some("x"), 1)
        });
        let newer = text_of(&note(Some("x"), 2));

        // The newer record comes first.
        let checks = SharedChecks::<Note>::default();
        assert!(lock(&checks).resume(newer.clone()).is_ok());
        assert!(
            lock(&checks).resume(newer.clone()).is_ok(),
            "a record is taken back once"
        );
        assert_eq!(lock(&checks).resume(older.clone()), Err(older.clone()));
        assert_eq!(open_keys(&checks), vec![newer.clone()]);
        assert!(lock(&checks).take_changes().is_empty());

        // The older record comes first: the newer one ends it.
        let checks = SharedChecks::<Note>::default();
        assert!(lock(&checks).resume(older.clone()).is_ok());
        assert!(lock(&checks).resume(newer.clone()).is_ok());
        assert_eq!(open_keys(&checks), vec![newer]);
        assert_eq!(
            lock(&checks).take_changes(),
            vec![FollowUpChange::Finished(older)]
        );
    }

    #[test]
    fn a_check_that_keeps_failing_lets_the_others_have_their_turn() {
        let checks = SharedChecks::<Note>::default();
        let keys: Vec<String> = (0..PER_POLL + 1)
            .map(|number| leave(&checks, note(None, number)))
            .collect();
        let mut worked = std::collections::BTreeSet::new();
        for _ in 0..2 {
            settle(&checks, |record| {
                worked.insert(text_of(record));
                Err(ProviderError::transient("offline"))
            });
        }
        assert_eq!(
            worked,
            keys.into_iter().collect(),
            "two polls work on every check"
        );
    }

    #[test]
    fn a_check_that_panics_leaves_each_check_of_its_poll_for_the_next_poll() {
        let checks = SharedChecks::<Note>::default();
        for number in 0..3 {
            leave(&checks, note(Some(&format!("x{number}")), number));
        }
        let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            settle(&checks, |_| panic!("a fault of the provider"));
        }));
        assert!(panicked.is_err());

        assert!(
            OpenCheck::begin(&checks, note(Some("x0"), 9)).is_ok(),
            "no check stays busy"
        );
        let mut worked = 0;
        settle(&checks, |_| {
            worked += 1;
            Ok(Look::Ended)
        });
        assert_eq!(worked, 3, "the poll after it works on every check");
    }

    #[test]
    fn a_deletion_waits_while_the_check_of_its_object_runs() {
        let checks = SharedChecks::<Note>::default();
        let running = OpenCheck::begin(&checks, note(Some("x"), 1)).expect("open");
        let refused = OpenCheck::begin(&checks, note(Some("x"), 2))
            .err()
            .expect("refused");
        assert!(waits_for_the_cloud(&refused), "{refused:?}");
        drop(running);

        // A poll works on the check.
        settle(&checks, |_| {
            let refused = OpenCheck::begin(&checks, note(Some("x"), 3))
                .err()
                .expect("refused");
            assert!(waits_for_the_cloud(&refused), "{refused:?}");
            Ok(Look::Ended)
        });
        assert!(open_keys(&checks).is_empty());
    }

    #[test]
    fn at_the_cap_a_deletion_that_needs_one_more_record_waits() {
        let checks = SharedChecks::<Note>::default();
        for number in 0..OPEN_MAX {
            leave(&checks, note(None, number));
        }
        let refused = OpenCheck::begin(&checks, note(None, OPEN_MAX))
            .err()
            .expect("refused");
        assert!(waits_for_the_cloud(&refused), "{refused:?}");
        assert_eq!(open_keys(&checks).len(), OPEN_MAX);

        // A new deletion of an object with an open check needs no
        // more room.
        let checks = SharedChecks::<Note>::default();
        leave(&checks, note(Some("x"), 0));
        for number in 1..OPEN_MAX {
            leave(&checks, note(None, number));
        }
        assert!(OpenCheck::begin(&checks, note(Some("x"), OPEN_MAX)).is_ok());
    }

    #[test]
    fn one_poll_works_on_a_few_checks_and_the_next_poll_on_the_rest() {
        let checks = SharedChecks::<Note>::default();
        for number in 0..PER_POLL + 3 {
            leave(&checks, note(None, number));
        }
        let mut worked = 0;
        settle(&checks, |_| {
            worked += 1;
            Ok(Look::Ended)
        });
        assert_eq!(worked, PER_POLL);
        settle(&checks, |_| {
            worked += 1;
            Ok(Look::Ended)
        });
        assert_eq!(worked, PER_POLL + 3);
        assert!(open_keys(&checks).is_empty());
    }

    #[test]
    fn a_check_ends_after_its_tries_and_a_cloud_out_of_reach_spends_none() {
        let checks = SharedChecks::<Note>::default();
        let key = leave(&checks, note(None, 1));
        lock(&checks).take_changes();
        for _ in 0..ATTEMPTS * 2 {
            settle(&checks, |_| Err(ProviderError::transient("offline")));
        }
        assert_eq!(open_keys(&checks), vec![key.clone()]);
        for _ in 0..ATTEMPTS - 1 {
            settle(&checks, |_| Err(ProviderError::permanent("refused")));
        }
        assert_eq!(open_keys(&checks), vec![key.clone()]);
        settle(&checks, |_| Err(ProviderError::permanent("refused")));
        assert!(open_keys(&checks).is_empty());
        assert_eq!(
            lock(&checks).take_changes(),
            vec![FollowUpChange::Finished(key)]
        );
    }

    #[test]
    fn a_check_of_thirty_days_ends_with_no_try() {
        let checks = SharedChecks::<Note>::default();
        let old = Note {
            at: now_ms() - MAX_AGE.as_millis() as u64 - 1_000,
            ..note(None, 1)
        };
        let key = leave(&checks, old.clone());
        settle(&checks, |_| panic!("an old check is not made"));
        assert!(open_keys(&checks).is_empty());
        assert!(
            lock(&checks)
                .take_changes()
                .contains(&FollowUpChange::Finished(key))
        );
        assert!(lock(&checks).resume(text_of(&old)).is_err());
        assert!(lock(&checks).resume(text_of(&note(None, 2))).is_ok());
    }
}
