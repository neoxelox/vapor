//! Other names for objects whose name one side cannot hold.

use super::{
    API_BASE, DUPLICATE_NAME_PAGE, FILE_FIELDS, GdFile, GdFileList, GoogleDriveProvider, WalkFrom,
    escape_query, is_google_native_non_folder, oauth, twins,
};
use crate::{NewName, ProviderError, RemotePath, Renamed};
use vapor_shared::ProviderErrorKind;
use vapor_shared::new_name::with_number;
use vapor_shared::paths::fold_name_fully;

impl GoogleDriveProvider {
    /// [`crate::Provider::rename_objects`]. The request names the object by its
    /// id. Drive lets two objects have one name, so each name is asked for
    /// before the request and after it: another object that took it in between
    /// keeps it, and this one gets the next number.
    pub(super) fn give_new_names(
        &self,
        folder: &RemotePath,
        names: &[NewName],
        go_on: &dyn Fn() -> bool,
    ) -> Result<Vec<Renamed>, ProviderError> {
        self.no_merge_is_under_way_at(folder.as_str())?;
        let home = if folder.is_root() {
            Some(self.require_root_id()?)
        } else {
            self.resolve_to_write(folder, WalkFrom::Root)?
                .map(|found| found.id)
        };
        let Some(home) = home else {
            return Ok(vec![Renamed::Elsewhere; names.len()]);
        };
        let mut renamed = Vec::with_capacity(names.len());
        for named in names {
            if !go_on() {
                renamed.resize(names.len(), Renamed::NotReached);
                break;
            }
            match self.give_a_new_name(&home, named) {
                Ok(outcome) => {
                    if matches!(outcome, Renamed::To(_))
                        && let Ok(old) = folder.join(&named.name)
                    {
                        self.evict_path(old.as_str());
                    }
                    renamed.push(outcome);
                }
                Err(error) if error.kind == ProviderErrorKind::NotFound => {
                    renamed.push(Renamed::Elsewhere);
                }
                // Drive refuses this object, for good: the others go on.
                Err(error) if error.kind == ProviderErrorKind::Permanent => {
                    renamed.push(Renamed::Refused(error.message));
                }
                Err(error) => return Err(error),
            }
        }
        Ok(renamed)
    }

    fn give_a_new_name(&self, home: &str, named: &NewName) -> Result<Renamed, ProviderError> {
        // An earlier try can have landed with no answer: the object has the new name
        // then, and another one can have it too.
        let has_the_new_name = match self.read_object(&named.id)? {
            Some(now) if now.trashed || !now.parents.iter().any(|id| id == home) => None,
            Some(now) if now.name == named.name => Some(false),
            Some(now) if now.name == named.new_name => Some(true),
            _ => None,
        };
        let Some(has_the_new_name) = has_the_new_name else {
            return Ok(Renamed::Elsewhere);
        };
        // No check takes the object out while its name changes.
        let _open = twins::OpenUpload::begin(&self.twins, Some(&named.id), Some(home))?;
        let mut number = 1;
        loop {
            let name = with_number(&named.new_name, number);
            number += 1;
            if self.another_object_has(home, &name, &named.id)? {
                continue;
            }
            if has_the_new_name && name == named.new_name {
                return Ok(Renamed::To(name));
            }
            self.api_json::<GdFile>(
                "PATCH",
                format!("{API_BASE}/files/{}?fields=id", named.id),
                Some(serde_json::json!({ "name": name })),
            )?;
            if !self.another_object_has(home, &name, &named.id)? {
                return Ok(Renamed::To(name));
            }
        }
    }

    /// Whether an object other than `id` in the folder `home` has `name`, or one
    /// that a device can hold only in its place: other capitals, or the other
    /// form of an accent. A name that more objects have than one page shows is
    /// taken.
    fn another_object_has(&self, home: &str, name: &str, id: &str) -> Result<bool, ProviderError> {
        let query = format!(
            "'{}' in parents and name = '{}' and trashed = false",
            escape_query(home),
            escape_query(name)
        );
        let url = format!(
            "{API_BASE}/files?q={}&fields=nextPageToken,files({FILE_FIELDS})&pageSize={DUPLICATE_NAME_PAGE}",
            oauth::url_encode(&query)
        );
        let found: GdFileList = self.api_json("GET", url, None)?;
        let wanted = fold_name_fully(name);
        Ok(found.next_page_token.is_some()
            || found.files.iter().any(|file| {
                file.id != id
                    && !is_google_native_non_folder(&file.mime_type)
                    && fold_name_fully(&file.name) == wanted
            }))
    }
}
