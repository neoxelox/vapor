//! The choice of a folder on a terminal: the folders of one place, a
//! row for each, and an answer that opens one, goes up, or takes one.
//! A setup uses it for the folder on this device and for the one in the
//! cloud.
//!
//! It makes nothing. A new folder is a path, and the daemon makes the
//! folder when the profile starts. One that a mirror copies from has to
//! exist: the daemon does not make it.

use std::io;
use std::path::Path;

use vapor_daemon::cloud_look::{CloudRefusal, Spelling};
use vapor_daemon::root_identity::{RootSide, source_of_the_mirror};
use vapor_providers::folders::{DiskFolders, FolderBrowser, FolderLevel};
use vapor_shared::config::VaporConfig;
use vapor_shared::constants::{self, filtering, folders as names, provider as kinds};
use vapor_shared::paths::stored_name;

use super::auth::Account;
use super::check::{self, CheckRequest};
use super::cloud::Ask;
use super::folders::{self, Place, remark, shown};
use super::profiles::{ProfilesError, Prompter};

/// How many folders are shown at one time.
const PAGE: usize = 20;

const HELP: &str = "A number opens a folder, `.` takes the open one, `..` goes up, and `n` is a \
                    new folder in it. Or type a whole path, or a part of a name.";

/// [`HELP`] for the folder that a mirror copies from: it has to exist.
const HELP_FOR_A_SOURCE: &str = "A number opens a folder, `.` takes the open one, and `..` goes \
                                 up. Or type a whole path, or a part of a name.";

/// A folder that the profile can have.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Chosen {
    /// The path to write for the profile.
    pub path: String,
    /// What is true of the folder, for a person.
    pub remark: String,
}

/// Asks for the folder on this device.
pub fn local_folder(
    prompter: &mut dyn Prompter,
    config: &VaporConfig,
    profile: &CheckRequest,
    ask: &mut Ask<'_>,
) -> Result<Chosen, ProfilesError> {
    let mut places = Places {
        config,
        profile,
        side: names::LOCAL,
        provider: kinds::FILESYSTEM,
        ask,
    };
    choose(
        prompter,
        "Folder on this device",
        filtering::DEFAULT_LOCAL_ROOT,
        &mut places,
    )
}

/// Asks for the folder in the cloud, when the one on this device is in
/// `profile` already.
pub fn cloud_folder(
    prompter: &mut dyn Prompter,
    config: &VaporConfig,
    profile: &CheckRequest,
    ask: &mut Ask<'_>,
) -> Result<Chosen, ProfilesError> {
    let provider = profile.provider.as_deref().unwrap_or(kinds::DEFAULT);
    let mut places = Places {
        config,
        profile,
        side: names::CLOUD,
        provider,
        ask,
    };
    choose(
        prompter,
        "Folder in the cloud",
        filtering::default_cloud_root(provider),
        &mut places,
    )
}

/// Asks once more for the folder that the mode of `profile` copies from,
/// when nothing is at its path. A setup asks for the mode after the
/// folders, and only the mode says that this folder has to exist. Gives
/// the side of the folder with what was chosen in its place.
pub fn source_folder_again(
    prompter: &mut dyn Prompter,
    config: &VaporConfig,
    profile: &CheckRequest,
    ask: &mut Ask<'_>,
) -> Result<Option<(RootSide, Chosen)>, ProfilesError> {
    let mode = profile.mode.as_deref().unwrap_or_default();
    let mode =
        vapor_daemon::sync_directories::parse_sync_mode(mode).map_err(ProfilesError::Invalid)?;
    let Some(side) = source_of_the_mirror(mode) else {
        return Ok(None);
    };
    let mut alone = profile.clone();
    match side {
        RootSide::Local => alone.cloud = None,
        RootSide::Cloud => alone.local = None,
    }
    let Some(problem) = check::check(config, &alone, ask)?
        .problems
        .into_iter()
        .find(|problem| problem.code == names::PROBLEM_MISSING)
    else {
        return Ok(None);
    };
    prompter.show(&problem.message);
    let chosen = match side {
        RootSide::Local => local_folder(prompter, config, profile, ask)?,
        RootSide::Cloud => cloud_folder(prompter, config, profile, ask)?,
    };
    Ok(Some((side, chosen)))
}

