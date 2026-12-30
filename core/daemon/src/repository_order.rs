//! The order of the work in a git repository.
//!
//! git writes the objects of a commit first, and then what names them: a
//! branch, the index, a reflog. The queue knows no such order, and several
//! transfers run side by side. A branch in the cloud before its commit makes a
//! copy that git refuses to work with, for as long as a large pack takes, or
//! until the next start when Vapor stops at that moment.
//!
//! So in a `.git` what names an object waits until no object is on its way, and
//! an object leaves only when nothing else is on its way, in either direction.
//! The wait costs no attempt. It ends when what it waits for has landed, and it
//! is looked at again after a while in any case.
//!
//! A repository can have tens of thousands of rows in the queue after a
//! `git gc`. So each question is a few steps in an index: a folder in which
//! nothing counts is passed in one of them.

use std::collections::BTreeMap;
use std::ops::RangeInclusive;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use vapor_shared::constants::engine;

use crate::event_intents::PendingIntentKind;
use crate::executor::ChangesNotQueued;
use crate::state_db::{DurableIntentRecord, DurableStateDb, IntentInARepository, StateDbError};

/// What a file of a repository is for the order, the first to go first.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub(crate) enum Part {
    /// An object or a pack: it names nothing that has to be there before it.
    Object,
    /// What git finds a pack by, or reads with it: its `.idx`, and the lists
    /// of all packs.
    OfAPack,
    /// The index of the project, or of a submodule. A branch that is there before
    /// it has a commit that the index lacks, and the next commit of the user takes
    /// that one back. The index of a linked worktree is none: a repository can have
    /// hundreds, and programs write them all the time.
    ///
    /// `shallow` goes with it: without that list a branch of a shallow clone names
    /// commits that are not there.
    Index,
    /// The one file that takes the place of many refs when git packs them.
    PackedRefs,
    /// A branch, a tag, or another ref in a file of its own.
    Ref,
    /// A reflog, and all the rest.
    Other,
    /// `HEAD`, which names a branch.
    Head,
}

const PARTS: [Part; 7] = [
    Part::Object,
    Part::OfAPack,
    Part::Index,
    Part::PackedRefs,
    Part::Ref,
    Part::Other,
    Part::Head,
];

/// What is in a folder of objects.
const ONLY_OBJECTS: &[Part] = &[Part::Object, Part::OfAPack];

/// Where a file is in a repository.
struct Place {
    part: Part,
    folder: Option<Folder>,
}

/// A folder in a git folder of which each file has one of a few parts.
struct Folder {
    /// The number of its names below the `.git`.
    depth: usize,
    parts: &'static [Part],
    /// It can have a folder `modules` too, and that one has all that a git folder has.
    has_submodules: bool,
}

impl Place {
    /// The place of the file whose names below a git folder are `below`.
    fn of(below: &[&str]) -> Self {
        let inside = |part, parts| Self {
            part,
            folder: Some(Folder {
                depth: 1,
                parts,
                has_submodules: false,
            }),
        };
        let alone = |part| Self { part, folder: None };
        // The place of a file in the git folder that has `above` names before it.
        let in_a_git_folder = |above: usize| {
            let place = Self::of(below.get(above..).unwrap_or_default());
            let folder = place.folder.map(|folder| Folder {
                depth: above + folder.depth,
                ..folder
            });
            Self { folder, ..place }
        };
        match below {
            ["modules", _, rest @ ..] if !rest.is_empty() => {
                let above = 2 + names_of_a_submodule(rest);
                let in_it = below.get(above..).unwrap_or_default();
                // `modules/one/refs` can hold the submodule `one/refs`, and nothing but refs
                // is in `modules/one/refs/heads`.
                let folder = match in_it {
                    ["objects", _, _, ..] => Some(ONLY_OBJECTS),
                    ["lfs", "objects", _, ..] => Some(&[Part::Object][..]),
                    ["refs", "heads" | "tags" | "remotes", _, ..] => Some(&[Part::Ref][..]),
                    _ => None,
                };
                Self {
                    part: Self::of(in_it).part,
                    folder: folder.map(|parts| Folder {
                        depth: above + 2,
                        parts,
                        has_submodules: false,
                    }),
                }
            }
            ["worktrees", _, rest @ ..] if !rest.is_empty() => {
                let place = in_a_git_folder(2);
                let part = match place.part {
                    Part::Index => Part::Other,
                    part => part,
                };
                let folder = match rest {
                    ["modules", ..] => place.folder,
                    _ => Some(Folder {
                        depth: 2,
                        parts: &[Part::Ref, Part::Other, Part::Head],
                        has_submodules: true,
                    }),
                };
                Self { part, folder }
            }
            ["objects", "pack", name] if !name.ends_with(".pack") => {
                inside(Part::OfAPack, ONLY_OBJECTS)
            }
            ["objects", "info", ..] => inside(Part::OfAPack, ONLY_OBJECTS),
            ["objects", ..] => inside(Part::Object, ONLY_OBJECTS),
            ["lfs", "objects", _, ..] => Self {
                part: Part::Object,
                folder: Some(Folder {
                    depth: 2,
                    parts: &[Part::Object],
                    has_submodules: false,
                }),
            },
            // The other way to keep refs: a list, and the tables that it names.
            ["reftable", "tables.list"] => alone(Part::Ref),
            ["reftable", table] if table.ends_with(".ref") => alone(Part::OfAPack),
            // The folder itself too: `HEAD` waits until it is there.
            ["refs", ..] => inside(Part::Ref, &[Part::Ref]),
            ["logs", _, ..] => inside(Part::Other, &[Part::Other]),
            ["index" | "shallow"] => alone(Part::Index),
            ["packed-refs"] => alone(Part::PackedRefs),
            ["HEAD"] => alone(Part::Head),
            _ => alone(Part::Other),
        }
    }
}

/// Whether a folder with this name in `objects` has loose objects: it is the begin of
/// their ids.
fn is_of_loose_objects(name: &str) -> bool {
    name.len() == 2 && name.bytes().all(|byte| byte.is_ascii_hexdigit())
}

/// How many names of `rest` are still of the name of a submodule, which can have
/// folders: `modules/libs/one/objects/ab/cdef` is of the submodule `libs/one`. The
/// submodule `terraform/modules` has a name in it that a git folder has too, so what
/// only a git folder can have says more. A reflog of a branch and a branch of the submodule
/// `services/logs` have the same path, and count as a branch, which waits for more.
fn names_of_a_submodule(rest: &[&str]) -> usize {
    let only_a_git_folder_has = |rest: &[&str]| match rest {
        // The folder itself counts too: its removal takes its files along.
        ["objects", folder, ..] => {
            matches!(*folder, "pack" | "info") || is_of_loose_objects(folder)
        }
        ["refs", "heads" | "tags" | "remotes" | "stash", ..] => true,
        ["logs", "HEAD"] | ["lfs", "objects", _, ..] => true,
        ["reftable", name] => *name == "tables.list" || name.ends_with(".ref"),
        _ => false,
    };
    let a_git_folder_has =
        |rest: &[&str]| matches!(rest, ["refs", _, _, ..] | ["worktrees", _, _, ..]);
    let mut places = 0..rest.len();
    let surely = (places.clone()).find(|at| only_a_git_folder_has(&rest[*at..]));
    surely
        .or_else(|| places.find(|at| a_git_folder_has(&rest[*at..])))
        .unwrap_or(rest.len().saturating_sub(1))
}

/// The names of `path`, and how many of them lead to the `.git` that it is in: the
/// outermost one, because the one of a submodule is inside the one of its project.
/// `None` for a path that is in no `.git`, and for a `.git` itself.
fn names_in_a_repository(path: &Path) -> Option<(Vec<&str>, usize)> {
    let names: Vec<&str> = path
        .iter()
        .map(|name| name.to_str().unwrap_or(""))
        .collect();
    let git = (names.iter()).position(|name| name.eq_ignore_ascii_case(".git"))? + 1;
    (git < names.len()).then_some((names, git))
}

/// The part of the file at `path` and the `.git` that it is in.
fn in_a_repository(path: &Path) -> Option<(PathBuf, Part)> {
    let (names, git) = names_in_a_repository(path)?;
    Some((
        path.iter().take(git).collect(),
        Place::of(names.get(git..)?).part,
    ))
}

/// Whether the file at `path` is the `HEAD` of a repository, of a submodule, or of a linked
/// worktree, by the names alone.
pub(crate) fn is_a_head(path: &Path) -> bool {
    in_a_repository(path).is_some_and(|(_, part)| part == Part::Head)
}

/// Whether the file or folder at `path` is a `.git`, or is in one.
pub(crate) fn is_of_a_repository(path: &Path) -> bool {
    path.iter().any(|name| name.eq_ignore_ascii_case(".git"))
}

/// Whether the file at `path` is an object of a repository, or belongs to a pack.
pub(crate) fn is_an_object(path: &Path) -> bool {
    in_a_repository(path).is_some_and(|(_, part)| part <= Part::OfAPack)
}

/// Whether what left `from` can be what came to `to`. Many refs of a repository have one
/// content, and each comes and goes at its own place in the order. So in a `.git` a name
/// changes only its capitals.
pub(crate) fn can_be_a_rename(from: &Path, to: &Path) -> bool {
    let is_inside = |path: &Path| path.parent().is_some_and(is_of_a_repository);
    let folded = crate::name_collision::folded_path;
    !(is_inside(from) || is_inside(to)) || folded(from) == folded(to)
}

/// Whether what left `from` is at the same place in another `.git`, and its own `.git` is gone
/// here: the project got another name or place.
pub(crate) fn went_with_its_repository(from: &Path, to: &Path) -> bool {
    let place_of = |path: &Path| {
        let (_, git) = names_in_a_repository(path)?;
        let place: PathBuf = path.iter().skip(git).collect();
        Some((path.iter().take(git).collect::<PathBuf>(), place))
    };
    let (Some((repository, place)), Some((_, place_now))) = (place_of(from), place_of(to)) else {
        return false;
    };
    place == place_now
        && (repository.symlink_metadata())
            .is_err_and(|error| error.kind() == std::io::ErrorKind::NotFound)
}

/// Whether git reads the file at `path` to know where its repository stands.
pub(crate) fn is_read_by_git(path: &Path) -> bool {
    in_a_repository(path).is_some_and(|(_, part)| part > Part::OfAPack)
}

/// Whether the file at `path` is a ref of a repository, in a file of its own.
pub(crate) fn is_a_ref(path: &Path) -> bool {
    in_a_repository(path).is_some_and(|(_, part)| part == Part::Ref)
}

/// What the work of one intent in a repository does.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct Work {
    part: Part,
    is_a_removal: bool,
    comes_down: bool,
    is_joined: bool,
}

/// The work for which one answer stands.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
enum Who {
    /// The transfer of a file that names an object.
    Name,
    /// The removal of a ref. It waits for the file that took its place, and for
    /// nothing else: a ref `a/x` can need the place of the removed ref `a`.
    OldRef,
    /// The removal of an object: something on its way can still name it.
    OldObject,
}

impl Work {
    fn of(part: Part, kind: PendingIntentKind) -> Option<Self> {
        let (is_a_removal, comes_down) = match kind {
            PendingIntentKind::Upload
            | PendingIntentKind::Rename
            | PendingIntentKind::CompareContent => (false, false),
            PendingIntentKind::Delete => (true, false),
            PendingIntentKind::Download => (false, true),
            PendingIntentKind::ApplyRemoteDelete => (true, true),
            PendingIntentKind::ReconcileSubtree => return None,
        };
        Some(Self {
            part,
            is_a_removal,
            comes_down,
            is_joined: false,
        })
    }

    /// `None` for work that waits for nothing.
    fn who(self) -> Option<Who> {
        match (self.is_a_removal, self.part) {
            (false, Part::Object) => None,
            (false, _) => Some(Who::Name),
            (true, Part::Object | Part::OfAPack) => Some(Who::OldObject),
            (true, Part::Ref) => Some(Who::OldRef),
            (true, _) => None,
        }
    }

    /// Whether this work waits until `other` ended. Each file waits only for parts
    /// before its own, so no two of them can wait for each other.
    fn waits_for(self, other: Self) -> bool {
        match self.who() {
            None => false,
            Some(Who::OldObject) => !other.is_a_removal || other.part > Part::OfAPack,
            // No ref waits for a reflog.
            Some(Who::Name)
                if self.is_joined
                    && matches!(other.part, Part::PackedRefs | Part::Ref | Part::Head) =>
            {
                true
            }
            Some(_) if other.is_a_removal || other.comes_down != self.comes_down => false,
            Some(Who::OldRef) => other.part == Part::PackedRefs,
            Some(Who::Name) => match self.part {
                Part::Object => false,
                Part::OfAPack => other.part == Part::Object,
                Part::Index | Part::Other => other.part <= Part::OfAPack,
                Part::PackedRefs | Part::Ref => other.part <= Part::Index,
                Part::Head => other.part <= Part::Ref,
            },
        }
    }
}

/// All the kinds of work with a file, those that bring one first.
pub(crate) const KINDS: [PendingIntentKind; 6] = [
    PendingIntentKind::Upload,
    PendingIntentKind::Rename,
    PendingIntentKind::CompareContent,
    PendingIntentKind::Download,
    PendingIntentKind::Delete,
    PendingIntentKind::ApplyRemoteDelete,
];

/// No name comes after this one.
const LAST: &str = "\u{10ffff}";

