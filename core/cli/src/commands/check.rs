//! `vapor profiles check`: what is true of the folders of a profile
//! that is not written yet, and what stops the profile from syncing
//! them. It changes nothing, and it uses the rules that `add` uses.

use std::path::Path;

use serde::Serialize;
use vapor_daemon::cloud_look::{CloudAnswer, CloudLook, CloudRefusal, CloudRequest, Spelling};
use vapor_daemon::profiles::{ResolvedProfile, resolve_profiles};
use vapor_daemon::root_identity::{RootSide, source_of_the_mirror};
use vapor_providers::folders::{DiskFolders, FolderBrowser, FolderState, nothing_is_at};
use vapor_shared::SyncMode;
use vapor_shared::config::VaporConfig;
use vapor_shared::constants::{self, folders as names};

use super::cloud::Ask;
use super::folders::{not_the_answer, shown};
use super::profiles::{self, FolderProblem, ProfilesError};

/// What the profile would be. Each folder can be left out, so a setup
/// that asks step by step checks the one that it has.
#[derive(Clone, Debug, Default)]
pub struct CheckRequest {
    /// The id that the profile has or gets: the profile that has it is
    /// not a neighbour of itself, and the sign-in goes by it. Left out,
    /// the profile is new, and the sign-in is the one of the first
    /// profile.
    pub id: Option<String>,
    /// The name of a new profile. With no `id`, the id comes from it,
    /// and the report gives it.
    pub name: Option<String>,
    /// The ids of the profiles whose removal is not over. An id from
    /// `name` is none of them, because `add` refuses it.
    pub removals: Vec<String>,
    pub provider: Option<String>,
    pub local: Option<String>,
    pub cloud: Option<String>,
    pub mode: Option<String>,
    /// How the letters of `cloud` came here.
    pub spelling: Spelling,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CheckReport {
    /// The id that a new profile with the `name` of the request gets.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub local: Option<FolderCheck>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cloud: Option<FolderCheck>,
    /// Why the profile could not sync with these folders. None: it can.
    pub problems: Vec<FolderProblem>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FolderCheck {
    /// The folder as the daemon resolves it. A cloud folder that was
    /// typed has the letters that the cloud stores.
    pub path: String,
    /// One of `constants::folders::STATE_*`.
    pub state: &'static str,
    /// Why nobody could look at the folder.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub unchecked: Option<CloudRefusal>,
    /// The profiles that have this local folder already. Several can
    /// share one, each with its own cloud.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub shared_with: Vec<String>,
}

pub fn check(
    config: &VaporConfig,
    request: &CheckRequest,
    ask: &mut Ask<'_>,
) -> Result<CheckReport, ProfilesError> {
    // A name that `add` refuses is refused here, before the next steps
    // go by its id. A blank name is no name, as in `add`.
    let name = request
        .name
        .as_deref()
        .filter(|name| !name.trim().is_empty())
        .map(profiles::checked_name)
        .transpose()?;
    let named = match (&request.id, name) {
        (None, Some(name)) => {
            let taken: Vec<String> = resolve_profiles(config)
                .into_iter()
                .map(|profile| profile.id)
                .chain(request.removals.iter().cloned())
                .collect();
            Some(profiles::id_for_name(&name, &taken))
        }
        _ => None,
    };
    let id = request
        .id
        .as_deref()
        .or(named.as_deref())
        .map_or(constants::profile::DEFAULT_PROFILE_ID, str::trim);
    if let Some(problem) = vapor_daemon::profiles::profile_id_problem(id) {
        return Err(ProfilesError::Invalid(problem));
    }
    // The folders of a profile that exists are checked with its own
    // provider and mode, unless the request gives others.
    let own = request.id.as_ref().and_then(|_| {
        resolve_profiles(config)
            .into_iter()
            .find(|profile| profile.id == id)
    });
    let provider = request
        .provider
        .as_deref()
        .or(own.as_ref().map(|profile| profile.provider_kind.trim()))
        .unwrap_or(constants::provider::DEFAULT);
    let provider = profiles::known_provider(provider)?;
    let mode = request
        .mode
        .as_deref()
        .or(own
            .as_ref()
            .map(|profile| profile.scope.sync_mode.as_config_value()))
        .unwrap_or(constants::sync_mode::DEFAULT);
    let mode =
        vapor_daemon::sync_directories::parse_sync_mode(mode).map_err(ProfilesError::Invalid)?;
    let neighbours: Vec<ResolvedProfile> = resolve_profiles(config)
        .into_iter()
        .filter(|profile| request.id.is_none() || profile.id != id)
        .collect();
    let given = |folder: &Option<String>| folder.clone().filter(|path| !path.trim().is_empty());
    let mut problems = Vec::new();
    // The cloud is asked first: it gives the path with its own letters,
    // and the rules compare that one.
    let mut cloud = given(&request.cloud).map(|cloud| {
        let path = profiles::full_cloud_path(&provider, &cloud);
        let answer = ask(&CloudRequest {
            provider: provider.clone(),
            profile_id: id.to_string(),
            look: CloudLook::Folder {
                path: path.clone(),
                spelling: request.spelling,
            },
        });
        let (path, look) = match answer {
            CloudAnswer::Folder { path, state } => (path, Ok(state)),
            other => (path, Err(not_the_answer(other))),
        };
        folder_check(names::CLOUD, path, look, &mut problems)
    });
    let local = given(&request.local).map(|local| {
        let path = profiles::full_path(&local);
        let look = DiskFolders.look_at(&path).map_err(CloudRefusal::from);
        folder_check(names::LOCAL, path, look, &mut problems)
    });
    let checked = profiles::check_folders(
        &neighbours,
        &provider,
        // The rules are for a folder, and log what is none.
        local
            .as_ref()
            .filter(|local| local.state != names::STATE_NOT_A_FOLDER)
            .map(|local| local.path.as_str()),
        cloud.as_ref().map(|cloud| cloud.path.as_str()),
        mode,
    );
    if let Some(cloud) = &mut cloud {
        cloud.path = checked.cloud;
    }
    let mut local = local.map(|mut local| {
        if let Some(path) = checked.local {
            local.shared_with = profiles_with(&neighbours, &path);
            local.path = path.display().to_string();
        }
        local
    });
    problems.extend(checked.problems);
    let mirror = Mirrors {
        neighbours: &neighbours,
        own: own.as_ref(),
    };
    for (side, folder) in [(RootSide::Local, &mut local), (RootSide::Cloud, &mut cloud)] {
        let Some(folder) = folder else { continue };
        let on_this_device = side == RootSide::Local || provider == constants::provider::FILESYSTEM;
        let is_missing = folder.state == names::STATE_NEW
            || folder.state == names::STATE_REFUSED
                && on_this_device
                && nothing_is_at(&folder.path);
        if !is_missing {
            continue;
        }
        if let Some(problem) = mirror.missing_source(side, mode, &provider, &folder.path) {
            folder.state = names::STATE_NEW;
            problems.retain(|refused| {
                (refused.code, refused.folder) != (names::REFUSAL_REFUSED, problem.folder)
            });
            problems.push(problem);
        }
    }
    // One cause can break two rules. The first one is enough to choose
    // another folder.
    let mut seen = Vec::new();
    problems.retain(|problem: &FolderProblem| {
        let key = (problem.folder, problem.code);
        let new = !seen.contains(&key);
        seen.push(key);
        new
    });
    Ok(CheckReport {
        id: named,
        local,
        cloud,
        problems,
    })
}

/// The profiles that decide whether Vapor makes a missing folder of a
/// profile: the profile as it is now, when it exists, and the others.
pub struct Mirrors<'a> {
    pub neighbours: &'a [ResolvedProfile],
    pub own: Option<&'a ResolvedProfile>,
}

impl Mirrors<'_> {
    /// The problem of the folder at `path`, which is not there, when a
    /// mirror copies from it: the one of this profile in `mode`, or the
    /// one of a neighbour with the same local folder. A folder that the
    /// profile has already can be on a disk that is away. It stops no
    /// change of the rest of the profile: the daemon waits for it.
    pub fn missing_source(
        &self,
        side: RootSide,
        mode: SyncMode,
        provider: &str,
        path: &str,
    ) -> Option<FolderProblem> {
        let has_it = self.own.is_some_and(|own| match side {
            RootSide::Local => has_the_local_folder(own, Path::new(path)),
            RootSide::Cloud => own.provider_kind.trim() == provider && own.scope.cloud_root == path,
        });
        if source_of_the_mirror(mode) == Some(side) {
            let has_the_mirror = has_it && self.own.is_some_and(|own| own.scope.sync_mode == mode);
            return (!has_the_mirror).then(|| missing_source(side, mode, path));
        }
        if side == RootSide::Cloud || has_it {
            return None;
        }
        let mirror = self.neighbours.iter().find(|profile| {
            profile.enabled
                && profile.invalid.is_none()
                && source_of_the_mirror(profile.scope.sync_mode) == Some(RootSide::Local)
                && has_the_local_folder(profile, Path::new(path))
        })?;
        Some(FolderProblem {
            code: names::PROBLEM_MISSING,
            folder: names::LOCAL,
            message: format!(
                "{path} does not exist. Profile `{}` is push-only and makes its cloud folder \
                 equal to it, so Vapor does not make it: an empty folder would empty that cloud \
                 folder. Choose another folder, or make this one first.",
                mirror.id
            ),
        })
    }
}

