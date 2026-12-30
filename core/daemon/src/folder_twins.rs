//! Objects of one cloud folder that have one name. Google Drive allows that, and
//! a path stands for one of them: the one that Drive made first.
//!
//! **Equal files** need no question. The later one goes to the trash of the
//! cloud, on every device the same one. A program that puts a backup under the
//! name for a moment makes such a pair too, so a pair waits first
//! ([`EqualTwins`]). None goes while this device still counts the later one as
//! the file of the path, or has work at the path. One that belongs to somebody
//! else, or that is shared while the first one is not, stays and is asked about.
//!
//! **All others** are the `folder-twins` decision: one question for a folder,
//! with the size and the date of each object. `keep-both` gives the later ones a
//! number, `keep-1` keeps the first of the list, and so on, and `keep-newest`
//! keeps the newest of each name when the folder has several. What does not stay
//! goes to the trash of the cloud. A folder is never removed and never merged, so
//! with one in the list there is no such answer. `skip` ends the asking. A mirror
//! changes no name in the cloud, so it offers only `skip`. Design:
//! `docs/architecture/data-flow.md` §Two objects of one name in the cloud.

use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use vapor_providers::{NewName, RemoteTwin, RemoteTwins};
use vapor_shared::SyncMode;
use vapor_shared::constants::engine;
use vapor_shared::new_name::with_number;
use vapor_shared::paths::fold_name_fully;

use crate::state_db::{DecisionOption, DurableStateDb, StateDbError};

pub use vapor_shared::constants::decision::{
    KIND_FOLDER_TWINS as DECISION_KIND, OPTION_KEEP_BOTH, OPTION_KEEP_NEWEST,
    OPTION_KEEP_ONE_PREFIX, OPTION_SKIP,
};

/// The key of the evidence that lists the names.
const TWINS: &str = "twins";
/// How many names the text of the question shows. The evidence has all.
const SHOWN: usize = 10;

/// Why files of one name stay until the user says what goes. For files that are not equal
/// it is the reason that an answer of before did nothing.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum WhyTheyStay {
    /// A later one belongs to another account.
    OfSomebodyElse,
    /// A later one is shared, and the first one is not: a link would die.
    Shared,
    /// This device counted another one as the file of the path to the end of the
    /// wait.
    NotSettled,
    /// The cloud did not let this device remove a later one.
    Refused,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Twin {
    pub id: String,
    pub folder: bool,
    pub size_bytes: u64,
    pub modified_at_ms: u64,
    pub hash: Option<String>,
    /// An ignore rule of this device hides it. A rule can be about folders only.
    #[serde(default)]
    pub hidden: bool,
    /// What `keep-both` makes of the name. `None` for the first one, which keeps
    /// it.
    pub new_name: Option<String>,
}

/// The objects of one name, the one that has the path first.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Twins {
    pub name: String,
    pub objects: Vec<Twin>,
    /// Why none of the objects goes, when there is a reason.
    pub why: Option<WhyTheyStay>,
}

impl Twins {
    pub fn new(found: &RemoteTwins, why: Option<WhyTheyStay>) -> Self {
        let objects = found.objects.iter().map(|object| Twin {
            id: object.id.clone(),
            folder: object.folder,
            size_bytes: object.size_bytes,
            modified_at_ms: (object.modified_at.duration_since(UNIX_EPOCH))
                .map_or(0, |since| u64::try_from(since.as_millis()).unwrap_or(0)),
            hash: object.content_hash.clone(),
            hidden: false,
            new_name: None,
        });
        Self {
            name: found.name.clone(),
            objects: objects.collect(),
            why,
        }
    }

    /// Marks those of the objects that are in `hidden`, by their ids.
    pub fn with_hidden(mut self, hidden: &HashSet<String>) -> Self {
        for object in &mut self.objects {
            object.hidden = hidden.contains(&object.id);
        }
        self
    }

    /// The same, as the provider names them.
    pub fn for_the_provider(&self) -> RemoteTwins {
        let objects = self.objects.iter().map(|object| RemoteTwin {
            id: object.id.clone(),
            folder: object.folder,
            size_bytes: object.size_bytes,
            modified_at: UNIX_EPOCH + Duration::from_millis(object.modified_at_ms),
            content_hash: object.hash.clone(),
        });
        RemoteTwins {
            name: self.name.clone(),
            objects: objects.collect(),
        }
    }