/// The path after which the next file is looked for, once `path` was seen: the end
/// of a folder around it when nothing in there counts.
fn past(path: &Path, counts: &dyn Fn(Part) -> bool) -> PathBuf {
    let past_the_folder = || {
        let (names, git) = names_in_a_repository(path)?;
        let place = Place::of(names.get(git..)?);
        let folder = place.folder?;
        if folder.parts.iter().any(|part| counts(*part)) {
            // Next to `objects/pack`, a folder such as `objects/ab` has loose objects alone.
            let above = path.parent()?;
            let is_loose =
                place.part == Part::Object && is_of_loose_objects(above.file_name()?.to_str()?);
            return (is_loose && !counts(Part::Object)).then(|| above.join(LAST));
        }
        let above = git + folder.depth;
        // The queue sorts whole paths, so a name has its separator with it. The path can be
        // the one of the folder itself.
        let name = names.get(above).map(|name| name.bytes().chain(*b"/"));
        let is_before = name.is_some_and(|name| name.lt("modules/".bytes()));
        let last = match folder.has_submodules && is_before {
            true => "modules",
            false => LAST,
        };
        Some(path.iter().take(above).collect::<PathBuf>().join(last))
    };
    past_the_folder().unwrap_or_else(|| path.to_path_buf())
}

/// Shows `see` each intent of `kind` in `folder`, a git folder, that was queued in
/// the time `queued`, whose path comes after `after`, and whose part `counts`. It
/// ends when `see` has enough.
pub(crate) fn each_intent(
    state_db: &DurableStateDb,
    (folder, after): (&Path, &Path),
    kind: PendingIntentKind,
    queued: &RangeInclusive<SystemTime>,
    counts: &dyn Fn(Part) -> bool,
    see: &mut dyn FnMut(IntentInARepository, Part) -> bool,
) -> Result<(), StateDbError> {
    let mut after = after.to_path_buf();
    while let Some(row) = state_db.next_in_a_repository(folder, &after, kind, queued)? {
        after = past(&row.path, counts);
        if let Some((_, part)) = in_a_repository(&row.path)
            && counts(part)
            && see(row, part)
        {
            break;
        }
    }
    Ok(())
}

/// The moment that was `time` before `now`. A device whose clock lost its time begins in
/// 1970, and the queue has no moment before that.
fn before(now: SystemTime, time: Duration) -> SystemTime {
    let moment = now.checked_sub(time);
    moment.map_or(SystemTime::UNIX_EPOCH, |moment| {
        moment.max(SystemTime::UNIX_EPOCH)
    })
}

/// From `moment` on. The clock of a device can go back, so work can be queued at a time that
/// is still to come.
pub(crate) fn since(moment: SystemTime) -> RangeInclusive<SystemTime> {
    let last = vapor_shared::constants::state::MAX_TIMESTAMP_MILLIS.unsigned_abs();
    moment..=SystemTime::UNIX_EPOCH + Duration::from_millis(last)
}

/// Rows of one repository that wait for the same.
pub(crate) struct Rows<'a> {
    pub folder: &'a Path,
    pub kinds: &'a [PendingIntentKind],
    pub queued: RangeInclusive<SystemTime>,
    pub counts: &'a dyn Fn(PendingIntentKind, Part) -> bool,
    /// Whether the row waits for this too, by its path and the reason that it has. One with
    /// a reason of its own keeps it, and its time.
    pub waits: &'a dyn Fn(&IntentInARepository, PendingIntentKind) -> bool,
}

/// Where [`Rows::put_off_some`] goes on: the number of the kind, and the last path.
pub(crate) type Rest = Option<(usize, PathBuf)>;

impl Rows<'_> {
    /// Puts the next of these rows off until `until`.
    pub(crate) fn put_off_some(
        &self,
        state_db: &mut DurableStateDb,
        rest: Rest,
        until: SystemTime,
        reason: &str,
    ) -> Result<Rest, StateDbError> {
        let (ids, rest) = self.next(state_db, rest, &|row| row.available_at < until)?;
        state_db.make_due_at(&ids, until, Some(reason))?;
        Ok(rest)
    }

    /// The next of these rows that `are_meant`. There can be tens of thousands, and this runs
    /// between the other work, so one step sees some of them only.
    fn next(
        &self,
        state_db: &DurableStateDb,
        rest: Rest,
        are_meant: &dyn Fn(&IntentInARepository) -> bool,
    ) -> Result<(Vec<i64>, Rest), StateDbError> {
        let Some((first, mut after)) = rest else {
            return Ok((Vec::new(), None));
        };
        let mut ids = Vec::new();
        let mut seen = 0;
        let mut rest = None;
        for (at, kind) in self.kinds.iter().enumerate().skip(first) {
            each_intent(
                state_db,
                (self.folder, &after),
                *kind,
                &self.queued,
                &|part| (self.counts)(*kind, part),
                &mut |row, _| {
                    if row.is_pending && are_meant(&row) && (self.waits)(&row, *kind) {
                        ids.push(row.id);
                    }
                    seen += 1;
                    let is_enough = seen >= engine::REPOSITORY_PUT_OFF_AT_ONCE;
                    if is_enough {
                        rest = Some((at, row.path));
                    }
                    is_enough
                },
            )?;
            if rest.is_some() {
                break;
            }
            after = self.folder.to_path_buf();
        }
        Ok((ids, rest))
    }
}

/// Why work waits in one repository.
struct Wait {
    /// The part that is on its way.
    for_part: Part,
    /// Its file, when that is in the queue.
    file: Option<PathBuf>,
    until: SystemTime,
    /// Why, as the rows say it.
    reason: String,
    /// The answer is for what was queued since then. One that was queued before can
    /// wait for less.
    holds_since: SystemTime,
    /// Where to go on with the rows that wait for the same, when they are many.
    rest: Rest,
    /// From when on the wait can be over: a transfer there ended, or what it waits for has
    /// no row, and nothing tells of its end.
    look_from: Option<SystemTime>,
    is_over: bool,
}

/// A repository, whether the work comes down from the cloud, and which work.
type Key = (PathBuf, bool, Who);

/// Whether git holds the first file back in a place of its own, for days with an open rebase:
/// a name such as the second one does not wait for it
/// ([`crate::git_at_work::GitWaits::holds_apart`]).
pub(crate) type WaitsApart<'a> = &'a dyn Fn(&Path, &Path) -> bool;

/// Whether the removal of the ref at a path takes nothing out of the cloud, because no version
/// of it was ever sent. git can pack a branch that is some moments old.
pub(crate) type TakesNothing<'a> = &'a dyn Fn(&DurableStateDb, &Path) -> Result<bool, StateDbError>;

/// The intent that asks whether it may go.
pub(crate) struct Asks<'a> {
    pub intent: &'a DurableIntentRecord,
    /// The time of the file here.
    pub written: &'a dyn Fn() -> Option<SystemTime>,
    /// Gives a path as the user knows it.
    pub shown: &'a dyn Fn(&Path) -> String,
    pub waits_apart: WaitsApart<'a>,
    pub takes_nothing: TakesNothing<'a>,
    /// The files that a reflog waits for, when it gets lines of this device: its last line has to
    /// be of the commit that the ref has. Empty for all other work.
    pub rests_on: &'a [PathBuf],
    /// The files that nothing waits for, because the user has to end their own wait.
    pub is_no_part: &'a dyn Fn(&Path) -> bool,
}

/// The repositories in which work waits. Memory only: after a start the first
/// intent of a repository finds the wait again.
#[derive(Default)]
pub(crate) struct Waits {
    by_repository: BTreeMap<Key, Wait>,
    /// What waited for something that landed, and where to go on with it.
    over: BTreeMap<Key, Rest>,
    /// Since when a file that waited for long finds nothing but what was queued in
    /// the last moments, and when one asked last.
    nothing_old: BTreeMap<(PathBuf, bool, Part), (SystemTime, SystemTime)>,
    /// The intents that waited for as long as one can, and when they were let go. An
    /// upload can wait for its slot before it asks again, and begins no new wait then.
    let_go: BTreeMap<i64, SystemTime>,
    /// The folders of branches here, each with the branch on its way that has its name in other
    /// capitals. What the cloud removed in them goes before it.
    in_the_way: BTreeMap<PathBuf, PathBuf>,
}

impl Waits {
    /// The download of `branch` needs the name of `folder` here.
    pub(crate) fn has_to_go_first(&mut self, folder: PathBuf, branch: PathBuf) {
        self.in_the_way.insert(folder, branch);
    }

    /// Whether the removal at `path` makes room for a branch that is still on its way.
    fn makes_room(&mut self, state_db: &DurableStateDb, path: &Path) -> Result<bool, StateDbError> {
        let found = (self.in_the_way.iter()).find(|(folder, _)| path.starts_with(folder));
        let Some((folder, branch)) = found.map(|(folder, branch)| (folder.clone(), branch)) else {
            return Ok(false);
        };
        let is_on_its_way =
            (state_db.queued_kinds_at(branch)?).contains(&PendingIntentKind::Download);
        if !is_on_its_way {
            self.in_the_way.remove(&folder);
        }
        Ok(is_on_its_way)
    }

    /// Until when an intent waits for other work in its repository, and why;
    /// `None` when it may go. One answer stands for all that waits for the same:
    /// it is put off in the queue together.
    ///
    /// A program that writes objects without a pause must not keep a branch back
    /// for ever. So after a time a branch waits no more when for some moments all
    /// objects on their way were new. It still waits for an older one: when the
    /// cloud takes the objects more slowly than the program writes them, an old
    /// branch in the cloud is whole, and a new one would name commits that are not
    /// there. Of the index it then waits only for the version that was queued before
    /// it: each one waits as long, and the next version would hold it again.
    pub(crate) fn hold(
        &mut self,
        state_db: &mut DurableStateDb,
        not_queued: &ChangesNotQueued<'_>,
        asks: Asks<'_>,
        now: SystemTime,
    ) -> Result<Option<(SystemTime, String)>, StateDbError> {
        let Asks {
            intent,
            written,
            shown,
            waits_apart,
            takes_nothing,
            rests_on,
            is_no_part,
        } = asks;
        let Some((git_folder, part)) = in_a_repository(&intent.path) else {
            return Ok(None);
        };
        let work = Work::of(part, intent.kind);
        let Some((work, who)) = work.and_then(|work| Some((work, work.who()?))) else {
            return Ok(None);
        };
        let is_joined = !rests_on.is_empty();
        let work = Work { is_joined, ..work };
        if who == Who::OldRef
            && intent.kind == PendingIntentKind::Delete
            && !intent.approved
            && takes_nothing(state_db, &intent.path)?
        {
            return Ok(None);
        }
        let is_a_branch = |path: &Path| {
            let below = path.strip_prefix(&git_folder).unwrap_or(path);
            let names: Vec<_> = below.iter().collect();
            (names.windows(2)).any(|pair| pair[0] == "refs" && pair[1] == "heads")
        };
        if who == Who::OldRef
            && is_a_branch(&intent.path)
            && !self.makes_room(state_db, &intent.path)?
            && a_head_comes_first(state_db, &git_folder, intent, work, waits_apart, now)?
        {
            let waits = engine::REPOSITORY_ORDER_WAIT_REASON.to_string();
            return Ok(Some((now + LOOK_AGAIN, waits)));
        }
        let age = |since: SystemTime| now.duration_since(since).ok();
        // The time in which git held it back is none of this wait. A commit can have come
        // meanwhile, so the last minute of it begins anew.
        let git_held_it =
            (intent.last_error.as_deref()).is_some_and(crate::git_at_work::is_a_wait_for_git);
        if git_held_it {
            self.let_go.remove(&intent.id);
            (self.nothing_old).remove(&(git_folder.clone(), work.comes_down, part));
        }
        let is_old = who == Who::Name && age(intent.enqueued_at).is_some_and(|age| age > LONGEST);
        let key = (git_folder, work.comes_down, who);
        let is_apart = |file: &Path, path: &Path| who == Who::Name && waits_apart(file, path);
        let is_apart_here = |file: &Path| {
            let is_no_part_of_it = || !is_an_object(file) && !rests_on.iter().any(|at| at == file);
            is_no_part(file) || is_apart(file, &intent.path) || is_joined && is_no_part_of_it()
        };
        if let Some(wait) = self.by_repository.get_mut(&key)
            && now < wait.until
            && wait.holds_since <= intent.enqueued_at
            && holds(who, work, wait.for_part)
            && !(wait.file.as_ref()).is_some_and(|file| is_apart_here(file))
        {
            wait.put_off_the_next(state_db, &key, &is_apart, takes_nothing)?;
            return Ok(Some((wait.until, wait.reason.clone())));
        }
        // The reports of the objects come before the one of what names them.
        // All of them are here within this time.
        if who == Who::Name && !is_old {
            let from = match intent.kind {
                PendingIntentKind::Download => Some(intent.enqueued_at),
                _ => written(),
            };
            if let Some(age) = from.and_then(age).filter(|age| *age < SETTLES) {
                let waits = engine::REPOSITORY_ORDER_WAIT_REASON.to_string();
                return Ok(Some((now + (SETTLES - age), waits)));
            }
        }
        // The whole `.git` left this device. What comes down into it waits for these removals.
        let is_gone = who == Who::OldObject
            && !work.comes_down
            && (key.0.symlink_metadata())
                .is_err_and(|error| error.kind() == std::io::ErrorKind::NotFound);
        let counts = |other: Work| work.waits_for(other) && !(is_gone && other.comes_down);
        // A new version of the file joins the row of the one before.
        let written_at = (!work.comes_down)
            .then(|| written().map_or(intent.enqueued_at, |at| at.max(intent.enqueued_at)));
        let look = |waited_since| Look {
            git_folder: &key.0,
            besides: Some(&intent.path),
            counts: &counts,
            waits_apart: &is_apart_here,
            waited_since,
            written_at,
            now,
        };
        let long_ago = is_old.then_some(intent.enqueued_at);
        let mut found = look(long_ago).finds(state_db, not_queued)?;
        let holds_since = match (who, long_ago) {
            (Who::Name, Some(since)) if found.is_some() => since,
            (Who::Name, _) => before(now, LONGEST),
            _ => SystemTime::UNIX_EPOCH,
        };
        if is_old {
            let of_the_part = (key.0.clone(), key.1, part);
            if let Some(found) = &found {
                // An old object counts for each branch, and an index only for a newer one.
                if found.part <= Part::OfAPack {
                    self.nothing_old.remove(&of_the_part);
                    self.let_go.remove(&intent.id);
                }
            } else {
                found = look(None).finds(state_db, not_queued)?;
                (self.nothing_old).retain(|_, (_, asked)| now < *asked + 2 * LOOK_AGAIN);
                self.let_go.retain(|_, at| now < *at + LONGEST);
                let (since, asked) = self.nothing_old.entry(of_the_part).or_insert((now, now));
                *asked = now;
                let is_over = age(*since).is_some_and(|age| age >= RECENT);
                if is_over || self.let_go.contains_key(&intent.id) {
                    self.let_go.insert(intent.id, now);
                    return Ok(None);
                }
            }
        }
        let Some(found) = found else {
            return Ok(None);
        };
        let reason = match found.file.as_ref().filter(|_| found.is_blocked) {
            Some(file) => format!("{}{}", engine::REPOSITORY_BLOCKED_PREFIX, shown(file)),
            None => engine::REPOSITORY_ORDER_WAIT_REASON.to_string(),
        };
        let mut wait = Wait {
            look_from: look_soon(&found, now).filter(|_| who != Who::OldObject),
            for_part: found.part,
            file: found.file,
            until: found.until,
            reason,
            holds_since,
            rest: Some((0, key.0.clone())),
            is_over: false,
        };
        wait.put_off_the_next(state_db, &key, &is_apart, takes_nothing)?;
        let answer = (wait.until, wait.reason.clone());
        self.by_repository.retain(|_, wait| now < wait.until);
        self.by_repository.insert(key, wait);
        Ok(Some(answer))
    }