/// The problem of a mirror in `mode` that copies from `side`, where
/// nothing is at `path`.
fn missing_source(side: RootSide, mode: SyncMode, path: &str) -> FolderProblem {
    let (folder, other, choose) = match side {
        RootSide::Local => (names::LOCAL, "the cloud folder", "Choose the folder"),
        RootSide::Cloud => (
            names::CLOUD,
            "the folder on this device",
            "Choose the cloud folder",
        ),
    };
    FolderProblem {
        code: names::PROBLEM_MISSING,
        folder,
        message: format!(
            "{path} does not exist. The mode {} makes {other} equal to it, so Vapor does not make \
             it: an empty folder would empty {other}. {choose} that holds your files, or make this \
             one first.",
            mode.as_config_value()
        ),
    }
}

fn has_the_local_folder(profile: &ResolvedProfile, local: &Path) -> bool {
    profile
        .scope
        .local_root
        .as_deref()
        .is_some_and(|other| vapor_daemon::sync_directories::local_roots_are_one(other, local))
}

fn profiles_with(neighbours: &[ResolvedProfile], local: &std::path::Path) -> Vec<String> {
    neighbours
        .iter()
        .filter(|profile| profile.enabled && profile.invalid.is_none())
        .filter(|profile| has_the_local_folder(profile, local))
        .map(|profile| profile.id.clone())
        .collect()
}