    fn are_files(&self) -> bool {
        self.objects.iter().all(|object| !object.folder)
    }

    /// The one that changed last. Of two with one time it is the first.
    fn newest(&self) -> Option<&Twin> {
        let mut objects = self.objects.iter();
        let first = objects.next()?;
        Some(objects.fold(first, |newest, object| {
            match object.modified_at_ms > newest.modified_at_ms {
                true => object,
                false => newest,
            }
        }))
    }

    fn ids(&self) -> Vec<&str> {
        self.objects.iter().map(|one| one.id.as_str()).collect()
    }

    fn what(&self) -> String {
        let folders = self.objects.iter().filter(|object| object.folder).count();
        match (self.objects.len(), folders) {
            (2, 0) => "two files".to_string(),
            (2, 2) => "two folders".to_string(),
            (2, _) => "a folder and a file".to_string(),
            (count, 0) => format!("{count} files"),
            (count, folders) if count == folders => format!("{count} folders"),
            (count, _) => format!("{count} files and folders"),
        }
    }
}

/// What a walk found in one folder: the names that more than one object has.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TwinsOfAFolder {
    pub folder: PathBuf,
    pub twins: Vec<RemoteTwins>,
    /// The ids of the objects that an ignore rule hides.
    pub hidden: HashSet<String>,
    /// Every other name that the folder has on either side.
    pub others: Vec<String>,
}

/// Gives each later object the name that `keep-both` makes of it, which is free on
/// both sides: `others` are the names that the folder has.
pub fn with_new_names(twins: &mut [Twins], others: &[String]) {
    let mut taken: HashSet<String> = others.iter().map(|name| fold_name_fully(name)).collect();
    taken.extend(twins.iter().map(|twins| fold_name_fully(&twins.name)));
    for twins in twins.iter_mut() {
        let name = twins.name.clone();
        let mut number = 2;
        for later in twins.objects.iter_mut().skip(1) {
            later.new_name = Some(loop {
                let new = with_number(&name, number);
                number += 1;
                if taken.insert(fold_name_fully(&new)) {
                    break new;
                }
            });
        }
    }
}

pub fn evidence(twins: &[Twins]) -> serde_json::Value {
    serde_json::json!({ TWINS: twins })
}

/// The names that a question lists.
pub fn from_evidence(evidence: &serde_json::Value) -> Vec<Twins> {
    serde_json::from_value(evidence[TWINS].clone()).unwrap_or_default()
}

/// Leaves out of `twins` what the user skipped, while the same objects have the name.
/// `1.0.0-alpha.2` asked about each name, and a skip of then counts for the name.
pub fn without_the_skipped(
    state_db: &DurableStateDb,
    folder: &Path,
    twins: Vec<Twins>,
) -> Result<Vec<Twins>, StateDbError> {
    if twins.is_empty() {
        return Ok(twins);
    }
    let answers = state_db.evidence_of_answers(DECISION_KIND, folder, OPTION_SKIP)?;
    let skipped: Vec<Twins> = answers.iter().flat_map(from_evidence).collect();
    let mut left = Vec::with_capacity(twins.len());
    for twins in twins {
        let is_skipped = (skipped.iter())
            .any(|skipped| skipped.name == twins.name && skipped.ids() == twins.ids());
        let of_one_name = crate::unsyncable::shown_in(folder, &twins.name);
        let kind = crate::unsyncable::DECISION_KIND;
        if !is_skipped && !state_db.decision_answered(kind, &of_one_name, OPTION_SKIP)? {
            left.push(twins);
        }
    }
    Ok(left)
}

/// The names of `folder` in the open question about it.
pub fn names_asked_about(
    state_db: &DurableStateDb,
    folder: &Path,
) -> Result<Vec<String>, StateDbError> {
    let asked = state_db.open_decision(DECISION_KIND, Some(folder))?;
    let twins = asked.map(|asked| from_evidence(&asked.evidence));
    Ok((twins.into_iter().flatten())
        .map(|twins| twins.name)
        .collect())
}

/// Whether the user is asked about the name at `path`, which more than one object of
/// the cloud has.
pub fn asks_about(state_db: &DurableStateDb, path: &Path) -> Result<bool, StateDbError> {
    let (Some(folder), Some(name)) = (path.parent(), path.file_name()) else {
        return Ok(false);
    };
    let names = names_asked_about(state_db, folder)?;
    Ok(names.iter().any(|asked| name.to_str() == Some(asked)))
}

