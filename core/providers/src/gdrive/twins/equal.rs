//! Files of one name in one folder, of which one stays.
//!
//! **Equal files** that no create of this device made: a person or another program made
//! them, such as an older sync program. The one that Drive made first keeps the name, on
//! every device. The engine says when the others go: after a wait, and only while nothing
//! of this device is under way at the path. One that belongs to somebody else, or that is
//! shared while the first one is not, does not go by itself.
//!
//! **A choice of the user**, whatever the files hold.
//!
//! Each file that goes gets a record ([`super::LeavingFile`]) with the one that stays and
//! what both hold. The checks of the creates do the rest: a new read of both right before
//! the request, the mark [`super::TWIN_PROPERTY`], a look after it, and the way back. The
//! record is stored before the first request, so a lost answer or a stop at any step loses
//! nothing. The polls work on the equal files within their budget. A choice is worked on as
//! soon as its records are stored, and the polls go on with what a stop left.

use super::{
    Budget, FollowUpChange, GoogleDriveProvider, LeavingFile, Made, TwinRecord,
    names_the_path_first, text_of,
};
use crate::gdrive::{
    API_BASE, FILE_FIELDS, GdFile, GdFileList, WalkFrom, escape_query, is_google_native_non_folder,
    oauth,
};
use crate::{
    EqualTwins, KeptOne, ProviderError, RemotePath, RemoteTwin, RemoteTwins, TwinsLeftAlone,
};
use std::time::Duration;
use vapor_shared::ProviderErrorKind;

/// How long the polls leave a new record alone. The daemon stores it at the end of its tick,
/// and a request before that would leave no trace after a stop.
const STORED_BY_THEN: Duration = Duration::from_secs(10);

/// How long a refusal of Drive counts for equal files that nobody chose from. The engine asks
/// about them once a day.
const REFUSED_EQUAL_FILE_FOR: Duration =
    Duration::from_secs(vapor_shared::constants::engine::EQUAL_TWINS_ASK_AGAIN_SECONDS);

impl GoogleDriveProvider {
    /// [`crate::Provider::take_equal_twins_out`].
    pub(in crate::gdrive) fn owe_the_removal_of_equal_files(
        &self,
        folder: &RemotePath,
        twins: &[RemoteTwins],
    ) -> Result<Vec<EqualTwins>, ProviderError> {
        let Some(home) = self.folder_of_twins(folder)? else {
            return Ok(vec![EqualTwins::Changed; twins.len()]);
        };
        let names: Vec<&str> = twins.iter().map(|one| one.name.as_str()).collect();
        let found = self.objects_named(&home, &names)?;
        let mut answers = Vec::with_capacity(twins.len());
        for asked in twins {
            let now = of_the_name(&found, &asked.name);
            let mut answer = verdict(asked, &now);
            let is_refused = |later: &&GdFile| {
                (self.twin_state()).refused_lately(&later.id, REFUSED_EQUAL_FILE_FOR)
            };
            if answer == EqualTwins::Leave && now[1..].iter().any(is_refused) {
                answer = EqualTwins::Refused;
            }
            if answer == EqualTwins::Leave {
                self.owe_the_removals(&home, now[0], &now[1..], false)?;
            }
            answers.push(answer);
        }
        Ok(answers)
    }