fn state_name(state: FolderState) -> &'static str {
    match state {
        FolderState::Exists => names::STATE_EXISTS,
        FolderState::New => names::STATE_NEW,
        FolderState::NotAFolder => names::STATE_NOT_A_FOLDER,
    }
}

/// What a look at one folder says. A folder that the system refuses and
/// a name that two folders have are problems of the folder. Every other
/// refusal says only that nobody looked.
fn folder_check(
    folder: &'static str,
    path: String,
    look: Result<FolderState, CloudRefusal>,
    problems: &mut Vec<FolderProblem>,
) -> FolderCheck {
    let mut unchecked = None;
    let state = match look {
        Ok(state) => {
            if state == FolderState::NotAFolder {
                problems.push(FolderProblem {
                    code: names::PROBLEM_UNUSABLE,
                    folder,
                    message: format!("{path} is not a folder, or a file is on the way to it"),
                });
            }
            state_name(state)
        }
        Err(refusal) => {
            let problem = [
                (names::REFUSAL_REFUSED, names::STATE_REFUSED),
                (names::REFUSAL_TWO_NAMES, names::STATE_UNCHECKED),
            ]
            .into_iter()
            .find(|(code, _)| *code == refusal.code);
            match problem {
                Some((code, state)) => {
                    problems.push(FolderProblem {
                        code,
                        folder,
                        message: refusal.message,
                    });
                    state
                }
                None => {
                    unchecked = Some(refusal);
                    names::STATE_UNCHECKED
                }
            }
        }
    };
    FolderCheck {
        path,
        state,
        unchecked,
        shared_with: Vec::new(),
    }
}

impl FolderCheck {
    /// The folder as `vapor.json` gets it: as it was given, and a name
    /// with a letter outside ASCII as it is stored.
    pub fn to_write(&self, given: &str) -> String {
        if given.is_ascii() {
            given.to_string()
        } else {
            self.path.clone()
        }
    }