/// The answers to the question about `twins`. In a mirror no name of the cloud
/// changes: one would come down in place of a file here, or go up again.
pub fn options(twins: &[Twins], sync_mode: SyncMode) -> Vec<DecisionOption> {
    let option = |key: &str, label: &str| DecisionOption {
        key: key.to_string(),
        label: label.to_string(),
    };
    let mut options = Vec::new();
    if sync_mode == SyncMode::TwoWay {
        options.push(option(OPTION_KEEP_BOTH, "Keep Both"));
        match twins {
            [one] if one.are_files() => {
                let newest = one.newest().map(|newest| newest.id.as_str());
                for (at, object) in one.objects.iter().enumerate() {
                    let is_newest = Some(object.id.as_str()) == newest;
                    let label = match (one.objects.len(), is_newest) {
                        (2, true) => "Keep the Newer One".to_string(),
                        (2, false) => "Keep the Older One".to_string(),
                        _ => format!("Keep Number {}", at + 1),
                    };
                    options.push(option(
                        &format!("{OPTION_KEEP_ONE_PREFIX}{}", at + 1),
                        &label,
                    ));
                }
            }
            several if several.len() > 1 && several.iter().all(Twins::are_files) => {
                options.push(option(OPTION_KEEP_NEWEST, "Keep the Newer of Each"));
            }
            _ => {}
        }
    }
    options.push(option(OPTION_SKIP, "Skip"));
    options
}

pub fn question(folder: &Path, twins: &[Twins], sync_mode: SyncMode) -> String {
    let folder = folder.display();
    let two_way = sync_mode == SyncMode::TwoWay;
    if let [one] = twins {
        let size = |object: &Twin| {
            let what = match object.folder {
                true => "a folder".to_string(),
                false => format!("a file of {}", vapor_shared::size_text(object.size_bytes)),
            };
            match object.hidden {
                true => what + ", which an ignore rule hides",
                false => what,
            }
        };
        let sizes: Vec<String> = one.objects.iter().map(size).collect();
        let mut text = format!(
            "The cloud has {} named \"{}\" in {folder}: {}. {}",
            one.what(),
            one.name,
            sizes.join(", and "),
            match one.objects.first().is_some_and(|first| first.hidden) {
                true => "The hidden one was made first, so nothing syncs under this name.",
                false => "Vapor syncs the one that was made first.",
            },
        );
        text += match one.why {
            Some(WhyTheyStay::OfSomebodyElse) => {
                " They hold the same, but one belongs to somebody else, so none goes by itself."
            }
            Some(WhyTheyStay::Shared) => {
                " They hold the same, but one is shared, so none goes by itself."
            }
            Some(WhyTheyStay::NotSettled) => " They hold the same.",
            Some(WhyTheyStay::Refused) => " The cloud did not let Vapor remove one of them.",
            None => "",
        };
        let new_names: Vec<String> = (one.objects.iter())
            .filter_map(|object| Some(format!("\"{}\"", object.new_name.as_ref()?)))
            .collect();
        text += &match (two_way, one.are_files()) {
            (false, _) => " Rename one of them in the cloud, or choose skip to stop being asked \
                           about it."
                .to_string(),
            (true, are_files) => {
                let keep_one = match are_files {
                    true => {
                        " Choose the one to keep, and the other goes to the trash of the cloud."
                    }
                    false => "",
                };
                format!(
                    " Choose keep-both, and the other gets the name {} and syncs.{keep_one} Choose \
                     skip to stop being asked about it.",
                    new_names.join(" and "),
                )
            }
        };
        return text;
    }
    let shown = twins.iter().take(SHOWN).map(|one| {
        let is_hidden = one.objects.iter().any(|object| object.hidden);
        let hidden = is_hidden.then_some("an ignore rule hides one of them");
        let why = match one.why {
            Some(WhyTheyStay::Refused) => Some("the cloud did not let Vapor remove one of them"),
            Some(WhyTheyStay::OfSomebodyElse) => Some("one belongs to somebody else"),
            Some(WhyTheyStay::Shared) => Some("one is shared"),
            Some(WhyTheyStay::NotSettled) | None => None,
        };
        let notes: Vec<_> = hidden.into_iter().chain(why).collect();
        match notes.is_empty() {
            true => format!("\"{}\"", one.name),
            false => format!("\"{}\" ({})", one.name, notes.join(", and ")),
        }
    });
    let mut list = shown.collect::<Vec<_>>().join(", ");
    if twins.len() > SHOWN {
        list += &format!(", and {} more", twins.len() - SHOWN);
    }
    let answers = match (two_way, twins.iter().all(Twins::are_files)) {
        (false, _) => {
            "Rename the others in the cloud, or choose skip to stop being asked about them."
        }
        (true, true) => {
            "Choose keep-both, and each other one gets a number and syncs. Choose keep-newest, and \
             the older ones go to the trash of the cloud. Choose skip to stop being asked about \
             them."
        }
        (true, false) => {
            "Choose keep-both, and each other one gets a number and syncs. Choose skip to stop \
             being asked about them."
        }
    };
    format!(
        "{} names in {folder} are more than one time in the cloud: {list}. Vapor syncs the one of \
         each that was made first. {answers}",
        twins.len()
    )
}