    /// [`crate::Provider::keep_one_twin`].
    pub(in crate::gdrive) fn keep_one_of(
        &self,
        folder: &RemotePath,
        twins: &RemoteTwins,
        keep: &str,
    ) -> Result<KeptOne, ProviderError> {
        let Some(home) = self.folder_of_twins(folder)? else {
            return Ok(KeptOne::Changed);
        };
        let _running = (self.twins_running.lock()).unwrap_or_else(|poisoned| poisoned.into_inner());
        // An earlier try can have left its records: it goes on then.
        if self.leaving_for(&home, &twins.name, keep).is_empty() {
            let found = self.objects_named(&home, &[&twins.name])?;
            let now = of_the_name(&found, &twins.name);
            let is_as_asked =
                |object: &GdFile| twins.objects.iter().any(|one| *one == twin(object));
            // One that an earlier try took out is not there any more, and one that is new is
            // no part of the question.
            let Some(stays) = now.iter().find(|object| object.id == keep) else {
                return Ok(KeptOne::Changed);
            };
            if !now.iter().all(|object| is_as_asked(object)) {
                return Ok(KeptOne::Changed);
            }
            let others: Vec<&GdFile> = now.iter().copied().filter(|one| one.id != keep).collect();
            if others.is_empty() {
                return Ok(KeptOne::Done);
            }
            self.owe_the_removals(&home, stays, &others, true)?;
            return Ok(KeptOne::Owed);
        }
        // The read of the name, one request for each file, and as many to read it again.
        let mut budget = Budget(4 * twins.objects.len());
        let names = std::slice::from_ref(&twins.name);
        for (key, error) in self.check_names(&home, names, &mut budget, false)? {
            if error.kind != ProviderErrorKind::Permanent {
                return Err(error);
            }
            self.a_twin_check_failed(std::slice::from_ref(&key), &error);
            // Its file can be in the trash, and did not come back yet.
            if self.twin_state().made.contains_key(&key) {
                return Err(error);
            }
        }
        if !self.leaving_for(&home, &twins.name, keep).is_empty() {
            return Err(ProviderError::transient(
                "one of the files is on its way to Google Drive; the answer is tried again",
            ));
        }
        let left = self.objects_named(&home, &[&twins.name])?;
        // Each of the others was asked for. One that is here as the question showed it is one
        // that Drive keeps, also when an earlier try met the refusal.
        let is_as_asked = |object: &GdFile| twins.objects.iter().any(|one| *one == twin(object));
        let is_kept = left.iter().any(|object| object.id == keep);
        Ok(match left.as_slice() {
            [_] if is_kept => KeptOne::Done,
            _ if is_kept && left.iter().all(is_as_asked) => KeptOne::Refused,
            _ => KeptOne::Changed,
        })
    }

    /// [`crate::Provider::leave_twins_alone`].
    pub(in crate::gdrive) fn leave_names_as_they_are(&self, which: TwinsLeftAlone) {
        self.twin_state().leaves_alone = Some(which);
    }

    /// The keys of the records of the files that leave `name` in the folder `home` because
    /// the user keeps `keep`.
    fn leaving_for(&self, home: &str, name: &str, keep: &str) -> Vec<String> {
        let state = self.twin_state();
        let of_the_name = state.at(home, name).into_iter();
        of_the_name
            .filter(|(_, record)| {
                matches!(record, TwinRecord::LeavingFile(leaving)
                    if leaving.chosen && leaving.stays == keep)
            })
            .map(|(key, _)| key)
            .collect()
    }

    /// Leaves a record for each of `others`, which goes because `stays` keeps the name.
    fn owe_the_removals(
        &self,
        home: &str,
        stays: &GdFile,
        others: &[&GdFile],
        chosen: bool,
    ) -> Result<(), ProviderError> {
        let root_id = self.require_root_id()?;
        let md5 = |file: &GdFile| file.md5_checksum.clone().unwrap_or_default();
        let mut state = self.twin_state();
        // One name has the records of one verdict: with two, each file could go for the
        // other one. The word of the user stands above the rule for equal files. A record
        // of a file that is not in the folder any more goes on: it can be in the trash, and
        // the record is what brings it back.
        let known: Vec<(String, String)> = (state.at(home, &stays.name).into_iter())
            .filter_map(|(key, record)| match record {
                TwinRecord::LeavingFile(leaving) => Some((key, leaving.id)),
                _ => None,
            })
            .collect();
        if !known.is_empty() && !chosen {
            return Ok(());
        }
        for (key, id) in known {
            if stays.id == id || others.iter().any(|other| other.id == id) {
                state.end(&key);
            }
        }
        for other in others {
            let record = TwinRecord::LeavingFile(LeavingFile {
                root_id: root_id.clone(),
                parent_id: home.to_string(),
                name: other.name.clone(),
                md5: md5(other),
                id: other.id.clone(),
                stays: stays.id.clone(),
                stays_md5: md5(stays),
                chosen,
                made_at_ms: state.next_made_at_ms(),
            });
            let key = text_of(&record);
            state.changes.push(FollowUpChange::Started(key.clone()));
            let made = Made {
                due: Some(crate::time::instant() + STORED_BY_THEN),
                ..Made::new(record)
            };
            state.made.insert(key, made);
        }
        Ok(())
    }

