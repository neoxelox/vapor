//! Rounds of a person: short stories of what somebody does with files in the
//! Finder and in programs, on two devices, and what must be on both at the end.
//!
//! A round is drawn as a whole from its seed and its number before its first
//! action ([`story`]), on a [`Desk`] in memory. So the plan never depends on how
//! fast Vapor is, and one round can run again alone. The driver does the actions
//! ([`Hands`]), waits for the rest, and compares the two trees with the desk
//! ([`wrong`]).

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use sha2::{Digest, Sha256};
use vapor_shared::paths::{compose_name, fold_name};

use crate::Failure;
use crate::model::Violation;
use crate::rng::Rng;
use crate::workload::{Side, content_for, sha256_hex, write_atomically_over};

/// What the Finder calls a new folder until the person types its name.
pub const UNTITLED: &str = "untitled folder";
/// The date that the files of an archive have, as a camera or a tool gave it.
const DATE_IN_AN_ARCHIVE: Duration = Duration::from_secs(1_561_975_200);

/// One text that a person saved.
#[derive(Clone, Debug, Default, Eq, PartialEq, serde::Serialize)]
pub struct Text {
    label: String,
    version: u64,
    size: u64,
}

impl Text {
    #[cfg(test)]
    pub fn for_a_test(label: &str, version: u64) -> Self {
        Self {
            label: label.to_string(),
            version,
            size: 200,
        }
    }

    pub fn bytes(&self, seed: u64) -> Vec<u8> {
        content_for(seed, &self.label, self.version, self.size)
    }
}

/// A file as the person thinks of it.
#[derive(Clone, Debug)]
pub struct Paper {
    /// Where it may be. More than one when a device gave its folder or the file
    /// another name while the other one worked with it.
    places: Vec<String>,
    /// What must be in it. Two after both devices saved it at the same time.
    texts: Vec<Text>,
    /// What was in it before that.
    earlier: Vec<Text>,
    /// The two devices worked on this file at the same time: each text must
    /// exist one time, wherever it is.
    any_place: bool,
    /// The text before one device renamed the file, or its folder, while the
    /// other one saved it.
    /// In a cloud folder on a disk such a save makes a new file under the old
    /// name. Nothing says that it is the renamed one, so the text from before can
    /// stay under the new name.
    may_stay: Option<Text>,
    /// One device saved it while the other one moved its folder: it may be in the
    /// folder under the old name or the new one.
    saved_while_it_moved: bool,
    /// The devices that have shown this place and this text to the person.
    seen: [bool; 2],
    /// Not touched again in this round: more than one end is right for it.
    done_with: bool,
}

/// Something in the trash of a device.
#[derive(Clone, Debug)]
struct Trashed {
    device: Side,
    path: String,
    papers: Vec<(usize, Paper)>,
    folders: Vec<String>,
    /// The folder that it came from is still the same one at the same place.
    can_go_back: bool,
}

/// Everything that the person has, and what must not be there any more.
#[derive(Clone, Debug, Default)]
pub struct Desk {
    papers: BTreeMap<usize, Paper>,
    /// The folders, each with the devices that surely show it. An empty folder
    /// does not sync.
    folders: BTreeMap<String, [bool; 2]>,
    trash: BTreeMap<usize, Trashed>,
    /// Paths that a file or a folder left, each with the device that took it
    /// away. Nothing may be there, unless something new came. The other device can
    /// show the old one for some time, so the name is not free there.
    left: BTreeMap<String, Side>,
    /// Each text that somebody saved, also one that another one took the place of.
    saved: Vec<Text>,
}

/// How a program puts a new text into a file that exists.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SaveStyle {
    /// A hidden new file that takes the name.
    NewFile,
    /// As Word: a temporary file, the old one steps aside, the new one takes the
    /// name, the old one goes.
    StepAside,
    /// As vim: the old one becomes `name~`, the text goes into a new file.
    KeepsABackup,
    /// Into the file itself.
    InPlace,
}

#[derive(Clone, Debug)]
pub enum Act {
    /// An archive becomes a folder with files of an old date.
    Unpack {
        dir: String,
        files: Vec<(usize, String, Text)>,
    },
    NewFolder {
        dir: String,
    },
    /// `at` holds each place where the file can be by now.
    Save {
        paper: usize,
        at: Vec<String>,
        text: Text,
        style: SaveStyle,
        is_new: bool,
    },
    /// Another name, another folder, or both, for a file or a folder.
    Move {
        from: String,
        to: String,
        is_folder: bool,
        at_the_same_time: bool,
    },
    /// Two files or two folders change names.
    Swap {
        a: String,
        b: String,
        via: String,
    },
    Duplicate {
        from: String,
        to: String,
        is_folder: bool,
        /// The papers that it makes: each with the one that it copies.
        copies: Vec<(usize, usize, String)>,
    },
    Trash {
        slot: usize,
        at: Vec<String>,
        is_folder: bool,
        at_the_same_time: bool,
    },
    PutBack {
        slot: usize,
        path: String,
    },
    /// The person looks at files that the other device changed.
    Looks,
    LidCloses,
    LidOpens,
    InternetGoes,
    InternetComesBack,
}

#[derive(Clone, Debug)]
pub struct Step {
    pub pause: Duration,
    pub device: Side,
    pub act: Act,
    /// The person waits until the device shows these files with these texts.
    pub sees: Vec<(String, Text)>,
    /// The file that both devices have open now.
    pub on_both: Option<usize>,
    /// The other device gives the folder of this step another name about now.
    pub in_a_moving_folder: bool,
}

#[derive(Clone, Debug)]
pub struct Story {
    pub round: u64,
    /// The folder of the round, which everything in it is under.
    pub day: String,
    pub steps: Vec<Step>,
    /// How many of the steps a person would count as something they did.
    pub actions: usize,
}

pub fn device_name(side: Side) -> &'static str {
    match side {
        Side::Local => "this device",
        Side::Cloud => "the other device",
    }
}

fn index(side: Side) -> usize {
    match side {
        Side::Local => 0,
        Side::Cloud => 1,
    }
}

fn is_under(path: &str, folder: &str) -> bool {
    path.strip_prefix(folder)
        .is_some_and(|rest| rest.starts_with('/'))
}

fn moved(path: &str, from: &str, to: &str) -> Option<String> {
    if path == from {
        return Some(to.to_string());
    }
    is_under(path, from).then(|| format!("{to}{}", &path[from.len()..]))
}

fn parent_of(path: &str) -> &str {
    path.rsplit_once('/').map_or("", |(parent, _)| parent)
}

fn name_of(path: &str) -> &str {
    path.rsplit_once('/').map_or(path, |(_, name)| name)
}

impl Step {
    /// The step in plain words, with paths from the folder of the round.
    pub fn words(&self, day: &str) -> String {
        let short = |path: &str| {
            let below = path.strip_prefix(day).unwrap_or(path);
            format!("`{}`", below.trim_start_matches('/'))
        };
        let did = match &self.act {
            Act::Unpack { dir, files } => {
                format!("unpacked {} files into {}", files.len(), short(dir))
            }
            Act::NewFolder { dir } => format!("made the folder {}", short(dir)),
            Act::Save {
                at, style, is_new, ..
            } => {
                let how = match style {
                    _ if *is_new => "",
                    SaveStyle::NewFile => "",
                    SaveStyle::StepAside => ", as Word does",
                    SaveStyle::KeepsABackup => ", as vim does",
                    SaveStyle::InPlace => ", into the file itself",
                };
                let what = if *is_new {
                    "saved the new file"
                } else {
                    "saved"
                };
                format!("{what} {}{how}", short(&at[0]))
            }
            Act::Move {
                from,
                to,
                is_folder,
                ..
            } => {
                let what = if *is_folder { "the folder " } else { "" };
                if parent_of(from) == parent_of(to) {
                    let new = name_of(to);
                    let how = match fold_name(from) == fold_name(to) {
                        true => " (only capitals)",
                        false => "",
                    };
                    format!("renamed {what}{} to `{new}`{how}", short(from))
                } else {
                    format!("moved {what}{} to {}", short(from), short(to))
                }
            }
            Act::Swap { a, b, .. } => {
                format!("gave {} and {} each other's name", short(a), short(b))
            }
            Act::Duplicate {
                from,
                to,
                is_folder,
                ..
            } => {
                let what = if *is_folder { "the folder " } else { "" };
                format!("duplicated {what}{} as {}", short(from), short(to))
            }
            Act::Trash { at, is_folder, .. } => {
                let what = if *is_folder { "the folder " } else { "" };
                format!("deleted {what}{}", short(&at[0]))
            }
            Act::PutBack { path, .. } => format!("put {} back from the trash", short(path)),
            Act::Looks => "waited for the files of the other device".to_string(),
            Act::LidCloses => "closed the lid".to_string(),
            Act::LidOpens => "opened the lid".to_string(),
            Act::InternetGoes => "lost the internet".to_string(),
            Act::InternetComesBack => "got the internet back".to_string(),
        };
        format!(
            "{:>5.1} s later, {}: {did}",
            self.pause.as_secs_f64(),
            device_name(self.device)
        )
    }
}

impl Desk {
    pub fn place_of(&self, paper: usize) -> &str {
        &self.papers[&paper].places[0]
    }

    pub fn text_of(&self, paper: usize) -> &Text {
        &self.papers[&paper].texts[0]
    }

    fn show(&mut self, paper: usize, device: Side) {
        let Some(place) = self.papers.get_mut(&paper).map(|paper| {
            paper.seen[index(device)] = true;
            paper.places[0].clone()
        }) else {
            return;
        };
        self.folders_above_are_on(&place, device);
    }

    fn folders_above_are_on(&mut self, path: &str, device: Side) {
        let mut folder = parent_of(path);
        while !folder.is_empty() {
            self.folders.entry(folder.to_string()).or_default()[index(device)] = true;
            folder = parent_of(folder);
        }
    }

    /// A file came to `path`, by the hand of `device`.
    fn put(&mut self, id: usize, path: &str, texts: Vec<Text>, device: Side) {
        let mut seen = [false; 2];
        seen[index(device)] = true;
        self.saved.extend(texts.iter().cloned());
        self.left.remove(path);
        self.papers.insert(
            id,
            Paper {
                places: vec![path.to_string()],
                texts,
                earlier: Vec::new(),
                any_place: false,
                may_stay: None,
                saved_while_it_moved: false,
                seen,
                done_with: false,
            },
        );
        self.folders_above_are_on(path, device);
    }

    /// A folder with no file left in it can go from the device that did not
    /// empty it.
    fn emptied_folders_may_be_gone(&mut self, device: Side) {
        let other = index(device.other());
        let papers: Vec<String> = (self.papers.values())
            .flat_map(|paper| paper.places.clone())
            .collect();
        for (folder, on) in &mut self.folders {
            if !papers.iter().any(|path| is_under(path, folder)) {
                on[other] = false;
            }
        }
    }

