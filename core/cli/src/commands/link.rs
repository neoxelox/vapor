//! `vapor profiles link`: the web page of the cloud folder of a profile. The
//! link holds the id of the folder, so it is an answer to a person and goes
//! into no status.

use std::path::Path;

use serde::Serialize;
use vapor_daemon::profile_removal;
use vapor_daemon::profiles::resolve_profiles;
use vapor_daemon::root_identity::stored_cloud_identity_at;
use vapor_shared::constants;

use super::profiles::{ProfileStorage, ProfilesError};
use super::refusal::{Refusal, unreadable_configuration};

#[derive(Debug, Serialize)]
pub struct ProfileLink {
    pub id: String,
    pub link: String,
}

/// It reads the state of this device and asks no provider.
pub fn link(
    config_path: &Path,
    storage: &ProfileStorage,
    id: &str,
) -> Result<ProfileLink, Refusal> {
    let load = vapor_shared::config::load_from(config_path);
    if let Some(refusal) = unreadable_configuration(&load) {
        return Err(refusal);
    }
    let profiles = resolve_profiles(&load.config);
    let Some(profile) = profiles.iter().find(|profile| profile.id == id) else {
        return Err(Refusal::from(ProfilesError::UnknownProfile {
            requested: id.to_string(),
            known: profiles.into_iter().map(|profile| profile.id).collect(),
        }));
    };
    // What this device knows of the folder belongs to the profile that goes.
    if profile_removal::is_open(&storage.state, &load, id) {
        return Err(Refusal::from(ProfilesError::RemovalOpen(id.to_string())));
    }
    let no_link = |message: String| Refusal {
        code: constants::profile::REFUSED_NO_LINK,
        message,
    };
    let kind = &profile.provider_kind;
    if kind == constants::provider::FILESYSTEM {
        return Err(no_link(format!(
            "the cloud folder of profile '{id}' is a folder on a disk, and it has no link"
        )));
    }
    let database = vapor_shared::runtime_paths::profile_database_path_in(&storage.state, id);
    stored_cloud_identity_at(&database, kind, &profile.scope.cloud_root)
        .map_err(|message| Refusal {
            code: constants::profile::REFUSED_FAILED,
            message,
        })?
        .and_then(|identity| vapor_providers::web_link(kind, &identity))
        .map(|link| ProfileLink {
            id: id.to_string(),
            link,
        })
        .ok_or_else(|| {
            no_link(format!(
                "Vapor does not know the cloud folder of profile '{id}' yet, so it has no link"
            ))
        })
}

#[cfg(test)]
mod tests {
    use std::time::SystemTime;

    use tempfile::TempDir;
    use vapor_daemon::root_identity::adopt_cloud_on;
    use vapor_daemon::state_db::DurableStateDb;

    use super::*;

    /// A runtime directory with a profile on Google Drive and one on a disk.
    fn install() -> (TempDir, std::path::PathBuf, ProfileStorage) {
        let temp = TempDir::new().expect("temp dir");
        let path = temp.path().join("vapor.json");
        let folder = |name: &str| temp.path().join(name).display().to_string();
        let config = serde_json::json!({"profiles": [
            {"id": "drive", "provider": "gdrive", "localRoot": folder("a"), "cloudRoot": "/Vapor"},
            {"id": "disk", "provider": "filesystem", "localRoot": folder("b"),
             "cloudRoot": folder("c")},
        ]});
        std::fs::write(&path, config.to_string()).expect("vapor.json");
        let storage = ProfileStorage {
            state: temp.path().join("state"),
            trash: temp.path().join("trash"),
        };
        (temp, path, storage)
    }

    fn adopt(storage: &ProfileStorage, cloud_root: &str, identity: &str) {
        let database =
            vapor_shared::runtime_paths::profile_database_path_in(&storage.state, "drive");
        std::fs::create_dir_all(database.parent().expect("a folder")).expect("folder");
        let mut state_db = DurableStateDb::open(&database).expect("the database");
        let now = SystemTime::now();
        adopt_cloud_on(
            &mut state_db,
            "gdrive",
            cloud_root,
            identity,
            &Default::default(),
            None,
            now,
        )
        .expect("adopt");
    }