    /// The id of the folder that `folder` names at this moment.
    fn folder_of_twins(&self, folder: &RemotePath) -> Result<Option<String>, ProviderError> {
        self.no_merge_is_under_way_at(folder.as_str())?;
        if folder.is_root() {
            return self.require_root_id().map(Some);
        }
        let found = self.resolve_to_write(folder, WalkFrom::Root)?;
        Ok(found.map(|found| found.id))
    }

    /// The objects of the folder `home` with one of `names`, with who they belong
    /// to and whether they are shared. One name is asked for alone, and more are
    /// found in the listing of the folder.
    fn objects_named(&self, home: &str, names: &[&str]) -> Result<Vec<GdFile>, ProviderError> {
        let mut query = format!("'{}' in parents and trashed = false", escape_query(home));
        if let [name] = names {
            query += &format!(" and name = '{}'", escape_query(name));
        }
        let mut found = Vec::new();
        let mut page_token: Option<String> = None;
        loop {
            let mut url = format!(
                "{API_BASE}/files?q={}&fields=nextPageToken,files({FILE_FIELDS},ownedByMe,shared)&pageSize=1000",
                oauth::url_encode(&query)
            );
            if let Some(token) = &page_token {
                url.push_str(&format!("&pageToken={}", oauth::url_encode(token)));
            }
            let list: GdFileList = self.api_json("GET", url, None)?;
            found.extend(list.files.into_iter().filter(|file| {
                names.contains(&file.name.as_str()) && !is_google_native_non_folder(&file.mime_type)
            }));
            page_token = list.next_page_token;
            if page_token.is_none() {
                return Ok(found);
            }
        }
    }
}

/// The objects of `found` with the name `name`, the one that has the path first.
fn of_the_name<'a>(found: &'a [GdFile], name: &str) -> Vec<&'a GdFile> {
    let mut named: Vec<&GdFile> = found.iter().filter(|file| file.name == name).collect();
    named.sort_by(|left, right| names_the_path_first(left, right));
    named
}

/// `object` as a listing gives it to the engine.
pub(in crate::gdrive) fn twin(object: &GdFile) -> RemoteTwin {
    let entry = GoogleDriveProvider::entry_from_file(&RemotePath::root(), object);
    RemoteTwin {
        id: object.id.clone(),
        folder: object.mime_type == crate::gdrive::FOLDER_MIME,
        size_bytes: entry.size_bytes,
        modified_at: entry.modified_at,
        content_hash: entry.content_hash,
    }
}

/// Whether both are files with one content.
pub(in crate::gdrive) fn are_equal(one: &GdFile, other: &GdFile) -> bool {
    let two = RemoteTwins {
        name: one.name.clone(),
        objects: vec![twin(one), twin(other)],
    };
    two.are_equal()
}

/// Why `later` does not go by itself for `first`, which holds the same. What Drive does
/// not say is no proof that a file is of this account and open to nobody.
pub(super) fn why_it_stays(first: &GdFile, later: &GdFile) -> Option<EqualTwins> {
    if later.owned_by_me != Some(true) {
        return Some(EqualTwins::OfSomebodyElse);
    }
    let is_open_to_more = first.shared != Some(true) && later.shared != Some(false);
    is_open_to_more.then_some(EqualTwins::Shared)
}

/// Whether the later ones of `now` can go, which the engine knows as `asked`.
fn verdict(asked: &RemoteTwins, now: &[&GdFile]) -> EqualTwins {
    let as_now = RemoteTwins {
        name: asked.name.clone(),
        objects: now.iter().map(|object| twin(object)).collect(),
    };
    let Some((first, later)) = now.split_first().filter(|(_, later)| !later.is_empty()) else {
        return EqualTwins::Changed;
    };
    if as_now != *asked || !as_now.are_equal() {
        return EqualTwins::Changed;
    }
    let whys = later.iter().filter_map(|later| why_it_stays(first, later));
    whys.min_by_key(|why| *why != EqualTwins::OfSomebodyElse)
        .unwrap_or(EqualTwins::Leave)
}