    /// What is true of a folder that the profile can have, for a
    /// person.
    pub fn remark(&self) -> String {
        let path = shown(&self.path);
        if let Some(refusal) = &self.unchecked {
            return format!("{path} was not looked up: {}", refusal.message);
        }
        let mut text = if self.state == names::STATE_NEW {
            format!("{path} is new: Vapor creates it")
        } else {
            format!("{path} exists: Vapor syncs with what is in it")
        };
        if !self.shared_with.is_empty() {
            text.push_str(&format!(
                "; it also syncs with {}",
                self.shared_with.join(", ")
            ));
        }
        text
    }
}

impl CheckReport {
    pub fn render_text(&self) -> String {
        let mut text = String::new();
        if let Some(id) = &self.id {
            text.push_str(&format!("id: {id}\n"));
        }
        for (name, folder) in [
            ("on this device", &self.local),
            ("in the cloud", &self.cloud),
        ] {
            let Some(folder) = folder else { continue };
            text.push_str(&format!("{name}: {}\n", shown(&folder.path)));
            text.push_str(&format!("  {}", folder.state));
            if let Some(refusal) = &folder.unchecked {
                text.push_str(&format!(": {}", refusal.message));
            }
            if !folder.shared_with.is_empty() {
                text.push_str(&format!(
                    "; it also syncs with {}",
                    folder.shared_with.join(", ")
                ));
            }
            text.push('\n');
        }
        for problem in &self.problems {
            text.push_str(&format!("problem: {}\n", problem.message));
        }
        if self.problems.is_empty() {
            text.push_str("no problem\n");
        }
        text
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use tempfile::TempDir;

    /// The id of the first profile.
    const FIRST: &str = constants::profile::DEFAULT_PROFILE_ID;

    /// A cloud in which each look ends in `answer`.
    fn cloud(
        answer: Result<FolderState, &'static str>,
    ) -> impl FnMut(&CloudRequest) -> CloudAnswer {
        move |request| {
            let CloudLook::Folder { path, .. } = &request.look else {
                panic!("a check looks at a folder: {request:?}");
            };
            match answer {
                Ok(state) => CloudAnswer::Folder {
                    path: path.clone(),
                    state,
                },
                Err(code) => CloudAnswer::Refused(CloudRefusal::new(code, "the reason")),
            }
        }
    }

    fn request(local: Option<&str>, cloud: Option<&str>) -> CheckRequest {
        CheckRequest {
            provider: Some("gdrive".to_string()),
            local: local.map(str::to_string),
            cloud: cloud.map(str::to_string),
            ..CheckRequest::default()
        }
    }

    /// The shape of `vapor profiles check --json`, with each folder
    /// alone and both.
    #[test]
    fn the_json_shape_is_stable() {
        let temp = TempDir::new().expect("temp");
        let local = temp.path().join("new").display().to_string();
        let none = VaporConfig::default();
        let shape = |request: &CheckRequest, answer| {
            let report = check(&none, request, &mut cloud(answer)).expect("a report");
            serde_json::to_value(report).expect("json")
        };
        assert_eq!(
            shape(
                &request(Some(&local), Some("/Vapor")),
                Ok(FolderState::Exists)
            ),
            json!({
                "local": { "path": local, "state": "new" },
                "cloud": { "path": "/Vapor", "state": "exists" },
                "problems": [],
            })
        );
        assert_eq!(
            shape(
                &request(None, Some("/Vapor")),
                Err(names::REFUSAL_UNREACHABLE)
            ),
            json!({
                "cloud": {
                    "path": "/Vapor",
                    "state": "unchecked",
                    "unchecked": { "code": "unreachable", "message": "the reason" },
                },
                "problems": [],
            })
        );
        assert_eq!(
            shape(&request(Some(&local), None), Ok(FolderState::New)),
            json!({ "local": { "path": local, "state": "new" }, "problems": [] })
        );
    }

    /// Vapor makes a folder that is not there, but not the one that a
    /// mirror copies from: that one would be empty.
    #[test]
    fn a_folder_that_a_mirror_copies_from_has_to_exist() {
        let temp = TempDir::new().expect("temp");
        let there = temp.path().display().to_string();
        let new = temp.path().join("new").display().to_string();
        let source = |folder| Some((names::PROBLEM_MISSING, folder));
        for (mode, local, cloud_state, problem) in [
            ("push-only", &new, FolderState::New, source(names::LOCAL)),
            ("push-only", &there, FolderState::New, None),
            ("pull-only", &new, FolderState::New, source(names::CLOUD)),
            ("pull-only", &new, FolderState::Exists, None),
            ("two-way", &new, FolderState::New, None),
        ] {
            let request = CheckRequest {
                mode: Some(mode.to_string()),
                ..request(Some(local), Some("/Vapor"))
            };
            let report = check(
                &VaporConfig::default(),
                &request,
                &mut cloud(Ok(cloud_state)),
            )
            .expect("a report");
            let found = report
                .problems
                .first()
                .map(|problem| (problem.code, problem.folder));
            assert_eq!(found, problem, "{mode} {local} {cloud_state:?}");
        }
    }

    /// Nobody may make a folder where a disk is not connected, so a look
    /// there is refused. Where the profile copies from the folder, it is
    /// one that is missing.
    #[cfg(unix)]
    #[test]
    fn a_source_on_a_disk_that_is_away_is_missing_and_not_refused() {
        use std::os::unix::fs::PermissionsExt;
        let temp = TempDir::new().expect("temp");
        let volumes = temp.path().join("volumes");
        std::fs::create_dir(&volumes).expect("folder");
        std::fs::set_permissions(&volumes, std::fs::Permissions::from_mode(0o555)).expect("lock");
        if std::fs::create_dir(volumes.join("probe")).is_ok() {
            // Permissions do not stop this user.
            return;
        }
        let away = volumes.join("disk/Photos").display().to_string();
        for (mode, state, code) in [
            ("push-only", names::STATE_NEW, names::PROBLEM_MISSING),
            ("two-way", names::STATE_REFUSED, names::REFUSAL_REFUSED),
        ] {
            let request = CheckRequest {
                mode: Some(mode.to_string()),
                ..request(Some(&away), None)
            };
            let report = check(
                &VaporConfig::default(),
                &request,
                &mut cloud(Ok(FolderState::New)),
            )
            .expect("a report");
            assert_eq!(report.local.expect("local").state, state, "{mode}");
            let codes: Vec<&str> = report.problems.iter().map(|found| found.code).collect();
            assert_eq!(codes, [code], "{mode}");
        }
        std::fs::set_permissions(&volumes, std::fs::Permissions::from_mode(0o755)).expect("unlock");
    }

    /// Another profile copies from the missing folder, so Vapor does not
    /// make it for this one either, whatever its mode.
    #[test]
    fn a_missing_folder_that_a_neighbour_copies_from_names_the_neighbour() {
        let temp = TempDir::new().expect("temp");
        let at = |name: &str| temp.path().join(name).display().to_string();
        let config = |enabled: bool| VaporConfig {
            profiles: vec![vapor_shared::config::ProfileConfig {
                id: "copy".to_string(),
                enabled: Some(enabled),
                local_root: Some(at("shared")),
                cloud_root: Some(at("backup")),
                sync_mode: Some("push-only".to_string()),
                ..Default::default()
            }],
            ..VaporConfig::default()
        };
        let found = |enabled: bool| {
            let request = CheckRequest {
                id: Some("home".to_string()),
                ..request(Some(&at("shared")), Some(&at("cloud")))
            };
            check(&config(enabled), &request, &mut cloud(Ok(FolderState::New)))
                .expect("a report")
                .problems
        };
        let problems = found(true);
        assert_eq!(problems.len(), 1, "{problems:?}");
        assert_eq!(problems[0].code, names::PROBLEM_MISSING);
        assert_eq!(problems[0].folder, names::LOCAL);
        assert!(problems[0].message.contains("`copy`"), "{problems:?}");
        assert!(found(false).is_empty());
        std::fs::create_dir(at("shared")).expect("folder");
        assert!(found(true).is_empty());
    }

    /// The disk with the source of a mirror can be away while the user
    /// changes the other folder. The source at another path, or in
    /// another cloud, is a new one.
    #[test]
    fn a_source_that_the_profile_has_already_can_be_away() {
        let temp = TempDir::new().expect("temp");
        let at = |name: &str| temp.path().join(name).display().to_string();
        let (away, other) = (at("away"), at("other"));
        for (mode, provider, local, cloud_folder, problem) in [
            ("push-only", "filesystem", &away, &other, None),
            ("push-only", "filesystem", &other, &away, Some(names::LOCAL)),
            ("pull-only", "filesystem", &other, &away, None),
            ("pull-only", "filesystem", &away, &other, Some(names::CLOUD)),
            ("pull-only", "gdrive", &other, &away, Some(names::CLOUD)),
        ] {
            let mut config = VaporConfig {
                local_root: Some(away.clone()),
                cloud_root: Some(at("cloud")),
                ..VaporConfig::default()
            };
            if mode == "pull-only" {
                config.local_root = Some(at("here"));
                config.cloud_root = Some(away.clone());
            }
            config.sync_mode = mode.to_string();
            let request = CheckRequest {
                id: Some(constants::profile::DEFAULT_PROFILE_ID.to_string()),
                provider: Some(provider.to_string()),
                ..request(Some(local), Some(cloud_folder))
            };
            let report =
                check(&config, &request, &mut cloud(Ok(FolderState::New))).expect("a report");
            let found = report.problems.first().map(|problem| problem.folder);
            assert_eq!(found, problem, "{mode} {provider} {:?}", report.problems);
        }
    }

    #[test]
    fn what_a_look_finds_is_a_state_and_a_problem_when_no_profile_can_have_it() {
        for (answer, state, problem) in [
            (Ok(FolderState::New), "new", None),
            (
                Ok(FolderState::NotAFolder),
                "not-a-folder",
                Some("folder-unusable"),
            ),
            (
                Err(names::REFUSAL_REFUSED),
                "refused",
                Some("folder-refused"),
            ),
            (
                Err(names::REFUSAL_TWO_NAMES),
                "unchecked",
                Some("folder-ambiguous"),
            ),
            (Err(names::REFUSAL_SIGN_IN_REQUIRED), "unchecked", None),
        ] {
            let report = check(
                &VaporConfig::default(),
                &request(None, Some("/Vapor")),
                &mut cloud(answer),
            )
            .expect("a report");
            let codes: Vec<&str> = report.problems.iter().map(|found| found.code).collect();
            assert_eq!(codes, Vec::from_iter(problem), "{answer:?}");
            let found = report.cloud.expect("the cloud folder");
            assert_eq!(found.state, state, "{answer:?}");
            assert_eq!(
                found.unchecked.is_some(),
                state == "unchecked" && problem.is_none()
            );
        }
    }

    /// The rules of `add` next to a profile that exists, each with the
    /// folder to choose again.
    #[test]
    fn the_folders_are_judged_next_to_the_profiles_that_exist() {
        let temp = TempDir::new().expect("temp");
        let at = |name: &str| temp.path().join(name).display().to_string();
        std::fs::create_dir_all(at("first/inside")).expect("folders");
        let config = VaporConfig {
            provider: "filesystem".to_string(),
            local_root: Some(at("first")),
            cloud_root: Some(at("cloud")),
            ..VaporConfig::default()
        };
        let (first, inside, free) = (at("first"), at("first/inside"), at("free"));
        let (own, others) = (at("free/cloud"), at("cloud/inside"));
        let judged = |id: Option<&str>, local: &str, folder: Option<&str>, mode: &str| {
            let request = CheckRequest {
                id: id.map(str::to_string),
                provider: Some("filesystem".to_string()),
                mode: Some(mode.to_string()),
                ..request(Some(local), folder)
            };
            let report = check(&config, &request, &mut cloud(Ok(FolderState::New)));
            let report = report.expect("a report");
            let problems: Vec<(&str, &str)> = report
                .problems
                .iter()
                .map(|problem| (problem.folder, problem.code))
                .collect();
            (problems, report.local.expect("local").shared_with)
        };
        let none: Vec<String> = Vec::new();
        let default = vec![FIRST.to_string()];
        for (id, local, folder, mode, problems, shared_with) in [
            (None, &free, None, "two-way", vec![], &none),
            // One local folder with two clouds is no problem.
            (None, &first, None, "two-way", vec![], &default),
            (
                None,
                &first,
                None,
                "pull-only",
                vec![("local", "folder-shared")],
                &default,
            ),
            (
                None,
                &inside,
                None,
                "two-way",
                vec![("local", "folder-overlap")],
                &none,
            ),
            // Another folder on either side ends it.
            (
                None,
                &free,
                Some(&own),
                "two-way",
                vec![("local", "folder-overlap"), ("cloud", "folder-overlap")],
                &none,
            ),
            (
                None,
                &first,
                Some(&others),
                "two-way",
                vec![("cloud", "folder-shared")],
                &default,
            ),
            // The profile that has the folders is no neighbour of
            // itself.
            (Some(FIRST), &inside, None, "two-way", vec![], &none),
        ] {
            assert_eq!(
                judged(id, local, folder.map(String::as_str), mode),
                (problems, shared_with.clone()),
                "{local} {folder:?} {mode}"
            );
        }
    }

    /// A profile syncs a folder inside an account, never the account.
    #[test]
    fn the_top_of_a_cloud_account_is_no_folder_of_a_profile() {
        let none = VaporConfig::default();
        for (path, problems) in [
            ("/", vec![("cloud", "folder-unusable")]),
            ("/Vapor", vec![]),
        ] {
            let report = check(
                &none,
                &request(None, Some(path)),
                &mut cloud(Ok(FolderState::New)),
            )
            .expect("a report");
            let found: Vec<(&str, &str)> = report
                .problems
                .iter()
                .map(|problem| (problem.folder, problem.code))
                .collect();
            assert_eq!(found, problems, "{path}");
        }
    }

    /// "Add Profile" names the profile first, and its id comes from the
    /// name: the sign-in and the folder list of the next steps go by it.
    #[test]
    fn a_name_with_no_id_gives_the_id_that_the_new_profile_gets() {
        let config = VaporConfig {
            profiles: vec![vapor_shared::config::ProfileConfig {
                id: "work-files".to_string(),
                local_root: Some("/tmp/work".to_string()),
                cloud_root: Some("/Work".to_string()),
                ..Default::default()
            }],
            ..VaporConfig::default()
        };
        let named_next_to = |name: &str, id: Option<&str>, removals: &[&str]| {
            let mut signed_in_as = Vec::new();
            let request = CheckRequest {
                id: id.map(str::to_string),
                name: Some(name.to_string()),
                removals: removals.iter().map(|id| id.to_string()).collect(),
                ..request(None, Some("/Photos"))
            };
            let checked = check(&config, &request, &mut |look: &CloudRequest| {
                signed_in_as.push(look.profile_id.clone());
                cloud(Ok(FolderState::New))(look)
            });
            checked.map(|report| (report.id, signed_in_as))
        };
        let named = |name: &str, id: Option<&str>| named_next_to(name, id, &[]).expect("a report");
        let id = |text: &str| Some(text.to_string());
        assert_eq!(
            named("Photos 2024", None),
            (id("photos-2024"), vec!["photos-2024".to_string()])
        );
        assert_eq!(
            named("  Work Files ", None).0,
            id("profile-2"),
            "the id is taken"
        );
        assert_eq!(named("Café", None).0, id("caf"));
        // `add` refuses the id of a removal that is not over.
        assert_eq!(
            named_next_to("Photos", None, &["photos"])
                .expect("a report")
                .0,
            id("profile-3")
        );
        // A blank name is no name, as in `add`.
        for name in ["", "  "] {
            assert_eq!(
                named_next_to(name, None, &[]).expect("a report").0,
                None,
                "{name:?}"
            );
        }
        // And a name that it refuses.
        for name in ["Two\nlines", "A\ttab"] {
            assert!(
                matches!(
                    named_next_to(name, None, &[]),
                    Err(ProfilesError::Invalid(_))
                ),
                "{name:?}"
            );
        }
        assert_eq!(
            named("Photos", Some("mine")),
            (None, vec!["mine".to_string()]),
            "an id that the request gives stays, and the report repeats none"
        );

        let report = check(
            &config,
            &CheckRequest {
                name: Some("Photos".to_string()),
                ..CheckRequest::default()
            },
            &mut cloud(Ok(FolderState::New)),
        )
        .expect("a report");
        assert_eq!(
            serde_json::to_value(report).expect("json"),
            json!({ "id": "photos", "problems": [] })
        );
    }

    #[test]
    fn a_value_that_is_none_of_the_choices_is_refused() {
        for request in [
            CheckRequest {
                provider: Some("floppy".to_string()),
                ..CheckRequest::default()
            },
            CheckRequest {
                mode: Some("sideways".to_string()),
                ..CheckRequest::default()
            },
            CheckRequest {
                id: Some("Not An Id".to_string()),
                ..CheckRequest::default()
            },
        ] {
            let refused = check(
                &VaporConfig::default(),
                &request,
                &mut cloud(Ok(FolderState::New)),
            )
            .expect_err("no such value");
            let refused = super::super::refusal::Refusal::from(refused);
            assert_eq!(refused.code, constants::auth::REFUSAL_INVALID_REQUEST);
        }
    }
}