/// The folders to choose from, on this device or in the cloud.
struct Places<'a, 'b> {
    config: &'a VaporConfig,
    /// What is known of the profile. A folder is checked next to it.
    profile: &'a CheckRequest,
    side: &'static str,
    provider: &'a str,
    ask: &'a mut Ask<'b>,
}

impl Places<'_, '_> {
    /// The folders in the folder at `path`.
    fn level(&mut self, path: &str) -> Result<FolderLevel, CloudRefusal> {
        if self.side == names::LOCAL {
            return Ok(DiskFolders.folders_in(path)?);
        }
        let account = Account {
            profile_id: self.profile_id().to_string(),
            provider: self.provider.to_string(),
        };
        let place = Place {
            path: path.to_string(),
            spelling: Spelling::Exact,
        };
        Ok(folders::list(account, Some(place), self.ask)?.level)
    }

    fn profile_id(&self) -> &str {
        self.profile
            .id
            .as_deref()
            .unwrap_or(constants::profile::DEFAULT_PROFILE_ID)
    }

    /// The folder at `path`, or why the profile cannot have it. A
    /// request that no folder makes whole, such as an id that is none,
    /// is an error.
    fn judge(
        &mut self,
        path: &str,
        spelling: Spelling,
    ) -> Result<Result<Chosen, String>, ProfilesError> {
        let mut request = self.profile.clone();
        let mut path = path.to_string();
        if self.side == names::LOCAL {
            if spelling == Spelling::Typed && !path.is_ascii() {
                match DiskFolders.as_stored(&path) {
                    Ok(stored) => path = stored,
                    Err(error) => return Ok(Err(error.to_string())),
                }
            }
            request.local = Some(path.clone());
            // Only a cloud folder on this device can overlap a local
            // one, so no other cloud is asked.
            let provider = request.provider.as_deref().unwrap_or(kinds::DEFAULT);
            if provider != kinds::FILESYSTEM {
                request.cloud = None;
            }
        } else {
            request.cloud = Some(path.clone());
            request.spelling = spelling;
        }
        let report = check::check(self.config, &request, self.ask)?;
        let folder = if self.side == names::LOCAL {
            report.local
        } else {
            report.cloud
        };
        let problem = report
            .problems
            .into_iter()
            .find(|problem| problem.folder == self.side);
        Ok(match (folder, problem) {
            (Some(folder), None) => Ok(Chosen {
                path: folder.to_write(&path),
                remark: folder.remark(),
            }),
            (_, Some(problem)) => Err(problem.message),
            (None, None) => Err("Write the path of a folder.".to_string()),
        })
    }

    /// Whether the mode of the profile, when it is known, copies from the
    /// folder that is asked for.
    fn is_the_source(&self) -> bool {
        let mode = self.profile.mode.as_deref().unwrap_or_default();
        vapor_daemon::sync_directories::parse_sync_mode(mode)
            .ok()
            .and_then(source_of_the_mirror)
            .is_some_and(|side| side.label() == self.side)
    }

    /// Whether `text` is a whole path here.
    fn is_path(&self, text: &str) -> bool {
        text.starts_with('/')
            || self.provider == kinds::FILESYSTEM
                && (text == "~" || text.starts_with("~/") || Path::new(text).is_absolute())
    }

    /// The folder `name` in the folder at `path`.
    fn join(&self, path: &str, name: &str) -> String {
        if self.provider == kinds::FILESYSTEM {
            return Path::new(path).join(name).display().to_string();
        }
        format!("{}/{name}", path.trim_end_matches('/'))
    }
}

/// The level that is open, and the first of its rows on the screen.
struct Open {
    level: FolderLevel,
    from: usize,
}

