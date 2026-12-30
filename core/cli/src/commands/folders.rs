//! `vapor folders list`: the folders of a cloud, one level at a time,
//! for a person who chooses the cloud folder of a profile.

use serde::Serialize;
use vapor_daemon::cloud_look::{CloudAnswer, CloudLook, CloudRefusal, CloudRequest, Spelling};
use vapor_providers::folders::{FolderLevel, ListedFolder};
use vapor_shared::config::VaporConfig;
use vapor_shared::constants::{self, provider as kinds};

use super::auth::{self, Account};
use super::cloud::Ask;
use super::refusal::Refusal;

impl From<Refusal> for CloudRefusal {
    fn from(refusal: Refusal) -> Self {
        Self::new(refusal.code, refusal.message)
    }
}

/// The folder to list, and how its letters came here.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Place {
    pub path: String,
    pub spelling: Spelling,
}

/// One level, with the provider that it is from.
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FoldersReport {
    pub provider: String,
    #[serde(flatten)]
    pub level: FolderLevel,
}

/// The top of what a provider has: My Drive, or the home directory for
/// the disks of this device, where a person looks first.
pub fn top(provider: &str) -> &'static str {
    if provider == kinds::FILESYSTEM {
        "~"
    } else {
        "/"
    }
}

/// Whose folders to list: a profile, one that does not exist yet, or
/// with a provider that has no account nobody.
pub fn whose(
    config: &VaporConfig,
    profile: Option<&str>,
    provider: Option<&str>,
) -> Result<Account, Refusal> {
    if let Some(provider) = provider
        && kinds::ALL.contains(&provider)
        && !kinds::SIGN_IN_REQUIRED.contains(&provider)
    {
        return Ok(Account {
            profile_id: profile
                .unwrap_or(constants::profile::DEFAULT_PROFILE_ID)
                .to_string(),
            provider: provider.to_string(),
        });
    }
    Ok(auth::target(config, profile, provider)?)
}

/// `vapor folders list`. With no place it lists the top.
pub fn list(
    account: Account,
    place: Option<Place>,
    ask: &mut Ask<'_>,
) -> Result<FoldersReport, CloudRefusal> {
    let place = place.unwrap_or_else(|| Place {
        path: top(&account.provider).to_string(),
        spelling: Spelling::Exact,
    });
    let path = super::profiles::full_cloud_path(&account.provider, &place.path);
    let answer = ask(&CloudRequest {
        provider: account.provider.clone(),
        profile_id: account.profile_id,
        look: CloudLook::Level {
            path,
            spelling: place.spelling,
        },
    });
    match answer {
        CloudAnswer::Level(level) => Ok(FoldersReport {
            provider: account.provider,
            level,
        }),
        other => Err(not_the_answer(other)),
    }
}

/// `typed` as the cloud folder of `account`, with the letters of the
/// folders that the cloud has, and why nobody could look when that is
/// so. Two folders with the text are refused.
pub fn as_stored(
    account: &Account,
    typed: String,
    ask: &mut Ask<'_>,
) -> Result<(String, Option<CloudRefusal>), CloudRefusal> {
    // Only a letter outside ASCII has two forms.
    if typed.is_ascii() {
        return Ok((typed, None));
    }
    let answer = ask(&CloudRequest {
        provider: account.provider.clone(),
        profile_id: account.profile_id.clone(),
        look: CloudLook::Folder {
            path: super::profiles::full_cloud_path(&account.provider, &typed),
            spelling: Spelling::Typed,
        },
    });
    match answer {
        CloudAnswer::Folder { path, .. } => Ok((path, None)),
        other => match not_the_answer(other) {
            refusal if refusal.code == constants::folders::REFUSAL_TWO_NAMES => Err(refusal),
            refusal => Ok((typed, Some(refusal))),
        },
    }
}

/// The refusal in an answer, and in one that answers another question.
pub fn not_the_answer(answer: CloudAnswer) -> CloudRefusal {
    match answer {
        CloudAnswer::Refused(refusal) => refusal,
        _ => CloudRefusal::new(
            constants::folders::REFUSAL_FAILED,
            "vapord and vapor are of two builds: install Vapor again",
        ),
    }
}

/// What a person has to know about a folder of a list, next to its
/// name.
pub fn remark(folder: &ListedFolder) -> Option<String> {
    if folder.path.is_none() {
        return Some("Vapor cannot use a folder with this name".to_string());
    }
    (folder.same_name > 1).then(|| {
        format!(
            "{} folders have this name; Vapor uses the one that was made first",
            folder.same_name
        )
    })
}

/// `name` on one line. A folder can have a line break in its name.
pub fn shown(name: &str) -> String {
    name.chars()
        .map(|letter| if letter.is_control() { '?' } else { letter })
        .collect()
}