    fn trash_loses_its_way(&mut self, folder: &str) {
        for trashed in self.trash.values_mut() {
            if is_under(&trashed.path, folder) {
                trashed.can_go_back = false;
            }
        }
    }

    fn rekey(&mut self, from: &str, to: &str, device: Side, at_the_same_time: bool) {
        let ids: Vec<usize> = self.papers.keys().copied().collect();
        for id in ids {
            let Some(paper) = self.papers.get_mut(&id) else {
                continue;
            };
            let new: Vec<String> = (paper.places.iter())
                .filter_map(|place| moved(place, from, to))
                .collect();
            if new.is_empty() {
                continue;
            }
            let old = std::mem::replace(&mut paper.places, new);
            paper.done_with |= at_the_same_time;
            if at_the_same_time && (paper.any_place || paper.saved_while_it_moved) {
                paper.places.extend(old);
            } else {
                self.left.extend(old.into_iter().map(|path| (path, device)));
            }
            paper.seen = [false; 2];
            paper.seen[index(device)] = true;
            let places = paper.places.clone();
            for place in &places {
                self.left.remove(place);
            }
            self.folders_above_are_on(&places[0], device);
        }
        let folders: Vec<String> = self.folders.keys().cloned().collect();
        for folder in folders {
            if let Some(new) = moved(&folder, from, to) {
                // An empty folder that this device never had does not come with
                // the move.
                let was_on = self.folders.remove(&folder).unwrap_or_default();
                self.left.remove(&new);
                self.left.insert(folder, device);
                let on = self.folders.entry(new).or_default();
                on[index(device)] |= was_on[index(device)];
            }
        }
        self.trash_loses_its_way(from);
    }

    /// The desk after `step`. `met` is the text that the device had in the file,
    /// for a step at the same time as one of the other device: what the other
    /// one saved can have arrived a moment before, and then the person replaced
    /// or deleted that text knowingly.
    pub fn apply(&mut self, step: &Step, met: Option<&Text>) {
        self.apply_where(step, met, None);
    }

    /// `found` is where the device had the file of the step. A folder that has its new
    /// name there already leaves one right place.
    pub fn apply_where(&mut self, step: &Step, met: Option<&Text>, found: Option<&str>) {
        let device = step.device;
        if let Some(paper) = step.on_both.and_then(|id| self.papers.get_mut(&id)) {
            if !paper.any_place {
                paper.may_stay = paper.texts.first().cloned();
            }
            paper.any_place = true;
            paper.done_with = true;
        }
        match &step.act {
            Act::Unpack { files, .. } => {
                for (id, path, text) in files {
                    self.put(*id, path, vec![text.clone()], device);
                }
            }
            Act::NewFolder { dir } => {
                self.left.remove(dir);
                self.folders.entry(dir.clone()).or_default()[index(device)] = true;
                self.folders_above_are_on(dir, device);
            }
            Act::Save {
                paper,
                at,
                text,
                is_new,
                ..
            } => {
                let can_be_at = match found {
                    Some(found) if at.len() > 1 && found == at[0] => &at[..1],
                    _ => &at[..],
                };
                self.saved.push(text.clone());
                match self.papers.get_mut(paper) {
                    Some(old) => {
                        if step.in_a_moving_folder {
                            old.may_stay = old.texts.first().cloned();
                            old.saved_while_it_moved = true;
                            old.places = can_be_at.to_vec();
                            for place in can_be_at {
                                self.left.remove(place);
                            }
                        }
                        old.earlier.extend(old.texts.iter().cloned());
                        if old.any_place {
                            old.texts.retain(|there| Some(there) != met);
                            old.texts.push(text.clone());
                        } else {
                            old.texts = vec![text.clone()];
                        }
                        old.seen = [false; 2];
                        old.seen[index(device)] = true;
                    }
                    None => {
                        debug_assert!(*is_new);
                        self.put(*paper, &at[0], vec![text.clone()], device);
                        if let Some(new) = self.papers.get_mut(paper) {
                            new.saved_while_it_moved = step.in_a_moving_folder;
                            new.done_with = at.len() > 1;
                            new.places = can_be_at.to_vec();
                        }
                    }
                }
            }
            Act::Move {
                from,
                to,
                at_the_same_time,
                ..
            } => {
                self.rekey(from, to, device, *at_the_same_time);
                self.emptied_folders_may_be_gone(device);
            }
            Act::Swap { a, b, via } => {
                self.rekey(a, via, device, false);
                self.rekey(b, a, device, false);
                self.rekey(via, b, device, false);
                (self.left).retain(|path, _| path != via && !is_under(path, via));
            }
            // An empty folder in it is not copied.
            Act::Duplicate { copies, .. } => {
                for (id, of, path) in copies {
                    let texts = self.papers[of].texts.clone();
                    self.put(*id, path, texts, device);
                }
            }
            Act::Trash {
                slot,
                at,
                at_the_same_time,
                ..
            } => {
                let path = &at[0];
                let ids: Vec<usize> = (self.papers.iter())
                    .filter(|(_, paper)| {
                        let mut places = paper.places.iter();
                        places.any(|place| at.contains(place) || is_under(place, path))
                    })
                    .map(|(id, _)| *id)
                    .collect();
                if *at_the_same_time {
                    // What the other device saves in this moment stays.
                    for id in ids {
                        let Some(paper) = self.papers.get_mut(&id) else {
                            continue;
                        };
                        paper.texts.retain(|text| Some(text) != met);
                    }
                    return;
                }
                // What the other device took out of it a moment ago can still have
                // been in it here, and would come back with it.
                let is_as_it_was =
                    |(left, by): (&String, &Side)| *by == device || !is_under(left, path);
                let mut trashed = Trashed {
                    device,
                    path: path.clone(),
                    papers: Vec::new(),
                    folders: Vec::new(),
                    can_go_back: at.len() == 1 && self.left.iter().all(is_as_it_was),
                };
                for id in ids {
                    if let Some(paper) = self.papers.remove(&id) {
                        let places = paper.places.iter().cloned();
                        self.left.extend(places.map(|path| (path, device)));
                        trashed.papers.push((id, paper));
                    }
                }
                let below: Vec<String> = (self.folders.keys())
                    .filter(|folder| *folder == path || is_under(folder, path))
                    .cloned()
                    .collect();
                for folder in below {
                    let on = self.folders.remove(&folder).unwrap_or_default();
                    self.left.insert(folder.clone(), device);
                    if on[index(device)] {
                        trashed.folders.push(folder);
                    }
                }
                self.trash_loses_its_way(path);
                self.trash.insert(*slot, trashed);
                self.emptied_folders_may_be_gone(device);
            }
            Act::PutBack { slot, .. } => {
                let Some(trashed) = self.trash.remove(slot) else {
                    return;
                };
                for folder in trashed.folders {
                    self.left.remove(&folder);
                    self.folders.entry(folder).or_default()[index(device)] = true;
                }
                for (id, paper) in trashed.papers {
                    self.put(id, &paper.places[0], paper.texts, device);
                }
            }
            Act::Looks
            | Act::LidCloses
            | Act::LidOpens
            | Act::InternetGoes
            | Act::InternetComesBack => {}
        }
    }

    /// Whether a name is free for the person on `device`, who sees one name in two
    /// spellings as one, and does not take the name of something in the trash.
    fn is_free(&self, device: Side, path: &str) -> bool {
        let key = fold_name(path);
        let is_it = |taken: &str| {
            let taken = fold_name(taken);
            taken == key || is_under(&taken, &key)
        };
        !(self.papers.values().flat_map(|paper| &paper.places)).any(|place| is_it(place))
            && !self.folders.keys().any(|folder| is_it(folder))
            && !self.trash.values().any(|trashed| is_it(&trashed.path))
            && !(self.left.iter()).any(|(path, by)| *by != device && is_it(path))
    }
}

/// A tree on one side: the hash of the content of each file, by its path.
pub type Tree = BTreeMap<String, String>;

/// What is wrong on the two sides, against the desk of the person. `hash_of` is
/// the hash that the trees hold. `old_text_may_stay` is for a cloud folder on a
/// disk ([`Paper`]): in Google Drive a save goes into the renamed object.
pub fn wrong(
    desk: &Desk,
    seed: u64,
    here: &Tree,
    there: &Tree,
    hash_of: &dyn Fn(&[u8]) -> String,
    old_text_may_stay: bool,
) -> Vec<Violation> {
    let mut found = Vec::new();
    for (side, tree) in [(Side::Local, here), (Side::Cloud, there)] {
        let hash_of = |text: &Text| hash_of(&text.bytes(seed));
        found.extend(wrong_on(desk, side, tree, &hash_of, old_text_may_stay));
    }
    // Each wrong file is named at its place, and at the one where it is instead.
    let named: BTreeSet<String> = (found.iter())
        .flat_map(|wrong| [Some(wrong.path.as_str()), wrong.detail.split('`').nth(1)])
        .flatten()
        .map(compose_name)
        .collect();
    let mut differ = sides_differ(here, there);
    differ.retain(|wrong| !named.contains(&wrong.path));
    found.extend(differ);
    found
}

/// The paths where the two sides do not hold the same.
pub fn sides_differ(here: &Tree, there: &Tree) -> Vec<Violation> {
    let compose = |tree: &Tree| -> BTreeMap<String, String> {
        let files = tree.iter();
        files
            .map(|(path, hash)| (compose_name(path), hash.clone()))
            .collect()
    };
    let (here, there) = (compose(here), compose(there));
    let paths: BTreeSet<&String> = here.keys().chain(there.keys()).collect();
    (paths.into_iter())
        .filter(|path| here.get(*path) != there.get(*path))
        .map(|path| violation("sides-differ", path, "is not the same on both sides"))
        .collect()
}