/// Whether `option` lets one file of a name stay and removes the others.
pub fn keeps_one(option: &str) -> bool {
    let number = option.strip_prefix(OPTION_KEEP_ONE_PREFIX);
    option == OPTION_KEEP_NEWEST || number.is_some_and(|number| number.parse::<usize>().is_ok())
}

/// What an answer does in the cloud.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Act {
    /// Each later object gets its number.
    GiveNumbers(Vec<NewName>),
    /// Of each of these the object with the id stays.
    KeepOne(Vec<(RemoteTwins, String)>),
}

/// What `option` does with the names of the question. `None` when it is no answer to
/// them.
pub fn act(option: &str, twins: &[Twins]) -> Option<Act> {
    let keeps = |twins: &Twins, kept: &Twin| (twins.for_the_provider(), kept.id.clone());
    match option {
        OPTION_KEEP_BOTH => {
            let new_names = twins.iter().flat_map(|twins| {
                twins.objects.iter().filter_map(|object| {
                    Some(NewName {
                        id: object.id.clone(),
                        name: twins.name.clone(),
                        new_name: object.new_name.clone()?,
                    })
                })
            });
            Some(Act::GiveNumbers(new_names.collect()))
        }
        _ if !twins.iter().all(Twins::are_files) => None,
        OPTION_KEEP_NEWEST => {
            let kept = twins.iter().map(|one| Some(keeps(one, one.newest()?)));
            kept.collect::<Option<_>>().map(Act::KeepOne)
        }
        _ => {
            let number: usize = option.strip_prefix(OPTION_KEEP_ONE_PREFIX)?.parse().ok()?;
            let [one] = twins else {
                return None;
            };
            let kept = one.objects.get(number.checked_sub(1)?)?;
            Some(Act::KeepOne(vec![keeps(one, kept)]))
        }
    }
}

/// Equal files of one name, from the walk that saw them first to the word of the
/// provider that they go.
#[derive(Clone, Debug)]
struct Pair {
    twins: RemoteTwins,
    /// When the next look is due. The first one is at the end of the wait.
    due: SystemTime,
    /// The looks that found this device with another file of the name.
    looks: u32,
    /// Why the user is asked about it. It is looked at again all the same, less often.
    why: Option<WhyTheyStay>,
}

/// Whether the later ones of a pair can go now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ready {
    Yes,
    /// This device has something to do at the path, or the rules of the folder are not
    /// known. That ends by itself, and the pair waits for it.
    NotNow,
    /// This device counts another one of the files as the one of the path.
    AnotherFile,
    /// A rule hides the name now: the pair is no business of Vapor any more.
    Hidden,
}

/// The equal files that wait. In memory: a start scans everything, and each pair waits
/// again. What the user is asked about comes back from the open question.
#[derive(Debug, Default)]
pub struct EqualTwins {
    folders: BTreeMap<PathBuf, BTreeMap<String, Pair>>,
}

impl EqualTwins {
    pub fn is_empty(&self) -> bool {
        self.folders.is_empty()
    }

    /// The folders that a walk has to say something about, also when it finds nothing, and
    /// the names of each.
    pub fn folders(&self) -> impl Iterator<Item = (&PathBuf, Vec<String>)> {
        (self.folders.iter()).map(|(folder, pairs)| (folder, pairs.keys().cloned().collect()))
    }