/// Asks until a folder is taken that the profile can have. `suggestion`
/// is what an empty answer takes, until a folder is opened.
fn choose(
    prompter: &mut dyn Prompter,
    question: &str,
    suggestion: &str,
    places: &mut Places<'_, '_>,
) -> Result<Chosen, ProfilesError> {
    let top = folders::top(places.provider);
    let mut suggestion = suggestion.to_string();
    let mut open = enter(top, prompter, places);
    prompter.show(if places.is_the_source() {
        HELP_FOR_A_SOURCE
    } else {
        HELP
    });
    loop {
        let answer = prompter.ask(question, &suggestion)?;
        let next = if answer == suggestion {
            Next::Take(answer, Spelling::Exact)
        } else {
            match &mut open {
                _ if places.is_path(answer.trim()) => {
                    Next::Take(answer.trim().to_string(), Spelling::Typed)
                }
                Some(open) => read(answer.trim(), open, prompter, places)?,
                // With no list, each other answer tries for one again.
                None => {
                    open = enter(top, prompter, places);
                    continue;
                }
            }
        };
        match next {
            Next::Take(path, spelling) => match places.judge(&path, spelling)? {
                Ok(chosen) => {
                    prompter.show(&chosen.remark);
                    return Ok(chosen);
                }
                Err(reason) => prompter.show(&reason),
            },
            Next::Open(path) => {
                if let Some(opened) = enter(&path, prompter, places) {
                    suggestion.clone_from(&opened.level.path);
                    open = Some(opened);
                }
            }
            Next::Show(text) => prompter.show(&text),
        }
    }
}

/// What an answer asks for.
enum Next {
    Take(String, Spelling),
    Open(String),
    Show(String),
}

/// Reads an answer that is about the open list.
fn read(
    answer: &str,
    open: &mut Open,
    prompter: &mut dyn Prompter,
    places: &Places<'_, '_>,
) -> io::Result<Next> {
    let level = &open.level;
    Ok(match answer {
        "." => Next::Take(level.path.clone(), Spelling::Exact),
        ".." => match &level.parent {
            Some(above) => Next::Open(above.clone()),
            None => Next::Show("This is the top.".to_string()),
        },
        "m" => {
            let next = open.from + PAGE;
            open.from = if next < level.folders.len() { next } else { 0 };
            Next::Show(page(open))
        }
        "n" if !places.is_the_source() => {
            let name = prompter.ask("Name of the new folder", NEW_FOLDER)?;
            let name = name.trim();
            if name.contains(['/', std::path::MAIN_SEPARATOR]) || [".", ".."].contains(&name) {
                return Ok(Next::Show("The name of a folder has no `/`.".to_string()));
            }
            // The list can have the name, with an accent in its other
            // form.
            let listed = level.folders.iter().map(|folder| folder.name.as_str());
            match stored_name(name, listed) {
                Ok(stored) => {
                    let path = places.join(&level.path, stored.unwrap_or(name));
                    Next::Take(path, Spelling::Exact)
                }
                Err(names) => Next::Show(format!("{names}; choose the folder from the list")),
            }
        }
        text => {
            let row = text
                .parse::<usize>()
                .ok()
                .and_then(|number| level.folders.get(number.checked_sub(1)?));
            match row {
                Some(folder) => match &folder.path {
                    Some(path) => Next::Open(path.clone()),
                    None => Next::Show(remark(folder).unwrap_or_default()),
                },
                None => Next::Show(find(level, text, !places.is_the_source())),
            }
        }
    })
}

const NEW_FOLDER: &str = "Vapor";

/// Opens the folder at `path` and shows what is in it. A folder that
/// cannot be listed says why.
fn enter(path: &str, prompter: &mut dyn Prompter, places: &mut Places<'_, '_>) -> Option<Open> {
    match places.level(path) {
        Ok(level) => {
            let open = Open { level, from: 0 };
            prompter.show(&page(&open));
            Some(open)
        }
        Err(refusal) => {
            prompter.show(&refusal.message);
            None
        }
    }
}

/// The rows of the open folder that are on the screen. A row keeps its
/// number on each page and in a search.
fn page(open: &Open) -> String {
    let Open { level, from } = open;
    let rows: Vec<usize> = (*from..level.folders.len()).take(PAGE).collect();
    let mut text = format!("{}:{}", shown(&level.path), lines(level, &rows));
    if level.folders.is_empty() {
        text.push_str("\n      no folders");
    }
    let rest = level.folders.len() - from - rows.len();
    if rest > 0 {
        text.push_str(&format!("\n      {rest} more: `m`"));
    } else if level.truncated {
        text.push_str("\n      and more than a list has: write the whole path");
    }
    text
}

