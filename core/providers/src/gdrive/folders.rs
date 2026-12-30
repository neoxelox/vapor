//! The folders of My Drive, for a person who chooses the cloud folder
//! of a profile. Each call sends reads only.

use vapor_shared::constants::folders::LEVEL_MAX;

use super::{
    API_BASE, FOLDER_MIME, GdAbout, GdFileList, GoogleDriveProvider, MY_DRIVE, cloud_root_segments,
    escape_query, oauth,
};
use crate::ProviderError;
use crate::folders::{FolderBrowser, FolderError, FolderLevel, FolderState, Found, name_as_stored};
use crate::http::HttpRequest;

/// The account that a sign-in is for, as far as Google says it.
#[derive(Default)]
pub struct DriveAccount {
    pub email: Option<String>,
    /// Where its picture is. The address opens the picture with no sign-in, so
    /// no log and no message has it.
    pub picture_link: Option<String>,
}

/// The largest picture of an account. The ones of Google have some KB.
const PICTURE_MAX_BYTES: usize = 256 * 1024;

/// Whether `link` is one of the servers that Google has the pictures on.
fn is_a_picture_of_google(link: &str) -> bool {
    link.strip_prefix("https://")
        .and_then(|rest| rest.split(['/', '?', '#']).next())
        .and_then(|host| host.strip_suffix(".googleusercontent.com"))
        .is_some_and(|name| {
            name.bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b"-.".contains(&byte))
        })
}

impl GoogleDriveProvider {
    pub fn account(&self) -> Result<DriveAccount, ProviderError> {
        let url = format!("{API_BASE}/about?fields=user(emailAddress,photoLink)");
        let about: GdAbout = self.api_json("GET", url, None)?;
        Ok(about
            .user
            .map_or_else(DriveAccount::default, |user| DriveAccount {
                email: user.email_address.filter(|email| !email.is_empty()),
                picture_link: user.photo_link,
            }))
    }

    /// The address of the account. `None` when Google does not give it.
    pub fn account_email(&self) -> Result<Option<String>, ProviderError> {
        Ok(self.account()?.email)
    }

    /// The picture at the [`DriveAccount::picture_link`]. The request has no
    /// sign-in in it. With no answer, one of another server, or another one than
    /// a small file, there is no picture.
    pub fn account_picture(&self, link: &str) -> Option<Vec<u8>> {
        if !is_a_picture_of_google(link) {
            return None;
        }
        let answer = self.tokens.transport.execute_there(HttpRequest {
            method: "GET",
            url: link.to_string(),
            headers: vec![("Accept".to_string(), "image/png, image/jpeg".to_string())],
            body: Default::default(),
        });
        answer
            .ok()
            .filter(|answer| answer.status == 200 && answer.body.len() <= PICTURE_MAX_BYTES)
            .map(|answer| answer.body)
    }

    /// The folder that `names` leads to from the top of My Drive, each
    /// name read as the engine reads the cloud folder of a profile.
    fn folder_at(&self, names: &[&str]) -> Result<String, FolderError> {
        let mut folder = MY_DRIVE.to_string();
        for (at, name) in names.iter().enumerate() {
            let path = || full_path(&names[..=at]);
            folder = match self.find_child(&folder, name)? {
                Some(found) if found.mime_type == FOLDER_MIME => found.id,
                Some(_) => {
                    return Err(FolderError::NotAFolder(format!(
                        "{} is a file in Google Drive, not a folder",
                        path()
                    )));
                }
                None => {
                    return Err(FolderError::Gone(format!(
                        "there is no folder {} in Google Drive",
                        path()
                    )));
                }
            };
        }
        Ok(folder)
    }

    /// The names of the folders in the folder `id`, one for each
    /// folder, and whether there are more: it stops at the page that
    /// takes it to `most`.
    fn folder_names_in(&self, id: &str, most: usize) -> Result<(Vec<String>, bool), ProviderError> {
        let query = format!(
            "'{}' in parents and trashed = false and mimeType = '{FOLDER_MIME}'",
            escape_query(id)
        );
        let first = format!(
            "{API_BASE}/files?q={}&fields=nextPageToken,files(name)&orderBy=name&pageSize=1000",
            oauth::url_encode(&query)
        );
        let mut names = Vec::new();
        let mut url = first.clone();
        loop {
            let page: GdFileList = self.api_json("GET", url, None)?;
            names.extend(page.files.into_iter().map(|folder| folder.name));
            match page.next_page_token {
                None => return Ok((names, false)),
                Some(_) if names.len() >= most => return Ok((names, true)),
                Some(token) => url = format!("{first}&pageToken={}", oauth::url_encode(&token)),
            }
        }
    }
}

impl FolderBrowser for GoogleDriveProvider {
    fn folders_in(&self, path: &str) -> Result<FolderLevel, FolderError> {
        let around = names_in(path);
        let folder = self.folder_at(&around)?;
        let (names, more) = self.folder_names_in(&folder, LEVEL_MAX)?;
        let found = names.into_iter().map(|name| Found {
            path: path_of_a_child(&around, &name),
            name,
        });
        let parent = around.split_last().map(|(_, above)| full_path(above));
        Ok(FolderLevel::of(full_path(&around), parent, found, more))
    }

    fn look_at(&self, path: &str) -> Result<FolderState, FolderError> {
        match self.folder_at(&cloud_root_segments(path)?) {
            Ok(_) => Ok(FolderState::Exists),
            Err(FolderError::Gone(_)) => Ok(FolderState::New),
            Err(FolderError::NotAFolder(_)) => Ok(FolderState::NotAFolder),
            Err(error) => Err(error),
        }
    }

    fn as_stored(&self, typed: &str) -> Result<String, FolderError> {
        let typed = names_in(typed);
        // Only a name with letters outside ASCII has two forms. The
        // names after the last such one stay as they are.
        let Some(last) = typed.iter().rposition(|name| !name.is_ascii()) else {
            return Ok(full_path(&typed));
        };
        let mut stored: Vec<String> = Vec::new();
        // The folder that the names so far lead to, while there is one.
        let mut around = Some(MY_DRIVE.to_string());
        for (at, name) in typed.into_iter().enumerate() {
            let mut name = name.to_string();
            if at <= last
                && let Some(folder) = around.take()
            {
                if !name.is_ascii() {
                    // Every page: the other form can be past the end of
                    // a list.
                    let (level, _) = self.folder_names_in(&folder, usize::MAX)?;
                    name = name_as_stored(&name, level.iter().map(String::as_str))?;
                }
                if at < last {
                    around = self
                        .find_child(&folder, &name)?
                        .filter(|found| found.mime_type == FOLDER_MIME)
                        .map(|found| found.id);
                }
            }
            stored.push(name);
        }
        let stored: Vec<&str> = stored.iter().map(String::as_str).collect();
        Ok(full_path(&stored))
    }
}

/// The names on the way to `path`; none at the top of My Drive.
fn names_in(path: &str) -> Vec<&str> {
    path.trim()
        .split('/')
        .filter(|name| !name.is_empty())
        .collect()
}

fn full_path(names: &[&str]) -> String {
    format!("/{}", names.join("/"))
}

/// The folder `name` in the folder `around` as a `cloudRoot`. `None`
/// when no `cloudRoot` means it: Drive allows a `/` in a name, and a
/// space at its end.
fn path_of_a_child(around: &[&str], name: &str) -> Option<String> {
    let names: Vec<&str> = around.iter().copied().chain([name]).collect();
    let path = full_path(&names);
    (names_in(&path) == names).then_some(path)
}