/// Whether one device deleted, renamed, or moved what `violation` found again, and
/// the other one gave a folder above it another name or place within `apart` of
/// that. `at` holds the second of each step.
pub fn its_folder_moved(story: &Story, at: &[f64], violation: &Violation, apart: Duration) -> bool {
    let steps = || story.steps.iter().zip(at);
    // What the person took away from a place: a file or a folder that was deleted,
    // or a file that got another name or place.
    let mut taken = steps().filter_map(|(step, at)| match &step.act {
        Act::Trash { at: places, .. } => Some((step.device, places.clone(), *at)),
        Act::Move {
            from,
            is_folder: false,
            ..
        } => Some((step.device, vec![from.clone()], *at)),
        _ => None,
    });
    // Where it is again, and where it was deleted.
    let deleted_at = violation.detail.split('`').nth(1);
    let wrong: Vec<String> = [Some(violation.path.as_str()), deleted_at]
        .into_iter()
        .flatten()
        .map(fold_name)
        .collect();
    let is_it = |taken: &str| {
        let taken = fold_name(taken);
        let mut wrong = wrong.iter();
        wrong.any(|path| *path == taken || is_under(path, &taken))
    };
    taken.any(|(device, places, taken_at)| {
        steps().any(|(step, at)| {
            let folders: Vec<(&String, &String)> = match &step.act {
                Act::Move {
                    from,
                    to,
                    is_folder: true,
                    ..
                } => vec![(from, to)],
                Act::Swap { a, b, .. } => vec![(a, b), (b, a)],
                _ => return false,
            };
            let went_with = |from: &str, to: &str| {
                places.iter().any(|place| {
                    let is_or_was_in = |folder| place == folder || is_under(place, folder);
                    // It can also come back in the folder under its new name.
                    let along = moved(place, from, to);
                    (is_or_was_in(from) || is_or_was_in(to))
                        && (is_it(place) || along.is_some_and(|new| is_it(&new)))
                })
            };
            step.device != device
                && (at - taken_at).abs() <= apart.as_secs_f64()
                && (folders.into_iter()).any(|(from, to)| went_with(from, to))
        })
    })
}

/// Whether the other device gave the file at `path`, or its folder, another name while
/// this one saved it.
pub fn renamed_there_and_saved_here(story: &Story, path: &str) -> bool {
    let is_it = |place: &str| fold_name(place) == fold_name(path);
    let saves = |rename: &Step, from: &str, to: &str| {
        let mut steps = story.steps.iter().filter(|step| step.device == Side::Local);
        steps.any(|step| match &step.act {
            Act::Save { .. } if rename.on_both.is_some() => {
                step.on_both == rename.on_both && (is_it(from) || is_it(to))
            }
            Act::Save { at, .. } => {
                rename.in_a_moving_folder
                    && step.in_a_moving_folder
                    && at.iter().any(|place| {
                        is_it(place) || moved(place, from, to).is_some_and(|new| is_it(&new))
                    })
            }
            _ => false,
        })
    };
    let mut steps = story.steps.iter().filter(|step| step.device == Side::Cloud);
    steps.any(|step| match &step.act {
        Act::Move { from, to, .. } => saves(step, from, to),
        _ => false,
    })
}

/// Whether the other device took the folder of `path` away and gave its name to
/// another folder within `apart`.
pub fn another_folder_took_the_name(
    story: &Story,
    at: &[f64],
    path: &str,
    apart: Duration,
) -> bool {
    let steps = || {
        let steps = story.steps.iter().zip(at);
        steps.filter(|(step, _)| step.device == Side::Cloud)
    };
    // Another reason for the file to be gone from there.
    let taken_later = |since: f64| {
        let mut steps = story.steps.iter().zip(at);
        steps.any(|(step, at)| {
            let places = match &step.act {
                Act::Move { from, .. } => std::slice::from_ref(from),
                Act::Trash { at, .. } => at,
                _ => return false,
            };
            *at > since && (places.iter()).any(|place| path == place || is_under(path, place))
        })
    };
    steps().any(|(step, left)| match &step.act {
        Act::Swap { a, b, .. } => (is_under(path, a) || is_under(path, b)) && !taken_later(*left),
        Act::Move {
            from: folder,
            is_folder: true,
            ..
        } if is_under(path, folder) && !taken_later(*left) => steps().any(|(step, came)| {
            let new = match &step.act {
                Act::Move { to, .. } => to,
                Act::NewFolder { dir } | Act::Unpack { dir, .. } => dir,
                _ => return false,
            };
            new == folder && (0.0..=apart.as_secs_f64()).contains(&(came - left))
        }),
        _ => false,
    })
}

/// Whether this device gave the folder of `path` another name, and lost its way to the
/// cloud within `right_after` of that.
pub fn the_cloud_left_after_a_rename(
    story: &Story,
    at: &[f64],
    path: &str,
    right_after: Duration,
) -> bool {
    let steps = || story.steps.iter().zip(at);
    let mut renamed = steps().filter_map(|(step, at)| match &step.act {
        Act::Move {
            from,
            is_folder: true,
            ..
        } if step.device == Side::Local && is_under(path, from) => Some(*at),
        _ => None,
    });
    let left = |since: f64| {
        steps().any(|(step, at)| {
            matches!(step.act, Act::InternetGoes)
                && (0.0..=right_after.as_secs_f64()).contains(&(at - since))
        })
    };
    renamed.any(left)
}

/// The place of `paper` that holds its text from before a rename and a save at the
/// same time. `there` gives the hash of the file at a place.
fn old_text_at<'a>(
    paper: &Paper,
    hash_of: &dyn Fn(&Text) -> String,
    there: impl Fn(&str) -> Option<&'a str>,
) -> Option<String> {
    let old = hash_of(paper.may_stay.as_ref()?);
    let mut places = (paper.places.iter())
        .filter(|_| paper.places.len() > 1)
        .map(|place| compose_name(place));
    places.find(|place| there(place) == Some(old.as_str()))
}

/// The files with a text from before a rename and a save at the same time.
pub fn old_texts(desk: &Desk, tree: &Tree, hash_of: &dyn Fn(&Text) -> String) -> usize {
    let tree: BTreeMap<String, &str> = (tree.iter())
        .map(|(path, hash)| (compose_name(path), hash.as_str()))
        .collect();
    let there = |place: &str| tree.get(place).copied();
    let papers = desk.papers.values();
    papers
        .filter(|paper| old_text_at(paper, hash_of, there).is_some())
        .count()
}

/// Whether `copy` is a conflict copy, the same on both sides, that holds an earlier text
/// of a file which has its newest text at its name there.
pub fn is_a_copy_from_before(
    desk: &Desk,
    seed: u64,
    trees: &[Tree; 2],
    copy: &str,
    hash_of: &dyn Fn(&[u8]) -> String,
) -> bool {
    let Some((stem, rest)) = copy.rsplit_once("~conflict-") else {
        return false;
    };
    let extension = rest.rfind('.').map_or("", |dot| &rest[dot..]);
    let name = compose_name(&format!("{stem}{extension}"));
    let trees = trees.each_ref().map(|tree| -> BTreeMap<String, &String> {
        let files = tree.iter();
        files
            .map(|(path, hash)| (compose_name(path), hash))
            .collect()
    });
    let hold = |path: &str, text: &Text| {
        let (path, hash) = (compose_name(path), hash_of(&text.bytes(seed)));
        (trees.iter()).all(|tree| tree.get(&path).is_some_and(|there| **there == hash))
    };
    desk.papers.values().any(|paper| {
        matches!(&paper.texts[..], [newest] if hold(&name, newest) && !hold(copy, newest))
            && paper.places.iter().any(|place| compose_name(place) == name)
            && paper.earlier.iter().any(|text| hold(copy, text))
    })
}

fn violation(kind: &str, path: &str, detail: impl Into<String>) -> Violation {
    Violation {
        kind: kind.to_string(),
        path: path.to_string(),
        detail: detail.into(),
    }
}

fn wrong_on(
    desk: &Desk,
    side: Side,
    tree: &Tree,
    hash_of: &dyn Fn(&Text) -> String,
    old_text_may_stay: bool,
) -> Vec<Violation> {
    let on = device_name(side);
    let mut left: BTreeMap<String, (String, String)> = (tree.iter())
        .map(|(path, hash)| (compose_name(path), (path.clone(), hash.clone())))
        .collect();
    let mut found = Vec::new();
    let mut not_there = Vec::new();
    // What is right goes first, so that a wrong file is not taken for it.
    let (free, placed): (Vec<_>, Vec<_>) = (desk.papers.values())
        .filter(|paper| !paper.texts.is_empty())
        .partition(|paper| paper.any_place);
    for paper in placed {
        let hash = hash_of(&paper.texts[0]);
        let right = (paper.places.iter().map(|place| compose_name(place)))
            .find(|place| left.get(place).is_some_and(|(_, there)| *there == hash));
        match right {
            Some(place) => {
                left.remove(&place);
            }
            None => not_there.push((paper, hash)),
        }
    }
    let mut saved_together = BTreeSet::new();
    for paper in free {
        let mut keys = Vec::new();
        for text in &paper.texts {
            let hash = hash_of(text);
            let there = (left.iter())
                .find(|(_, (_, there))| *there == hash)
                .map(|(key, _)| key.clone());
            match there {
                Some(key) => {
                    left.remove(&key);
                    keys.push(key);
                }
                None => found.push(violation(
                    "lost-text",
                    &paper.places[0],
                    format!("a text that somebody saved is nowhere on {on}"),
                )),
            }
            saved_together.insert(hash);
        }
        let mut places = paper.places.iter().map(|place| compose_name(place));
        if keys.len() == paper.texts.len() && !places.any(|place| keys.contains(&place)) {
            let detail = format!("each text is there, and no file has this name on {on}");
            found.push(violation("lost-name", &paper.places[0], detail));
        }
    }
    for (paper, hash) in not_there {
        let place = &paper.places[0];
        let at_a_place = (paper.places.iter().map(|place| compose_name(place)))
            .find(|place| left.contains_key(place));
        let elsewhere = (left.iter())
            .find(|(_, (_, there))| *there == hash)
            .map(|(key, (path, _))| (key.clone(), path.clone()));
        if let Some((key, path)) = elsewhere {
            left.remove(&key);
            found.push(violation(
                "wrong-place",
                place,
                format!("is at `{path}` on {on}"),
            ));
        } else if let Some(at) = at_a_place {
            left.remove(&at);
            found.push(violation(
                "wrong-content",
                place,
                format!("does not have its last text on {on}"),
            ));
        } else {
            found.push(violation("missing", place, format!("is not on {on}")));
        }
    }
    if old_text_may_stay {
        for paper in desk.papers.values() {
            if let Some(key) = old_text_at(paper, hash_of, |key| {
                left.get(key).map(|(_, there)| there.as_str())
            }) {
                left.remove(&key);
            }
        }
    }
    let gone: BTreeSet<String> = desk.left.keys().map(|path| compose_name(path)).collect();
    let saved: BTreeSet<String> = match left.is_empty() {
        true => BTreeSet::new(),
        false => desk.saved.iter().map(hash_of).collect(),
    };
    for (key, (path, hash)) in left {
        let deleted = (desk.trash.values())
            .flat_map(|trashed| &trashed.papers)
            .find(|(_, paper)| paper.texts.iter().any(|text| hash_of(text) == hash));
        let mut from_before = desk.papers.values().filter_map(|paper| {
            let renamed = paper.places.len() > 1;
            paper.may_stay.as_ref().filter(|_| renamed)
        });
        let (kind, detail) = if !saved.contains(&hash) {
            ("broken-file", "holds what nobody saved".to_string())
        } else if from_before.any(|text| hash_of(text) == hash) {
            let detail = "has the text from before a rename and a save at the same time";
            ("old-text", detail.to_string())
        } else if saved_together.contains(&hash) {
            ("too-many-copies", "is one more copy of a text".to_string())
        } else if path.contains("~conflict-") {
            (
                "needless-copy",
                "is a conflict copy that nobody caused".to_string(),
            )
        } else if let Some((_, paper)) = deleted {
            let detail = format!("is the file that was deleted at `{}`", paper.places[0]);
            ("came-back", detail)
        } else if gone.contains(&key) {
            ("old-place", "got another name or place".to_string())
        } else {
            ("stray-file", "is a file that nobody made".to_string())
        };
        found.push(violation(kind, &path, format!("{detail}, on {on}")));
    }
    found
}

