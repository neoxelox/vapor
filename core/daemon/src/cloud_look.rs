//! One look into a cloud, for a person who sets a profile up: the
//! folders of the account, one folder, or the name of the account.
//!
//! `vapor` and the Mac app have no way to a stored sign-in: on a build
//! with no team signature the keychain gives it to the daemon binary
//! only. So `vapor` runs `vapord` for one look, with the request on its
//! standard input and the answer on its standard output, both as JSON
//! ([`serve`]). It starts nothing of a daemon, it works with and
//! without a running one, and no token leaves the process.
//!
//! A look changes nothing: it writes its lines in the log and no other
//! file, the secret store included. An access token that has to be
//! renewed for it stays in memory.

use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use vapor_platform::{SecretAccess, SecretStoreError};
use vapor_providers::folders::{DiskFolders, FolderBrowser, FolderError, FolderLevel, FolderState};
use vapor_providers::gdrive::{GoogleDriveProvider, oauth};
use vapor_providers::{FilesystemProvider, Provider, ProviderError};
use vapor_shared::ProviderErrorKind;
use vapor_shared::constants::{self, auth, folders as codes, provider as kinds};

use crate::mirror_source::{InTheFolder, SourceLook, look_at_the_cloud};
use crate::path_filter::EventPathFilterOptions;

/// The first argument of `vapord` that asks for one look.
pub const HELPER_COMMAND: &str = "cloud";

/// What `vapor` asks. The profile can be one that does not exist yet:
/// its id names the sign-in.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CloudRequest {
    pub provider: String,
    pub profile_id: String,
    pub look: CloudLook,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(tag = "at", rename_all = "kebab-case")]
pub enum CloudLook {
    /// The folders in the folder at `path`.
    Level { path: String, spelling: Spelling },
    /// What is at `path`.
    Folder { path: String, spelling: Spelling },
    /// Whose account it is.
    Account,
    /// The folder at `path` as the one that a mirror copies from, by the
    /// ignore rules of `vapor.json` and the ignore files of `local_root`.
    #[serde(rename_all = "camelCase")]
    Source {
        path: String,
        local_root: PathBuf,
        rules: EventPathFilterOptions,
    },
}

/// How the letters of a path came here.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Spelling {
    /// From a list, byte for byte.
    #[default]
    Exact,
    /// From a person or an argument: an accent can have another Unicode
    /// form than in the cloud ([`FolderBrowser::as_stored`]).
    Typed,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(tag = "answer", rename_all = "kebab-case")]
pub enum CloudAnswer {
    Level(FolderLevel),
    Folder {
        path: String,
        state: FolderState,
    },
    Account {
        email: Option<String>,
        /// The bytes of its picture.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        picture: Option<Vec<u8>>,
    },
    Source(SourceLook),
    Refused(CloudRefusal),
}

/// Why there is no answer: a code for a program
/// (`constants::folders`), and a text for a person.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CloudRefusal {
    pub code: String,
    pub message: String,
    /// When the provider says when to ask again.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retry_after_seconds: Option<u64>,
}

impl CloudRefusal {
    pub fn new(code: &str, message: impl Into<String>) -> Self {
        Self {
            code: code.to_string(),
            message: message.into(),
            retry_after_seconds: None,
        }
    }
}

impl From<FolderError> for CloudRefusal {
    fn from(error: FolderError) -> Self {
        match error {
            FolderError::Gone(message) => Self::new(codes::REFUSAL_GONE, message),
            FolderError::NotAFolder(message) => Self::new(codes::REFUSAL_NOT_A_FOLDER, message),
            FolderError::Refused(message) => Self::new(codes::REFUSAL_REFUSED, message),
            FolderError::TwoNames(message) => Self::new(codes::REFUSAL_TWO_NAMES, message),
            FolderError::Provider(error) => error.into(),
        }
    }
}

impl From<ProviderError> for CloudRefusal {
    fn from(error: ProviderError) -> Self {
        let code = match &error.kind {
            ProviderErrorKind::Authentication => codes::REFUSAL_SIGN_IN_REQUIRED,
            ProviderErrorKind::StoreUnavailable => auth::REFUSAL_STORE_UNAVAILABLE,
            ProviderErrorKind::RateLimited { .. } => codes::REFUSAL_RATE_LIMITED,
            // A cause that stays until someone acts is no cloud that is
            // away for now.
            ProviderErrorKind::Transient if !error.lasting => codes::REFUSAL_UNREACHABLE,
            ProviderErrorKind::NotFound => codes::REFUSAL_GONE,
            _ => codes::REFUSAL_FAILED,
        };
        let longest = Duration::from_millis(constants::engine::RETRY_AFTER_CEILING_MILLIS);
        let retry_after_seconds = match error.kind {
            ProviderErrorKind::RateLimited { retry_after } => {
                retry_after.map(|wait| wait.min(longest).as_secs().max(1))
            }
            _ => None,
        };
        Self {
            retry_after_seconds,
            ..Self::new(code, error.message)
        }
    }
}