    /// The work of `intent` ended.
    pub(crate) fn work_ended(&mut self, intent: &DurableIntentRecord) {
        self.let_go.remove(&intent.id);
        if self.by_repository.is_empty() {
            return;
        }
        let ended = in_a_repository(&intent.path);
        if let Some((git_folder, part)) = ended
            && let Some(work) = Work::of(part, intent.kind)
        {
            for who in [Who::Name, Who::OldRef] {
                let key = (git_folder.clone(), work.comes_down, who);
                if let Some(wait) = self.by_repository.get_mut(&key) {
                    wait.look_from = Some(SystemTime::UNIX_EPOCH);
                }
            }
        }
    }

    /// Makes the work due now in each repository in which nothing of the part
    /// that it waited for is on its way any more. What has to wait for another
    /// part is put off again at its next look. The removal of an object is not
    /// woken: a repository in use rests for a moment again and again, and there can
    /// be tens of thousands.
    pub(crate) fn end(
        &mut self,
        state_db: &mut DurableStateDb,
        not_queued: &ChangesNotQueued<'_>,
        waits_alone: &dyn Fn(&Path) -> bool,
        now: SystemTime,
    ) -> Result<(), StateDbError> {
        for (key, wait) in &mut self.by_repository {
            // The clock can go back.
            let is_early = |from: SystemTime| now < from && from <= now + LOOK_SOON;
            if wait.look_from.is_none_or(is_early) {
                continue;
            }
            let (git_folder, comes_down, who) = key;
            let look = Look {
                git_folder,
                besides: None,
                waits_apart: &|path| *who == Who::Name && waits_alone(path),
                counts: &|other| {
                    let of_this = (wait.for_part, false, *comes_down);
                    (other.part, other.is_a_removal, other.comes_down) == of_this
                },
                waited_since: None,
                written_at: None,
                now,
            };
            match look.finds(state_db, not_queued)? {
                Some(found) => wait.look_from = look_soon(&found, now),
                None => {
                    wait.is_over = true;
                    self.over.insert(key.clone(), Some((0, key.0.clone())));
                }
            }
        }
        self.by_repository.retain(|_, wait| !wait.is_over);
        for (key, rest) in std::mem::take(&mut self.over) {
            let rows = Rows {
                folder: &key.0,
                kinds: &KINDS,
                queued: since(SystemTime::UNIX_EPOCH),
                counts: &|kind, part| is_for(&key, part, kind),
                waits: &|row, _| waits_for_the_order(row),
            };
            let (waiting, rest) = rows.next(state_db, rest, &|row| row.available_at > now)?;
            state_db.make_due_at(&waiting, now, None)?;
            if rest.is_some() {
                self.over.insert(key, rest);
            }
        }
        Ok(())
    }
}

/// Whether a wait for `part` holds `work` too.
fn holds(who: Who, work: Work, part: Part) -> bool {
    let other = Work {
        part,
        is_a_removal: false,
        comes_down: work.comes_down,
        is_joined: false,
    };
    who == Who::OldObject || work.waits_for(other)
}

/// Whether the answers under `key` are for the work of `kind` with a file of `part`.
fn is_for(key: &Key, part: Part, kind: PendingIntentKind) -> bool {
    Work::of(part, kind).is_some_and(|work| work.comes_down == key.1 && work.who() == Some(key.2))
}

fn waits_for_the_order(row: &IntentInARepository) -> bool {
    row.waits_for.as_deref().is_some_and(|reason| {
        reason == engine::REPOSITORY_ORDER_WAIT_REASON
            || reason.starts_with(engine::REPOSITORY_BLOCKED_PREFIX)
    })
}

impl Wait {
    /// Puts off the next of the rows that wait for the same. A row with a reason of
    /// its own keeps it, and its time.
    fn put_off_the_next(
        &mut self,
        state_db: &mut DurableStateDb,
        key: &Key,
        is_apart: WaitsApart<'_>,
        takes_nothing: TakesNothing<'_>,
    ) -> Result<(), StateDbError> {
        let is_apart = |path: &Path| (self.file.as_ref()).is_some_and(|file| is_apart(file, path));
        let queue = &*state_db;
        let rows = Rows {
            folder: &key.0,
            kinds: &KINDS,
            queued: since(self.holds_since),
            counts: &|kind, part| {
                Work::of(part, kind).is_some_and(|work| {
                    is_for(key, part, kind) && holds(key.2, work, self.for_part)
                })
            },
            waits: &|row, kind| {
                (row.waits_for.is_none() || waits_for_the_order(row))
                    && !is_apart(&row.path)
                    && !(key.2 == Who::OldRef
                        && kind == PendingIntentKind::Delete
                        && takes_nothing(queue, &row.path).unwrap_or(false))
            },
        };
        let is_sooner = |row: &IntentInARepository| row.available_at < self.until;
        let (ids, rest) = rows.next(queue, self.rest.take(), &is_sooner)?;
        state_db.make_due_at(&ids, self.until, Some(&self.reason))?;
        self.rest = rest;
        Ok(())
    }
}

const SETTLES: Duration = Duration::from_millis(engine::REPOSITORY_SETTLES_MILLIS);
const LOOK_AGAIN: Duration = Duration::from_secs(engine::REPOSITORY_LOOK_AGAIN_SECONDS);
const LOOK_SOON: Duration = Duration::from_secs(engine::REPOSITORY_LOOK_SOON_SECONDS);
const NOT_QUEUED: Duration = Duration::from_secs(engine::REPOSITORY_NOT_QUEUED_SECONDS);
const LONGEST: Duration = Duration::from_secs(engine::REPOSITORY_LONGEST_WAIT_SECONDS);
const RECENT: Duration = Duration::from_secs(engine::REPOSITORY_RECENT_SECONDS);

/// When a wait for what a look found is worth another look. No transfer tells of the end of a
/// scan, or of a report with no row yet. A first sync can have hundreds of repositories that
/// wait for one scan, so none looks in each step.
fn look_soon(found: &Found, now: SystemTime) -> Option<SystemTime> {
    found.file.is_none().then_some(now + LOOK_SOON)
}

/// Whether the removal `intent` of a branch waits for a new `HEAD`: after a `git branch -m` the
/// old `HEAD` names the old branch, and without it git says that the branch has no commit. A
/// branch on its way that needs the place of this one, such as `a/x` in place of `a`, goes before
/// a `HEAD`, so this one goes before both. Here `a` is a folder by then, also when only its
/// capitals differ. A `HEAD` that git holds back in a place of its own, such as a linked worktree
/// with an open rebase, can take days, and names no branch that leaves.
fn a_head_comes_first(
    state_db: &DurableStateDb,
    git_folder: &Path,
    intent: &DurableIntentRecord,
    work: Work,
    waits_apart: WaitsApart<'_>,
    now: SystemTime,
) -> Result<bool, StateDbError> {
    let look = Look {
        git_folder,
        besides: Some(&intent.path),
        counts: &|other| {
            let is_a_new_one = !other.is_a_removal && other.comes_down == work.comes_down;
            other.part == Part::Head && is_a_new_one
        },
        waits_apart: &|head| waits_apart(head, &intent.path),
        waited_since: None,
        written_at: None,
        now,
    };
    if look.first_in_the_queue(state_db)?.is_none() {
        return Ok(false);
    }
    // What needs the place is here already on the device that made the change, also when only
    // its capitals differ.
    let above = || (intent.path.ancestors().skip(1)).take_while(|folder| *folder != git_folder);
    if !work.comes_down && (intent.path.is_dir() || above().any(Path::is_file)) {
        return Ok(false);
    }
    // The folder of a removed branch can go too, and a removal needs no place.
    let brings_a_file = |kind: &PendingIntentKind| {
        Work::of(Part::Ref, *kind).is_some_and(|work| !work.is_a_removal)
    };
    for place in above().chain([intent.path.as_path()]) {
        if state_db.queued_kinds_at(place)?.iter().any(brings_a_file) {
            return Ok(false);
        }
    }
    let below = state_db.queued_kinds_under(&intent.path)?;
    Ok(!below.iter().any(brings_a_file))
}

/// A look at what is on its way in a repository.
struct Look<'a> {
    git_folder: &'a Path,
    /// The file for which the look is: its own work does not count.
    besides: Option<&'a Path>,
    /// The work that the look is for.
    counts: &'a dyn Fn(Work) -> bool,
    /// The files whose work does not count, whatever it is.
    waits_apart: &'a dyn Fn(&Path) -> bool,
    /// Since when the file waits, when that is long ago. An object of the last
    /// moments does not count then, and another file only when it was queued before.
    waited_since: Option<SystemTime>,
    /// When the content of the file was made. `None` when that is not known, as for one that
    /// comes down: another report can have joined its row.
    written_at: Option<SystemTime>,
    now: SystemTime,
}

/// What a look found.
struct Found {
    /// A part that is on its way.
    part: Part,
    /// When to look again.
    until: SystemTime,
    /// Its file, when that is in the queue.
    file: Option<PathBuf>,
    /// It cannot go on by itself.
    is_blocked: bool,
}