const FILES: &[&str] = &[
    "plan.txt",
    "notes.md",
    "budget.xlsx",
    "letter.docx",
    "Invoice 12.pdf",
    "Résumé.docx",
    "to-do list.txt",
    "meeting.md",
    "recipe.txt",
    "Übersicht.xlsx",
    "café menu.txt",
    "party 🎉.txt",
    "contract final.docx",
    "contract final v2.docx",
    "IMG_2041.jpg",
    "slides.key",
    "naïve plan.txt",
    "¿qué hacer?.txt",
];
const FOLDERS: &[&str] = &[
    "Trip",
    "Invoices",
    "Photos",
    "Old",
    "Work",
    "House",
    "Música",
    "Archive",
    "School",
    "Taxes 2026",
    "Für Oma",
    "Ideas 💡",
    "new project",
    "Reading",
];

/// What the acts of one device may touch.
#[derive(Clone, Debug, Default)]
struct Scope {
    within: Option<String>,
    /// These files alone, and no folder.
    papers: Option<BTreeSet<usize>>,
    /// Nothing that the device would have to wait for.
    only_seen: bool,
    short_pauses: bool,
}

struct Planner {
    rng: Rng,
    desk: Desk,
    steps: Vec<Step>,
    actions: usize,
    day: String,
    setting: Setting,
    next: u64,
    unpacked: usize,
}

/// What a story is drawn for.
#[derive(Clone, Copy, Debug, Default)]
pub struct Setting {
    pub on_drive: bool,
    /// The person has no other device: the cloud only gets what this one does.
    pub one_device: bool,
}

/// The story of a round.
pub fn story(seed: u64, round: u64, setting: Setting) -> Story {
    let mut planner = scenes(seed, round, setting);
    // Drawn after everything else, so that it changes no step before it.
    if !setting.one_device && planner.rng.chance(20) {
        planner.two_names_there_and_back();
    }
    Story {
        round,
        day: planner.day,
        steps: planner.steps,
        actions: planner.actions,
    }
}

/// The scenes of a round, without its ending.
fn scenes(seed: u64, round: u64, setting: Setting) -> Planner {
    // Neighbouring seeds must not give one stream, so the seed goes through a
    // hash.
    let digest = Sha256::digest(format!("a round of a person, {seed}, {round}"));
    let start = u64::from_le_bytes(digest[..8].try_into().expect("8 bytes"));
    let mut planner = Planner {
        // Without the lowest bit, a round that was red once is the same story
        // when it runs again by its seed and its number.
        rng: Rng::new(start & !1),
        desk: Desk::default(),
        steps: Vec::new(),
        actions: 0,
        day: format!("Day {round:04}"),
        setting,
        next: 0,
        unpacked: 0,
    };
    planner.day_begins();
    let wanted = 15 + planner.rng.below_usize(26);
    while planner.actions < wanted {
        planner.scene();
    }
    planner
}

impl Planner {
    fn id(&mut self) -> usize {
        self.next += 1;
        self.next as usize
    }

    fn text(&mut self, path: &str) -> Text {
        self.next += 1;
        let size = match self.rng.below(20) {
            0 if !self.setting.on_drive => 200_000 + self.rng.below(800_000),
            1..=4 => 8_000 + self.rng.below(24_000),
            _ => 90 + self.rng.below(3_000),
        };
        Text {
            label: path.to_string(),
            version: self.next,
            size,
        }
    }

    fn pause(&mut self, short: bool) -> Duration {
        let ms = match self.rng.below(100) {
            _ if short => 100 + self.rng.below(1_400),
            0..=44 => 200 + self.rng.below(600),
            45..=79 => 800 + self.rng.below(2_200),
            80..=94 => 3_000 + self.rng.below(5_000),
            _ => 8_000 + self.rng.below(12_000),
        };
        Duration::from_millis(ms)
    }

    fn push(&mut self, device: Side, act: Act, pause: Duration, touches: &[usize]) {
        let mut sees = Vec::new();
        for id in touches {
            let paper = &self.desk.papers[id];
            if !paper.seen[index(device)] && !paper.done_with {
                sees.push((paper.places[0].clone(), paper.texts[0].clone()));
                self.desk.show(*id, device);
            }
        }
        let step = Step {
            pause,
            device,
            act,
            sees,
            on_both: None,
            in_a_moving_folder: false,
        };
        self.desk.apply(&step, None);
        self.steps.push(step);
        self.actions += 1;
    }

    /// The person waits until `device` shows these files.
    fn look(&mut self, device: Side, papers: &[usize]) {
        let unseen: Vec<usize> = (papers.iter().copied())
            .filter(|id| !self.desk.papers[id].seen[index(device)])
            .collect();
        if !unseen.is_empty() {
            self.push(device, Act::Looks, Duration::ZERO, &unseen);
            self.actions -= 1;
        }
    }

    fn day_begins(&mut self) {
        let device = self.device();
        for _ in 0..2 {
            self.unpack(device, 4, &Scope::default());
        }
        self.unpacked = 0;
    }

    fn device(&mut self) -> Side {
        match self.rng.chance(60) || self.setting.one_device {
            true => Side::Local,
            false => Side::Cloud,
        }
    }

    /// The files that `scope` lets `device` touch.
    fn papers(&self, device: Side, scope: &Scope) -> Vec<usize> {
        let papers = self.desk.papers.iter();
        papers
            .filter(|(id, paper)| {
                !paper.done_with
                    && scope.papers.as_ref().is_none_or(|only| only.contains(id))
                    && (scope.within.as_ref())
                        .is_none_or(|folder| is_under(&paper.places[0], folder))
                    && (!scope.only_seen || paper.seen[index(device)])
            })
            .map(|(id, _)| *id)
            .collect()
    }

    fn under(&self, folder: &str) -> Vec<usize> {
        let papers = self.desk.papers.iter();
        papers
            .filter(|(_, paper)| paper.places.iter().any(|place| is_under(place, folder)))
            .map(|(id, _)| *id)
            .collect()
    }

    /// The folders that `device` may rename, move, copy, or delete.
    fn folders(&self, device: Side, scope: &Scope) -> Vec<String> {
        if scope.papers.is_some() {
            return Vec::new();
        }
        let mine = self.papers(device, scope);
        let folders = self.desk.folders.iter();
        folders
            .filter(|(folder, on)| {
                let below = self.under(folder);
                **folder != self.day
                    && scope
                        .within
                        .as_ref()
                        .is_none_or(|top| is_under(folder, top))
                    && below.iter().all(|id| mine.contains(id))
                    && (!below.is_empty() || on[index(device)])
            })
            .map(|(folder, _)| folder.clone())
            .collect()
    }

    /// The folders that `device` can put something into, each with a file in it
    /// that the device must show first.
    fn targets(&self, device: Side, scope: &Scope) -> Vec<(String, Option<usize>)> {
        let mine = self.papers(device, scope);
        let folders = self.desk.folders.iter();
        folders
            .filter(|(folder, _)| {
                (scope.within.as_ref()).is_none_or(|top| *folder == top || is_under(folder, top))
            })
            .filter_map(|(folder, on)| {
                let below = self.under(folder);
                if below.iter().any(|id| self.desk.papers[id].done_with) && *folder != self.day {
                    return None;
                }
                let known = below.iter().copied();
                let known: Vec<usize> = known
                    .filter(|id| mine.contains(id) || self.desk.papers[id].seen[index(device)])
                    .collect();
                match known.first() {
                    Some(id) => Some((folder.clone(), Some(*id))),
                    None => on[index(device)].then(|| (folder.clone(), None)),
                }
            })
            .collect()
    }

    /// A free name in `folder`, from the names that people give.
    fn name_in(&mut self, device: Side, folder: &str, names: &[&str]) -> String {
        for _ in 0..12 {
            let path = format!("{folder}/{}", self.rng.pick(names));
            if self.desk.is_free(device, &path) {
                return path;
            }
        }
        loop {
            let name = self.rng.pick(names);
            let number = 2 + self.rng.below(900);
            let name = match name.rsplit_once('.') {
                Some((stem, extension)) => format!("{stem} {number}.{extension}"),
                None => format!("{name} {number}"),
            };
            let path = format!("{folder}/{name}");
            if self.desk.is_free(device, &path) {
                return path;
            }
        }
    }