impl FoldersReport {
    pub fn render_text(&self) -> String {
        let mut text = format!(
            "{} ({})\n",
            shown(&self.level.path),
            kinds::display_name(&self.provider)
        );
        if self.level.folders.is_empty() {
            text.push_str("  no folders\n");
        }
        for folder in &self.level.folders {
            text.push_str(&format!("  {}", shown(&folder.name)));
            if let Some(remark) = remark(folder) {
                text.push_str(&format!("  ({remark})"));
            }
            text.push('\n');
        }
        if self.level.truncated {
            text.push_str("  and more: only a path that is typed reaches them\n");
        }
        text
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// The id of the first profile.
    const FIRST: &str = constants::profile::DEFAULT_PROFILE_ID;

    fn account(provider: &str) -> Account {
        Account {
            profile_id: "default".to_string(),
            provider: provider.to_string(),
        }
    }

    /// The shape of `vapor folders list --json`.
    #[test]
    fn the_json_shape_is_stable() {
        let mut asked = Vec::new();
        let mut ask = |request: &CloudRequest| {
            asked.push(serde_json::to_value(request).expect("json"));
            let level = json!({
                "path": "/Photos",
                "parent": "/",
                "folders": [
                    { "name": "2024", "path": "/Photos/2024", "sameName": 2 },
                    { "name": "in/out", "path": null, "sameName": 1 },
                ],
                "truncated": false,
            });
            CloudAnswer::Level(serde_json::from_value(level).expect("a level"))
        };
        let place = Place {
            path: "/Photos".to_string(),
            spelling: Spelling::Typed,
        };
        let report = list(account("gdrive"), Some(place), &mut ask).expect("a level");
        assert_eq!(
            serde_json::to_value(&report).expect("json"),
            json!({
                "provider": "gdrive",
                "path": "/Photos",
                "parent": "/",
                "folders": [
                    { "name": "2024", "path": "/Photos/2024", "sameName": 2 },
                    { "name": "in/out", "path": null, "sameName": 1 },
                ],
                "truncated": false,
            })
        );
        let text = report.render_text();
        assert!(text.contains("2024  (2 folders have this name"), "{text}");

        for provider in ["gdrive", "filesystem"] {
            list(account(provider), None, &mut ask).expect("a level");
        }
        let look = |path: &str, spelling: &str| json!({ "at": "level", "path": path, "spelling": spelling });
        let looks: Vec<&serde_json::Value> = asked.iter().map(|asked| &asked["look"]).collect();
        assert_eq!(
            looks,
            [
                &look("/Photos", "typed"),
                &look("/", "exact"),
                &look("~", "exact")
            ]
        );
    }

    #[test]
    fn a_look_that_is_refused_keeps_its_code_and_its_wait() {
        let mut ask = |_: &CloudRequest| {
            CloudAnswer::Refused(CloudRefusal {
                retry_after_seconds: Some(30),
                ..CloudRefusal::new(constants::folders::REFUSAL_RATE_LIMITED, "slower")
            })
        };
        let refused = list(account("gdrive"), None, &mut ask).expect_err("refused");
        assert_eq!(
            serde_json::to_value(refused).expect("json"),
            json!({ "code": "rate-limited", "message": "slower", "retryAfterSeconds": 30 })
        );
        // An answer to another question is none.
        let mut other = |_: &CloudRequest| CloudAnswer::Account {
            email: None,
            picture: None,
        };
        let refused = list(account("gdrive"), None, &mut other).expect_err("no level");
        assert_eq!(refused.code, constants::folders::REFUSAL_FAILED);
    }

    #[test]
    fn a_typed_cloud_folder_gets_the_letters_of_the_cloud_when_they_are_known() {
        let typed = "/Cafe\u{301}";
        let mut answer = CloudAnswer::Folder {
            path: "/Caf\u{e9}".to_string(),
            state: vapor_providers::folders::FolderState::Exists,
        };
        let stored = |typed: &str, answer: &CloudAnswer| {
            as_stored(&account("gdrive"), typed.to_string(), &mut |_| {
                answer.clone()
            })
        };
        assert_eq!(stored(typed, &answer), Ok(("/Caf\u{e9}".to_string(), None)));

        let unreachable = CloudRefusal::new(constants::folders::REFUSAL_UNREACHABLE, "offline");
        answer = CloudAnswer::Refused(unreachable.clone());
        assert_eq!(
            stored(typed, &answer),
            Ok((typed.to_string(), Some(unreachable)))
        );
        // Nobody looks for a name that has one form.
        assert_eq!(stored("/Vapor", &answer), Ok(("/Vapor".to_string(), None)));

        let two = CloudRefusal::new(constants::folders::REFUSAL_TWO_NAMES, "two");
        answer = CloudAnswer::Refused(two.clone());
        assert_eq!(stored(typed, &answer), Err(two));
    }

    /// A provider with no account needs no profile, and one with an
    /// account is the one of the profile.
    #[test]
    fn the_folders_are_of_a_profile_or_of_a_provider_with_no_account() {
        let first = VaporConfig {
            provider: "gdrive".to_string(),
            local_root: Some("/tmp/vapor-test".to_string()),
            cloud_root: Some("/Vapor".to_string()),
            ..VaporConfig::default()
        };
        let none = VaporConfig::default();
        let found = |config, profile, provider| {
            whose(config, profile, provider)
                .map(|account| (account.profile_id, account.provider))
                .map_err(|refusal| refusal.code)
        };
        let of = |id: &str, provider: &str| Ok((id.to_string(), provider.to_string()));
        assert_eq!(found(&first, None, None), of(FIRST, "gdrive"));
        assert_eq!(
            found(&first, None, Some("filesystem")),
            of(FIRST, "filesystem")
        );
        assert_eq!(found(&none, None, Some("gdrive")), of(FIRST, "gdrive"));
        assert_eq!(
            found(&first, Some("work"), Some("gdrive")),
            of("work", "gdrive")
        );
        let refused = Err(constants::auth::REFUSAL_INVALID_REQUEST);
        assert_eq!(found(&none, None, None), refused);
        assert_eq!(found(&none, None, Some("floppy")), refused);
    }
}