impl Look<'_> {
    fn finds(
        &self,
        state_db: &DurableStateDb,
        not_queued: &ChangesNotQueued<'_>,
    ) -> Result<Option<Found>, StateDbError> {
        let found = |part, wait| Found {
            part,
            until: self.now + wait,
            file: None,
            is_blocked: false,
        };
        if let Some((part, file, is_blocked)) = self.first_in_the_queue(state_db)? {
            return Ok(Some(Found {
                file: Some(file),
                is_blocked,
                ..found(part, LOOK_AGAIN)
            }));
        }
        if let Some((part, file)) = self.first_that_failed(state_db)? {
            return Ok(Some(Found {
                file: Some(file),
                is_blocked: true,
                ..found(part, LOOK_AGAIN)
            }));
        }
        if let Some(part) = self.first_in_a_scan(state_db, not_queued)? {
            return Ok(Some(found(part, NOT_QUEUED)));
        }
        if self.waited_since.is_some() {
            return Ok(None);
        }
        let reported = PendingIntentKind::Upload;
        let counts = |part| self.counts_as(part, reported);
        let mut after = self.git_folder.to_path_buf();
        while let Some(path) = not_queued.next_written(self.git_folder, &after) {
            if let Some((_, part)) = in_a_repository(&path)
                && counts(part)
                && !(self.waits_apart)(&path)
            {
                return Ok(Some(found(part, NOT_QUEUED)));
            }
            after = past(&path, &counts);
        }
        Ok(None)
    }

    fn counts_as(&self, part: Part, kind: PendingIntentKind) -> bool {
        Work::of(part, kind).is_some_and(self.counts)
    }

    /// The part of the first intent that counts, its file, and whether it cannot go on by
    /// itself.
    fn first_in_the_queue(
        &self,
        state_db: &DurableStateDb,
    ) -> Result<Option<(Part, PathBuf, bool)>, StateDbError> {
        let ever = since(SystemTime::UNIX_EPOCH);
        let queued = match self.waited_since {
            None => vec![(ever.clone(), true), (ever, false)],
            Some(since_then) => vec![
                (SystemTime::UNIX_EPOCH..=before(self.now, RECENT), true),
                // The clock went back.
                (since(self.now + Duration::from_secs(1)), true),
                (SystemTime::UNIX_EPOCH..=since_then, false),
            ],
        };
        let mut first = None;
        for (queued, are_objects) in queued {
            for kind in KINDS {
                let counts =
                    |part| (part <= Part::OfAPack) == are_objects && self.counts_as(part, kind);
                if first.is_some() || !PARTS.into_iter().any(counts) {
                    continue;
                }
                each_intent(
                    state_db,
                    (self.git_folder, self.git_folder),
                    kind,
                    &queued,
                    &counts,
                    &mut |row, part| {
                        if Some(row.path.as_path()) != self.besides
                            && !(self.waits_apart)(&row.path)
                        {
                            first = Some((part, row.path, row.is_blocked));
                        }
                        first.is_some()
                    },
                )?;
            }
        }
        Ok(first)
    }

    /// Whether the removal at `path` is the one of a folder: a file that synced has its row.
    fn is_of_a_folder(
        state_db: &DurableStateDb,
        path: &Path,
        kind: PendingIntentKind,
    ) -> Result<bool, StateDbError> {
        let is_a_removal = matches!(
            kind,
            PendingIntentKind::Delete | PendingIntentKind::ApplyRemoteDelete
        );
        Ok(is_a_removal && state_db.sync_index(path)?.is_none())
    }

    /// One that failed for good is owed too. An upload is, while its file is here.
    fn first_that_failed(
        &self,
        state_db: &DurableStateDb,
    ) -> Result<Option<(Part, PathBuf)>, StateDbError> {
        let mut first = None;
        state_db.each_failure_under(self.git_folder, &mut |path, kind| {
            // The removal of a folder that failed is owed by nobody in it.
            let is_of_a_folder = || Self::is_of_a_folder(state_db, path, kind).unwrap_or(true);
            if first.is_none()
                && let Some((_, part)) = in_a_repository(path)
                && let Some(work) = Work::of(part, kind)
                && (self.counts)(work)
                && !(self.waits_apart)(path)
                && (work.is_a_removal || work.comes_down || path.symlink_metadata().is_ok())
                && !is_of_a_folder()
            {
                first = Some((part, path.to_path_buf()));
            }
        })?;
        Ok(first)
    }

    /// A part that a scan has still to find in this repository.
    fn first_in_a_scan(
        &self,
        state_db: &DurableStateDb,
        not_queued: &ChangesNotQueued<'_>,
    ) -> Result<Option<Part>, StateDbError> {
        let holds = |folder: &Path| self.first_that_can_be_in(folder);
        let found = self.first_that_a_scan_can_find(state_db, not_queued, &holds)?;
        // With storms that never end each scan has another one behind it. The first that
        // began after the file was written finds what the file needs.
        let is_old = self.waited_since.is_some() && found.is_some();
        let written_at = self.written_at.filter(|_| is_old);
        match written_at.and_then(|written_at| not_queued.walk_since(written_at)) {
            Some(walk) => Ok(walk.first_folder_to_list(self.git_folder, true, &holds)),
            None => Ok(found),
        }
    }

    fn first_that_a_scan_can_find(
        &self,
        state_db: &DurableStateDb,
        not_queued: &ChangesNotQueued<'_>,
        holds: &dyn Fn(&Path) -> Option<Part>,
    ) -> Result<Option<Part>, StateDbError> {
        for folder in self.git_folder.ancestors() {
            if not_queued.a_scan_begins_at(folder) && state_db.a_scan_waits_at(folder)? {
                return Ok(holds(folder));
            }
        }
        let mut first = None;
        each_intent(
            state_db,
            (self.git_folder, self.git_folder),
            PendingIntentKind::ReconcileSubtree,
            &since(SystemTime::UNIX_EPOCH),
            &|_| true,
            &mut |scan, _| {
                first = holds(&scan.path).filter(|_| scan.is_pending);
                first.is_some()
            },
        )?;
        Ok(first.or_else(|| not_queued.first_folder_to_list(self.git_folder, holds)))
    }

    /// The first part that counts and that `folder` can hold, when nobody listed it
    /// yet.
    fn first_that_can_be_in(&self, folder: &Path) -> Option<Part> {
        let counts = |part: &Part| {
            // A scan finds what goes up and what comes down.
            [PendingIntentKind::Upload, PendingIntentKind::Download]
                .iter()
                .any(|kind| self.counts_as(*part, *kind))
        };
        if self.git_folder.starts_with(folder) {
            return PARTS.into_iter().find(counts);
        }
        // `modules`, and a folder in it, can have all that a git folder has. So can a linked
        // worktree, for its submodules.
        let above = ["", "x/", "modules/x/", "x/modules/x/"];
        ["objects/ab/cdef", "index", "packed-refs", "file"]
            .iter()
            .flat_map(|name| above.map(|above| folder.join(format!("{above}{name}"))))
            .filter_map(|path| in_a_repository(&path))
            .map(|(_, part)| part)
            .find(counts)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::Ordering;

    #[test]
    fn each_file_of_a_repository_has_its_part() {
        for (path, part) in [
            ("objects/ab/cdef", Part::Object),
            ("objects/pack/pack-1.pack", Part::Object),
            ("lfs/objects/ab/cd/abcd", Part::Object),
            ("modules/libs/one/objects/ab/cdef", Part::Object),
            ("modules/one/modules/two/objects/ab/cdef", Part::Object),
            ("modules/one/objects/ab", Part::Object),
            ("modules/one/objects", Part::Object),
            ("modules/libs/one/objects/pack", Part::Object),
            ("modules/libs/one/refs/heads", Part::Ref),
            ("objects/pack/pack-1.idx", Part::OfAPack),
            ("objects/pack/multi-pack-index", Part::OfAPack),
            ("objects/info/commit-graph", Part::OfAPack),
            ("packed-refs", Part::PackedRefs),
            ("modules/libs/one/packed-refs", Part::PackedRefs),
            ("refs/heads/main", Part::Ref),
            ("refs/remotes/origin/HEAD", Part::Ref),
            ("modules/libs/one/refs/heads/main", Part::Ref),
            ("worktrees/wt/refs/bisect/bad", Part::Ref),
            // Branches with the names of these files.
            ("refs/heads/objects/one", Part::Ref),
            ("refs/heads/logs/packed-refs", Part::Ref),
            ("modules/one/refs/heads/objects/one", Part::Ref),
            ("logs/refs/heads/objects/one", Part::Other),
            ("logs/HEAD", Part::Other),
            ("index", Part::Index),
            ("shallow", Part::Index),
            ("modules/lib/index", Part::Index),
            ("worktrees/wt/index", Part::Other),
            ("refs/heads/index", Part::Ref),
            ("refs", Part::Ref),
            ("HEAD", Part::Head),
            ("worktrees/one/HEAD", Part::Head),
            // Submodules and worktrees with the names of these folders.
            ("modules/objects/objects/ab/cdef", Part::Object),
            ("modules/objects/HEAD", Part::Head),
            ("modules/objects/refs/heads/one", Part::Ref),
            ("modules/refs/objects/ab/cdef", Part::Object),
            ("modules/refs/index", Part::Index),
            ("modules/logs/refs/heads/one", Part::Ref),
            ("modules/logs/HEAD", Part::Head),
            ("modules/libs/objects/objects/ab/cdef", Part::Object),
            ("modules/libs/objects/refs/heads/one", Part::Ref),
            ("worktrees/refs/HEAD", Part::Head),
            ("worktrees/objects/index", Part::Other),
            // `git submodule add <address> terraform/modules`.
            ("modules/terraform/modules/objects/ab/cdef", Part::Object),
            ("modules/terraform/modules/refs/heads/main", Part::Ref),
            ("modules/terraform/modules/index", Part::Index),
            ("modules/terraform/modules/HEAD", Part::Head),
            ("modules/terraform/modules/config", Part::Other),
            ("modules/one/refs/objects/ab/cdef", Part::Object),
            ("modules/one/refs/refs/heads/main", Part::Ref),
            ("modules/one/refs/HEAD", Part::Head),
            ("modules/one/refs/jj/keep/ab", Part::Ref),
            ("modules/one/logs/objects/pack/pack-1.idx", Part::OfAPack),
            ("modules/one/logs/index", Part::Index),
            // `git submodule add <address> services/logs`. The reflog of a branch of
            // `services` would have the path of a branch here, and waits for more then.
            ("modules/services/logs/COMMIT_EDITMSG", Part::Other),
            ("modules/services/logs/config", Part::Other),
            ("modules/services/logs/objects/ab/cdef", Part::Object),
            ("modules/services/logs/refs/heads/main", Part::Ref),
            ("modules/services/logs/refs/jj/keep/ab", Part::Ref),
            ("modules/services/logs/logs/HEAD", Part::Other),
            ("modules/one/refs/config", Part::Other),
            ("modules/one/lfs/objects/ab/cdef", Part::Object),
            ("modules/one/lfs/HEAD", Part::Head),
            ("modules/one/worktrees/wt/index", Part::Other),
            ("modules/one/worktrees/wt/HEAD", Part::Head),
            ("modules/one/worktrees/wt/refs/bisect/bad", Part::Ref),
            ("modules/one/worktrees/objects/ab/cdef", Part::Object),
            ("modules/one/worktrees/index", Part::Index),
            // A submodule in a linked worktree.
            ("worktrees/wt/modules/lib/objects/ab/cdef", Part::Object),
            ("worktrees/wt/modules/lib/refs/heads/main", Part::Ref),
            ("worktrees/wt/modules/lib/index", Part::Other),
            ("worktrees/wt/modules/lib/HEAD", Part::Head),
            // `git init --ref-format=reftable`.
            ("reftable/tables.list", Part::Ref),
            (
                "reftable/0x000000000001-0x000000000002-ab.ref",
                Part::OfAPack,
            ),
            ("modules/libs/one/reftable/tables.list", Part::Ref),
            ("modules/libs/one/reftable/0x01-0x02-ab.ref", Part::OfAPack),
            ("worktrees/wt/reftable/tables.list", Part::Ref),
        ] {
            let git_folder = PathBuf::from("/s/app/.git");
            assert_eq!(
                in_a_repository(&git_folder.join(path)),
                Some((git_folder, part)),
                "{path}"
            );
        }
        for path in ["/s/app/objects/ab/cdef", "/s/app/.git", "/s/.github/HEAD"] {
            assert_eq!(in_a_repository(Path::new(path)), None, "{path}");
        }
    }

    #[test]
    fn a_folder_that_nobody_listed_counts_for_what_it_may_hold() {
        let git_folder = Path::new("/s/app/.git");
        let first = |folder: &str, work: Work| {
            let look = Look {
                git_folder,
                besides: None,
                counts: &|other| work.waits_for(other),
                waits_apart: &|_| false,
                waited_since: None,
                written_at: None,
                now: SystemTime::UNIX_EPOCH,
            };
            look.first_that_can_be_in(Path::new(folder))
        };
        let branch = Work::of(Part::Ref, PendingIntentKind::Upload).expect("work");
        let head = Work::of(Part::Head, PendingIntentKind::Download).expect("work");
        let old_ref = Work::of(Part::Ref, PendingIntentKind::Delete).expect("work");
        for (folder, for_a_branch, for_head) in [
            ("/s", Some(Part::Object), Some(Part::Object)),
            ("/s/app/.git", Some(Part::Object), Some(Part::Object)),
            (
                "/s/app/.git/objects/ab",
                Some(Part::Object),
                Some(Part::Object),
            ),
            (
                "/s/app/.git/modules/libs",
                Some(Part::Object),
                Some(Part::Object),
            ),
            (
                "/s/app/.git/modules",
                Some(Part::Object),
                Some(Part::Object),
            ),
            (
                "/s/app/.git/worktrees",
                Some(Part::Object),
                Some(Part::Object),
            ),
            (
                "/s/app/.git/worktrees/wt",
                Some(Part::Object),
                Some(Part::Object),
            ),
            ("/s/app/.git/refs/heads", None, Some(Part::Ref)),
            ("/s/app/.git/logs", None, None),
        ] {
            assert_eq!(first(folder, branch), for_a_branch, "{folder}");
            assert_eq!(first(folder, head), for_head, "{folder}");
        }
        assert_eq!(first("/s/app", old_ref), Some(Part::PackedRefs));
        assert_eq!(first("/s/app/.git/refs", old_ref), None);
    }

    /// What is passed in one step has nothing in it that counts.
    #[test]
    fn no_step_passes_a_file_that_counts() {
        let names = [
            "HEAD",
            "config",
            "index",
            "lfs/objects/ab/cd/abcd",
            "logs/HEAD",
            "logs/refs/heads/one",
            // The folders too: each one that goes has a row.
            "modules",
            "modules/lib",
            "modules/lib/HEAD",
            "modules/lib/logs/HEAD",
            "modules/lib/objects",
            "modules/lib/objects/ab",
            "modules/lib/objects/ab/1",
            "modules/lib/objects/pack/pack-1.idx",
            "modules/lib/worktrees/wt/HEAD",
            "modules/lib/worktrees/wt/modules/deep/objects/ab/1",
            "modules/services/logs/COMMIT_EDITMSG",
            "modules/services/logs/HEAD",
            "modules/services/logs/index",
            "modules/services/logs/logs/HEAD",
            "modules/services/logs/objects/ab/1",
            "modules/services/logs/objects/pack/pack-1.idx",
            "modules/services/logs/refs/heads/one",
            "modules/services/refs/HEAD",
            "modules/services/refs/config",
            "modules/services/refs/objects/ab/1",
            "modules/services/refs/refs/heads/one",
            "modules/terraform/modules/objects/ab/1",
            "modules/terraform/modules/refs/heads/one",
            "objects",
            "objects/ab",
            "objects/ab/1",
            "objects/info/commit-graph",
            "objects/pack/pack-1.idx",
            "objects/pack/pack-1.pack",
            "packed-refs",
            "refs/heads/one",
            "refs/tags/one",
            "reftable/0x01-0x02-ab.ref",
            "reftable/tables.list",
            "worktrees",
            "worktrees/a",
            "worktrees/a/COMMIT_EDITMSG",
            "worktrees/a/HEAD",
            "worktrees/a/modules/lib/index",
            "worktrees/a/modules/lib/objects/ab/1",
            "worktrees/a/modules/lib/refs/heads/one",
            "worktrees/a/refs/bisect/bad",
            "worktrees/b/index",
        ];
        assert!(names.is_sorted());
        let git_folder = Path::new("/s/app/.git");
        let files = names.map(|name| git_folder.join(name));
        for wanted in 1..1u32 << PARTS.len() {
            let counts = |part: Part| wanted & (1 << part as u32) != 0;
            let mut seen = Vec::new();
            let mut steps = 0;
            let mut after = git_folder.to_path_buf();
            while let Some(next) = files.iter().find(|file| **file > after) {
                seen.push(next);
                steps += 1;
                after = past(next, &counts);
                assert!(after >= *next, "a step goes on");
            }
            let that_count = files
                .iter()
                .filter(|file| in_a_repository(file).is_some_and(|(_, part)| counts(part)));
            let missed: Vec<_> = that_count.filter(|file| !seen.contains(file)).collect();
            assert!(missed.is_empty(), "{wanted:b}: {missed:?}");
            assert!(steps <= files.len());
        }
        let of_a_worktree = git_folder.join("worktrees/a/COMMIT_EDITMSG");
        let is_an_object = |part| part == Part::Object;
        let next = past(&of_a_worktree, &is_an_object);
        assert_eq!(next, git_folder.join("worktrees/a/modules"));
        // Thousands of files can be in each of these, and one step passes them.
        let is_a_ref = |part| part == Part::Ref;
        for (file, folder) in [
            ("objects/ab/1", "objects"),
            ("lfs/objects/ab/cd/abcd", "lfs/objects"),
            ("modules/lib/objects/ab/1", "modules/lib/objects/ab"),
        ] {
            let next = past(&git_folder.join(file), &is_a_ref);
            assert_eq!(next, git_folder.join(folder).join("\u{10ffff}"), "{file}");
        }
    }

    /// A queue of one device with work in repositories.
    struct Queue {
        folder: tempfile::TempDir,
        state_db: DurableStateDb,
        waits: Waits,
        now: SystemTime,
        /// The names that git holds back, each with the place that waits for the same.
        apart: Vec<[&'static str; 2]>,
        /// Each file here was written now.
        is_written_now: bool,
        /// The files that nothing waits for.
        no_part: std::collections::BTreeSet<PathBuf>,
        /// The files that the reflog that comes down waits for.
        rests_on: Vec<&'static str>,
    }

    impl Queue {
        fn new() -> Self {
            let folder = tempfile::TempDir::new().expect("temp dir");
            std::fs::create_dir_all(folder.path().join("app/.git")).expect("a repository");
            let state_db = DurableStateDb::open(folder.path().join("vapor.sqlite")).expect("open");
            let now = SystemTime::UNIX_EPOCH + Duration::from_secs(1_800_000_000);
            Self {
                folder,
                state_db,
                waits: Waits::default(),
                now,
                apart: Vec::new(),
                is_written_now: false,
                rests_on: Vec::new(),
                no_part: std::collections::BTreeSet::new(),
            }
        }

        fn path(&self, name: &str) -> PathBuf {
            let git_folder = self.folder.path().join("app/.git");
            match name {
                "" => git_folder,
                name => git_folder.join(name),
            }
        }

        fn add(&mut self, kind: PendingIntentKind, names: &[&str]) {
            let intents: Vec<_> = (names.iter())
                .map(|name| (self.path(name), kind, self.now))
                .collect();
            (self.state_db)
                .enqueue_intents_coalesced(&intents, crate::safeguards::IntentSource::Fresh)
                .expect("enqueue");
            // Only a file that synced is removed.
            for (path, kind, now) in intents {
                if Work::of(Part::Other, kind).is_some_and(|work| work.is_a_removal) {
                    (self.state_db)
                        .record_synced_version(&path, "hash", 1, None, None, "", now)
                        .expect("a row");
                }
            }
        }

        fn later(&mut self, seconds: u64) {
            self.now += Duration::from_secs(seconds);
        }

        fn hold(&mut self, intent: &DurableIntentRecord) -> Option<(SystemTime, String)> {
            self.hold_next_to(&ChangesNotQueued::default(), intent)
        }

        fn hold_next_to(
            &mut self,
            not_queued: &ChangesNotQueued<'_>,
            intent: &DurableIntentRecord,
        ) -> Option<(SystemTime, String)> {
            let written = self.is_written_now.then_some(self.now);
            let apart = self
                .apart
                .iter()
                .map(|names| names.map(|name| self.path(name)));
            let apart: Vec<[PathBuf; 2]> = apart.collect();
            let rests_on: Vec<_> = self.rests_on.iter().map(|name| self.path(name)).collect();
            (self.waits)
                .hold(
                    &mut self.state_db,
                    not_queued,
                    Asks {
                        intent,
                        written: &|| written,
                        shown: &|path| path.file_name().expect("a name").to_string_lossy().into(),
                        waits_apart: &|file, path| {
                            (apart.iter())
                                .any(|[held, place]| held == file && !path.starts_with(place))
                        },
                        takes_nothing: &DurableStateDb::sync_index_knows_nothing_at_or_under,
                        rests_on: &rests_on,
                        is_no_part: &|path| self.no_part.contains(path),
                    },
                    self.now,
                )
                .expect("hold")
        }

        /// A scan of `folder` that waits for its turn, or for its next step.
        fn add_a_scan_that_waits(&mut self, folder: &Path) {
            let scan = PendingIntentKind::ReconcileSubtree;
            let added = self.state_db.enqueue_intent(folder, scan, self.now);
            let id = added.expect("enqueue").id;
            while let Some(leased) = self.state_db.lease_next_ready(self.now).expect("lease") {
                let is_the_scan = leased.id == id;
                let until = self.now + Duration::from_secs(if is_the_scan { 3_600 } else { 1 });
                self.put_back(&leased, until, None);
            }
            self.later(1);
        }

        fn put_back(&mut self, intent: &DurableIntentRecord, until: SystemTime, why: Option<&str>) {
            assert!(until > self.now, "a wait has an end that is to come");
            (self.state_db)
                .requeue_leased(intent.id, until, why)
                .expect("requeue");
        }

        /// Takes all that is due out of the queue. What the order holds goes
        /// back, and the rest is in work.
        fn start(&mut self) -> Vec<DurableIntentRecord> {
            let mut started = Vec::new();
            while let Some(intent) = self.state_db.lease_next_ready(self.now).expect("lease") {
                match self.hold(&intent) {
                    Some((until, reason)) => self.put_back(&intent, until, Some(&reason)),
                    None => started.push(intent),
                }
            }
            started
        }

        fn end(&mut self, intent: &DurableIntentRecord) {
            assert!(self.state_db.complete_leased(intent.id).expect("complete"));
            self.waits.work_ended(intent);
            self.end_waits();
        }

        fn end_waits(&mut self) {
            self.end_waits_next_to(&ChangesNotQueued::default());
        }

        fn end_waits_next_to(&mut self, not_queued: &ChangesNotQueued<'_>) {
            let apart = self
                .apart
                .iter()
                .map(|names| names.map(|name| self.path(name)));
            let apart: Vec<[PathBuf; 2]> = apart.collect();
            (self.waits)
                .end(
                    &mut self.state_db,
                    not_queued,
                    &|path| {
                        apart
                            .iter()
                            .any(|[held, place]| held == path && held == place)
                    },
                    self.now,
                )
                .expect("end the waits");
        }

        fn names(&self, intents: &[DurableIntentRecord]) -> Vec<String> {
            let mut names: Vec<String> = (intents.iter())
                .map(|intent| {
                    let name = intent
                        .path
                        .strip_prefix(self.path(""))
                        .expect("in the .git");
                    name.to_string_lossy().replace('\\', "/")
                })
                .collect();
            names.sort();
            names
        }

        /// Starts what is due, looks at its names, and ends it.
        fn goes(&mut self, names: &[&str]) {
            let started = self.start();
            assert_eq!(self.names(&started), names);
            for intent in &started {
                self.end(intent);
            }
        }
    }

    #[test]
    fn a_commit_goes_in_the_order_in_which_git_wrote_it() {
        for kind in [PendingIntentKind::Upload, PendingIntentKind::Download] {
            let mut queue = Queue::new();
            queue.add(
                kind,
                &["HEAD", "index", "refs/heads/one", "objects/pack/pack-1.idx"],
            );
            queue.add(kind, &["objects/pack/pack-1.pack", "objects/ab/cdef"]);
            queue.later(3);
            // Each step begins in the moment in which the one before ended.
            queue.goes(&["objects/ab/cdef", "objects/pack/pack-1.pack"]);
            queue.goes(&["objects/pack/pack-1.idx"]);
            queue.goes(&["index"]);
            queue.goes(&["refs/heads/one"]);
            queue.goes(&["HEAD"]);
            assert_eq!(queue.start(), []);
        }
    }

    /// Programs write the index of each linked worktree all the time.
    #[test]
    fn a_branch_waits_for_the_index_of_the_project_and_not_for_one_of_a_worktree() {
        let mut queue = Queue::new();
        queue.add(
            PendingIntentKind::Upload,
            &["refs/heads/one", "worktrees/wt/index", "index"],
        );
        queue.later(3);
        queue.goes(&["index", "worktrees/wt/index"]);
        queue.goes(&["refs/heads/one"]);
    }

    #[test]
    fn a_branch_waits_for_no_other_direction_and_no_other_repository() {
        let mut queue = Queue::new();
        queue.add(PendingIntentKind::Download, &["objects/ab/cdef"]);
        for other in ["other/.git/objects/ab/1", "app/.git-old/.git/objects/ab/1"] {
            let other = queue.folder.path().join(other);
            queue.add(
                PendingIntentKind::Upload,
                &[other.to_str().expect("a name")],
            );
        }
        queue.add(PendingIntentKind::Upload, &["refs/heads/one"]);
        queue.later(3);
        assert_eq!(queue.start().len(), 4);
    }

    #[test]
    fn an_old_object_leaves_after_all_that_took_its_place() {
        for (transfer, removal) in [
            (PendingIntentKind::Upload, PendingIntentKind::Delete),
            (
                PendingIntentKind::Download,
                PendingIntentKind::ApplyRemoteDelete,
            ),
        ] {
            let mut queue = Queue::new();
            queue.add(
                removal,
                &["objects/ab/cdef", "refs/heads/one", "gitk.cache"],
            );
            queue.add(
                transfer,
                &["objects/pack/pack-1.pack", "packed-refs", "index"],
            );
            queue.later(3);
            queue.goes(&["gitk.cache", "objects/pack/pack-1.pack"]);
            queue.goes(&["index"]);
            queue.goes(&["packed-refs"]);
            queue.goes(&["refs/heads/one"]);
            queue.later(engine::REPOSITORY_LOOK_AGAIN_SECONDS);
            queue.goes(&["objects/ab/cdef"]);
        }
    }

    /// A project that got another name takes the objects of the cloud along, also when its files
    /// go one by one. A clone of it does not, and nothing does within one repository.
    #[test]
    fn a_file_goes_with_its_repository_only_when_that_one_moved() {
        let folder = tempfile::TempDir::new().expect("temp dir");
        std::fs::create_dir_all(folder.path().join("here/.git")).expect("a repository");
        let file = |name: &str| folder.path().join(name);
        for (from, to, goes) in [
            ("gone/.git/objects/ab/1", "new/.git/objects/ab/1", true),
            ("gone/.git/objects/ab/1", "a/b/.git/objects/ab/1", true),
            (
                "gone/.git/refs/heads/main",
                "new/.git/refs/heads/topic",
                false,
            ),
            ("here/.git/objects/ab/1", "new/.git/objects/ab/1", false),
            ("gone/readme", "new/.git/readme", false),
        ] {
            let found = went_with_its_repository(&file(from), &file(to));
            assert_eq!(found, goes, "{from} to {to}");
        }
    }

    /// `git branch -m` on the current branch. The old name stays until the new `HEAD` is there,
    /// but for a new name that needs its place.
    #[test]
    fn the_old_name_of_a_branch_leaves_after_the_head() {
        for (transfer, removal) in [
            (PendingIntentKind::Upload, PendingIntentKind::Delete),
            (
                PendingIntentKind::Download,
                PendingIntentKind::ApplyRemoteDelete,
            ),
        ] {
            let mut queue = Queue::new();
            queue.add(removal, &["refs/heads/old"]);
            queue.add(transfer, &["objects/ab/1", "refs/heads/new", "HEAD"]);
            queue.later(3);
            let object = queue.start();
            assert_eq!(queue.names(&object), ["objects/ab/1"]);
            queue.later(60);
            assert_eq!(queue.start(), []);
            queue.end(&object[0]);
            queue.goes(&["refs/heads/new"]);
            queue.goes(&["HEAD"]);
            queue.later(engine::REPOSITORY_LOOK_AGAIN_SECONDS);
            queue.goes(&["refs/heads/old"]);

            // The last branch of a folder, whose folder goes too. The refs of a tool are no
            // branch, and no `HEAD` names them.
            let mut queue = Queue::new();
            queue.add(
                removal,
                &["refs/heads/feature/x", "refs/heads/feature", "refs/t3/one"],
            );
            queue.add(transfer, &["objects/ab/1", "HEAD"]);
            queue.later(3);
            let started = queue.start();
            let started = queue.names(&started);
            assert_eq!(
                started,
                ["objects/ab/1", "refs/t3/one"],
                "the folder takes `x` along"
            );

            for (old, new) in [("one", "one/x"), ("one/x", "one")] {
                let [old, new] = [old, new].map(|name| format!("refs/heads/{name}"));
                let mut queue = Queue::new();
                queue.add(removal, &[&old]);
                queue.add(transfer, &["objects/ab/1", &new, "HEAD"]);
                queue.later(3);
                let started = queue.start();
                assert_eq!(queue.names(&started), ["objects/ab/1", old.as_str()]);
            }
        }
    }

    /// Somebody removes a submodule, or the last branch of a folder. The removal of the
    /// folder stands for the files in it until each has a row of its own. From then on it
    /// waits for them, so none of them can wait for it.
    #[test]
    fn the_removal_of_a_folder_holds_the_old_objects_until_its_files_are_queued() {
        for folder in ["modules/lib", "refs/heads/feature"] {
            let mut queue = Queue::new();
            let path = queue.path(folder);
            let removal = PendingIntentKind::Delete;
            (queue.state_db.enqueue_intent(&path, removal, queue.now)).expect("enqueue");
            let started = queue.start();
            assert_eq!(started.len(), 1);
            queue.add(removal, &["objects/ab/cdef"]);
            assert_eq!(queue.start(), [], "{folder}");
            let soon = queue.now + Duration::from_secs(5);
            queue.put_back(&started[0], soon, Some(engine::FOLDER_DELETE_WAIT_REASON));
            queue.later(engine::REPOSITORY_LOOK_AGAIN_SECONDS);
            let went = queue.start();
            assert!(
                went.iter().any(|one| one.path.ends_with("cdef")),
                "{folder}: {went:?}"
            );
        }
    }

    /// Somebody removes a project here while a commit of another device comes down. The commit
    /// waits until the folder of the project left the cloud, so nothing in there waits for it.
    #[test]
    fn the_objects_of_a_project_that_is_gone_wait_for_no_commit_that_comes_down() {
        for (is_gone, removal, goes) in [
            (true, PendingIntentKind::Delete, true),
            (false, PendingIntentKind::Delete, false),
            (true, PendingIntentKind::ApplyRemoteDelete, false),
        ] {
            let mut queue = Queue::new();
            queue.add(
                PendingIntentKind::Download,
                &["objects/ab/new", "refs/heads/one"],
            );
            queue.later(3);
            assert_eq!(queue.start().len(), 1, "the branch waits for its object");
            if is_gone {
                std::fs::remove_dir_all(queue.folder.path().join("app")).expect("remove");
            }
            queue.add(removal, &["objects/ab/old"]);
            queue.later(3);
            let went = queue.start();
            assert_eq!(
                went.iter().any(|one| one.path.ends_with("old")),
                goes,
                "{removal:?}"
            );
        }
    }

    /// git removed a branch that never went up, so nobody can need it: neither the one that asks
    /// after an old branch began to wait, nor the one that asks first. A folder of old branches
    /// has no row of its own.
    #[test]
    fn a_removal_that_takes_nothing_out_of_the_cloud_waits_for_nothing() {
        for (new, old) in [("one", "two"), ("two", "one")] {
            let [new, old] = [new, old].map(|name| format!("refs/heads/{name}"));
            for old_asks_first in [true, false] {
                let mut queue = Queue::new();
                queue.add(PendingIntentKind::Upload, &["objects/ab/1", "HEAD"]);
                let folder = queue.path("refs/heads/topic");
                (queue.state_db)
                    .record_synced_version(&folder.join("x"), "hash", 1, None, None, "", queue.now)
                    .expect("a row");
                if old_asks_first {
                    queue.add(PendingIntentKind::Delete, &[&old]);
                }
                for path in [queue.path(&new), folder] {
                    (queue.state_db)
                        .enqueue_intent(&path, PendingIntentKind::Delete, queue.now)
                        .expect("enqueue");
                }
                if !old_asks_first {
                    queue.add(PendingIntentKind::Delete, &[&old]);
                }
                queue.later(3);
                let started = queue.start();
                let removals: Vec<_> = (started.into_iter())
                    .filter(|intent| intent.kind == PendingIntentKind::Delete)
                    .collect();
                assert_eq!(queue.names(&removals), [new.as_str()], "{old_asks_first}");
            }
        }
    }

    /// git threw the object away here, and what comes down from another device can
    /// name it. The same for one that another device threw away.
    #[test]
    fn an_old_object_stays_while_anything_of_the_repository_is_on_its_way() {
        for removal in [
            PendingIntentKind::Delete,
            PendingIntentKind::ApplyRemoteDelete,
        ] {
            for (kind, name) in [
                (PendingIntentKind::Upload, "refs/heads/one"),
                (PendingIntentKind::Download, "refs/heads/one"),
                (PendingIntentKind::Download, "worktrees/wt/HEAD"),
                (PendingIntentKind::Upload, "objects/cd/ef"),
                (PendingIntentKind::Delete, "refs/heads/two"),
                (PendingIntentKind::ApplyRemoteDelete, "logs/refs/heads/two"),
            ] {
                let mut queue = Queue::new();
                queue.add(kind, &[name]);
                queue.later(3);
                let other = queue.start();
                assert_eq!(other.len(), 1);
                queue.add(removal, &["objects/ab/cdef", "objects/pack/pack-1.pack"]);
                // git can hold it back for hours.
                for _ in 0..50 {
                    assert_eq!(queue.start(), [], "{removal:?} waits for {kind:?} {name}");
                    queue.later(engine::REPOSITORY_LONGEST_WAIT_SECONDS);
                }
                queue.end(&other[0]);
                queue.later(engine::REPOSITORY_LOOK_AGAIN_SECONDS);
                queue.goes(&["objects/ab/cdef", "objects/pack/pack-1.pack"]);
            }
        }
    }

    #[test]
    fn an_object_that_failed_for_good_is_owed_while_its_file_is_here() {
        let mut queue = Queue::new();
        let object = queue.path("objects/ab/cdef");
        std::fs::create_dir_all(object.parent().expect("a folder")).expect("make the folder");
        std::fs::write(&object, "an object").expect("write");
        queue.add(PendingIntentKind::Upload, &["objects/ab/cdef"]);
        let failed = queue.start();
        (queue.state_db)
            .finalize_leased_failure(
                failed[0].id,
                crate::retry::RetryFailureKind::Permanent,
                "the cloud refused it",
                queue.now,
            )
            .expect("fail");
        queue.add(PendingIntentKind::Upload, &["refs/heads/one"]);
        queue.add(PendingIntentKind::Upload, &["index", "HEAD"]);
        queue.later(3);
        assert_eq!(queue.start(), []);
        // The next one of the order says which file stands in the way.
        let list = queue.state_db.files_that_cannot_sync(9).expect("list");
        let reason = format!("{}cdef", engine::REPOSITORY_BLOCKED_PREFIX);
        let mut waits = list.files.iter().filter(|file| file.reason == reason);
        assert!(
            waits
                .next()
                .is_some_and(|file| file.path.ends_with("index"))
        );
        assert_eq!((list.blocked, list.failed), (1, 1));
        std::fs::remove_file(&object).expect("remove");
        queue.later(30);
        queue.goes(&["index"]);
        queue.goes(&["refs/heads/one"]);
        queue.goes(&["HEAD"]);
    }

    #[test]
    fn a_branch_waits_for_a_scan_that_has_still_to_list_the_objects() {
        for (scanned, waits) in [("", true), ("objects/ab", true), ("refs/heads", false)] {
            let mut queue = Queue::new();
            queue.add(PendingIntentKind::ReconcileSubtree, &[scanned]);
            let folder = queue.path(scanned);
            queue.later(3);
            // Not yet due, as a scan that waits for its turn.
            let scan = queue.state_db.lease_next_ready(queue.now).expect("lease");
            let scan = scan.expect("the scan");
            assert_eq!(scan.path, folder);
            queue.put_back(&scan, queue.now + Duration::from_secs(60), None);
            queue.add(PendingIntentKind::Upload, &["refs/heads/one"]);
            assert_eq!(queue.start().is_empty(), waits, "{scanned}");
        }
    }

    /// The scan of each day finds nothing that the watcher did not report, and it can
    /// take hours. Each other one can find commits that nobody reported.
    #[test]
    fn a_branch_waits_for_a_scan_of_everything_that_can_find_unknown_changes() {
        for finds_unknown_changes in [false, true] {
            let mut queue = Queue::new();
            let root = queue.folder.path().to_path_buf();
            queue.add_a_scan_that_waits(&root);
            queue.add(PendingIntentKind::Upload, &["refs/heads/one"]);
            queue.later(3);
            let branch = queue.state_db.lease_next_ready(queue.now).expect("lease");
            let not_queued = ChangesNotQueued {
                root_with_no_unknown_change: (!finds_unknown_changes).then_some(root.as_path()),
                ..Default::default()
            };
            let held = queue.hold_next_to(&not_queued, &branch.expect("the branch"));
            assert_eq!(held.is_some(), finds_unknown_changes);
        }
    }

    /// The last object is up while a scan is still on its way to the repository. No transfer
    /// tells of the end of that scan, and the branch goes in the next second all the same.
    #[test]
    fn a_branch_goes_as_soon_as_a_scan_passed_its_repository() {
        let mut queue = Queue::new();
        let root = queue.folder.path().to_path_buf();
        queue.add(
            PendingIntentKind::Upload,
            &["objects/ab/1", "refs/heads/one"],
        );
        queue.later(3);
        let object = queue.start();
        assert_eq!(queue.names(&object), ["objects/ab/1"]);
        queue.add_a_scan_that_waits(&root);
        queue.end(&object[0]);
        let mut walk = crate::reconcile_walk::ReconcileWalker::new(&root, &root, None);
        let mut due_in_the_next_second = |walk: &crate::reconcile_walk::ReconcileWalker| {
            queue.later(engine::REPOSITORY_LOOK_SOON_SECONDS);
            queue.end_waits_next_to(&ChangesNotQueued {
                walk: Some(walk),
                ..Default::default()
            });
            queue.state_db.lease_next_ready(queue.now).expect("lease")
        };
        assert_eq!(due_in_the_next_second(&walk), None, "it can find an object");
        walk = walk.with_nothing_left();
        let branch = due_in_the_next_second(&walk).expect("the branch is due");
        assert!(branch.path.ends_with("refs/heads/one"));
    }

    /// `git gc` can leave tens of thousands of old objects. The end of a scan makes none of them
    /// due, because the next one that asks would put them all off again.
    #[test]
    fn the_end_of_a_scan_wakes_no_removal_of_an_object() {
        let mut queue = Queue::new();
        let root = queue.folder.path().to_path_buf();
        queue.add(PendingIntentKind::Delete, &["objects/ab/1", "objects/ab/2"]);
        queue.add_a_scan_that_waits(&root);
        assert_eq!(queue.start(), []);
        queue.later(engine::REPOSITORY_LOOK_SOON_SECONDS);
        queue.end_waits_next_to(&ChangesNotQueued {
            root_with_no_unknown_change: Some(&root),
            ..Default::default()
        });
        let due = queue.state_db.lease_next_ready(queue.now).expect("lease");
        assert_eq!(due, None);
    }

    /// Storms without an end: behind each scan another one waits. A branch waits for the
    /// first scan that began after it was queued, and only until that one passed its
    /// repository.
    #[test]
    fn storms_without_an_end_hold_no_branch_for_ever() {
        for (began_after, has_a_rest, is_new, waits) in [
            (false, false, false, true),
            (true, true, false, true),
            (true, false, false, false),
            // A second commit joined the row, and its objects are in none of these scans.
            (true, false, true, true),
        ] {
            let mut queue = Queue::new();
            queue.is_written_now = is_new;
            let root = queue.folder.path().to_path_buf();
            queue.add(PendingIntentKind::Upload, &["refs/heads/one"]);
            let queued_at = queue.now;
            queue.later(engine::REPOSITORY_LONGEST_WAIT_SECONDS + 1);
            queue.add_a_scan_that_waits(&root);
            let branch = queue.state_db.lease_next_ready(queue.now).expect("lease");
            let branch = branch.expect("the branch");
            let walk = crate::reconcile_walk::ReconcileWalker::new(&root, &root, None);
            let walk = match has_a_rest {
                true => walk,
                false => walk.with_nothing_left(),
            };
            let a_minute = Duration::from_secs(60);
            let not_queued = ChangesNotQueued {
                walk: Some(&walk),
                walk_began: Some(match began_after {
                    true => queued_at + a_minute,
                    false => queued_at - a_minute,
                }),
                scanned_from_the_start: Some(&root),
                ..Default::default()
            };
            // An old branch looks for a while whether something older comes.
            for _ in 0..2 {
                queue.hold_next_to(&not_queued, &branch);
                queue.later(engine::REPOSITORY_LOOK_AGAIN_SECONDS);
            }
            let held = queue.hold_next_to(&not_queued, &branch);
            assert_eq!(held.is_some(), waits, "began after: {began_after}");
            // The scan of the user or of a day, which came not here yet, and the scan of a
            // folder of objects behind it.
            let not_queued = ChangesNotQueued {
                root_with_no_unknown_change: Some(&root),
                scanned_from_the_start: None,
                ..not_queued
            };
            queue.add_a_scan_that_waits(&queue.path("objects/ab"));
            let held = queue.hold_next_to(&not_queued, &branch);
            assert_eq!(held.is_some(), waits, "began after: {began_after}");
        }
    }

    /// A scan that runs has a row that waits between two of its steps, and it is in the
    /// scheduler during one. At both moments its walk alone says what is left.
    #[test]
    fn a_scan_that_runs_holds_a_branch_by_what_its_walk_has_left() {
        let scan = PendingIntentKind::ReconcileSubtree;
        for (is_in_a_step, has_a_rest, comes_again) in [
            (true, true, false),
            (true, false, false),
            (true, false, true),
            (false, true, false),
            (false, false, false),
        ] {
            let mut queue = Queue::new();
            let root = queue.folder.path().to_path_buf();
            let mut scheduler = crate::scheduler::KeyedSupersedingScheduler::default();
            if is_in_a_step {
                scheduler.upsert_intent(root.clone(), scan, queue.now);
                scheduler.claim_reconcile(&root).expect("it runs");
                if comes_again {
                    scheduler.upsert_intent(root.clone(), scan, queue.now);
                }
            } else {
                queue.add_a_scan_that_waits(&root);
            }
            let walk = crate::reconcile_walk::ReconcileWalker::new(&root, &root, None);
            let walk = match has_a_rest {
                true => walk,
                false => walk.with_nothing_left(),
            };
            queue.add(PendingIntentKind::Upload, &["refs/heads/one"]);
            queue.later(3);
            let branch = queue.state_db.lease_next_ready(queue.now).expect("lease");
            let not_queued = ChangesNotQueued {
                scheduler: Some(&scheduler),
                walk: Some(&walk),
                ..Default::default()
            };
            let held = queue.hold_next_to(&not_queued, &branch.expect("the branch"));
            assert_eq!(
                held.is_some(),
                has_a_rest || comes_again,
                "in a step: {is_in_a_step}"
            );
        }
    }

    /// A program commits each second. The branch, the index, and a reflog are
    /// written each time, and at each moment there is an object on its way.
    #[test]
    fn a_program_that_never_stops_to_commit_keeps_no_branch_back_for_ever() {
        let longest = engine::REPOSITORY_LONGEST_WAIT_SECONDS;
        let mut queue = Queue::new();
        queue.is_written_now = true;
        let mut in_work = Vec::new();
        let mut went = Vec::new();
        for second in 0..longest * 5 {
            let object = format!("objects/ab/{second}");
            queue.add(
                PendingIntentKind::Upload,
                &[&object, "logs/HEAD", "index", "refs/heads/one"],
            );
            for started in queue.start() {
                match started.path.ends_with("one") {
                    true => went.push(second),
                    false => in_work.push(started.clone()),
                }
                if started.path.ends_with("one") {
                    queue.end(&started);
                }
            }
            while in_work.len() > 3 {
                let done = in_work.remove(0);
                queue.end(&done);
            }
            queue.later(1);
        }
        assert!(went.len() >= 3, "{went:?}");
        assert!(went[0] > longest && went[0] < longest + 240, "{went:?}");
        let pauses = went.windows(2).map(|pair| pair[1] - pair[0]);
        assert!(pauses.max() < Some(longest + 240), "{went:?}");
    }

    /// A program writes objects without a pause. The branch that waited for as long as one
    /// can goes, also when it then waits for its slot for minutes. A branch that asks after
    /// a time in which nobody did gets no answer from before: a pack can have come.
    #[test]
    fn the_longest_wait_is_over_for_one_branch_and_not_for_the_next_one() {
        let upload = PendingIntentKind::Upload;
        let (longest, again) = (
            engine::REPOSITORY_LONGEST_WAIT_SECONDS,
            engine::REPOSITORY_LOOK_AGAIN_SECONDS,
        );
        let mut queue = Queue::new();
        queue.add(upload, &["refs/heads/one"]);
        queue.later(longest / 2);
        queue.add(upload, &["refs/heads/two"]);
        let [one, two] = [(); 2].map(|()| {
            let leased = queue.state_db.lease_next_ready(queue.now).expect("lease");
            leased.expect("a branch")
        });
        // The object of before lands, and the next one comes.
        let next_object = |queue: &mut Queue, name: &str| {
            while let Some(leased) = queue.state_db.lease_next_ready(queue.now).expect("lease") {
                queue.end(&leased);
            }
            queue.add(upload, &[name]);
        };
        queue.later(longest / 2 + 1);
        for (at, waits) in [true, true, false].into_iter().enumerate() {
            next_object(&mut queue, &format!("objects/ab/{at}"));
            assert_eq!(queue.hold(&one).is_some(), waits, "look {at}");
            queue.later(again);
        }

        // A merge was open here since then. Its end finds a new commit on its way.
        let after_a_merge = DurableIntentRecord {
            last_error: Some(engine::GIT_WAIT_REASON.to_string()),
            ..one.clone()
        };
        next_object(&mut queue, "objects/ab/after");
        assert!(
            queue.hold(&after_a_merge).is_some(),
            "it waits for the commit"
        );
        for (at, waits) in [true, false].into_iter().enumerate() {
            next_object(&mut queue, &format!("objects/ab/more-{at}"));
            queue.later(again);
            assert_eq!(
                queue.hold(&one).is_some(),
                waits,
                "look {at} after the merge"
            );
        }

        queue.later(longest / 2);
        next_object(&mut queue, "objects/pack/pack-1.pack");
        queue.later(5);
        assert!(queue.hold(&two).is_some(), "nobody asked for minutes");
        assert_eq!(queue.hold(&one), None, "it had its slot now");
        queue.later(2 * again);
        assert!(
            queue.hold(&two).is_some(),
            "the pack is on its way for long"
        );
        next_object(&mut queue, "objects/ab/last");
        queue.later(again);
        assert!(queue.hold(&two).is_some(), "a new minute begins");
        for waits in [true, false] {
            next_object(&mut queue, "objects/ab/last");
            queue.later(again);
            assert_eq!(queue.hold(&two).is_some(), waits);
        }
    }

    /// The index is newer than one branch and older than another one. It holds only the
    /// second one, and the time of the first one goes on.
    #[test]
    fn a_branch_that_waits_for_the_index_keeps_no_older_one_back() {
        let upload = PendingIntentKind::Upload;
        let mut queue = Queue::new();
        queue.add(upload, &["refs/heads/one"]);
        queue.later(20);
        queue.add(upload, &["index"]);
        let mut in_work = queue.start();
        assert_eq!(
            in_work.len(),
            1,
            "the index, which does not come to its end"
        );
        queue.later(5);
        queue.add(upload, &["refs/heads/two"]);
        let mut went = Vec::new();
        for step in 0..40 {
            queue.add(upload, &[&format!("objects/ab/{step}")]);
            for started in queue.start() {
                match started.path.starts_with(queue.path("refs")) {
                    true => went.push((step, started.path.clone())),
                    false => in_work.push(started),
                }
            }
            if in_work.len() > 2 {
                let done = in_work.remove(1);
                queue.end(&done);
            }
            queue.later(engine::REPOSITORY_LOOK_AGAIN_SECONDS);
        }
        assert_eq!(went.len(), 1, "{went:?}");
        assert!(went[0].1.ends_with("one") && went[0].0 < 26, "{went:?}");
    }

    /// A scan of the objects runs, and another one waits behind it for what came since.
    #[test]
    fn a_branch_waits_for_the_scan_behind_the_one_that_runs() {
        let mut queue = Queue::new();
        let objects = queue.path("objects");
        let scan = PendingIntentKind::ReconcileSubtree;
        (queue.state_db.enqueue_intent(&objects, scan, queue.now)).expect("a scan");
        let running = queue.state_db.lease_next_ready(queue.now).expect("lease");
        assert!(running.is_some());
        queue.add_a_scan_that_waits(&objects);
        queue.add(PendingIntentKind::Upload, &["refs/heads/one"]);
        queue.later(3);
        assert_eq!(queue.start(), []);
    }

    /// The device was offline, or a pack took an hour, and the last commit came at
    /// the end of it. Its branch waits for it: nothing is without a pause here.
    #[test]
    fn a_long_wait_does_not_send_a_branch_before_its_commit() {
        let mut queue = Queue::new();
        queue.add(PendingIntentKind::Upload, &["objects/pack/pack-1.pack"]);
        let pack = queue.start();
        queue.add(PendingIntentKind::Upload, &["refs/heads/one"]);
        for _ in 0..120 {
            queue.later(30);
            assert_eq!(queue.start(), []);
        }
        queue.add(PendingIntentKind::Upload, &["objects/ab/cdef"]);
        let object = queue.start();
        queue.end(&pack[0]);
        assert_eq!(queue.start(), []);
        queue.later(30);
        assert_eq!(queue.start(), []);
        queue.end(&object[0]);
        queue.goes(&["refs/heads/one"]);
    }

    /// A linked worktree rebases `topic` for days. The new branch of the project comes with
    /// its index and its `HEAD`: with the index alone, the next commit would go to the old
    /// branch. An object that `topic` can name still stays.
    #[test]
    fn a_branch_that_git_holds_back_for_days_holds_no_head() {
        let mut queue = Queue::new();
        queue.apart = vec![["refs/heads/topic"; 2]];
        queue.add(PendingIntentKind::Download, &["refs/heads/topic"]);
        queue.later(3);
        let topic = queue.start();
        queue.add(
            PendingIntentKind::Download,
            &["HEAD", "index", "refs/heads/feature"],
        );
        queue.add(PendingIntentKind::Delete, &["objects/ab/cdef"]);
        queue.later(3);
        queue.goes(&["index"]);
        queue.goes(&["refs/heads/feature"]);
        queue.goes(&["HEAD"]);
        queue.later(engine::REPOSITORY_LONGEST_WAIT_SECONDS);
        assert_eq!(queue.start(), []);
        queue.end(&topic[0]);
        queue.later(engine::REPOSITORY_LOOK_AGAIN_SECONDS);
        queue.goes(&["objects/ab/cdef"]);
    }

    /// A rebase is open in a submodule, or in the project. The other one goes on, also when
    /// the name that waits for git asks first.
    #[test]
    fn an_open_rebase_holds_one_place_and_no_other() {
        for (held, waits, place, other) in [
            (
                "modules/lib/index",
                "modules/lib/HEAD",
                "modules/lib",
                "refs/heads/one",
            ),
            ("index", "HEAD", "HEAD", "modules/lib/refs/heads/one"),
        ] {
            let mut queue = Queue::new();
            queue.apart = vec![[held, place]];
            queue.add(PendingIntentKind::Download, &[held]);
            queue.later(3);
            let for_days = queue.start();
            queue.add(PendingIntentKind::Download, &[waits]);
            queue.later(3);
            assert_eq!(queue.start(), []);
            queue.add(PendingIntentKind::Download, &[other]);
            queue.later(3);
            queue.goes(&[other]);
            // Both are due at one time, and the one that waits asks first.
            queue.later(engine::REPOSITORY_LOOK_AGAIN_SECONDS);
            queue.add(PendingIntentKind::Download, &[other]);
            queue.later(3);
            queue.goes(&[other]);
            queue.end(&for_days[0]);
            queue.later(engine::REPOSITORY_LOOK_AGAIN_SECONDS);
            queue.goes(&[waits]);
        }
    }

    /// A rebase can be open in a linked worktree for days, and the new `HEAD` of that one waits
    /// for it. A removed branch of the project does not.
    #[test]
    fn a_branch_leaves_while_a_rebase_is_open_in_a_linked_worktree() {
        let mut queue = Queue::new();
        queue.apart = vec![["worktrees/wt/HEAD", "worktrees/wt"]];
        queue.add(PendingIntentKind::Download, &["worktrees/wt/HEAD"]);
        queue.later(3);
        let for_days = queue.start();
        assert_eq!(for_days.len(), 1);
        queue.add(PendingIntentKind::ApplyRemoteDelete, &["refs/heads/old"]);
        queue.later(3);
        queue.goes(&["refs/heads/old"]);
    }

    /// A branch on its way has the name of the folder of the removed one, in other capitals. It
    /// waits for its place, `HEAD` for the branch, and so the removal for none of them.
    #[test]
    fn the_removal_that_makes_room_waits_for_no_head() {
        let mut queue = Queue::new();
        let [folder, branch] = ["refs/heads/Foo", "refs/heads/foo"].map(|name| queue.path(name));
        let removal = PendingIntentKind::ApplyRemoteDelete;
        queue.add(removal, &["refs/heads/Foo/bar", "refs/heads/other"]);
        queue.add(
            PendingIntentKind::Download,
            &["index", "HEAD", "refs/heads/foo"],
        );
        queue.waits.has_to_go_first(folder, branch);
        queue.later(3);
        let started = queue.start();
        assert_eq!(queue.names(&started), ["index", "refs/heads/Foo/bar"]);
        // When the branch is there, a later removal in such a folder waits as each one does.
        queue.end(&started[0]);
        queue.end(&started[1]);
        queue.later(engine::REPOSITORY_LOOK_AGAIN_SECONDS);
        let branch = queue.start();
        assert_eq!(queue.names(&branch), ["refs/heads/foo"]);
        queue.end(&branch[0]);
        queue.add(removal, &["refs/heads/Foo/new"]);
        queue.add(PendingIntentKind::Download, &["index", "HEAD"]);
        queue.later(3);
        let started = queue.start();
        assert_eq!(queue.names(&started), ["index"]);
    }

    /// `.git-old` begins with the name of `.git`, and sorts right after it.
    #[test]
    fn a_neighbour_with_a_longer_name_holds_nothing() {
        for neighbour in ["app/.git-old", "app/.github", "app/.git!", "app/.gitx"] {
            let mut queue = Queue::new();
            let object = queue.folder.path().join(neighbour);
            let object = object.join(".git").join("objects").join("ab").join("1");
            let intent = [(object, PendingIntentKind::Upload, queue.now)];
            (queue.state_db)
                .enqueue_intents_coalesced(&intent, crate::safeguards::IntentSource::Fresh)
                .expect("enqueue");
            queue.add(PendingIntentKind::Upload, &["refs/heads/one"]);
            queue.later(3);
            assert_eq!(queue.start().len(), 2, "{neighbour}");
        }
    }

    #[test]
    fn a_clock_that_lost_its_time_stops_nothing() {
        let mut queue = Queue::new();
        queue.now = SystemTime::UNIX_EPOCH + Duration::from_secs(5);
        queue.add(
            PendingIntentKind::Upload,
            &["objects/ab/cdef", "refs/heads/one"],
        );
        queue.later(3);
        queue.goes(&["objects/ab/cdef"]);
        queue.goes(&["refs/heads/one"]);
    }

    /// The clock goes back by an hour while objects are in the queue.
    #[test]
    fn a_clock_that_goes_back_hides_no_object() {
        let mut queue = Queue::new();
        queue.add(PendingIntentKind::Upload, &["objects/ab/cdef"]);
        queue.now -= Duration::from_secs(3_600);
        queue.add(PendingIntentKind::Upload, &["refs/heads/one"]);
        queue.later(3);
        // Also after the time in which a branch waits for an object that is new.
        for _ in 0..119 {
            assert_eq!(queue.start(), []);
            queue.later(engine::REPOSITORY_LOOK_AGAIN_SECONDS);
        }
        queue.later(60);
        queue.goes(&["objects/ab/cdef"]);
        queue.goes(&["refs/heads/one"]);
    }

    /// The program writes more than the cloud takes. An old branch there is whole.
    #[test]
    fn a_branch_waits_while_old_objects_are_still_on_their_way() {
        let mut queue = Queue::new();
        queue.add(PendingIntentKind::Upload, &["refs/heads/one"]);
        let mut in_work = Vec::new();
        for minute in 0..60 {
            let object = format!("objects/ab/{minute}");
            queue.add(PendingIntentKind::Upload, &[&object]);
            in_work.extend(queue.start());
            assert!(!in_work.iter().any(|work| work.path.ends_with("one")));
            if in_work.len() > 3 {
                let done = in_work.remove(0);
                queue.end(&done);
            }
            queue.later(60);
        }
        for done in in_work {
            queue.end(&done);
        }
        queue.goes(&["refs/heads/one"]);
    }

    /// `git gc` packed thousands of objects, and the user commits. What one intent costs
    /// does not grow with the rows of the repository.
    #[test]
    fn thousands_of_removals_make_no_look_slow() {
        let mut costs = Vec::new();
        for removals in [300, 5_000] {
            let mut queue = Queue::new();
            let now = queue.now;
            let objects: Vec<_> = (0..removals)
                .map(|at| {
                    let name = format!("objects/{:02x}/{at:038x}", at % 256);
                    (queue.path(&name), PendingIntentKind::Delete, now)
                })
                .collect();
            (queue.state_db)
                .enqueue_intents_coalesced(&objects, crate::safeguards::IntentSource::Fresh)
                .expect("enqueue");
            let steps = queue.state_db.count_the_steps();
            let look = |queue: &Queue, part, kind, finds| {
                let work = Work::of(part, kind).expect("work");
                let counts = |other| work.waits_for(other);
                let look = Look {
                    git_folder: &queue.path(""),
                    besides: None,
                    counts: &counts,
                    waits_apart: &|_| false,
                    waited_since: None,
                    written_at: None,
                    now: queue.now,
                };
                steps.store(0, Ordering::Relaxed);
                let found = look.finds(&queue.state_db, &ChangesNotQueued::default());
                assert_eq!(found.expect("a look").is_some(), finds);
                steps.load(Ordering::Relaxed)
            };
            // An object waits for the removal of a ref. The look for one passes all the objects.
            let past_them = look(&queue, Part::Object, PendingIntentKind::Delete, false);
            queue.add(PendingIntentKind::Upload, &["packed-refs", "HEAD", "index"]);
            queue.add(PendingIntentKind::Upload, &["objects/pack/pack-1.pack"]);
            queue.later(3);
            costs.push([
                past_them,
                look(&queue, Part::Ref, PendingIntentKind::Upload, true),
                look(&queue, Part::Head, PendingIntentKind::Upload, true),
                look(&queue, Part::Object, PendingIntentKind::Delete, true),
            ]);
        }
        println!("the steps of one look with 300 rows and with 5,000: {costs:?}");
        // A look at each row takes some steps for each row.
        for cost in &costs[1] {
            assert!(*cost < 5_000, "{costs:?}");
        }
    }

    /// Thousands of loose objects wait to go up, since now or since long ago, and a branch waits
    /// for them. None of its steps asks for each of them. The query that puts off what waits
    /// passes the ones of long ago by their time, and that takes some steps for each.
    #[test]
    fn thousands_of_objects_on_their_way_make_no_wait_slow() {
        let mut costs = Vec::new();
        let long_ago = 2 * engine::REPOSITORY_LONGEST_WAIT_SECONDS;
        for (objects, since) in [(300, 5), (5_000, 5), (5_000, long_ago)] {
            let mut queue = Queue::new();
            let objects: Vec<_> = (0..objects)
                .map(|at| format!("objects/{:02x}/{at:038x}", at % 256))
                .collect();
            let objects: Vec<&str> = objects.iter().map(String::as_str).collect();
            queue.add(PendingIntentKind::Upload, &objects);
            queue.later(since);
            let steps = queue.state_db.count_the_steps();
            let mut held = |name| {
                let path = queue.path(name);
                let upload = PendingIntentKind::Upload;
                let intent = queue.state_db.enqueue_intent(&path, upload, queue.now);
                let intent = intent.expect("enqueue");
                queue.later(3);
                queue.waits = Waits::default();
                steps.store(0, Ordering::Relaxed);
                assert!(queue.hold(&intent).is_some(), "{name}");
                steps.load(Ordering::Relaxed)
            };
            costs.push([held("refs/heads/one"), held("objects/pack/pack-1.idx")]);
        }
        println!("the steps of one wait with 300 objects and two times with 5,000: {costs:?}");
        // To ask for each object takes forty steps for each, and to pass an old one seven.
        for (many, by_time) in costs[1..].iter().zip([0, 10 * 5_000]) {
            for (cost, few) in many.iter().zip(costs[0]) {
                assert!(*cost < 4 * few + by_time, "{costs:?}");
            }
        }
    }

    /// Each row of a long list waits, and none is asked about for itself.
    #[test]
    fn a_long_list_is_put_off_in_steps() {
        let mut queue = Queue::new();
        let count = 2 * engine::REPOSITORY_PUT_OFF_AT_ONCE + 100;
        let names: Vec<String> = (0..count).map(|at| format!("objects/ab/{at}")).collect();
        let names: Vec<&str> = names.iter().map(String::as_str).collect();
        queue.add(PendingIntentKind::Upload, &["refs/heads/one"]);
        let branch = queue.start();
        queue.add(PendingIntentKind::Delete, &names);
        let mut asked = 0;
        while let Some(intent) = queue.state_db.lease_next_ready(queue.now).expect("lease") {
            let (until, reason) = queue.hold(&intent).expect("it waits");
            queue.put_back(&intent, until, Some(&reason));
            asked += 1;
        }
        assert!(asked < 10, "{asked}");
        queue.end(&branch[0]);
        queue.later(engine::REPOSITORY_LOOK_AGAIN_SECONDS);
        assert_eq!(queue.start().len(), count);
    }

    /// Thousands of refs waited for one object, and this runs between the other work.
    #[test]
    fn a_long_list_is_made_due_in_steps() {
        let mut queue = Queue::new();
        let step = engine::REPOSITORY_PUT_OFF_AT_ONCE;
        let count = 2 * step + 100;
        let names: Vec<String> = (0..count).map(|at| format!("refs/tags/{at}")).collect();
        let names: Vec<&str> = names.iter().map(String::as_str).collect();
        queue.add(PendingIntentKind::Upload, &["objects/ab/cdef"]);
        let object = queue.start();
        queue.add(PendingIntentKind::Upload, &names);
        queue.later(3);
        assert_eq!(queue.start(), []);
        queue.end(&object[0]);
        let mut went = Vec::new();
        for steps in 1..=3 {
            went.extend(queue.start());
            assert!(went.len() <= steps * step, "{} after {steps}", went.len());
            queue.end_waits();
        }
        went.extend(queue.start());
        assert_eq!(went.len(), count);
    }

    /// Whether the file at `one` needs the place of the file at `other`.
    fn needs_the_place(one: &Path, other: &Path) -> bool {
        one != other && (one.starts_with(other) || other.starts_with(one))
    }

    /// Random work in random order: it all ends, and no file goes while one is
    /// owed that it waits for.
    #[test]
    fn all_work_ends_and_nothing_goes_too_early() {
        let names = [
            "objects/ab/1",
            "objects/ab/2",
            "objects/pack/pack-1.pack",
            "objects/pack/pack-1.idx",
            "packed-refs",
            // One takes the place of the other.
            "refs/heads/a",
            "refs/heads/a/x",
            "refs/heads/b",
            "refs/heads/b/y",
            "logs/refs/heads/b",
            "logs/refs/heads/b/y",
            "index",
            "HEAD",
        ];
        let kinds = &KINDS[..];
        for seed in 1..=60u64 {
            let mut random = seed.wrapping_mul(0x9e37_79b9_7f4a_7c15);
            let mut next = move |below: usize| {
                random ^= random << 13;
                random ^= random >> 7;
                random ^= random << 17;
                (random % below as u64) as usize
            };
            let mut queue = Queue::new();
            let owed = |queue: &Queue| {
                let mut owed: Vec<(PathBuf, Work)> = Vec::new();
                for kind in KINDS {
                    let folder = queue.path("");
                    each_intent(
                        &queue.state_db,
                        (&folder, &folder),
                        kind,
                        &(SystemTime::UNIX_EPOCH..=queue.now),
                        &|_| true,
                        &mut |row, part| {
                            owed.push((row.path, Work::of(part, kind).expect("work")));
                            false
                        },
                    )
                    .expect("read the queue");
                }
                owed
            };
            // What goes, once the old file at its place is gone.
            let start = |queue: &mut Queue| {
                let mut started = queue.start();
                started.retain(|one| {
                    let (_, part) = in_a_repository(&one.path).expect("in a repository");
                    let work = Work::of(part, one.kind).expect("work");
                    let owed = owed(queue);
                    let early = owed
                        .iter()
                        .find(|(path, other)| *path != one.path && work.waits_for(*other));
                    assert_eq!(early, None, "seed {seed}: {one:?} went too early");
                    let has_no_place = owed.iter().any(|(path, other)| {
                        !work.is_a_removal
                            && other.is_a_removal
                            && other.comes_down == work.comes_down
                            && needs_the_place(&one.path, path)
                    });
                    if has_no_place {
                        let soon = queue.now + Duration::from_secs(1);
                        queue.put_back(one, soon, None);
                    }
                    !has_no_place
                });
                started
            };
            let mut in_work: Vec<DurableIntentRecord> = Vec::new();
            for _ in 0..40 {
                queue.add(kinds[next(kinds.len())], &[names[next(names.len())]]);
                queue.later(next(4) as u64);
                in_work.extend(start(&mut queue));
                if !in_work.is_empty() && next(2) == 0 {
                    let done = in_work.swap_remove(next(in_work.len()));
                    queue.end(&done);
                }
            }
            for _ in 0..60 {
                in_work.extend(start(&mut queue));
                for done in std::mem::take(&mut in_work) {
                    queue.end(&done);
                }
                queue.later(5);
            }
            assert_eq!(owed(&queue), [], "seed {seed}");
        }
    }

    /// A branch whose commit is nowhere waits for the user. `HEAD`, and the removal of an object,
    /// go on without it.
    #[test]
    fn nothing_waits_for_a_ref_that_waits_for_the_user() {
        use PendingIntentKind::{Delete, Download};
        for is_no_part in [false, true] {
            let mut queue = Queue::new();
            queue.add(Download, &["refs/heads/topic"]);
            queue.add(Download, &["HEAD"]);
            queue.add(Delete, &["objects/ab/cdef"]);
            queue.later(60);
            let mut intents = Vec::new();
            while let Some(intent) = queue.state_db.lease_next_ready(queue.now).expect("a lease") {
                intents.push(intent);
            }
            let topic = queue.path("refs/heads/topic");
            if is_no_part {
                queue.no_part.insert(topic.clone());
            }
            // The removal of an object waits for `HEAD` too, so that one goes first.
            intents.sort_by_key(|intent| intent.kind == Delete);
            for intent in intents.iter().filter(|intent| intent.path != topic) {
                let is_held = queue.hold(intent).is_some();
                assert_eq!(is_held, !is_no_part, "{intent:?}");
                queue.end(intent);
                queue.later(60);
            }
        }
    }

    /// Its last line is of the commit that the ref has in the end, so the ref and the list of the
    /// packed ones go before it, in each direction. No other file does: the reflogs of a submodule
    /// have the names of refs, and two of them would wait for each other.
    #[test]
    fn a_reflog_that_is_joined_waits_for_its_ref_alone() {
        use PendingIntentKind::{ApplyRemoteDelete, Delete, Download, Rename, Upload};
        let of_a_submodule = "modules/lib/logs/refs/heads/main";
        let in_the_project = ("logs/refs/heads/main", "refs/heads/main");
        let in_a_submodule = (of_a_submodule, "modules/lib/refs/heads/main");
        for ((log, of), name, waits) in [
            (in_the_project, "refs/heads/main", true),
            (in_the_project, "packed-refs", true),
            (in_the_project, "refs/heads/x", false),
            (in_the_project, "HEAD", false),
            (in_the_project, of_a_submodule, false),
            (in_a_submodule, "modules/lib/refs/heads/main", true),
            (
                in_a_submodule,
                "modules/lib/logs/refs/remotes/origin/HEAD",
                false,
            ),
            (in_a_submodule, "modules/lib/HEAD", false),
        ] {
            for kind in [Upload, Rename, Download, Delete, ApplyRemoteDelete] {
                let mut queue = Queue::new();
                queue.add(kind, &[name]);
                queue.add(Download, &[log]);
                queue.later(60);
                let mut intents = Vec::new();
                while let Some(intent) =
                    queue.state_db.lease_next_ready(queue.now).expect("a lease")
                {
                    intents.push(intent);
                }
                let path = queue.path(log);
                let (joined, other): (Vec<_>, Vec<_>) =
                    intents.into_iter().partition(|intent| intent.path == path);
                queue.rests_on = vec![of, "packed-refs"];
                let is_held = queue.hold(&joined[0]).is_some();
                assert_eq!(is_held, waits, "{log}: {name} {kind:?}");
                queue.end(&other[0]);
                queue.later(60);
                assert_eq!(queue.hold(&joined[0]), None, "{name} {kind:?} is over");
            }
        }
    }

    /// The table of all parts and of both kinds of work in both directions: what
    /// waits for what, and what needs the place of a removed file. There is no way
    /// from any of them back to itself.
    #[test]
    fn nothing_waits_in_a_circle() {
        let all: Vec<Work> = (PARTS.into_iter())
            .flat_map(|part| {
                [(false, false), (false, true), (true, false), (true, true)].map(
                    |(is_a_removal, comes_down)| Work {
                        part,
                        is_a_removal,
                        comes_down,
                        is_joined: part == Part::Other && !is_a_removal && comes_down,
                    },
                )
            })
            .collect();
        let waits = |one: &Work, other: &Work| {
            // `a/x` needs the place of `a`, a ref as well as a reflog. An object
            // never has the name of a folder of objects.
            let needs_the_place = !one.is_a_removal
                && other.is_a_removal
                && one.part == other.part
                && one.comes_down == other.comes_down
                && one.part > Part::OfAPack;
            needs_the_place || one.waits_for(*other)
        };
        // Those that wait for nothing that is left go, until none is left.
        let mut left = all;
        while !left.is_empty() {
            let before = left.len();
            let waiting: Vec<Work> = (left.iter().copied())
                .filter(|one| left.iter().any(|other| one != other && waits(one, other)))
                .collect();
            assert!(waiting.len() < before, "they wait in a circle: {left:?}");
            left = waiting;
        }
    }
}