    /// One act of `device`. `false` when the drawn one is not possible now.
    fn act(&mut self, device: Side, scope: &Scope) -> bool {
        let pause = self.pause(scope.short_pauses);
        let files = self.papers(device, scope);
        let folders = self.folders(device, scope);
        let targets = self.targets(device, scope);
        let one_file = (!files.is_empty()).then(|| *self.rng.pick(&files));
        let one_folder = (!folders.is_empty()).then(|| self.rng.pick(&folders).clone());
        let target = (!targets.is_empty()).then(|| self.rng.pick(&targets).clone());
        let place_of = |planner: &Self, id: usize| planner.desk.papers[&id].places[0].clone();
        match self.rng.below(38) {
            0..=4 => {
                let Some((folder, shown)) = target else {
                    return false;
                };
                let path = self.name_in(device, &folder, FILES);
                let (paper, text) = (self.id(), self.text(&path));
                let act = Act::Save {
                    paper,
                    at: vec![path],
                    text,
                    style: SaveStyle::NewFile,
                    is_new: true,
                };
                self.push(device, act, pause, &Vec::from_iter(shown));
            }
            5..=10 => {
                let Some(paper) = one_file else {
                    return false;
                };
                let at = self.desk.papers[&paper].places.clone();
                let text = self.text(&at[0]);
                let style = match device {
                    Side::Local => *self.rng.pick(&[
                        SaveStyle::NewFile,
                        SaveStyle::NewFile,
                        SaveStyle::StepAside,
                        SaveStyle::KeepsABackup,
                        SaveStyle::InPlace,
                    ]),
                    // Another device brings a whole file at once.
                    Side::Cloud => SaveStyle::NewFile,
                };
                let act = Act::Save {
                    paper,
                    at,
                    text,
                    style,
                    is_new: false,
                };
                self.push(device, act, pause, &[paper]);
            }
            11..=14 => {
                let Some(id) = one_file else {
                    return false;
                };
                let from = place_of(self, id);
                let to = self.name_in(device, parent_of(&from), FILES);
                self.move_it(device, from, to, false, pause, &[id]);
            }
            15..=18 => {
                let (Some(id), Some((folder, shown))) = (one_file, target) else {
                    return false;
                };
                let from = place_of(self, id);
                let to = format!("{folder}/{}", name_of(&from));
                if !self.desk.is_free(device, &to) {
                    return false;
                }
                let mut touches = vec![id];
                touches.extend(shown);
                self.move_it(device, from, to, false, pause, &touches);
            }
            19..=21 => {
                let Some(id) = one_file else {
                    return false;
                };
                let at = vec![place_of(self, id)];
                let slot = self.id();
                let act = Act::Trash {
                    slot,
                    at,
                    is_folder: false,
                    at_the_same_time: false,
                };
                self.push(device, act, pause, &[id]);
            }
            22..=24 => return self.put_back(device, scope, pause),
            25 => {
                let Some(folder) = one_folder else {
                    return false;
                };
                // Somebody who deletes everything is another story.
                let below = self.under(&folder);
                if below.len() * 2 > self.desk.papers.len() {
                    return false;
                }
                let slot = self.id();
                let act = Act::Trash {
                    slot,
                    at: vec![folder],
                    is_folder: true,
                    at_the_same_time: false,
                };
                self.push(device, act, pause, &below);
            }
            26..=27 => {
                let (Some((folder, shown)), None) = (target, &scope.papers) else {
                    return false;
                };
                let dir = self.name_in(device, &folder, FOLDERS);
                self.push(
                    device,
                    Act::NewFolder { dir },
                    pause,
                    &Vec::from_iter(shown),
                );
            }
            28..=29 => {
                let Some(from) = one_folder else {
                    return false;
                };
                let to = self.name_in(device, parent_of(&from), FOLDERS);
                let below = self.under(&from);
                self.move_it(device, from, to, true, pause, &below);
            }
            30..=31 => {
                let (Some(from), Some((folder, shown))) = (one_folder, target) else {
                    return false;
                };
                let to = format!("{folder}/{}", name_of(&from));
                if folder == from || is_under(&folder, &from) || !self.desk.is_free(device, &to) {
                    return false;
                }
                let mut below = self.under(&from);
                below.extend(shown);
                self.move_it(device, from, to, true, pause, &below);
            }
            32..=33 => {
                let whole_folder = self.rng.chance(30);
                let (from, below) = match (whole_folder, one_folder, one_file) {
                    (true, Some(folder), _) => (folder.clone(), self.under(&folder)),
                    (_, _, Some(id)) => (place_of(self, id), vec![id]),
                    _ => return false,
                };
                return self.duplicate(device, from, below, pause);
            }
            34 => {
                let pair = match self.rng.chance(50) && folders.len() > 1 {
                    true => (folders.clone(), true),
                    false => (files.iter().map(|id| place_of(self, *id)).collect(), false),
                };
                return self.swap(device, pair.0, pair.1, pause);
            }
            35 => {
                if scope.papers.is_some()
                    || self.unpacked >= if self.setting.on_drive { 1 } else { 2 }
                {
                    return false;
                }
                let most = if self.setting.on_drive { 8 } else { 30 };
                return self.unpack(device, most, scope);
            }
            36 => {
                let is_folder = self.rng.chance(50);
                let (from, below) = match (is_folder, one_folder, one_file) {
                    (true, Some(folder), _) => (folder.clone(), self.under(&folder)),
                    (_, _, Some(id)) => (place_of(self, id), vec![id]),
                    _ => return false,
                };
                let to = format!(
                    "{}/{}",
                    parent_of(&from),
                    other_capitals(name_of(&from), &mut self.rng)
                );
                if to == from {
                    return false;
                }
                let is_folder = self.desk.folders.contains_key(&from);
                self.move_it(device, from, to, is_folder, pause, &below);
            }
            _ => {
                let Some(id) = one_file else {
                    return false;
                };
                let from = place_of(self, id);
                let sign = *self.rng.pick(&[" 😀", " é", " ñandú", " 日本", " ❤️"]);
                let (stem, extension) = from.rsplit_once('.').unwrap_or((&from, "txt"));
                let to = format!("{stem}{sign}.{extension}");
                if !self.desk.is_free(device, &to) || name_of(&to).len() > 120 {
                    return false;
                }
                self.move_it(device, from, to, false, pause, &[id]);
            }
        }
        true
    }

    fn move_it(
        &mut self,
        device: Side,
        from: String,
        to: String,
        is_folder: bool,
        pause: Duration,
        touches: &[usize],
    ) {
        let act = Act::Move {
            from,
            to,
            is_folder,
            at_the_same_time: false,
        };
        self.push(device, act, pause, touches);
    }

    fn put_back(&mut self, device: Side, scope: &Scope, pause: Duration) -> bool {
        if scope.papers.is_some() {
            return false;
        }
        let slots: Vec<(usize, String)> = (self.desk.trash.iter())
            .filter(|(_, trashed)| {
                let parent = parent_of(&trashed.path);
                trashed.device == device
                    && trashed.can_go_back
                    && (scope.within.as_ref()).is_none_or(|top| is_under(&trashed.path, top))
                    && (parent == self.day
                        || (self.desk.folders.get(parent)).is_some_and(|on| on[index(device)]))
            })
            .map(|(slot, trashed)| (*slot, trashed.path.clone()))
            .collect();
        if slots.is_empty() {
            return false;
        }
        let (slot, path) = self.rng.pick(&slots).clone();
        self.push(device, Act::PutBack { slot, path }, pause, &[]);
        true
    }

    fn duplicate(
        &mut self,
        device: Side,
        from: String,
        below: Vec<usize>,
        pause: Duration,
    ) -> bool {
        let is_folder = self.desk.folders.contains_key(&from);
        if below.len() > if self.setting.on_drive { 6 } else { 40 } || self.desk.papers.len() > 150
        {
            return false;
        }
        let to = match from.rsplit_once('.') {
            Some((stem, extension)) if !is_folder => format!("{stem} copy.{extension}"),
            _ => format!("{from} copy"),
        };
        if !self.desk.is_free(device, &to) || name_of(&to).len() > 120 {
            return false;
        }
        let mut copies = Vec::new();
        for of in &below {
            let place = &self.desk.papers[of].places[0];
            let Some(path) = moved(place, &from, &to) else {
                return false;
            };
            copies.push((self.id(), *of, path));
        }
        let act = Act::Duplicate {
            from,
            to,
            is_folder,
            copies,
        };
        self.push(device, act, pause, &below);
        true
    }

    fn swap(
        &mut self,
        device: Side,
        things: Vec<String>,
        are_folders: bool,
        pause: Duration,
    ) -> bool {
        if things.len() < 2 {
            return false;
        }
        let a = self.rng.pick(&things).clone();
        let next_to_it: Vec<String> = (things.into_iter())
            .filter(|other| *other != a && parent_of(other) == parent_of(&a))
            .collect();
        if next_to_it.is_empty() {
            return false;
        }
        let b = self.rng.pick(&next_to_it).clone();
        let touches: Vec<usize> = match are_folders {
            true => [self.under(&a), self.under(&b)].concat(),
            false => (self.desk.papers.iter())
                .filter(|(_, paper)| [&a, &b].contains(&&paper.places[0]))
                .map(|(id, _)| *id)
                .collect(),
        };
        let via = format!("{}/swap {}", parent_of(&a), self.next);
        self.push(device, Act::Swap { a, b, via }, pause, &touches);
        true
    }

    fn unpack(&mut self, device: Side, most: usize, scope: &Scope) -> bool {
        let targets = self.targets(device, scope);
        let (folder, shown) = match targets.is_empty() {
            true => (self.day.clone(), None),
            false => self.rng.pick(&targets).clone(),
        };
        self.unpacked += 1;
        let dir = self.name_in(device, &folder, FOLDERS);
        let count = match most > 8 {
            true => 30,
            false => 3 + self.rng.below_usize(most - 2),
        };
        let mut files: Vec<(usize, String, Text)> = Vec::new();
        for number in 0..count {
            let below = match number % 5 {
                3 => format!("{dir}/details"),
                _ => dir.clone(),
            };
            let path = match most > 8 {
                true => format!("{below}/IMG_{:04}.jpg", 1_000 + number),
                false => {
                    let name = FILES[(self.rng.below_usize(FILES.len()) + number) % FILES.len()];
                    let path = format!("{below}/{name}");
                    if files.iter().any(|(_, taken, _)| *taken == path) {
                        format!("{below}/{number} {name}")
                    } else {
                        path
                    }
                }
            };
            let (id, text) = (self.id(), self.text(&path));
            files.push((id, path, text));
        }
        let pause = self.pause(scope.short_pauses);
        self.push(
            device,
            Act::Unpack { dir, files },
            pause,
            &Vec::from_iter(shown),
        );
        true
    }

    /// Up to `count` acts of one device.
    fn acts(&mut self, device: Side, count: usize, scope: &Scope) {
        let mut done = 0;
        for _ in 0..count * 12 {
            if done == count {
                break;
            }
            done += usize::from(self.act(device, scope));
        }
    }

    fn scene(&mut self) {
        match self.rng.below(100) {
            scene if scene < if self.setting.one_device { 91 } else { 55 } => {
                let device = self.device();
                let count = 2 + self.rng.below_usize(6);
                self.acts(device, count, &Scope::default());
            }
            55..=64 => self.both_in_their_own_folder(),
            65..=74 => self.both_in_one_folder(),
            75..=82 => self.both_on_one_file(),
            83..=90 => self.a_folder_moves_while_the_other_one_works_in_it(),
            91..=95 => self.the_lid_is_closed(),
            _ => self.no_internet(),
        }
    }

    fn both_in_their_own_folder(&mut self) {
        let tops: Vec<String> = (self.folders(Side::Local, &Scope::default()).into_iter())
            .filter(|folder| parent_of(folder) == self.day && !self.under(folder).is_empty())
            .collect();
        if tops.len() < 2 {
            return;
        }
        let first = self.rng.pick(&tops).clone();
        let others: Vec<String> = tops.into_iter().filter(|top| *top != first).collect();
        let second = self.rng.pick(&others).clone();
        let [here, there] = [first, second].map(|folder| Scope {
            within: Some(folder),
            short_pauses: true,
            ..Scope::default()
        });
        self.take_turns(&here, &there);
    }

    fn both_in_one_folder(&mut self) {
        let folders: Vec<String> = (self.folders(Side::Local, &Scope::default()).into_iter())
            .filter(|folder| self.under(folder).len() > 3)
            .collect();
        if folders.is_empty() {
            return;
        }
        let folder = self.rng.pick(&folders).clone();
        let papers = self.under(&folder).into_iter();
        let (here, there): (Vec<_>, Vec<_>) = papers.partition(|id| id % 2 == 0);
        let [here, there] = [here, there].map(|papers| Scope {
            within: Some(folder.clone()),
            papers: Some(papers.into_iter().collect()),
            short_pauses: true,
            ..Scope::default()
        });
        self.take_turns(&here, &there);
    }