/// Serves the one request that `input` holds.
pub fn serve(input: &mut dyn Read, output: &mut dyn Write) -> io::Result<()> {
    let request: CloudRequest = serde_json::from_reader(input)?;
    serde_json::to_writer(&mut *output, &answer(&request))?;
    output.flush()
}

/// Looks in this process.
pub fn answer(request: &CloudRequest) -> CloudAnswer {
    let until = Instant::now() + Duration::from_secs(constants::engine::SOURCE_LOOK_CLOUD_SECONDS);
    match request.provider.as_str() {
        kinds::FILESYSTEM => look(
            &DiskFolders,
            Arc::new(FilesystemProvider::new()),
            &request.look,
            until,
            || {
                Ok(CloudAnswer::Account {
                    email: None,
                    picture: None,
                })
            },
        ),
        kinds::GDRIVE => match google_drive(&request.profile_id) {
            Ok(provider) => {
                let provider = Arc::new(provider);
                look(
                    provider.as_ref(),
                    provider.clone(),
                    &request.look,
                    until,
                    || whose_account(&provider),
                )
            }
            Err(refusal) => CloudAnswer::Refused(refusal),
        },
        other => CloudAnswer::Refused(CloudRefusal::new(
            auth::REFUSAL_INVALID_REQUEST,
            format!("Vapor has no provider '{other}'"),
        )),
    }
}

fn look(
    browser: &dyn FolderBrowser,
    provider: Arc<dyn Provider>,
    look: &CloudLook,
    until: Instant,
    account: impl FnOnce() -> Result<CloudAnswer, ProviderError>,
) -> CloudAnswer {
    let spelled = |path: &str, spelling| match spelling {
        Spelling::Exact => Ok(path.to_string()),
        Spelling::Typed => browser.as_stored(path),
    };
    let answer = match look {
        CloudLook::Level { path, spelling } => spelled(path, *spelling)
            .and_then(|path| browser.folders_in(&path))
            .map(CloudAnswer::Level),
        CloudLook::Folder { path, spelling } => spelled(path, *spelling).and_then(|path| {
            let state = browser.look_at(&path)?;
            Ok(CloudAnswer::Folder { path, state })
        }),
        CloudLook::Account => account().map_err(FolderError::from),
        CloudLook::Source {
            path,
            local_root,
            rules,
        } => source(provider, path, local_root, rules, until).map_err(FolderError::from),
    };
    answer.unwrap_or_else(|error| CloudAnswer::Refused(error.into()))
}

/// The address and the picture of the account. A server that keeps the picture
/// back does not keep the address back for long.
fn whose_account(provider: &Arc<GoogleDriveProvider>) -> Result<CloudAnswer, ProviderError> {
    const PICTURE_WAIT: Duration = Duration::from_secs(5);
    let account = provider.account()?;
    let picture = account.picture_link.and_then(|link| {
        let provider = provider.clone();
        let (sender, picture) = mpsc::channel();
        std::thread::spawn(move || {
            let _ = sender.send(provider.account_picture(&link));
        });
        picture.recv_timeout(PICTURE_WAIT).ok().flatten()
    });
    Ok(CloudAnswer::Account {
        email: account.email,
        picture,
    })
}

/// The look at a folder that a mirror copies from. At `until` it answers
/// with what tells the folder, and that it did not read everything: a page
/// that is on its way then can take longer than the command waits. A folder
/// that is not there is an error: nothing is made.
pub(crate) fn source(
    provider: Arc<dyn Provider>,
    path: &str,
    local_root: &Path,
    rules: &EventPathFilterOptions,
    until: Instant,
) -> Result<CloudAnswer, ProviderError> {
    let taken = match provider.root_on_this_device(path)? {
        Some(_) => None,
        None => provider.take_cloud_root(path, None)?,
    };
    let (sender, look) = mpsc::channel();
    let (path, id) = (path.to_string(), taken.clone());
    let (local_root, rules) = (local_root.to_path_buf(), rules.clone());
    std::thread::spawn(move || {
        let look = look_at_the_cloud(provider.as_ref(), &path, id, &local_root, &rules);
        let _ = sender.send(look);
    });
    look.recv_timeout(until.saturating_duration_since(Instant::now()))
        .unwrap_or_else(|_| {
            Ok(SourceLook {
                folder: taken.clone(),
                root: taken,
                holds: InTheFolder::NotAllRead,
            })
        })
        .map(CloudAnswer::Source)
}

/// Google Drive with the sign-in of `profile_id`, which is read here
/// and kept in memory: whatever the look renews or forgets, the stored
/// sign-in stays as it is.
fn google_drive(profile_id: &str) -> Result<GoogleDriveProvider, CloudRefusal> {
    if oauth::client_credentials().is_none() {
        return Err(CloudRefusal::new(
            auth::REFUSAL_PROVIDER_UNAVAILABLE,
            oauth::no_client(),
        ));
    }
    let sign_in = vapor_platform::open_store(SecretAccess::Background)?.get(
        &crate::profiles::secret_key(profile_id, kinds::GDRIVE, crate::profiles::TOKEN),
    )?;
    Ok(GoogleDriveProvider::with_sign_in(profile_id, &sign_in)?)
}