    /// Takes what a walk found in `folder`. The same objects go on with their wait, and
    /// a pair that is another one begins. `asked` is the open question of the folder, which
    /// can be of an earlier run. Gives those that the user is asked about.
    pub fn found(
        &mut self,
        folder: &Path,
        equal: Vec<RemoteTwins>,
        asked: &[Twins],
        now: SystemTime,
    ) -> Vec<Twins> {
        let mut before = self.folders.remove(folder).unwrap_or_default();
        let mut pairs = BTreeMap::new();
        for twins in equal {
            let pair = match before.remove(&twins.name) {
                Some(known) if known.twins == twins => known,
                _ => Pair {
                    due: now + Duration::from_secs(engine::EQUAL_TWINS_WAIT_SECONDS),
                    looks: 0,
                    why: (asked.iter())
                        .find(|asked| asked.for_the_provider() == twins)
                        .and_then(|asked| asked.why),
                    twins,
                },
            };
            pairs.insert(pair.twins.name.clone(), pair);
        }
        let asked = (pairs.values())
            .filter(|pair| pair.why.is_some())
            .map(|pair| Twins::new(&pair.twins, pair.why))
            .collect();
        if !pairs.is_empty() {
            self.folders.insert(folder.to_path_buf(), pairs);
        }
        asked
    }

    /// The pairs of one folder whose look is due and that are ready. One that is not ready
    /// is looked at again later. After the last look that finds another file here the user
    /// is asked: the last value says that, and the folder needs a walk then.
    pub fn due(
        &mut self,
        now: SystemTime,
        mut ready: impl FnMut(&Path, &RemoteTwins) -> Ready,
    ) -> Option<(PathBuf, Vec<RemoteTwins>, bool)> {
        let is_due = |pair: &Pair| pair.due <= now;
        let (folder, pairs) =
            (self.folders.iter_mut()).find(|(_, pairs)| pairs.values().any(is_due))?;
        let folder = folder.clone();
        let mut go = Vec::new();
        let mut is_over = false;
        pairs.retain(|_, pair| {
            if !is_due(pair) {
                return true;
            }
            pair.due = now + Duration::from_secs(engine::EQUAL_TWINS_LOOK_SECONDS);
            match ready(&folder, &pair.twins) {
                Ready::Yes => go.push(pair.twins.clone()),
                Ready::NotNow => {}
                Ready::Hidden => return false,
                Ready::AnotherFile => {
                    pair.looks += 1;
                    if pair.looks >= engine::EQUAL_TWINS_LOOKS {
                        is_over |= pair.why.is_none();
                        pair.wait_for_the_user(WhyTheyStay::NotSettled, now);
                    }
                }
            }
            true
        });
        if pairs.is_empty() {
            self.folders.remove(&folder);
        }
        Some((folder, go, is_over))
    }

    /// Takes the word of the provider about `twins` of `folder`. `true` when the folder
    /// needs a walk: the pair is another one now, or the user has to be asked, or is asked
    /// for another reason.
    pub fn answered(
        &mut self,
        folder: &Path,
        twins: &[RemoteTwins],
        answers: &[vapor_providers::EqualTwins],
        now: SystemTime,
    ) -> bool {
        use vapor_providers::EqualTwins as Answer;
        let Some(pairs) = self.folders.get_mut(folder) else {
            return false;
        };
        let mut needs_a_walk = false;
        for (twins, answer) in twins.iter().zip(answers) {
            let why = match answer {
                Answer::Leave | Answer::Changed => {
                    needs_a_walk |= *answer == Answer::Changed;
                    pairs.remove(&twins.name);
                    continue;
                }
                Answer::OfSomebodyElse => WhyTheyStay::OfSomebodyElse,
                Answer::Shared => WhyTheyStay::Shared,
                Answer::Refused => WhyTheyStay::Refused,
            };
            if let Some(pair) = pairs.get_mut(&twins.name) {
                needs_a_walk |= pair.why != Some(why);
                pair.wait_for_the_user(why, now);
            }
        }
        if pairs.is_empty() {
            self.folders.remove(folder);
        }
        needs_a_walk
    }
}