    fn take_turns(&mut self, here: &Scope, there: &Scope) {
        for _ in 0..2 + self.rng.below_usize(3) {
            self.acts(Side::Local, 1, here);
            self.acts(Side::Cloud, 1, there);
        }
    }

    /// Both devices have the file open. Each saves it, or one of them deletes it
    /// or gives it another name.
    fn both_on_one_file(&mut self) {
        let files = self.papers(Side::Local, &Scope::default());
        if files.is_empty() {
            return;
        }
        let paper = *self.rng.pick(&files);
        let place = self.desk.papers[&paper].places[0].clone();
        for device in [Side::Local, Side::Cloud] {
            self.look(device, &[paper]);
        }
        let first = self.device();
        let (saved, other) = (self.text(&place), self.text(&place));
        let save = |device: Side, at: Vec<String>, text: Text| {
            let act = Act::Save {
                paper,
                at,
                text,
                style: SaveStyle::NewFile,
                is_new: false,
            };
            (device, act)
        };
        let base = self.desk.papers[&paper].texts[0].clone();
        let what = self.rng.below(3);
        let new_name = self.name_in(first, parent_of(&place), FILES);
        let mut acts = match what {
            0 => vec![
                save(first, vec![place.clone()], saved),
                save(first.other(), vec![place.clone()], other),
            ],
            1 => {
                let slot = self.id();
                let delete = Act::Trash {
                    slot,
                    at: vec![place.clone()],
                    is_folder: false,
                    at_the_same_time: true,
                };
                vec![
                    (first, delete),
                    save(first.other(), vec![place.clone()], saved),
                ]
            }
            _ => {
                let rename = Act::Move {
                    from: place.clone(),
                    to: new_name.clone(),
                    is_folder: false,
                    at_the_same_time: true,
                };
                vec![
                    (first, rename),
                    save(first.other(), vec![place.clone(), new_name], saved),
                ]
            }
        };
        if self.rng.chance(50) {
            acts.reverse();
        }
        for (device, act) in acts {
            let pause = self.pause(true);
            let step = Step {
                pause,
                device,
                act,
                sees: Vec::new(),
                on_both: Some(paper),
                in_a_moving_folder: false,
            };
            self.desk.apply(&step, Some(&base));
            self.steps.push(step);
            self.actions += 1;
        }
    }

    fn a_folder_moves_while_the_other_one_works_in_it(&mut self) {
        let folders: Vec<String> = (self.folders(Side::Local, &Scope::default()).into_iter())
            .filter(|folder| self.under(folder).len() > 2)
            .collect();
        if folders.is_empty() {
            return;
        }
        let folder = self.rng.pick(&folders).clone();
        let mover = self.device();
        let worker = mover.other();
        let targets: Vec<String> = (self.targets(mover, &Scope::default()).into_iter())
            .map(|(target, _)| target)
            .filter(|target| *target != folder && !is_under(target, &folder))
            .collect();
        let to = match self.rng.chance(35) && !targets.is_empty() {
            true => {
                let target = self.rng.pick(&targets).clone();
                format!("{target}/{}", name_of(&folder))
            }
            false => self.name_in(mover, parent_of(&folder), FOLDERS),
        };
        if !self.desk.is_free(mover, &to) {
            return;
        }
        let papers = self.under(&folder);
        // Both devices show the whole folder before it begins.
        for device in [mover, worker] {
            self.look(device, &papers);
        }
        let count = 2 + self.rng.below_usize(3);
        let turn = self.rng.below_usize(count);
        let mut touched = BTreeSet::new();
        for number in 0..=count {
            let pause = self.pause(true);
            let (device, act) = if number == turn {
                let act = Act::Move {
                    from: folder.clone(),
                    to: to.clone(),
                    is_folder: true,
                    at_the_same_time: true,
                };
                (mover, act)
            } else {
                let left: Vec<usize> = (papers.iter().copied())
                    .filter(|id| !touched.contains(id))
                    .collect();
                let can_be_at = |desk: &Desk, paper: usize| {
                    let mut at = desk.papers[&paper].places.clone();
                    if number > turn {
                        at.extend(moved(&at[0], &to, &folder));
                    }
                    at
                };
                let act = match self.rng.below(5) {
                    0..=1 => {
                        let old = self.name_in(worker, &folder, FILES);
                        let new = moved(&old, &folder, &to).expect("it is in the folder");
                        if !self.desk.is_free(worker, &new) {
                            continue;
                        }
                        let (paper, text) = (self.id(), self.text(&old));
                        let at = if number < turn {
                            vec![old]
                        } else {
                            vec![new, old]
                        };
                        Act::Save {
                            paper,
                            at,
                            text,
                            style: SaveStyle::NewFile,
                            is_new: true,
                        }
                    }
                    2..=3 if !left.is_empty() => {
                        let paper = *self.rng.pick(&left);
                        touched.insert(paper);
                        let at = can_be_at(&self.desk, paper);
                        let text = self.text(&at[0]);
                        Act::Save {
                            paper,
                            at,
                            text,
                            style: SaveStyle::NewFile,
                            is_new: false,
                        }
                    }
                    _ if !left.is_empty() => {
                        let paper = *self.rng.pick(&left);
                        touched.insert(paper);
                        let slot = self.id();
                        Act::Trash {
                            slot,
                            at: can_be_at(&self.desk, paper),
                            is_folder: false,
                            at_the_same_time: false,
                        }
                    }
                    _ => continue,
                };
                (worker, act)
            };
            let step = Step {
                pause,
                device,
                act,
                sees: Vec::new(),
                on_both: None,
                in_a_moving_folder: true,
            };
            self.desk.apply(&step, None);
            self.steps.push(step);
            self.actions += 1;
        }
        // More than one end is right for this folder, so nobody uses its old
        // name again, and nothing that was in it goes back there.
        self.desk.folders.remove(&folder);
        self.desk.trash.retain(|_, trashed| {
            !is_under(&trashed.path, &folder) && !is_under(&trashed.path, &to)
        });
    }

    /// One device makes a file. The person at the other one gives it and a file next
    /// to it each other's name, sees the mistake, and gives the names back.
    fn two_names_there_and_back(&mut self) {
        let maker = self.device();
        let files = self.papers(maker, &Scope::default());
        if files.is_empty() {
            return;
        }
        let other = *self.rng.pick(&files);
        let a = self.desk.papers[&other].places[0].clone();
        let b = self.name_in(maker, parent_of(&a), FILES);
        let (paper, text) = (self.id(), self.text(&b));
        let act = Act::Save {
            paper,
            at: vec![b.clone()],
            text,
            style: SaveStyle::NewFile,
            is_new: true,
        };
        let pause = self.pause(true);
        self.push(maker, act, pause, &[other]);
        let via = format!("{}/swap {}", parent_of(&a), self.next);
        let (soon, later) = (self.pause(true), 3_000 + self.rng.below(7_000));
        for pause in [soon, Duration::from_millis(later)] {
            let (a, b, via) = (a.clone(), b.clone(), via.clone());
            self.push(
                maker.other(),
                Act::Swap { a, b, via },
                pause,
                &[other, paper],
            );
        }
    }

    fn world(&mut self, act: Act, pause: Duration) {
        self.steps.push(Step {
            pause,
            device: Side::Local,
            act,
            sees: Vec::new(),
            on_both: None,
            in_a_moving_folder: false,
        });
        self.actions += 1;
    }

    /// This device sleeps, and the other one goes on.
    fn the_lid_is_closed(&mut self) {
        let pause = self.pause(false);
        self.world(Act::LidCloses, pause);
        let count = 1 + self.rng.below_usize(4);
        let scope = Scope {
            only_seen: true,
            short_pauses: true,
            ..Scope::default()
        };
        if !self.setting.one_device {
            self.acts(Side::Cloud, count, &scope);
        }
        let pause = Duration::from_millis(3_000 + self.rng.below(9_000));
        self.world(Act::LidOpens, pause);
    }

    /// This device has no way to the cloud, and the person works on. On Google
    /// Drive the other device does too.
    fn no_internet(&mut self) {
        let pause = self.pause(false);
        self.world(Act::InternetGoes, pause);
        let scope = Scope {
            only_seen: true,
            ..Scope::default()
        };
        for _ in 0..2 + self.rng.below_usize(3) {
            self.acts(Side::Local, 1, &scope);
            if self.setting.on_drive && !self.setting.one_device && self.rng.chance(40) {
                self.acts(Side::Cloud, 1, &scope);
            }
        }
        let pause = Duration::from_millis(4_000 + self.rng.below(16_000));
        self.world(Act::InternetComesBack, pause);
    }
}

/// `name` with the capitals of one of its words changed.
fn other_capitals(name: &str, rng: &mut Rng) -> String {
    let (stem, extension) = match name.rsplit_once('.') {
        Some((stem, extension)) => (stem, format!(".{extension}")),
        None => (name, String::new()),
    };
    let stem = match rng.chance(50) {
        true => stem.to_uppercase(),
        false => stem.to_lowercase(),
    };
    // Some letters have no single other form (ß, ﬁ): the name stays then.
    let other = format!("{stem}{extension}");
    match fold_name(&other) == fold_name(name) {
        true => other,
        false => name.to_string(),
    }
}

/// The hands of the person on one device whose folder is on a disk.
pub struct Hands {
    pub root: PathBuf,
    /// The trash of the device, outside the folder.
    pub trash: PathBuf,
    pub seed: u64,
    /// Whether an act takes the time that a person needs for it, such as to type
    /// the name of a new folder.
    pub takes_time: bool,
}

impl Hands {
    fn full(&self, path: &str) -> PathBuf {
        path.split('/')
            .fold(self.root.clone(), |full, name| full.join(name))
    }

    fn slot(&self, slot: usize) -> PathBuf {
        self.trash.join(slot.to_string())
    }

    fn a_moment(&self, ms: u64) {
        if self.takes_time {
            std::thread::sleep(Duration::from_millis(ms));
        }
    }

    /// Whether the folder shows this name with these capitals. A volume that folds
    /// case opens a file by any of its spellings.
    pub fn shows_the_name(&self, path: &str) -> bool {
        let mut folder = self.root.clone();
        path.split('/').all(|name| {
            let mut entries = fs::read_dir(&folder).into_iter().flatten().flatten();
            let is_there = entries.any(|entry| {
                compose_name(&entry.file_name().to_string_lossy()) == compose_name(name)
            });
            folder.push(name);
            is_there
        })
    }