impl From<SecretStoreError> for CloudRefusal {
    fn from(error: SecretStoreError) -> Self {
        match error {
            SecretStoreError::NotFound(_) => Self::new(
                codes::REFUSAL_SIGN_IN_REQUIRED,
                "there is no sign-in; make one with `vapor auth login --provider <provider>`",
            ),
            SecretStoreError::Unavailable(_) | SecretStoreError::Unsupported(_) => {
                Self::new(auth::REFUSAL_STORE_UNAVAILABLE, error.to_string())
            }
            SecretStoreError::Backend(_) => {
                Self::new(auth::REFUSAL_STORE_FAILED, error.to_string())
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};
    use std::time::Duration;
    use tempfile::TempDir;

    fn served(request: Value) -> Value {
        let mut output = Vec::new();
        serve(&mut request.to_string().as_bytes(), &mut output).expect("an answer");
        serde_json::from_slice(&output).expect("json")
    }

    /// The words between `vapor` and `vapord`, for the provider that
    /// needs no sign-in.
    #[test]
    fn one_request_gets_one_answer() {
        let disk = TempDir::new().expect("temp");
        let at = |name: &str| disk.path().join(name).display().to_string();
        std::fs::create_dir(at("Photos")).expect("folder");
        let ask = |look: Value| {
            served(json!({ "provider": "filesystem", "profileId": "default", "look": look }))
        };

        let level = ask(json!({
            "at": "level", "path": disk.path(), "spelling": "exact",
        }));
        assert_eq!(level["answer"], "level");
        assert_eq!(
            level["folders"],
            json!([{ "name": "Photos", "path": at("Photos"), "sameName": 1 }])
        );
        assert_eq!(
            ask(json!({ "at": "folder", "path": at("new"), "spelling": "typed" })),
            json!({ "answer": "folder", "path": at("new"), "state": "new" })
        );
        assert_eq!(
            ask(json!({ "at": "account" })),
            json!({ "answer": "account", "email": null })
        );
        let gone = ask(json!({ "at": "level", "path": at("gone"), "spelling": "exact" }));
        assert_eq!(gone["answer"], "refused");
        assert_eq!(gone["code"], codes::REFUSAL_GONE);

        let unknown = served(json!({
            "provider": "floppy", "profileId": "default", "look": { "at": "account" },
        }));
        assert_eq!(unknown["code"], auth::REFUSAL_INVALID_REQUEST);
        assert!(
            serve(&mut "no request".as_bytes(), &mut Vec::new()).is_err(),
            "and the daemon binary ends with a failure"
        );
    }

    #[test]
    fn a_refusal_of_the_provider_or_the_store_has_the_code_of_its_cause() {
        let provider = |kind| ProviderError {
            kind,
            ..ProviderError::permanent("the reason")
        };
        let code = |error: ProviderError| CloudRefusal::from(error).code;
        for (kind, expected) in [
            (
                ProviderErrorKind::Authentication,
                codes::REFUSAL_SIGN_IN_REQUIRED,
            ),
            (
                ProviderErrorKind::StoreUnavailable,
                auth::REFUSAL_STORE_UNAVAILABLE,
            ),
            (ProviderErrorKind::Transient, codes::REFUSAL_UNREACHABLE),
            (ProviderErrorKind::Permanent, codes::REFUSAL_FAILED),
        ] {
            assert_eq!(code(provider(kind)), expected);
        }
        // A loop of links, a proxy that asks for a sign-in: they stay.
        assert_eq!(
            code(ProviderError::transient("the reason").lasting()),
            codes::REFUSAL_FAILED
        );
        for (wait, seconds) in [
            (Some(Duration::from_millis(200)), Some(1)),
            (Some(Duration::from_secs(90)), Some(90)),
            (Some(Duration::from_secs(999_999_999)), Some(3_600)),
            (None, None),
        ] {
            let refusal = CloudRefusal::from(provider(ProviderErrorKind::RateLimited {
                retry_after: wait,
            }));
            assert_eq!(refusal.code, codes::REFUSAL_RATE_LIMITED);
            assert_eq!(refusal.retry_after_seconds, seconds);
        }
        // No item in the store is a sign-in that is still to be made.
        let none = CloudRefusal::from(SecretStoreError::NotFound("name".to_string()));
        assert_eq!(none.code, codes::REFUSAL_SIGN_IN_REQUIRED);
        let locked = CloudRefusal::from(SecretStoreError::Unavailable("locked".to_string()));
        assert_eq!(locked.code, auth::REFUSAL_STORE_UNAVAILABLE);
    }
}