/// The rows of `level` whose name has `part` in it.
fn find(level: &FolderLevel, part: &str, may_be_new: bool) -> String {
    let wanted = part.to_lowercase();
    let mut rows: Vec<usize> = (0..level.folders.len())
        .filter(|row| level.folders[*row].name.to_lowercase().contains(&wanted))
        .collect();
    if rows.is_empty() {
        let new = if may_be_new {
            " `n` is a new folder there."
        } else {
            ""
        };
        return format!(
            "No folder in {} has `{part}` in its name.{new}",
            shown(&level.path)
        );
    }
    let rest = rows.len().saturating_sub(PAGE);
    rows.truncate(PAGE);
    let mut text = format!("`{part}` in the name:{}", lines(level, &rows));
    if rest > 0 {
        text.push_str(&format!("\n      {rest} more: write more of the name"));
    }
    text
}

fn lines(level: &FolderLevel, rows: &[usize]) -> String {
    rows.iter()
        .map(|row| {
            let folder = &level.folders[*row];
            let remark = remark(folder)
                .map(|remark| format!("  ({remark})"))
                .unwrap_or_default();
            format!("\n{:>4}  {}{remark}", row + 1, shown(&folder.name))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;
    use vapor_daemon::cloud_look::{CloudAnswer, CloudLook, CloudRequest};
    use vapor_providers::folders::{FolderState, ListedFolder};

    /// Answers in order, and keeps what was shown. An empty answer takes
    /// the suggestion, as Enter does, and the end of the answers is the
    /// end of the input.
    struct Person {
        answers: Vec<String>,
        shown: Vec<String>,
        suggested: Vec<String>,
    }

    impl Person {
        fn who_types(answers: &[&str]) -> Self {
            Self {
                answers: answers.iter().rev().map(|text| text.to_string()).collect(),
                shown: Vec::new(),
                suggested: Vec::new(),
            }
        }

        fn saw(&self, text: &str) -> bool {
            self.shown.iter().any(|shown| shown.contains(text))
        }
    }

    impl Prompter for Person {
        fn show(&mut self, text: &str) {
            self.shown.push(text.to_string());
        }

        fn ask(&mut self, _: &str, default: &str) -> io::Result<String> {
            self.suggested.push(default.to_string());
            let answer = self.answers.pop().ok_or(io::ErrorKind::UnexpectedEof)?;
            Ok(if answer.is_empty() {
                default.to_string()
            } else {
                answer
            })
        }

        fn confirm(&mut self, _: &str) -> io::Result<bool> {
            Err(io::ErrorKind::Unsupported.into())
        }
    }

    /// A cloud with 45 folders at its top, `Photos` with `2024` in it,
    /// and a name that no path can mean.
    fn cloud(request: &CloudRequest) -> CloudAnswer {
        let gone = |path: &str| {
            CloudAnswer::Refused(CloudRefusal::new(
                names::REFUSAL_GONE,
                format!("no folder {path}"),
            ))
        };
        let level = |path: &str, parent: Option<&str>, folders: Vec<ListedFolder>| {
            CloudAnswer::Level(FolderLevel {
                path: path.to_string(),
                parent: parent.map(str::to_string),
                folders,
                truncated: false,
            })
        };
        let folder = |name: &str, path: Option<String>| ListedFolder {
            name: name.to_string(),
            path,
            same_name: 1,
        };
        match &request.look {
            CloudLook::Level { path, .. } if path == "/" => {
                let mut folders = vec![
                    folder("Photos", Some("/Photos".to_string())),
                    folder("in/out", None),
                ];
                folders.extend((3..=45).map(|n| {
                    let name = format!("Folder {n}");
                    folder(&name, Some(format!("/{name}")))
                }));
                level("/", None, folders)
            }
            CloudLook::Level { path, .. } if path == "/Photos" => {
                let year = folder("2024", Some("/Photos/2024".to_string()));
                level(path, Some("/"), vec![year])
            }
            CloudLook::Level { path, .. } => gone(path),
            CloudLook::Folder { path, spelling } => CloudAnswer::Folder {
                // A typed name has the letters of the stored one.
                path: match spelling {
                    Spelling::Typed => path.replace("e\u{301}", "\u{e9}"),
                    Spelling::Exact => path.clone(),
                },
                state: if path.contains("file") {
                    FolderState::NotAFolder
                } else {
                    FolderState::New
                },
            },
            CloudLook::Account => gone("account"),
            CloudLook::Source { path, .. } => gone(path),
        }
    }

    fn choose_in_the_cloud(answers: &[&str]) -> (Result<Chosen, ProfilesError>, Person) {
        choose_in(answers, &mut cloud)
    }

    fn choose_in(answers: &[&str], ask: &mut Ask<'_>) -> (Result<Chosen, ProfilesError>, Person) {
        let mut person = Person::who_types(answers);
        let profile = CheckRequest {
            provider: Some(kinds::GDRIVE.to_string()),
            ..CheckRequest::default()
        };
        let chosen = cloud_folder(&mut person, &VaporConfig::default(), &profile, ask);
        (chosen, person)
    }

    /// An id or a mode that no profile can have is no fault of a folder:
    /// the choice ends at the first folder taken, on both sides.
    #[test]
    fn a_request_that_no_folder_makes_whole_ends_the_choice() {
        let temp = TempDir::new().expect("temp");
        let free = temp.path().display().to_string();
        for profile in [
            CheckRequest {
                id: Some("Not An Id".to_string()),
                ..CheckRequest::default()
            },
            CheckRequest {
                mode: Some("both-ways".to_string()),
                ..CheckRequest::default()
            },
        ] {
            let none = VaporConfig::default();
            let mut nobody = |_: &CloudRequest| panic!("no cloud is asked");
            let mut person = Person::who_types(&[&free, &free]);
            let refused = local_folder(&mut person, &none, &profile, &mut nobody)
                .expect_err("no folder makes the request whole");
            assert!(matches!(refused, ProfilesError::Invalid(_)), "{refused}");
            assert_eq!(person.answers.len(), 1, "{profile:?}: one answer was read");

            let profile = CheckRequest {
                provider: Some(kinds::GDRIVE.to_string()),
                ..profile
            };
            let (mut person, mut ask) = (Person::who_types(&["/Trips", "/Trips"]), cloud);
            let refused = cloud_folder(&mut person, &none, &profile, &mut ask)
                .expect_err("no folder makes the request whole");
            assert!(matches!(refused, ProfilesError::Invalid(_)), "{refused}");
            assert_eq!(person.answers.len(), 1, "{profile:?}: one answer was read");
        }
    }

    #[test]
    fn each_answer_takes_the_folder_that_it_means() {
        for (answers, path) in [
            (&[""][..], "/Vapor"),
            (&["/Documents/Vapor"], "/Documents/Vapor"),
            // Open one, and take it by its sign, or with Enter.
            (&["1", "."], "/Photos"),
            (&["1", ""], "/Photos"),
            (&["1", "1", "."], "/Photos"),
            (&["1", "..", "1", ""], "/Photos"),
            // A new folder, with the name that is offered or another.
            (&["n", ""], "/Vapor"),
            (&["1", "n", "Trips"], "/Photos/Trips"),
            (&["1", "n", "a/b", "n", "Trips"], "/Photos/Trips"),
            // An accent that was typed in the other form.
            (&["/Cafe\u{301}"], "/Caf\u{e9}"),
            // What cannot be taken is asked again.
            (&["/file", "/Trips"], "/Trips"),
            (&["2", "/Trips"], "/Trips"),
        ] {
            let (chosen, person) = choose_in_the_cloud(answers);
            let chosen = chosen.unwrap_or_else(|_| panic!("{answers:?}: {:?}", person.shown));
            assert_eq!(chosen.path, path, "{answers:?}");
            assert_eq!(
                person.shown.last(),
                Some(&format!("{path} is new: Vapor creates it")),
                "{answers:?}"
            );
        }
    }

    #[test]
    fn a_long_list_comes_in_pages_and_a_part_of_a_name_finds_a_row() {
        let (_, person) = choose_in_the_cloud(&["m", "m", "m", "der 4", "nothing like it"]);
        let pages: Vec<&String> = person
            .shown
            .iter()
            .filter(|shown| shown.starts_with("/:"))
            .collect();
        assert_eq!(pages.len(), 4);
        assert!(pages[0].contains("\n   1  Photos") && pages[0].ends_with("25 more: `m`"));
        assert!(pages[0].contains("in/out  (Vapor cannot use a folder with this name)"));
        assert!(pages[1].contains("\n  21  Folder 21") && pages[1].ends_with("5 more: `m`"));
        assert!(pages[2].ends_with("\n  45  Folder 45"), "{}", pages[2]);
        assert_eq!(pages[3], pages[0], "after the last page comes the first");

        // A row has its number in a search too.
        assert!(person.saw("`der 4` in the name:\n   4  Folder 4\n  40  Folder 40"));
        assert!(person.saw("No folder in / has `nothing like it` in its name."));
        assert!(
            person
                .suggested
                .iter()
                .all(|suggested| suggested == "/Vapor")
        );
    }

    /// With no list the path can be written, and any other answer tries
    /// for the list again.
    #[test]
    fn a_cloud_that_gives_no_list_takes_a_path_or_another_try() {
        let mut looks = 0;
        let mut ask = |request: &CloudRequest| {
            looks += 1;
            if looks > 2 {
                return cloud(request);
            }
            CloudAnswer::Refused(CloudRefusal::new(names::REFUSAL_UNREACHABLE, "no network"))
        };
        let (chosen, person) = choose_in(&["..", "/Trips"], &mut ask);
        assert_eq!(chosen.expect("a path").path, "/Trips");
        assert_eq!(
            person.shown.iter().filter(|s| *s == "no network").count(),
            2
        );

        let mut never = |_: &CloudRequest| {
            CloudAnswer::Refused(CloudRefusal::new(names::REFUSAL_UNREACHABLE, "no network"))
        };
        let (chosen, _) = choose_in(&[""], &mut never);
        assert_eq!(
            chosen.expect("the suggestion"),
            Chosen {
                path: "/Vapor".to_string(),
                remark: "/Vapor was not looked up: no network".to_string(),
            }
        );
    }

    /// The folder on this device comes from the disks, and the cloud is
    /// not asked for it.
    #[test]
    fn the_folder_on_this_device_is_one_that_the_profile_can_have() {
        let temp = TempDir::new().expect("temp");
        let at = |name: &str| temp.path().join(name).display().to_string();
        for folder in ["taken/inside", "free"] {
            std::fs::create_dir_all(at(folder)).expect("folder");
        }
        std::fs::write(at("file"), "text").expect("file");
        let config = VaporConfig {
            local_root: Some(at("taken")),
            cloud_root: Some(at("cloud")),
            ..VaporConfig::default()
        };
        let mut nobody = |_: &CloudRequest| panic!("no cloud is asked");
        let (taken, file, free) = (at("taken/inside"), at("file"), at("free"));
        let mut person = Person::who_types(&[&taken, &file, &free]);
        let chosen = local_folder(&mut person, &config, &CheckRequest::default(), &mut nobody);
        assert_eq!(
            chosen.expect("free"),
            Chosen {
                path: free.clone(),
                remark: format!("{free} exists: Vapor syncs with what is in it"),
            }
        );
        assert_eq!(person.suggested, ["~/Vapor"; 3]);
        assert!(person.saw("is not a folder"), "{:?}", person.shown);
    }

    /// A local folder is chosen next to the cloud folder that was given:
    /// one that overlaps it is asked for again, and a cloud of another
    /// provider is not looked into for it.
    #[test]
    fn the_folder_on_this_device_is_chosen_next_to_the_cloud_folder_given() {
        let temp = TempDir::new().expect("temp");
        let at = |name: &str| temp.path().join(name).display().to_string();
        for folder in ["cloud/inside", "free"] {
            std::fs::create_dir_all(at(folder)).expect("folder");
        }
        let none = VaporConfig::default();
        let (inside, free) = (at("cloud/inside"), at("free"));

        let on_this_device = CheckRequest {
            provider: Some(kinds::FILESYSTEM.to_string()),
            cloud: Some(at("cloud")),
            ..CheckRequest::default()
        };
        let mut disk = |request: &CloudRequest| match &request.look {
            CloudLook::Folder { path, .. } => CloudAnswer::Folder {
                path: path.clone(),
                state: FolderState::Exists,
            },
            other => panic!("only the cloud folder is looked at: {other:?}"),
        };
        let mut person = Person::who_types(&[&inside, &free]);
        let chosen = local_folder(&mut person, &none, &on_this_device, &mut disk);
        assert_eq!(chosen.expect("free").path, free);
        assert!(person.saw("invalid sync directories"), "{:?}", person.shown);

        let in_the_cloud = CheckRequest {
            provider: Some(kinds::GDRIVE.to_string()),
            cloud: Some("/Photos".to_string()),
            ..CheckRequest::default()
        };
        let mut nobody = |_: &CloudRequest| panic!("no cloud is asked");
        let mut person = Person::who_types(&[&free]);
        let chosen = local_folder(&mut person, &none, &in_the_cloud, &mut nobody);
        assert_eq!(chosen.expect("free").path, free);
    }
}