    /// The hash of the file at `path`, or `None` when no file is there.
    pub fn look(&self, path: &str) -> Option<String> {
        fs::read(self.full(path))
            .ok()
            .map(|bytes| sha256_hex(&bytes))
    }

    /// The first of `at` that is there, or, for a new file, whose folder is.
    pub fn place<'a>(&self, at: &'a [String], is_new: bool) -> Option<&'a String> {
        at.iter().find(|path| {
            let full = self.full(path);
            match is_new {
                true => full.parent().is_some_and(Path::is_dir),
                false => full.symlink_metadata().is_ok(),
            }
        })
    }

    /// Where `act` finds its file by now.
    pub fn finds(&self, act: &Act) -> Option<String> {
        let (at, is_new) = places_of(act)?;
        self.place(at, is_new).cloned()
    }

    /// Does `act` on the file at `found`. Vapor can give its folder another name in
    /// the milliseconds of a save. The person then does it where the file is now. An
    /// act that failed at the place where the file still is gets no second try.
    pub fn act_on(
        &self,
        act: &Act,
        found: &mut Option<String>,
        desk: &Desk,
    ) -> Result<Option<Text>, Failure> {
        let done = self.act(act, found.as_deref(), desk);
        if done.is_ok() || found.is_none() {
            return done;
        }
        let now = self.finds(act);
        if now.is_none() || now == *found {
            return done;
        }
        *found = now;
        self.act(act, found.as_deref(), desk)
    }

    /// Does `act`. `path` is where the file is by now, for an act with more than
    /// one place. Gives the text that the act went over or threw away, when
    /// somebody saved it: what the other device saved can come in the
    /// milliseconds before.
    pub fn act(&self, act: &Act, path: Option<&str>, desk: &Desk) -> Result<Option<Text>, Failure> {
        let known =
            |bytes: Vec<u8>| known_text(desk, act, self.seed, &sha256_hex(&bytes), &sha256_hex);
        match act {
            Act::Unpack { files, .. } => {
                for (_, path, text) in files {
                    let full = self.full(path);
                    fs::create_dir_all(full.parent().expect("a folder"))?;
                    fs::write(&full, text.bytes(self.seed))?;
                    let file = fs::File::options().write(true).open(&full)?;
                    file.set_modified(SystemTime::UNIX_EPOCH + DATE_IN_AN_ARCHIVE)?;
                }
            }
            Act::NewFolder { dir } => {
                let full = self.full(dir);
                if full.is_dir() {
                    return Ok(None);
                }
                let parent = full.parent().expect("a folder");
                fs::create_dir_all(parent)?;
                let untitled = parent.join(UNTITLED);
                fs::create_dir(&untitled)?;
                self.a_moment(900);
                fs::rename(untitled, full)?;
            }
            Act::Save {
                at,
                text,
                style,
                is_new,
                ..
            } => {
                let full = self.full(path.unwrap_or(&at[0]));
                let before = self.save(&full, &text.bytes(self.seed), *style, *is_new)?;
                return Ok(before.and_then(known));
            }
            Act::Move { from, to, .. } => self.rename(&self.full(from), &self.full(to))?,
            Act::Swap { a, b, via } => {
                let [a, b, via] = [a, b, via].map(|path| self.full(path));
                for (from, to) in [(&a, &via), (&b, &a), (&via, &b)] {
                    self.rename(from, to)?;
                    self.a_moment(400);
                }
            }
            Act::Duplicate {
                from,
                to,
                is_folder,
                copies,
            } => {
                if *is_folder {
                    fs::create_dir_all(self.full(to))?;
                }
                for (_, of, copy) in copies {
                    let source = self.full(desk.place_of(*of));
                    let source = match is_folder {
                        true => source,
                        false => self.full(from),
                    };
                    let copy = self.full(copy);
                    fs::create_dir_all(copy.parent().expect("a folder"))?;
                    fs::copy(&source, &copy)?;
                    // The Finder gives a copy the date of the file.
                    let date = fs::metadata(&source)?.modified()?;
                    let file = fs::File::options().write(true).open(&copy)?;
                    file.set_modified(date)?;
                }
            }
            Act::Trash { slot, at, .. } => {
                fs::create_dir_all(&self.trash)?;
                fs::rename(self.full(path.unwrap_or(&at[0])), self.slot(*slot))?;
                return Ok(fs::read(self.slot(*slot)).ok().and_then(known));
            }
            Act::PutBack { slot, path } => self.rename(&self.slot(*slot), &self.full(path))?,
            Act::Looks
            | Act::LidCloses
            | Act::LidOpens
            | Act::InternetGoes
            | Act::InternetComesBack => {}
        }
        Ok(None)
    }

    /// A rename as the Finder makes it: never over something else.
    fn rename(&self, from: &Path, to: &Path) -> Result<(), Failure> {
        let same_but_capitals = from.parent() == to.parent()
            && fold_name(&from.to_string_lossy()) == fold_name(&to.to_string_lossy());
        if !same_but_capitals && to.symlink_metadata().is_ok() {
            return Err(Failure::new(format!("{} is taken", to.display())));
        }
        fs::create_dir_all(to.parent().expect("a folder"))?;
        Ok(fs::rename(from, to)?)
    }

    /// Gives what the file held that this save took the place of.
    fn save(
        &self,
        full: &Path,
        bytes: &[u8],
        style: SaveStyle,
        new: bool,
    ) -> Result<Option<Vec<u8>>, Failure> {
        let parent = full.parent().expect("a folder");
        let name = full.file_name().expect("a name").to_string_lossy();
        let a_moment = || self.a_moment(30);
        match style {
            SaveStyle::StepAside if !new => {
                let [fresh, old] = ["~WRD0004.tmp", "~WRL0005.tmp"].map(|name| parent.join(name));
                fs::write(&fresh, bytes)?;
                a_moment();
                fs::rename(full, &old)?;
                fs::rename(&fresh, full)?;
                a_moment();
                let before = fs::read(&old)?;
                fs::remove_file(old)?;
                Ok(Some(before))
            }
            SaveStyle::KeepsABackup if !new => {
                let backup = parent.join(format!("{name}~"));
                fs::rename(full, &backup)?;
                fs::write(full, bytes)?;
                a_moment();
                let before = fs::read(&backup)?;
                fs::remove_file(backup)?;
                Ok(Some(before))
            }
            SaveStyle::InPlace if !new => {
                let before = fs::read(full)?;
                fs::write(full, bytes)?;
                Ok(Some(before))
            }
            _ => {
                let mut before = Vec::new();
                if let Some(mut file) = write_atomically_over(full, bytes)? {
                    file.read_to_end(&mut before)?;
                    return Ok(Some(before));
                }
                Ok(None)
            }
        }
    }
}

/// Where the file of an act can be by now, and whether the act makes it. `None`
/// for an act that has one place.
pub fn places_of(act: &Act) -> Option<(&[String], bool)> {
    match act {
        Act::Save { at, is_new, .. } => Some((at, *is_new)),
        Act::Trash {
            at,
            is_folder: false,
            ..
        } => Some((at, false)),
        _ => None,
    }
}