impl Pair {
    fn wait_for_the_user(&mut self, why: WhyTheyStay, now: SystemTime) {
        self.why = Some(why);
        self.looks = 0;
        self.due = now + Duration::from_secs(engine::EQUAL_TWINS_ASK_AGAIN_SECONDS);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pair() -> RemoteTwins {
        let twin = |id: &str| RemoteTwin {
            id: id.to_string(),
            folder: false,
            size_bytes: 3,
            modified_at: UNIX_EPOCH,
            content_hash: Some("a hash".to_string()),
        };
        RemoteTwins {
            name: "a.txt".to_string(),
            objects: vec![twin("first"), twin("later")],
        }
    }

    fn at(seconds: u64) -> SystemTime {
        UNIX_EPOCH + Duration::from_secs(seconds)
    }

    const WAIT: u64 = engine::EQUAL_TWINS_WAIT_SECONDS;
    const LOOK: u64 = engine::EQUAL_TWINS_LOOK_SECONDS;
    const DAY: u64 = engine::EQUAL_TWINS_ASK_AGAIN_SECONDS;

    /// This device counts the later file as the one of the path, and nothing changes that.
    /// The wait has an end: the user is asked. A day later the pair is looked at again, and
    /// then it can go by itself.
    #[test]
    fn a_pair_that_never_gets_ready_becomes_a_question() {
        let folder = Path::new("/home/sam/Sync");
        let mut waits = EqualTwins::default();
        assert!(waits.found(folder, vec![pair()], &[], at(0)).is_empty());
        assert!(
            waits.due(at(WAIT - 1), |_, _| Ready::Yes).is_none(),
            "it waits first"
        );

        let mut now = WAIT;
        for look in 1..=engine::EQUAL_TWINS_LOOKS {
            let (_, go, is_over) = waits
                .due(at(now), |_, _| Ready::AnotherFile)
                .expect("a look");
            assert!(go.is_empty());
            assert_eq!(is_over, look == engine::EQUAL_TWINS_LOOKS, "look {look}");
            assert!(
                waits.due(at(now), |_, _| Ready::Yes).is_none(),
                "one look at a time"
            );
            now += LOOK;
        }
        let asked = waits.found(folder, vec![pair()], &[], at(now));
        assert_eq!(asked[0].why, Some(WhyTheyStay::NotSettled));
        assert!(
            waits.due(at(now), |_, _| Ready::Yes).is_none(),
            "the user has the word"
        );
        let (_, go, _) = waits.due(at(now + DAY), |_, _| Ready::Yes).expect("a look");
        assert_eq!(go, [pair()]);

        // Another pair has the name now, so it waits as a new one does.
        let mut another = pair();
        another.objects[1].id = "another".to_string();
        assert!(
            waits
                .found(folder, vec![another], &asked, at(now))
                .is_empty()
        );
        assert!(waits.found(folder, Vec::new(), &[], at(now)).is_empty());
        assert!(waits.is_empty(), "the folder has none any more");
    }

    /// Hours of work at the path are no reason to ask, and a name that a rule hides is none
    /// of the business of Vapor.
    #[test]
    fn a_pair_waits_for_the_work_of_this_device_and_ends_with_a_rule() {
        let folder = Path::new("/home/sam/Sync");
        let mut waits = EqualTwins::default();
        waits.found(folder, vec![pair()], &[], at(0));
        for minute in 0..600 {
            let look = waits.due(at(WAIT + minute * LOOK), |_, _| Ready::NotNow);
            assert_eq!(look, Some((folder.to_path_buf(), Vec::new(), false)));
        }
        let hidden = waits.due(at(WAIT + 600 * LOOK), |_, _| Ready::Hidden);
        assert_eq!(hidden, Some((folder.to_path_buf(), Vec::new(), false)));
        assert!(waits.is_empty());
    }

    /// A start knows from the open question why a pair stays, and does not close it.
    #[test]
    fn a_start_goes_on_with_the_question_of_the_run_before() {
        use vapor_providers::EqualTwins as Answer;
        let folder = Path::new("/home/sam/Sync");
        let mut waits = EqualTwins::default();
        waits.found(folder, vec![pair()], &[], at(0));
        assert!(waits.answered(folder, &[pair()], &[Answer::Shared], at(WAIT)));
        let asked = waits.found(folder, vec![pair()], &[], at(WAIT));
        assert_eq!(asked[0].why, Some(WhyTheyStay::Shared));

        let mut next_run = EqualTwins::default();
        let still = next_run.found(folder, vec![pair()], &asked, at(0));
        assert_eq!(still, asked);
        // The same word again changes nothing, and with the link gone the file goes.
        assert!(!next_run.answered(folder, &[pair()], &[Answer::Shared], at(WAIT)));
        assert!(!next_run.answered(folder, &[pair()], &[Answer::Leave], at(WAIT + DAY)));
        assert!(next_run.is_empty());
    }
}