    #[test]
    fn the_link_is_the_page_of_the_folder_that_the_profile_adopted() {
        let (_temp, path, storage) = install();
        adopt(&storage, "/Vapor", "1AbC-d_9");
        let answer = link(&path, &storage, "drive").expect("a link");
        assert_eq!(
            serde_json::to_value(&answer).expect("json"),
            serde_json::json!({
                "id": "drive", "link": "https://drive.google.com/drive/folders/1AbC-d_9"
            })
        );
    }

    #[test]
    fn a_profile_with_no_page_says_why_and_never_names_an_id() {
        let (_temp, path, storage) = install();
        let refused = |id: &str| link(&path, &storage, id).expect_err("no link");
        let not_yet = refused("drive");
        assert_eq!(not_yet.code, constants::profile::REFUSED_NO_LINK);
        assert!(not_yet.message.contains("does not know"), "{not_yet:?}");
        let disk = refused("disk");
        assert_eq!(disk.code, constants::profile::REFUSED_NO_LINK);
        assert!(disk.message.contains("on a disk"), "{disk:?}");
        assert_eq!(refused("none").code, constants::profile::REFUSED_UNKNOWN);

        // The user set another folder, and Vapor did not adopt it yet.
        adopt(&storage, "/Before", "1AbC-d_9");
        let elsewhere = refused("drive");
        assert!(!elsewhere.message.contains("1AbC"), "{elsewhere:?}");
        // What is no id makes no link.
        adopt(&storage, "/Vapor", "1/../x?y");
        assert!(!refused("drive").message.contains("1/.."));
    }

    #[test]
    fn there_is_no_link_while_a_question_asks_about_the_cloud_folder() {
        use vapor_daemon::root_identity::{FoundFolder, RootSide};
        use vapor_daemon::state_db::DecisionScope;
        let (_temp, path, storage) = install();
        adopt(&storage, "/Vapor", "1AbC-d_9");
        let database =
            vapor_shared::runtime_paths::profile_database_path_in(&storage.state, "drive");
        let ask = |side: RootSide| {
            let found = FoundFolder::with_identity(Some("1Other".to_string()));
            DurableStateDb::open(&database)
                .expect("the database")
                .create_decision(
                    constants::decision::KIND_ROOT_REPLACED,
                    DecisionScope::Profile,
                    None,
                    "Another folder is there. Use it?",
                    &[],
                    &found.evidence(side, "/Vapor"),
                    SystemTime::now(),
                )
                .expect("the question")
        };
        ask(RootSide::Local);
        link(&path, &storage, "drive").expect("a question about the other folder");
        ask(RootSide::Cloud);
        let refused = link(&path, &storage, "drive").expect_err("no link");
        assert_eq!(refused.code, constants::profile::REFUSED_NO_LINK);
        assert!(!refused.message.contains('1'), "{refused:?}");
    }

    /// A profile was removed and made again under its id, and its old state is
    /// still there.
    #[test]
    fn there_is_no_link_while_the_removal_of_a_profile_with_this_id_is_not_over() {
        let (_temp, path, storage) = install();
        adopt(&storage, "/Vapor", "1AbC-d_9");
        let order = profile_removal::RemovalOrder {
            profile_id: "drive".to_string(),
            committed: true,
            ..Default::default()
        };
        profile_removal::write_order(&storage.state, &order).expect("order");
        let refused = link(&path, &storage, "drive").expect_err("no link");
        assert_eq!(refused.code, constants::profile::REFUSED_REMOVAL_OPEN);
        assert!(!refused.message.contains("1AbC"), "{refused:?}");
    }

    #[test]
    fn a_database_that_cannot_be_read_is_not_a_folder_that_nobody_reached() {
        let (_temp, path, storage) = install();
        let database =
            vapor_shared::runtime_paths::profile_database_path_in(&storage.state, "drive");
        std::fs::create_dir_all(database.parent().expect("a folder")).expect("folder");
        std::fs::write(&database, b"no database, and longer than its header is").expect("file");
        let refused = link(&path, &storage, "drive").expect_err("no link");
        assert_eq!(
            refused.code,
            constants::profile::REFUSED_FAILED,
            "{refused:?}"
        );
    }
}