/// The text of the file of `act` whose hash is `hash`, when somebody saved it.
pub fn known_text(
    desk: &Desk,
    act: &Act,
    seed: u64,
    hash: &str,
    hash_of: &dyn Fn(&[u8]) -> String,
) -> Option<Text> {
    let paper = match act {
        Act::Save { paper, .. } => desk.papers.get(paper),
        Act::Trash { at, .. } => {
            let mut papers = desk.papers.values();
            papers.find(|paper| paper.places.contains(&at[0]))
        }
        _ => None,
    };
    let mut texts = paper?.texts.iter();
    texts
        .find(|text| hash_of(&text.bytes(seed)) == hash)
        .cloned()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Windows takes no `?` in a name, and one of the files has it. The daemon runs
    /// no story there either.
    #[cfg(unix)]
    mod whole_stories {
        use super::*;
        use vapor_e2e::oracle::{OracleOptions, TreeOracle};

        fn tree(root: &Path) -> Tree {
            let oracle = TreeOracle::new(&OracleOptions {
                extra_ignore_rules: Vec::new(),
                compare_mode: false,
            });
            let (files, _) = oracle.expect("oracle").snapshot(root).expect("a tree");
            files
                .into_iter()
                .map(|(path, facts)| (path, facts.sha256))
                .collect()
        }

        /// Does `story` on one folder that both devices share: a sync with no delay
        /// and no fault. Gives the desk at the end.
        fn live(story: &Story, seed: u64, root: &Path) -> Desk {
            let hands = |name: &str| Hands {
                root: root.join("shared"),
                trash: root.join(name),
                seed,
                takes_time: false,
            };
            let (here, there) = (hands("trash-here"), hands("trash-there"));
            fs::create_dir_all(&here.root).expect("the folder");
            let mut desk = Desk::default();
            for step in &story.steps {
                let hands = match step.device {
                    Side::Local => &here,
                    Side::Cloud => &there,
                };
                let words = step.words(&story.day);
                for (path, text) in &step.sees {
                    let hash = sha256_hex(&text.bytes(seed));
                    assert_eq!(hands.look(path), Some(hash), "{words}: sees {path}");
                }
                let path = hands.finds(&step.act);
                let done = hands.act(&step.act, path.as_deref(), &desk);
                let met =
                    done.unwrap_or_else(|error| panic!("round {}: {words}: {error}", story.round));
                desk.apply(step, met.as_ref());
            }
            desk
        }

        /// Tells each of `rounds` against one folder. No act waits on the clock.
        fn a_perfect_sync_leaves_nothing_wrong(rounds: std::ops::Range<u64>) {
            std::thread::scope(|scope| {
                for part in 0..4_u64 {
                    let rounds = rounds.clone().filter(move |round| round % 4 == part);
                    scope.spawn(move || {
                        for round in rounds {
                            let setting = Setting {
                                on_drive: round % 8 < 4,
                                one_device: round % 5 == 0,
                            };
                            let story = story(7, round, setting);
                            let there = |step: &Step| step.device == Side::Cloud;
                            assert!(!setting.one_device || !story.steps.iter().any(there));
                            assert!((15..=60).contains(&story.actions), "{}", story.actions);
                            let temp = tempfile::TempDir::new().expect("temp dir");
                            let desk = live(&story, 7, temp.path());
                            let there = tree(&temp.path().join("shared"));
                            let wrong = wrong(&desk, 7, &there, &there, &sha256_hex, false);
                            let words: Vec<_> = (story.steps.iter())
                                .map(|step| step.words(&story.day))
                                .collect();
                            assert!(wrong.is_empty(), "{wrong:#?}\n{}", words.join("\n"));
                        }
                    });
                }
            });
        }

        #[test]
        fn a_perfect_sync_leaves_nothing_wrong_in_a_story() {
            a_perfect_sync_leaves_nothing_wrong(0..10);
        }

        #[test]
        #[ignore = "400 stories: the release gate runs them (scripts/perf.sh)"]
        fn a_perfect_sync_leaves_nothing_wrong_in_any_story() {
            a_perfect_sync_leaves_nothing_wrong(0..400);
        }
    }

    #[test]
    fn one_seed_gives_one_story_and_each_round_another_one() {
        let words = |seed, round| -> Vec<String> {
            let story = story(seed, round, Setting::default());
            let steps = story.steps.iter();
            steps.map(|step| step.words(&story.day)).collect()
        };
        assert_eq!(words(3, 9), words(3, 9));
        assert_ne!(words(3, 9), words(3, 10));
        assert_ne!(words(2, 9), words(3, 9), "neighbouring seeds");
    }

    /// Everything that a person can meet is in two hundred rounds.
    #[test]
    fn the_stories_hold_each_kind_of_act() {
        let mut kinds = BTreeMap::<&str, usize>::new();
        for round in 0..200 {
            for step in story(1, round, Setting::default()).steps {
                let kind = match &step.act {
                    Act::Unpack { .. } => "unpack",
                    Act::NewFolder { .. } => "new folder",
                    Act::Save { is_new: true, .. } => "new file",
                    Act::Save { .. } => "save",
                    Act::Move { from, to, .. } if fold_name(from) == fold_name(to) => "capitals",
                    Act::Move {
                        at_the_same_time: true,
                        ..
                    } => "a move at the same time",
                    Act::Move {
                        is_folder: true, ..
                    } => "a folder moves",
                    Act::Move { .. } => "a file moves",
                    Act::Swap { .. } => "swap",
                    Act::Duplicate { .. } => "duplicate",
                    Act::Trash {
                        at_the_same_time: true,
                        ..
                    } => "a deletion at the same time",
                    Act::Trash {
                        is_folder: true, ..
                    } => "a folder is deleted",
                    Act::Trash { .. } => "a file is deleted",
                    Act::PutBack { .. } => "put back",
                    Act::Looks => "a look",
                    Act::LidCloses | Act::LidOpens => "the lid",
                    Act::InternetGoes | Act::InternetComesBack => "the internet",
                };
                *kinds.entry(kind).or_default() += 1;
            }
        }
        assert_eq!(kinds.len(), 17, "{kinds:?}");
        assert!(kinds.values().all(|count| *count >= 20), "{kinds:?}");
    }

    /// A person sees a mistake with two names and gives them back, on each device.
    #[test]
    fn some_stories_end_with_two_names_that_go_there_and_back() {
        let ends = |round: u64, setting: Setting| {
            let steps = story(1, round, setting).steps;
            let [.., made, first, second] = steps.as_slice() else {
                return None;
            };
            let swap = |step: &Step| match &step.act {
                Act::Swap { a, b, .. } => Some((step.device, a.clone(), b.clone())),
                _ => None,
            };
            let there = swap(first)?;
            // The file is a new one of the other device.
            let Act::Save {
                at, is_new: true, ..
            } = &made.act
            else {
                return None;
            };
            let is_from_there = made.device == there.0.other() && *at == [there.2.clone()];
            (is_from_there && swap(second)? == there).then_some((there.0, second.pause))
        };
        let found: Vec<_> = (0..100)
            .filter_map(|round| ends(round, Setting::default()))
            .collect();
        for side in [Side::Local, Side::Cloud] {
            let of_it = found.iter().filter(|(device, _)| *device == side);
            assert!(of_it.count() >= 4, "{found:?}");
        }
        assert!(
            found
                .iter()
                .all(|(_, pause)| (3..10).contains(&pause.as_secs()))
        );
        let alone = Setting {
            one_device: true,
            ..Setting::default()
        };
        assert!((0..20).all(|round| ends(round, alone).is_none()));
    }

    /// A seed and a round that a task names must go on telling the same scenes.
    #[test]
    fn the_ending_changes_no_step_before_it() {
        let mut longer = 0;
        for one_device in [false, true] {
            let setting = Setting {
                one_device,
                ..Setting::default()
            };
            for round in 0..20 {
                let words = |steps: &[Step]| -> Vec<String> {
                    steps.iter().map(|step| format!("{step:?}")).collect()
                };
                let whole = words(&story(1, round, setting).steps);
                let scenes = words(&scenes(1, round, setting).steps);
                assert_eq!(whole[..scenes.len()], scenes, "round {round}");
                longer += usize::from(whole.len() > scenes.len());
            }
        }
        assert!(longer >= 2, "{longer}");
    }

    #[test]
    fn a_save_goes_on_where_the_folder_of_the_file_is_now() {
        let home = tempfile::tempdir().expect("a folder");
        let hands = Hands {
            root: home.path().join("root"),
            trash: home.path().join("trash"),
            seed: 1,
            takes_time: false,
        };
        let text = |version| Text {
            label: "plan".to_string(),
            version,
            size: 100,
        };
        let [now, before] = ["Day/Reading/plan.txt", "Day/details/plan.txt"].map(str::to_string);
        fs::create_dir_all(hands.full("Day/Reading")).expect("a folder");
        fs::write(hands.full(&now), text(1).bytes(1)).expect("a file");
        let save = |at: Vec<String>| Act::Save {
            paper: 1,
            at,
            text: text(2),
            style: SaveStyle::NewFile,
            is_new: false,
        };
        // The person looked, and then the folder got its new name.
        let mut found = Some(before.clone());
        let act = save(vec![now.clone(), before.clone()]);
        hands
            .act_on(&act, &mut found, &Desk::default())
            .expect("the save");
        assert_eq!(found.as_ref(), Some(&now));
        assert_eq!(hands.look(&now), Some(sha256_hex(&text(2).bytes(1))));

        let fails = |at: Vec<String>, mut found: Option<String>, why: &str| {
            let done = hands.act_on(&save(at), &mut found, &Desk::default());
            assert!(done.is_err(), "{why}");
        };
        fails(
            vec![before.clone()],
            Some(before.clone()),
            "a file that is gone",
        );
        // Nothing moved between the look and the save: nobody saw the file at all.
        fails(
            vec![before, now],
            None,
            "a file that comes back in the middle of it",
        );
    }

    #[test]
    fn a_file_that_went_along_with_its_folder_is_told_by_both_names() {
        let step = |device, from: &str, to: &str, is_folder| Step {
            pause: Duration::ZERO,
            device,
            act: Act::Move {
                from: from.to_string(),
                to: to.to_string(),
                is_folder,
                at_the_same_time: false,
            },
            sees: Vec::new(),
            on_both: None,
            in_a_moving_folder: false,
        };
        let story = Story {
            round: 1,
            day: "Day".to_string(),
            steps: vec![
                step(Side::Cloud, "Day/Work/plan.txt", "Day/plan.txt", false),
                step(Side::Local, "Day/Work", "Day/Reading", true),
            ],
            actions: 2,
        };
        let explains = |kind: &str, path: &str, seconds: f64| {
            let found = violation(kind, path, "");
            its_folder_moved(&story, &[0.0, seconds], &found, Duration::from_secs(45))
        };
        assert!(explains("old-place", "Day/Work/plan.txt", 5.0));
        assert!(explains("stray-file", "Day/reading/plan.txt", 5.0));
        assert!(!explains("stray-file", "Day/Reading/plan.txt", 50.0));
        assert!(!explains("stray-file", "Day/Reading/letter.docx", 5.0));
        assert!(!explains("stray-file", "Day/Photos/plan.txt", 5.0));
    }

    #[test]
    fn each_kind_of_fault_has_its_name() {
        let text = |version| Text {
            label: "plan.txt".to_string(),
            version,
            size: 100,
        };
        let hash = |version| sha256_hex(&text(version).bytes(1));
        let mut desk = Desk::default();
        desk.put(1, "Day/plan.txt", vec![text(1)], Side::Local);
        desk.put(2, "Day/both.txt", vec![text(2), text(3)], Side::Local);
        desk.papers.get_mut(&2).expect("a paper").any_place = true;
        desk.left.insert("Day/old.txt".to_string(), Side::Local);
        desk.put(3, "Day/deleted.txt", vec![text(8)], Side::Local);
        let deletion = Step {
            pause: Duration::ZERO,
            device: Side::Local,
            act: Act::Trash {
                slot: 1,
                at: vec!["Day/deleted.txt".to_string()],
                is_folder: false,
                at_the_same_time: false,
            },
            sees: Vec::new(),
            on_both: None,
            in_a_moving_folder: false,
        };
        desk.apply(&deletion, None);
        desk.saved.push(text(9));
        let right = Tree::from([
            ("Day/plan.txt".to_string(), hash(1)),
            ("Day/both.txt".to_string(), hash(2)),
            ("Day/both~conflict-a-1.txt".to_string(), hash(3)),
        ]);
        let named = |change: &dyn Fn(&mut Tree)| -> Vec<String> {
            let mut tree = right.clone();
            change(&mut tree);
            let found = wrong(&desk, 1, &right, &tree, &sha256_hex, true).into_iter();
            found.map(|violation| violation.kind).collect()
        };
        assert_eq!(named(&|_| ()), [] as [String; 0]);
        let more = |path: &str, version: u64| {
            let (path, hash) = (path.to_string(), hash(version));
            move |tree: &mut Tree| {
                tree.insert(path.clone(), hash.clone());
            }
        };
        assert_eq!(named(&more("Day/plan.txt", 9)), ["wrong-content"]);
        assert_eq!(named(&more("Day/old.txt", 9)), ["old-place"]);
        assert_eq!(named(&more("Day/back.txt", 8)), ["came-back"]);
        assert_eq!(named(&more("Day/other.txt", 9)), ["stray-file"]);
        assert_eq!(named(&more("Day/other.txt", 10)), ["broken-file"]);
        assert_eq!(named(&more("Day/old.txt", 10)), ["broken-file"]);
        assert_eq!(named(&more("Day/third.txt", 3)), ["too-many-copies"]);
        assert_eq!(
            named(&more("Day/plan~conflict-a-1.txt", 1)),
            ["needless-copy"]
        );
        let without = |path: &'static str| {
            move |tree: &mut Tree| {
                tree.remove(path);
            }
        };
        assert_eq!(named(&without("Day/plan.txt")), ["missing"]);
        assert_eq!(named(&without("Day/both.txt")), ["lost-text"]);
        let elsewhere = |tree: &mut Tree| {
            let hash = tree.remove("Day/plan.txt").expect("it is there");
            tree.insert("Day/Trip/plan.txt".to_string(), hash);
        };
        assert_eq!(named(&elsewhere), ["wrong-place"]);
        let another_name = |tree: &mut Tree| {
            let hash = tree.remove("Day/both.txt").expect("it is there");
            tree.insert("Day/third.txt".to_string(), hash);
        };
        assert_eq!(named(&another_name), ["lost-name", "sides-differ"]);
    }
}
